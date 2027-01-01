//! Atomic Markdown vault storage with optimistic revision concurrency and advisory locking.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate, Utc};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::domain::{
    AttachmentInfo, AttachmentPath, Backlink, Block, BlockKind, CalendarEvent, CalendarPreferences,
    CalendarSource, DailyNotesPreferences, DomainError, FolderMeta, FolderPath, FolderSummary,
    Frontmatter, MAX_ATTACHMENT_BYTES, OutgoingLink, Page, PagePath, PageRevision, RestoreOutcome,
    SearchHit, SpreadsheetPath, SpreadsheetRevision, TagSummary, TemplatePreferences,
    TemplateSummary, TemplateVars, TodoItem, TrashItem, TrashItemKind, VaultEvent, VaultItemPath,
    render_template,
};
use crate::graph::VaultGraph;
use crate::history::{
    ActivityEntry, ActivitySource, DiffLineKind, MAX_ACTIVITY_ENTRIES, MAX_SNAPSHOTS_PER_PAGE,
    PageHistoryDiff, PageSnapshotSummary, compute_line_diff,
};
use crate::index::{
    IndexedDisplayUpdate, LinkCandidates, SpreadsheetFileStamp, StaleLinks,
    index_sheets_from_spreadsheet, resolve_link_against,
};
use crate::markdown::extract_page_tags;
use crate::query::{FilterOp, PageQuery, PageQueryRow, PropertyFilter, SavedView};
use crate::sheet_index::{SpreadsheetIndexHold, SpreadsheetIndexer};
use crate::spreadsheet::{
    AppliedEdit, CalcDigest, CalcQuery, CellRange, CellRef, ChangedRange, ClipboardBlock,
    CommittedSpreadsheetEdit, EdgeDirection, EditBatch, EditCalculationRequest, EditCellChange,
    EditOp, ExportFormat, ExportOptions, ExportResults, ExportedSpreadsheet, IndexCalcMode,
    IndexCalcOutcome, MAX_COLUMNS, MAX_EDIT_BODY_BYTES, MAX_ROWS, PREPARED_READ_ATTEMPTS,
    PrecomputedStructural, PreparedReadSelection, PreparedSpreadsheetRead,
    PreparedSpreadsheetReadOutcome, ResultChange, Sheet, SheetCellRef, Spreadsheet,
    SpreadsheetCalculations, SpreadsheetCells, SpreadsheetDisplaySnapshot, SpreadsheetEdge,
    SpreadsheetOverview, SpreadsheetStats, SpreadsheetSummary, StructureChange,
    export_csv_with_options, export_xlsx, file_validator, structural_changed_ranges,
    verify_formula_references,
};

enum LoadedSpreadsheet {
    Valid(Spreadsheet),
    Invalid {
        error: crate::spreadsheet::SpreadsheetParseError,
        text: String,
    },
}

const SPREADSHEET_CACHE_CAPACITY: usize = 16;
const MAX_REVISION_HISTORY: usize = 64;
const REVISION_COUNTER_BITS: u32 = 20;
const MAX_REVISION_COUNTER: u32 = (1 << REVISION_COUNTER_BITS) - 1;
const GENERATION_FILE: &str = "spreadsheet-generation";
const GENERATION_BACKUP_FILE: &str = "spreadsheet-generation.bak";

#[derive(Default)]
struct SpreadsheetStore {
    contents: HashMap<SpreadsheetPath, CachedContent>,
    revisions: HashMap<SpreadsheetPath, RevisionRecord>,
    known_paths: HashSet<SpreadsheetPath>,
    tick: u64,
    generation: Option<u32>,
    counter: u32,
}

enum Touched {
    All,
    Cells(Vec<SheetCellRef>),
    Formatting,
    Structure(String),
}

struct ConflictInfo {
    cells: Vec<SheetCellRef>,
    reason: String,
}

fn structure_reason(structure: &StructureChange) -> String {
    match (
        structure.rows_or_columns_moved.is_empty(),
        structure.sheets_changed,
    ) {
        (false, true) => "rows or columns moved and Sheets changed".to_owned(),
        (true, true) => "Sheets changed".to_owned(),
        (false, false) => "rows or columns moved".to_owned(),
        (true, false) => "Spreadsheet structure changed".to_owned(),
    }
}

#[derive(Clone, Debug)]
enum ConflictRegion {
    Rows {
        sheet: String,
        start: u32,
        end: u32,
    },
    Columns {
        sheet: String,
        start: u32,
        end: u32,
    },
    Rect {
        sheet: String,
        range: crate::spreadsheet::CellRange,
    },
    Sheet {
        sheet: String,
    },
    Cell {
        sheet: String,
        cell: CellRef,
    },
}

impl ConflictRegion {
    fn matches(&self, cell: &SheetCellRef) -> bool {
        match self {
            Self::Rows { sheet, start, end } => {
                cell.sheet == *sheet && cell.cell.row >= *start && cell.cell.row <= *end
            }
            Self::Columns { sheet, start, end } => {
                cell.sheet == *sheet && cell.cell.column >= *start && cell.cell.column <= *end
            }
            Self::Rect { sheet, range } => cell.sheet == *sheet && range.contains(cell.cell),
            Self::Sheet { sheet } => cell.sheet == *sheet,
            Self::Cell {
                sheet,
                cell: region_cell,
            } => cell.sheet == *sheet && cell.cell == *region_cell,
        }
    }
}

fn push_restored_formula_regions(
    regions: &mut Vec<ConflictRegion>,
    formulas: &BTreeMap<SheetCellRef, crate::spreadsheet::FormulaOverride>,
) {
    push_restored_formula_regions_mapped(regions, formulas, Some);
}

fn push_restored_formula_regions_mapped(
    regions: &mut Vec<ConflictRegion>,
    formulas: &BTreeMap<SheetCellRef, crate::spreadsheet::FormulaOverride>,
    map: impl Fn(CellRef) -> Option<CellRef>,
) {
    for key in formulas.keys() {
        if let Some(cell) = map(key.cell) {
            regions.push(ConflictRegion::Cell {
                sheet: key.sheet.clone(),
                cell,
            });
        }
    }
}

fn structural_conflict_regions(batch: &EditBatch) -> Vec<ConflictRegion> {
    let mut regions = Vec::new();
    for op in &batch.ops {
        match op {
            EditOp::DeleteRows {
                sheet,
                row,
                count,
                restore,
            } => {
                regions.push(ConflictRegion::Rows {
                    sheet: sheet.clone(),
                    start: *row,
                    end: row.saturating_add(*count).saturating_sub(1),
                });
                if let Some(restore) = restore {
                    push_restored_formula_regions_mapped(&mut regions, &restore.formulas, |cell| {
                        let row = if cell.row >= *row {
                            cell.row.checked_add(*count)?
                        } else {
                            cell.row
                        };
                        (row <= MAX_ROWS).then_some(CellRef::new(row, cell.column))
                    });
                    for cell in restore.cells.keys().chain(restore.kept.keys()) {
                        regions.push(ConflictRegion::Cell {
                            sheet: sheet.clone(),
                            cell: *cell,
                        });
                    }
                }
            }
            EditOp::InsertRows {
                sheet,
                row,
                count,
                restore: Some(restore),
            } => {
                regions.push(ConflictRegion::Rows {
                    sheet: sheet.clone(),
                    start: *row,
                    end: row.saturating_add(*count).saturating_sub(1),
                });
                push_restored_formula_regions_mapped(&mut regions, &restore.formulas, |cell| {
                    let row = if cell.row >= row.saturating_add(*count) {
                        cell.row.checked_sub(*count)?
                    } else if cell.row < *row {
                        cell.row
                    } else {
                        return None;
                    };
                    Some(CellRef::new(row, cell.column))
                });
                for cell in restore.cells.keys().chain(restore.kept.keys()) {
                    regions.push(ConflictRegion::Cell {
                        sheet: sheet.clone(),
                        cell: *cell,
                    });
                }
            }
            EditOp::DeleteColumns {
                sheet,
                column,
                count,
                restore,
            } => {
                regions.push(ConflictRegion::Columns {
                    sheet: sheet.clone(),
                    start: *column,
                    end: column.saturating_add(*count).saturating_sub(1),
                });
                if let Some(restore) = restore {
                    push_restored_formula_regions_mapped(&mut regions, &restore.formulas, |cell| {
                        let column = if cell.column >= *column {
                            cell.column.checked_add(*count)?
                        } else {
                            cell.column
                        };
                        (column <= MAX_COLUMNS).then_some(CellRef::new(cell.row, column))
                    });
                    for cell in restore.cells.keys().chain(restore.kept.keys()) {
                        regions.push(ConflictRegion::Cell {
                            sheet: sheet.clone(),
                            cell: *cell,
                        });
                    }
                }
            }
            EditOp::InsertColumns {
                sheet,
                column,
                count,
                restore: Some(restore),
            } => {
                regions.push(ConflictRegion::Columns {
                    sheet: sheet.clone(),
                    start: *column,
                    end: column.saturating_add(*count).saturating_sub(1),
                });
                push_restored_formula_regions_mapped(&mut regions, &restore.formulas, |cell| {
                    let column = if cell.column >= column.saturating_add(*count) {
                        cell.column.checked_sub(*count)?
                    } else if cell.column < *column {
                        cell.column
                    } else {
                        return None;
                    };
                    Some(CellRef::new(cell.row, column))
                });
                for cell in restore.cells.keys().chain(restore.kept.keys()) {
                    regions.push(ConflictRegion::Cell {
                        sheet: sheet.clone(),
                        cell: *cell,
                    });
                }
            }
            EditOp::DeleteSheet { sheet, restore } => {
                regions.push(ConflictRegion::Sheet {
                    sheet: sheet.clone(),
                });
                if let Some(restore) = restore {
                    push_restored_formula_regions(&mut regions, &restore.formulas);
                }
            }
            EditOp::AddSheet { name, restore, .. } => {
                regions.push(ConflictRegion::Sheet {
                    sheet: name.trim().to_owned(),
                });
                if let Some(restore) = restore {
                    push_restored_formula_regions(&mut regions, &restore.formulas);
                }
            }
            EditOp::RenameSheet {
                restore: Some(restore),
                ..
            } => {
                push_restored_formula_regions(&mut regions, &restore.formulas);
            }
            EditOp::Sort { sheet, range, .. } => {
                regions.push(ConflictRegion::Rect {
                    sheet: sheet.clone(),
                    range: *range,
                });
            }
            _ => {}
        }
    }
    regions
}

struct RevisionRecord {
    digest: [u8; 32],
    rev: SpreadsheetRevision,
    history: VecDeque<(SpreadsheetRevision, Touched, Option<String>)>,
    /// Latest revision written by each origin, kept even after history trims so
    /// a window's old base can still be checked against other writers.
    origin_latest: HashMap<Option<String>, SpreadsheetRevision>,
    reported_outside_rev: Option<SpreadsheetRevision>,
}

impl RevisionRecord {
    fn note_origin(&mut self, origin: &Option<String>, rev: SpreadsheetRevision) {
        let entry = self.origin_latest.entry(origin.clone()).or_insert(rev);
        if rev > *entry {
            *entry = rev;
        }
    }

    fn push_history(&mut self, rev: SpreadsheetRevision, touched: Touched, origin: Option<String>) {
        self.note_origin(&origin, rev);
        self.history.push_back((rev, touched, origin));
        while self.history.len() > MAX_REVISION_HISTORY {
            self.history.pop_front();
        }
    }

    fn check_conflict(
        &self,
        base_rev: SpreadsheetRevision,
        cells: &[SheetCellRef],
        regions: &[ConflictRegion],
        origin: Option<&str>,
    ) -> Result<(), ConflictInfo> {
        let Some(index) = self.history.iter().position(|(rev, _, _)| *rev == base_rev) else {
            let oldest = self.history.front().map(|(rev, _, _)| *rev);
            let only_own_later = origin.is_some()
                && oldest.is_some_and(|oldest| base_rev < oldest)
                && !self
                    .origin_latest
                    .iter()
                    .any(|(rev_origin, rev)| rev_origin.as_deref() != origin && rev.0 > base_rev.0);
            if only_own_later {
                return Ok(());
            }
            return Err(ConflictInfo {
                cells: cells.to_vec(),
                reason: "the base revision is older than the server's recorded history".to_owned(),
            });
        };
        let wanted: BTreeSet<&SheetCellRef> = cells.iter().collect();
        let mut conflicts = BTreeSet::new();
        let origin = origin.filter(|origin| !origin.is_empty());
        for (_, touched, changed_origin) in self.history.iter().skip(index + 1) {
            // This window's own later revisions may be stepped over; outside edits
            // and every other window's revisions still conflict.
            if origin.is_some() && changed_origin.as_deref() == origin {
                continue;
            }
            match touched {
                Touched::Formatting => {
                    // Formatting, widths and frozen panes never conflict with cell edits.
                    continue;
                }
                Touched::All => {
                    return Err(ConflictInfo {
                        cells: cells.to_vec(),
                        reason: "the Spreadsheet changed outside Rain since the base revision"
                            .to_owned(),
                    });
                }
                Touched::Structure(reason) => {
                    return Err(ConflictInfo {
                        cells: cells.to_vec(),
                        reason: format!("{reason} since the base revision"),
                    });
                }
                Touched::Cells(list) => {
                    for cell in list {
                        if wanted.contains(cell)
                            || regions.iter().any(|region| region.matches(cell))
                        {
                            conflicts.insert(cell.clone());
                        }
                    }
                }
            }
        }
        if conflicts.is_empty() {
            Ok(())
        } else {
            Err(ConflictInfo {
                cells: conflicts.into_iter().collect(),
                reason: "cells changed since the base revision".to_owned(),
            })
        }
    }
}

struct CachedContent {
    digest: [u8; 32],
    last_used: u64,
    state: CachedSpreadsheetState,
}

enum CachedSpreadsheetState {
    Valid {
        spreadsheet: Arc<Spreadsheet>,
    },
    Invalid {
        error: crate::spreadsheet::SpreadsheetParseError,
        text: String,
    },
}

struct TouchOutcome {
    digest: [u8; 32],
    rev: SpreadsheetRevision,
}

impl SpreadsheetStore {
    fn new(known_paths: HashSet<SpreadsheetPath>) -> Self {
        Self {
            contents: HashMap::new(),
            revisions: HashMap::new(),
            known_paths,
            tick: 0,
            generation: None,
            counter: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn allocate_rev(&mut self) -> Result<SpreadsheetRevision, VaultError> {
        let generation = self.generation.ok_or_else(|| {
            VaultError::Io(std::io::Error::other(
                "spreadsheet revision generation not initialized",
            ))
        })?;
        let counter = self
            .counter
            .checked_add(1)
            .filter(|counter| *counter <= MAX_REVISION_COUNTER)
            .ok_or_else(|| {
                VaultError::Io(std::io::Error::other(
                    "spreadsheet revision counter exhausted",
                ))
            })?;
        self.counter = counter;
        Ok(SpreadsheetRevision::new(
            (u64::from(generation) << REVISION_COUNTER_BITS) | u64::from(counter),
        ))
    }

    fn evict_contents(&mut self) {
        while self.contents.len() > SPREADSHEET_CACHE_CAPACITY {
            let oldest = self
                .contents
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(path, _)| path.clone());
            let Some(oldest) = oldest else {
                break;
            };
            self.contents.remove(&oldest);
        }
    }

    fn touch_and_update(
        &mut self,
        path: &SpreadsheetPath,
        bytes: &[u8],
    ) -> Result<TouchOutcome, VaultError> {
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let tick = self.next_tick();
        let rev = match self.revisions.get(path) {
            Some(record) if record.digest == digest => record.rev,
            Some(_) => {
                let rev = self.allocate_rev()?;
                let record = self.revisions.get_mut(path).expect("record exists");
                record.digest = digest;
                record.rev = rev;
                record.push_history(rev, Touched::All, None);
                record.reported_outside_rev = None;
                rev
            }
            None => {
                let rev = self.allocate_rev()?;
                let mut history = VecDeque::new();
                history.push_back((rev, Touched::All, None));
                self.revisions.insert(
                    path.clone(),
                    RevisionRecord {
                        digest,
                        rev,
                        history,
                        origin_latest: HashMap::from([(None, rev)]),
                        reported_outside_rev: None,
                    },
                );
                rev
            }
        };
        let needs_content = self
            .contents
            .get(path)
            .is_none_or(|content| content.digest != digest);
        if needs_content {
            let state = match decode_spreadsheet(bytes.to_vec()) {
                LoadedSpreadsheet::Valid(spreadsheet) => CachedSpreadsheetState::Valid {
                    spreadsheet: Arc::new(spreadsheet),
                },
                LoadedSpreadsheet::Invalid { error, text } => {
                    CachedSpreadsheetState::Invalid { error, text }
                }
            };
            self.contents.insert(
                path.clone(),
                CachedContent {
                    digest,
                    last_used: tick,
                    state,
                },
            );
            self.evict_contents();
        } else if let Some(content) = self.contents.get_mut(path) {
            content.last_used = tick;
        }
        Ok(TouchOutcome { digest, rev })
    }

    fn remove_path(&mut self, path: &SpreadsheetPath) {
        self.contents.remove(path);
        self.revisions.remove(path);
        self.known_paths.remove(path);
    }

    fn rename_path(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        let content = self.contents.remove(from);
        let revisions = self.revisions.remove(from);
        let known = self.known_paths.remove(from);
        self.contents.remove(to);
        self.revisions.remove(to);
        self.known_paths.remove(to);
        if let Some(content) = content {
            self.contents.insert(to.clone(), content);
        }
        if let Some(revisions) = revisions {
            self.revisions.insert(to.clone(), revisions);
        }
        if known {
            self.known_paths.insert(to.clone());
        }
    }

    fn remove_under_folder(&mut self, folder: &FolderPath) {
        let prefix = format!("{}/", folder.as_str());
        self.contents
            .retain(|path, _| !path.as_str().starts_with(&prefix));
        self.revisions
            .retain(|path, _| !path.as_str().starts_with(&prefix));
        self.known_paths
            .retain(|path| !path.as_str().starts_with(&prefix));
    }
}

fn decode_spreadsheet(bytes: Vec<u8>) -> LoadedSpreadsheet {
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => {
            let lossy = String::from_utf8_lossy(err.as_bytes()).into_owned();
            return LoadedSpreadsheet::Invalid {
                error: crate::spreadsheet::SpreadsheetParseError {
                    line: 1,
                    message: "file is not valid UTF-8".to_owned(),
                },
                text: lossy,
            };
        }
    };
    match Spreadsheet::parse(&text) {
        Ok(spreadsheet) => LoadedSpreadsheet::Valid(spreadsheet),
        Err(error) => LoadedSpreadsheet::Invalid { error, text },
    }
}

fn cached_state_used_ranges(state: &CachedSpreadsheetState) -> Vec<ChangedRange> {
    match state {
        CachedSpreadsheetState::Valid { spreadsheet } => spreadsheet
            .sheets
            .iter()
            .filter_map(|sheet| {
                sheet.used_range().map(|range| ChangedRange {
                    sheet: sheet.name.clone(),
                    range,
                })
            })
            .collect(),
        CachedSpreadsheetState::Invalid { .. } => Vec::new(),
    }
}

fn parse_generation(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|value| *value > 0)
}

fn read_stored_generation(root: &Path) -> Option<u32> {
    let rain_dir = root.join(".rain");
    [GENERATION_FILE, GENERATION_BACKUP_FILE]
        .iter()
        .filter_map(|name| fs::read_to_string(rain_dir.join(name)).ok())
        .filter_map(|raw| parse_generation(&raw))
        .max()
}

fn fallback_generation() -> u32 {
    let mut bytes = [0u8; 4];
    let random = if getrandom::fill(&mut bytes).is_ok() {
        u32::from_le_bytes(bytes)
    } else {
        0
    };
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    if seconds > 0 && seconds < u64::from(u32::MAX) {
        let headroom = u32::MAX - seconds as u32;
        if headroom > 1 {
            return seconds as u32 + 1 + (random % (headroom - 1));
        }
    }
    random.max(1)
}

