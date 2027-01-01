//! Spreadsheet screen state, visible-block fetching, live events and selection summaries.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::sheet_filter::{
    FilterState, FilterValuesRequest, FilteredStatsRequest, FilteredValue, SheetFilter,
    selection_from_display, selection_to_display, stats_run_range,
};
use crate::spreadsheet_edit::{EditMode, OverlayKind, SheetEditState};
use crate::spreadsheet_formats::PreparedFormats;
use rain_client::ClientError;
use rain_core::{
    Alignment, CellRange, CellRef, CellValue, CellValueType, ChangedRange, CondFormatOp,
    CondFormatTone, ConditionalFormatRule, EdgeDirection, EditSpreadsheetResponse, FrozenPanes,
    MAX_COLUMNS, MAX_ROWS, NamedColor, SheetCell, SheetOverview, SpreadsheetCells, SpreadsheetEdge,
    SpreadsheetOverview, SpreadsheetParseError, SpreadsheetPath, SpreadsheetRevision,
    SpreadsheetStats, StructureChange, typed_cell_text,
};
use rune::{Color, TextEdit, Tx};

use crate::app::{ActiveView, AppMsg, RainApp};
use crate::ui::grid::{
    Grid, GridAlign, GridCell, GridCellPos, GridCellStyle, GridDirection, GridEdge, GridMark,
    GridSelection, GridState, MIN_COLUMN_WIDTH, clamp_frozen_cols, clamp_frozen_rows, viewport_key,
};
use crate::ui::theme::ThemePalette;

/// Stable grid element key used by the Spreadsheet screen.
pub const SHEET_GRID_KEY: &str = "sheet-grid";
/// Fixed row height in points.
pub const ROW_HEIGHT: f32 = 26.0;
/// Column heading row height in points.
pub const HEADING_HEIGHT: f32 = 26.0;
/// Row heading column width in points (fits seven-digit row numbers).
pub const HEADING_WIDTH: f32 = 66.0;
/// Default column width in points.
pub const DEFAULT_COL_WIDTH: f32 = 96.0;
/// Block size for visible-part cell reads.
pub const BLOCK_ROWS: usize = 40;
/// Block size for visible-part cell reads.
pub const BLOCK_COLS: usize = 12;
/// Bounded number of loaded blocks kept for the active Sheet.
pub const MAX_LOADED_BLOCKS: usize = 64;
/// Delay before requesting selection statistics while selection is moving.
pub const STATS_DEBOUNCE: Duration = Duration::from_millis(100);
const BLOCK_RETRY_BASE: Duration = Duration::from_millis(400);
const BLOCK_RETRY_MAX: Duration = Duration::from_secs(8);
const STATS_RETRY_BASE: Duration = Duration::from_millis(500);
const STATS_RETRY_MAX: Duration = Duration::from_secs(8);
const OVERVIEW_DEBOUNCE: Duration = Duration::from_millis(200);
const OVERVIEW_RETRY_BASE: Duration = Duration::from_millis(500);
const OVERVIEW_RETRY_MAX: Duration = Duration::from_secs(8);
/// How long a selected cell may be unknown before the formula bar says it is loading.
pub const LOADING_INDICATOR_DELAY: Duration = Duration::from_millis(200);

pub(crate) const MAX_ROWS_USIZE: usize = MAX_ROWS as usize;
pub(crate) const MAX_COLS_USIZE: usize = MAX_COLUMNS as usize;

/// One fixed-size block of a Sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockKey {
    pub row: usize,
    pub col: usize,
}

impl BlockKey {
    pub fn row_range(self) -> std::ops::RangeInclusive<u32> {
        let start = (self.row * BLOCK_ROWS + 1) as u32;
        let end = ((self.row + 1) * BLOCK_ROWS).min(MAX_ROWS_USIZE) as u32;
        start..=end
    }

    pub fn col_range(self) -> std::ops::RangeInclusive<u32> {
        let start = (self.col * BLOCK_COLS + 1) as u32;
        let end = ((self.col + 1) * BLOCK_COLS).min(MAX_COLS_USIZE) as u32;
        start..=end
    }

    pub fn cell_range(self) -> CellRange {
        let rows = self.row_range();
        let cols = self.col_range();
        CellRange {
            start: CellRef::new(*rows.start(), *cols.start()),
            end: CellRef::new(*rows.end(), *cols.end()),
        }
    }

    pub fn contains(self, cell: CellRef) -> bool {
        let rows = self.row_range();
        let cols = self.col_range();
        cell.row >= *rows.start()
            && cell.row <= *rows.end()
            && cell.column >= *cols.start()
            && cell.column <= *cols.end()
    }

    pub fn intersects(self, range: CellRange) -> bool {
        let rows = self.row_range();
        let cols = self.col_range();
        *rows.start() <= range.end.row
            && *rows.end() >= range.start.row
            && *cols.start() <= range.end.column
            && *cols.end() >= range.start.column
    }
}

/// Request for one visible block read.
#[derive(Clone, Debug)]
pub struct BlockRequest {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub epoch: u64,
    pub fetch_gen: u64,
    pub request_id: u64,
    pub started_rev: u64,
    pub block: BlockKey,
    pub from: Option<CellRef>,
    pub range: CellRange,
}

/// Request for selection sum/average/count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsRequest {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub epoch: u64,
    pub rev: u64,
    pub range: CellRange,
}

#[derive(Default)]
struct BlockInfo {
    loaded: bool,
    needs_refresh: bool,
    stale_all: bool,
    stale_ranges: Vec<CellRange>,
    next_from: Option<CellRef>,
    in_flight: Option<(u64, u64)>,
    shown_rev: u64,
    required_gen: u64,
    failed_attempts: u32,
    retry_delay: Duration,
    retry_at: Option<Instant>,
}

/// Pending server request for a keyboard data-edge jump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeRequest {
    pub id: u64,
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub epoch: u64,
    pub selection: GridSelection,
    pub from: GridCellPos,
    pub direction: GridDirection,
    pub extend: bool,
}

/// A sort or filter dialog waiting for earlier edits and the refreshed overview.
#[derive(Clone, Debug)]
pub enum PendingSheetDialog {
    Sort {
        path: SpreadsheetPath,
        sheet: String,
        column0: usize,
        direction: rain_core::SortDirection,
        multi: bool,
    },
    Filter {
        path: SpreadsheetPath,
        sheet: String,
        column0: usize,
    },
}

/// A Cmd-arrow jump waiting for the window's earlier edits to finish saving.
#[derive(Clone, Debug)]
pub struct DeferredEdge {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub selection: GridSelection,
    pub from: GridCellPos,
    pub direction: GridDirection,
    pub extend: bool,
}

/// Live column resize gesture; changes show before the saved width arrives.
#[derive(Clone, Debug)]
pub struct ColumnResizeSession {
    pub columns: Vec<u32>,
    pub start_widths: Vec<(u32, f32)>,
    pub current: Vec<(u32, f32)>,
}

/// Operator choice shown in the conditional formatting form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CondFormatOpChoice {
    #[default]
    Gt,
    Lt,
    Gte,
    Lte,
    Eq,
    NotEq,
    Between,
    Contains,
    NotEmpty,
}

impl CondFormatOpChoice {
    pub const ALL: [Self; 9] = [
        Self::Gt,
        Self::Lt,
        Self::Gte,
        Self::Lte,
        Self::Eq,
        Self::NotEq,
        Self::Between,
        Self::Contains,
        Self::NotEmpty,
    ];

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Gt => "gt",
            Self::Lt => "lt",
            Self::Gte => "gte",
            Self::Lte => "lte",
            Self::Eq => "eq",
            Self::NotEq => "not_eq",
            Self::Between => "between",
            Self::Contains => "contains",
            Self::NotEmpty => "not_empty",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gt => ">",
            Self::Lt => "<",
            Self::Gte => "≥",
            Self::Lte => "≤",
            Self::Eq => "=",
            Self::NotEq => "≠",
            Self::Between => "between",
            Self::Contains => "contains",
            Self::NotEmpty => "not empty",
        }
    }

    #[must_use]
    pub const fn needs_value(self) -> bool {
        !matches!(self, Self::NotEmpty)
    }

    #[must_use]
    pub const fn needs_max(self) -> bool {
        matches!(self, Self::Between)
    }
}

/// State of the conditional formatting rules popover.
pub struct ConditionalFormatState {
    pub open: bool,
    pub range: TextEdit,
    pub op: CondFormatOpChoice,
    pub value: TextEdit,
    pub max: TextEdit,
    pub tone: CondFormatTone,
    pub error: Option<String>,
}

impl Default for ConditionalFormatState {
    fn default() -> Self {
        Self {
            open: false,
            range: TextEdit::new(""),
            op: CondFormatOpChoice::Gt,
            value: TextEdit::new(""),
            max: TextEdit::new(""),
            tone: CondFormatTone::Green,
            error: None,
        }
    }
}

/// State owned by the Spreadsheet screen.
pub struct SpreadsheetState {
    pub path: Option<SpreadsheetPath>,
    pub title: String,
    pub rev: Option<SpreadsheetRevision>,
    pub overview: Option<SpreadsheetOverview>,
    pub damaged_problem: Option<SpreadsheetParseError>,
    pub damaged_text: Option<String>,
    pub active_sheet: usize,
    pub cells: HashMap<CellRef, SheetCell>,
    /// Cells whose shown contents came straight from this window's latest edit reply.
    fresh_cells: HashMap<CellRef, SpreadsheetRevision>,
    pub(crate) loading_cell: Option<(CellRef, Instant)>,
    pub(crate) loading_indicator_shown: bool,
    pub selection: GridSelection,
    pub grid: GridState,
    pub col_offsets: Vec<f32>,
    pub stats: Option<SpreadsheetStats>,
    pub loading_overview: bool,
    pub calculation_problem: Option<String>,
    pub missing_notice: Option<String>,
    pub sheet_notice: Option<String>,
    pub open_error: Option<String>,
    pub epoch: u64,
    pub fetch_gen: u64,
    pub stats_inflight: Option<StatsRequest>,
    pub stats_pending_since: Option<Instant>,
    pub reset_scroll: bool,
    pub focus_pending: bool,
    pub prepared_formats: PreparedFormats,
    pub sheet_region: crate::spreadsheet_edit::SheetRegion,
    pub toolbar: crate::ui::spreadsheet_toolbar::ToolbarState,
    pub condfmt: ConditionalFormatState,
    pub chart_ui: crate::ui::sheet_charts::SheetChartUi,
    pub column_resize: Option<ColumnResizeSession>,
    pub edit: SheetEditState,
    pub clipboard: crate::sheet_clipboard::SheetClipboardState,
    pub chrome: crate::sheet_actions::SheetChromeState,
    pub filters: FilterState,
    pub sort_dialog: Option<crate::sheet_sort::SortDialogState>,
    pub filtered_stats_inflight: Option<FilteredStatsRequest>,
    applied_structure_selection_rev: Option<rain_core::SpreadsheetRevision>,
    pub pending_edge: Option<EdgeRequest>,
    pub deferred_edge: Option<DeferredEdge>,
    pub pending_dialog: Option<PendingSheetDialog>,
    pub pending_deletes: Vec<SpreadsheetPath>,
    pub next_edge_request: u64,
    pub reveal_pending: bool,
    pub stats_failed: bool,
    pub overview_refresh_failed: bool,
    overview_inflight: bool,
    overview_dirty: bool,
    overview_refresh_at: Option<Instant>,
    overview_retry_delay: Duration,
    stats_retry_delay: Duration,
    stats_retry_at: Option<Instant>,
    blocks: HashMap<BlockKey, BlockInfo>,
    lru: VecDeque<BlockKey>,
    next_request: u64,
}

impl Default for SpreadsheetState {
    fn default() -> Self {
        Self {
            path: None,
            title: String::new(),
            rev: None,
            overview: None,
            damaged_problem: None,
            damaged_text: None,
            active_sheet: 0,
            cells: HashMap::new(),
            fresh_cells: HashMap::new(),
            loading_cell: None,
            loading_indicator_shown: false,
            selection: GridSelection::single(0, 0),
            grid: GridState::new(),
            col_offsets: default_col_offsets(),
            stats: None,
            loading_overview: false,
            calculation_problem: None,
            missing_notice: None,
            sheet_notice: None,
            open_error: None,
            epoch: 0,
            fetch_gen: 0,
            stats_inflight: None,
            stats_pending_since: None,
            reset_scroll: false,
            focus_pending: false,
            prepared_formats: PreparedFormats::default(),
            sheet_region: crate::spreadsheet_edit::SheetRegion::default(),
            toolbar: crate::ui::spreadsheet_toolbar::ToolbarState::default(),
            condfmt: ConditionalFormatState::default(),
            chart_ui: crate::ui::sheet_charts::SheetChartUi::default(),
            column_resize: None,
            edit: SheetEditState::default(),
            clipboard: crate::sheet_clipboard::SheetClipboardState::default(),
            chrome: crate::sheet_actions::SheetChromeState::default(),
            filters: FilterState::default(),
            sort_dialog: None,
            filtered_stats_inflight: None,
            applied_structure_selection_rev: None,
            pending_edge: None,
            deferred_edge: None,
            pending_dialog: None,
            pending_deletes: Vec::new(),
            next_edge_request: 0,
            reveal_pending: false,
            stats_failed: false,
            overview_refresh_failed: false,
            overview_inflight: false,
            overview_dirty: false,
            overview_refresh_at: None,
            overview_retry_delay: Duration::ZERO,
            stats_retry_delay: Duration::ZERO,
            stats_retry_at: None,
            blocks: HashMap::new(),
            lru: VecDeque::new(),
            next_request: 0,
        }
    }
}

fn default_col_offsets() -> Vec<f32> {
    let mut offsets = Vec::with_capacity(MAX_COLS_USIZE + 1);
    offsets.push(0.0f32);
    for _ in 0..MAX_COLS_USIZE {
        let next = offsets.last().copied().unwrap_or(0.0) + DEFAULT_COL_WIDTH;
        offsets.push(next);
    }
    offsets
}

impl SpreadsheetState {
    pub fn begin_open(&mut self, path: SpreadsheetPath) -> u64 {
        let closed_hidden = self.filters.pending_hidden.take().is_some();
        let paste_cancelled = !self.clipboard.pending_pastes.is_empty();
        self.clipboard.pending_pastes.clear();
        if paste_cancelled {
            self.clipboard.keep_copy_notice = true;
        }
        let discarded = self.edit.pending_load.take().and_then(|pending| {
            (!pending.text.is_empty()).then(|| {
                format!(
                    "{} was still loading; the text you typed was not applied.",
                    pending.cell.to_a1()
                )
            })
        });
        self.epoch = self.epoch.wrapping_add(1);
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        self.path = Some(path.clone());
        self.title = path.file_stem().to_owned();
        self.edit.begin_open(&path);
        self.rev = None;
        self.overview = None;
        self.damaged_problem = None;
        self.damaged_text = None;
        self.active_sheet = 0;
        self.cells.clear();
        self.fresh_cells.clear();
        self.reset_loading_indicator();
        self.blocks.clear();
        self.lru.clear();
        self.selection = GridSelection::single(0, 0);
        self.col_offsets = default_col_offsets();
        self.stats = None;
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
        self.stats_failed = false;
        self.stats_retry_delay = Duration::ZERO;
        self.stats_retry_at = None;
        self.loading_overview = true;
        self.calculation_problem = None;
        self.missing_notice = None;
        self.sheet_notice = None;
        self.open_error = None;
        self.reset_scroll = true;
        self.focus_pending = true;
        self.prepared_formats = PreparedFormats::default();
        self.toolbar.menu = None;
        self.toolbar.focused = false;
        self.condfmt = ConditionalFormatState::default();
        self.chart_ui.reset();
        self.chrome = crate::sheet_actions::SheetChromeState::default();
        self.clipboard.clear_gestures();
        self.clipboard.fill_to_data_request = None;
        self.filters.reset();
        if closed_hidden {
            self.edit.notice = Some(
                "The Spreadsheet changed, so the hidden-row change was not applied.".to_owned(),
            );
        }
        if let Some(discarded) = discarded {
            self.edit.notice = Some(discarded);
        }
        if paste_cancelled {
            self.edit.notice =
                Some("Nothing was pasted because the file changed while copying.".to_owned());
        }
        self.sort_dialog = None;
        self.filtered_stats_inflight = None;
        self.applied_structure_selection_rev = None;
        self.column_resize = None;
        self.pending_edge = None;
        self.deferred_edge = None;
        self.pending_dialog = None;
        self.reveal_pending = false;
        self.overview_refresh_failed = false;
        self.overview_inflight = false;
        self.overview_dirty = false;
        self.overview_refresh_at = None;
        self.overview_retry_delay = Duration::ZERO;
        self.epoch
    }

    /// Filter for the active Sheet, when one is defined.
    #[must_use]
    pub fn active_sheet_filter(&self) -> Option<&SheetFilter> {
        let sheet = self.active_sheet_name()?;
        self.filters.active_filter(sheet)
    }

    #[must_use]
    pub fn has_active_filter(&self) -> bool {
        self.active_sheet_filter().is_some()
    }

    #[must_use]
    pub fn display_row_count(&self) -> usize {
        match self.active_sheet_filter() {
            Some(filter) => filter.display_row_count(MAX_ROWS_USIZE),
            None => MAX_ROWS_USIZE,
        }
    }

    #[must_use]
    pub fn display_to_sheet_row(&self, display_row: usize) -> usize {
        match self.active_sheet_filter() {
            Some(filter) => filter.to_sheet_row(display_row, MAX_ROWS_USIZE),
            None => display_row.min(MAX_ROWS_USIZE - 1),
        }
    }

    #[must_use]
    pub fn sheet_to_display_row(&self, sheet_row: usize) -> Option<usize> {
        match self.active_sheet_filter() {
            Some(filter) => filter.to_display_row(sheet_row),
            None => (sheet_row < MAX_ROWS_USIZE).then_some(sheet_row),
        }
    }

    #[must_use]
    pub fn row_is_hidden(&self, row0: usize) -> bool {
        self.active_sheet_filter()
            .is_some_and(|filter| filter.is_hidden(row0))
    }

    #[must_use]
    pub fn grid_row_label(&self, display_row: usize) -> usize {
        self.display_to_sheet_row(display_row)
    }

    #[must_use]
    pub fn filter_column_badge(&self, col0: usize) -> Option<String> {
        let filter = self.active_sheet_filter()?;
        if filter.columns.contains_key(&(col0 as u32)) {
            Some("▾".to_owned())
        } else {
            None
        }
    }

    pub fn display_selection(&self, selection: GridSelection) -> GridSelection {
        match self.active_sheet_filter() {
            Some(filter) => selection_to_display(filter, selection),
            None => selection,
        }
    }