fn write_generation_file(root: &Path, name: &str, generation: u32) -> Result<(), VaultError> {
    let rain_dir = root.join(".rain");
    fs::create_dir_all(&rain_dir)?;
    let path = rain_dir.join(name);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = rain_dir.join(format!(".rain-tmp-{}-{seq}", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(format!("{generation}\n").as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result?;
    Ok(())
}

fn take_next_generation(root: &Path) -> Result<u32, VaultError> {
    let next = match read_stored_generation(root) {
        Some(stored) => stored.checked_add(1).unwrap_or_else(fallback_generation),
        None => fallback_generation(),
    };
    write_generation_file(root, GENERATION_FILE, next)?;
    write_generation_file(root, GENERATION_BACKUP_FILE, next)?;
    Ok(next)
}

use crate::index::{PageSummary, SyncReport, TodoFilter, VaultIndex};
use crate::markdown::{parse_frontmatter, parse_markdown, serialize_markdown};
use crate::seed;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const SELF_WRITE_TTL: Duration = Duration::from_secs(5);

/// Result of an edit through the vault, including the first event's ranges.
#[derive(Clone, Debug, PartialEq)]
pub struct SpreadsheetEditReport {
    /// Reply returned to the caller (without the reverse batch when omitted).
    pub response: crate::spreadsheet::EditSpreadsheetResponse,
    /// Compact ranges covering the edited cells and structural moves at commit.
    pub touched_ranges: Vec<crate::spreadsheet::ChangedRange>,
    /// Structural change made by the edit, when any.
    pub structure: Option<crate::spreadsheet::StructureChange>,
}

/// Errors returned by vault storage and indexing operations.
#[derive(Debug, Error)]
pub enum VaultError {
    /// Domain validation error (for example an invalid [`PagePath`]).
    #[error(transparent)]
    Domain(#[from] DomainError),
    /// Filesystem I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite index error.
    #[error("index error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// JSON serialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Requested page or folder could not be found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Attempted to create or rename onto an existing page path.
    #[error("page already exists: {0}")]
    AlreadyExists(PagePath),
    /// Attempted to create a Spreadsheet at a path that already exists.
    #[error("spreadsheet already exists: {0}")]
    SpreadsheetAlreadyExists(SpreadsheetPath),
    /// Spreadsheet revision conflict on one or more cells or a structural change.
    #[error("revision conflict: current revision is {current_rev}: {reason}")]
    SpreadsheetConflict {
        /// Spreadsheet path.
        path: SpreadsheetPath,
        /// Current revision of the Spreadsheet.
        current_rev: SpreadsheetRevision,
        /// Cells the batch touched that changed since `base_rev`.
        cells: Vec<SheetCellRef>,
        /// Why the batch was refused.
        reason: String,
    },
    /// Result check (b) found cells whose results would change without a legitimate cause.
    #[error("{message}")]
    SpreadsheetResultChange {
        /// Spreadsheet path.
        path: SpreadsheetPath,
        /// Human-readable explanation naming up to five cells.
        message: String,
        /// Up to five changed cells with their old/new values and reasons.
        changes: Vec<ResultChange>,
        /// Total number of cells whose results would change.
        total: usize,
    },
    /// A malformed or newer-version Spreadsheet cannot be edited.
    #[error("spreadsheet is damaged: {message}")]
    SpreadsheetDamaged {
        /// Spreadsheet path.
        path: SpreadsheetPath,
        /// First parse problem or `line 0: ...`.
        message: String,
    },
    /// An Edit Batch failed validation; nothing was changed.
    #[error("{0}")]
    InvalidEdit(String),
    /// Attempted to create or rename onto an existing folder path.
    #[error("folder already exists: {0}")]
    FolderAlreadyExists(FolderPath),
    /// Invalid folder operation (e.g. moving a folder into one of its descendants).
    #[error("invalid folder operation: {0}")]
    InvalidFolderOp(String),
    /// Optimistic concurrency check failed because `base_rev` was stale.
    #[error("revision conflict: current revision is {current_rev}")]
    Conflict {
        /// Latest revision persisted in the vault.
        current_rev: PageRevision,
        /// Latest parsed page contents.
        current_page: Box<Page>,
    },
    /// Block index was out of range for the target page.
    #[error("block index {block_index} out of range in {path}")]
    InvalidBlockIndex {
        /// Target page path.
        path: PagePath,
        /// Requested zero-based block index.
        block_index: usize,
    },
    /// Referenced block is not a todo item.
    #[error("block index {block_index} in {path} is not a todo")]
    NotATodo {
        /// Target page path.
        path: PagePath,
        /// Requested zero-based block index.
        block_index: usize,
    },
    /// A date string was not strictly formatted as `YYYY-MM-DD`.
    #[error("invalid date '{0}': expected YYYY-MM-DD")]
    InvalidDate(String),
    /// A Trash item id was empty, hidden, or contained path separators.
    #[error("invalid trash id: {0}")]
    InvalidTrashId(String),
    /// An attachment exceeded the 20 MiB limit.
    #[error("attachment too large: {size_bytes} bytes exceeds the maximum of {max_bytes} bytes")]
    AttachmentTooLarge {
        /// Size of the rejected attachment in bytes.
        size_bytes: usize,
        /// Maximum allowed attachment size in bytes.
        max_bytes: usize,
    },
    /// An attachment name or path was invalid.
    #[error("invalid attachment: {0}")]
    InvalidAttachment(String),
    /// A Markdown folder import source or destination was rejected.
    #[error("invalid markdown import: {0}")]
    InvalidImport(String),
    /// Git snapshot or sync operation failed.
    #[error("{0}")]
    Git(String),
}

/// On-disk envelope for saved database views in `.rain/views.json`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct ViewsFile {
    #[serde(default)]
    views: Vec<SavedView>,
}

/// On-disk history snapshot payload for one Page version.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct StoredPageSnapshot {
    id: String,
    path: PagePath,
    timestamp: String,
    source: ActivitySource,
    summary: String,
    bytes: usize,
    content: String,
}

impl StoredPageSnapshot {
    fn summary(&self) -> PageSnapshotSummary {
        PageSnapshotSummary {
            id: self.id.clone(),
            path: self.path.clone(),
            timestamp: self.timestamp.clone(),
            source: self.source,
            summary: self.summary.clone(),
            bytes: self.bytes,
        }
    }
}

/// Metadata recorded for one item in `.rain/trash.json`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct TrashManifestEntry {
    kind: TrashItemKind,
    original_path: String,
    title: String,
    deleted_at: String,
}

/// A Spreadsheet snapshot and revision prepared for export.
pub struct PreparedSpreadsheetExport {
    path: SpreadsheetPath,
    rev: SpreadsheetRevision,
    spreadsheet: Arc<Spreadsheet>,
    digest: CalcDigest,
    validator: crate::spreadsheet::Validator,
    calculations: Arc<SpreadsheetCalculations>,
}

/// Outcome of running a prepared Spreadsheet export.
pub enum PreparedSpreadsheetExportOutcome {
    /// Exported bytes and report from one revision.
    Exported(ExportedSpreadsheet),
    /// The file changed during calculation; discard and prepare again.
    FileChanged,
}

impl PreparedSpreadsheetExport {
    /// Revision of the snapshot being exported.
    #[must_use]
    pub fn rev(&self) -> SpreadsheetRevision {
        self.rev
    }

    /// Calculates results and exports outside the vault lock.
    pub fn export(
        self,
        format: ExportFormat,
        sheet: Option<&str>,
    ) -> Result<PreparedSpreadsheetExportOutcome, VaultError> {
        self.export_with_options(format, sheet, &ExportOptions::default(), None)
    }

    /// Calculates results and exports with options and optional cancellation.
    pub fn export_with_options(
        self,
        format: ExportFormat,
        sheet: Option<&str>,
        options: &ExportOptions,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<PreparedSpreadsheetExportOutcome, VaultError> {
        let (timeout, timezone) = self.calculations.export_settings();
        let results = match crate::spreadsheet::export::results::calculate_in_worker_cancellable(
            Arc::clone(&self.spreadsheet),
            timezone,
            timeout,
            Arc::clone(&self.validator),
            self.digest,
            cancel,
        ) {
            Ok(Some(results)) => results,
            Ok(None) => return Ok(PreparedSpreadsheetExportOutcome::FileChanged),
            Err(message) if message == crate::spreadsheet::export::EXPORT_INTERRUPTED => {
                return Err(VaultError::InvalidEdit(message));
            }
            Err(message) => ExportResults::failed(message),
        };
        let mut output = match format {
            ExportFormat::Xlsx => export_xlsx(&self.spreadsheet, &results),
            ExportFormat::Csv => {
                export_csv_with_options(&self.spreadsheet, &results, sheet, options)
            }
        }
        .map_err(|error| {
            VaultError::InvalidEdit(format!("cannot export {}: {}", self.path, error.message))
        })?;
        output.rev = Some(self.rev.value());
        Ok(PreparedSpreadsheetExportOutcome::Exported(output))
    }
}

/// Short-lived cache of SHA-256 content hashes written by Rain itself so the
/// filesystem watcher suppresses echo events from Rain's own writes/deletes.
#[derive(Default)]
pub struct SelfWriteCache {
    entries: HashMap<String, (Option<[u8; 32]>, Instant)>,
}

impl SelfWriteCache {
    /// Creates an empty [`SelfWriteCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a write of `bytes` to a Page path.
    pub fn record_write(&mut self, path: &PagePath, bytes: &[u8]) {
        self.record(path.as_str(), bytes);
    }

    /// Records a deletion of a Page path.
    pub fn record_delete(&mut self, path: &PagePath) {
        self.record_deleted(path.as_str());
    }

    /// Records a write of `bytes` to a Spreadsheet path.
    pub fn record_spreadsheet_write(&mut self, path: &SpreadsheetPath, bytes: &[u8]) {
        self.record(path.as_str(), bytes);
    }

    /// Records a deletion of a Spreadsheet path.
    pub fn record_spreadsheet_delete(&mut self, path: &SpreadsheetPath) {
        self.record_deleted(path.as_str());
    }

    fn record(&mut self, key: &str, bytes: &[u8]) {
        self.prune_expired();
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let now = Instant::now();
        self.entries.insert(key.to_owned(), (Some(digest), now));
        self.update_case_variants(key, Some(digest), now);
    }

    fn record_deleted(&mut self, key: &str) {
        self.prune_expired();
        let now = Instant::now();
        self.entries.insert(key.to_owned(), (None, now));
        self.update_case_variants(key, None, now);
    }

    fn update_case_variants(&mut self, key: &str, digest: Option<[u8; 32]>, now: Instant) {
        for (existing, entry) in &mut self.entries {
            if existing != key && existing.eq_ignore_ascii_case(key) {
                *entry = (digest, now);
            }
        }
    }

    /// Returns `true` when the current on-disk state of a Page path matches a recent self-write/delete.
    pub fn matches_file(&mut self, vault_root: &Path, path: &PagePath) -> bool {
        self.matches_key(vault_root, path.as_str(), path.to_relative_path())
    }

    /// Returns `true` when the current on-disk state of a Spreadsheet path matches a recent self-write/delete.
    pub fn matches_spreadsheet_file(&mut self, vault_root: &Path, path: &SpreadsheetPath) -> bool {
        self.matches_key(vault_root, path.as_str(), path.to_relative_path())
    }

    fn matches_key(&mut self, vault_root: &Path, key: &str, relative: &Path) -> bool {
        self.prune_expired();
        let Some((expected, _)) = self.entries.get(key) else {
            return false;
        };
        let abs = vault_root.join(relative);
        match expected {
            Some(expected_hash) => match fs::read(&abs) {
                Ok(bytes) => {
                    let actual: [u8; 32] = Sha256::digest(&bytes).into();
                    &actual == expected_hash
                }
                Err(_) => false,
            },
            None => !abs.exists(),
        }
    }

    fn prune_expired(&mut self) {
        let now = Instant::now();
        self.entries
            .retain(|_, (_, ts)| now.saturating_duration_since(*ts) <= SELF_WRITE_TTL);
    }
}

/// Snapshot taken under the vault lock for an edit checked outside it.
pub struct PreparedEditSnapshot {
    path: SpreadsheetPath,
    old_rev: SpreadsheetRevision,
    old_digest: CalcDigest,
    old_spreadsheet: Arc<Spreadsheet>,
    calculations: Arc<SpreadsheetCalculations>,
    origin: Option<String>,
    fault_drop_condfmt_on_structure: bool,
}

/// An edit whose reference and result checks have run and that is ready to commit.
pub struct CheckedSpreadsheetEdit {
    path: SpreadsheetPath,
    old_rev: SpreadsheetRevision,
    old_digest: CalcDigest,
    old_spreadsheet: Arc<Spreadsheet>,
    origin: Option<String>,
    updated: Spreadsheet,
    applied: AppliedEdit,
    new_bytes: Vec<u8>,
    new_digest: CalcDigest,
    structure_ranges: Vec<ChangedRange>,
    precomputed: Option<PrecomputedStructural>,
    skip_calculation_reason: Option<String>,
    results_compared: bool,
    comparison_problem: Option<String>,
    requires_full_reindex: bool,
}

impl PreparedEditSnapshot {
    /// Applies the batch to a copy and runs both checks outside the vault lock.
    pub fn prepare_and_check(
        self,
        batch: &EditBatch,
    ) -> Result<CheckedSpreadsheetEdit, VaultError> {
        let mut updated = (*self.old_spreadsheet).clone();
        let calculations = Arc::clone(&self.calculations);
        let mut planner = |spreadsheet: &crate::spreadsheet::Spreadsheet, op: &EditOp| {
            calculations.plan_sort_with_timeout(spreadsheet, op)
        };
        let mut applied = updated
            .apply_edit_in_place_with(&batch.ops, &mut planner)
            .map_err(|error| {
                let message = error.to_string();
                if message.starts_with("restore references missing") {
                    VaultError::SpreadsheetConflict {
                        path: self.path.clone(),
                        current_rev: self.old_rev,
                        cells: Vec::new(),
                        reason: message,
                    }
                } else {
                    VaultError::InvalidEdit(message)
                }
            })?;
        #[derive(serde::Serialize)]
        struct ReversePreview<'a> {
            base_rev: SpreadsheetRevision,
            ops: &'a [EditOp],
        }
        let reverse_size = serde_json::to_vec(&ReversePreview {
            base_rev: SpreadsheetRevision::new(9_007_199_254_740_991),
            ops: &applied.reverse_ops,
        })?
        .len();
        if reverse_size > MAX_EDIT_BODY_BYTES {
            return Err(VaultError::InvalidEdit(format!(
                "this edit cannot be undone in one batch: its reversal is about {reverse_size} bytes, larger than the {} MB limit; it should be done in parts",
                MAX_EDIT_BODY_BYTES / (1024 * 1024)
            )));
        }
        // The server builds reversals; make sure applying one would restore the
        // earlier Spreadsheet exactly before replying or saving.
        if applied.reverse_ops.is_empty() {
            if updated != *self.old_spreadsheet {
                return Err(VaultError::InvalidEdit(
                    "edit refused: its reversing batch would not restore the earlier contents exactly"
                        .to_owned(),
                ));
            }
        } else {
            let mut restored = updated.clone();
            let reversed = restored.apply_edit_in_place(&applied.reverse_ops).is_ok()
                && restored == *self.old_spreadsheet;
            if !reversed {
                return Err(VaultError::InvalidEdit(
                    "edit refused: its reversing batch would not restore the earlier contents exactly"
                        .to_owned(),
                ));
            }
        }
        for check in &applied.structural_checks {
            verify_formula_references(
                &check.before,
                &check.after,
                &check.movement,
                &check.restored_formulas,
            )
            .map_err(|error| VaultError::InvalidEdit(error.to_string()))?;
        }
        let checks = std::mem::take(&mut applied.structural_checks);
        let mut results_compared = true;
        let mut comparison_problem = None;
        let mut precomputed = None;
        let mut skip_calculation_reason = None;
        for check in checks {
            let is_final = check.is_final;
            let old_digest = if check.reuse_loaded_engine {
                Some(self.old_digest)
            } else {
                None
            };
            let outcome = self.calculations.check_structural_edit(
                old_digest,
                Arc::new(check.before),
                Arc::new(check.after),
                check.movement,
                check.rewrites,
                check.restored_formulas,
                check.restored_cells,
            );
            if let Some(refusal) = outcome.refusal {
                if batch.allow_changed_results {
                    // Reference check (a) has already passed; the caller accepts
                    // result check (b) changes for this batch.
                } else {
                    return Err(VaultError::SpreadsheetResultChange {
                        path: self.path.clone(),
                        message: refusal.message,
                        changes: refusal.changes,
                        total: refusal.total,
                    });
                }
            }
            if !outcome.compared {
                results_compared = false;
                let reason = outcome
                    .problem
                    .unwrap_or_else(|| "calculation unavailable".to_owned());
                if comparison_problem.is_none() {
                    comparison_problem = Some(format!("results were not compared: {reason}"));
                }
                if is_final {
                    skip_calculation_reason = Some(format!("Results were not compared: {reason}"));
                }
            } else if is_final
                && let (Some(after_engine), Some(changed)) = (outcome.after_engine, outcome.changed)
            {
                precomputed = Some(PrecomputedStructural {
                    after_engine,
                    changed,
                });
            }
        }
        let structure_ranges = applied
            .structure
            .as_ref()
            .map(|structure| {
                structural_changed_ranges(
                    &self.old_spreadsheet,
                    &updated,
                    structure,
                    &applied.structure_cells,
                )
            })
            .unwrap_or_default();
        if self.fault_drop_condfmt_on_structure && applied.structure.is_some() {
            for sheet in &mut updated.sheets {
                sheet.conditional_formats.clear();
            }
        }
        let new_bytes = updated.to_text().into_bytes();
        let new_digest: CalcDigest = Sha256::digest(&new_bytes).into();
        Ok(CheckedSpreadsheetEdit {
            path: self.path,
            old_rev: self.old_rev,
            old_digest: self.old_digest,
            old_spreadsheet: self.old_spreadsheet,
            origin: self.origin,
            updated,
            applied,
            new_bytes,
            new_digest,
            structure_ranges,
            precomputed,
            skip_calculation_reason,
            results_compared,
            comparison_problem,
            requires_full_reindex: batch.requires_full_reindex(),
        })
    }
}

struct VaultLockGuard {
    file: File,
}

impl Drop for VaultLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Authoritative owner of a Markdown vault directory and its derived SQLite index.
pub struct Vault {
    root: PathBuf,
    index: VaultIndex,
    self_writes: Arc<Mutex<SelfWriteCache>>,
    spreadsheets: Mutex<Box<SpreadsheetStore>>,
    calculations: Arc<SpreadsheetCalculations>,
    take_generation_on_read: AtomicBool,
    activity_source: AtomicU8,
    fault_skip_spreadsheet_conflict: bool,
    fault_drop_spreadsheet_condfmt_on_structure: bool,
}

impl Vault {
    /// Opens an existing or empty vault directory, creating `.rain/` and syncing `.rain/index.db`.
    ///
    /// Spreadsheet stored contents and names are indexed before returning. Displayed
    /// results are calculated with a short budget so hostile formulas cannot stall
    /// offline commands; any unfinished display index is completed by the server.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, VaultError> {
        let mut vault = Self::open_internal(root, true)?;
        vault.sync_pending_spreadsheets(None, Some(Duration::from_millis(100)), true)?;
        Ok(vault)
    }

    /// Opens a vault without parsing Spreadsheet cells, for server startup so large
    /// Spreadsheets cannot block opening Pages. A background indexer fills them in.
    pub fn open_deferred_spreadsheets(root: impl AsRef<Path>) -> Result<Self, VaultError> {
        Self::open_internal(root, false)
    }

    fn open_internal(root: impl AsRef<Path>, _sync: bool) -> Result<Self, VaultError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        let rain_dir = root.join(".rain");
        fs::create_dir_all(&rain_dir)?;

        let db_path = rain_dir.join("index.db");
        let (mut index, _rebuilt) = VaultIndex::open(&db_path)?;
        index.sync_vault(&root)?;
        let mut initial_paths = Vec::new();
        collect_spreadsheet_paths(&root, &root, &mut initial_paths)?;
        let known_paths = initial_paths.into_iter().collect();

        Ok(Self {
            root,
            index,
            self_writes: Arc::new(Mutex::new(SelfWriteCache::new())),
            spreadsheets: Mutex::new(Box::new(SpreadsheetStore::new(known_paths))),
            calculations: Arc::new(SpreadsheetCalculations::default()),
            take_generation_on_read: AtomicBool::new(true),
            activity_source: AtomicU8::new(ActivitySource::Unknown.to_u8()),
            fault_skip_spreadsheet_conflict: false,
            fault_drop_spreadsheet_condfmt_on_structure: false,
        })
    }

    /// Indexes pending Spreadsheets synchronously, optionally only files at most `max_bytes`.
    pub fn sync_pending_spreadsheets(
        &mut self,
        max_bytes: Option<u64>,
        display_budget: Option<Duration>,
        calculate_display: bool,
    ) -> Result<usize, VaultError> {
        let paths = self.index.pending_spreadsheet_paths()?;
        let mut done = 0usize;
        for path in paths {
            let abs = self.root.join(path.to_relative_path());
            let Ok(meta) = fs::metadata(&abs) else {
                continue;
            };
            if let Some(limit) = max_bytes
                && meta.len() > limit
            {
                continue;
            }
            self.index_spreadsheet_sync(&path, display_budget, calculate_display)?;
            done += 1;
        }
        Ok(done)
    }

    fn index_spreadsheet_sync(
        &mut self,
        path: &SpreadsheetPath,
        display_budget: Option<Duration>,
        calculate_display: bool,
    ) -> Result<(), VaultError> {
        let abs = self.root.join(path.to_relative_path());
        let meta = fs::metadata(&abs)?;
        let (mtime_ns, size_bytes) = stat_tuple(&meta);
        let bytes = fs::read(&abs)?;
        let digest_bytes: CalcDigest = Sha256::digest(&bytes).into();
        let digest_hex = hex::encode(digest_bytes);
        let title = path.file_stem().to_owned();
        let text = String::from_utf8(bytes).unwrap_or_default();
        let parsed = if text.is_empty() {
            None
        } else {
            Spreadsheet::parse(&text).ok()
        };
        let (sheet_names, rows) = match &parsed {
            Some(spreadsheet) => {
                let (names, rows) = index_sheets_from_spreadsheet(spreadsheet);
                (names, rows)
            }
            None => (Vec::new(), Vec::new()),
        };
        if !self.index.write_spreadsheet_stored_full(
            path,
            &title,
            &SpreadsheetFileStamp {
                digest: digest_hex.clone(),
                mtime_ns,
                size_bytes,
            },
            &sheet_names,
            &rows,
        )? {
            return Ok(());
        }
        if !calculate_display {
            return Ok(());
        }
        let Some(spreadsheet) = parsed else {
            let _ = self
                .index
                .apply_spreadsheet_displayed_updates(path, &digest_hex, &[], true)?;
            return Ok(());
        };
        let validator = file_validator(abs);
        let snapshot = SpreadsheetDisplaySnapshot {
            path: path.clone(),
            digest: digest_bytes,
            spreadsheet: Arc::new(spreadsheet),
            validator,
        };
        let outcome = if let Some(budget) = display_budget {
            // Keep offline discovery from seeding the vault's shared engine cache
            // or changing the configured timeout observed by later reads/tests.
            let local = SpreadsheetCalculations::default();
            local.set_timeout(budget);
            local.calculate_index_cells(&snapshot, &IndexCalcMode::All)
        } else {
            self.calculations
                .calculate_index_cells(&snapshot, &IndexCalcMode::All)
        };
        match outcome {
            IndexCalcOutcome::Cells(updates) => {
                self.index.apply_spreadsheet_displayed_updates(
                    path,
                    &digest_hex,
                    &updates,
                    true,
                )?;
            }
            IndexCalcOutcome::Failed => {
                self.index
                    .apply_spreadsheet_displayed_updates(path, &digest_hex, &[], true)?;
            }
            IndexCalcOutcome::FileChanged => {}
        }
        Ok(())
    }

    /// Starts the background Spreadsheet indexer for pending files and live updates.
    pub fn start_spreadsheet_indexer(
        &self,
        hold: Option<SpreadsheetIndexHold>,
    ) -> Result<SpreadsheetIndexer, VaultError> {
        let mut pending: BTreeSet<SpreadsheetPath> = self
            .index
            .pending_spreadsheet_paths()?
            .into_iter()
            .collect();
        let mut paths = Vec::new();
        collect_spreadsheet_paths(&self.root, &self.root, &mut paths)?;
        for path in paths {
            let Ok(bytes) = fs::read(self.root.join(path.to_relative_path())) else {
                continue;
            };
            let digest = hex::encode(Sha256::digest(&bytes));
            if self.index.spreadsheet_digest(&path)? != Some(digest) {
                pending.insert(path);
            }
        }
        let pending: Vec<SpreadsheetPath> = pending.into_iter().collect();
        let index_calculations = Arc::new(self.calculations.fork());
        SpreadsheetIndexer::start(
            self.root.clone(),
            self.root.join(".rain").join("index.db"),
            index_calculations,
            pending,
            hold,
        )
    }

    /// Schedules a full background index of one Spreadsheet whose stored rows are missing.
    pub fn spreadsheet_needs_full_index(&self, path: &SpreadsheetPath) -> Result<bool, VaultError> {
        Ok(self.index.spreadsheet_stored_indexed(path)? == Some(false))
    }

    /// Test-only fault switch used by rain-tear planted-bug verification.
    pub fn set_fault_skip_spreadsheet_conflict(&mut self, skip: bool) {
        self.fault_skip_spreadsheet_conflict = skip;
    }

    /// Fault injection for rain-tear planted-bug verification.
    pub fn set_fault_drop_spreadsheet_condfmt_on_structure(&mut self, drop: bool) {
        self.fault_drop_spreadsheet_condfmt_on_structure = drop;
    }

    /// Makes revision reads use the stored generation without taking a new one.
    ///
    /// Offline read-only CLI commands use this so polling them never consumes
    /// generations. Writes still take a generation as usual.
    pub fn set_read_only_revisions(&self, read_only: bool) {
        self.take_generation_on_read
            .store(!read_only, Ordering::SeqCst);
    }

    fn prepare_revisions(&self, take_generation: bool, lock_held: bool) -> Result<(), VaultError> {
        let take = take_generation || self.take_generation_on_read.load(Ordering::SeqCst);
        {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let needs_new = match store.generation {
                None if take => true,
                None => {
                    store.generation = Some(
                        read_stored_generation(&self.root).unwrap_or_else(fallback_generation),
                    );
                    store.counter = 0;
                    return Ok(());
                }
                Some(_) if store.counter >= MAX_REVISION_COUNTER => {
                    if !take {
                        store.counter = 0;
                        return Ok(());
                    }
                    true
                }
                Some(_) => false,
            };
            if !needs_new {
                return Ok(());
            }
        }
        let _guard = if lock_held {
            None
        } else {
            Some(self.acquire_lock()?)
        };
        let mut store = self
            .spreadsheets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(_generation) = store.generation
            && store.counter < MAX_REVISION_COUNTER
        {
            return Ok(());
        }
        let next = take_next_generation(&self.root)?;
        store.generation = Some(next);
        store.counter = 0;
        Ok(())
    }

    /// Seeds the starter 3-page vault if `root` contains no `.md` files, then opens it.
    pub fn open_or_seed(root: impl AsRef<Path>) -> Result<Self, VaultError> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        seed::seed_starter_vault(root)?;
        Self::open(root)
    }

    /// Seeds when empty, then opens with deferred Spreadsheet indexing for server startup.
    pub fn open_or_seed_deferred_spreadsheets(root: impl AsRef<Path>) -> Result<Self, VaultError> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        seed::seed_starter_vault(root)?;
        Self::open_deferred_spreadsheets(root)
    }

    /// Returns the vault root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Sets the activity source attributed to subsequent Vault mutations.
    pub fn set_activity_source(&self, source: ActivitySource) {
        self.activity_source
            .store(source.to_u8(), Ordering::Relaxed);
    }

    /// Returns the activity source attributed to Vault mutations.
    #[must_use]
    pub fn activity_source(&self) -> ActivitySource {
        ActivitySource::from_u8(self.activity_source.load(Ordering::Relaxed))
    }

    fn activity_log_path(&self) -> PathBuf {
        self.root.join(".rain").join("activity.jsonl")
    }

    fn page_history_dir(&self, path: &PagePath) -> PathBuf {
        self.root
            .join(".rain")
            .join("history")
            .join(page_history_key(path))
    }

    /// Appends one entry to `.rain/activity.jsonl`, trimming the log to
    /// [`MAX_ACTIVITY_ENTRIES`] newest entries (`0600` on Unix).
    pub fn record_activity(
        &self,
        source: ActivitySource,
        action: &str,
        path: &str,
        summary: &str,
        snapshot_id: Option<String>,
    ) {
        self.append_activity(&[ActivityEntry {
            id: new_activity_id(),
            timestamp: Utc::now().to_rfc3339(),
            source,
            action: action.to_owned(),
            path: path.to_owned(),
            summary: summary.to_owned(),
            snapshot_id,
        }]);
    }

    /// Every write replaces and syncs the whole log, so a burst must append its entries together.
    fn append_activity(&self, entries: &[ActivityEntry]) {
        let new_lines: Vec<String> = entries
            .iter()
            .filter_map(|entry| serde_json::to_string(entry).ok())
            .collect();
        if new_lines.is_empty() {
            return;
        }
        let log_path = self.activity_log_path();
        let mut lines: Vec<String> = fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        lines.extend(new_lines);
        if lines.len() > MAX_ACTIVITY_ENTRIES {
            let drop_count = lines.len() - MAX_ACTIVITY_ENTRIES;
            lines.drain(0..drop_count);
        }
        let mut body = lines.join("\n");
        body.push('\n');
        let _ = fs::create_dir_all(self.root.join(".rain"));
        let _ = crate::atomic::write_atomic(&log_path, body.as_bytes(), "activity", Some(0o600));
    }

    /// Returns the newest activity entries first, at most `limit`.
    #[must_use]
    pub fn list_activity(&self, limit: usize) -> Vec<ActivityEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let raw = fs::read_to_string(self.activity_log_path()).unwrap_or_default();
        let mut entries: Vec<ActivityEntry> = raw
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        entries.reverse();
        entries.truncate(limit);
        entries
    }

    /// Captures the current raw Markdown of `path` as a history snapshot.
    ///
    /// Returns the new snapshot id, or `None` when the page is missing, unreadable,
    /// or identical to the most recent stored snapshot.
    pub fn capture_page_snapshot(
        &self,
        path: &PagePath,
        source: ActivitySource,
        summary: &str,
    ) -> Option<String> {
        let content = fs::read_to_string(self.abs_path(path)).ok()?;
        if let Some(latest) = self.list_page_history(path).into_iter().next()
            && let Ok(stored) = self.read_page_snapshot(path, &latest.id)
            && stored.content == content
        {
            return None;
        }
        let id = new_snapshot_id();
        let stored = StoredPageSnapshot {
            id: id.clone(),
            path: path.clone(),
            timestamp: Utc::now().to_rfc3339(),
            source,
            summary: summary.to_owned(),
            bytes: content.len(),
            content,
        };
        let dir = self.page_history_dir(path);
        fs::create_dir_all(&dir).ok()?;
        let json = serde_json::to_vec(&stored).ok()?;
        let file = dir.join(format!("{id}.json"));
        crate::atomic::write_atomic(&file, &json, "snapshot", Some(0o600)).ok()?;
        for old in self
            .list_page_history(path)
            .into_iter()
            .skip(MAX_SNAPSHOTS_PER_PAGE)
        {
            let _ = fs::remove_file(dir.join(format!("{}.json", old.id)));
        }
        Some(id)
    }

    fn read_page_snapshot(
        &self,
        path: &PagePath,
        snapshot_id: &str,
    ) -> Result<StoredPageSnapshot, VaultError> {
        if snapshot_id.is_empty()
            || !snapshot_id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return Err(VaultError::NotFound(format!(
                "invalid snapshot id: {snapshot_id}"
            )));
        }
        let file = self
            .page_history_dir(path)
            .join(format!("{snapshot_id}.json"));
        if !file.is_file() {
            return Err(VaultError::NotFound(format!(
                "snapshot {snapshot_id} for {path}"
            )));
        }
        let raw = fs::read_to_string(&file)?;
        let stored: StoredPageSnapshot = serde_json::from_str(&raw)?;
        if stored.path != *path {
            return Err(VaultError::NotFound(format!(
                "snapshot {snapshot_id} for {path}"
            )));
        }
        Ok(stored)
    }

    /// Lists stored Page snapshots newest first.
    #[must_use]
    pub fn list_page_history(&self, path: &PagePath) -> Vec<PageSnapshotSummary> {
        let dir = self.page_history_dir(path);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let file = entry.path();
            if file.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&file) else {
                continue;
            };
            let Ok(stored) = serde_json::from_str::<StoredPageSnapshot>(&raw) else {
                continue;
            };
            if stored.path == *path {
                out.push(stored.summary());
            }
        }
        out.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
        out
    }

    /// Computes the unified line diff from a stored snapshot to the current page on disk.
    pub fn diff_page_snapshot(
        &self,
        path: &PagePath,
        snapshot_id: &str,
    ) -> Result<PageHistoryDiff, VaultError> {
        let stored = self.read_page_snapshot(path, snapshot_id)?;
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        let current = fs::read_to_string(&abs)?;
        let lines = compute_line_diff(&stored.content, &current);
        let added_lines = lines
            .iter()
            .filter(|line| line.kind == DiffLineKind::Added)
            .count();
        let removed_lines = lines
            .iter()
            .filter(|line| line.kind == DiffLineKind::Removed)
            .count();
        Ok(PageHistoryDiff {
            snapshot: stored.summary(),
            added_lines,
            removed_lines,
            lines,
        })
    }

    /// Restores `path` to the raw Markdown stored in `snapshot_id`.
    ///
    /// Captures the current page first so the restore itself is undoable, re-indexes
    /// the page, records a `page.restored` activity entry, and returns the restored Page.
    pub fn restore_page_snapshot(
        &mut self,
        path: &PagePath,
        snapshot_id: &str,
        source: ActivitySource,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let stored = self.read_page_snapshot(path, snapshot_id)?;
        let abs = self.abs_path(path);
        if abs.exists() {
            let _ = self.capture_page_snapshot(path, source, "Before restore");
        }
        let next_rev = if abs.exists() {
            self.check_base_rev_existing(path, None)?
        } else {
            PageRevision::new(1)
        };
        self.write_atomic(path, stored.content.as_bytes())?;
        let page = self.index.reindex_file(&self.root, path, Some(next_rev))?;
        self.record_activity(
            source,
            "page.restored",
            path.as_str(),
            &format!("Restored version from {}", stored.timestamp),
            Some(snapshot_id.to_owned()),
        );
        Ok(page)
    }

    fn read_spreadsheet_bytes(&self, path: &SpreadsheetPath) -> Result<Vec<u8>, VaultError> {
        let abs = self.root.join(path.to_relative_path());
        match fs::read(&abs) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(VaultError::NotFound(path.to_string()))
            }
            Err(e) => Err(VaultError::Io(e)),
        }
    }

    /// Lists all `.sheet` files in the vault (including malformed/newer ones) sorted by path.
    pub fn list_spreadsheets(&self) -> Result<Vec<SpreadsheetSummary>, VaultError> {
        self.list_spreadsheets_in(None)
    }

    /// Lists `.sheet` files, optionally restricted to a folder and its descendants.
    pub fn list_spreadsheets_in(
        &self,
        folder: Option<&str>,
    ) -> Result<Vec<SpreadsheetSummary>, VaultError> {
        let folder_prefix = folder.and_then(|f| {
            let trimmed = f.trim().trim_matches('/');
            (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
        });
        let mut paths = Vec::new();
        collect_spreadsheet_paths(&self.root, &self.root, &mut paths)?;
        paths.sort();
        paths.dedup();
        if let Some(prefix) = &folder_prefix {
            paths.retain(|path| path.as_str().starts_with(prefix));
        }
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        self.prepare_revisions(false, false)?;
        let mut summaries = Vec::with_capacity(paths.len());
        for path in paths {
            let bytes = self.read_spreadsheet_bytes(&path)?;
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = store.touch_and_update(&path, &bytes)?;
            let Some(content) = store.contents.get(&path) else {
                continue;
            };
            let rev = outcome.rev;
            let summary = match &content.state {
                CachedSpreadsheetState::Valid { spreadsheet } => SpreadsheetSummary {
                    path: path.clone(),
                    rev,
                    sheets: spreadsheet.sheet_names(),
                    problem: None,
                },
                CachedSpreadsheetState::Invalid { error, .. } => SpreadsheetSummary {
                    path: path.clone(),
                    rev,
                    sheets: Vec::new(),
                    problem: Some(error.clone()),
                },
            };
            summaries.push(summary);
        }
        Ok(summaries)
    }

    /// Counts `.sheet` files without parsing or allocating revisions.
    pub fn count_spreadsheets(&self) -> Result<usize, VaultError> {
        let mut paths = Vec::new();
        collect_spreadsheet_paths(&self.root, &self.root, &mut paths)?;
        paths.sort();
        paths.dedup();
        Ok(paths.len())
    }

    /// Returns whether `path` still holds `rev` in the revision store.
    ///
    /// Used after a calculation completes to avoid publishing an event for a
    /// Spreadsheet that was renamed or deleted while the calculation ran.
    #[must_use]
    pub fn spreadsheet_rev_is_current(
        &self,
        path: &SpreadsheetPath,
        rev: SpreadsheetRevision,
    ) -> bool {
        let store = self
            .spreadsheets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store
            .revisions
            .get(path)
            .is_some_and(|record| record.rev == rev)
    }

    /// Renames or moves a Spreadsheet, preserving its revision and history at the new path.
    pub fn rename_spreadsheet(
        &mut self,
        from: &SpreadsheetPath,
        to: &SpreadsheetPath,
        base_rev: Option<SpreadsheetRevision>,
    ) -> Result<SpreadsheetSummary, VaultError> {
        let _lock = self.acquire_lock()?;
        let from_abs = self.root.join(from.to_relative_path());
        let to_abs = self.root.join(to.to_relative_path());
        if !from_abs.is_file() {
            return Err(VaultError::NotFound(from.to_string()));
        }
        let same_file = from == to || (to_abs.exists() && same_file_on_disk(&from_abs, &to_abs));
        if to_abs.exists() && from != to && !same_file {
            return Err(VaultError::SpreadsheetAlreadyExists(to.clone()));
        }
        self.prepare_revisions(true, true)?;
        let bytes = fs::read(&from_abs)?;
        let meta = fs::metadata(&from_abs)?;
        let (mtime_ns, size_bytes) = stat_tuple(&meta);
        self.index
            .ensure_spreadsheet_shell(from, mtime_ns, size_bytes)?;
        let before_candidates = self.index.load_link_candidates()?;
        let incoming_sources: HashSet<PagePath> = self
            .index
            .backlinks_to(&VaultItemPath::Spreadsheet(from.clone()))?
            .into_iter()
            .map(|b| b.source_path)
            .collect();
        let rev = {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = store.touch_and_update(from, &bytes)?;
            if let Some(expected) = base_rev
                && expected != outcome.rev
            {
                return Err(VaultError::SpreadsheetConflict {
                    path: from.clone(),
                    current_rev: outcome.rev,
                    cells: Vec::new(),
                    reason: "the Spreadsheet changed since the base revision".to_owned(),
                });
            }
            outcome.rev
        };

        if from != to {
            if let Some(parent) = to_abs.parent() {
                fs::create_dir_all(parent)?;
            }
            let case_only = same_file;
            // Keep the case-only rename out of the watcher as an outside delete/create.
            let same_name_after = case_only && from_abs.exists();
            fs::rename(&from_abs, &to_abs)?;
            if let Ok(mut cache) = self.self_writes.lock() {
                if same_name_after || from_abs.exists() {
                    cache.record_spreadsheet_write(from, &bytes);
                } else {
                    cache.record_spreadsheet_delete(from);
                }
                cache.record_spreadsheet_write(to, &bytes);
            }
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.rename_path(from, to);
        }

        if from != to {
            self.index
                .rename_spreadsheet_index(from, to, to.file_stem())?;
            let after_candidates = self.index.load_link_candidates()?;
            let renames = vec![(
                VaultItemPath::Spreadsheet(from.clone()),
                VaultItemPath::Spreadsheet(to.clone()),
            )];
            for source in incoming_sources {
                self.rewrite_source_page(&source, &renames, &before_candidates, &after_candidates)?;
            }
        }

        let store = self
            .spreadsheets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(content) = store.contents.get(to) else {
            return Err(VaultError::NotFound(to.to_string()));
        };
        let summary = match &content.state {
            CachedSpreadsheetState::Valid { spreadsheet } => SpreadsheetSummary {
                path: to.clone(),
                rev,
                sheets: spreadsheet.sheet_names(),
                problem: None,
            },
            CachedSpreadsheetState::Invalid { error, .. } => SpreadsheetSummary {
                path: to.clone(),
                rev,
                sheets: Vec::new(),
                problem: Some(error.clone()),
            },
        };
        Ok(summary)
    }

    /// Deletes a Spreadsheet. Moves the raw file (even a damaged one) to Trash by default.
    pub fn delete_spreadsheet(
        &mut self,
        path: &SpreadsheetPath,
        permanent: bool,
    ) -> Result<(), VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.root.join(path.to_relative_path());
        if !abs.is_file() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        if permanent {
            if let Ok(mut cache) = self.self_writes.lock() {
                cache.record_spreadsheet_delete(path);
            }
            fs::remove_file(&abs)?;
        } else {
            let trash_dir = self.root.join(".rain").join("trash");
            fs::create_dir_all(&trash_dir)?;
            let now = Utc::now();
            let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
            let deleted_at = now.to_rfc3339();
            let dest = trash_destination(&trash_dir, &stamp, path.as_str(), ".sheet");
            if let Ok(mut cache) = self.self_writes.lock() {
                cache.record_spreadsheet_delete(path);
            }
            fs::rename(&abs, &dest)?;
            let id = trash_filename(&dest);
            self.add_trash_manifest_entries(vec![(
                id,
                TrashManifestEntry {
                    kind: TrashItemKind::Spreadsheet,
                    original_path: path.as_str().to_owned(),
                    title: path.file_stem().to_owned(),
                    deleted_at,
                },
            )])?;
        }
        let mut store = self
            .spreadsheets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.remove_path(path);
        drop(store);
        self.index.remove_spreadsheet_index(path)?;
        Ok(())
    }

    /// Creates a new Spreadsheet with one empty Sheet, refusing to overwrite an existing file.
    pub fn create_spreadsheet(
        &mut self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
    ) -> Result<crate::spreadsheet::CreateSpreadsheetResponse, VaultError> {
        let _lock = self.acquire_lock()?;
        self.prepare_revisions(true, true)?;
        let abs = self.root.join(path.to_relative_path());
        if fs::symlink_metadata(&abs).is_ok() {
            return Err(VaultError::SpreadsheetAlreadyExists(path.clone()));
        }
        let name = sheet_name.unwrap_or("Sheet1");
        if name.is_empty() || name.trim() != name {
            return Err(VaultError::InvalidEdit(
                "sheet name cannot be empty or have leading/trailing whitespace".to_owned(),
            ));
        }
        if name.chars().any(char::is_control) {
            return Err(VaultError::InvalidEdit(
                "sheet name cannot contain control characters".to_owned(),
            ));
        }
        let spreadsheet = Spreadsheet::new(vec![Sheet::new(name)]);
        self.install_new_spreadsheet(path, spreadsheet)
    }

    /// Creates a new Spreadsheet from imported `.sheet` text, refusing to overwrite.
    pub fn import_spreadsheet(
        &mut self,
        path: &SpreadsheetPath,
        text: &str,
    ) -> Result<crate::spreadsheet::CreateSpreadsheetResponse, VaultError> {
        if text.len() > crate::spreadsheet::import::MAX_IMPORT_TEXT_BYTES {
            return Err(VaultError::InvalidEdit(format!(
                "imported text is {} bytes; the import limit is {} bytes",
                text.len(),
                crate::spreadsheet::import::MAX_IMPORT_TEXT_BYTES
            )));
        }
        let spreadsheet = Spreadsheet::parse(text).map_err(|error| {
            VaultError::InvalidEdit(format!("imported spreadsheet is invalid: {error}"))
        })?;
        let _lock = self.acquire_lock()?;
        self.prepare_revisions(true, true)?;
        self.install_new_spreadsheet(path, spreadsheet)
    }

    fn install_new_spreadsheet(
        &mut self,
        path: &SpreadsheetPath,
        spreadsheet: Spreadsheet,
    ) -> Result<crate::spreadsheet::CreateSpreadsheetResponse, VaultError> {
        let abs = self.root.join(path.to_relative_path());
        if fs::symlink_metadata(&abs).is_ok() {
            return Err(VaultError::SpreadsheetAlreadyExists(path.clone()));
        }
        let sheet_names = spreadsheet.sheet_names();
        let bytes = spreadsheet.to_text().into_bytes();
        let digest: CalcDigest = Sha256::digest(&bytes).into();
        self.write_spreadsheet_atomic(path, &bytes)?;
        let meta = fs::metadata(&abs)?;
        let (mtime_ns, size_bytes) = stat_tuple(&meta);
        self.index.write_spreadsheet_created_shell(
            path,
            path.file_stem(),
            &SpreadsheetFileStamp {
                digest: hex::encode(digest),
                mtime_ns,
                size_bytes,
            },
            &sheet_names,
        )?;
        let rev = {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rev = store.allocate_rev()?;
            let tick = store.next_tick();
            let mut history = VecDeque::new();
            history.push_back((rev, Touched::All, None));
            store.revisions.insert(
                path.clone(),
                RevisionRecord {
                    digest,
                    rev,
                    history,
                    origin_latest: HashMap::from([(None, rev)]),
                    reported_outside_rev: None,
                },
            );
            store.contents.insert(
                path.clone(),
                CachedContent {
                    digest,
                    last_used: tick,
                    state: CachedSpreadsheetState::Valid {
                        spreadsheet: Arc::new(spreadsheet),
                    },
                },
            );
            store.known_paths.insert(path.clone());
            store.evict_contents();
            rev
        };
        Ok(crate::spreadsheet::CreateSpreadsheetResponse {
            path: path.clone(),
            rev,
        })
    }

    /// Takes a snapshot of the Spreadsheet and checks `base_rev` under the
    /// lock. Checks and rewriting happen afterwards outside the lock.
    pub fn begin_spreadsheet_edit(
        &mut self,
        path: &SpreadsheetPath,
        batch: &EditBatch,
    ) -> Result<PreparedEditSnapshot, VaultError> {
        self.cancel_spreadsheet_calculations(path);
        let _lock = self.acquire_lock()?;
        self.prepare_revisions(true, true)?;
        let bytes = self.read_spreadsheet_bytes(path)?;
        let touched_raw = batch.touched_cells();
        let conflict_regions = structural_conflict_regions(batch);
        let (old_spreadsheet, old_digest, old_rev) = {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = store.touch_and_update(path, &bytes)?;
            let Some(content) = store.contents.get(path) else {
                return Err(VaultError::NotFound(path.to_string()));
            };
            let Some(record) = store.revisions.get(path) else {
                return Err(VaultError::NotFound(path.to_string()));
            };
            if !self.fault_skip_spreadsheet_conflict
                && let Err(conflict) = record.check_conflict(
                    batch.base_rev,
                    &touched_raw,
                    &conflict_regions,
                    batch.origin.as_deref(),
                )
            {
                return Err(VaultError::SpreadsheetConflict {
                    path: path.clone(),
                    current_rev: outcome.rev,
                    cells: conflict.cells,
                    reason: conflict.reason,
                });
            }
            match &content.state {
                CachedSpreadsheetState::Valid { spreadsheet } => {
                    (Arc::clone(spreadsheet), outcome.digest, outcome.rev)
                }
                CachedSpreadsheetState::Invalid { error, .. } => {
                    return Err(VaultError::SpreadsheetDamaged {
                        path: path.clone(),
                        message: error.to_string(),
                    });
                }
            }
        };
        Ok(PreparedEditSnapshot {
            path: path.clone(),
            old_rev,
            old_digest,
            old_spreadsheet,
            calculations: Arc::clone(&self.calculations),
            origin: batch.origin.clone(),
            fault_drop_condfmt_on_structure: self.fault_drop_spreadsheet_condfmt_on_structure,
        })
    }

    /// Commits a checked edit only if the revision and file digest are still
    /// the ones the snapshot was taken from; returns None to retry otherwise.
    pub fn commit_prepared_spreadsheet_edit(
        &mut self,
        checked: CheckedSpreadsheetEdit,
    ) -> Result<Option<CommittedSpreadsheetEdit>, VaultError> {
        let _lock = self.acquire_lock()?;
        self.prepare_revisions(true, true)?;
        let bytes = match fs::read(self.root.join(checked.path.to_relative_path())) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(VaultError::Io(error)),
        };
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        if digest != checked.old_digest {
            return Ok(None);
        }
        {
            let store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(record) = store.revisions.get(&checked.path) else {
                return Ok(None);
            };
            if record.rev != checked.old_rev {
                return Ok(None);
            }
        }
        self.write_spreadsheet_atomic(&checked.path, &checked.new_bytes)?;
        let updated = Arc::new(checked.updated);
        let new_rev = {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rev = store.allocate_rev()?;
            let tick = store.next_tick();
            let history_entry = match &checked.applied.structure {
                Some(structure) => Touched::Structure(structure_reason(structure)),
                None if checked.applied.style_only => Touched::Formatting,
                None => Touched::Cells(checked.applied.touched.clone()),
            };
            if let Some(record) = store.revisions.get_mut(&checked.path) {
                record.digest = checked.new_digest;
                record.rev = rev;
                record.push_history(rev, history_entry, checked.origin);
            } else {
                let origin = checked.origin;
                let mut history = VecDeque::new();
                history.push_back((rev, history_entry, origin.clone()));
                let origin_latest = HashMap::from([(origin, rev)]);
                store.revisions.insert(
                    checked.path.clone(),
                    RevisionRecord {
                        digest: checked.new_digest,
                        rev,
                        history,
                        origin_latest,
                        reported_outside_rev: Some(rev),
                    },
                );
            }
            store.contents.insert(
                checked.path.clone(),
                CachedContent {
                    digest: checked.new_digest,
                    last_used: tick,
                    state: CachedSpreadsheetState::Valid {
                        spreadsheet: Arc::clone(&updated),
                    },
                },
            );
            store.known_paths.insert(checked.path.clone());
            store.evict_contents();
            rev
        };
        let changes: Vec<EditCellChange> = checked
            .applied
            .touched
            .iter()
            .map(|item| EditCellChange {
                sheet: item.sheet.clone(),
                cell: item.cell,
                value: updated
                    .sheets
                    .iter()
                    .find(|sheet| sheet.name == item.sheet)
                    .and_then(|sheet| sheet.cells.get(&item.cell))
                    .cloned(),
            })
            .collect();
        let reverse = checked.applied.reverse_batch(new_rev);
        let validator = file_validator(self.root.join(checked.path.to_relative_path()));
        let mut calculation_touched = checked.applied.touched.clone();
        for item in &checked.applied.structure_cells {
            let covered_by_structure_range = checked
                .applied
                .structure
                .as_ref()
                .is_some_and(|structure| structure.rows_or_columns_moved.contains(&item.sheet));
            if !covered_by_structure_range {
                calculation_touched.push(item.clone());
            }
        }
        calculation_touched.sort();
        calculation_touched.dedup();
        let request = EditCalculationRequest {
            path: checked.path.clone(),
            old_digest: checked.old_digest,
            new_digest: checked.new_digest,
            old_spreadsheet: checked.old_spreadsheet,
            new_spreadsheet: updated,
            touched: calculation_touched,
            changes,
            validator,
            structural: checked.applied.structure.is_some(),
            precomputed: checked.precomputed,
            skip_calculation_reason: checked.skip_calculation_reason,
            style_only: checked.applied.style_only,
            number_format_ranges: checked.applied.number_format_ranges.clone(),
        };
        Ok(Some(CommittedSpreadsheetEdit::new(
            checked.path,
            new_rev,
            reverse,
            checked.applied.structure,
            checked.structure_ranges,
            checked.results_compared,
            checked.comparison_problem,
            checked.requires_full_reindex,
            Arc::clone(&self.calculations),
            request,
        )))
    }

    /// Checks, applies to a copy, writes atomically, then publishes the new state.
    ///
    /// The returned edit has not been calculated yet; call
    /// [`CommittedSpreadsheetEdit::calculate`] outside the vault lock.
    pub fn commit_spreadsheet_edit(
        &mut self,
        path: &SpreadsheetPath,
        batch: &EditBatch,
    ) -> Result<CommittedSpreadsheetEdit, VaultError> {
        const MAX_ATTEMPTS: usize = 5;
        let mut attempts = 0;
        loop {
            let snapshot = self.begin_spreadsheet_edit(path, batch)?;
            let checked = snapshot.prepare_and_check(batch)?;
            if let Some(committed) = self.commit_prepared_spreadsheet_edit(checked)? {
                return Ok(committed);
            }
            attempts += 1;
            if attempts >= MAX_ATTEMPTS {
                return Err(VaultError::InvalidEdit(
                    "Spreadsheet changed repeatedly while checking the edit; try again".to_owned(),
                ));
            }
        }
    }

    /// Applies an Edit Batch to an existing Spreadsheet and calculates results.
    ///
    /// Server callers should commit under the vault lock and calculate outside it.
    pub fn edit_spreadsheet(
        &mut self,
        path: &SpreadsheetPath,
        batch: &EditBatch,
    ) -> Result<crate::spreadsheet::EditSpreadsheetResponse, VaultError> {
        self.edit_spreadsheet_report(path, batch)
            .map(|report| report.response)
    }

    /// Applies an Edit Batch and returns the reply plus the ranges edited at commit.
    ///
    /// The first event an open client receives should carry `touched_ranges`;
    /// the second carries the changed-result ranges from `response`.
    pub fn edit_spreadsheet_report(
        &mut self,
        path: &SpreadsheetPath,
        batch: &EditBatch,
    ) -> Result<SpreadsheetEditReport, VaultError> {
        let full_reindex = batch.requires_full_reindex();
        let committed = self.commit_spreadsheet_edit(path, batch)?;
        let snapshot = committed.display_index_snapshot();
        let touched = committed.touched_cells().to_vec();
        let touched_ranges = committed.touched_ranges();
        let structure = committed.structure().cloned();
        let outcome = committed.calculate();
        let report = |response| SpreadsheetEditReport {
            response,
            touched_ranges,
            structure,
        };
        let meta = fs::metadata(self.root.join(path.to_relative_path()))?;
        let (mtime_ns, size_bytes) = stat_tuple(&meta);
        let digest = hex::encode(snapshot.digest);
        let incremental = if full_reindex {
            false
        } else {
            self.index.update_spreadsheet_stored_after_edit(
                path,
                &snapshot.spreadsheet,
                &touched,
                &digest,
                mtime_ns,
                size_bytes,
            )?
        };
        if !incremental {
            self.index
                .reset_spreadsheet_for_reindex(path, &digest, mtime_ns, size_bytes)?;
            let title = path.file_stem().to_owned();
            let (sheet_names, rows) = index_sheets_from_spreadsheet(&snapshot.spreadsheet);
            let written = self.index.write_spreadsheet_stored_full(
                path,
                &title,
                &SpreadsheetFileStamp {
                    digest: digest.clone(),
                    mtime_ns,
                    size_bytes,
                },
                &sheet_names,
                &rows,
            )?;
            if written && outcome.calculated {
                let calc = self
                    .calculations
                    .calculate_index_cells(&snapshot, &IndexCalcMode::All);
                if let IndexCalcOutcome::Cells(updates) = calc {
                    self.index
                        .apply_spreadsheet_displayed_updates(path, &digest, &updates, true)?;
                }
            }
            return Ok(report(outcome));
        }
        if outcome.calculated {
            if outcome.changed_total <= crate::spreadsheet::MAX_CHANGED_RESULTS {
                let updates: Vec<IndexedDisplayUpdate> = outcome
                    .changed
                    .iter()
                    .map(|item| IndexedDisplayUpdate {
                        sheet: item.sheet.clone(),
                        cell: item.cell,
                        displayed: item.displayed.clone(),
                    })
                    .collect();
                self.index
                    .apply_spreadsheet_displayed_updates(path, &digest, &updates, false)?;
            } else {
                let calc = self.calculations.calculate_index_cells(
                    &snapshot,
                    &IndexCalcMode::Ranges(outcome.changed_ranges.clone()),
                );
                if let IndexCalcOutcome::Cells(updates) = calc {
                    self.index
                        .apply_spreadsheet_displayed_updates(path, &digest, &updates, false)?;
                }
            }
        }
        Ok(report(outcome))
    }

    /// Applies already-calculated displayed results to the search index.
    ///
    /// Used by the server for small edits before replying; large edits update
    /// through the background indexer so the reply is never delayed.
    /// Reads a spreadsheet overview without modifying the file.
    ///
    /// Malformed or newer-version files return their first problem line and raw text.
    pub fn read_spreadsheet_overview(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<SpreadsheetOverview, VaultError> {
        self.prepare_revisions(false, false)?;
        let bytes = self.read_spreadsheet_bytes(path)?;
        let mut store = self
            .spreadsheets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = store.touch_and_update(path, &bytes)?;
        let Some(content) = store.contents.get(path) else {
            return Err(VaultError::NotFound(path.to_string()));
        };
        let rev = outcome.rev;
        match &content.state {
            CachedSpreadsheetState::Valid { spreadsheet } => {
                Ok(spreadsheet.overview(path.clone(), rev))
            }
            CachedSpreadsheetState::Invalid { error, text } => Ok(SpreadsheetOverview {
                path: path.clone(),
                rev,
                sheets: Vec::new(),
                problem: Some(error.clone()),
                text: Some(text.clone()),
            }),
        }
    }

    fn read_spreadsheet_retrying<T>(
        mut prepare: impl FnMut() -> Result<PreparedSpreadsheetRead, VaultError>,
        mut select: impl FnMut(PreparedSpreadsheetReadOutcome) -> PreparedReadSelection<T>,
    ) -> Result<T, VaultError> {
        for _ in 0..PREPARED_READ_ATTEMPTS {
            match prepare()?.select(&mut select) {
                PreparedReadSelection::Value(value) => return Ok(value),
                PreparedReadSelection::Retry | PreparedReadSelection::Unexpected => {}
            }
        }
        Err(VaultError::Io(std::io::Error::other(
            "Spreadsheet kept changing while calculating",
        )))
    }

    /// Captures a copied range as a compact clipboard block, including spilled
    /// results and their shown formatting.
    pub fn read_spreadsheet_clipboard(
        &self,
        path: &SpreadsheetPath,
        sheet_name: &str,
        range: CellRange,
    ) -> Result<ClipboardBlock, VaultError> {
        Self::read_spreadsheet_retrying(
            || self.prepare_spreadsheet_clipboard(path, Some(sheet_name), range),
            |outcome| match outcome {
                PreparedSpreadsheetReadOutcome::Clipboard(Ok(mut block)) => {
                    if let Some(source) = &mut block.source {
                        source.path = Some(path.to_string());
                    }
                    PreparedReadSelection::Value(Ok(block))
                }
                PreparedSpreadsheetReadOutcome::Clipboard(Err(reason)) => {
                    PreparedReadSelection::Value(Err(VaultError::InvalidEdit(format!(
                        "cannot copy because the spilled results were not calculated: {reason}"
                    ))))
                }
                _ => PreparedReadSelection::Unexpected,
            },
        )?
    }

    /// Cancels any in-flight calculation for one Spreadsheet path.
    ///
    /// The cancelled calculation returns promptly and its worker slot is retired
    /// so a fresh worker can calculate the newer revision immediately.
    pub fn cancel_spreadsheet_calculations(&self, path: &SpreadsheetPath) {
        self.calculations.cancel_path(path);
    }

    /// Sets the time limit used for Spreadsheet calculations (default 10 s).
    pub fn set_spreadsheet_calculation_timeout(&self, timeout: Duration) {
        self.calculations.set_timeout(timeout);
    }

    /// Sets the IANA time zone used by `NOW` and `TODAY` for this vault.
    pub fn set_spreadsheet_timezone(&self, timezone: &str) {
        self.calculations.set_timezone(timezone);
    }

    /// Prepares a Spreadsheet read with its parsed snapshot, so the caller can
    /// calculate outside the vault lock.
    pub fn prepare_spreadsheet_read(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        range: Option<CellRange>,
        from: Option<CellRef>,
        limit: usize,
    ) -> Result<PreparedSpreadsheetRead, VaultError> {
        self.prepare_spreadsheet_query(path, sheet_name, CalcQuery::Cells { range, from, limit })
    }

    /// Prepares a selection sum/average/count calculation outside the vault lock.
    pub fn prepare_spreadsheet_stats(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        range: CellRange,
    ) -> Result<PreparedSpreadsheetRead, VaultError> {
        self.prepare_spreadsheet_query(path, sheet_name, CalcQuery::Stats { range })
    }

    /// Prepares a keyboard data-edge lookup outside the vault lock.
    pub fn prepare_spreadsheet_edge(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        from: CellRef,
        direction: EdgeDirection,
    ) -> Result<PreparedSpreadsheetRead, VaultError> {
        self.prepare_spreadsheet_query(path, sheet_name, CalcQuery::Edge { from, direction })
    }

    /// Prepares a search for the first few formula errors in a Sheet.
    pub fn prepare_spreadsheet_errors(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        limit: usize,
    ) -> Result<PreparedSpreadsheetRead, VaultError> {
        self.prepare_spreadsheet_query(path, sheet_name, CalcQuery::Errors { limit })
    }

    /// Prepares a clipboard copy snapshot outside the vault lock.
    pub fn prepare_spreadsheet_clipboard(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        range: CellRange,
    ) -> Result<PreparedSpreadsheetRead, VaultError> {
        self.prepare_spreadsheet_query(path, sheet_name, CalcQuery::Clipboard { range })
    }

    fn prepare_spreadsheet_query(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        query: CalcQuery,
    ) -> Result<PreparedSpreadsheetRead, VaultError> {
        self.prepare_revisions(false, false)?;
        let abs = self.root.join(path.to_relative_path());
        let bytes = self.read_spreadsheet_bytes(path)?;
        let digest: CalcDigest = Sha256::digest(&bytes).into();
        let spreadsheet = {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.touch_and_update(path, &bytes)?;
            let Some(content) = store.contents.get(path) else {
                return Err(VaultError::NotFound(path.to_string()));
            };
            match &content.state {
                CachedSpreadsheetState::Invalid { error, text } => match query {
                    CalcQuery::Stats { range } => {
                        let stats = SpreadsheetStats {
                            path: path.clone(),
                            sheet: sheet_name.unwrap_or_default().to_owned(),
                            range,
                            sum: 0.0,
                            average: None,
                            count: 0,
                            numeric_count: 0,
                            problem: Some(error.clone()),
                            text: Some(text.clone()),
                            calculation_problem: None,
                        };
                        return Ok(PreparedSpreadsheetRead::immediate_stats(stats));
                    }
                    CalcQuery::Edge { from, direction } => {
                        let edge = SpreadsheetEdge {
                            path: path.clone(),
                            sheet: sheet_name.unwrap_or_default().to_owned(),
                            from,
                            direction,
                            target: from,
                            problem: Some(error.clone()),
                            text: Some(text.clone()),
                            calculation_problem: None,
                        };
                        return Ok(PreparedSpreadsheetRead::immediate_edge(edge));
                    }
                    CalcQuery::Errors { .. } => {
                        let errors = crate::spreadsheet::SpreadsheetErrors {
                            path: path.clone(),
                            sheet: sheet_name.unwrap_or_default().to_owned(),
                            cells: Vec::new(),
                            problem: Some(error.clone()),
                            text: Some(text.clone()),
                            calculation_problem: None,
                        };
                        return Ok(PreparedSpreadsheetRead::immediate_errors(errors));
                    }
                    CalcQuery::Cells { range, .. } => {
                        let cells = SpreadsheetCells {
                            path: path.clone(),
                            sheet: sheet_name.unwrap_or_default().to_owned(),
                            range: range.unwrap_or(CellRange::single(CellRef::new(1, 1))),
                            cells: Vec::new(),
                            next: None,
                            problem: Some(error.clone()),
                            text: Some(text.clone()),
                            calculation_problem: None,
                        };
                        return Ok(PreparedSpreadsheetRead::immediate(cells));
                    }
                    CalcQuery::Clipboard { .. } => {
                        let _ = text;
                        return Err(VaultError::InvalidEdit(format!(
                            "cannot copy from a damaged Spreadsheet: {error}"
                        )));
                    }
                },
                CachedSpreadsheetState::Valid { spreadsheet } => Arc::clone(spreadsheet),
            }
        };

        let name = match sheet_name {
            Some(name) => name.to_owned(),
            None => spreadsheet
                .sheets
                .first()
                .map(|sheet| sheet.name.clone())
                .ok_or_else(|| VaultError::NotFound(format!("no sheets in {path}")))?,
        };
        let Some((sheet_index, _)) = spreadsheet
            .sheets
            .iter()
            .enumerate()
            .find(|(_, sheet)| sheet.name == name)
        else {
            return Err(VaultError::NotFound(format!(
                "sheet '{name}' not found in {path}"
            )));
        };
        let validator = file_validator(abs);
        Ok(PreparedSpreadsheetRead::calculation(
            Arc::clone(&self.calculations),
            path.clone(),
            digest,
            spreadsheet,
            sheet_index as u32,
            query,
            validator,
        ))
    }

    /// Reads at most 2,000 non-empty cells from a sheet range, reporting a continuation cursor.
    ///
    /// Defaults to the first sheet and its used range when omitted.
    pub fn read_spreadsheet_cells(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        range: Option<CellRange>,
        from: Option<CellRef>,
        limit: usize,
    ) -> Result<SpreadsheetCells, VaultError> {
        Self::read_spreadsheet_retrying(
            || self.prepare_spreadsheet_read(path, sheet_name, range, from, limit),
            |outcome| match outcome {
                PreparedSpreadsheetReadOutcome::Cells(cells) => PreparedReadSelection::Value(cells),
                _ => PreparedReadSelection::Unexpected,
            },
        )
    }

    /// Computes sum, average and filled-cell count for a Sheet range.
    /// Finds a keyboard data-edge destination in a Sheet.
    /// Finds the first few formula errors in a Sheet without modifying the file.
    pub fn read_spreadsheet_errors(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
        limit: usize,
    ) -> Result<crate::spreadsheet::SpreadsheetErrors, VaultError> {
        Self::read_spreadsheet_retrying(
            || self.prepare_spreadsheet_errors(path, sheet_name, limit),
            |outcome| match outcome {
                PreparedSpreadsheetReadOutcome::Errors(errors) => {
                    PreparedReadSelection::Value(errors)
                }
                _ => PreparedReadSelection::Unexpected,
            },
        )
    }

    /// Takes a snapshot of a Spreadsheet and its revision for an export,
    /// so calculation can run outside the vault lock and the exported contents
    /// and results always come from the same revision.
    pub fn prepare_spreadsheet_export(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<PreparedSpreadsheetExport, VaultError> {
        self.prepare_revisions(false, false)?;
        let abs = self.root.join(path.to_relative_path());
        let bytes = self.read_spreadsheet_bytes(path)?;
        let digest: CalcDigest = Sha256::digest(&bytes).into();
        let (spreadsheet, rev) = {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = store.touch_and_update(path, &bytes)?;
            let rev = outcome.rev;
            let Some(content) = store.contents.get(path) else {
                return Err(VaultError::NotFound(path.to_string()));
            };
            match &content.state {
                CachedSpreadsheetState::Valid { spreadsheet } => (Arc::clone(spreadsheet), rev),
                CachedSpreadsheetState::Invalid { error, .. } => {
                    return Err(VaultError::SpreadsheetDamaged {
                        path: path.clone(),
                        message: error.to_string(),
                    });
                }
            }
        };
        let validator = file_validator(abs);
        Ok(PreparedSpreadsheetExport {
            path: path.clone(),
            rev,
            spreadsheet,
            digest,
            validator,
            calculations: Arc::clone(&self.calculations),
        })
    }

    /// Exports a Spreadsheet with results calculated from the same revision.
    pub fn export_spreadsheet(
        &self,
        path: &SpreadsheetPath,
        format: ExportFormat,
        sheet: Option<&str>,
    ) -> Result<ExportedSpreadsheet, VaultError> {
        self.export_spreadsheet_with_options(path, format, sheet, &ExportOptions::default())
    }

    /// Exports a Spreadsheet with explicit options.
    pub fn export_spreadsheet_with_options(
        &self,
        path: &SpreadsheetPath,
        format: ExportFormat,
        sheet: Option<&str>,
        options: &ExportOptions,
    ) -> Result<ExportedSpreadsheet, VaultError> {
        self.export_spreadsheet_cancellable(path, format, sheet, options, None)
    }

    /// Exports a Spreadsheet, stopping promptly when the cancel flag is set.
    pub fn export_spreadsheet_cancellable(
        &self,
        path: &SpreadsheetPath,
        format: ExportFormat,
        sheet: Option<&str>,
        options: &ExportOptions,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<ExportedSpreadsheet, VaultError> {
        for _ in 0..8 {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Err(VaultError::InvalidEdit(
                    crate::spreadsheet::export::EXPORT_INTERRUPTED.to_owned(),
                ));
            }
            let prepared = self.prepare_spreadsheet_export(path)?;
            match prepared.export_with_options(
                format,
                sheet,
                options,
                cancel.as_ref().map(Arc::clone),
            )? {
                PreparedSpreadsheetExportOutcome::Exported(output) => return Ok(output),
                PreparedSpreadsheetExportOutcome::FileChanged => {}
            }
        }
        Err(VaultError::Io(std::io::Error::other(
            "Spreadsheet kept changing while calculating",
        )))
    }

    /// Reloads Spreadsheet paths reported by the filesystem watcher.
    ///
    /// Changed files receive a new revision and count as everything having
    /// moved; new files report created, and deleted files report deleted.
    pub fn resync_spreadsheets(
        &mut self,
        paths: &[SpreadsheetPath],
    ) -> Result<Vec<VaultEvent>, VaultError> {
        self.resync_spreadsheets_with_lock(paths, true)
    }

    fn resync_spreadsheets_with_lock(
        &mut self,
        paths: &[SpreadsheetPath],
        acquire_lock: bool,
    ) -> Result<Vec<VaultEvent>, VaultError> {
        let _lock = if acquire_lock {
            Some(self.acquire_lock()?)
        } else {
            None
        };
        let mut events = Vec::new();
        for path in paths {
            let abs = self.root.join(path.to_relative_path());
            match fs::read(&abs) {
                Ok(bytes) => {
                    self.prepare_revisions(true, true)?;
                    let (was_known, before_digest, before_ranges) = {
                        let store = self
                            .spreadsheets
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let known = store.known_paths.contains(path);
                        let before_digest = store.revisions.get(path).map(|record| record.digest);
                        let before_ranges = store
                            .contents
                            .get(path)
                            .map(|content| cached_state_used_ranges(&content.state))
                            .unwrap_or_default();
                        (known, before_digest, before_ranges)
                    };
                    let (outcome, new_ranges, unreported_outside) = {
                        let mut store = self
                            .spreadsheets
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let outcome = store.touch_and_update(path, &bytes)?;
                        let unreported_outside = store.revisions.get(path).is_some_and(|record| {
                            record.rev == outcome.rev
                                && record.reported_outside_rev != Some(outcome.rev)
                                && record.history.back().is_some_and(|(rev, touched, _)| {
                                    *rev == outcome.rev && matches!(touched, Touched::All)
                                })
                        });
                        store.known_paths.insert(path.clone());
                        if unreported_outside && let Some(record) = store.revisions.get_mut(path) {
                            record.reported_outside_rev = Some(outcome.rev);
                        }
                        let new_ranges = store
                            .contents
                            .get(path)
                            .map(|content| cached_state_used_ranges(&content.state))
                            .unwrap_or_default();
                        (outcome, new_ranges, unreported_outside)
                    };
                    let digest_hex = hex::encode(outcome.digest);
                    let meta = fs::metadata(&abs)?;
                    let (mtime_ns, size_bytes) = stat_tuple(&meta);
                    if !was_known {
                        self.index.reset_spreadsheet_for_reindex(
                            path,
                            &digest_hex,
                            mtime_ns,
                            size_bytes,
                        )?;
                        events.push(VaultEvent::SpreadsheetCreated {
                            path: path.clone(),
                            rev: outcome.rev,
                        });
                    } else if before_digest != Some(outcome.digest) || unreported_outside {
                        self.index.reset_spreadsheet_for_reindex(
                            path,
                            &digest_hex,
                            mtime_ns,
                            size_bytes,
                        )?;
                        let mut changed_ranges = new_ranges;
                        if changed_ranges.is_empty() {
                            changed_ranges = before_ranges;
                        }
                        let mut moved = Vec::new();
                        for range in &changed_ranges {
                            if !moved.contains(&range.sheet) {
                                moved.push(range.sheet.clone());
                            }
                        }
                        events.push(VaultEvent::SpreadsheetUpdated {
                            path: path.clone(),
                            rev: outcome.rev,
                            changed_ranges,
                            structure: Some(StructureChange {
                                rows_or_columns_moved: moved,
                                sheets_changed: true,
                                moves: Vec::new(),
                                rewritten_ranges: Vec::new(),
                            }),
                        });
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let removed = {
                        let mut store = self
                            .spreadsheets
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let known =
                            store.known_paths.remove(path) || store.revisions.contains_key(path);
                        store.contents.remove(path);
                        store.revisions.remove(path);
                        known
                    };
                    if removed {
                        self.index.remove_spreadsheet_index(path)?;
                        events.push(VaultEvent::SpreadsheetDeleted { path: path.clone() });
                    }
                }
                Err(error) => return Err(VaultError::Io(error)),
            }
        }
        Ok(events)
    }

    /// Rescans every Spreadsheet for outside changes and deletions.
    pub fn resync_all_spreadsheets(&mut self) -> Result<Vec<VaultEvent>, VaultError> {
        let _lock = self.acquire_lock()?;
        let mut paths = Vec::new();
        collect_spreadsheet_paths(&self.root, &self.root, &mut paths)?;
        paths.sort();
        paths.dedup();
        let mut events = Vec::new();
        let missing: Vec<SpreadsheetPath> = {
            let store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .known_paths
                .iter()
                .filter(|path| {
                    !paths.contains(path) && !self.root.join(path.to_relative_path()).exists()
                })
                .cloned()
                .collect()
        };
        if !missing.is_empty() {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for path in missing {
                store.known_paths.remove(&path);
                store.contents.remove(&path);
                store.revisions.remove(&path);
                events.push(VaultEvent::SpreadsheetDeleted { path });
            }
            drop(store);
            for event in &events {
                if let VaultEvent::SpreadsheetDeleted { path } = event {
                    self.index.remove_spreadsheet_index(path)?;
                }
            }
        }
        events.extend(self.resync_spreadsheets_with_lock(&paths, false)?);
        Ok(events)
    }

    /// Returns the shared self-write cache handle for wiring into [`crate::VaultWatcher`].
    #[must_use]
    pub fn self_write_cache(&self) -> Arc<Mutex<SelfWriteCache>> {
        Arc::clone(&self.self_writes)
    }

    /// Saves an attachment under `attachments/` with a sanitized unique filename.
    ///
    /// Writes atomically under the vault lock and never overwrites an existing file.
    pub fn save_attachment(
        &mut self,
        suggested_name: &str,
        bytes: &[u8],
    ) -> Result<AttachmentInfo, VaultError> {
        if bytes.is_empty() {
            return Err(VaultError::InvalidAttachment(
                "attachment cannot be empty".to_owned(),
            ));
        }
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(VaultError::AttachmentTooLarge {
                size_bytes: bytes.len(),
                max_bytes: MAX_ATTACHMENT_BYTES,
            });
        }

        let (stem, ext) = sanitize_attachment_name(suggested_name, bytes)?;
        let digest = hex::encode(Sha256::digest(bytes));
        let short_hash = &digest[..8.min(digest.len())];

        let _lock = self.acquire_lock()?;
        let attachments_dir = self.root.join("attachments");
        fs::create_dir_all(&attachments_dir)?;

        let mut counter = 1usize;
        loop {
            let candidate_name = if counter == 1 {
                format!("{stem}-{short_hash}.{ext}")
            } else {
                format!("{stem}-{short_hash}-{counter}.{ext}")
            };
            let rel = format!("attachments/{candidate_name}");
            let path = AttachmentPath::new(&rel).map_err(VaultError::Domain)?;
            let abs = self.root.join(path.to_relative_path());
            if abs.exists() {
                counter += 1;
                continue;
            }
            crate::atomic::write_atomic(&abs, bytes, ".rain-attachment-tmp", None)?;
            return Ok(AttachmentInfo::new(path, bytes.len() as u64));
        }
    }

    /// Reads an attachment by validated vault-relative path, rejecting symlink escapes.
    pub fn read_attachment(
        &self,
        path: &AttachmentPath,
    ) -> Result<(Vec<u8>, AttachmentInfo), VaultError> {
        let root_canon = fs::canonicalize(&self.root)?;
        let abs = self.root.join(path.to_relative_path());
        let abs_canon = match fs::canonicalize(&abs) {
            Ok(resolved) => resolved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(VaultError::NotFound(path.to_string()));
            }
            Err(error) => return Err(VaultError::Io(error)),
        };
        if !abs_canon.starts_with(&root_canon) {
            return Err(VaultError::InvalidAttachment(format!(
                "attachment path escapes the vault: {path}"
            )));
        }
        let meta = fs::metadata(&abs_canon)?;
        if !meta.is_file() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        if meta.len() > MAX_ATTACHMENT_BYTES as u64 {
            return Err(VaultError::AttachmentTooLarge {
                size_bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                max_bytes: MAX_ATTACHMENT_BYTES,
            });
        }
        let bytes = fs::read(&abs_canon)?;
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(VaultError::AttachmentTooLarge {
                size_bytes: bytes.len(),
                max_bytes: MAX_ATTACHMENT_BYTES,
            });
        }
        let size_bytes = bytes.len() as u64;
        Ok((bytes, AttachmentInfo::new(path.clone(), size_bytes)))
    }

    /// Lists files stored under the vault's `attachments/` directory, sorted by path.
    pub fn list_attachments(&self) -> Result<Vec<AttachmentInfo>, VaultError> {
        let dir = self.root.join("attachments");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let root_canon = fs::canonicalize(&self.root)?;
        let mut out = Vec::new();
        let mut stack = vec![dir];
        while let Some(current) = stack.pop() {
            for entry in fs::read_dir(&current)? {
                let entry = entry?;
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str == ".DS_Store" || name_str.starts_with(".rain-") {
                    continue;
                }
                let path = entry.path();
                let file_type = entry.file_type()?;
                if file_type.is_dir() {
                    if let Ok(canon) = fs::canonicalize(&path)
                        && canon.starts_with(&root_canon)
                        && canon.is_dir()
                    {
                        stack.push(path);
                    }
                    continue;
                }
                let Ok(canon) = fs::canonicalize(&path) else {
                    continue;
                };
                if !canon.starts_with(&root_canon) || !canon.is_file() {
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&self.root) else {
                    continue;
                };
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                let Ok(attachment_path) = AttachmentPath::new(&rel_str) else {
                    continue;
                };
                let meta = fs::metadata(&canon)?;
                out.push(AttachmentInfo::new(attachment_path, meta.len()));
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Lists indexed pages, optionally filtered to a vault-relative folder.
    pub fn list_pages(&self, folder: Option<&str>) -> Result<Vec<PageSummary>, VaultError> {
        self.index.list_pages(folder)
    }

    /// Lists indexed pages filtered by optional folder prefix and tag.
    pub fn list_pages_filtered(
        &self,
        folder: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Vec<PageSummary>, VaultError> {
        self.index.list_pages_filtered(folder, tag)
    }

    /// Runs a structured Page query over indexed Pages and their frontmatter.
    pub fn query_pages(&self, query: &PageQuery) -> Result<Vec<PageQueryRow>, VaultError> {
        let folder_filter = match query.folder.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim().trim_matches('/');
                if trimmed.is_empty() {
                    None
                } else {
                    let folder = FolderPath::new(trimmed)?;
                    Some(format!("{}/", folder.as_str().to_ascii_lowercase()))
                }
            }
            None => None,
        };
        let summaries = self.index.list_pages_filtered(None, query.tag.as_deref())?;
        let mut candidates: Vec<(PageQueryRow, Option<String>)> = Vec::new();
        for summary in summaries {
            let page_lower = summary.path.as_str().to_ascii_lowercase();
            if let Some(prefix) = &folder_filter
                && !page_lower.starts_with(prefix)
            {
                continue;
            }
            let page = match self.read_page_by_path(&summary.path) {
                Ok(page) => page,
                Err(VaultError::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            let tags = extract_page_tags(&page);
            if !query
                .filters
                .iter()
                .all(|filter| matches_property_filter(&page, &tags, filter))
            {
                continue;
            }

            let mut properties = BTreeMap::new();
            for (key, value) in &page.frontmatter.extra {
                if !value.contains('\n') {
                    properties.insert(key.clone(), value.trim().to_owned());
                }
            }
            for column in &query.columns {
                if let Some(value) = query_property_value(&page, &tags, column) {
                    let key = properties
                        .keys()
                        .find(|existing| existing.eq_ignore_ascii_case(column))
                        .cloned()
                        .unwrap_or_else(|| column.clone());
                    properties.insert(key, value);
                }
            }

            let updated_at = page
                .frontmatter
                .updated
                .clone()
                .or_else(|| summary.updated_at.clone())
                .unwrap_or_default();
            let created = page.frontmatter.created.clone();
            let row = PageQueryRow {
                path: summary.path.clone(),
                title: summary.title.clone(),
                folder: summary.path.folder().map(str::to_owned),
                tags,
                updated_at,
                properties,
            };
            candidates.push((row, created));
        }

        let sort_key = query
            .sort_by
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned);
        candidates.sort_by(|(row_a, created_a), (row_b, created_b)| {
            let primary = match sort_key.as_deref() {
                None => std::cmp::Ordering::Equal,
                Some(key) if key.eq_ignore_ascii_case("title") => row_a
                    .title
                    .to_ascii_lowercase()
                    .cmp(&row_b.title.to_ascii_lowercase()),
                Some(key) if key.eq_ignore_ascii_case("updated") => {
                    row_a.updated_at.cmp(&row_b.updated_at)
                }
                Some(key) if key.eq_ignore_ascii_case("created") => created_a.cmp(created_b),
                Some(key) => {
                    let value_a = row_property(row_a, key).unwrap_or_default();
                    let value_b = row_property(row_b, key).unwrap_or_default();
                    value_a
                        .to_ascii_lowercase()
                        .cmp(&value_b.to_ascii_lowercase())
                }
            };
            let primary = if query.sort_desc {
                primary.reverse()
            } else {
                primary
            };
            primary.then_with(|| row_a.path.as_str().cmp(row_b.path.as_str()))
        });

        let limit = query.effective_limit();
        candidates.truncate(limit);
        Ok(candidates.into_iter().map(|(row, _)| row).collect())
    }

    /// Sets, updates, or removes one custom frontmatter property while preserving the
    /// rest of the YAML source (comments, key order, quoting) and the Markdown body verbatim.
    pub fn set_page_property(
        &mut self,
        path: &PagePath,
        key: &str,
        value: Option<String>,
    ) -> Result<Page, VaultError> {
        let key = validate_property_key(key)?;
        let _lock = self.acquire_lock()?;
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        let next_rev = self.check_base_rev_existing(path, None)?;
        let raw = fs::read_to_string(&abs)?;
        let (mut frontmatter, body) = parse_frontmatter(&raw);
        let had_frontmatter = !frontmatter.is_empty();
        match value {
            Some(raw_value) if !raw_value.trim().is_empty() => {
                frontmatter
                    .extra
                    .insert(key.clone(), raw_value.trim().to_owned());
            }
            _ => {
                frontmatter.extra.remove(&key);
            }
        }
        if !frontmatter.is_empty() {
            frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let mut out = String::new();
        if !frontmatter.is_empty() {
            out.push_str(&serialize_markdown(&frontmatter, &[]));
            if !had_frontmatter && !body.is_empty() && !body.starts_with('\n') {
                out.push('\n');
            }
            out.push_str(body);
        } else {
            out.push_str(body.strip_prefix('\n').unwrap_or(body));
        }
        let source = self.activity_source();
        let snapshot = self.capture_page_snapshot(path, source, "Before property change");
        self.write_atomic(path, out.as_bytes())?;
        let page = self.index.reindex_file(&self.root, path, Some(next_rev))?;
        self.record_activity(
            source,
            "page.updated",
            path.as_str(),
            &format!("Updated property '{key}'"),
            snapshot,
        );
        Ok(page)
    }

    /// Lists saved database views from `.rain/views.json` (empty when absent).
    #[must_use]
    pub fn list_views(&self) -> Vec<SavedView> {
        let path = self.views_path();
        if !path.exists() {
            return Vec::new();
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            return Vec::new();
        };
        if let Ok(file) = serde_json::from_str::<ViewsFile>(&raw) {
            return file.views;
        }
        serde_json::from_str::<Vec<SavedView>>(&raw).unwrap_or_default()
    }

    /// Validates and inserts or replaces a saved view by `id`, persisting `.rain/views.json`.
    pub fn upsert_view(&self, mut view: SavedView) -> Result<SavedView, VaultError> {
        let _lock = self.acquire_lock()?;
        view.id = view.id.trim().to_owned();
        view.name = view.name.trim().to_owned();
        if view.id.is_empty() {
            return Err(VaultError::InvalidEdit(
                "saved view id cannot be empty".to_owned(),
            ));
        }
        if view.name.is_empty() {
            return Err(VaultError::InvalidEdit(
                "saved view name cannot be empty".to_owned(),
            ));
        }
        if view.id.contains('/') || view.id.contains('\\') {
            return Err(VaultError::InvalidEdit(
                "saved view id cannot contain path separators".to_owned(),
            ));
        }
        view.group_by = view.group_by.trim().to_owned();
        if view.group_by.is_empty() {
            view.group_by = "status".to_owned();
        }
        view.folder = view
            .folder
            .as_deref()
            .map(str::trim)
            .filter(|folder| !folder.is_empty())
            .map(str::to_owned);
        view.tag = view
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(|tag| tag.trim_start_matches('#').to_ascii_lowercase());
        let mut columns = Vec::with_capacity(view.columns.len());
        for column in &view.columns {
            let name = column.trim();
            if !name.is_empty()
                && !columns
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(name))
            {
                columns.push(name.to_owned());
            }
        }
        view.columns = columns;
        view.sort_by = view
            .sort_by
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned);

        let mut views = self.list_views();
        if let Some(existing) = views.iter_mut().find(|existing| existing.id == view.id) {
            *existing = view.clone();
        } else {
            views.push(view.clone());
        }
        self.save_views(&views)?;
        Ok(view)
    }

    /// Deletes a saved view by `id`; returns `false` when no such view existed.
    pub fn delete_view(&self, id: &str) -> Result<bool, VaultError> {
        let _lock = self.acquire_lock()?;
        let mut views = self.list_views();
        let before = views.len();
        views.retain(|view| view.id != id);
        if views.len() == before {
            return Ok(false);
        }
        self.save_views(&views)?;
        Ok(true)
    }

    /// Lists all indexed tags with Page counts.
    pub fn list_tags(&self) -> Result<Vec<TagSummary>, VaultError> {
        self.index.list_tags()
    }

    /// Builds the deterministic vault-wide wikilink graph from the derived index.
    pub fn build_graph(&self) -> Result<VaultGraph, VaultError> {
        self.index.build_graph()
    }

    /// Reads a page by exact path, path without `.md`, title, or filename stem without modifying disk.
    pub fn read_page(&self, target: &str) -> Result<Page, VaultError> {
        let Some(path) = self.resolve_wikilink(target)? else {
            return Err(VaultError::NotFound(target.to_owned()));
        };
        self.read_page_by_path(&path)
    }

    /// Reads a page by validated [`PagePath`] without rewriting frontmatter-free external files.
    pub fn read_page_by_path(&self, path: &PagePath) -> Result<Page, VaultError> {
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        let content = fs::read_to_string(&abs)?;
        let rev = self.index.get_rev(path)?.unwrap_or(PageRevision::new(1));
        Ok(parse_markdown(path.clone(), rev, &content))
    }

    /// Creates a new page atomically with minimal frontmatter (unless raw frontmatter is supplied).
    pub fn create_page(
        &mut self,
        path: PagePath,
        title: Option<String>,
        body_markdown: Option<String>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.abs_path(&path);
        if abs.exists() {
            return Err(VaultError::AlreadyExists(path));
        }

        let body_raw = body_markdown.unwrap_or_default();
        let (existing_fm, body_part) = parse_frontmatter(&body_raw);
        let markdown = if !existing_fm.is_empty() {
            let mut fm = existing_fm;
            if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                fm.title = Some(t);
            }
            let parsed = parse_markdown(path.clone(), PageRevision::new(1), body_part);
            serialize_markdown(&fm, &parsed.blocks)
        } else {
            let now = Utc::now().to_rfc3339();
            let derived_title = title
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| path.file_stem().to_owned());
            let fm = Frontmatter {
                id: Some(generate_id()?),
                title: Some(derived_title),
                created: Some(now.clone()),
                updated: Some(now),
                ..Frontmatter::default()
            };
            let parsed = parse_markdown(path.clone(), PageRevision::new(1), &body_raw);
            serialize_markdown(&fm, &parsed.blocks)
        };

        self.write_atomic(&path, markdown.as_bytes())?;
        let page = self
            .index
            .reindex_file(&self.root, &path, Some(PageRevision::new(1)))?;
        let source = self.activity_source();
        self.record_activity(source, "page.created", path.as_str(), "Created page", None);
        Ok(page)
    }

    /// Writes structured frontmatter and blocks to an existing or new page.
    ///
    /// When `base_rev` is supplied and differs from the stored revision, returns
    /// [`VaultError::Conflict`] without touching the file on disk.
    pub fn write_page(
        &mut self,
        path: &PagePath,
        mut frontmatter: Frontmatter,
        blocks: Vec<Block>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev(path, base_rev)?;
        if !frontmatter.is_empty() {
            frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let markdown = serialize_markdown(&frontmatter, &blocks);
        let source = self.activity_source();
        let snapshot = if self.abs_path(path).exists() {
            self.capture_page_snapshot(path, source, "Before edit")
        } else {
            None
        };
        self.write_atomic(path, markdown.as_bytes())?;
        let page = self.index.reindex_file(&self.root, path, Some(next_rev))?;
        self.record_activity(
            source,
            "page.updated",
            path.as_str(),
            "Edited page",
            snapshot,
        );
        Ok(page)
    }

    /// Writes raw Markdown verbatim to `path` with optional optimistic concurrency check.
    pub fn write_raw_markdown(
        &mut self,
        path: &PagePath,
        markdown: &str,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev(path, base_rev)?;
        let source = self.activity_source();
        let snapshot = if self.abs_path(path).exists() {
            self.capture_page_snapshot(path, source, "Before edit")
        } else {
            None
        };
        self.write_atomic(path, markdown.as_bytes())?;
        let page = self.index.reindex_file(&self.root, path, Some(next_rev))?;
        self.record_activity(
            source,
            "page.updated",
            path.as_str(),
            "Edited page",
            snapshot,
        );
        Ok(page)
    }

    /// Appends blocks to an existing page with optional optimistic concurrency check.
    pub fn append_blocks(
        &mut self,
        path: &PagePath,
        new_blocks: Vec<Block>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev_existing(path, base_rev)?;
        let mut page = self.read_page_by_path(path)?;
        page.blocks.extend(new_blocks);
        if !page.frontmatter.is_empty() {
            page.frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let markdown = serialize_markdown(&page.frontmatter, &page.blocks);
        let source = self.activity_source();
        let snapshot = self.capture_page_snapshot(path, source, "Before edit");
        self.write_atomic(path, markdown.as_bytes())?;
        let updated = self.index.reindex_file(&self.root, path, Some(next_rev))?;
        self.record_activity(
            source,
            "page.updated",
            path.as_str(),
            "Appended blocks",
            snapshot,
        );
        Ok(updated)
    }

    /// Toggles (or explicitly sets) a todo block in `path`.
    pub fn toggle_todo(
        &mut self,
        path: &PagePath,
        block_index: usize,
        checked: Option<bool>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev_existing(path, base_rev)?;
        let mut page = self.read_page_by_path(path)?;
        let Some(block) = page.blocks.get_mut(block_index) else {
            return Err(VaultError::InvalidBlockIndex {
                path: path.clone(),
                block_index,
            });
        };
        match &mut block.kind {
            BlockKind::Todo {
                checked: current, ..
            } => {
                *current = checked.unwrap_or(!*current);
            }
            _ => {
                return Err(VaultError::NotATodo {
                    path: path.clone(),
                    block_index,
                });
            }
        }
        if !page.frontmatter.is_empty() {
            page.frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let markdown = serialize_markdown(&page.frontmatter, &page.blocks);
        let source = self.activity_source();
        let snapshot = self.capture_page_snapshot(path, source, "Before edit");
        self.write_atomic(path, markdown.as_bytes())?;
        let updated = self.index.reindex_file(&self.root, path, Some(next_rev))?;
        self.record_activity(
            source,
            "page.updated",
            path.as_str(),
            "Toggled todo",
            snapshot,
        );
        Ok(updated)
    }

    /// Adds a new unchecked todo to `page`, defaulting to `Inbox.md` (if present) or `inbox.md`.
    ///
    /// Returns the updated page and zero-based block index of the added todo.
    pub fn add_todo(
        &mut self,
        text: String,
        page: Option<PagePath>,
    ) -> Result<(Page, usize), VaultError> {
        let target_path = match page {
            Some(p) => p,
            None => self
                .resolve_wikilink("Inbox")?
                .unwrap_or(PagePath::new("inbox.md")?),
        };

        if !self.abs_path(&target_path).exists() {
            let title = target_path.file_stem().to_owned();
            let created = self.create_page(target_path.clone(), Some(title), None)?;
            let block_idx = created.blocks.len();
            let updated = self.append_blocks(
                &target_path,
                vec![Block {
                    id: format!("b{block_idx}"),
                    indent: 0,
                    kind: BlockKind::Todo {
                        checked: false,
                        text,
                    },
                }],
                Some(created.rev),
            )?;
            let idx = updated.blocks.len().saturating_sub(1);
            return Ok((updated, idx));
        }

        let current = self.read_page_by_path(&target_path)?;
        let block_idx = current.blocks.len();
        let updated = self.append_blocks(
            &target_path,
            vec![Block {
                id: format!("b{block_idx}"),
                indent: 0,
                kind: BlockKind::Todo {
                    checked: false,
                    text,
                },
            }],
            Some(current.rev),
        )?;
        let idx = updated.blocks.len().saturating_sub(1);
        Ok((updated, idx))
    }

    /// Deletes a page. Moves to `.rain/trash/<timestamp>-<name>.md` by default;
    /// unlinks permanently when `permanent` is `true`.
    pub fn delete_page(&mut self, path: &PagePath, permanent: bool) -> Result<(), VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }

        let source = self.activity_source();
        let snapshot = self.capture_page_snapshot(path, source, "Before delete");
        self.record_self_delete(path);
        if permanent {
            fs::remove_file(&abs)?;
        } else {
            let trash_dir = self.root.join(".rain").join("trash");
            fs::create_dir_all(&trash_dir)?;
            let now = Utc::now();
            let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
            let deleted_at = now.to_rfc3339();
            let title = page_title_on_disk(&self.root, path);
            let dest = trash_destination(&trash_dir, &stamp, path.as_str(), ".md");
            fs::rename(&abs, &dest)?;
            let id = trash_filename(&dest);
            self.add_trash_manifest_entries(vec![(
                id,
                TrashManifestEntry {
                    kind: TrashItemKind::Page,
                    original_path: path.as_str().to_owned(),
                    title,
                    deleted_at,
                },
            )])?;
        }

        self.index.remove_page(path)?;
        self.record_activity(
            source,
            "page.deleted",
            path.as_str(),
            if permanent {
                "Deleted permanently"
            } else {
                "Moved to Trash"
            },
            snapshot,
        );
        Ok(())
    }

    /// Renames or moves a page, optionally rewriting incoming wikilinks in referencing pages.
    pub fn rename_page(
        &mut self,
        from: &PagePath,
        to: &PagePath,
        update_links: bool,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let from_abs = self.abs_path(from);
        let to_abs = self.abs_path(to);
        if !from_abs.exists() {
            return Err(VaultError::NotFound(from.to_string()));
        }
        let same_file = from == to || (to_abs.exists() && same_file_on_disk(&from_abs, &to_abs));
        if to_abs.exists() && from != to && !same_file {
            return Err(VaultError::AlreadyExists(to.clone()));
        }
        let next_rev = self.check_base_rev_existing(from, base_rev)?;
        let source = self.activity_source();
        let before_candidates = self.index.load_link_candidates()?;

        let incoming_sources: HashSet<PagePath> = if update_links {
            self.index
                .backlinks(from)?
                .into_iter()
                .map(|b| b.source_path)
                .collect()
        } else {
            HashSet::new()
        };

        let raw_bytes = fs::read(&from_abs)?;
        if from != to {
            if let Some(parent) = to_abs.parent() {
                fs::create_dir_all(parent)?;
            }
            let case_only = same_file;
            if case_only {
                fs::rename(&from_abs, &to_abs)?;
            } else {
                self.record_self_delete(from);
                self.write_atomic(to, &raw_bytes)?;
                fs::remove_file(&from_abs)?;
            }
            if let Ok(mut cache) = self.self_writes.lock() {
                if from_abs.exists() {
                    if let Ok(bytes) = fs::read(&from_abs) {
                        cache.record_write(from, &bytes);
                    }
                } else {
                    cache.record_delete(from);
                }
                cache.record_write(to, &raw_bytes);
            }
        }

        self.index.remove_page(from)?;
        let renamed_page = self.index.reindex_file(&self.root, to, Some(next_rev))?;

        if update_links {
            let after_candidates = self.index.load_link_candidates()?;
            let renames = vec![(
                VaultItemPath::Page(from.clone()),
                VaultItemPath::Page(to.clone()),
            )];
            for mut src_path in incoming_sources {
                if src_path == *from {
                    src_path = to.clone();
                }
                self.rewrite_source_page(
                    &src_path,
                    &renames,
                    &before_candidates,
                    &after_candidates,
                )?;
            }
        }

        self.record_activity(
            source,
            "page.renamed",
            to.as_str(),
            &format!("Renamed from {from}"),
            None,
        );
        Ok(renamed_page)
    }

    /// Lists all vault folders recursively (including empty folders), merged with
    /// optional icon/color metadata stored in `.rain/folders.json`.
    pub fn list_folders(&self) -> Result<Vec<FolderSummary>, VaultError> {
        let mut found = Vec::new();
        collect_vault_folders(&self.root, &self.root, &mut found)?;
        found.sort();
        found.dedup();
        let meta = self.load_folder_meta();
        // Listing every folder's files separately would read the whole vault once per folder.
        let pages = self.index.all_paths()?;
        let page_counts = descendant_counts(pages.iter().map(PagePath::as_str));
        let mut sheets = Vec::new();
        collect_spreadsheet_paths(&self.root, &self.root, &mut sheets)?;
        let sheet_counts = descendant_counts(sheets.iter().map(SpreadsheetPath::as_str));
        Ok(found
            .into_iter()
            .map(|path| {
                let entry = meta.get(&path);
                FolderSummary {
                    icon: entry.and_then(|m| m.icon.clone()),
                    color: entry.and_then(|m| m.color.clone()),
                    page_count: page_counts.get(path.as_str()).copied().unwrap_or(0),
                    spreadsheet_count: sheet_counts.get(path.as_str()).copied().unwrap_or(0),
                    path,
                }
            })
            .collect())
    }

    /// Creates a real directory in the vault and optionally stores its icon/color metadata.
    pub fn create_folder(
        &mut self,
        path: FolderPath,
        icon: Option<String>,
        color: Option<String>,
    ) -> Result<FolderSummary, VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.root.join(path.to_relative_path());
        if abs.exists() && !abs.is_dir() {
            return Err(VaultError::InvalidFolderOp(format!(
                "path exists and is not a directory: {path}"
            )));
        }
        fs::create_dir_all(&abs)?;

        let clean_icon = normalize_meta_opt(icon);
        let clean_color = normalize_meta_opt(color);
        let mut meta = self.load_folder_meta();
        let fm = FolderMeta {
            icon: clean_icon.clone(),
            color: clean_color.clone(),
        };
        if fm.is_empty() {
            meta.remove(&path);
        } else {
            meta.insert(path.clone(), fm);
        }
        self.save_folder_meta(&meta)?;

        self.folder_summary(path, clean_icon, clean_color)
    }

    /// Updates optional icon/color metadata for an existing folder in `.rain/folders.json`.
    pub fn update_folder_meta(
        &mut self,
        path: &FolderPath,
        icon: Option<String>,
        color: Option<String>,
    ) -> Result<FolderSummary, VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.root.join(path.to_relative_path());
        if !abs.is_dir() {
            return Err(VaultError::NotFound(path.to_string()));
        }

        let clean_icon = normalize_meta_opt(icon);
        let clean_color = normalize_meta_opt(color);
        let mut meta = self.load_folder_meta();
        let fm = FolderMeta {
            icon: clean_icon.clone(),
            color: clean_color.clone(),
        };
        if fm.is_empty() {
            meta.remove(path);
        } else {
            meta.insert(path.clone(), fm);
        }
        self.save_folder_meta(&meta)?;

        self.folder_summary(path.clone(), clean_icon, clean_color)
    }

    /// Returns a folder summary with descendant Page and Spreadsheet counts.
    fn folder_summary(
        &self,
        path: FolderPath,
        icon: Option<String>,
        color: Option<String>,
    ) -> Result<FolderSummary, VaultError> {
        let page_count = self.index.list_pages(Some(path.as_str()))?.len();
        let prefix = format!("{}/", path.as_str());
        let mut sheet_paths = Vec::new();
        collect_spreadsheet_paths(
            &self.root,
            &self.root.join(path.to_relative_path()),
            &mut sheet_paths,
        )?;
        let spreadsheet_count = sheet_paths
            .iter()
            .filter(|sheet| sheet.as_str().starts_with(&prefix))
            .count();
        Ok(FolderSummary {
            path,
            icon,
            color,
            page_count,
            spreadsheet_count,
        })
    }

    /// Renames or moves a folder and all nested pages/subfolders, optionally rewriting
    /// incoming wikilinks across the vault.
    pub fn rename_folder(
        &mut self,
        from: &FolderPath,
        to: &FolderPath,
        update_links: bool,
    ) -> Result<FolderSummary, VaultError> {
        let _lock = self.acquire_lock()?;
        let from_abs = self.root.join(from.to_relative_path());
        let to_abs = self.root.join(to.to_relative_path());
        if !from_abs.is_dir() {
            return Err(VaultError::NotFound(from.to_string()));
        }
        if from == to {
            let meta = self.load_folder_meta();
            let entry = meta.get(from);
            return self.folder_summary(
                from.clone(),
                entry.and_then(|m| m.icon.clone()),
                entry.and_then(|m| m.color.clone()),
            );
        }
        let from_prefix = format!("{}/", from.as_str());
        if to.as_str().starts_with(&from_prefix) {
            return Err(VaultError::InvalidFolderOp(format!(
                "cannot move folder '{from}' into its own descendant '{to}'"
            )));
        }
        let same_folder = to_abs.exists() && same_file_on_disk(&from_abs, &to_abs);
        if to_abs.exists() && !same_folder {
            return Err(VaultError::FolderAlreadyExists(to.clone()));
        }

        let before_candidates = self.index.load_link_candidates()?;
        let contents = inspect_folder_contents(&self.root, &from_abs)?;
        let mut moves: Vec<(PagePath, PagePath)> = Vec::new();
        let mut incoming_sources: HashSet<PagePath> = HashSet::new();
        let mut renames: Vec<(VaultItemPath, VaultItemPath)> = Vec::new();
        for old_page in &contents.pages {
            if let Some(rel) = old_page.as_str().strip_prefix(&from_prefix) {
                let new_page = PagePath::new(format!("{}/{rel}", to.as_str()))?;
                if update_links {
                    incoming_sources.extend(
                        self.index
                            .backlinks(old_page)?
                            .into_iter()
                            .map(|b| b.source_path),
                    );
                }
                renames.push((
                    VaultItemPath::Page(old_page.clone()),
                    VaultItemPath::Page(new_page.clone()),
                ));
                moves.push((old_page.clone(), new_page));
            }
        }
        let sheet_moves: Vec<(SpreadsheetPath, SpreadsheetPath)> = contents
            .sheets
            .iter()
            .filter_map(|old_sheet| {
                old_sheet
                    .as_str()
                    .strip_prefix(&from_prefix)
                    .and_then(|rel| {
                        SpreadsheetPath::new(format!("{}/{rel}", to.as_str()))
                            .ok()
                            .map(|new_sheet| (old_sheet.clone(), new_sheet))
                    })
            })
            .collect();
        for (old_sheet, new_sheet) in &sheet_moves {
            if update_links {
                incoming_sources.extend(
                    self.index
                        .backlinks_to(&VaultItemPath::Spreadsheet(old_sheet.clone()))?
                        .into_iter()
                        .map(|b| b.source_path),
                );
            }
            renames.push((
                VaultItemPath::Spreadsheet(old_sheet.clone()),
                VaultItemPath::Spreadsheet(new_sheet.clone()),
            ));
        }

        if let Some(parent) = to_abs.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&from_abs, &to_abs)?;

        // Record every moved managed file in the self-write cache so the watcher
        // does not report Rain's folder rename as external deletes and creates.
        if let Ok(mut cache) = self.self_writes.lock() {
            for (old_page, new_page) in &moves {
                let old_abs = self.root.join(old_page.to_relative_path());
                let new_abs = self.root.join(new_page.to_relative_path());
                if let Ok(bytes) = fs::read(&new_abs) {
                    cache.record_write(new_page, &bytes);
                }
                if old_abs.exists() {
                    if let Ok(bytes) = fs::read(&old_abs) {
                        cache.record_write(old_page, &bytes);
                    }
                } else {
                    cache.record_delete(old_page);
                }
            }
            for (old_sheet, new_sheet) in &sheet_moves {
                let old_abs = self.root.join(old_sheet.to_relative_path());
                let new_abs = self.root.join(new_sheet.to_relative_path());
                if let Ok(bytes) = fs::read(&new_abs) {
                    cache.record_spreadsheet_write(new_sheet, &bytes);
                }
                if old_abs.exists() {
                    if let Ok(bytes) = fs::read(&old_abs) {
                        cache.record_spreadsheet_write(old_sheet, &bytes);
                    }
                } else {
                    cache.record_spreadsheet_delete(old_sheet);
                }
            }
        }

        // Carry Spreadsheet revisions and cached contents to their new paths.
        {
            let mut store = self
                .spreadsheets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (old_sheet, new_sheet) in &sheet_moves {
                store.rename_path(old_sheet, new_sheet);
            }
        }

        // Update index entries for moved pages and Sheets.
        for (old_page, new_page) in &moves {
            self.index.remove_page(old_page)?;
            let _ = self.index.reindex_file(&self.root, new_page, None)?;
        }
        for (old_sheet, new_sheet) in &sheet_moves {
            self.index
                .rename_spreadsheet_index(old_sheet, new_sheet, new_sheet.file_stem())?;
        }

        // Rewrite only links that resolved to a moved Page or Spreadsheet before.
        if update_links {
            let after_candidates = self.index.load_link_candidates()?;
            for src in incoming_sources {
                let actual_src = if let Some(rel) = src.as_str().strip_prefix(&from_prefix) {
                    PagePath::new(format!("{}/{rel}", to.as_str()))?
                } else {
                    src
                };
                self.rewrite_source_page(
                    &actual_src,
                    &renames,
                    &before_candidates,
                    &after_candidates,
                )?;
            }
        }

        // Remap folder metadata for `from` and every nested descendant key.
        let old_meta = self.load_folder_meta();
        let mut new_meta = BTreeMap::new();
        for (k, v) in old_meta {
            if k == *from {
                new_meta.insert(to.clone(), v);
            } else if let Some(rel) = k.as_str().strip_prefix(&from_prefix) {
                if let Ok(mapped) = FolderPath::new(format!("{}/{rel}", to.as_str())) {
                    new_meta.insert(mapped, v);
                }
            } else {
                new_meta.insert(k, v);
            }
        }
        self.save_folder_meta(&new_meta)?;

        let entry = new_meta.get(to);
        self.folder_summary(
            to.clone(),
            entry.and_then(|m| m.icon.clone()),
            entry.and_then(|m| m.color.clone()),
        )
    }

    /// Deletes a folder. By default moves contained Pages and Spreadsheets (including
    /// damaged ones) into `.rain/trash/` and removes the directory tree. Refuses
    /// before changing anything when the folder holds files Rain does not manage.
    pub fn delete_folder(&mut self, path: &FolderPath, permanent: bool) -> Result<(), VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.root.join(path.to_relative_path());
        if !abs.is_dir() {
            return Err(VaultError::NotFound(path.to_string()));
        }

        let contents = inspect_folder_contents(&self.root, &abs)?;
        if !permanent && !contents.unmanaged.is_empty() {
            return Err(VaultError::InvalidFolderOp(format!(
                "folder '{path}' contains files Rain does not manage: {}",
                contents.unmanaged.join(", ")
            )));
        }
        let indexed_pages: Vec<PagePath> = self
            .index
            .list_pages(Some(path.as_str()))?
            .into_iter()
            .map(|p| p.path)
            .collect();

        if permanent {
            if let Ok(mut cache) = self.self_writes.lock() {
                for p in &contents.pages {
                    cache.record_delete(p);
                }
                for s in &contents.sheets {
                    cache.record_spreadsheet_delete(s);
                }
            }
            for p in &indexed_pages {
                let _ = self.index.remove_page(p);
            }
            for p in &contents.pages {
                let _ = self.index.remove_page(p);
            }
            {
                let mut store = self
                    .spreadsheets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                store.remove_under_folder(path);
            }
            self.index.remove_spreadsheet_index_under(path.as_str())?;
            fs::remove_dir_all(&abs)?;
        } else {
            let trash_dir = self.root.join(".rain").join("trash");
            fs::create_dir_all(&trash_dir)?;
            let now = Utc::now();
            let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
            let deleted_at = now.to_rfc3339();
            let mut manifest_entries = Vec::new();
            for p in &contents.pages {
                let source = self.abs_path(p);
                let title = page_title_on_disk(&self.root, p);
                let dest = trash_destination(&trash_dir, &stamp, p.as_str(), ".md");
                if let Ok(mut cache) = self.self_writes.lock() {
                    cache.record_delete(p);
                }
                fs::rename(&source, &dest)?;
                manifest_entries.push((
                    trash_filename(&dest),
                    TrashManifestEntry {
                        kind: TrashItemKind::Page,
                        original_path: p.as_str().to_owned(),
                        title,
                        deleted_at: deleted_at.clone(),
                    },
                ));
            }
            for s in &contents.sheets {
                let source = self.root.join(s.to_relative_path());
                let dest = trash_destination(&trash_dir, &stamp, s.as_str(), ".sheet");
                if let Ok(mut cache) = self.self_writes.lock() {
                    cache.record_spreadsheet_delete(s);
                }
                fs::rename(&source, &dest)?;
                manifest_entries.push((
                    trash_filename(&dest),
                    TrashManifestEntry {
                        kind: TrashItemKind::Spreadsheet,
                        original_path: s.as_str().to_owned(),
                        title: s.file_stem().to_owned(),
                        deleted_at: deleted_at.clone(),
                    },
                ));
            }
            self.add_trash_manifest_entries(manifest_entries)?;
            for p in &indexed_pages {
                let _ = self.index.remove_page(p);
            }
            for p in &contents.pages {
                let _ = self.index.remove_page(p);
            }
            {
                let mut store = self
                    .spreadsheets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                store.remove_under_folder(path);
            }
            self.index.remove_spreadsheet_index_under(path.as_str())?;
            remove_folder_tree_safely(&self.root, &abs)?;
            if abs.exists() {
                return Err(VaultError::InvalidFolderOp(format!(
                    "folder '{path}' could not be completely removed"
                )));
            }
        }

        let prefix = format!("{}/", path.as_str());
        let mut meta = self.load_folder_meta();
        meta.retain(|k, _| k != path && !k.as_str().starts_with(&prefix));
        self.save_folder_meta(&meta)?;

        Ok(())
    }

    /// Lists deleted Pages and Spreadsheets held in `.rain/trash/`, newest first.
    pub fn list_trash(&self) -> Result<Vec<TrashItem>, VaultError> {
        let trash_dir = self.root.join(".rain").join("trash");
        if !trash_dir.is_dir() {
            return Ok(Vec::new());
        }
        let manifest = self.load_trash_manifest();
        let mut items = Vec::new();
        for entry in fs::read_dir(&trash_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            if id.starts_with('.') {
                continue;
            }
            let kind = if id.ends_with(".md") {
                TrashItemKind::Page
            } else if id.ends_with(".sheet") {
                TrashItemKind::Spreadsheet
            } else {
                continue;
            };
            let meta = entry.metadata().ok();
            let size_bytes = meta.as_ref().map_or(0, std::fs::Metadata::len);
            if let Some(saved) = manifest.get(&id) {
                items.push(TrashItem {
                    id,
                    kind,
                    original_path: saved.original_path.clone(),
                    title: saved.title.clone(),
                    deleted_at: saved.deleted_at.clone(),
                    size_bytes,
                });
            } else {
                let mtime = meta.and_then(|m| m.modified().ok());
                let (original_path, title, deleted_at) = legacy_trash_metadata(&id, kind, mtime);
                items.push(TrashItem {
                    id,
                    kind,
                    original_path,
                    title,
                    deleted_at,
                    size_bytes,
                });
            }
        }
        items.sort_by(|a, b| {
            b.deleted_at
                .cmp(&a.deleted_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(items)
    }

    /// Restores one Trash item to its original path (or `dest_override`).
    ///
    /// Never overwrites an existing file: returns `AlreadyExists` /
    /// `SpreadsheetAlreadyExists` unless `rename_on_conflict` chooses a
    /// ` (restored)` suffixed name.
    pub fn restore_from_trash(
        &mut self,
        id: &str,
        dest_override: Option<&str>,
        rename_on_conflict: bool,
    ) -> Result<RestoreOutcome, VaultError> {
        validate_trash_id(id)?;
        let _lock = self.acquire_lock()?;
        let trash_dir = self.root.join(".rain").join("trash");
        let source = trash_dir.join(id);
        if !source.is_file() {
            return Err(VaultError::NotFound(id.to_owned()));
        }
        let kind = if id.ends_with(".md") {
            TrashItemKind::Page
        } else if id.ends_with(".sheet") {
            TrashItemKind::Spreadsheet
        } else {
            return Err(VaultError::NotFound(format!(
                "trash item '{id}' is not a Page or Spreadsheet"
            )));
        };
        let manifest = self.load_trash_manifest();
        let original_path = if let Some(saved) = manifest.get(id) {
            saved.original_path.clone()
        } else {
            let mtime = fs::metadata(&source).ok().and_then(|m| m.modified().ok());
            legacy_trash_metadata(id, kind, mtime).0
        };
        let raw_target = dest_override
            .map(str::to_owned)
            .unwrap_or_else(|| original_path.clone());
        let outcome = match kind {
            TrashItemKind::Page => {
                let target = PagePath::new(&raw_target)?;
                let target = if fs::symlink_metadata(self.abs_path(&target)).is_ok() {
                    if !rename_on_conflict {
                        return Err(VaultError::AlreadyExists(target));
                    }
                    self.next_restored_page_path(&target)
                } else {
                    target
                };
                let target_abs = self.abs_path(&target);
                let bytes = fs::read(&source)?;
                if let Some(parent) = target_abs.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::rename(&source, &target_abs)?;
                if let Ok(mut cache) = self.self_writes.lock() {
                    cache.record_write(&target, &bytes);
                }
                let page =
                    self.index
                        .reindex_file(&self.root, &target, Some(PageRevision::new(1)))?;
                RestoreOutcome {
                    kind,
                    restored_path: target.as_str().to_owned(),
                    page: Some(page),
                    spreadsheet: None,
                }
            }
            TrashItemKind::Spreadsheet => {
                let target = SpreadsheetPath::new(&raw_target)?;
                let target =
                    if fs::symlink_metadata(self.root.join(target.to_relative_path())).is_ok() {
                        if !rename_on_conflict {
                            return Err(VaultError::SpreadsheetAlreadyExists(target));
                        }
                        self.next_restored_spreadsheet_path(&target)
                    } else {
                        target
                    };
                let target_abs = self.root.join(target.to_relative_path());
                let bytes = fs::read(&source)?;
                if let Some(parent) = target_abs.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::rename(&source, &target_abs)?;
                if let Ok(mut cache) = self.self_writes.lock() {
                    cache.record_spreadsheet_write(&target, &bytes);
                }
                self.resync_spreadsheets_with_lock(std::slice::from_ref(&target), false)?;
                let parsed = {
                    let store = self
                        .spreadsheets
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match store.contents.get(&target).map(|content| &content.state) {
                        Some(CachedSpreadsheetState::Valid { spreadsheet }) => {
                            Some(Arc::clone(spreadsheet))
                        }
                        _ => None,
                    }
                };
                if let Some(spreadsheet) = parsed {
                    let meta = fs::metadata(&target_abs)?;
                    let (mtime_ns, size_bytes) = stat_tuple(&meta);
                    let digest = hex::encode(Sha256::digest(&bytes));
                    let title = target.file_stem().to_owned();
                    let (sheet_names, rows) = index_sheets_from_spreadsheet(&spreadsheet);
                    self.index.write_spreadsheet_stored_full(
                        &target,
                        &title,
                        &SpreadsheetFileStamp {
                            digest,
                            mtime_ns,
                            size_bytes,
                        },
                        &sheet_names,
                        &rows,
                    )?;
                }
                let summary = self.spreadsheet_summary_for(&target)?;
                RestoreOutcome {
                    kind,
                    restored_path: target.as_str().to_owned(),
                    page: None,
                    spreadsheet: Some(summary),
                }
            }
        };
        self.remove_trash_manifest_entry(id)?;
        if outcome.page.is_some() {
            let source = self.activity_source();
            self.record_activity(
                source,
                "page.restored_from_trash",
                &outcome.restored_path,
                "Restored from Trash",
                None,
            );
        }
        Ok(outcome)
    }

    /// Permanently deletes one item from `.rain/trash/`.
    pub fn delete_trash_item(&mut self, id: &str) -> Result<(), VaultError> {
        validate_trash_id(id)?;
        let _lock = self.acquire_lock()?;
        let source = self.root.join(".rain").join("trash").join(id);
        if !source.is_file() {
            return Err(VaultError::NotFound(id.to_owned()));
        }
        fs::remove_file(&source)?;
        self.remove_trash_manifest_entry(id)?;
        Ok(())
    }

    /// Permanently deletes every Page and Spreadsheet in `.rain/trash/`.
    pub fn empty_trash(&mut self) -> Result<usize, VaultError> {
        let _lock = self.acquire_lock()?;
        let trash_dir = self.root.join(".rain").join("trash");
        let mut deleted = 0usize;
        if trash_dir.is_dir() {
            for entry in fs::read_dir(&trash_dir)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if !(name.ends_with(".md") || name.ends_with(".sheet")) {
                    continue;
                }
                fs::remove_file(entry.path())?;
                deleted += 1;
            }
        }
        self.save_trash_manifest(&BTreeMap::new())?;
        Ok(deleted)
    }

    fn spreadsheet_summary_for(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<SpreadsheetSummary, VaultError> {
        let store = self
            .spreadsheets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(content) = store.contents.get(path) else {
            return Err(VaultError::NotFound(path.to_string()));
        };
        let rev = store
            .revisions
            .get(path)
            .map_or(SpreadsheetRevision::default(), |record| record.rev);
        Ok(match &content.state {
            CachedSpreadsheetState::Valid { spreadsheet } => SpreadsheetSummary {
                path: path.clone(),
                rev,
                sheets: spreadsheet.sheet_names(),
                problem: None,
            },
            CachedSpreadsheetState::Invalid { error, .. } => SpreadsheetSummary {
                path: path.clone(),
                rev,
                sheets: Vec::new(),
                problem: Some(error.clone()),
            },
        })
    }

    fn next_restored_page_path(&self, target: &PagePath) -> PagePath {
        let folder = target.folder();
        let stem = target.file_stem();
        let mut n = 1usize;
        loop {
            let suffix = if n == 1 {
                " (restored)".to_owned()
            } else {
                format!(" (restored {n})")
            };
            let name = format!("{stem}{suffix}.md");
            let raw = match folder {
                Some(folder) => format!("{folder}/{name}"),
                None => name,
            };
            if let Ok(candidate) = PagePath::new(&raw)
                && fs::symlink_metadata(self.abs_path(&candidate)).is_err()
            {
                return candidate;
            }
            n = n.saturating_add(1);
        }
    }

    fn next_restored_spreadsheet_path(&self, target: &SpreadsheetPath) -> SpreadsheetPath {
        let folder = target.folder();
        let stem = target.file_stem();
        let mut n = 1usize;
        loop {
            let suffix = if n == 1 {
                " (restored)".to_owned()
            } else {
                format!(" (restored {n})")
            };
            let name = format!("{stem}{suffix}.sheet");
            let raw = match folder {
                Some(folder) => format!("{folder}/{name}"),
                None => name,
            };
            if let Ok(candidate) = SpreadsheetPath::new(&raw)
                && fs::symlink_metadata(self.root.join(candidate.to_relative_path())).is_err()
            {
                return candidate;
            }
            n = n.saturating_add(1);
        }
    }

    fn trash_manifest_path(&self) -> PathBuf {
        self.root.join(".rain").join("trash.json")
    }

    fn load_trash_manifest(&self) -> BTreeMap<String, TrashManifestEntry> {
        let path = self.trash_manifest_path();
        if !path.exists() {
            return BTreeMap::new();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_trash_manifest(
        &self,
        manifest: &BTreeMap<String, TrashManifestEntry>,
    ) -> Result<(), VaultError> {
        let path = self.trash_manifest_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(manifest)?;
        crate::atomic::write_atomic(&path, &json, ".rain-trash-tmp", None)?;
        Ok(())
    }

    fn add_trash_manifest_entries(
        &self,
        entries: Vec<(String, TrashManifestEntry)>,
    ) -> Result<(), VaultError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut manifest = self.load_trash_manifest();
        for (id, entry) in entries {
            manifest.insert(id, entry);
        }
        self.save_trash_manifest(&manifest)
    }

    fn remove_trash_manifest_entry(&self, id: &str) -> Result<(), VaultError> {
        let mut manifest = self.load_trash_manifest();
        if manifest.remove(id).is_some() {
            self.save_trash_manifest(&manifest)?;
        }
        Ok(())
    }

    fn folder_meta_path(&self) -> PathBuf {
        self.root.join(".rain").join("folders.json")
    }

    fn views_path(&self) -> PathBuf {
        self.root.join(".rain").join("views.json")
    }

    fn save_views(&self, views: &[SavedView]) -> Result<(), VaultError> {
        let path = self.views_path();
        let parent = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(&ViewsFile {
            views: views.to_vec(),
        })?;
        crate::atomic::write_atomic(&path, &json, ".rain-views-tmp", Some(0o600))?;
        Ok(())
    }

    fn load_folder_meta(&self) -> BTreeMap<FolderPath, FolderMeta> {
        let path = self.folder_meta_path();
        if !path.exists() {
            return BTreeMap::new();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_folder_meta(&self, meta: &BTreeMap<FolderPath, FolderMeta>) -> Result<(), VaultError> {
        let path = self.folder_meta_path();
        let parent = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(meta)?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".rain-folders-tmp-{}-{seq}", std::process::id()));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(&json)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;
        Ok(())
    }

    fn calendar_prefs_path(&self) -> PathBuf {
        self.root.join(".rain").join("calendar.json")
    }

    /// Loads persisted calendar preferences from `.rain/calendar.json`.
    #[must_use]
    pub fn load_calendar_preferences(&self) -> CalendarPreferences {
        let path = self.calendar_prefs_path();
        if !path.exists() {
            return CalendarPreferences::default();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Saves calendar preferences atomically to `.rain/calendar.json` (`0600` on Unix).
    pub fn save_calendar_preferences(&self, prefs: &CalendarPreferences) -> Result<(), VaultError> {
        let path = self.calendar_prefs_path();
        let parent = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(prefs)?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".rain-cal-tmp-{}-{seq}", std::process::id()));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
            }
            file.write_all(&json)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;
        Ok(())
    }

    fn daily_prefs_path(&self) -> PathBuf {
        self.root.join(".rain").join("daily.json")
    }

    /// Loads persisted Daily Notes preferences from `.rain/daily.json`.
    #[must_use]
    pub fn load_daily_preferences(&self) -> DailyNotesPreferences {
        let path = self.daily_prefs_path();
        if !path.exists() {
            return DailyNotesPreferences::default();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Saves Daily Notes preferences atomically to `.rain/daily.json` (`0600` on Unix).
    pub fn save_daily_preferences(&self, prefs: &DailyNotesPreferences) -> Result<(), VaultError> {
        let normalized = prefs.normalized()?;
        let path = self.daily_prefs_path();
        let parent = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(&normalized)?;
        crate::atomic::write_atomic(&path, &json, ".rain-daily-tmp", Some(0o600))?;
        Ok(())
    }

    fn template_prefs_path(&self) -> PathBuf {
        self.root.join(".rain").join("templates.json")
    }

    /// Loads persisted Page Template preferences from `.rain/templates.json`.
    #[must_use]
    pub fn load_template_preferences(&self) -> TemplatePreferences {
        let path = self.template_prefs_path();
        if !path.exists() {
            return TemplatePreferences::default();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Saves Page Template preferences atomically to `.rain/templates.json` (0600 on Unix).
    pub fn save_template_preferences(&self, prefs: &TemplatePreferences) -> Result<(), VaultError> {
        let normalized = prefs.normalized()?;
        let path = self.template_prefs_path();
        let parent = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;
        let json = serde_json::to_vec_pretty(&normalized)?;
        crate::atomic::write_atomic(&path, &json, ".rain-templates-tmp", Some(0o600))?;
        Ok(())
    }

    /// Lists plain Markdown templates under the configured templates folder, sorted by name.
    pub fn list_templates(&self) -> Result<Vec<TemplateSummary>, VaultError> {
        let prefs = self.load_template_preferences().normalized()?;
        if prefs.folder.is_empty() {
            return Ok(Vec::new());
        }
        let folder = FolderPath::new(&prefs.folder)?;
        let base = self.root.join(folder.to_relative_path());
        if !base.is_dir() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        collect_template_files(&base, &mut files)?;
        let rel_prefix = format!("{}/", folder.as_str());
        let mut out = Vec::new();
        for abs in files {
            let Ok(rel) = abs.strip_prefix(&self.root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let Ok(path) = PagePath::new(&rel_str) else {
                continue;
            };
            let Some(name) = rel_str
                .strip_prefix(&rel_prefix)
                .and_then(|rest| rest.strip_suffix(".md"))
            else {
                continue;
            };
            let raw = fs::read_to_string(&abs)?;
            let title = parse_markdown(path.clone(), PageRevision::new(1), &raw).title;
            out.push(TemplateSummary {
                path,
                name: name.to_owned(),
                title,
            });
        }
        out.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(out)
    }

    fn render_template_markdown(
        &self,
        template_path: &PagePath,
        dest: &PagePath,
        title: Option<String>,
        vars: Option<TemplateVars>,
        extra_overrides: &BTreeMap<String, String>,
    ) -> Result<(Frontmatter, String), VaultError> {
        let abs = self.abs_path(template_path);
        if !abs.is_file() {
            return Err(VaultError::NotFound(template_path.to_string()));
        }
        let raw = fs::read_to_string(&abs)?;
        let effective_title = title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| dest.file_stem().to_owned());
        let vars = vars.unwrap_or_else(|| TemplateVars::for_now(effective_title.clone()));
        let rendered = render_template(&raw, &vars);
        let (mut fm, body) = parse_frontmatter(&rendered);
        let now = Utc::now().to_rfc3339();
        fm.id = Some(generate_id()?);
        fm.title = Some(effective_title);
        fm.created = Some(now.clone());
        fm.updated = Some(now);
        for (key, value) in extra_overrides {
            fm.extra.insert(key.clone(), value.clone());
        }
        Ok((fm, body.to_owned()))
    }

    /// Creates a new page from a template, substituting template variables and keeping custom
    /// frontmatter keys while generating fresh id/title/created/updated fields.
    pub fn create_page_from_template(
        &mut self,
        dest: PagePath,
        template_path: &PagePath,
        title: Option<String>,
        vars: Option<TemplateVars>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        if self.abs_path(&dest).exists() {
            return Err(VaultError::AlreadyExists(dest));
        }
        let (frontmatter, body) =
            self.render_template_markdown(template_path, &dest, title, vars, &BTreeMap::new())?;
        if let Some(folder) = dest.folder() {
            fs::create_dir_all(self.root.join(folder))?;
        }
        let parsed = parse_markdown(dest.clone(), PageRevision::new(1), &body);
        let markdown = serialize_markdown(&frontmatter, &parsed.blocks);
        self.write_atomic(&dest, markdown.as_bytes())?;
        self.index
            .reindex_file(&self.root, &dest, Some(PageRevision::new(1)))
    }

    /// Opens the Daily Note for `date`, creating and indexing it when missing.
    pub fn open_or_create_daily_note(
        &mut self,
        date: NaiveDate,
    ) -> Result<(Page, bool), VaultError> {
        let prefs = self.load_daily_preferences().normalized()?;
        let date_str = date.format("%Y-%m-%d").to_string();
        let file_name = format!("{date_str}.md");
        let path = if prefs.folder.is_empty() {
            PagePath::new(&file_name)?
        } else {
            FolderPath::new(&prefs.folder)?.join_page(&file_name)?
        };

        if self.abs_path(&path).exists() {
            if self.index.get_rev(&path)?.is_none() {
                self.index
                    .reindex_file(&self.root, &path, Some(PageRevision::new(1)))?;
            }
            return self.read_page_by_path(&path).map(|page| (page, false));
        }

        if let Some(folder) = path.folder() {
            fs::create_dir_all(self.root.join(folder))?;
        }
        let template_prefs = self.load_template_preferences().normalized()?;
        let template_path = template_prefs
            .daily_template
            .as_deref()
            .and_then(|raw| PagePath::new(raw).ok())
            .filter(|template| self.abs_path(template).is_file());
        if let Some(template_path) = template_path {
            let vars = TemplateVars::for_date(date_str.clone(), date);
            let page = self.create_page_from_template(
                path.clone(),
                &template_path,
                Some(date_str),
                Some(vars),
            )?;
            return Ok((page, true));
        }
        let page = self.create_page(path, Some(date_str), None)?;
        Ok((page, true))
    }

    /// Replaces the disposable calendar sources and events cache in `.rain/index.db`.
    pub fn replace_calendar_cache(
        &mut self,
        sources: &[CalendarSource],
        events: &[CalendarEvent],
    ) -> Result<(), VaultError> {
        self.index.replace_calendar_cache(sources, events)
    }

    /// Lists cached calendar sources merged with `.rain/calendar.json` enabled toggles.
    pub fn list_calendars(&self) -> Result<Vec<CalendarSource>, VaultError> {
        let prefs = self.load_calendar_preferences();
        self.index.list_calendars(&prefs.disabled_calendar_ids)
    }

    /// Lists cached calendar events intersecting `[from_iso, to_iso]`.
    pub fn list_calendar_events(
        &self,
        from_iso: Option<&str>,
        to_iso: Option<&str>,
        include_disabled: bool,
    ) -> Result<Vec<CalendarEvent>, VaultError> {
        let prefs = self.load_calendar_preferences();
        self.index.list_calendar_events(
            from_iso,
            to_iso,
            &prefs.disabled_calendar_ids,
            include_disabled,
        )
    }

    /// Looks up or idempotently creates a linked Markdown event note for `event_uid`.
    pub fn create_or_open_event_note(&mut self, event_uid: &str) -> Result<Page, VaultError> {
        if let Some(existing) = self.index.find_page_by_calendar_event_uid(event_uid)?
            && self.abs_path(&existing).exists()
        {
            return self.read_page_by_path(&existing);
        }

        let event = self
            .index
            .get_calendar_event(event_uid)?
            .ok_or_else(|| VaultError::NotFound(format!("calendar event {event_uid}")))?;

        let prefs = self.load_calendar_preferences();
        let date_prefix = if event.start_at.len() >= 10 {
            event.start_at[..10].to_owned()
        } else {
            Utc::now().format("%Y-%m-%d").to_string()
        };
        let clean_title = sanitize_meeting_title(&event.title);
        let base_stem = format!("{date_prefix} - {clean_title}");
        let folder_prefix = prefs.events_folder.trim().trim_matches('/').to_owned();
        let valid_folder = (!folder_prefix.is_empty())
            .then(|| FolderPath::new(&folder_prefix).ok())
            .flatten();

        let make_candidate = |suffix: usize| -> Result<PagePath, VaultError> {
            let stem = if suffix == 0 {
                base_stem.clone()
            } else {
                format!("{base_stem} ({suffix})")
            };
            let raw = match &valid_folder {
                Some(f) => format!("{}/{stem}.md", f.as_str()),
                None => format!("{stem}.md"),
            };
            Ok(PagePath::new(raw)?)
        };

        let mut candidate = make_candidate(0)?;
        let mut n = 2usize;
        while self.abs_path(&candidate).exists() {
            candidate = make_candidate(n)?;
            n += 1;
        }

        let local_date = chrono::DateTime::parse_from_rfc3339(&event.start_at)
            .ok()
            .map(|dt| dt.with_timezone(&Local).date_naive())
            .or_else(|| NaiveDate::parse_from_str(&date_prefix, "%Y-%m-%d").ok())
            .unwrap_or_else(|| Local::now().date_naive());
        let template_prefs = self.load_template_preferences().normalized()?;
        let template_path = template_prefs
            .event_template
            .as_deref()
            .and_then(|raw| PagePath::new(raw).ok())
            .filter(|template| self.abs_path(template).is_file());
        if let Some(template_path) = template_path {
            let mut overrides = BTreeMap::new();
            overrides.insert("calendar_event_uid".to_owned(), event.uid.clone());
            overrides.insert("calendar".to_owned(), event.calendar_title.clone());
            let _lock = self.acquire_lock()?;
            let (frontmatter, body) = self.render_template_markdown(
                &template_path,
                &candidate,
                Some(event.title.clone()),
                Some(TemplateVars::for_date(event.title.clone(), local_date)),
                &overrides,
            )?;
            if let Some(folder) = candidate.folder() {
                fs::create_dir_all(self.root.join(folder))?;
            }
            let parsed = parse_markdown(candidate.clone(), PageRevision::new(1), &body);
            let serialized = serialize_markdown(&frontmatter, &parsed.blocks);
            self.write_atomic(&candidate, serialized.as_bytes())?;
            let page =
                self.index
                    .reindex_file(&self.root, &candidate, Some(PageRevision::new(1)))?;
            return Ok(page);
        }

        let now = Utc::now().to_rfc3339();
        let mut extra = BTreeMap::new();
        extra.insert("calendar_event_uid".to_owned(), event.uid.clone());
        extra.insert("calendar".to_owned(), event.calendar_title.clone());
        let fm = Frontmatter {
            id: None,
            title: Some(event.title.clone()),
            created: Some(now.clone()),
            updated: Some(now),
            extra,
            source: None,
        };

        let when_str = if event.all_day {
            format!("{date_prefix} (All day)")
        } else {
            format!("{} – {}", event.start_at, event.end_at)
        };
        let mut meta_lines = vec![
            format!("**When:** {when_str}"),
            format!("**Calendar:** {} ({})", event.calendar_title, event.account),
        ];
        if let Some(ref loc) = event.location
            && !loc.trim().is_empty()
        {
            meta_lines.push(format!("**Location:** {}", loc.trim()));
        }
        if let Some(ref url) = event.url
            && !url.trim().is_empty()
        {
            meta_lines.push(format!("**Link:** {}", url.trim()));
        }

        let blocks = vec![
            Block {
                id: "b0".to_owned(),
                indent: 0,
                kind: BlockKind::Heading {
                    level: 1,
                    text: event.title.clone(),
                },
            },
            Block {
                id: "b1".to_owned(),
                indent: 0,
                kind: BlockKind::Paragraph {
                    text: meta_lines.join("  \n"),
                },
            },
            Block {
                id: "b2".to_owned(),
                indent: 0,
                kind: BlockKind::Heading {
                    level: 2,
                    text: "Notes".to_owned(),
                },
            },
            Block {
                id: "b3".to_owned(),
                indent: 0,
                kind: BlockKind::Paragraph {
                    text: String::new(),
                },
            },
            Block {
                id: "b4".to_owned(),
                indent: 0,
                kind: BlockKind::Heading {
                    level: 2,
                    text: "Action Items".to_owned(),
                },
            },
            Block {
                id: "b5".to_owned(),
                indent: 0,
                kind: BlockKind::Todo {
                    checked: false,
                    text: String::new(),
                },
            },
        ];

        let serialized = serialize_markdown(&fm, &blocks);
        let _lock = self.acquire_lock()?;
        self.write_atomic(&candidate, serialized.as_bytes())?;
        let page = self
            .index
            .reindex_file(&self.root, &candidate, Some(PageRevision::new(1)))?;
        Ok(page)
    }

    /// Resolves a wikilink target using the shared Page-first, then Spreadsheet rule.
    pub fn resolve_link(&self, target: &str) -> Result<Option<VaultItemPath>, VaultError> {
        self.index.resolve_link(target)
    }

    /// Resolves a wikilink target to a [`PagePath`] only (kept for Page callers).
    pub fn resolve_wikilink(&self, target: &str) -> Result<Option<PagePath>, VaultError> {
        Ok(self
            .resolve_link(target)?
            .and_then(|resolved| resolved.as_page().cloned()))
    }

    /// Searches indexed Pages and Spreadsheets using SQLite FTS5.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, VaultError> {
        self.index.search(query, limit)
    }

    /// Lists todos across the vault.
    pub fn list_todos(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
    ) -> Result<Vec<TodoItem>, VaultError> {
        self.index.list_todos(filter, page)
    }

    /// Lists todos filtered by completion state, optional page, and optional tag.
    pub fn list_todos_filtered(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
        tag: Option<&str>,
    ) -> Result<Vec<TodoItem>, VaultError> {
        self.index.list_todos_filtered(filter, page, tag)
    }

    /// Lists incoming backlinks pointing to `target`.
    pub fn backlinks(&self, target: &PagePath) -> Result<Vec<Backlink>, VaultError> {
        self.index.backlinks(target)
    }

    /// Lists incoming backlinks pointing to a Page or Spreadsheet target.
    pub fn backlinks_to(&self, target: &VaultItemPath) -> Result<Vec<Backlink>, VaultError> {
        self.index.backlinks_to(target)
    }

    fn rewrite_source_page(
        &mut self,
        source: &PagePath,
        renames: &[(VaultItemPath, VaultItemPath)],
        before: &LinkCandidates,
        after: &LinkCandidates,
    ) -> Result<bool, VaultError> {
        let abs = self.abs_path(source);
        if !abs.exists() {
            return Ok(false);
        }
        let content = fs::read_to_string(&abs)?;
        let rewritten = rewrite_wikilinks_for_renames(&content, renames, before, after);
        if rewritten == content {
            return Ok(false);
        }
        self.write_atomic(source, rewritten.as_bytes())?;
        self.index.reindex_file(&self.root, source, None)?;
        Ok(true)
    }

    /// Lists outgoing wikilinks from `source`.
    pub fn outgoing_links(&self, source: &PagePath) -> Result<Vec<OutgoingLink>, VaultError> {
        self.index.outgoing_links(source)
    }

    /// Resyncs specific paths reported by the filesystem watcher, skipping self-writes.
    pub fn resync_paths(&mut self, paths: &[PagePath]) -> Result<Vec<VaultEvent>, VaultError> {
        let mut events = Vec::new();
        let mut activity = Vec::new();
        let mut stale_links = StaleLinks::default();
        let mut result = Ok(());
        for path in paths {
            match self.resync_path(path, &mut stale_links) {
                Ok(Some((event, action, summary))) => {
                    events.push(event);
                    activity.push(ActivityEntry {
                        id: new_activity_id(),
                        timestamp: Utc::now().to_rfc3339(),
                        source: ActivitySource::Watcher,
                        action: action.to_owned(),
                        path: path.to_string(),
                        summary: summary.to_owned(),
                        snapshot_id: None,
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        // Pages handled before a failure are already indexed, so finish their links and activity.
        let resolved = self.index.resolve_stale_links(&stale_links);
        self.append_activity(&activity);
        result?;
        resolved?;
        Ok(events)
    }

    /// Reindexes one path and returns its event with the activity action and summary.
    fn resync_path(
        &mut self,
        path: &PagePath,
        stale_links: &mut StaleLinks,
    ) -> Result<Option<(VaultEvent, &'static str, &'static str)>, VaultError> {
        let is_self = self
            .self_writes
            .lock()
            .map(|mut cache| cache.matches_file(&self.root, path))
            .unwrap_or(false);
        if is_self {
            return Ok(None);
        }

        let existed_in_index = self.index.get_rev(path)?.is_some();
        if self.abs_path(path).exists() {
            let page =
                self.index
                    .reindex_file_deferring_links(&self.root, path, None, stale_links)?;
            let (path, rev) = (path.clone(), page.rev);
            return Ok(Some(if existed_in_index {
                (
                    VaultEvent::PageUpdated { path, rev },
                    "page.external_updated",
                    "Changed on disk",
                )
            } else {
                (
                    VaultEvent::PageCreated { path, rev },
                    "page.external_created",
                    "Created on disk",
                )
            }));
        }
        if !existed_in_index {
            return Ok(None);
        }
        self.index.remove_page_deferring_links(path, stale_links)?;
        Ok(Some((
            VaultEvent::PageDeleted { path: path.clone() },
            "page.external_deleted",
            "Deleted on disk",
        )))
    }

    /// Forces a full incremental sync of the vault against the SQLite index.
    pub fn resync_all(&mut self) -> Result<SyncReport, VaultError> {
        self.index.sync_vault(&self.root)
    }

    fn abs_path(&self, path: &PagePath) -> PathBuf {
        self.root.join(path.to_relative_path())
    }

    fn acquire_lock(&self) -> Result<VaultLockGuard, VaultError> {
        let lock_path = self.root.join(".rain").join("vault.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock()?;
        Ok(VaultLockGuard { file })
    }

    fn check_base_rev(
        &self,
        path: &PagePath,
        base_rev: Option<PageRevision>,
    ) -> Result<PageRevision, VaultError> {
        let abs = self.abs_path(path);
        let current_rev = if abs.exists() {
            self.index.get_rev(path)?.unwrap_or(PageRevision::new(1))
        } else {
            return match base_rev {
                None | Some(PageRevision(0)) => Ok(PageRevision::new(1)),
                Some(_) => Err(VaultError::NotFound(path.to_string())),
            };
        };

        if let Some(expected) = base_rev
            && expected != current_rev
        {
            let content = fs::read_to_string(&abs)?;
            let current_page = parse_markdown(path.clone(), current_rev, &content);
            return Err(VaultError::Conflict {
                current_rev,
                current_page: Box::new(current_page),
            });
        }
        Ok(current_rev.next())
    }

    fn check_base_rev_existing(
        &self,
        path: &PagePath,
        base_rev: Option<PageRevision>,
    ) -> Result<PageRevision, VaultError> {
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        self.check_base_rev(path, base_rev)
    }

    fn write_atomic(&self, path: &PagePath, bytes: &[u8]) -> Result<(), VaultError> {
        let abs = self.abs_path(path);
        let parent = abs.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;

        if let Ok(mut cache) = self.self_writes.lock() {
            cache.record_write(path, bytes);
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".rain-tmp-{}-{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &abs)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;
        Ok(())
    }

    fn write_spreadsheet_atomic(
        &self,
        path: &SpreadsheetPath,
        bytes: &[u8],
    ) -> Result<(), VaultError> {
        let abs = self.root.join(path.to_relative_path());
        let parent = abs.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;

        if let Ok(mut cache) = self.self_writes.lock() {
            cache.record_spreadsheet_write(path, bytes);
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".rain-tmp-{}-{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &abs)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;
        Ok(())
    }

    fn record_self_delete(&self, path: &PagePath) {
        if let Ok(mut cache) = self.self_writes.lock() {
            cache.record_delete(path);
        }
    }
}

fn sanitize_attachment_name(
    suggested_name: &str,
    bytes: &[u8],
) -> Result<(String, String), VaultError> {
    let file_part = suggested_name
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    let (raw_stem, raw_ext) = match file_part.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (file_part, None),
    };

    if let Some(ext) = raw_ext {
        let lower = ext.to_ascii_lowercase();
        if lower == "md" || lower == "sheet" {
            return Err(VaultError::InvalidAttachment(
                "attachment cannot use a '.md' or '.sheet' extension".to_owned(),
            ));
        }
    }

    let mut stem = sanitize_attachment_component(raw_stem);
    if stem.is_empty() {
        stem = "attachment".to_owned();
    }
    if stem.chars().count() > 64 {
        stem = stem.chars().take(64).collect();
        stem = stem.trim_end_matches(['-', '_', '.']).to_owned();
        if stem.is_empty() {
            stem = "attachment".to_owned();
        }
    }

    let ext = raw_ext
        .map(str::to_ascii_lowercase)
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 12 && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| detect_magic_extension(bytes).to_owned());

    Ok((stem, ext))
}

fn sanitize_attachment_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '.' {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches(|ch: char| ch == '-' || ch == '.')
        .to_owned()
}

fn detect_magic_extension(bytes: &[u8]) -> &'static str {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.starts_with(b"%PDF-") {
        "pdf"
    } else {
        "bin"
    }
}
fn query_property_value(page: &Page, tags: &[String], key: &str) -> Option<String> {
    let key = key.trim();
    if key.eq_ignore_ascii_case("title") {
        return Some(page.title.clone());
    }
    if key.eq_ignore_ascii_case("created") {
        return page.frontmatter.created.clone();
    }
    if key.eq_ignore_ascii_case("updated") {
        return page.frontmatter.updated.clone();
    }
    if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
        return Some(tags.join(" "));
    }
    page.frontmatter
        .extra
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.trim().to_owned())
}

fn row_property(row: &PageQueryRow, key: &str) -> Option<String> {
    row.properties
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.clone())
}

fn matches_property_filter(page: &Page, tags: &[String], filter: &PropertyFilter) -> bool {
    let actual = query_property_value(page, tags, &filter.key);
    let needle = filter.value.trim();
    match filter.op {
        FilterOp::Eq => actual.is_some_and(|value| value.trim().eq_ignore_ascii_case(needle)),
        FilterOp::NotEq => actual.is_none_or(|value| !value.trim().eq_ignore_ascii_case(needle)),
        FilterOp::Contains => actual.is_some_and(|value| {
            value
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase())
        }),
    }
}

/// Parses a strict `YYYY-MM-DD` calendar date.
pub fn parse_daily_date(raw: &str) -> Result<NaiveDate, VaultError> {
    let bytes = raw.as_bytes();
    let shaped = bytes.len() == 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit);
    if !shaped {
        return Err(VaultError::InvalidDate(raw.to_owned()));
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| VaultError::InvalidDate(raw.to_owned()))
}

fn validate_property_key(raw: &str) -> Result<String, VaultError> {
    let key = raw.trim();
    if key.is_empty() {
        return Err(VaultError::InvalidEdit(
            "property key cannot be empty".to_owned(),
        ));
    }
    let lower = key.to_ascii_lowercase();
    if matches!(lower.as_str(), "id" | "title" | "created" | "updated") {
        return Err(VaultError::InvalidEdit(format!(
            "property key '{key}' is reserved"
        )));
    }
    if key.starts_with('-')
        || key.contains(':')
        || key.contains('#')
        || key.contains('\n')
        || key.contains('\r')
        || !key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
    {
        return Err(VaultError::InvalidEdit(format!(
            "invalid property key '{key}'"
        )));
    }
    Ok(key.to_owned())
}

fn normalize_meta_opt(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn collect_template_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), VaultError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_template_files(&entry.path(), out)?;
        } else if file_type.is_file() && name_str.ends_with(".md") {
            out.push(entry.path());
        }
    }
    Ok(())
}

/// Counts the files below every folder, at any depth, keyed by folder path.
fn descendant_counts<'a>(files: impl Iterator<Item = &'a str>) -> HashMap<&'a str, usize> {
    let mut counts = HashMap::new();
    for file in files {
        for (slash, _) in file.match_indices('/') {
            *counts.entry(&file[..slash]).or_insert(0) += 1;
        }
    }
    counts
}