    /// Moves a 1-based Sheet row by displayed rows, skipping hidden rows when filtered.
    #[must_use]
    pub fn shift_visible_row(&self, sheet: &str, row1: u32, delta: i64) -> u32 {
        let Some(filter) = self.filters.active_filter(sheet) else {
            return (i64::from(row1) + delta).clamp(1, i64::from(MAX_ROWS)) as u32;
        };
        let row0 = row1.saturating_sub(1) as usize;
        let display_row = filter.to_display_row(row0).unwrap_or(0);
        let display_rows = filter.display_row_count(MAX_ROWS_USIZE).max(1);
        let next = (display_row as i64 + delta).clamp(0, display_rows as i64 - 1) as usize;
        (filter.to_sheet_row(next, MAX_ROWS_USIZE) + 1) as u32
    }

    pub fn selection_from_display(&self, selection: GridSelection) -> GridSelection {
        match self.active_sheet_filter() {
            Some(filter) => selection_from_display(filter, MAX_ROWS_USIZE, selection),
            None => selection,
        }
    }

    pub fn normalize_selection_for_filter(&mut self) {
        let Some(filter) = self.active_sheet_filter() else {
            return;
        };
        if filter.is_hidden(self.selection.anchor.row) || filter.is_hidden(self.selection.focus.row)
        {
            let table = filter.table;
            let mut row = table.start_row as usize;
            while filter.is_hidden(row) && row < MAX_ROWS_USIZE - 1 {
                row += 1;
            }
            self.selection = GridSelection::single(row, self.selection.anchor.col);
            self.sync_edit_to_selection();
        }
    }

    /// Keeps the row being edited visible even when its value stops matching.
    pub fn refresh_filter_pins(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let Some(sheet) = self.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let overlays: Vec<CellRef> = self
            .edit
            .overlays
            .get(&path)
            .and_then(|sheets| sheets.get(&sheet))
            .map(|cells| cells.keys().copied().collect())
            .unwrap_or_default();
        let mut rows = std::collections::BTreeSet::new();
        if self.edit.mode != EditMode::Select {
            let cell = self.edit.edit_cell.unwrap_or_else(|| {
                CellRef::new(
                    self.selection.anchor.row as u32 + 1,
                    self.selection.anchor.col as u32 + 1,
                )
            });
            rows.insert(cell.row.saturating_sub(1) as usize);
        }
        for cell in overlays {
            rows.insert(cell.row.saturating_sub(1) as usize);
        }
        if let Some(filter) = self.filters.sheets.get_mut(&sheet) {
            filter.set_pinned(rows);
        }
    }

    /// Visible row runs inside the current selection, as 0-based inclusive spans.
    pub fn filter_stats_runs(&self) -> Vec<(u32, u32)> {
        let Some(filter) = self.active_sheet_filter() else {
            return Vec::new();
        };
        let Some(range) = self.selection_range() else {
            return Vec::new();
        };
        let top = range.start.row - 1;
        let bottom = range.end.row - 1;
        filter.visible_runs(top, bottom)
    }

    pub fn plan_filtered_stats(&mut self) -> Option<FilteredStatsRequest> {
        self.active_sheet_filter()?;
        let path = self.path.clone()?;
        if self.edit.has_queued_saves_for(&path) {
            return None;
        }
        let sheet = self.active_sheet_name()?.to_owned();
        let rev = self.rev.map(|r| r.0).unwrap_or(0);
        let range = self.selection_range()?;
        let since = self.stats_pending_since?;
        if since.elapsed() < STATS_DEBOUNCE {
            return None;
        }
        if self
            .stats_retry_at
            .is_some_and(|retry_at| Instant::now() < retry_at)
        {
            return None;
        }
        if self
            .filtered_stats_inflight
            .as_ref()
            .is_some_and(|request| {
                request.path == path
                    && request.epoch == self.epoch
                    && request.sheet == sheet
                    && request.rev == rev
                    && request.selection == range
            })
        {
            self.stats_pending_since = None;
            return None;
        }
        if self
            .stats
            .as_ref()
            .is_some_and(|stats| stats.range == range && stats.sheet == sheet)
        {
            self.stats_pending_since = None;
            self.stats_failed = false;
            self.stats_retry_delay = Duration::ZERO;
            self.stats_retry_at = None;
            return None;
        }
        let runs: Vec<CellRange> = self
            .filter_stats_runs()
            .into_iter()
            .filter_map(|(top, bottom)| stats_run_range(range, top, bottom))
            .collect();
        let request = FilteredStatsRequest {
            path,
            sheet,
            epoch: self.epoch,
            rev,
            selection: range,
            runs,
        };
        self.filtered_stats_inflight = Some(request.clone());
        self.stats_pending_since = None;
        self.stats_retry_at = None;
        Some(request)
    }

    pub fn apply_filtered_stats(
        &mut self,
        request: &FilteredStatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    ) -> bool {
        if self.path.as_ref() != Some(&request.path)
            || self.epoch != request.epoch
            || self.active_sheet_name() != Some(request.sheet.as_str())
            || self.rev.map(|r| r.0).unwrap_or(0) != request.rev
            || self.selection_range() != Some(request.selection)
            || self.filtered_stats_inflight.as_ref() != Some(request)
        {
            return false;
        }
        self.filtered_stats_inflight = None;
        match result {
            Ok(stats) => {
                self.stats = Some(stats);
                self.stats_failed = false;
                self.stats_retry_delay = Duration::ZERO;
                self.stats_retry_at = None;
            }
            Err(_) => {
                self.stats = None;
                self.stats_failed = true;
                self.stats_retry_delay = if self.stats_retry_delay.is_zero() {
                    STATS_RETRY_BASE
                } else {
                    (self.stats_retry_delay * 2).min(STATS_RETRY_MAX)
                };
                self.stats_pending_since = Some(Instant::now());
                self.stats_retry_at = Some(Instant::now() + self.stats_retry_delay);
            }
        }
        true
    }

    pub fn apply_filter_values(
        &mut self,
        request: &FilterValuesRequest,
        result: Result<crate::sheet_filter::FilterValueTable, String>,
    ) -> bool {
        if self.path.as_ref() != Some(&request.path) || self.epoch != request.epoch {
            return false;
        }
        let Some(sheet) = self.filters.apply_values(request, result) else {
            return false;
        };
        if self.active_sheet_name() == Some(sheet.as_str()) {
            self.normalize_selection_for_filter();
        }
        true
    }

    /// Active Sheet name, when the overview has loaded.
    #[must_use]
    pub fn active_sheet_name(&self) -> Option<&str> {
        self.active_sheet_overview()
            .map(|sheet| sheet.name.as_str())
    }

    #[must_use]
    pub fn active_sheet_overview(&self) -> Option<&SheetOverview> {
        let overview = self.overview.as_ref()?;
        if overview.problem.is_some() {
            return None;
        }
        overview.sheets.get(self.active_sheet)
    }

    pub fn set_active_sheet(&mut self, index: usize) {
        let Some(overview) = self.overview.as_ref() else {
            return;
        };
        if index >= overview.sheets.len() || index == self.active_sheet {
            return;
        }
        let new_sheet_name = overview.sheets[index].name.clone();
        if !self.clipboard.pending_pastes.is_empty() {
            self.clipboard.pending_pastes.clear();
            self.clipboard.keep_copy_notice = true;
            self.edit.notice =
                Some("Nothing was pasted because the Sheet changed while copying.".to_owned());
        }
        if let Some(pending) = self.edit.pending_load.take() {
            self.edit.kept_input.clear();
            self.edit.kept_paste_wait = None;
            self.edit.kept_paste_ready = None;
            if !pending.text.is_empty() {
                self.edit.notice = Some(format!(
                    "{} was still loading; the text you typed was not applied.",
                    pending.cell.to_a1()
                ));
            }
        }
        let had_hidden_warning = self
            .filters
            .pending_hidden
            .as_ref()
            .is_some_and(|pending| pending.sheet != new_sheet_name);
        if had_hidden_warning {
            self.filters.pending_hidden = None;
            self.edit.notice =
                Some("The Sheet changed, so the hidden-row change was not applied.".to_owned());
        }
        self.active_sheet = index;
        self.chrome.tab_scroll_target = Some(index);
        self.sheet_notice = None;
        self.chrome.menu = None;
        self.chrome.rename = None;
        self.chrome.drag = Default::default();
        self.chrome.result_refusal = None;
        self.chrome.pending_open_sheet = None;
        self.chrome.focused_tab = None;
        self.chrome.add_focused = false;
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        self.cells.clear();
        self.fresh_cells.clear();
        self.reset_loading_indicator();
        self.blocks.clear();
        self.lru.clear();
        self.selection = GridSelection::single(0, 0);
        self.stats = None;
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
        self.calculation_problem = None;
        self.reset_scroll = true;
        self.focus_pending = true;
        self.pending_edge = None;
        self.deferred_edge = None;
        self.pending_dialog = None;
        self.reveal_pending = false;
        self.toolbar.menu = None;
        self.toolbar.focused = false;
        self.condfmt = ConditionalFormatState::default();
        self.chart_ui.reset();
        self.column_resize = None;
        self.stats_failed = false;
        self.stats_retry_delay = Duration::ZERO;
        self.stats_retry_at = None;
        self.sort_dialog = None;
        self.filters.clear_panel();
        self.filtered_stats_inflight = None;
        self.rebuild_col_offsets();
        let rules = self
            .active_sheet_overview()
            .map(|sheet| sheet.format_rules.as_slice())
            .unwrap_or(&[]);
        self.prepared_formats = PreparedFormats::new(rules);
        self.sync_edit_to_selection();
    }

    fn rebuild_col_offsets(&mut self) {
        let widths = self
            .active_sheet_overview()
            .map(|sheet| sheet.column_widths.clone())
            .unwrap_or_default();
        let mut offsets = Vec::with_capacity(MAX_COLS_USIZE + 1);
        offsets.push(0.0f32);
        for col in 0..MAX_COLS_USIZE {
            let width = widths
                .get(&(col as u32 + 1))
                .map_or(DEFAULT_COL_WIDTH, |w| (*w).max(1) as f32)
                .max(MIN_COLUMN_WIDTH);
            let next = offsets.last().copied().unwrap_or(0.0) + width;
            offsets.push(next);
        }
        self.col_offsets = offsets;
    }

    #[must_use]
    pub fn column_width(&self, col: usize) -> f32 {
        let column = col as u32 + 1;
        if let Some(session) = &self.column_resize
            && let Some((_, width)) = session.current.iter().find(|(c, _)| *c == column)
        {
            return *width;
        }
        if col + 1 < self.col_offsets.len() {
            self.col_offsets[col + 1] - self.col_offsets[col]
        } else {
            DEFAULT_COL_WIDTH
        }
    }

    /// Starts a width drag for the clicked column or all selected columns.
    pub fn begin_column_resize(&mut self, column0: usize) {
        let columns: Vec<u32> =
            if self.selection.kind == crate::ui::grid::GridSelectionKind::Columns {
                let (_, _, left, right) = self.selection.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
                (left..=right).map(|col| col as u32 + 1).collect()
            } else {
                vec![column0 as u32 + 1]
            };
        self.column_resize = None;
        let start_widths: Vec<(u32, f32)> = columns
            .iter()
            .map(|&column| {
                let col = column.saturating_sub(1) as usize;
                let width = self.column_width(col);
                (column, width)
            })
            .collect();
        let current = start_widths.clone();
        self.column_resize = Some(ColumnResizeSession {
            columns,
            start_widths,
            current,
        });
    }

    /// Updates the live preview width from the horizontal drag distance.
    pub fn preview_column_resize(&mut self, dx: f32) {
        let Some(session) = self.column_resize.as_mut() else {
            return;
        };
        for ((column, start), current) in
            session.start_widths.iter().zip(session.current.iter_mut())
        {
            let next = (start + dx).round().clamp(
                crate::ui::grid::MIN_COLUMN_WIDTH,
                rain_core::MAX_COLUMN_WIDTH as f32,
            );
            *current = (*column, next);
        }
    }

    pub fn cancel_column_resize(&mut self) {
        self.column_resize = None;
    }

    /// Ends the drag and returns only widths that changed.
    pub fn finish_column_resize(&mut self) -> Vec<(u32, u32)> {
        let Some(session) = self.column_resize.take() else {
            return Vec::new();
        };
        let mut changes = Vec::new();
        for (index, column) in session.columns.iter().enumerate() {
            let start = session
                .start_widths
                .get(index)
                .map(|(_, width)| *width)
                .unwrap_or(0.0);
            let current = session
                .current
                .get(index)
                .map(|(_, width)| *width)
                .unwrap_or(start);
            let current = current.round() as u32;
            if current != start.round() as u32 {
                changes.push((*column, current));
            }
        }
        changes
    }

    /// True when `op` is reflected optimistically in `self.overview` before the server replies.
    #[must_use]
    pub fn is_optimistic_op(op: &rain_core::EditOp) -> bool {
        matches!(
            op,
            rain_core::EditOp::Format { .. }
                | rain_core::EditOp::SetColumnWidths { .. }
                | rain_core::EditOp::SetFrozen { .. }
                | rain_core::EditOp::SetConditionalFormats { .. }
                | rain_core::EditOp::SetCharts { .. }
        )
    }

    /// Re-applies optimistic overview ops from edits still saving so a fetched overview from
    /// before those edits does not roll them back.
    fn reapply_pending_optimistic_ops(&mut self, path: &SpreadsheetPath) {
        let in_flight = self
            .edit
            .in_flight
            .iter()
            .filter(|flight| flight.entry.path == *path)
            .flat_map(|flight| &flight.batch.ops);
        let queued = self
            .edit
            .queue
            .iter()
            .filter_map(|item| match item {
                crate::spreadsheet_edit::QueueItem::Edit(entry) if entry.path == *path => {
                    Some(entry)
                }
                _ => None,
            })
            .flat_map(|entry| entry.batch.as_ref().map_or(&entry.ops, |batch| &batch.ops));
        let ops: Vec<_> = in_flight
            .chain(queued)
            .filter(|op| Self::is_optimistic_op(op))
            .cloned()
            .collect();
        if !ops.is_empty() {
            self.apply_optimistic_ops(&ops);
        }
    }

    /// Applies style/layout operations to the displayed overview before the server replies.
    pub fn apply_optimistic_ops(&mut self, ops: &[rain_core::EditOp]) {
        let active_sheet = self.active_sheet_name().map(str::to_owned);
        let mut rules_dirty = false;
        let mut widths_dirty = false;
        for op in ops {
            match op {
                rain_core::EditOp::Format {
                    sheet,
                    range,
                    format,
                    restore,
                } => {
                    let Some(overview) = self.overview.as_mut() else {
                        continue;
                    };
                    let Some(target) = overview.sheets.iter_mut().find(|s| s.name == *sheet) else {
                        continue;
                    };
                    target.format_rules = match restore {
                        Some(restore) => restore.formats.clone(),
                        None => rain_core::apply_format_rule(&target.format_rules, range, format),
                    };
                    target.formats = target.format_rules.len();
                    if active_sheet.as_deref() == Some(sheet.as_str()) {
                        rules_dirty = true;
                    }
                }
                rain_core::EditOp::SetColumnWidths {
                    sheet,
                    widths,
                    restore,
                } => {
                    let Some(overview) = self.overview.as_mut() else {
                        continue;
                    };
                    let Some(target) = overview.sheets.iter_mut().find(|s| s.name == *sheet) else {
                        continue;
                    };
                    let changes = restore
                        .as_ref()
                        .map_or(widths.as_slice(), |restore| restore.widths.as_slice());
                    for change in changes {
                        match change.width {
                            Some(width) => {
                                target.column_widths.insert(change.column, width);
                            }
                            None => {
                                target.column_widths.remove(&change.column);
                            }
                        }
                    }
                    if active_sheet.as_deref() == Some(sheet.as_str()) {
                        widths_dirty = true;
                    }
                }
                rain_core::EditOp::SetFrozen { sheet, frozen, .. } => {
                    let Some(overview) = self.overview.as_mut() else {
                        continue;
                    };
                    if let Some(target) = overview.sheets.iter_mut().find(|s| s.name == *sheet) {
                        target.frozen = *frozen;
                    }
                }
                rain_core::EditOp::SetConditionalFormats { sheet, rules } => {
                    let Some(overview) = self.overview.as_mut() else {
                        continue;
                    };
                    if let Some(target) = overview.sheets.iter_mut().find(|s| s.name == *sheet) {
                        target.conditional_formats = rules.clone();
                    }
                }
                rain_core::EditOp::SetCharts { sheet, charts } => {
                    let Some(overview) = self.overview.as_mut() else {
                        continue;
                    };
                    if let Some(target) = overview.sheets.iter_mut().find(|s| s.name == *sheet) {
                        target.charts = charts.clone();
                    }
                }
                _ => {}
            }
        }
        if rules_dirty {
            let rules = self.format_rules().to_vec();
            self.prepared_formats = PreparedFormats::new(&rules);
        }
        if widths_dirty {
            self.rebuild_col_offsets();
        }
    }

    #[must_use]
    pub fn loaded_block_count(&self) -> usize {
        self.blocks.len()
    }

    #[must_use]
    pub fn cell(&self, row: usize, col: usize) -> Option<&SheetCell> {
        let cell = crate::grid_coords::clamped_cell_ref(row, col);
        self.cells.get(&cell)
    }

    /// True when the shown contents of `cell` are the current contents: locally typed,
    /// loaded from a fresh block, or updated by this window's latest edit reply.
    #[must_use]
    pub fn cell_contents_known(&self, cell: CellRef) -> bool {
        if let (Some(path), Some(sheet)) = (self.path.as_ref(), self.active_sheet_name())
            && self.edit.overlay(path, sheet, cell).is_some()
        {
            return true;
        }
        if self.fresh_cells.contains_key(&cell) && self.cells.contains_key(&cell) {
            return true;
        }
        // An overview that currently reports no cells makes every cell known empty.
        if self.overview_is_current()
            && let Some(sheet) = self.active_sheet_overview()
            && sheet.cells == 0
            && sheet.kept_values == 0
        {
            return true;
        }
        let row = cell.row.saturating_sub(1) as usize;
        let col = cell.column.saturating_sub(1) as usize;
        if row >= MAX_ROWS_USIZE || col >= MAX_COLS_USIZE {
            return false;
        }
        let key = BlockKey {
            row: row / BLOCK_ROWS,
            col: col / BLOCK_COLS,
        };
        let Some(info) = self.blocks.get(&key) else {
            return false;
        };
        if !info.loaded {
            return false;
        }
        if !info.needs_refresh {
            return true;
        }
        if info.stale_all {
            return false;
        }
        !info.stale_ranges.iter().any(|range| {
            cell.row >= range.start.row
                && cell.row <= range.end.row
                && cell.column >= range.start.column
                && cell.column <= range.end.column
        })
    }