fn collect_vault_folders(
    root: &Path,
    dir: &Path,
    out: &mut Vec<FolderPath>,
) -> Result<(), VaultError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let full = entry.path();
        if let Ok(rel) = full.strip_prefix(root) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if let Ok(fp) = FolderPath::new(rel_str) {
                out.push(fp);
            }
        }
        collect_vault_folders(root, &full, out)?;
    }
    Ok(())
}

fn same_file_on_disk(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

fn validate_trash_id(id: &str) -> Result<(), VaultError> {
    if id.is_empty()
        || id.starts_with('.')
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.contains('\0')
    {
        return Err(VaultError::InvalidTrashId(id.to_owned()));
    }
    Ok(())
}

fn trash_filename(dest: &Path) -> String {
    dest.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn page_title_on_disk(root: &Path, path: &PagePath) -> String {
    let abs = root.join(path.to_relative_path());
    fs::read_to_string(&abs)
        .ok()
        .map(|content| parse_markdown(path.clone(), PageRevision::new(1), &content).title)
        .unwrap_or_else(|| path.file_stem().to_owned())
}

/// Derives metadata for a pre-existing Trash file missing from `.rain/trash.json`.
fn legacy_trash_metadata(
    id: &str,
    kind: TrashItemKind,
    mtime: Option<std::time::SystemTime>,
) -> (String, String, String) {
    let extension = match kind {
        TrashItemKind::Page => ".md",
        TrashItemKind::Spreadsheet => ".sheet",
    };
    let stem = id.strip_suffix(extension).unwrap_or(id);
    let (stamp, flat) = match (stem.get(..16), stem.as_bytes().get(16), stem.get(17..)) {
        (Some(stamp), Some(b'-'), Some(rest))
            if chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ").is_ok() =>
        {
            (Some(stamp), rest)
        }
        _ => (None, stem),
    };
    let flat_path = if flat.is_empty() {
        stem.to_owned()
    } else {
        flat.replace("__", "/")
    };
    let original_path = format!("{flat_path}{extension}");
    let title = flat_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(stem)
        .to_owned();
    let deleted_at = stamp
        .and_then(|stamp| {
            chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ")
                .ok()
                .map(|parsed| parsed.and_utc().to_rfc3339())
        })
        .or_else(|| mtime.map(|time| chrono::DateTime::<Utc>::from(time).to_rfc3339()))
        .unwrap_or_default();
    (original_path, title, deleted_at)
}

fn trash_destination(trash_dir: &Path, stamp: &str, vault_rel: &str, extension: &str) -> PathBuf {
    let flat = vault_rel.replace('/', "__");
    let mut dest = trash_dir.join(format!("{stamp}-{flat}"));
    let mut n = 1usize;
    while dest.exists() {
        let stem = flat.strip_suffix(extension).unwrap_or(&flat);
        dest = trash_dir.join(format!("{stamp}-{stem}-{n}{extension}"));
        n += 1;
    }
    dest
}

#[derive(Default)]
struct FolderContents {
    pages: Vec<PagePath>,
    sheets: Vec<SpreadsheetPath>,
    unmanaged: Vec<String>,
}

fn inspect_folder_contents(root: &Path, dir: &Path) -> Result<FolderContents, VaultError> {
    fn rec(root: &Path, dir: &Path, out: &mut FolderContents) -> Result<(), VaultError> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if ft.is_dir() {
                if name_str.starts_with('.') {
                    out.unmanaged.push(rel);
                    continue;
                }
                rec(root, &path, out)?;
            } else if name_str == ".DS_Store" || name_str.starts_with(".rain-tmp-") {
                continue;
            } else if ft.is_file()
                && rel.ends_with(".md")
                && let Ok(page) = PagePath::new(&rel)
            {
                out.pages.push(page);
            } else if ft.is_file()
                && rel.ends_with(".sheet")
                && let Ok(sheet) = SpreadsheetPath::new(&rel)
            {
                out.sheets.push(sheet);
            } else {
                out.unmanaged.push(rel);
            }
        }
        Ok(())
    }
    let mut contents = FolderContents::default();
    rec(root, dir, &mut contents)?;
    contents.pages.sort();
    contents.sheets.sort();
    contents.unmanaged.sort();
    Ok(contents)
}