    /// True when every visible block has its latest cells and no read is outstanding.
    #[must_use]
    pub fn visible_cells_loaded(&self) -> bool {
        if self.overview.is_none()
            || self.damaged_problem.is_some()
            || self.active_sheet_overview().is_none()
        {
            return false;
        }
        let blocks = self.visible_blocks();
        !blocks.is_empty()
            && blocks.iter().all(|key| {
                self.blocks.get(key).is_some_and(|info| {
                    info.loaded
                        && !info.needs_refresh
                        && info.in_flight.is_none()
                        && info.failed_attempts == 0
                })
            })
    }

    /// True when the overview has caught up with the shown revision and no refresh is owed.
    #[must_use]
    pub fn overview_is_current(&self) -> bool {
        let Some(overview) = self.overview.as_ref() else {
            return false;
        };
        !self.overview_dirty
            && !self.overview_inflight
            && self.rev.is_none_or(|rev| overview.rev >= rev)
    }

    /// True when table detection can read fresh overview bounds and shown cell contents.
    #[must_use]
    pub fn sheet_ready_for_table(&self) -> bool {
        self.overview_is_current() && self.visible_cells_loaded()
    }

    /// True once the selected cell has been unknown long enough for the formula bar to say so.
    #[must_use]
    pub fn selected_cell_loading_indicator(&self) -> bool {
        self.loading_indicator_shown
    }

    pub(crate) fn reset_loading_indicator(&mut self) {
        self.loading_cell = None;
        self.loading_indicator_shown = false;
    }