fn remove_folder_tree_safely(root: &Path, dir: &Path) -> Result<(), VaultError> {
    if !dir.exists() {
        return Ok(());
    }
    // Check if any non-directory, non-temp files remain (e.g. attachments).
    // If empty (or only `.DS_Store`), remove cleanly; otherwise leave non-empty dir intact.
    let mut entries_to_remove = Vec::new();
    let mut has_other_files = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            remove_folder_tree_safely(root, &entry.path())?;
            if entry.path().exists() {
                has_other_files = true;
            }
        } else if name_str == ".DS_Store" || name_str.starts_with(".rain-tmp-") {
            entries_to_remove.push(entry.path());
        } else {
            has_other_files = true;
        }
    }
    if !has_other_files && dir != root {
        for p in entries_to_remove {
            let _ = fs::remove_file(p);
        }
        let _ = fs::remove_dir(dir);
    }
    Ok(())
}

fn stat_tuple(meta: &fs::Metadata) -> (i64, i64) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64);
    let size_bytes = meta.len().min(i64::MAX as u64) as i64;
    (mtime_ns, size_bytes)
}

fn generate_id() -> Result<String, VaultError> {
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(hex::encode(buf))
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if getrandom::fill(&mut buf).is_err() {
        return format!("{:x}", std::process::id());
    }
    hex::encode(buf)
}