    pub(crate) fn tick_loading_indicator(&mut self) -> bool {
        let should_show = self
            .loading_cell
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= LOADING_INDICATOR_DELAY);
        if should_show != self.loading_indicator_shown {
            self.loading_indicator_shown = should_show;
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn selected_cell_ref(&self) -> CellRef {
        let pos = self.selection.anchor;
        crate::grid_coords::clamped_cell_ref(pos.row, pos.col)
    }

    #[must_use]
    pub fn selected_cell(&self) -> Option<&SheetCell> {
        self.cells.get(&self.selected_cell_ref())
    }

    #[must_use]
    pub fn is_kept(&self, cell: CellRef) -> bool {
        self.active_sheet_overview()
            .is_some_and(|sheet| sheet.kept_cells.binary_search(&cell).is_ok())
    }

    #[must_use]
    pub fn format_rules(&self) -> &[rain_core::FormatRule] {
        self.active_sheet_overview()
            .map(|sheet| sheet.format_rules.as_slice())
            .unwrap_or(&[])
    }

    #[must_use]
    pub fn frozen(&self) -> FrozenPanes {
        let raw = self
            .active_sheet_overview()
            .map(|sheet| sheet.frozen)
            .unwrap_or_default();
        let (vp_w, vp_h) = self.grid.viewport_size();
        let rows = clamp_frozen_rows(
            MAX_ROWS_USIZE,
            raw.rows as usize,
            ROW_HEIGHT,
            HEADING_HEIGHT,
            vp_h,
        ) as u32;
        let columns = clamp_frozen_cols(
            MAX_COLS_USIZE,
            raw.columns as usize,
            HEADING_WIDTH,
            vp_w,
            |col| self.column_width(col),
        ) as u32;
        FrozenPanes { rows, columns }
    }

    /// Notice shown when part of the Sheet, statistics or overview could not load.
    #[must_use]
    pub fn load_notice(&self) -> Option<String> {
        if self.overview_refresh_failed {
            return Some("Could not refresh the Spreadsheet. Retrying...".to_owned());
        }
        if self.blocks.values().any(|info| info.failed_attempts > 0) {
            return Some("Some cells could not be loaded. Retrying...".to_owned());
        }
        if self.stats_failed {
            return Some("Selection statistics could not be loaded. Retrying...".to_owned());
        }
        None
    }

    #[must_use]
    pub fn used_bounds(&self) -> Option<(usize, usize)> {
        let range = self.active_sheet_overview()?.used_range?;
        Some((
            range.end.row.saturating_sub(1) as usize,
            range.end.column.saturating_sub(1) as usize,
        ))
    }

    /// Bottom-right used cell in displayed grid coordinates.
    #[must_use]
    pub fn display_used_bounds(&self) -> Option<(usize, usize)> {
        let (row0, col0) = self.used_bounds()?;
        let mut row = row0;
        while self.row_is_hidden(row) && row > 0 {
            row -= 1;
        }
        let display_row = self.sheet_to_display_row(row).unwrap_or(0);
        Some((display_row, col0))
    }

    #[must_use]
    pub fn selection_range(&self) -> Option<CellRange> {
        let (top, bottom, left, right) = self.selection.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
        Some(crate::grid_coords::clamped_grid_range(
            top, bottom, left, right,
        ))
    }

    /// True while a formula is being edited from another Sheet's view.
    #[must_use]
    pub fn editing_on_other_sheet(&self) -> bool {
        self.edit.mode != EditMode::Select
            && self
                .edit
                .edit_sheet
                .as_deref()
                .is_some_and(|sheet| Some(sheet) != self.active_sheet_name())
    }

    /// Name box address: the edited cell with its Sheet while picking elsewhere.
    #[must_use]
    pub fn name_box_address(&self) -> String {
        if self.editing_on_other_sheet()
            && let (Some(sheet), Some(cell)) =
                (self.edit.edit_sheet.as_deref(), self.edit.edit_cell)
        {
            return format!("{}!{}", rain_core::quote_sheet_name(sheet), cell.to_a1());
        }
        self.selection_address()
    }

    #[must_use]
    pub fn selection_address(&self) -> String {
        let (top, bottom, left, right) = self.selection.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
        let start = CellRef::new(top as u32 + 1, left as u32 + 1).to_a1();
        let end = CellRef::new(bottom as u32 + 1, right as u32 + 1).to_a1();
        if start == end {
            start
        } else {
            format!("{start}:{end}")
        }
    }

    /// Formula bar contents as typed, including formula and leading apostrophe text.
    #[must_use]
    pub fn formula_contents(&self) -> String {
        if self.edit.mode != EditMode::Select {
            return self.edit.buffer.text.clone();
        }
        if let Some(pending) = &self.edit.pending_load {
            return pending.text.clone();
        }
        let cell_ref = self.selected_cell_ref();
        if !self.cell_contents_known(cell_ref) {
            return String::new();
        }
        if let Some(path) = self.path.as_ref()
            && let Some(sheet) = self.active_sheet_name()
            && let Some(overlay) = self.edit.overlay(path, sheet, cell_ref)
        {
            return overlay.raw.clone();
        }
        let Some(cell) = self.selected_cell() else {
            return String::new();
        };
        // The formula bar shows the same regional, format-aware text the cell editor uses.
        let number_format = self.prepared_formats.resolve(cell_ref).number_format;
        crate::spreadsheet_edit::display_cell_text_for_format(
            &cell.contents,
            &self.sheet_region,
            number_format.as_deref(),
        )
    }

    /// Reason shown beside the formula bar for the selected cell.
    #[must_use]
    pub fn formula_reason(&self) -> Option<String> {
        if let Some(problem) = &self.damaged_problem {
            return Some(problem.to_string());
        }
        if self.loading_indicator_shown {
            return Some("Loading...".to_owned());
        }
        let Some(cell) = self.selected_cell() else {
            return self
                .calculation_problem
                .as_ref()
                .map(|reason| format!("Not calculated: {reason}"));
        };
        if let Some(error) = &cell.error {
            return Some(formula_error_explanation(
                error,
                cell.error_origin.as_deref(),
            ));
        }
        if self.is_kept(cell.cell) {
            return Some(KEPT_VALUE_EXPLANATION.to_owned());
        }
        if is_not_calculated(cell) {
            return Some(match &self.calculation_problem {
                Some(reason) => format!("Not calculated: {reason}"),
                None => "Not calculated".to_owned(),
            });
        }
        if let Some(reason) = &self.calculation_problem {
            return Some(format!("Not calculated: {reason}"));
        }
        None
    }

    pub fn cell_mark(&self, cell: &SheetCell) -> Option<GridMark> {
        if cell.error.is_some() || cell.value_type == CellValueType::Error {
            return Some(GridMark::Error);
        }
        if self.is_kept(cell.cell) {
            return Some(GridMark::Kept);
        }
        if is_not_calculated(cell) {
            return Some(GridMark::NotCalculated);
        }
        None
    }

    /// Returns the first matching conditional formatting tone for a cell.
    #[must_use]
    pub fn conditional_tone(
        &self,
        cell: CellRef,
        numeric: Option<f64>,
        displayed: &str,
    ) -> Option<CondFormatTone> {
        self.active_sheet_overview()?
            .conditional_formats
            .iter()
            .find(|rule| rule.range.contains(cell) && rule.matches(numeric, displayed))
            .map(|rule| rule.tone)
    }

    #[must_use]
    pub fn conditional_formats(&self) -> &[ConditionalFormatRule] {
        self.active_sheet_overview()
            .map(|sheet| sheet.conditional_formats.as_slice())
            .unwrap_or(&[])
    }

    pub fn grid_cell(&self, row: usize, col: usize, palette: &ThemePalette) -> GridCell {
        let cell_ref = crate::grid_coords::clamped_cell_ref(row, col);
        let resolved = self.prepared_formats.resolve(cell_ref);
        let width = self.column_width(col);
        let mut style = GridCellStyle {
            bold: resolved.bold,
            italic: resolved.italic,
            underline: resolved.underline,
            strike: resolved.strike,
            align: match resolved.align {
                Alignment::Left => GridAlign::Left,
                Alignment::Center => GridAlign::Center,
                Alignment::Right => GridAlign::Right,
                Alignment::Auto => GridAlign::Left,
            },
            color: resolved.text.map(|c| named_text(palette, c)),
            fill: resolved.fill.map(|c| named_fill(palette, c)),
            mark: None,
        };
        let editing_cell = self.edit.mode != EditMode::Select
            && self.edit.edit_sheet.as_deref() == self.active_sheet_name()
            && self.edit.edit_cell.is_some_and(|cell| cell == cell_ref);
        if editing_cell {
            if style.align == GridAlign::Left && matches!(resolved.align, Alignment::Auto) {
                let normalized = crate::spreadsheet_edit::normalize_cell_text(
                    &self.edit.buffer.text,
                    &self.sheet_region,
                );
                if matches!(
                    rain_core::parse_typed_cell(&normalized),
                    Some(rain_core::CellValue::Number(_) | rain_core::CellValue::Date(_))
                ) {
                    style.align = GridAlign::Right;
                }
            }
            style.mark = Some(GridMark::Unsaved);
            return GridCell::styled(self.edit.buffer.text.clone(), style);
        }
        if let Some(path) = self.path.as_ref()
            && let Some(sheet) = self.active_sheet_name()
            && let Some(overlay) = self.edit.overlay(path, sheet, cell_ref)
        {
            style.mark = Some(match overlay.kind {
                OverlayKind::Unsaved => GridMark::Unsaved,
                OverlayKind::Conflict => GridMark::Conflict,
            });
            if style.align == GridAlign::Left
                && matches!(resolved.align, Alignment::Auto)
                && let Some(rain_core::CellValue::Number(_) | rain_core::CellValue::Date(_)) =
                    rain_core::parse_typed_cell(&overlay.typed)
            {
                style.align = GridAlign::Right;
            }
            return GridCell::styled(overlay.raw.clone(), style);
        }
        if let Some(pending) = &self.edit.pending_load
            && pending.cell == cell_ref
            && self.path.as_ref() == Some(&pending.path)
            && self.active_sheet_name() == Some(pending.sheet.as_str())
            && !pending.text.is_empty()
        {
            style.mark = Some(GridMark::Unsaved);
            return GridCell::styled(pending.text.clone(), style);
        }
        let Some(cell) = self.cells.get(&cell_ref) else {
            return GridCell::styled(String::new(), style);
        };
        let mark = self.cell_mark(cell);
        style.mark = mark;
        if style.align == GridAlign::Left
            && matches!(resolved.align, Alignment::Auto)
            && matches!(cell.value_type, CellValueType::Number | CellValueType::Date)
        {
            style.align = GridAlign::Right;
        }
        let mut text =
            if cell.displayed.is_empty() && is_not_calculated(cell) && !self.is_kept(cell_ref) {
                typed_cell_text(&cell.contents)
            } else {
                cell.displayed.clone()
            };
        let mut a11y_text = None;
        if cell.value_type == CellValueType::Number
            && !text.is_empty()
            && numeric_too_wide(&text, width, resolved.bold)
        {
            a11y_text = Some(text.clone());
            text = "###".to_owned();
        }
        if let Some(tone) = self.conditional_tone(cell_ref, cell_numeric_value(cell), &text) {
            style.fill = Some(palette.conditional_fill(tone));
            style.color = Some(palette.conditional_text(tone));
        }
        GridCell {
            text,
            a11y_text,
            style,
        }
    }

    /// Rectangle of one cell in grid-root coordinates, for overlays.
    #[must_use]
    pub fn grid_cell_rect(&self, cell: CellRef) -> (f32, f32, f32, f32) {
        let sheet_row = cell.row.saturating_sub(1) as usize;
        let row = self.sheet_to_display_row(sheet_row).unwrap_or(sheet_row);
        let col = cell.column.saturating_sub(1) as usize;
        let frozen = self.frozen();
        let frozen_rows = frozen.rows as usize;
        let frozen_cols = frozen.columns as usize;
        let (sx, sy) = self.grid.scroll_offset();
        let col_left = self.col_offsets.get(col).copied().unwrap_or(0.0);
        let x = if col < frozen_cols {
            HEADING_WIDTH + col_left
        } else {
            (HEADING_WIDTH + col_left - sx).max(HEADING_WIDTH)
        };
        let y = if row < frozen_rows {
            HEADING_HEIGHT + row as f32 * ROW_HEIGHT
        } else {
            (HEADING_HEIGHT + row as f32 * ROW_HEIGHT - sy).max(HEADING_HEIGHT)
        };
        (x, y, self.column_width(col), ROW_HEIGHT)
    }

    /// Rectangle covering a range in grid-root coordinates, for overlays.
    #[must_use]
    pub fn grid_range_rect(&self, range: CellRange) -> (f32, f32, f32, f32) {
        let (x1, y1, _, _) = self.grid_cell_rect(range.start);
        let (x2, y2, w2, h2) = self.grid_cell_rect(range.end);
        (x1, y1, (x2 + w2 - x1).max(1.0), (y2 + h2 - y1).max(1.0))
    }

    /// Cell under a grid-root pointer position.
    #[must_use]
    pub fn grid_cell_pos_at(&self, x: f32, y: f32) -> GridCellPos {
        let frozen = self.frozen();
        let frozen_rows = frozen.rows as usize;
        let frozen_cols = frozen.columns as usize;
        let (sx, sy) = self.grid.scroll_offset_f64();
        let frozen_w = f64::from(HEADING_WIDTH)
            + f64::from(self.col_offsets.get(frozen_cols).copied().unwrap_or(0.0));
        let frozen_h = f64::from(HEADING_HEIGHT) + frozen_rows as f64 * f64::from(ROW_HEIGHT);
        let x64 = f64::from(x);
        let y64 = f64::from(y);
        let content_x = if x64 < f64::from(HEADING_WIDTH) {
            0.0
        } else if frozen_cols > 0 && x64 < frozen_w {
            x64 - f64::from(HEADING_WIDTH)
        } else {
            (x64 - f64::from(HEADING_WIDTH) + sx).max(0.0)
        };
        let col = self
            .col_offsets
            .partition_point(|offset| f64::from(*offset) <= content_x)
            .saturating_sub(1)
            .min(MAX_COLS_USIZE - 1);
        let content_y = if y64 < f64::from(HEADING_HEIGHT) {
            f64::from(HEADING_HEIGHT)
        } else if frozen_rows > 0 && y64 < frozen_h {
            y64
        } else {
            y64 + sy
        };
        let raw_row = ((content_y - f64::from(HEADING_HEIGHT)) / f64::from(ROW_HEIGHT)).floor();
        let display_rows = self.display_row_count().max(1);
        let display_row = if raw_row < 0.0 {
            0
        } else {
            (raw_row as usize).min(display_rows - 1)
        };
        let row = self.display_to_sheet_row(display_row);
        GridCellPos::new(row, col)
    }

    pub fn set_selection(&mut self, selection: GridSelection) {
        if selection != self.selection {
            self.deferred_edge = None;
            if !self.clipboard.pending_pastes.is_empty() {
                self.clipboard.pending_pastes.clear();
                self.clipboard.keep_copy_notice = true;
                self.edit.notice = Some(
                    "Nothing was pasted because the selection moved while copying.".to_owned(),
                );
            }
            if let Some(pending) = self.edit.pending_load.take() {
                self.edit.kept_input.clear();
                self.edit.kept_paste_wait = None;
                self.edit.kept_paste_ready = None;
                if !pending.text.is_empty() {
                    self.edit.notice = Some(format!(
                        "{} was still loading; the text you typed was not applied.",
                        pending.cell.to_a1()
                    ));
                }
            }
            self.selection = selection;
            self.stats = None;
            self.stats_inflight = None;
            self.stats_pending_since = Some(Instant::now());
            self.sync_edit_to_selection();
        }
    }

    fn block_loaded_at(&self, row: usize, col: usize) -> bool {
        let key = BlockKey {
            row: row / BLOCK_ROWS,
            col: col / BLOCK_COLS,
        };
        self.blocks
            .get(&key)
            .is_some_and(|info| info.loaded && !info.needs_refresh)
    }

    fn cell_filled_at(&self, row: usize, col: usize) -> bool {
        self.cells
            .contains_key(&CellRef::new(row as u32 + 1, col as u32 + 1))
    }

    /// Answers Cmd-arrow over visible displayed rows when a filter is on.
    pub fn loaded_edge_target_filtered(
        &self,
        from: GridCellPos,
        dir: GridDirection,
    ) -> Option<GridCellPos> {
        let filter = self.active_sheet_filter()?;
        let display_rows = self.display_row_count().max(1);
        let from_display = filter.to_display_row(from.row)?;
        let step = |display: usize| -> Option<usize> {
            match dir {
                GridDirection::Up => display.checked_sub(1),
                GridDirection::Down => (display + 1 < display_rows).then_some(display + 1),
                GridDirection::Left | GridDirection::Right => Some(display),
            }
        };
        let cell_at = |display: usize, col: usize| -> Option<bool> {
            let sheet_row = filter.to_sheet_row(display, MAX_ROWS_USIZE);
            if !self.block_loaded_at(sheet_row, col) {
                return None;
            }
            Some(self.cell_filled_at(sheet_row, col))
        };
        if matches!(dir, GridDirection::Left | GridDirection::Right) {
            let target = self.loaded_edge_target(from, dir)?;
            return Some(GridCellPos::new(from.row, target.col));
        }
        let Some(adjacent) = step(from_display) else {
            return Some(from);
        };
        match cell_at(adjacent, from.col)? {
            true => {
                let mut pos = adjacent;
                while let Some(next) = step(pos) {
                    match cell_at(next, from.col)? {
                        true => pos = next,
                        false => break,
                    }
                }
                let sheet_row = filter.to_sheet_row(pos, MAX_ROWS_USIZE);
                Some(GridCellPos::new(sheet_row, from.col))
            }
            false => {
                let mut pos = adjacent;
                loop {
                    if cell_at(pos, from.col)? {
                        let sheet_row = filter.to_sheet_row(pos, MAX_ROWS_USIZE);
                        return Some(GridCellPos::new(sheet_row, from.col));
                    }
                    let Some(next) = step(pos) else {
                        let sheet_row = filter.to_sheet_row(pos, MAX_ROWS_USIZE);
                        return Some(GridCellPos::new(sheet_row, from.col));
                    };
                    pos = next;
                }
            }
        }
    }

    /// Answers Cmd-arrow from loaded blocks when the result is certain.
    pub fn loaded_edge_target(&self, from: GridCellPos, dir: GridDirection) -> Option<GridCellPos> {
        let step = |pos: GridCellPos| -> Option<GridCellPos> {
            let (dr, dc): (isize, isize) = match dir {
                GridDirection::Up => (-1, 0),
                GridDirection::Down => (1, 0),
                GridDirection::Left => (0, -1),
                GridDirection::Right => (0, 1),
            };
            let row = pos.row as isize + dr;
            let col = pos.col as isize + dc;
            if row < 0
                || col < 0
                || row >= MAX_ROWS_USIZE as isize
                || col >= MAX_COLS_USIZE as isize
            {
                None
            } else {
                Some(GridCellPos::new(row as usize, col as usize))
            }
        };
        let Some(adjacent) = step(from) else {
            return Some(from);
        };
        if !self.block_loaded_at(adjacent.row, adjacent.col) {
            return None;
        }
        if self.cell_filled_at(adjacent.row, adjacent.col) {
            let mut pos = adjacent;
            loop {
                let Some(next) = step(pos) else {
                    return Some(pos);
                };
                if !self.block_loaded_at(next.row, next.col) {
                    return None;
                }
                if self.cell_filled_at(next.row, next.col) {
                    pos = next;
                } else {
                    return Some(pos);
                }
            }
        }
        let mut pos = adjacent;
        loop {
            if !self.block_loaded_at(pos.row, pos.col) {
                return None;
            }
            if self.cell_filled_at(pos.row, pos.col) {
                return Some(pos);
            }
            let Some(next) = step(pos) else {
                return Some(pos);
            };
            pos = next;
        }
    }

    pub(crate) fn reveal_scroll_target(&self, cell: GridCellPos) -> Option<(f64, f64)> {
        let (vp_w, vp_h) = self.grid.viewport_size();
        if !(vp_w > 0.0 && vp_h > 0.0) {
            return None;
        }
        let (vp_w, vp_h) = (f64::from(vp_w), f64::from(vp_h));
        let (ox, oy) = self.grid.scroll_offset_f64();
        let frozen = self.frozen();
        let frozen_cols = frozen.columns as usize;
        let frozen_rows = frozen.rows as usize;
        let sticky_left = f64::from(HEADING_WIDTH)
            + f64::from(self.col_offsets.get(frozen_cols).copied().unwrap_or(0.0));
        let sticky_top = f64::from(HEADING_HEIGHT) + frozen_rows as f64 * f64::from(ROW_HEIGHT);
        let total_width = self
            .col_offsets
            .last()
            .map_or(0.0, |value| f64::from(*value));
        let display_row = self.sheet_to_display_row(cell.row)?;
        let total_height =
            f64::from(HEADING_HEIGHT) + MAX_ROWS_USIZE as f64 * f64::from(ROW_HEIGHT);
        let mut nx = ox;
        let mut ny = oy;
        if cell.col >= frozen_cols {
            let left = f64::from(self.col_offsets.get(cell.col).copied().unwrap_or(0.0))
                + f64::from(HEADING_WIDTH);
            let right = left + f64::from(self.column_width(cell.col));
            if left - ox < sticky_left {
                nx = left - sticky_left;
            } else if right - ox > vp_w {
                nx = right - vp_w;
            }
            nx = nx.clamp(
                0.0,
                (total_width + f64::from(HEADING_WIDTH) - vp_w).max(0.0),
            );
        }
        if display_row >= frozen_rows {
            let top = f64::from(HEADING_HEIGHT) + display_row as f64 * f64::from(ROW_HEIGHT);
            let bottom = top + f64::from(ROW_HEIGHT);
            if top - oy < sticky_top {
                ny = top - sticky_top;
            } else if bottom - oy > vp_h {
                ny = bottom - vp_h;
            }
            ny = ny.clamp(0.0, (total_height - vp_h).max(0.0));
        }
        Some((nx, ny))
    }
    fn visible_blocks(&self) -> Vec<BlockKey> {
        let Some(sheet) = self.active_sheet_overview() else {
            return Vec::new();
        };
        let (vp_w, vp_h) = self.grid.viewport_size();
        if !(vp_w > 0.0 && vp_h > 0.0) {
            return Vec::new();
        }
        let (scroll_x, scroll_y) = self.grid.scroll_offset();
        let frozen = self.frozen();
        let frozen_cols = frozen.columns as usize;
        let frozen_rows = frozen.rows as usize;
        let mut row_blocks = HashSet::new();
        let mut col_blocks = HashSet::new();
        for row in 0..frozen_rows.min(self.display_row_count()) {
            let sheet_row = self.display_to_sheet_row(row);
            row_blocks.insert(sheet_row / BLOCK_ROWS);
        }
        for col in 0..frozen_cols.min(MAX_COLS_USIZE) {
            col_blocks.insert(col / BLOCK_COLS);
        }
        let frozen_w_data = self.col_offsets.get(frozen_cols).copied().unwrap_or(0.0);
        let left_content = scroll_x + frozen_w_data;
        let right_content = scroll_x + vp_w - HEADING_WIDTH;
        if right_content >= left_content {
            let start = self
                .col_offsets
                .partition_point(|&x| x < left_content)
                .saturating_sub(1)
                .max(frozen_cols)
                .min(MAX_COLS_USIZE - 1);
            let end = self
                .col_offsets
                .partition_point(|&x| x <= right_content)
                .saturating_sub(1)
                .max(start)
                .min(MAX_COLS_USIZE - 1);
            let start = start.saturating_sub(1);
            let end = (end + 1).min(MAX_COLS_USIZE - 1);
            for col in start..=end {
                col_blocks.insert(col / BLOCK_COLS);
            }
        }
        let top_row = frozen_rows + ((scroll_y / ROW_HEIGHT).floor().max(0.0) as usize);
        let bottom_row = if vp_h > HEADING_HEIGHT {
            frozen_rows
                + (((scroll_y + vp_h - HEADING_HEIGHT) / ROW_HEIGHT)
                    .floor()
                    .max(0.0) as usize)
        } else {
            top_row
        };
        let display_rows = self.display_row_count();
        let start_row = top_row.saturating_sub(4).max(frozen_rows);
        let end_row = (bottom_row + 4).min(display_rows.saturating_sub(1));
        if start_row <= end_row {
            for row in start_row..=end_row {
                let sheet_row = self.display_to_sheet_row(row);
                row_blocks.insert(sheet_row / BLOCK_ROWS);
            }
        }
        let mut rows: Vec<usize> = row_blocks.into_iter().collect();
        let mut cols: Vec<usize> = col_blocks.into_iter().collect();
        rows.sort_unstable();
        cols.sort_unstable();
        let mut blocks = Vec::new();
        for br in rows {
            for &bc in &cols {
                blocks.push(BlockKey { row: br, col: bc });
                if blocks.len() >= MAX_LOADED_BLOCKS {
                    return blocks;
                }
            }
        }
        let _ = sheet;
        blocks
    }

    fn current_stats_request(&self, range: CellRange) -> Option<StatsRequest> {
        let path = self.path.clone()?;
        let sheet = self.active_sheet_name()?.to_owned();
        let rev = self.rev.map(|r| r.0).unwrap_or(0);
        Some(StatsRequest {
            path,
            sheet,
            epoch: self.epoch,
            rev,
            range,
        })
    }

    fn plan_fetches(&mut self) -> (Vec<BlockRequest>, Option<StatsRequest>) {
        let mut requests = Vec::new();
        let Some(path) = self.path.clone() else {
            return (requests, None);
        };
        if self.overview.is_none()
            || self.damaged_problem.is_some()
            || self.active_sheet_overview().is_none()
            || self.missing_notice.is_some()
        {
            return (requests, None);
        }
        let Some(sheet_name) = self.active_sheet_name().map(str::to_owned) else {
            return (requests, None);
        };
        let started_rev = self.rev.map(|r| r.0).unwrap_or(0);
        let now = Instant::now();
        let mut wanted = self.visible_blocks();
        // The selected cell can be scrolled out of view, and an edit of it waits for its contents.
        let anchor = self.selection.anchor;
        let selected = BlockKey {
            row: anchor.row / BLOCK_ROWS,
            col: anchor.col / BLOCK_COLS,
        };
        if !wanted.is_empty() && wanted.len() < MAX_LOADED_BLOCKS && !wanted.contains(&selected) {
            wanted.push(selected);
        }
        for block in wanted {
            let info = self.blocks.entry(block).or_default();
            if info.in_flight.is_some() {
                continue;
            }
            if let Some(retry_at) = info.retry_at
                && now < retry_at
            {
                continue;
            }
            if info.loaded
                && !info.needs_refresh
                && info.next_from.is_none()
                && info.failed_attempts == 0
            {
                continue;
            }
            let from = if info.needs_refresh && info.loaded {
                None
            } else {
                info.next_from
            };
            self.next_request = self.next_request.wrapping_add(1);
            let request_id = self.next_request;
            info.in_flight = Some((request_id, self.fetch_gen));
            requests.push(BlockRequest {
                path: path.clone(),
                sheet: sheet_name.clone(),
                epoch: self.epoch,
                fetch_gen: self.fetch_gen,
                request_id,
                started_rev,
                block,
                from,
                range: block.cell_range(),
            });
        }
        let mut stats_request = None;
        if self.active_sheet_filter().is_none()
            && let Some(since) = self.stats_pending_since
            && since.elapsed() >= STATS_DEBOUNCE
            && self.stats_retry_at.is_none_or(|retry_at| now >= retry_at)
            && let Some(range) = self.selection_range()
            && !self.edit.has_queued_saves_for(&path)
            && let Some(request) = self.current_stats_request(range)
        {
            let already = self
                .stats
                .as_ref()
                .is_some_and(|stats| stats.range == request.range && stats.sheet == request.sheet);
            if already || self.stats_inflight.as_ref() == Some(&request) {
                self.stats_pending_since = None;
                if already {
                    self.stats_failed = false;
                    self.stats_retry_delay = Duration::ZERO;
                    self.stats_retry_at = None;
                }
            } else {
                self.stats_inflight = Some(request.clone());
                self.stats_pending_since = None;
                self.stats_retry_at = None;
                stats_request = Some(request);
            }
        }
        (requests, stats_request)
    }

    fn plan_overview(&mut self) -> Option<(SpreadsheetPath, u64)> {
        let path = self.path.clone()?;
        if !self.overview_dirty || self.overview_inflight {
            return None;
        }
        let now = Instant::now();
        if let Some(at) = self.overview_refresh_at
            && now < at
        {
            return None;
        }
        self.overview_inflight = true;
        self.overview_dirty = false;
        self.overview_refresh_at = None;
        Some((path, self.epoch))
    }

    /// Refreshes the overview on the next frame, discarding optimistic formatting.
    pub(crate) fn refresh_overview_now(&mut self) {
        self.schedule_overview_refresh(Duration::ZERO);
    }

    fn schedule_overview_refresh(&mut self, delay: Duration) {
        self.overview_dirty = true;
        let at = Instant::now() + delay;
        if self
            .overview_refresh_at
            .is_none_or(|existing| existing < at)
        {
            self.overview_refresh_at = Some(at);
        }
    }

    pub(crate) fn reset_stats_schedule(&mut self) {
        self.stats = None;
        self.stats_failed = false;
        self.stats_inflight = None;
        self.stats_pending_since = Some(Instant::now());
        self.stats_retry_delay = Duration::ZERO;
        self.stats_retry_at = None;
    }

    /// Applies an accepted Edit Batch reply directly and schedules any remaining reads.
    pub(crate) fn apply_sheet_edit_response(&mut self, response: &EditSpreadsheetResponse) {
        let old_rev = self.rev.map(|rev| rev.0).unwrap_or(0);
        let apply_changed = response.rev.0 >= old_rev;
        if self.rev.is_none_or(|rev| response.rev.0 > rev.0) {
            self.rev = Some(response.rev);
        }
        if apply_changed && let Some(active) = self.active_sheet_name().map(str::to_owned) {
            for changed in &response.changed {
                if changed.sheet == active {
                    self.cells.insert(
                        changed.cell,
                        SheetCell {
                            cell: changed.cell,
                            contents: changed.contents.clone(),
                            displayed: changed.displayed.clone(),
                            value_type: changed.value_type,
                            error: changed.error.clone(),
                            error_origin: changed.error_origin.clone(),
                            error_detail: changed.error_detail.clone(),
                            live: changed.live,
                            calculated: changed.calculated,
                            spilled: changed.spilled,
                        },
                    );
                }
            }
        }
        self.calculation_problem = response.calculation_problem.clone();
        self.apply_updated_event(
            response.rev,
            &response.changed_ranges,
            response.structure.as_ref(),
        );
        if let Some(active) = self.active_sheet_name().map(str::to_owned) {
            for changed in &response.changed {
                if changed.sheet == active && self.cells.contains_key(&changed.cell) {
                    self.fresh_cells.insert(changed.cell, response.rev);
                }
            }
        }
        if self.edit.mode == EditMode::Select {
            self.sync_edit_to_selection();
        }
    }

    /// Marks cells changed by someone else so their newer values are fetched.
    pub(crate) fn apply_sheet_edit_refresh(
        &mut self,
        rev: SpreadsheetRevision,
        changed_ranges: &[ChangedRange],
    ) {
        if self.rev.is_none_or(|current| rev.0 > current.0) {
            self.rev = Some(rev);
        }
        self.apply_updated_event(rev, changed_ranges, None);
        if self.edit.mode == EditMode::Select {
            self.sync_edit_to_selection();
        }
    }

    pub(crate) fn apply_updated_event(
        &mut self,
        rev: SpreadsheetRevision,
        changed_ranges: &[ChangedRange],
        structure: Option<&StructureChange>,
    ) {
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        if self.rev.is_none_or(|current| rev >= current) {
            self.rev = Some(rev);
        }
        let active_sheet = self.active_sheet_name().map(str::to_owned);
        if let Some(change) = structure
            && self
                .applied_structure_selection_rev
                .is_none_or(|applied| rev > applied)
        {
            let active_renamed = active_sheet.as_deref().is_some_and(|active| {
                change.moves.iter().any(|movement| {
                    matches!(
                        movement,
                        rain_core::StructureMove::RenameSheet { sheet, .. } if sheet == active
                    )
                })
            });
            if active_renamed {
                self.chrome.tab_scroll_target = Some(self.active_sheet);
            }
            if let Some(name) = active_sheet.as_deref() {
                let mapped = crate::sheet_map::map_selection(name, self.selection, change);
                if mapped != self.selection {
                    self.selection = mapped;
                    self.reveal_pending = true;
                }
                if change
                    .rows_or_columns_moved
                    .iter()
                    .any(|moved| moved.eq_ignore_ascii_case(name))
                {
                    self.reveal_pending = true;
                }
            }
            if let Some(overview) = self.overview.as_mut() {
                crate::sheet_actions::apply_structure_to_overview_names(overview, change);
            }
            self.filters.apply_structure(change);
            if self.filters.pending_hidden.take().is_some() {
                self.edit.notice = Some(
                    "The Spreadsheet changed, so the hidden-row change was not applied.".to_owned(),
                );
            }
            self.sort_dialog = None;
            self.applied_structure_selection_rev = Some(rev);
        }
        if !self.filters.sheets.is_empty() {
            self.filters.invalidate_all();
        }
        let active_moved = structure.is_some_and(|change| {
            active_sheet.as_ref().is_some_and(|name| {
                change
                    .rows_or_columns_moved
                    .iter()
                    .any(|moved| moved.eq_ignore_ascii_case(name))
            })
        });
        let ranges: Vec<CellRange> = changed_ranges
            .iter()
            .filter(|change| active_sheet.as_deref() == Some(change.sheet.as_str()))
            .map(|change| change.range)
            .collect();
        let mark_all = changed_ranges.is_empty() || active_moved;
        if active_moved {
            self.cells.clear();
            self.fresh_cells.clear();
        } else {
            self.fresh_cells.retain(|cell, fresh_rev| {
                if *fresh_rev >= rev {
                    return true;
                }
                if mark_all {
                    return false;
                }
                !ranges.iter().any(|range| {
                    cell.row >= range.start.row
                        && cell.row <= range.end.row
                        && cell.column >= range.start.column
                        && cell.column <= range.end.column
                })
            });
        }
        let block_keys: Vec<BlockKey> = self.blocks.keys().copied().collect();
        for key in block_keys {
            let affecting: Vec<CellRange> = if mark_all {
                Vec::new()
            } else {
                ranges
                    .iter()
                    .copied()
                    .filter(|range| key.intersects(*range))
                    .collect()
            };
            if !mark_all && affecting.is_empty() {
                continue;
            }
            if let Some(info) = self.blocks.get_mut(&key) {
                info.needs_refresh = true;
                info.required_gen = self.fetch_gen;
                if mark_all {
                    info.stale_all = true;
                    info.stale_ranges.clear();
                } else {
                    info.stale_ranges.extend(affecting);
                }
            }
        }
        self.reset_stats_schedule();
        self.missing_notice = None;
        if structure.is_some() {
            self.schedule_overview_refresh(Duration::ZERO);
        } else {
            self.schedule_overview_refresh(OVERVIEW_DEBOUNCE);
        }
    }

    fn mark_reload(&mut self) {
        self.fetch_gen = self.fetch_gen.wrapping_add(1);
        for info in self.blocks.values_mut() {
            info.needs_refresh = true;
            info.stale_all = true;
            info.stale_ranges.clear();
            info.required_gen = self.fetch_gen;
            info.in_flight = None;
            info.next_from = None;
            info.failed_attempts = 0;
            info.retry_delay = Duration::ZERO;
            info.retry_at = None;
        }
        self.reset_stats_schedule();
        self.overview_refresh_failed = false;
        self.overview_retry_delay = Duration::ZERO;
        self.overview_inflight = false;
        self.schedule_overview_refresh(Duration::ZERO);
    }

    fn apply_block(
        &mut self,
        request: &BlockRequest,
        result: Result<SpreadsheetCells, ClientError>,
    ) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        if path != &request.path
            || self.epoch != request.epoch
            || self.active_sheet_name() != Some(request.sheet.as_str())
        {
            return false;
        }
        let Some(info) = self.blocks.get(&request.block) else {
            return false;
        };
        if info.in_flight != Some((request.request_id, request.fetch_gen)) {
            return false;
        }
        match result {
            Err(ClientError::NotFound(_)) => {
                self.missing_notice =
                    Some("This Spreadsheet was deleted or renamed elsewhere.".to_owned());
                if let Some(info) = self.blocks.get_mut(&request.block) {
                    info.in_flight = None;
                }
                true
            }
            Err(_) => {
                let Some(info) = self.blocks.get_mut(&request.block) else {
                    return false;
                };
                info.in_flight = None;
                info.failed_attempts = info.failed_attempts.saturating_add(1);
                info.retry_delay = if info.retry_delay.is_zero() {
                    BLOCK_RETRY_BASE
                } else {
                    (info.retry_delay * 2).min(BLOCK_RETRY_MAX)
                };
                info.retry_at = Some(Instant::now() + info.retry_delay);
                info.needs_refresh = true;
                true
            }
            Ok(cells) => {
                if request.started_rev < info.shown_rev {
                    if let Some(info) = self.blocks.get_mut(&request.block) {
                        info.in_flight = None;
                    }
                    return false;
                }
                if let Some(problem) = cells.problem {
                    self.damaged_problem = Some(problem);
                    self.damaged_text = cells.text;
                }
                if request.from.is_none() {
                    self.cells.retain(|cell, _| !request.block.contains(*cell));
                }
                self.cells
                    .extend(cells.cells.into_iter().map(|cell| (cell.cell, cell)));
                if let Some(reason) = &cells.calculation_problem {
                    self.calculation_problem = Some(reason.clone());
                } else {
                    self.calculation_problem = None;
                }
                let done = cells.next.is_none();
                let current_gen = self.fetch_gen;
                if let Some(info) = self.blocks.get_mut(&request.block) {
                    if request.started_rev >= info.shown_rev {
                        info.shown_rev = request.started_rev;
                    }
                    info.in_flight = None;
                    info.next_from = cells.next;
                    info.loaded = done || info.loaded;
                    info.failed_attempts = 0;
                    info.retry_delay = Duration::ZERO;
                    info.retry_at = None;
                    let latest = request.fetch_gen >= info.required_gen;
                    info.needs_refresh = !done || !latest || info.required_gen > current_gen;
                    if !info.needs_refresh {
                        info.stale_all = false;
                        info.stale_ranges.clear();
                    }
                }
                if done {
                    self.lru.retain(|key| *key != request.block);
                    self.lru.push_back(request.block);
                    while self.lru.len() > MAX_LOADED_BLOCKS {
                        let Some(oldest) = self.lru.pop_front() else {
                            break;
                        };
                        let busy = self
                            .blocks
                            .get(&oldest)
                            .is_some_and(|info| info.in_flight.is_some());
                        if busy {
                            self.lru.push_back(oldest);
                            continue;
                        }
                        if let Some(info) = self.blocks.remove(&oldest)
                            && (info.loaded || info.next_from.is_some())
                        {
                            self.cells.retain(|cell, _| !oldest.contains(*cell));
                            self.fresh_cells.retain(|cell, _| !oldest.contains(*cell));
                        }
                    }
                }
                if self.edit.mode == EditMode::Select {
                    self.sync_edit_to_selection();
                }
                true
            }
        }
    }

    pub fn apply_edge(
        &mut self,
        request: &EdgeRequest,
        result: Result<SpreadsheetEdge, ClientError>,
    ) -> bool {
        if self.pending_edge.as_ref() != Some(request) {
            return false;
        }
        self.pending_edge = None;
        if self.path.as_ref() != Some(&request.path)
            || self.epoch != request.epoch
            || self.active_sheet_name() != Some(request.sheet.as_str())
            || self.selection != request.selection
        {
            return false;
        }
        let Ok(edge) = result else {
            return false;
        };
        if edge.problem.is_some() || edge.calculation_problem.is_some() {
            return false;
        }
        let mut target = GridCellPos::new(
            edge.target.row.saturating_sub(1) as usize,
            edge.target.column.saturating_sub(1) as usize,
        );
        if let Some(filter) = self.active_sheet_filter() {
            let mut row = target.row;
            while filter.is_hidden(row) {
                match request.direction {
                    GridDirection::Up => {
                        if row == 0 {
                            break;
                        }
                        row -= 1;
                    }
                    GridDirection::Down => {
                        if row + 1 >= MAX_ROWS_USIZE {
                            break;
                        }
                        row += 1;
                    }
                    GridDirection::Left | GridDirection::Right => break,
                }
            }
            target.row = row;
        }
        let next = if request.extend {
            GridSelection::cells(request.selection.anchor, target)
        } else {
            GridSelection::single(target.row, target.col)
        };
        self.set_selection(next);
        self.reveal_pending = true;
        true
    }

    fn apply_stats(
        &mut self,
        request: &StatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    ) -> bool {
        if self.path.as_ref() != Some(&request.path)
            || self.epoch != request.epoch
            || self.active_sheet_name() != Some(request.sheet.as_str())
            || self.rev.map(|r| r.0).unwrap_or(0) != request.rev
            || self.selection_range() != Some(request.range)
            || self.stats_inflight.as_ref() != Some(request)
        {
            return false;
        }
        self.stats_inflight = None;
        match result {
            Ok(stats) => {
                self.stats = Some(stats);
                self.stats_failed = false;
                self.stats_retry_delay = Duration::ZERO;
                self.stats_retry_at = None;
            }
            Err(_) => {
                self.stats = None;
                self.stats_failed = true;
                self.stats_retry_delay = if self.stats_retry_delay.is_zero() {
                    STATS_RETRY_BASE
                } else {
                    (self.stats_retry_delay * 2).min(STATS_RETRY_MAX)
                };
                self.stats_pending_since = Some(Instant::now());
                self.stats_retry_at = Some(Instant::now() + self.stats_retry_delay);
            }
        }
        true
    }

    pub fn apply_overview(
        &mut self,
        path: SpreadsheetPath,
        epoch: u64,
        result: Result<SpreadsheetOverview, ClientError>,
    ) -> bool {
        if self.path.as_ref() != Some(&path) || self.epoch != epoch {
            return false;
        }
        self.overview_inflight = false;
        self.loading_overview = false;
        match result {
            Ok(overview) => {
                if let Some(problem) = overview.problem.clone() {
                    self.damaged_problem = Some(problem);
                    self.damaged_text = overview.text.clone();
                    self.overview = Some(overview);
                    self.missing_notice = None;
                    self.open_error = None;
                    self.overview_refresh_failed = false;
                    self.overview_retry_delay = Duration::ZERO;
                    if self.overview_dirty {
                        self.schedule_overview_refresh(OVERVIEW_DEBOUNCE);
                    }
                    return true;
                }
                if let Some(current) = self.rev
                    && overview.rev < current
                {
                    if self.overview_dirty {
                        self.schedule_overview_refresh(OVERVIEW_DEBOUNCE);
                    }
                    return false;
                }
                let editing_sheet = (self.edit.mode != EditMode::Select)
                    .then(|| self.edit.edit_sheet.clone())
                    .flatten();
                let previous_sheet = self.active_sheet_name().map(str::to_owned);
                let previous_rules = self.format_rules().to_vec();
                let new_rev = overview.rev;
                let sheet_missing = previous_sheet
                    .as_deref()
                    .is_some_and(|name| !overview.sheets.iter().any(|sheet| sheet.name == name));
                let old_active_index = self.active_sheet;
                let mut new_active = previous_sheet
                    .as_deref()
                    .and_then(|name| overview.sheets.iter().position(|sheet| sheet.name == name))
                    .unwrap_or_else(|| {
                        editing_sheet
                            .as_deref()
                            .and_then(|name| {
                                overview.sheets.iter().position(|sheet| sheet.name == name)
                            })
                            .unwrap_or_else(|| {
                                old_active_index.min(overview.sheets.len().saturating_sub(1))
                            })
                    });
                let mut reset_active = previous_sheet.is_none() || sheet_missing;
                if let Some(pending) = self.chrome.pending_open_sheet.clone() {
                    if let Some(index) = overview
                        .sheets
                        .iter()
                        .position(|sheet| sheet.name == pending)
                    {
                        new_active = index;
                        reset_active = true;
                        self.chrome.pending_open_sheet = None;
                    } else if self.chrome.result_refusal.is_some()
                        || self.edit.has_failed_for(&path)
                    {
                        self.chrome.pending_open_sheet = None;
                    }
                }
                self.overview = Some(overview);
                if reset_active {
                    self.active_sheet = new_active;
                    self.chrome.tab_scroll_target = Some(new_active);
                    self.chrome.menu = None;
                    self.chrome.rename = None;
                    self.chrome.drag = Default::default();
                    self.cells.clear();
                    self.fresh_cells.clear();
                    self.reset_loading_indicator();
                    self.blocks.clear();
                    self.lru.clear();
                    if let Some(cell) = self.edit.edit_cell
                        && self.edit.mode != EditMode::Select
                    {
                        self.selection = GridSelection::single(
                            cell.row.saturating_sub(1) as usize,
                            cell.column.saturating_sub(1) as usize,
                        );
                    } else {
                        self.selection = GridSelection::single(0, 0);
                    }
                    self.stats = None;
                    self.stats_inflight = None;
                    self.stats_pending_since = Some(Instant::now());
                    self.calculation_problem = None;
                    self.reset_scroll = true;
                    self.focus_pending = true;
                    self.pending_edge = None;
                    self.deferred_edge = None;
                    self.pending_dialog = None;
                    self.reveal_pending = false;
                    self.reset_stats_schedule();
                } else if new_active != self.active_sheet {
                    self.active_sheet = new_active;
                    self.chrome.tab_scroll_target = Some(new_active);
                }
                self.rebuild_col_offsets();
                let new_rules = self.format_rules();
                if previous_rules != new_rules {
                    self.prepared_formats = PreparedFormats::new(new_rules);
                }
                self.reapply_pending_optimistic_ops(&path);
                self.damaged_problem = None;
                self.damaged_text = None;
                if self.rev.is_none_or(|current| new_rev >= current) {
                    self.rev = Some(new_rev);
                }
                let drafting =
                    self.path.as_ref() == Some(&path) && self.edit.mode != EditMode::Select;
                self.edit.observe_rev_idle(&path, new_rev, drafting);
                self.missing_notice = None;
                self.open_error = None;
                self.overview_refresh_failed = false;
                self.overview_retry_delay = Duration::ZERO;
                if self.edit.mode == EditMode::Select {
                    self.sync_edit_to_selection();
                }
                if self.overview_dirty {
                    self.schedule_overview_refresh(OVERVIEW_DEBOUNCE);
                }
                true
            }
            Err(ClientError::NotFound(_)) => {
                self.missing_notice =
                    Some("This Spreadsheet was deleted or renamed elsewhere.".to_owned());
                self.overview_dirty = false;
                self.overview_refresh_at = None;
                true
            }
            Err(error) => {
                self.overview_refresh_failed = true;
                self.overview_retry_delay = if self.overview_retry_delay.is_zero() {
                    OVERVIEW_RETRY_BASE
                } else {
                    (self.overview_retry_delay * 2).min(OVERVIEW_RETRY_MAX)
                };
                self.overview_dirty = true;
                self.overview_refresh_at = Some(Instant::now() + self.overview_retry_delay);
                if self.overview.is_none() {
                    self.open_error = Some(format!("Could not open Spreadsheet: {error}"));
                } else {
                    self.open_error = None;
                }
                true
            }
        }
    }
}

fn cell_numeric_value(cell: &SheetCell) -> Option<f64> {
    if let CellValue::Number(value) = &cell.contents {
        return value.is_finite().then_some(*value);
    }
    if cell.value_type != CellValueType::Number {
        return None;
    }
    let raw = cell.displayed.trim();
    let percent = raw.ends_with('%');
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
        .collect();
    let parsed: f64 = cleaned.parse().ok()?;
    parsed
        .is_finite()
        .then_some(if percent { parsed / 100.0 } else { parsed })
}

pub fn named_fill(palette: &ThemePalette, color: NamedColor) -> Color {
    palette.spreadsheet_fill(color)
}

pub fn named_text(palette: &ThemePalette, color: NamedColor) -> Color {
    palette.spreadsheet_text(color)
}

/// Controls whether a numeric display fits its column, using a conservative digit width.
pub fn numeric_too_wide(text: &str, width: f32, bold: bool) -> bool {
    let digit = if bold { 7.9 } else { 7.45 };
    let mut total = 12.0f32;
    for ch in text.chars() {
        total += match ch {
            '.' | ',' | '\'' => digit * 0.45,
            ' ' => digit * 0.55,
            _ => digit,
        };
    }
    total > width
}

pub fn is_not_calculated(cell: &SheetCell) -> bool {
    matches!(cell.contents, CellValue::Formula(_)) && !cell.live && !cell.calculated
}

/// Plain explanation for a Kept Value in the formula bar.
pub const KEPT_VALUE_EXPLANATION: &str = "Kept Value: Rain cannot calculate this formula. The saved value is shown; edit the cell to replace it, or export to Excel to keep it.";

/// Plain explanation of a formula error code, with what to do about it.
pub fn error_explanation(error: &str) -> String {
    let code = error.trim();
    let reason = match code {
        "#NULL!" => {
            "This formula refers to two ranges that do not overlap. Use a comma to join ranges, or check the cell addresses."
        }
        "#DIV/0!" => {
            "This formula divides by zero or by an empty cell. Check the divisor, or use IFERROR to show something else."
        }
        "#VALUE!" => {
            "This formula needs a number but found text. Check the cell types, and enclose text in quotes."
        }
        "#REF!" => {
            "This formula refers to a cell or Sheet that no longer exists. Choose a new cell, or undo the change."
        }
        "#NAME?" => {
            "This formula uses a function or name that Rain does not recognise. Check the spelling and use English function names."
        }
        "#NUM!" => {
            "This calculation produced an invalid number. Check the values passed to the function."
        }
        "#N/A" => {
            "A lookup could not find the value. Check the lookup value and the range it searches."
        }
        "#ERROR!" => {
            "This formula is incomplete or cannot be read. Check the brackets, quotes and operators."
        }
        "#N/IMPL" | "#N/IMPL!" => {
            "Rain cannot calculate this function yet. Simplify the formula or use a supported function."
        }
        "#SPILL!" => {
            "This result would spill into cells that are not empty. Clear the cells in the way, or move the formula."
        }
        "#CALC!" => {
            "This calculation could not produce a result. Check the function arguments for an empty or unsupported value."
        }
        "#CIRC!" => {
            "This formula refers back to its own cell, so it is circular. Change or remove the reference to break the loop."
        }
        _ => "The calculation failed. Check the formula and its inputs.",
    };
    reason.to_owned()
}

/// Error explanation with the cell where the error started, when known.
#[must_use]
pub fn formula_error_explanation(error: &str, origin: Option<&str>) -> String {
    let mut text = error_explanation(error);
    if let Some(origin) = origin.map(str::trim).filter(|origin| !origin.is_empty()) {
        text.push_str(&format!(" The error starts in {origin}."));
    }
    text
}

/// Spreadsheet screen actions, background fetching and event handling on the app.
impl RainApp {
    pub(crate) fn reveal_sheet_selection(&mut self, tx: &mut Tx) {
        if let Some((x, y)) = self
            .spreadsheet
            .reveal_scroll_target(self.spreadsheet.selection.focus)
        {
            tx.scroll_to_instant_f64(viewport_key(SHEET_GRID_KEY), x, y);
        }
    }

    /// Opens a Spreadsheet in the Spreadsheet screen.
    pub fn open_spreadsheet(&mut self, path: SpreadsheetPath) {
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        self.flush_save_if_dirty();
        self.workspace_tabs
            .open(crate::tabs::TabTarget::Spreadsheet(path.clone()));
        self.active_view = ActiveView::Spreadsheet;
        self.record_nav(crate::history::NavLocation::Spreadsheet(path.clone()));
        self.status_notice = None;
        self.pending_sheet_target = None;
        self.set_last_open(path.as_str());
        self.record_recent(path.as_str());
        self.spreadsheet.begin_open(path);
        self.spreadsheet.schedule_overview_refresh(Duration::ZERO);
        if self.backlinks_open {
            self.refresh_backlinks();
        }
    }

    /// Switches to another Sheet, keeping a formula edit open when a reference fits.
    pub fn switch_sheet(&mut self, index: usize) {
        if self.spreadsheet.edit.mode != EditMode::Select && self.formula_pick_fits() {
            self.spreadsheet.set_active_sheet(index);
            self.spreadsheet.focus_pending = false;
            return;
        }
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        self.spreadsheet.set_active_sheet(index);
        self.spreadsheet.sync_edit_to_selection();
    }

    /// Triggers a background refresh of the sidebar Spreadsheet summaries.
    pub fn refresh_spreadsheets(&mut self) {
        let (request_id, mutation_epoch) = self.begin_spreadsheets_list_request();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(list) = client.list_spreadsheets().await {
                let _ = tx.send(AppMsg::SpreadsheetsLoaded {
                    request_id,
                    mutation_epoch,
                    list,
                });
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    pub(crate) fn apply_spreadsheet_overview(
        &mut self,
        path: SpreadsheetPath,
        epoch: u64,
        result: Result<SpreadsheetOverview, ClientError>,
    ) -> bool {
        self.spreadsheet.apply_overview(path, epoch, result)
    }

    pub(crate) fn apply_spreadsheet_block(
        &mut self,
        request: BlockRequest,
        result: Result<SpreadsheetCells, ClientError>,
    ) -> bool {
        self.spreadsheet.apply_block(&request, result)
    }

    pub(crate) fn apply_spreadsheet_stats(
        &mut self,
        request: StatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    ) -> bool {
        self.spreadsheet.apply_stats(&request, result)
    }

    pub(crate) fn apply_spreadsheet_edge(
        &mut self,
        request: EdgeRequest,
        result: Result<SpreadsheetEdge, ClientError>,
    ) -> bool {
        self.spreadsheet.apply_edge(&request, result)
    }

    fn spawn_spreadsheet_edge(
        &mut self,
        from: GridCellPos,
        direction: GridDirection,
        extend: bool,
    ) {
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        self.spreadsheet.next_edge_request = self.spreadsheet.next_edge_request.wrapping_add(1);
        let request = EdgeRequest {
            id: self.spreadsheet.next_edge_request,
            path: path.clone(),
            sheet: sheet.clone(),
            epoch: self.spreadsheet.epoch,
            selection: self.spreadsheet.selection,
            from,
            direction,
            extend,
        };
        self.spreadsheet.pending_edge = Some(request.clone());
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let cell = CellRef::new(from.row as u32 + 1, from.col as u32 + 1);
            let core_direction = match direction {
                GridDirection::Up => EdgeDirection::Up,
                GridDirection::Down => EdgeDirection::Down,
                GridDirection::Left => EdgeDirection::Left,
                GridDirection::Right => EdgeDirection::Right,
            };
            let result = client
                .spreadsheet_edge(&path, Some(&sheet), cell, core_direction)
                .await;
            let _ = tx.send(AppMsg::SpreadsheetEdge { request, result });
            if let Some(w) = waker {
                w();
            }
        });
    }