fn new_activity_id() -> String {
    format!("{}-{}", Utc::now().timestamp_millis(), random_hex(6))
}

fn new_snapshot_id() -> String {
    let nanos = Utc::now()
        .timestamp_nanos_opt()
        .unwrap_or_else(|| Utc::now().timestamp_micros() * 1000);
    format!("{nanos:020}-{}", random_hex(4))
}

fn page_history_key(path: &PagePath) -> String {
    let mut safe = String::with_capacity(64);
    for ch in path.as_str().chars() {
        if safe.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            safe.push(ch);
        } else {
            safe.push('_');
        }
    }
    let trimmed = safe.trim_matches('_');
    let stem = if trimmed.is_empty() { "page" } else { trimmed };
    let digest = Sha256::digest(path.as_str().as_bytes());
    format!("{stem}-{}", hex::encode(&digest[..6]))
}

fn rewrite_wikilinks_for_renames(
    input: &str,
    renames: &[(VaultItemPath, VaultItemPath)],
    before: &LinkCandidates,
    after: &LinkCandidates,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut fence: Option<(u8, usize)> = None;

    for chunk in input.split_inclusive('\n') {
        let (line, ending) = match chunk.strip_suffix("\r\n") {
            Some(l) => (l, "\r\n"),
            None => match chunk.strip_suffix('\n') {
                Some(l) => (l, "\n"),
                None => (chunk, ""),
            },
        };

        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = fence {
            let count = trimmed
                .as_bytes()
                .iter()
                .take_while(|&&b| b == fence_ch)
                .count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            out.push_str(line);
            out.push_str(ending);
            continue;
        }

        if let Some((ch, len)) = detect_fence_open(trimmed) {
            fence = Some((ch, len));
            out.push_str(line);
            out.push_str(ending);
            continue;
        }

        rewrite_line_wikilinks(line, renames, before, after, &mut out);
        out.push_str(ending);
    }

    out
}

fn detect_fence_open(trimmed: &str) -> Option<(u8, usize)> {
    let bytes = trimmed.as_bytes();
    let ch = *bytes.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == ch).count();
    if count >= 3 {
        if ch == b'`' && trimmed[count..].contains('`') {
            return None;
        }
        Some((ch, count))
    } else {
        None
    }
}

fn rewrite_line_wikilinks(
    line: &str,
    renames: &[(VaultItemPath, VaultItemPath)],
    before: &LinkCandidates,
    after: &LinkCandidates,
    out: &mut String,
) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + ticks;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let close_ticks = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    if close_ticks == ticks {
                        i = j + close_ticks;
                        closed = true;
                        break;
                    }
                    j += close_ticks;
                } else {
                    j += 1;
                }
            }
            if !closed {
                i += ticks;
            }
            continue;
        }

        if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let content_start = i + 2;
            let mut j = content_start;
            let mut invalid = false;
            let mut end_idx = None;
            while j < bytes.len() {
                if bytes[j] == b']' && j + 1 < bytes.len() && bytes[j + 1] == b']' {
                    end_idx = Some(j);
                    break;
                }
                if bytes[j] == b'[' || bytes[j] == b']' {
                    invalid = true;
                    break;
                }
                j += 1;
            }
            if !invalid && let Some(end) = end_idx {
                let inner = &line[content_start..end];
                let (raw_target, alias_opt) = match inner.split_once('|') {
                    Some((t, a)) => (t.trim(), Some(a)),
                    None => (inner.trim(), None),
                };
                let resolved = resolve_link_against(before, raw_target);
                let matching = resolved.as_ref().and_then(|target| {
                    renames
                        .iter()
                        .find(|(old, _)| old == target)
                        .map(|(old, new)| (old, new))
                });
                if let Some((old, new)) = matching {
                    let replacement = replacement_wikilink_target(old, new, raw_target, after);
                    out.push_str(&line[last..i]);
                    out.push_str("[[");
                    out.push_str(&replacement);
                    if let Some(alias) = alias_opt {
                        out.push('|');
                        out.push_str(alias);
                    }
                    out.push_str("]]");
                    i = end + 2;
                    last = i;
                    continue;
                }
                i = end + 2;
                continue;
            }
        }

        i += 1;
    }

    out.push_str(&line[last..]);
}