    fn local_sheet_edge_target(
        &self,
        from: GridCellPos,
        direction: GridDirection,
    ) -> Option<GridCellPos> {
        if self.spreadsheet.has_active_filter() {
            self.spreadsheet
                .loaded_edge_target_filtered(from, direction)
        } else {
            self.spreadsheet.loaded_edge_target(from, direction)
        }
    }

    pub(crate) fn spreadsheet_edge_decision(
        &mut self,
        from: GridCellPos,
        direction: GridDirection,
        extend: bool,
    ) -> GridEdge {
        let Some(path) = self.spreadsheet.path.clone() else {
            return GridEdge::Deferred;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return GridEdge::Deferred;
        };
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            self.set_edit_notice(format!("Could not move because {reason}."));
            return GridEdge::Deferred;
        }
        if self.sheet_has_pending_saves_for(&path) {
            self.spreadsheet.deferred_edge = Some(DeferredEdge {
                path,
                sheet,
                selection: self.spreadsheet.selection,
                from,
                direction,
                extend,
            });
            return GridEdge::Deferred;
        }
        if let Some(target) = self.local_sheet_edge_target(from, direction) {
            return GridEdge::Move(target);
        }
        self.spawn_spreadsheet_edge(from, direction, extend);
        GridEdge::Deferred
    }

    fn flush_pending_sheet_dialog(&mut self, tx: &mut Tx) -> bool {
        let Some(dialog) = self.spreadsheet.pending_dialog.clone() else {
            return false;
        };
        let (path, sheet) = match &dialog {
            PendingSheetDialog::Sort { path, sheet, .. }
            | PendingSheetDialog::Filter { path, sheet, .. } => (path.clone(), sheet.clone()),
        };
        let is_sort = matches!(dialog, PendingSheetDialog::Sort { .. });
        if self.spreadsheet.path.as_ref() != Some(&path)
            || self.spreadsheet.active_sheet_name() != Some(sheet.as_str())
        {
            self.spreadsheet.pending_dialog = None;
            return true;
        }
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            self.spreadsheet.pending_dialog = None;
            let verb = if is_sort { "sort" } else { "filter" };
            self.set_edit_notice(format!("Could not {verb} because {reason}."));
            return true;
        }
        if self.sheet_has_pending_saves_for(&path) || !self.spreadsheet.sheet_ready_for_table() {
            return false;
        }
        self.spreadsheet.pending_dialog = None;
        match dialog {
            PendingSheetDialog::Sort {
                column0,
                direction,
                multi,
                ..
            } => self.open_sort_dialog(column0, direction, multi, tx),
            PendingSheetDialog::Filter { column0, .. } => self.open_filter_panel(column0, tx),
        }
        true
    }

    fn flush_deferred_sheet_edge(&mut self) -> bool {
        let Some(intent) = self.spreadsheet.deferred_edge.clone() else {
            return false;
        };
        if self.spreadsheet.path.as_ref() != Some(&intent.path)
            || self.spreadsheet.active_sheet_name() != Some(intent.sheet.as_str())
            || self.spreadsheet.selection != intent.selection
        {
            self.spreadsheet.deferred_edge = None;
            return true;
        }
        if let Some(reason) = self.sheet_save_failure_for(&intent.path) {
            self.spreadsheet.deferred_edge = None;
            self.set_edit_notice(format!("Could not move because {reason}."));
            return true;
        }
        if self.sheet_has_pending_saves_for(&intent.path) {
            return false;
        }
        self.spreadsheet.deferred_edge = None;
        if let Some(target) = self.local_sheet_edge_target(intent.from, intent.direction) {
            let next = if intent.extend {
                GridSelection::cells(self.spreadsheet.selection.anchor, target)
            } else {
                GridSelection::single(target.row, target.col)
            };
            self.spreadsheet.set_selection(next);
            self.spreadsheet.reveal_pending = true;
        } else {
            self.spawn_spreadsheet_edge(intent.from, intent.direction, intent.extend);
        }
        true
    }

    pub(crate) fn handle_spreadsheet_updated(
        &mut self,
        path: SpreadsheetPath,
        rev: SpreadsheetRevision,
        changed_ranges: Vec<ChangedRange>,
        structure: Option<StructureChange>,
    ) {
        self.apply_sheet_revision(&path, rev, &changed_ranges, structure.as_ref());
        if self.spreadsheet.path.as_ref() != Some(&path) {
            return;
        }
        self.spreadsheet
            .apply_updated_event(rev, &changed_ranges, structure.as_ref());
    }

    pub(crate) fn handle_spreadsheet_created(
        &mut self,
        path: SpreadsheetPath,
        rev: SpreadsheetRevision,
    ) {
        let _ = self.note_vault_revision(rev);
        self.spreadsheet.edit.expect_missed_events(&path);
        if self.spreadsheet.path.as_ref() != Some(&path) {
            return;
        }
        if self.spreadsheet.overview.is_some()
            && self.spreadsheet.rev.is_some_and(|current| current >= rev)
        {
            return;
        }
        if let Some(pending) = self.spreadsheet.edit.pending_load.take() {
            self.spreadsheet.edit.kept_input.clear();
            self.spreadsheet.edit.kept_paste_wait = None;
            self.spreadsheet.edit.kept_paste_ready = None;
            if !pending.text.is_empty() {
                self.spreadsheet.edit.notice = Some(format!(
                    "{} was still loading; the text you typed was not applied.",
                    pending.cell.to_a1()
                ));
            }
        }
        self.spreadsheet.epoch = self.spreadsheet.epoch.wrapping_add(1);
        self.spreadsheet.fetch_gen = self.spreadsheet.fetch_gen.wrapping_add(1);
        self.spreadsheet.rev = Some(rev);
        self.spreadsheet.overview = None;
        self.spreadsheet.loading_overview = true;
        self.spreadsheet.damaged_problem = None;
        self.spreadsheet.damaged_text = None;
        self.spreadsheet.calculation_problem = None;
        self.spreadsheet.missing_notice = None;
        self.spreadsheet.sheet_notice = None;
        self.spreadsheet.open_error = None;
        self.spreadsheet.cells.clear();
        self.spreadsheet.fresh_cells.clear();
        self.spreadsheet.reset_loading_indicator();
        self.spreadsheet.blocks.clear();
        self.spreadsheet.lru.clear();
        self.spreadsheet.pending_edge = None;
        self.spreadsheet.overview_inflight = false;
        self.spreadsheet.overview_refresh_failed = false;
        self.spreadsheet.overview_retry_delay = Duration::ZERO;
        self.spreadsheet.reset_stats_schedule();
        self.spreadsheet.schedule_overview_refresh(Duration::ZERO);
    }

    pub(crate) fn handle_spreadsheet_deleted(&mut self, path: &SpreadsheetPath) {
        if self
            .spreadsheet
            .filters
            .pending_hidden
            .as_ref()
            .is_some_and(|pending| &pending.path == path)
        {
            self.spreadsheet.filters.pending_hidden = None;
            self.spreadsheet.edit.notice = Some(
                "The Spreadsheet was deleted or renamed, so the hidden-row change was not applied."
                    .to_owned(),
            );
        }
        if self.spreadsheet.path.as_ref() == Some(path) {
            self.spreadsheet.missing_notice =
                Some("This Spreadsheet was deleted or renamed elsewhere.".to_owned());
            self.spreadsheet.pending_edge = None;
        }
    }

    pub(crate) fn handle_spreadsheet_renamed(
        &mut self,
        from: &SpreadsheetPath,
        to: &SpreadsheetPath,
        rev: SpreadsheetRevision,
    ) {
        self.spreadsheet.edit.rename_path(from, to);
        self.rename_clipboard_path(from, to);
        if let Some(pending) = self.spreadsheet.filters.pending_hidden.as_mut()
            && &pending.path == from
        {
            pending.path = to.clone();
        }
        if self.spreadsheet.path.as_ref() != Some(from) {
            self.retry_failed_edits_after_rename(to);
            return;
        }
        self.spreadsheet.path = Some(to.clone());
        self.spreadsheet.title = to.file_stem().to_owned();
        self.spreadsheet.missing_notice = None;
        self.spreadsheet.open_error = None;
        self.spreadsheet.epoch = self.spreadsheet.epoch.wrapping_add(1);
        self.spreadsheet.fetch_gen = self.spreadsheet.fetch_gen.wrapping_add(1);
        if self.spreadsheet.rev.is_none_or(|current| rev >= current) {
            self.spreadsheet.rev = Some(rev);
        }
        let fetch_gen = self.spreadsheet.fetch_gen;
        for info in self.spreadsheet.blocks.values_mut() {
            info.needs_refresh = true;
            info.required_gen = fetch_gen;
            info.in_flight = None;
            info.next_from = None;
            info.failed_attempts = 0;
            info.retry_delay = Duration::ZERO;
            info.retry_at = None;
        }
        self.spreadsheet.pending_edge = None;
        self.spreadsheet.overview_inflight = false;
        self.spreadsheet.overview_refresh_failed = false;
        self.spreadsheet.overview_retry_delay = Duration::ZERO;
        self.spreadsheet.reset_stats_schedule();
        self.spreadsheet.schedule_overview_refresh(Duration::ZERO);
        self.retry_failed_edits_after_rename(to);
    }

    pub(crate) fn handle_spreadsheet_rescan(&mut self) {
        self.refresh_spreadsheets();
        if self.active_view != ActiveView::Spreadsheet || self.spreadsheet.path.is_none() {
            return;
        }
        self.spreadsheet.mark_reload();
    }

    pub(crate) fn handle_spreadsheet_reconnect(&mut self) {
        if self.active_view != ActiveView::Spreadsheet || self.spreadsheet.path.is_none() {
            return;
        }
        self.retry_all_failed_sheet_edits();
        self.refresh_spreadsheets();
        self.spreadsheet.mark_reload();
    }

    /// Runs each frame on the UI thread to schedule visible block and stats reads.
    pub(crate) fn tick_spreadsheet(&mut self, tx: &mut Tx) -> bool {
        let mut changed = self.tick_sheet_clipboard(tx);
        if self.tick_pending_spreadsheet_deletes() {
            changed = true;
        }
        if self.active_view != ActiveView::Spreadsheet {
            return changed;
        }
        if self.advance_pending_sheet_load() {
            changed = true;
        }
        if self.resume_kept_sheet_input(tx) {
            changed = true;
        }
        if self.flush_pending_sheet_dialog(tx) {
            changed = true;
        }
        if self.flush_deferred_sheet_edge() {
            changed = true;
        }
        if self.tick_pending_fill_to_data() {
            changed = true;
        }
        if self.spreadsheet.tick_loading_indicator() {
            changed = true;
        }
        if let Some(index) = self.spreadsheet.chrome.tab_scroll_target {
            let ready = self
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| index < overview.sheets.len())
                && self.spreadsheet.chrome.tab_rects.contains_key(&index);
            if ready {
                self.spreadsheet.chrome.tab_scroll_target = None;
                tx.scroll_into_view_in("sheet-tabs-scroll", format!("sheet-tab-{index}"));
                changed = true;
            }
        }
        if let Some((path, sheet)) = self.spreadsheet.chrome.pending_history_sheet.clone() {
            if self.spreadsheet.path.as_ref() == Some(&path) && self.spreadsheet.overview.is_some()
            {
                if let Some(index) = self
                    .spreadsheet
                    .overview
                    .as_ref()
                    .and_then(|overview| overview.sheets.iter().position(|s| s.name == sheet))
                {
                    self.spreadsheet.chrome.pending_history_sheet = None;
                    if self.spreadsheet.active_sheet != index {
                        self.spreadsheet.set_active_sheet(index);
                        changed = true;
                    }
                }
            } else {
                self.spreadsheet.chrome.pending_history_sheet = None;
            }
        }
        if let Some((path, cells)) = self.spreadsheet.edit.pending_reveal.take()
            && self.spreadsheet.path.as_ref() == Some(&path)
            && let Some(first) = cells.first()
        {
            if let Some(index) = self.spreadsheet.overview.as_ref().and_then(|overview| {
                overview
                    .sheets
                    .iter()
                    .position(|sheet| sheet.name == first.sheet)
            }) && index != self.spreadsheet.active_sheet
            {
                self.spreadsheet.set_active_sheet(index);
            }
            let row = first.cell.row.saturating_sub(1) as usize;
            let col = first.cell.column.saturating_sub(1) as usize;
            if self.spreadsheet.row_is_hidden(row) {
                self.spreadsheet.edit.notice = Some(format!(
                    "Row {} is hidden by the filter; clear the filter to see it.",
                    row + 1
                ));
            } else {
                self.spreadsheet
                    .set_selection(GridSelection::single(row, col));
                self.spreadsheet.sync_edit_to_selection();
                self.spreadsheet.reveal_pending = true;
            }
            changed = true;
        }
        if self.spreadsheet.reset_scroll && self.spreadsheet.path.is_some() {
            tx.scroll_to_instant_f64(viewport_key(SHEET_GRID_KEY), 0.0, 0.0);
            self.spreadsheet.reset_scroll = false;
            changed = true;
        }
        if self.spreadsheet.reveal_pending {
            let cell = self.spreadsheet.selection.focus;
            if let Some((x, y)) = self.spreadsheet.reveal_scroll_target(cell) {
                tx.scroll_to_instant_f64(viewport_key(SHEET_GRID_KEY), x, y);
            }
            self.spreadsheet.reveal_pending = false;
            changed = true;
        }
        if self.spreadsheet.focus_pending && self.spreadsheet.active_sheet_overview().is_some() {
            let key = self.editor_focus_key();
            tx.focus_when_shown(key, false);
            self.spreadsheet.focus_pending = false;
            changed = true;
        }
        if let Some((path, epoch)) = self.spreadsheet.plan_overview() {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            self.rt.spawn(async move {
                let result = client.read_spreadsheet(&path).await;
                let _ = tx.send(AppMsg::SpreadsheetOverview {
                    path,
                    epoch,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        self.spreadsheet.refresh_filter_pins();
        let saves_pending = self
            .spreadsheet
            .path
            .clone()
            .is_some_and(|path| self.sheet_has_pending_saves_for(&path));
        let filter_requests = if !saves_pending
            && let (Some(path), Some(sheet)) = (
                self.spreadsheet.path.clone(),
                self.spreadsheet.active_sheet_name().map(str::to_owned),
            ) {
            self.spreadsheet
                .filters
                .plan_value_fetches(&sheet, &path, self.spreadsheet.epoch)
        } else {
            Vec::new()
        };
        for request in filter_requests {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let req = request.clone();
            self.rt.spawn(async move {
                let rows = req
                    .data_end_row
                    .saturating_sub(req.data_start_row)
                    .saturating_add(1) as usize;
                let mut values = vec![FilteredValue::default(); rows.max(1)];
                let range = CellRange::new(
                    CellRef::new(req.data_start_row + 1, req.column + 1),
                    CellRef::new(req.data_end_row + 1, req.column + 1),
                );
                let result: Result<crate::sheet_filter::FilterValueTable, String> = async {
                    let _ = range;
                    let chunk_rows = 2000u32;
                    let mut start = req.data_start_row;
                    while start <= req.data_end_row {
                        let end = start.saturating_add(chunk_rows - 1).min(req.data_end_row);
                        let chunk = CellRange::new(
                            CellRef::new(start + 1, req.column + 1),
                            CellRef::new(end + 1, req.column + 1),
                        )
                        .map_err(|error| error.to_string())?;
                        let page = client
                            .read_spreadsheet_cells(
                                &req.path,
                                Some(&req.sheet),
                                Some(chunk),
                                None,
                                Some(2000),
                            )
                            .await
                            .map_err(|error| error.to_string())?;
                        for cell in page.cells {
                            let index = cell
                                .cell
                                .row
                                .saturating_sub(1)
                                .saturating_sub(req.data_start_row)
                                as usize;
                            if index < values.len() {
                                values[index] = FilteredValue {
                                    displayed: cell.displayed,
                                    value_type: cell.value_type,
                                    error: cell.error,
                                    empty: false,
                                    number: None,
                                };
                            }
                        }
                        start = end.saturating_add(1);
                    }
                    Ok(crate::sheet_filter::build_value_table(values))
                }
                .await;
                let _ = tx.send(AppMsg::SpreadsheetFilterValues {
                    request: req,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        if !saves_pending && let Some(request) = self.spreadsheet.plan_filtered_stats() {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let req = request.clone();
            self.rt.spawn(async move {
                let mut sum = 0.0f64;
                let mut numeric_count = 0usize;
                let mut count = 0usize;
                let mut failure = None;
                for run in &req.runs {
                    match client
                        .spreadsheet_stats(&req.path, Some(&req.sheet), *run)
                        .await
                    {
                        Ok(stats) => {
                            sum += stats.sum;
                            numeric_count += stats.numeric_count;
                            count += stats.count;
                        }
                        Err(error) => {
                            failure = Some(error.to_string());
                            break;
                        }
                    }
                }
                let result = match failure {
                    Some(reason) => Err(ClientError::BadRequest(reason)),
                    None => Ok(SpreadsheetStats {
                        path: req.path.clone(),
                        sheet: req.sheet.clone(),
                        range: req.selection,
                        sum,
                        average: (numeric_count > 0).then_some(sum / numeric_count as f64),
                        count,
                        numeric_count,
                        problem: None,
                        text: None,
                        calculation_problem: None,
                    }),
                };
                let _ = tx.send(AppMsg::SpreadsheetFilteredStats {
                    request: req,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        let (blocks, stats) = self.spreadsheet.plan_fetches();
        for request in blocks {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let req = request.clone();
            self.rt.spawn(async move {
                let result = client
                    .read_spreadsheet_cells(
                        &req.path,
                        Some(&req.sheet),
                        Some(req.range),
                        req.from,
                        None,
                    )
                    .await;
                let _ = tx.send(AppMsg::SpreadsheetBlock {
                    request: req,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        if let Some(request) = stats {
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let req = request.clone();
            self.rt.spawn(async move {
                let result = client
                    .spreadsheet_stats(&req.path, Some(&req.sheet), req.range)
                    .await;
                let _ = tx.send(AppMsg::SpreadsheetStats {
                    request: req,
                    result,
                });
                if let Some(w) = waker {
                    w();
                }
            });
            changed = true;
        }
        changed
    }

    /// Toggles the conditional formatting rules popover.
    pub fn toggle_condfmt_panel(&mut self, tx: &mut Tx) {
        if self.spreadsheet.condfmt.open {
            self.close_condfmt_panel(tx);
            return;
        }
        if self.spreadsheet.path.is_none() || self.spreadsheet.active_sheet_overview().is_none() {
            return;
        }
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.condfmt.open = true;
        self.spreadsheet.condfmt.error = None;
        self.spreadsheet.condfmt.range = TextEdit::new(self.sheet_selection_range_text());
        self.spreadsheet.condfmt.value = TextEdit::new("");
        self.spreadsheet.condfmt.max = TextEdit::new("");
    }

    /// Closes the conditional formatting rules popover.
    pub fn close_condfmt_panel(&mut self, tx: &mut Tx) {
        if self.spreadsheet.condfmt.open {
            self.spreadsheet.condfmt.open = false;
            self.spreadsheet.condfmt.error = None;
            tx.focus_when_shown(SHEET_GRID_KEY, false);
        }
    }

    /// Selects the conditional formatting operator pill.
    pub fn condfmt_select_op(&mut self, op: CondFormatOpChoice) {
        self.spreadsheet.condfmt.op = op;
        self.spreadsheet.condfmt.error = None;
    }

    /// Selects the conditional formatting tone swatch.
    pub fn condfmt_select_tone(&mut self, tone: CondFormatTone) {
        self.spreadsheet.condfmt.tone = tone;
        self.spreadsheet.condfmt.error = None;
    }

    /// Current selection as an A1 range string for the rules form.
    pub fn sheet_selection_range_text(&self) -> String {
        let (top, bottom, left, right) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
        let range = crate::grid_coords::clamped_grid_range(top, bottom, left, right);
        if range.start == range.end {
            range.start.to_a1()
        } else {
            range.to_string()
        }
    }

    /// Adds a rule from the popover form and sends it through the server edit pipeline.
    pub fn condfmt_add_rule(&mut self, _tx: &mut Tx) {
        let range_raw = self.spreadsheet.condfmt.range.text.trim().to_owned();
        let range = match CellRange::parse_a1(&range_raw) {
            Ok(range) => range,
            Err(_) => {
                self.spreadsheet.condfmt.error = Some("Enter a range such as B2:B20.".to_owned());
                return;
            }
        };
        let op_choice = self.spreadsheet.condfmt.op;
        let value_raw = self.spreadsheet.condfmt.value.text.trim().to_owned();
        let max_raw = self.spreadsheet.condfmt.max.text.trim().to_owned();
        let parse_number = |raw: &str| -> Result<f64, ()> {
            let value: f64 = raw.parse().map_err(|_| ())?;
            value.is_finite().then_some(value).ok_or(())
        };
        let op = match op_choice {
            CondFormatOpChoice::Gt => match parse_number(&value_raw) {
                Ok(value) => CondFormatOp::Gt(value),
                Err(()) => {
                    self.spreadsheet.condfmt.error = Some("Enter a number.".to_owned());
                    return;
                }
            },
            CondFormatOpChoice::Lt => match parse_number(&value_raw) {
                Ok(value) => CondFormatOp::Lt(value),
                Err(()) => {
                    self.spreadsheet.condfmt.error = Some("Enter a number.".to_owned());
                    return;
                }
            },
            CondFormatOpChoice::Gte => match parse_number(&value_raw) {
                Ok(value) => CondFormatOp::Gte(value),
                Err(()) => {
                    self.spreadsheet.condfmt.error = Some("Enter a number.".to_owned());
                    return;
                }
            },
            CondFormatOpChoice::Lte => match parse_number(&value_raw) {
                Ok(value) => CondFormatOp::Lte(value),
                Err(()) => {
                    self.spreadsheet.condfmt.error = Some("Enter a number.".to_owned());
                    return;
                }
            },
            CondFormatOpChoice::Between => {
                let (Ok(min), Ok(max)) = (parse_number(&value_raw), parse_number(&max_raw)) else {
                    self.spreadsheet.condfmt.error =
                        Some("Enter two numbers for between.".to_owned());
                    return;
                };
                if min > max {
                    self.spreadsheet.condfmt.error =
                        Some("The lower number must not be greater than the upper.".to_owned());
                    return;
                }
                CondFormatOp::Between { min, max }
            }
            CondFormatOpChoice::Eq => {
                if value_raw.is_empty() {
                    self.spreadsheet.condfmt.error = Some("Enter a value.".to_owned());
                    return;
                }
                CondFormatOp::Eq(value_raw)
            }
            CondFormatOpChoice::NotEq => {
                if value_raw.is_empty() {
                    self.spreadsheet.condfmt.error = Some("Enter a value.".to_owned());
                    return;
                }
                CondFormatOp::NotEq(value_raw)
            }
            CondFormatOpChoice::Contains => {
                if value_raw.is_empty() {
                    self.spreadsheet.condfmt.error = Some("Enter text to match.".to_owned());
                    return;
                }
                CondFormatOp::Contains(value_raw)
            }
            CondFormatOpChoice::NotEmpty => CondFormatOp::NotEmpty,
        };
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        if !self.sheet_can_edit() {
            self.spreadsheet.condfmt.error =
                Some("This Spreadsheet cannot be edited right now.".to_owned());
            return;
        }
        let mut rules = self.spreadsheet.conditional_formats().to_vec();
        rules.push(ConditionalFormatRule {
            range,
            op,
            tone: self.spreadsheet.condfmt.tone,
        });
        self.enqueue_sheet_ops(
            path,
            vec![rain_core::EditOp::SetConditionalFormats { sheet, rules }],
        );
        self.spreadsheet.condfmt.value = TextEdit::new("");
        self.spreadsheet.condfmt.max = TextEdit::new("");
        self.spreadsheet.condfmt.error = None;
    }

    /// Removes one conditional formatting rule through the server edit pipeline.
    pub fn condfmt_delete_rule(&mut self, index: usize) {
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let mut rules = self.spreadsheet.conditional_formats().to_vec();
        if index >= rules.len() {
            return;
        }
        rules.remove(index);
        self.spreadsheet.condfmt.error = None;
        self.enqueue_sheet_ops(
            path,
            vec![rain_core::EditOp::SetConditionalFormats { sheet, rules }],
        );
    }

    /// Builds the Spreadsheet grid element for the current state.
    pub(crate) fn build_spreadsheet_grid(&self, palette: &ThemePalette) -> rune::El {
        let frozen = self.spreadsheet.frozen();
        let palette_copy = *palette;
        Grid::new(SHEET_GRID_KEY, MAX_ROWS_USIZE, MAX_COLS_USIZE, palette_copy)
            .heading_width(HEADING_WIDTH)
            .heading_height(HEADING_HEIGHT)
            .row_height(ROW_HEIGHT)
            .frozen_rows(frozen.rows as usize)
            .frozen_cols(frozen.columns as usize)
            .row_label(|app: &RainApp, row| app.spreadsheet.grid_row_label(row))
            .row_hidden(|app: &RainApp, row| row >= app.spreadsheet.display_row_count())
            .column_badge(|app: &RainApp, col| app.spreadsheet.filter_column_badge(col))
            .col_width(|app: &RainApp, col| app.spreadsheet.column_width(col).max(1.0))
            .cell(move |app: &RainApp, row, col| {
                if row >= app.spreadsheet.display_row_count() {
                    return GridCell::default();
                }
                let sheet_row = app.spreadsheet.display_to_sheet_row(row);
                app.spreadsheet.grid_cell(sheet_row, col, &palette_copy)
            })
            .selection(|app: &RainApp| app.spreadsheet.display_selection(app.spreadsheet.selection))
            .on_selection(|app: &mut RainApp, selection, tx| {
                let sheet_selection = app.spreadsheet.selection_from_display(selection);
                app.on_sheet_selection(sheet_selection, tx);
            })
            .on_cell_double_press(|app: &mut RainApp, _tx| {
                app.handle_sheet_cell_double_press();
            })
            .on_column_resize(|app: &mut RainApp, col, phase, dx, tx| {
                app.handle_column_resize(col, phase, dx, tx);
            })
            .on_column_fit(|app: &mut RainApp, col, _tx| {
                app.fit_columns(col);
            })
            .on_row_header_menu(|app: &mut RainApp, row, press, tx| {
                let sheet_row = app.spreadsheet.display_to_sheet_row(row);
                app.open_row_heading_menu(sheet_row, [press.x, press.y], tx);
            })
            .on_column_header_menu(|app: &mut RainApp, col, press, tx| {
                app.open_column_heading_menu(col, [press.x, press.y], tx);
            })
            .keyboard_when(|app: &RainApp| {
                app.spreadsheet.edit.mode == crate::spreadsheet_edit::EditMode::Select
            })
            .on_pointer_pick(|app: &mut RainApp, mut pick, tx| {
                pick.selection = app.spreadsheet.selection_from_display(pick.selection);
                app.handle_grid_pointer_pick(pick, tx)
            })
            .hide_selection(|app: &RainApp| app.spreadsheet.editing_on_other_sheet())
            .reference_layer(move |app: &RainApp| {
                crate::ui::formula_outline::reference_layer(app, &palette_copy)
            })
            .overlay(move |app: &RainApp| {
                crate::ui::spreadsheet_view::build_grid_overlays(app, &palette_copy)
            })
            .cell_editor(
                self.spreadsheet.edit.mode != EditMode::Select,
                move |app: &RainApp| {
                    crate::ui::spreadsheet_view::build_cell_editor(app, &palette_copy)
                },
            )
            .used_bounds(|app: &RainApp| app.spreadsheet.display_used_bounds())
            .data_edge(|app: &mut RainApp, from, dir, extend| {
                let sheet_from =
                    GridCellPos::new(app.spreadsheet.display_to_sheet_row(from.row), from.col);
                match app.spreadsheet_edge_decision(sheet_from, dir, extend) {
                    GridEdge::Move(target) => {
                        let display_row = app
                            .spreadsheet
                            .sheet_to_display_row(target.row)
                            .unwrap_or(from.row);
                        GridEdge::Move(GridCellPos::new(display_row, target.col))
                    }
                    GridEdge::Deferred => GridEdge::Deferred,
                }
            })
            .build(&self.spreadsheet.grid, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::grid::GridSelectionKind;
    use rain_core::{CellFormat, FormatRule, FrozenPanes, SheetOverview};

    fn test_path(name: &str) -> SpreadsheetPath {
        SpreadsheetPath::new(name).expect("path")
    }

    fn test_overview() -> SpreadsheetOverview {
        SpreadsheetOverview {
            path: test_path("Test.sheet"),
            rev: SpreadsheetRevision::new(5),
            sheets: vec![
                SheetOverview {
                    name: "Budget".to_owned(),
                    cells: 4,
                    used_range: Some(CellRange::parse_a1("A1:G5").unwrap()),
                    frozen: FrozenPanes {
                        rows: 1,
                        columns: 1,
                    },
                    column_widths: [(7, 50)].into_iter().collect(),
                    formats: 1,
                    format_rules: vec![FormatRule {
                        target: rain_core::FormatRange::Cells(
                            CellRange::parse_a1("A1:C1").unwrap(),
                        ),
                        format: CellFormat {
                            bold: Some(true),
                            ..CellFormat::default()
                        },
                    }],
                    conditional_formats: Vec::new(),
                    kept_values: 1,
                    kept_cells: vec![CellRef::parse_a1("E2").unwrap()],
                    charts: Vec::new(),
                },
                SheetOverview {
                    name: "Summary".to_owned(),
                    cells: 0,
                    used_range: None,
                    frozen: FrozenPanes::default(),
                    column_widths: Default::default(),
                    formats: 0,
                    format_rules: Vec::new(),
                    conditional_formats: Vec::new(),
                    kept_values: 0,
                    kept_cells: Vec::new(),
                    charts: Vec::new(),
                },
            ],
            problem: None,
            text: None,
        }
    }

    fn state_with_overview() -> SpreadsheetState {
        let mut state = SpreadsheetState::default();
        state.begin_open(test_path("Test.sheet"));
        let overview = test_overview();
        state.overview = Some(overview);
        state.rev = Some(SpreadsheetRevision::new(5));
        state.rebuild_col_offsets();
        state
    }

    fn sheet_cell(
        a1: &str,
        contents: CellValue,
        displayed: &str,
        value_type: CellValueType,
    ) -> SheetCell {
        SheetCell {
            cell: CellRef::parse_a1(a1).unwrap(),
            contents,
            displayed: displayed.to_owned(),
            value_type,
            error: None,
            error_origin: None,
            error_detail: None,
            live: true,
            calculated: true,
            spilled: false,
        }
    }

    fn block_request(state: &SpreadsheetState, block: BlockKey, id: u64) -> BlockRequest {
        BlockRequest {
            path: state.path.clone().unwrap(),
            sheet: state.active_sheet_name().unwrap().to_owned(),
            epoch: state.epoch,
            fetch_gen: state.fetch_gen,
            request_id: id,
            started_rev: state.rev.unwrap().0,
            block,
            from: None,
            range: block.cell_range(),
        }
    }

    #[test]
    fn stale_or_moved_block_replies_are_dropped() {
        let mut state = state_with_overview();
        let block = BlockKey { row: 0, col: 0 };
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((1, state.fetch_gen)),
                ..BlockInfo::default()
            },
        );
        let request = block_request(&state, block, 1);
        let reply = SpreadsheetCells {
            path: request.path.clone(),
            sheet: "Budget".to_owned(),
            range: request.range,
            cells: vec![sheet_cell(
                "A1",
                CellValue::Text("Rent".into()),
                "Rent",
                CellValueType::Text,
            )],
            next: None,
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_block(&request, Ok(reply.clone())));
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));

        // An event keeps cells visible; an in-flight reply at or newer than
        // what is shown is still applied, and the block stays marked for refresh.
        let old_gen = state.fetch_gen;
        state.apply_updated_event(SpreadsheetRevision::new(6), &[], None);
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
        assert!(state.blocks[&block].needs_refresh);
        state.blocks.get_mut(&block).unwrap().in_flight = Some((2, old_gen));
        let newer = BlockRequest {
            request_id: 2,
            fetch_gen: old_gen,
            started_rev: 5,
            ..request.clone()
        };
        assert!(state.apply_block(&newer, Ok(reply.clone())));
        assert!(state.blocks[&block].needs_refresh);
        // A reply older than what is already shown is dropped.
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: true,
                needs_refresh: true,
                next_from: None,
                in_flight: Some((4, state.fetch_gen)),
                shown_rev: 6,
                required_gen: state.fetch_gen,
                ..BlockInfo::default()
            },
        );
        let older = BlockRequest {
            request_id: 4,
            started_rev: 4,
            ..request.clone()
        };
        assert!(!state.apply_block(&older, Ok(reply.clone())));

        // Switching Sheet invalidates replies addressed to the old Sheet.
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((2, state.fetch_gen)),
                ..BlockInfo::default()
            },
        );
        let before_switch = block_request(&state, block, 2);
        state.set_active_sheet(1);
        assert!(!state.apply_block(&before_switch, Ok(reply.clone())));

        // Wrong path is also dropped.
        let mut wrong = state_with_overview();
        let req = block_request(&wrong, block, 3);
        wrong.path = Some(test_path("Other.sheet"));
        assert!(!wrong.apply_block(&req, Ok(reply)));
    }

    #[test]
    fn loaded_blocks_are_bounded_and_refetch_keeps_cells_visible() {
        let mut state = state_with_overview();
        let first = BlockKey { row: 0, col: 0 };
        state.blocks.insert(
            first,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((1, state.fetch_gen)),
                ..BlockInfo::default()
            },
        );
        let request = block_request(&state, first, 1);
        let reply = SpreadsheetCells {
            path: request.path.clone(),
            sheet: "Budget".to_owned(),
            range: request.range,
            cells: vec![sheet_cell(
                "A1",
                CellValue::Text("Rent".into()),
                "Rent",
                CellValueType::Text,
            )],
            next: None,
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_block(&request, Ok(reply.clone())));
        state.apply_updated_event(
            SpreadsheetRevision::new(6),
            &[ChangedRange {
                sheet: "Budget".to_owned(),
                range: CellRange::parse_a1("A1").unwrap(),
            }],
            None,
        );
        // Old cell stays shown while the block waits for its refreshed reply.
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
        assert!(state.blocks[&first].needs_refresh);

        // Applying many loaded blocks evicts the oldest ones.
        for index in 0..MAX_LOADED_BLOCKS + 4 {
            let block = BlockKey {
                row: 10 + index,
                col: 0,
            };
            let id = 100 + index as u64;
            state.blocks.insert(
                block,
                BlockInfo {
                    loaded: false,
                    needs_refresh: false,
                    next_from: None,
                    in_flight: Some((id, state.fetch_gen)),
                    ..BlockInfo::default()
                },
            );
            let req = block_request(&state, block, id);
            let cell_ref = block.cell_range().start;
            let reply = SpreadsheetCells {
                path: req.path.clone(),
                sheet: "Budget".to_owned(),
                range: req.range,
                cells: vec![SheetCell {
                    cell: cell_ref,
                    contents: CellValue::Number(1.0),
                    displayed: "1".to_owned(),
                    value_type: CellValueType::Number,
                    error: None,
                    error_origin: None,
                    error_detail: None,
                    live: true,
                    calculated: true,
                    spilled: false,
                }],
                next: None,
                problem: None,
                text: None,
                calculation_problem: None,
            };
            assert!(state.apply_block(&req, Ok(reply)));
        }
        assert!(state.loaded_block_count() <= MAX_LOADED_BLOCKS);
    }

    #[test]
    fn cell_marks_text_quotes_and_selection_bounds() {
        let mut state = state_with_overview();
        state.cells.insert(
            CellRef::parse_a1("E2").unwrap(),
            SheetCell {
                cell: CellRef::parse_a1("E2").unwrap(),
                contents: CellValue::Formula("=WEBSERVICE(\"x\")".into()),
                displayed: "42".into(),
                value_type: CellValueType::Number,
                error: None,
                error_origin: None,
                error_detail: None,
                live: false,
                calculated: false,
                spilled: false,
            },
        );
        state.cells.insert(
            CellRef::parse_a1("F2").unwrap(),
            SheetCell {
                cell: CellRef::parse_a1("F2").unwrap(),
                contents: CellValue::Formula("=1/0".into()),
                displayed: "#DIV/0!".into(),
                value_type: CellValueType::Error,
                error: Some("#DIV/0!".into()),
                error_origin: None,
                error_detail: None,
                live: true,
                calculated: true,
                spilled: false,
            },
        );
        state.cells.insert(
            CellRef::parse_a1("B4").unwrap(),
            SheetCell {
                cell: CellRef::parse_a1("B4").unwrap(),
                contents: CellValue::Formula("=SUM(B2:B3)".into()),
                displayed: String::new(),
                value_type: CellValueType::Empty,
                error: None,
                error_origin: None,
                error_detail: None,
                live: false,
                calculated: false,
                spilled: false,
            },
        );
        let palette = ThemePalette::atelier_light();
        let kept = state.grid_cell(1, 4, &palette);
        assert_eq!(kept.style.mark, Some(GridMark::Kept));
        assert_eq!(kept.text, "42");
        let error = state.grid_cell(1, 5, &palette);
        assert_eq!(error.style.mark, Some(GridMark::Error));
        let pending = state.grid_cell(3, 1, &palette);
        assert_eq!(pending.style.mark, Some(GridMark::NotCalculated));
        assert_eq!(pending.text, "=SUM(B2:B3)");
        let missing = state.grid_cell(7, 7, &palette);
        assert!(missing.text.is_empty());
        assert_eq!(missing.style.mark, None);

        assert_eq!(typed_cell_text(&CellValue::Text("0123".into())), "0123");
        assert_eq!(typed_cell_text(&CellValue::Text("Rent".into())), "Rent");
        assert_eq!(
            typed_cell_text(&CellValue::Formula("=SUM(A1:A2)".into())),
            "=SUM(A1:A2)"
        );
        assert!(numeric_too_wide("123456789", 40.0, false));
        assert!(!numeric_too_wide("12", 96.0, false));
        assert!(error_explanation("#DIV/0!").contains("divides by zero"));

        let column = GridSelection {
            anchor: GridCellPos::new(0, 2),
            focus: GridCellPos::new(0, 2),
            kind: GridSelectionKind::Columns,
        };
        assert_eq!(
            column.bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE),
            (0, MAX_ROWS_USIZE - 1, 2, 2)
        );
        assert!(column.contains(MAX_ROWS_USIZE - 1, 2, MAX_ROWS_USIZE, MAX_COLS_USIZE));
        assert!(!column.contains(0, 3, MAX_ROWS_USIZE, MAX_COLS_USIZE));
    }
    #[test]
    fn block_read_failure_keeps_cells_notice_and_retries_with_backoff() {
        let mut state = state_with_overview();
        state.grid.set_viewport_for_test(1000.0, 600.0);
        state.grid.set_scroll_for_test(0.0, 0.0);
        let block = BlockKey { row: 0, col: 0 };
        state.cells.insert(
            CellRef::parse_a1("A1").unwrap(),
            sheet_cell(
                "A1",
                CellValue::Text("Shown".into()),
                "Shown",
                CellValueType::Text,
            ),
        );
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: true,
                needs_refresh: true,
                next_from: None,
                in_flight: Some((7, state.fetch_gen)),
                shown_rev: 5,
                required_gen: state.fetch_gen,
                ..BlockInfo::default()
            },
        );
        let request = BlockRequest {
            request_id: 7,
            started_rev: 5,
            ..block_request(&state, block, 7)
        };
        assert!(state.apply_block(&request, Err(ClientError::BadRequest("offline".into()))));
        assert_eq!(
            state
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .map(|cell| cell.displayed.as_str()),
            Some("Shown"),
            "failed refresh must keep shown cells"
        );
        assert!(
            state
                .load_notice()
                .is_some_and(|notice| notice.contains("could not be loaded"))
        );
        let info = &state.blocks[&block];
        assert_eq!(info.failed_attempts, 1);
        assert_eq!(info.retry_delay, BLOCK_RETRY_BASE);
        let first_delay = info.retry_delay;
        let (requests, _) = state.plan_fetches();
        assert!(requests.is_empty(), "retry must wait before retrying");

        state.blocks.get_mut(&block).unwrap().retry_at =
            Some(Instant::now() - Duration::from_secs(1));
        let (requests, _) = state.plan_fetches();
        assert_eq!(requests.len(), 1);
        let retry_request = requests[0].clone();
        assert!(state.apply_block(
            &retry_request,
            Err(ClientError::BadRequest("offline".into()))
        ));
        assert_eq!(
            state.blocks[&block].retry_delay,
            (first_delay * 2).min(BLOCK_RETRY_MAX)
        );

        state.blocks.get_mut(&block).unwrap().retry_at =
            Some(Instant::now() - Duration::from_secs(1));
        let (requests, _) = state.plan_fetches();
        let retry_request = requests[0].clone();
        let reply = SpreadsheetCells {
            path: retry_request.path.clone(),
            sheet: "Budget".to_owned(),
            range: retry_request.range,
            cells: vec![sheet_cell(
                "A1",
                CellValue::Text("Fresh".into()),
                "Fresh",
                CellValueType::Text,
            )],
            next: None,
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_block(&retry_request, Ok(reply)));
        assert_eq!(
            state.cells[&CellRef::parse_a1("A1").unwrap()].displayed,
            "Fresh"
        );
        assert!(state.load_notice().is_none());
        assert_eq!(state.blocks[&block].failed_attempts, 0);
    }

    #[test]
    fn failed_stats_show_nothing_and_retry_later() {
        let mut state = state_with_overview();
        state.selection = GridSelection::single(1, 1);
        let range = state.selection_range().unwrap();
        let request = state.current_stats_request(range).unwrap();
        state.stats = Some(SpreadsheetStats {
            path: request.path.clone(),
            sheet: "Budget".to_owned(),
            range,
            sum: 999.0,
            average: Some(999.0),
            count: 9,
            numeric_count: 9,
            problem: None,
            text: None,
            calculation_problem: None,
        });
        state.stats_inflight = Some(request.clone());
        assert!(state.apply_stats(&request, Err(ClientError::BadRequest("offline".into()))));
        assert!(state.stats.is_none(), "failed stats must not show old sum");
        assert!(state.stats_failed);
        assert!(
            state
                .load_notice()
                .is_some_and(|notice| notice.contains("statistics"))
        );
        assert_eq!(state.stats_retry_delay, STATS_RETRY_BASE);
        assert!(state.stats_retry_at.is_some());
    }

    #[test]
    fn failed_overview_refresh_keeps_shown_sheet_and_retries() {
        let mut state = SpreadsheetState::default();
        let path = test_path("Test.sheet");
        let epoch = state.begin_open(path.clone());
        assert!(state.apply_overview(path.clone(), epoch, Ok(test_overview())));
        state.cells.insert(
            CellRef::parse_a1("A1").unwrap(),
            sheet_cell(
                "A1",
                CellValue::Text("Shown".into()),
                "Shown",
                CellValueType::Text,
            ),
        );
        assert!(state.apply_overview(
            path.clone(),
            epoch,
            Err(ClientError::BadRequest("offline".into()))
        ));
        assert!(state.overview.is_some());
        assert!(state.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
        assert!(state.overview_refresh_failed);
        assert_eq!(state.overview_retry_delay, OVERVIEW_RETRY_BASE);
        assert!(
            state
                .load_notice()
                .is_some_and(|notice| notice.contains("Could not refresh"))
        );
        let first = state.overview_retry_delay;
        assert!(state.apply_overview(
            path.clone(),
            epoch,
            Err(ClientError::BadRequest("offline".into()))
        ));
        assert_eq!(
            state.overview_retry_delay,
            (first * 2).min(OVERVIEW_RETRY_MAX)
        );
        assert!(state.apply_overview(path, epoch, Ok(test_overview())));
        assert!(!state.overview_refresh_failed);
        assert!(state.load_notice().is_none());
    }

    #[test]
    fn extreme_frozen_panes_and_narrow_columns_stay_bounded() {
        let mut overview = test_overview();
        overview.sheets[0].frozen = FrozenPanes {
            rows: 100_000,
            columns: 16_000,
        };
        overview.sheets[0].column_widths = (1..=512).map(|col| (col, 1)).collect();
        let mut state = SpreadsheetState::default();
        let path = test_path("Test.sheet");
        let epoch = state.begin_open(path.clone());
        assert!(state.apply_overview(path, epoch, Ok(overview)));
        state.grid.set_viewport_for_test(1000.0, 700.0);
        state.grid.set_scroll_for_test(0.0, 0.0);
        let frozen = state.frozen();
        assert!(frozen.rows <= 25, "frozen rows {}", frozen.rows);
        assert!(frozen.columns <= 40, "frozen cols {}", frozen.columns);
        let visible = state.visible_blocks();
        assert!(!visible.is_empty());
        assert!(
            visible.len() <= MAX_LOADED_BLOCKS,
            "visible blocks {} > cache {}",
            visible.len(),
            MAX_LOADED_BLOCKS
        );
        for (index, block) in visible.iter().copied().enumerate() {
            let id = 500 + index as u64;
            state.blocks.insert(
                block,
                BlockInfo {
                    loaded: false,
                    needs_refresh: false,
                    next_from: None,
                    in_flight: Some((id, state.fetch_gen)),
                    ..BlockInfo::default()
                },
            );
            let request = BlockRequest {
                request_id: id,
                ..block_request(&state, block, id)
            };
            let cell_ref = block.cell_range().start;
            let reply = SpreadsheetCells {
                path: request.path.clone(),
                sheet: "Budget".to_owned(),
                range: request.range,
                cells: vec![SheetCell {
                    cell: cell_ref,
                    contents: CellValue::Number(1.0),
                    displayed: "1".to_owned(),
                    value_type: CellValueType::Number,
                    error: None,
                    error_origin: None,
                    error_detail: None,
                    live: true,
                    calculated: true,
                    spilled: false,
                }],
                next: None,
                problem: None,
                text: None,
                calculation_problem: None,
            };
            assert!(state.apply_block(&request, Ok(reply)));
        }
        assert!(state.loaded_block_count() <= MAX_LOADED_BLOCKS);
        let (requests, _) = state.plan_fetches();
        assert!(
            requests.is_empty(),
            "loaded visible blocks must not evict and refetch: {}",
            requests.len()
        );
    }

    #[test]
    fn cmd_arrow_waits_for_server_when_loaded_blocks_cannot_be_certain() {
        let mut state = state_with_overview();
        state.grid.set_viewport_for_test(1000.0, 600.0);
        state.grid.set_scroll_for_test(0.0, 0.0);
        let block = BlockKey { row: 0, col: 0 };
        let mut cells = Vec::new();
        for row in 1..=BLOCK_ROWS as u32 {
            cells.push(sheet_cell(
                &format!("A{row}"),
                CellValue::Number(f64::from(row)),
                &row.to_string(),
                CellValueType::Number,
            ));
        }
        cells.push(sheet_cell(
            "D1",
            CellValue::Number(9.0),
            "9",
            CellValueType::Number,
        ));
        state.blocks.insert(
            block,
            BlockInfo {
                loaded: false,
                needs_refresh: false,
                next_from: None,
                in_flight: Some((10, state.fetch_gen)),
                ..BlockInfo::default()
            },
        );
        let request = block_request(&state, block, 10);
        let reply = SpreadsheetCells {
            path: request.path.clone(),
            sheet: "Budget".to_owned(),
            range: request.range,
            cells,
            next: None,
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_block(&request, Ok(reply)));
        assert_eq!(
            state.loaded_edge_target(GridCellPos::new(0, 0), GridDirection::Down),
            None,
            "filled column must ask the server past loaded blocks"
        );
        assert_eq!(
            state.loaded_edge_target(GridCellPos::new(0, 5), GridDirection::Down),
            None,
            "empty column must ask because later blocks are unloaded"
        );
        assert_eq!(
            state.loaded_edge_target(GridCellPos::new(0, 0), GridDirection::Right),
            Some(GridCellPos::new(0, 3)),
            "a next filled cell inside loaded blocks is certain"
        );
    }
    #[test]
    fn edge_reply_is_ignored_when_selection_moved() {
        let mut state = state_with_overview();
        let request = EdgeRequest {
            id: 1,
            path: test_path("Test.sheet"),
            sheet: "Budget".to_owned(),
            epoch: state.epoch,
            selection: GridSelection::single(1, 1),
            from: GridCellPos::new(1, 1),
            direction: GridDirection::Down,
            extend: false,
        };
        state.selection = GridSelection::single(2, 2);
        state.pending_edge = Some(request.clone());
        let edge = SpreadsheetEdge {
            path: test_path("Test.sheet"),
            sheet: "Budget".to_owned(),
            from: CellRef::parse_a1("B2").unwrap(),
            direction: EdgeDirection::Down,
            target: CellRef::parse_a1("B9000").unwrap(),
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(!state.apply_edge(&request, Ok(edge.clone())));
        assert_eq!(state.selection, GridSelection::single(2, 2));

        state.selection = GridSelection::single(1, 1);
        state.pending_edge = Some(request.clone());
        assert!(state.apply_edge(&request, Ok(edge)));
        assert_eq!(state.selection, GridSelection::single(8999, 1));
        assert!(state.reveal_pending);

        let mut state = state_with_overview();
        state.selection = GridSelection::single(1, 1);
        let extend_request = EdgeRequest {
            id: 2,
            selection: GridSelection::single(1, 1),
            extend: true,
            ..request
        };
        state.pending_edge = Some(extend_request.clone());
        let edge = SpreadsheetEdge {
            path: test_path("Test.sheet"),
            sheet: "Budget".to_owned(),
            from: CellRef::parse_a1("B2").unwrap(),
            direction: EdgeDirection::Down,
            target: CellRef::parse_a1("B9000").unwrap(),
            problem: None,
            text: None,
            calculation_problem: None,
        };
        assert!(state.apply_edge(&extend_request, Ok(edge)));
        assert_eq!(
            state.selection,
            GridSelection::cells(GridCellPos::new(1, 1), GridCellPos::new(8999, 1))
        );
    }

    #[test]
    fn rapid_events_coalesce_overview_refreshes() {
        let mut state = state_with_overview();
        for index in 0..50u32 {
            state.apply_updated_event(
                SpreadsheetRevision::new(u64::from(6 + index)),
                &[ChangedRange {
                    sheet: "Budget".to_owned(),
                    range: CellRange::parse_a1("B2").unwrap(),
                }],
                None,
            );
        }
        assert!(state.overview_dirty);
        assert!(
            state.plan_overview().is_none(),
            "debounced overview must not fire during edits"
        );
        state.overview_refresh_at = Some(Instant::now() - Duration::from_secs(1));
        let first = state.plan_overview();
        assert!(first.is_some());
        assert!(
            state.plan_overview().is_none(),
            "only one overview refresh in flight at a time"
        );
    }

    #[test]
    fn every_formula_error_code_and_kept_values_have_plain_explanations() {
        for required in [
            "#SPILL!", "#CIRC!", "#N/IMPL", "#ERROR!", "#REF!", "#DIV/0!", "#NAME?", "#VALUE!",
            "#NUM!", "#N/A", "#NULL!", "#CALC!",
        ] {
            assert!(
                rain_core::FORMULA_ERROR_CODES.contains(&required),
                "missing {required}"
            );
        }
        let fallback = error_explanation("#UNKNOWN!");
        assert!(!fallback.is_empty());
        for code in rain_core::FORMULA_ERROR_CODES {
            let text = error_explanation(code);
            assert!(
                text.chars().next().is_some_and(char::is_uppercase),
                "{code}: {text}"
            );
            assert!(text.ends_with('.'), "{code}: {text}");
            assert!(!text.starts_with('#'), "{code} repeats its code: {text}");
            assert!(!text.contains(code), "{code} repeats its code: {text}");
            assert_ne!(text, fallback, "generic fallback for {code}");
            let with_origin = formula_error_explanation(code, Some("Data!B2"));
            assert_eq!(
                with_origin,
                format!("{text} The error starts in Data!B2."),
                "{code}"
            );
        }
        assert_eq!(
            error_explanation("#DIV/0!"),
            "This formula divides by zero or by an empty cell. Check the divisor, or use IFERROR to show something else."
        );
        assert_ne!(
            error_explanation("#N/IMPL!"),
            error_explanation("#UNKNOWN!")
        );
        assert!(KEPT_VALUE_EXPLANATION.starts_with("Kept Value:"));
        assert!(KEPT_VALUE_EXPLANATION.ends_with('.'));
        assert!(KEPT_VALUE_EXPLANATION.contains("edit the cell"));
    }

    #[test]
    fn overview_refresh_preserves_pending_conditional_formats() {
        let mut state = state_with_overview();
        let path = test_path("Test.sheet");
        let epoch = state.epoch;
        let range = CellRange::parse_a1("B2:B5").unwrap();
        let rule1 = ConditionalFormatRule {
            range,
            op: CondFormatOp::Gt(100.0),
            tone: CondFormatTone::Green,
        };
        let rule2 = ConditionalFormatRule {
            range,
            op: CondFormatOp::Lt(0.0),
            tone: CondFormatTone::Red,
        };
        let rule3 = ConditionalFormatRule {
            range,
            op: CondFormatOp::NotEmpty,
            tone: CondFormatTone::Blue,
        };

        // Server overview from rev 5 only has rule1; rule2 is in flight and rule3 is queued.
        let mut server_overview = test_overview();
        server_overview.sheets[0].conditional_formats = vec![rule1.clone()];

        let op2 = rain_core::EditOp::SetConditionalFormats {
            sheet: "Budget".to_owned(),
            rules: vec![rule1.clone(), rule2.clone()],
        };
        let op3 = rain_core::EditOp::SetConditionalFormats {
            sheet: "Budget".to_owned(),
            rules: vec![rule1.clone(), rule2.clone(), rule3.clone()],
        };
        state.apply_optimistic_ops(std::slice::from_ref(&op2));
        state.edit.in_flight = Some(crate::spreadsheet_edit::InFlightEdit {
            entry: crate::spreadsheet_edit::PendingEdit {
                id: 1,
                path: path.clone(),
                purpose: crate::spreadsheet_edit::EditPurpose::User,
                cells: Vec::new(),
                ops: vec![op2.clone()],
                batch: None,
                base_rev: Some(SpreadsheetRevision::new(5)),
            },
            batch: rain_core::EditBatch {
                base_rev: SpreadsheetRevision::new(5),
                ops: vec![op2],
                allow_changed_results: false,
                origin: None,
            },
            sent_path: path.clone(),
        });

        assert!(state.apply_overview(path.clone(), epoch, Ok(server_overview.clone())));
        assert_eq!(state.conditional_formats(), &[rule1.clone(), rule2.clone()]);

        // A queued SetConditionalFormats op after the in-flight one is also preserved in order.
        state.apply_optimistic_ops(std::slice::from_ref(&op3));
        state
            .edit
            .queue
            .push_back(crate::spreadsheet_edit::QueueItem::Edit(
                crate::spreadsheet_edit::PendingEdit {
                    id: 2,
                    path: path.clone(),
                    purpose: crate::spreadsheet_edit::EditPurpose::User,
                    cells: Vec::new(),
                    ops: vec![op3],
                    batch: None,
                    base_rev: Some(SpreadsheetRevision::new(5)),
                },
            ));
        assert!(state.apply_overview(path, epoch, Ok(server_overview)));
        assert_eq!(state.conditional_formats(), &[rule1, rule2, rule3]);
    }
}