fn replacement_wikilink_target(
    old: &VaultItemPath,
    new: &VaultItemPath,
    raw: &str,
    after: &LinkCandidates,
) -> String {
    let trimmed = raw.trim();
    let had_slash = trimmed.contains('/');
    let lower = trimmed.to_ascii_lowercase();
    let mut candidates: Vec<String> = Vec::new();
    match (old, new) {
        (_, VaultItemPath::Page(path)) => {
            let with_ext = path.as_str();
            let no_ext = path.as_str().strip_suffix(".md").unwrap_or(with_ext);
            if lower.ends_with(".md") {
                if had_slash {
                    candidates.push(with_ext.to_owned());
                } else {
                    candidates.push(path.file_name().to_owned());
                }
            } else if had_slash {
                candidates.push(no_ext.to_owned());
            } else {
                candidates.push(path.file_stem().to_owned());
            }
            if !lower.ends_with(".md") {
                candidates.push(no_ext.to_owned());
            }
            candidates.push(with_ext.to_owned());
        }
        (_, VaultItemPath::Spreadsheet(path)) => {
            let with_ext = path.as_str();
            let no_ext = path.as_str().strip_suffix(".sheet").unwrap_or(with_ext);
            if lower.ends_with(".sheet") {
                if had_slash {
                    candidates.push(with_ext.to_owned());
                } else {
                    candidates.push(path.file_name().to_owned());
                }
            } else if had_slash {
                candidates.push(no_ext.to_owned());
            } else {
                candidates.push(path.file_stem().to_owned());
            }
            if !had_slash && !lower.ends_with(".sheet") {
                candidates.push(path.file_name().to_owned());
                candidates.push(no_ext.to_owned());
            }
            candidates.push(with_ext.to_owned());
        }
    }
    for candidate in &candidates {
        if !candidate.is_empty() && resolve_link_against(after, candidate).as_ref() == Some(new) {
            return candidate.clone();
        }
    }
    new.as_str().to_owned()
}

fn collect_spreadsheet_paths(
    root: &Path,
    dir: &Path,
    out: &mut Vec<SpreadsheetPath>,
) -> Result<(), VaultError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if file_type.is_dir() {
            if name_str.eq_ignore_ascii_case(".rain") || name_str == ".git" {
                continue;
            }
            collect_spreadsheet_paths(root, &entry.path(), out)?;
        } else if file_type.is_file() {
            if name_str.starts_with(".rain-tmp-") || !name_str.ends_with(".sheet") {
                continue;
            }
            if let Ok(rel) = entry.path().strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if let Ok(path) = SpreadsheetPath::new(rel_str) {
                    out.push(path);
                }
            }
        }
    }
    Ok(())
}

fn sanitize_meeting_title(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\n' | '\r' | '\t' => ' ',
            other => other,
        };
        if mapped.is_whitespace() {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(mapped);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        return "Event".to_owned();
    }
    trimmed
        .chars()
        .take(60)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spreadsheet::CellRange;
    use tempfile::TempDir;

    #[test]
    fn repeated_read_reuses_engine_until_file_changes() {
        let tmp = TempDir::new().unwrap();
        let path = SpreadsheetPath::new("Cache.sheet").unwrap();
        fs::write(
            tmp.path().join("Cache.sheet"),
            "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=1+1\n",
        )
        .unwrap();
        let vault = Vault::open(tmp.path()).unwrap();
        let range = CellRange::parse_a1("A1").unwrap();

        let read_value = |vault: &Vault| -> String {
            let cells = vault
                .read_spreadsheet_cells(&path, None, Some(range), None, 2000)
                .unwrap();
            assert!(cells.problem.is_none());
            cells.cells[0].displayed.clone()
        };

        assert_eq!(read_value(&vault), "2");
        assert_eq!(vault.calculations.spawned_workers(), 1);
        assert_eq!(read_value(&vault), "2");
        assert_eq!(
            vault.calculations.spawned_workers(),
            1,
            "unchanged file must not rebuild the engine"
        );

        fs::write(
            tmp.path().join("Cache.sheet"),
            "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=22+1\n",
        )
        .unwrap();
        assert_eq!(read_value(&vault), "23");
        assert_eq!(vault.calculations.spawned_workers(), 2);
    }

    #[test]
    fn generation_rolls_over_when_counter_is_exhausted() {
        let tmp = TempDir::new().unwrap();
        let path = SpreadsheetPath::new("Roll.sheet").unwrap();
        fs::write(
            tmp.path().join("Roll.sheet"),
            "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n",
        )
        .unwrap();
        let vault = Vault::open(tmp.path()).unwrap();
        write_generation_file(tmp.path(), GENERATION_FILE, 1).unwrap();
        write_generation_file(tmp.path(), GENERATION_BACKUP_FILE, 1).unwrap();
        {
            let mut store = vault.spreadsheets.lock().unwrap();
            store.generation = Some(1);
            store.counter = MAX_REVISION_COUNTER;
        }
        let overview = vault.read_spreadsheet_overview(&path).unwrap();
        assert_eq!(overview.rev.value() >> REVISION_COUNTER_BITS, 2);
        assert_eq!(overview.rev.value() & u64::from(MAX_REVISION_COUNTER), 1);
        assert!(overview.rev.value() < (1 << 53));
    }

    #[test]
    fn concurrent_vaults_take_distinct_generations() {
        use std::sync::Barrier;

        let tmp = TempDir::new().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let vault_a = Vault::open(tmp.path()).unwrap();
        let vault_b = Vault::open(tmp.path()).unwrap();
        let handles: Vec<_> = [("A.sheet", vault_a), ("B.sheet", vault_b)]
            .into_iter()
            .map(|(name, mut vault)| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    vault
                        .create_spreadsheet(&SpreadsheetPath::new(name).unwrap(), None)
                        .unwrap()
                        .rev
                })
            })
            .collect();
        let revisions: Vec<u64> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap().value())
            .collect();
        assert_ne!(
            revisions[0] >> REVISION_COUNTER_BITS,
            revisions[1] >> REVISION_COUNTER_BITS
        );
        assert!(revisions.iter().all(|rev| *rev < (1 << 53)));
    }
}
