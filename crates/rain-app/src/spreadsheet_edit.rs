//! Spreadsheet editing: the shared cell/formula editor, regional typed input, optimistic
//! edits, save ordering, conflicts and this window's undo history.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Instant;

use rain_client::ClientError;
use rain_core::{
    CellAssignment, CellAssignments, CellInput, CellRange, CellRef, CellValue, ChangedRange,
    EditBatch, EditOp, EditSpreadsheetResponse, MAX_COLUMNS, MAX_ROWS, SheetCellRef,
    SpreadsheetPath, SpreadsheetRevision, StructureChange, parse_typed_cell,
};
use rune::{Key, KeyEvent, KeyPlatform, Mods, TextEdit, Tx};

use crate::app::{ActiveView, AppMsg, RainApp};
use crate::reference_pick::{BracketCompletion, complete_formula_brackets};
use crate::spreadsheet::{
    HEADING_HEIGHT, HEADING_WIDTH, MAX_COLS_USIZE, MAX_ROWS_USIZE, ROW_HEIGHT, SHEET_GRID_KEY,
    SpreadsheetState,
};
use crate::ui::grid::GridSelection;

/// Element key for the shared cell editor overlay.
pub const SHEET_CELL_EDITOR_KEY: &str = "sheet-cell-editor";
/// Element key for the formula bar input sharing the cell editor text.
pub const SHEET_FORMULA_INPUT_KEY: &str = "sheet-formula-input";
const MAX_UNDO_ENTRIES: usize = 100;
/// Largest number of key presses kept while an edit waits for cell contents.
const MAX_KEPT_SHEET_INPUTS: usize = 256;

pub(crate) use crate::sheet_region::parse_edit_cell_text;
pub use crate::sheet_region::{
    DateOrder, DecimalMark, SheetRegion, display_cell_text, display_cell_text_for_format,
    normalize_cell_text,
};

/// Which editing gesture owns the focused cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditMode {
    /// A cell is selected; typing replaces it and grid navigation moves selection.
    #[default]
    Select,
    /// Typing on a selected cell replaced it; arrow keys save and move.
    Replace,
    /// Editing existing contents; arrow keys move the caret.
    Edit,
}

/// Where the shared text currently has focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditOrigin {
    #[default]
    Cell,
    FormulaBar,
}

/// Why an optimistic cell is marked in the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    Unsaved,
    Conflict,
}

/// One locally typed cell shown before the server replies.
#[derive(Clone, Debug)]
pub struct OptimisticCell {
    pub owner: u64,
    pub raw: String,
    pub typed: String,
    pub kind: OverlayKind,
}

/// One cell whose save was refused with 409, keeping the typed text beside the newer value.
#[derive(Clone, Debug)]
pub struct CellConflict {
    pub id: u64,
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub cell: CellRef,
    pub raw: String,
    pub typed: String,
    /// Revision whose newer value the conflict banner shows.
    pub base_rev: SpreadsheetRevision,
    /// True when the cell was deleted by a structural change.
    pub deleted: bool,
}

/// One locally queued cell edit.
#[derive(Clone, Debug)]
pub struct PendingCell {
    pub sheet: String,
    pub cell: CellRef,
    pub raw: String,
    pub typed: String,
}

/// What happens after the user confirms replacing a Kept Value.
#[derive(Clone, Debug)]
pub enum KeptAction {
    Replace { text: String },
    Edit,
    Clear { cells: Vec<PendingCell> },
}

/// What the person asked to do with a cell whose contents had not loaded yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingStart {
    Edit,
    Replace,
}

/// One input kept while the selected cell's contents load, replayed in order afterwards.
#[derive(Clone, Debug)]
pub enum KeptSheetInput {
    Key(KeyEvent),
    /// Text inserted through the editor field or an input method rather than a key event.
    Text(String),
    /// Sheet undo or redo pressed from a toolbar or menu while editing waits.
    History {
        redo: bool,
    },
}

/// A text paste whose clipboard read is still out while kept keys replay.
#[derive(Clone, Debug)]
pub struct KeptPasteWait {
    pub id: u64,
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub cell: CellRef,
    pub origin: EditOrigin,
    pub mode: EditMode,
}

/// An edit gesture waiting for the selected cell's contents before it starts.
#[derive(Clone, Debug)]
pub struct PendingLoadEdit {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub cell: CellRef,
    pub start: PendingStart,
    pub origin: EditOrigin,
    /// Text shown typed so far while waiting.
    pub text: String,
    /// Text that seeds the pending start itself (typing over a cell).
    pub start_text: String,
    pub since: Instant,
}

/// Warning shown before editing or clearing a Kept Value.
#[derive(Clone, Debug)]
pub struct KeptWarning {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub cell: CellRef,
    pub title: String,
    pub detail: String,
    pub action: KeptAction,
    /// Text typed while the cell was still loading, appended when editing starts.
    pub append_text: String,
    /// Revision the view showed when the edit or clear began.
    pub base_rev: Option<SpreadsheetRevision>,
}

/// What a queued batch is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditPurpose {
    User,
    Undo,
    Redo,
}

/// One edit batch waiting to be built and sent.
#[derive(Clone, Debug)]
pub struct PendingEdit {
    pub id: u64,
    pub path: SpreadsheetPath,
    pub purpose: EditPurpose,
    pub cells: Vec<PendingCell>,
    /// Non-cell operations (formatting, widths, freeze) queued in the same order as cell edits.
    pub ops: Vec<EditOp>,
    pub batch: Option<EditBatch>,
    /// Revision the person was viewing when this draft began, or the banner's newer revision.
    pub base_rev: Option<SpreadsheetRevision>,
}

/// Ordered work in the save queue.
#[derive(Clone, Debug)]
pub enum QueueItem {
    Edit(PendingEdit),
    HistoryRequest { path: SpreadsheetPath, redo: bool },
}

/// The request currently on the wire.
#[derive(Clone, Debug)]
pub struct InFlightEdit {
    pub entry: PendingEdit,
    pub batch: EditBatch,
    /// Path the request was actually sent to, before any rename meanwhile.
    pub sent_path: SpreadsheetPath,
}

/// Result of checking whether a conflict's server cell contents equal the typed text.
pub struct SheetConflictCheck {
    pub path: SpreadsheetPath,
    pub id: u64,
    pub entry: PendingEdit,
    pub sent_batch: EditBatch,
    pub current_rev: SpreadsheetRevision,
    pub cells: Vec<SheetCellRef>,
    pub fetched: Vec<(String, CellRef, Option<rain_core::SheetCell>)>,
    pub error: Option<ClientError>,
}

/// Per-Spreadsheet undo and redo batches from this window only.
#[derive(Clone, Debug, Default)]
pub struct SheetHistory {
    pub undo: Vec<EditBatch>,
    pub redo: Vec<EditBatch>,
}

/// Editing state for the active Spreadsheet screen plus queued saves and per-path history.
pub struct SheetEditState {
    pub buffer: TextEdit,
    pub formula_buffer: TextEdit,
    pub mode: EditMode,
    pub origin: EditOrigin,
    /// True while arrow keys pick references rather than move the caret.
    pub arrow_pick_mode: bool,
    pub edit_cell: Option<CellRef>,
    pub edit_sheet: Option<String>,
    pub original_raw: String,
    pub original_value: Option<CellValue>,
    /// Revision shown when the active draft began.
    pub edit_base_rev: Option<SpreadsheetRevision>,
    /// Spreadsheet owning the active draft, when one is being edited.
    pub draft_path: Option<SpreadsheetPath>,
    /// True when a structural change deleted the cell being edited.
    pub edit_deleted: bool,
    /// Random token identifying this window's edits to the server.
    pub window_origin: String,
    /// Latest revision learned for each path, used as the base for new edits.
    pub base_revs: HashMap<SpreadsheetPath, SpreadsheetRevision>,
    /// Latest revision whose changes were applied to pending entries.
    pub seen_revs: HashMap<SpreadsheetPath, SpreadsheetRevision>,
    /// Highest revision observed anywhere in the vault, to notice missed events.
    pub last_vault_rev: Option<SpreadsheetRevision>,
    /// True while the server's events reach this window.
    events_connected: bool,
    /// Paths whose every later revision is announced by an event.
    live_paths: HashSet<SpreadsheetPath>,
    /// Last revision whose structural moves were applied to pending cells.
    pub applied_structure_revs: HashMap<SpreadsheetPath, SpreadsheetRevision>,
    pub overlays: HashMap<SpreadsheetPath, HashMap<String, HashMap<CellRef, OptimisticCell>>>,
    pub conflicts: Vec<CellConflict>,
    pub kept_warning: Option<KeptWarning>,
    pub pending_load: Option<PendingLoadEdit>,
    /// Keys and text kept in order while the selected cell loads or a paste is read.
    pub kept_input: VecDeque<KeptSheetInput>,
    pub kept_paste_wait: Option<KeptPasteWait>,
    pub kept_paste_ready: Option<Option<String>>,
    pub kept_paste_next_id: u64,
    /// True while kept input is being applied through the normal handlers.
    pub replaying_kept: bool,
    /// Editor focus flag set by replay before the runtime focused that field.
    pub kept_marked_focus: Option<EditOrigin>,
    pub notice: Option<String>,
    pub failure: Option<String>,
    pub failed_path: Option<SpreadsheetPath>,
    pub queue: VecDeque<QueueItem>,
    pub in_flight: Option<InFlightEdit>,
    pub failed_edit: Option<PendingEdit>,
    /// Failed edits per Spreadsheet, kept until retried, discarded or superseded.
    pub failed_edits: HashMap<SpreadsheetPath, Vec<PendingEdit>>,
    /// Last failure message per Spreadsheet.
    pub failure_messages: HashMap<SpreadsheetPath, String>,
    /// Failed edits that only failed because their file had just been renamed.
    pub retry_failed_on_rename: HashSet<u64>,
    /// Set while the server cell values for a conflict are being checked.
    pub pending_conflict_check: Option<u64>,
    pub next_id: u64,
    pub histories: HashMap<SpreadsheetPath, SheetHistory>,
    pub pending_reveal: Option<(SpreadsheetPath, Vec<SheetCellRef>)>,
}

impl Default for SheetEditState {
    fn default() -> Self {
        Self {
            buffer: TextEdit::new(""),
            formula_buffer: TextEdit::new(""),
            mode: EditMode::Select,
            origin: EditOrigin::Cell,
            arrow_pick_mode: false,
            edit_cell: None,
            edit_sheet: None,
            original_raw: String::new(),
            original_value: None,
            edit_base_rev: None,
            draft_path: None,
            edit_deleted: false,
            window_origin: rain_core::new_edit_origin(),
            base_revs: HashMap::new(),
            seen_revs: HashMap::new(),
            last_vault_rev: None,
            events_connected: false,
            live_paths: HashSet::new(),
            applied_structure_revs: HashMap::new(),
            overlays: HashMap::new(),
            conflicts: Vec::new(),
            kept_warning: None,
            pending_load: None,
            kept_input: VecDeque::new(),
            kept_paste_wait: None,
            kept_paste_ready: None,
            kept_paste_next_id: 0,
            replaying_kept: false,
            kept_marked_focus: None,
            notice: None,
            failure: None,
            failed_path: None,
            queue: VecDeque::new(),
            in_flight: None,
            failed_edit: None,
            failed_edits: HashMap::new(),
            failure_messages: HashMap::new(),
            retry_failed_on_rename: HashSet::new(),
            pending_conflict_check: None,
            next_id: 0,
            histories: HashMap::new(),
            pending_reveal: None,
        }
    }
}

impl SheetEditState {
    /// True while a cell edit waits for contents or kept keys still replay.
    #[must_use]
    pub fn awaiting_sheet_input(&self) -> bool {
        self.pending_load.is_some()
            || !self.kept_input.is_empty()
            || self.kept_paste_wait.is_some()
            || self.replaying_kept
    }

    pub fn reset_editor(&mut self) {
        self.mode = EditMode::Select;
        self.pending_load = None;
        self.kept_input.clear();
        self.kept_paste_wait = None;
        self.kept_paste_ready = None;
        self.kept_marked_focus = None;
        self.origin = EditOrigin::Cell;
        self.arrow_pick_mode = false;
        self.buffer = TextEdit::new("");
        self.formula_buffer = TextEdit::new("");
        self.edit_cell = None;
        self.edit_sheet = None;
        self.original_raw.clear();
        self.original_value = None;
        self.edit_base_rev = None;
        self.draft_path = None;
        self.edit_deleted = false;
    }

    pub fn set_both_buffers(&mut self, text: &str, select_all: bool) {
        self.arrow_pick_mode = false;
        self.buffer.replace_text(text.to_owned());
        self.formula_buffer.replace_text(text.to_owned());
        if select_all {
            let len = text.len();
            self.buffer.set_selection(0, len);
            self.formula_buffer.set_selection(0, len);
        }
    }

    pub fn begin_open(&mut self, _path: &SpreadsheetPath) {
        self.reset_editor();
        self.notice = None;
    }

    pub fn next_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    #[must_use]
    pub fn overlay(
        &self,
        path: &SpreadsheetPath,
        sheet: &str,
        cell: CellRef,
    ) -> Option<&OptimisticCell> {
        self.overlays
            .get(path)
            .and_then(|sheets| sheets.get(sheet))
            .and_then(|cells| cells.get(&cell))
    }

    fn overlay_mut(
        &mut self,
        path: &SpreadsheetPath,
        sheet: &str,
        cell: CellRef,
    ) -> &mut OptimisticCell {
        self.overlays
            .entry(path.clone())
            .or_default()
            .entry(sheet.to_owned())
            .or_default()
            .entry(cell)
            .or_insert(OptimisticCell {
                owner: 0,
                raw: String::new(),
                typed: String::new(),
                kind: OverlayKind::Unsaved,
            })
    }

    pub(crate) fn remove_overlay_owned(
        &mut self,
        path: &SpreadsheetPath,
        sheet: &str,
        cell: CellRef,
        owner: u64,
    ) {
        if let Some(sheets) = self.overlays.get_mut(path)
            && let Some(cells) = sheets.get_mut(sheet)
        {
            if cells.get(&cell).is_some_and(|o| o.owner == owner) {
                cells.remove(&cell);
            }
            if cells.is_empty() {
                sheets.remove(sheet);
            }
        }
        if self.overlays.get(path).is_some_and(HashMap::is_empty) {
            self.overlays.remove(path);
        }
    }

    /// True while edits or history requests for `path` have not finished saving.
    #[must_use]
    pub fn has_queued_saves_for(&self, path: &SpreadsheetPath) -> bool {
        self.pending_conflict_check.is_some()
            || self
                .in_flight
                .as_ref()
                .is_some_and(|flight| &flight.entry.path == path)
            || self.queue.iter().any(|item| match item {
                QueueItem::Edit(entry) => &entry.path == path,
                QueueItem::HistoryRequest { path: queued, .. } => queued == path,
            })
    }

    #[must_use]
    pub fn has_pending_for(&self, path: &SpreadsheetPath) -> bool {
        if self.draft_path.as_ref() == Some(path)
            || self
                .kept_warning
                .as_ref()
                .is_some_and(|warning| &warning.path == path)
        {
            return true;
        }
        if self
            .in_flight
            .as_ref()
            .is_some_and(|i| &i.entry.path == path)
        {
            return true;
        }
        if self.failed_edit.as_ref().is_some_and(|e| &e.path == path)
            || self.failed_edits.contains_key(path)
        {
            return true;
        }
        self.queue.iter().any(|item| match item {
            QueueItem::Edit(entry) => &entry.path == path,
            QueueItem::HistoryRequest { path: p, .. } => p == path,
        })
    }

    pub fn rename_path(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        self.expect_missed_events(from);
        if let Some(history) = self.histories.remove(from) {
            self.histories.insert(to.clone(), history);
        }
        if let Some(rev) = self.base_revs.remove(from) {
            self.base_revs.insert(to.clone(), rev);
        }
        if let Some(rev) = self.seen_revs.remove(from) {
            self.seen_revs.insert(to.clone(), rev);
        }
        if let Some(rev) = self.applied_structure_revs.remove(from) {
            self.applied_structure_revs.insert(to.clone(), rev);
        }
        if let Some(overlays) = self.overlays.remove(from) {
            self.overlays.insert(to.clone(), overlays);
        }
        for conflict in &mut self.conflicts {
            if &conflict.path == from {
                conflict.path = to.clone();
            }
        }
        if let Some(warning) = &mut self.kept_warning
            && &warning.path == from
        {
            warning.path = to.clone();
        }
        for item in &mut self.queue {
            match item {
                QueueItem::Edit(entry) => {
                    if &entry.path == from {
                        entry.path = to.clone();
                    }
                }
                QueueItem::HistoryRequest { path, .. } => {
                    if &*path == from {
                        *path = to.clone();
                    }
                }
            }
        }
        if let Some(failed) = &mut self.failed_edit
            && &failed.path == from
        {
            failed.path = to.clone();
        }
        if let Some(entries) = self.failed_edits.remove(from) {
            let entries = entries
                .into_iter()
                .map(|mut entry| {
                    entry.path = to.clone();
                    entry
                })
                .collect();
            self.failed_edits.insert(to.clone(), entries);
        }
        if let Some(message) = self.failure_messages.remove(from) {
            self.failure_messages.insert(to.clone(), message);
        }
        if let Some(flight) = &mut self.in_flight
            && &flight.entry.path == from
        {
            flight.entry.path = to.clone();
        }
        if let Some(path) = &self.pending_reveal.as_ref().map(|(p, _)| p)
            && *path == from
            && let Some((_, cells)) = self.pending_reveal.take()
        {
            self.pending_reveal = Some((to.clone(), cells));
        }
        if self.failed_path.as_ref() == Some(from) {
            self.failed_path = Some(to.clone());
        }
    }

    /// Records a revision number observed anywhere in the vault and reports
    /// whether a revision between it and the last one seen may have been missed.
    pub(crate) fn note_vault_revision(&mut self, rev: SpreadsheetRevision) -> bool {
        let gap = self.last_vault_rev.is_some_and(|last| {
            let delta = rev.value().saturating_sub(last.value());
            rev > last && delta > 1 && delta < 1_000_000
        });
        if self
            .last_vault_rev
            .is_none_or(|last| rev > last || rev.value().saturating_add(1_000_000) < last.value())
        {
            self.last_vault_rev = Some(rev);
        }
        gap
    }

    /// Records whether events arrive. After a break some may have been missed.
    pub(crate) fn set_events_connected(&mut self, connected: bool) {
        self.events_connected = connected;
        self.live_paths.clear();
    }

    /// Lets the next overview of `path` set its revision without waiting for an event.
    pub(crate) fn expect_missed_events(&mut self, path: &SpreadsheetPath) {
        self.live_paths.remove(path);
    }

    /// Notes the revision of a freshly read overview.
    ///
    /// An overview says that something changed but not what. While events arrive, a newer
    /// revision is left to its event: taking it over here would make the window ignore
    /// the rows that event moves, and base new edits on places that have shifted.
    pub fn observe_rev_idle(
        &mut self,
        path: &SpreadsheetPath,
        rev: SpreadsheetRevision,
        drafting: bool,
    ) {
        if self.live_paths.contains(path)
            && self.seen_revs.get(path).is_some_and(|seen| rev > *seen)
        {
            return;
        }
        if self.events_connected {
            self.live_paths.insert(path.clone());
        }
        if drafting || self.has_pending_for(path) {
            // A revision learned without its event (for example after a
            // reconnect) breaks the chain pending entries may advance along.
            if self.seen_revs.get(path).is_none_or(|seen| rev > *seen) {
                self.seen_revs.insert(path.clone(), rev);
            }
            if self.base_revs.get(path).is_none_or(|known| rev > *known) {
                self.base_revs.insert(path.clone(), rev);
            }
            return;
        }
        self.base_revs.insert(path.clone(), rev);
        if self.seen_revs.get(path).is_none_or(|seen| rev > *seen) {
            self.seen_revs.insert(path.clone(), rev);
        }
        let _ = self.note_vault_revision(rev);
    }

    fn restore_select_buffer(&mut self) {
        let raw = self.original_raw.clone();
        self.set_both_buffers(&raw, true);
        self.arrow_pick_mode = false;
    }

    fn sync_failure_compat(&mut self) {
        if let Some((path, entries)) = self.failed_edits.iter().next()
            && let Some(first) = entries.first()
        {
            self.failed_path = Some(path.clone());
            self.failure = Some(
                self.failure_messages
                    .get(path)
                    .cloned()
                    .unwrap_or_else(|| "Could not save.".to_owned()),
            );
            self.failed_edit = Some(first.clone());
        } else {
            self.failed_path = None;
            self.failure = None;
            self.failed_edit = None;
        }
    }

    pub fn add_failed_edit(&mut self, path: SpreadsheetPath, message: String, entry: PendingEdit) {
        self.failed_edits
            .entry(path.clone())
            .or_default()
            .push(entry);
        self.failure_messages.insert(path, message);
        self.sync_failure_compat();
    }

    pub fn failure_message_for(&self, path: &SpreadsheetPath) -> Option<String> {
        self.failure_messages.get(path).cloned().or_else(|| {
            (self.failed_path.as_ref() == Some(path))
                .then(|| self.failure.clone())
                .flatten()
        })
    }

    pub fn failed_count_for(&self, path: &SpreadsheetPath) -> usize {
        self.failed_edits.get(path).map_or(0, Vec::len)
    }

    pub fn has_failed_for(&self, path: &SpreadsheetPath) -> bool {
        self.failed_edits.contains_key(path) || self.failure_message_for(path).is_some()
    }

    pub fn supersede_failed_cell(&mut self, path: &SpreadsheetPath, sheet: &str, cell: CellRef) {
        let Some(entries) = self.failed_edits.get_mut(path) else {
            return;
        };
        for entry in entries.iter_mut() {
            entry
                .cells
                .retain(|pending| !(pending.sheet == sheet && pending.cell == cell));
        }
        entries.retain(|entry| !entry.cells.is_empty());
        if entries.is_empty() {
            self.failed_edits.remove(path);
            self.failure_messages.remove(path);
        }
        self.sync_failure_compat();
    }

    pub fn take_failed_edits_for(&mut self, path: &SpreadsheetPath) -> Vec<PendingEdit> {
        let entries = self.failed_edits.remove(path).unwrap_or_default();
        self.failure_messages.remove(path);
        self.sync_failure_compat();
        entries
    }

    pub fn take_all_failed_edits(&mut self) -> Vec<(SpreadsheetPath, Vec<PendingEdit>)> {
        let mut out = Vec::new();
        for (path, entries) in self.failed_edits.drain() {
            out.push((path, entries));
        }
        self.failure_messages.clear();
        self.sync_failure_compat();
        out
    }
}

/// Pixel rectangle for the absolutely positioned cell editor overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl SpreadsheetState {
    /// Rebinds the shared editor buffer to the selected cell when not editing.
    pub fn sync_edit_to_selection(&mut self) {
        if self.edit.mode != EditMode::Select {
            return;
        }
        let Some(path) = self.path.clone() else {
            self.edit.reset_editor();
            return;
        };
        let Some(sheet) = self.active_sheet_name().map(str::to_owned) else {
            self.edit.reset_editor();
            return;
        };
        let cell = CellRef::new(
            self.selection.anchor.row.saturating_add(1) as u32,
            self.selection.anchor.col.saturating_add(1) as u32,
        );
        let known = self.cell_contents_known(cell);
        if known {
            self.reset_loading_indicator();
        } else if self
            .loading_cell
            .as_ref()
            .is_none_or(|(loading, _)| *loading != cell)
        {
            self.loading_cell = Some((cell, Instant::now()));
            self.loading_indicator_shown = false;
        }
        let (raw, value) = if let Some(overlay) = self.edit.overlay(&path, &sheet, cell) {
            let value = parse_typed_cell(&overlay.typed);
            (overlay.raw.clone(), value)
        } else if !known {
            (String::new(), None)
        } else if let Some(cell_data) = self.cells.get(&cell) {
            let number_format = self.prepared_formats.resolve(cell).number_format.clone();
            (
                display_cell_text_for_format(
                    &cell_data.contents,
                    &self.sheet_region,
                    number_format.as_deref(),
                ),
                Some(cell_data.contents.clone()),
            )
        } else {
            (String::new(), None)
        };
        self.edit.set_both_buffers(&raw, true);
        self.edit.mode = EditMode::Select;
        self.edit.origin = EditOrigin::Cell;
        self.edit.edit_cell = Some(cell);
        self.edit.edit_sheet = Some(sheet);
        self.edit.original_value = value;
        self.edit.original_raw = raw;
        self.edit.edit_base_rev = None;
        self.edit.draft_path = None;
        self.edit.edit_deleted = false;
    }

    #[must_use]
    pub fn active_overlay(&self, cell: CellRef) -> Option<&OptimisticCell> {
        let path = self.path.as_ref()?;
        let sheet = self.active_sheet_name()?;
        self.edit.overlay(path, sheet, cell)
    }

    #[must_use]
    pub fn editor_rect(&self) -> Option<EditorRect> {
        if self.edit.mode == EditMode::Select && self.path.is_none() {
            return None;
        }
        if self.edit.mode != EditMode::Select {
            let editing_here = self.edit.edit_sheet.as_deref() == self.active_sheet_name();
            if !editing_here {
                return None;
            }
        }
        let cell = if self.edit.mode != EditMode::Select {
            self.edit
                .edit_cell
                .unwrap_or_else(|| self.selected_cell_ref())
        } else {
            self.selected_cell_ref()
        };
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
        let chars = self.edit.buffer.text.chars().count() as f32;
        let cell_width = self.column_width(col);
        let wanted = if self.edit.mode == EditMode::Select {
            cell_width
        } else {
            (chars * 8.0 + 24.0).max(cell_width)
        };
        let (vp_w, _) = self.grid.viewport_size();
        let max_width = (vp_w - x - 4.0).max(cell_width);
        Some(EditorRect {
            x,
            y,
            width: wanted.min(max_width),
            height: ROW_HEIGHT,
        })
    }

    #[must_use]
    pub fn editor_a11y_label(&self) -> String {
        let cell = self
            .edit
            .edit_cell
            .unwrap_or_else(|| self.selected_cell_ref());
        let address = cell.to_a1();
        let text = self.edit.buffer.text.clone();
        let shown = if text.is_empty() {
            if self.selected_cell_loading_indicator() {
                "loading".to_owned()
            } else {
                "empty".to_owned()
            }
        } else {
            text
        };
        format!("{address}, {shown}")
    }

    #[must_use]
    pub fn formula_a11y_label(&self) -> String {
        let cell = self
            .edit
            .edit_cell
            .unwrap_or_else(|| self.selected_cell_ref());
        let address = cell.to_a1();
        let text = if let Some(pending) = &self.edit.pending_load {
            if pending.text.is_empty() {
                if self.selected_cell_loading_indicator() {
                    "loading".to_owned()
                } else {
                    "empty".to_owned()
                }
            } else {
                pending.text.clone()
            }
        } else if self.edit.buffer.text.is_empty() {
            if self.selected_cell_loading_indicator() {
                "loading".to_owned()
            } else {
                "empty".to_owned()
            }
        } else {
            self.edit.buffer.text.clone()
        };
        format!("Formula bar, {address}: {text}")
    }

    #[must_use]
    pub fn active_conflicts(&self) -> Vec<&CellConflict> {
        let Some(path) = self.path.as_ref() else {
            return Vec::new();
        };
        self.edit
            .conflicts
            .iter()
            .filter(|c| &c.path == path)
            .collect()
    }

    #[must_use]
    pub fn conflict_newer_text(&self, conflict: &CellConflict) -> String {
        if conflict.deleted {
            return "cell deleted elsewhere".to_owned();
        }
        if self.active_sheet_name() != Some(conflict.sheet.as_str()) {
            return "another Sheet".to_owned();
        }
        if self.cell_contents_known(conflict.cell) {
            self.cells
                .get(&conflict.cell)
                .map(|cell| cell.displayed.clone())
                .unwrap_or_else(|| "empty".to_owned())
        } else {
            "still loading".to_owned()
        }
    }
}

impl RainApp {
    /// Whether Spreadsheet typing, saves, conflicts or warnings still need attention before closing.
    #[must_use]
    pub fn has_unsaved_sheet_edits(&self) -> bool {
        self.spreadsheet.edit.kept_warning.is_some()
            || self.spreadsheet.edit.mode != EditMode::Select
            || !self.spreadsheet.edit.overlays.is_empty()
            || !self.spreadsheet.edit.queue.is_empty()
            || self.spreadsheet.edit.in_flight.is_some()
            || self.spreadsheet.edit.failed_edit.is_some()
            || !self.spreadsheet.edit.failed_edits.is_empty()
            || !self.spreadsheet.edit.conflicts.is_empty()
            || self.spreadsheet.edit.pending_conflict_check.is_some()
    }

    /// Processes one committed revision for drafts, queued edits, failed
    /// edits and conflicts. Entries advance their base only when this revision
    /// is the strictly next one seen and did not change their cells.
    pub(crate) fn apply_sheet_revision(
        &mut self,
        path: &SpreadsheetPath,
        rev: SpreadsheetRevision,
        changed_ranges: &[ChangedRange],
        structure: Option<&StructureChange>,
    ) {
        let prev_seen = self.spreadsheet.edit.seen_revs.get(path).copied();
        if prev_seen.is_some_and(|seen| rev <= seen) {
            return;
        }
        let gap = self.note_vault_revision(rev);
        self.spreadsheet.edit.seen_revs.insert(path.clone(), rev);
        if self
            .spreadsheet
            .edit
            .base_revs
            .get(path)
            .is_none_or(|known| rev > *known)
        {
            self.spreadsheet.edit.base_revs.insert(path.clone(), rev);
        }
        if gap {
            for seen in self.spreadsheet.edit.seen_revs.values_mut() {
                if *seen < rev {
                    *seen = rev;
                }
            }
        }
        let allow_advance = !gap;
        if let Some(structure) = structure {
            self.apply_sheet_structure_change(path, rev, structure, prev_seen, allow_advance);
        } else {
            self.advance_pending_for_cell_revision(
                path,
                rev,
                prev_seen,
                allow_advance,
                changed_ranges,
            );
        }
    }

    /// Records a revision number observed anywhere in the vault and reports
    /// whether a revision between it and the last one seen may have been missed.
    pub(crate) fn note_vault_revision(&mut self, rev: SpreadsheetRevision) -> bool {
        self.spreadsheet.edit.note_vault_revision(rev)
    }

    fn advance_pending_for_cell_revision(
        &mut self,
        path: &SpreadsheetPath,
        rev: SpreadsheetRevision,
        prev_seen: Option<SpreadsheetRevision>,
        allow_advance: bool,
        changed_ranges: &[ChangedRange],
    ) {
        if !allow_advance {
            return;
        }
        let Some(prev_seen) = prev_seen else {
            return;
        };
        let entry_touched = |entry: &PendingEdit| -> bool {
            entry
                .cells
                .iter()
                .any(|cell| range_covers_cell(changed_ranges, &cell.sheet, cell.cell))
                || entry.ops.iter().any(|op| {
                    op.touched_cells().iter().any(|touched| {
                        range_covers_cell(changed_ranges, &touched.sheet, touched.cell)
                    })
                })
        };
        for item in &mut self.spreadsheet.edit.queue {
            if let QueueItem::Edit(entry) = item
                && &entry.path == path
                && entry.purpose == EditPurpose::User
                && entry.base_rev == Some(prev_seen)
                && !entry_touched(entry)
            {
                entry.base_rev = Some(rev);
                if let Some(batch) = entry.batch.as_mut() {
                    batch.base_rev = rev;
                }
            }
        }
        if let Some(entries) = self.spreadsheet.edit.failed_edits.get_mut(path) {
            for entry in entries {
                if entry.purpose == EditPurpose::User
                    && entry.base_rev == Some(prev_seen)
                    && !entry_touched(entry)
                {
                    entry.base_rev = Some(rev);
                }
            }
        }
        if self.spreadsheet.path.as_ref() == Some(path)
            && self.spreadsheet.edit.mode != EditMode::Select
            && !self.spreadsheet.edit.edit_deleted
            && self.spreadsheet.edit.edit_base_rev == Some(prev_seen)
        {
            let sheet = self
                .spreadsheet
                .edit
                .edit_sheet
                .clone()
                .or_else(|| self.spreadsheet.active_sheet_name().map(str::to_owned))
                .unwrap_or_default();
            let cell = self
                .spreadsheet
                .edit
                .edit_cell
                .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
            if !range_covers_cell(changed_ranges, &sheet, cell) {
                self.spreadsheet.edit.edit_base_rev = Some(rev);
            }
        }
    }

    /// Carries drafts, queued edits, failed edits and conflicts through a structure change.
    pub(crate) fn apply_sheet_structure_change(
        &mut self,
        path: &SpreadsheetPath,
        rev: SpreadsheetRevision,
        structure: &StructureChange,
        prev_seen: Option<SpreadsheetRevision>,
        allow_advance: bool,
    ) {
        if self
            .spreadsheet
            .edit
            .applied_structure_revs
            .get(path)
            .is_some_and(|last| *last >= rev)
        {
            return;
        }
        self.spreadsheet
            .edit
            .applied_structure_revs
            .insert(path.clone(), rev);
        if self.spreadsheet.path.as_ref() == Some(path)
            && let Some(pending) = self.spreadsheet.edit.pending_load.take()
        {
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
        self.map_pending_clipboard_through_structure(path, structure);
        self.apply_sheet_structure_to_chrome(path, structure);
        if structure.moves.is_empty() {
            // An edit outside Rain or a rescan: every cell counts as changed, so
            // pending entries keep their old base and the server refuses them.
            return;
        }
        let mut clear_pending_target = false;
        if let Some(pending) = self.pending_sheet_target.as_mut()
            && &pending.path == path
            && let Some(target_sheet) = pending.sheet.as_mut()
        {
            match crate::sheet_map::map_sheet(target_sheet, structure) {
                Some(mapped) => *target_sheet = mapped,
                None => clear_pending_target = true,
            }
        }
        if clear_pending_target {
            self.pending_sheet_target = None;
        }
        let map = |sheet: &str, cell: CellRef| map_cell_through_structure(sheet, cell, structure);
        let rewritten = &structure.rewritten_ranges;
        let cell_changed =
            |old_sheet: &str, old_cell: CellRef, new_sheet: &str, new_cell: CellRef| {
                range_covers_cell(rewritten, new_sheet, new_cell)
                    || range_covers_cell(rewritten, old_sheet, old_cell)
            };

        // Move overlays first so pending cells and their marks stay aligned.
        if let Some(old_sheets) = self.spreadsheet.edit.overlays.remove(path) {
            let mut new_sheets: HashMap<String, HashMap<CellRef, OptimisticCell>> = HashMap::new();
            for (sheet, cells) in old_sheets {
                for (cell, overlay) in cells {
                    if let StructureCellMap::Kept {
                        sheet: new_sheet,
                        cell: new_cell,
                    } = map(&sheet, cell)
                    {
                        new_sheets
                            .entry(new_sheet)
                            .or_default()
                            .insert(new_cell, overlay);
                    }
                }
            }
            if !new_sheets.is_empty() {
                self.spreadsheet
                    .edit
                    .overlays
                    .insert(path.clone(), new_sheets);
            }
        }

        let mut deleted_conflicts: Vec<(String, CellRef, String, String)> = Vec::new();
        let mut deleted_notices: Vec<String> = Vec::new();
        let mut refused_notices: Vec<String> = Vec::new();

        // Active draft text follows its cell or stays as unsaved text when deleted.
        if self.spreadsheet.path.as_ref() == Some(path)
            && self.spreadsheet.edit.mode != EditMode::Select
            && !self.spreadsheet.edit.edit_deleted
        {
            let old_sheet = self
                .spreadsheet
                .edit
                .edit_sheet
                .clone()
                .or_else(|| self.spreadsheet.active_sheet_name().map(str::to_owned))
                .unwrap_or_default();
            let old_cell = self
                .spreadsheet
                .edit
                .edit_cell
                .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
            match map(&old_sheet, old_cell) {
                StructureCellMap::Kept {
                    sheet: new_sheet,
                    cell: new_cell,
                } => {
                    let changed = cell_changed(&old_sheet, old_cell, &new_sheet, new_cell);
                    self.spreadsheet.edit.edit_sheet = Some(new_sheet);
                    self.spreadsheet.edit.edit_cell = Some(new_cell);
                    if allow_advance && !changed && self.spreadsheet.edit.edit_base_rev == prev_seen
                    {
                        self.spreadsheet.edit.edit_base_rev = Some(rev);
                    }
                    if new_cell != old_cell {
                        self.spreadsheet.set_selection(GridSelection::single(
                            new_cell.row.saturating_sub(1) as usize,
                            new_cell.column.saturating_sub(1) as usize,
                        ));
                    }
                }
                StructureCellMap::Deleted => {
                    self.spreadsheet.edit.edit_deleted = true;
                    self.spreadsheet.edit.notice = Some(format!(
                        "{}!{} was deleted elsewhere; your text is kept and not saved.",
                        old_sheet,
                        old_cell.to_a1()
                    ));
                }
            }
        }

        let old_queue = std::mem::take(&mut self.spreadsheet.edit.queue);
        for item in old_queue {
            match item {
                QueueItem::Edit(mut entry)
                    if &entry.path == path && entry.purpose == EditPurpose::User =>
                {
                    let mut kept_cells = Vec::new();
                    let mut changed = false;
                    for cell in entry.cells {
                        match map(&cell.sheet, cell.cell) {
                            StructureCellMap::Kept {
                                sheet: new_sheet,
                                cell: new_cell,
                            } => {
                                changed |=
                                    cell_changed(&cell.sheet, cell.cell, &new_sheet, new_cell);
                                kept_cells.push(PendingCell {
                                    sheet: new_sheet,
                                    cell: new_cell,
                                    raw: cell.raw,
                                    typed: cell.typed,
                                });
                            }
                            StructureCellMap::Deleted => {
                                deleted_notices.push(format!(
                                    "{}!{} was deleted elsewhere; your text is kept.",
                                    cell.sheet,
                                    cell.cell.to_a1()
                                ));
                                deleted_conflicts
                                    .push((cell.sheet, cell.cell, cell.raw, cell.typed));
                            }
                        }
                    }
                    entry.cells = kept_cells;
                    if !entry.ops.is_empty() {
                        let (mapped, refused) = map_pending_ops(&entry.ops, structure);
                        if !refused.is_empty() {
                            changed = true;
                            refused_notices.extend(refused);
                        }
                        entry.ops = mapped;
                    }
                    if let Some(batch) = entry.batch.as_mut()
                        && !batch.ops.is_empty()
                    {
                        let (mapped, refused) = map_pending_ops(&batch.ops, structure);
                        if !refused.is_empty() {
                            changed = true;
                            refused_notices.extend(refused);
                        }
                        batch.ops = mapped;
                    }
                    let has_ops = !entry.ops.is_empty()
                        || entry
                            .batch
                            .as_ref()
                            .is_some_and(|batch| !batch.ops.is_empty());
                    if !entry.cells.is_empty() || has_ops {
                        if allow_advance && !changed && entry.base_rev == prev_seen {
                            entry.base_rev = Some(rev);
                            if let Some(batch) = entry.batch.as_mut() {
                                batch.base_rev = rev;
                            }
                        }
                        self.spreadsheet
                            .edit
                            .queue
                            .push_back(QueueItem::Edit(entry));
                    }
                }
                other => self.spreadsheet.edit.queue.push_back(other),
            }
        }

        if let Some(entries) = self.spreadsheet.edit.failed_edits.remove(path) {
            let mut kept_entries = Vec::new();
            for mut entry in entries {
                if entry.purpose != EditPurpose::User {
                    self.spreadsheet.edit.notice = Some(
                        "An undo or redo could not be saved after a structure change; left alone."
                            .to_owned(),
                    );
                    continue;
                }
                let mut kept_cells = Vec::new();
                let mut changed = false;
                for cell in entry.cells {
                    match map(&cell.sheet, cell.cell) {
                        StructureCellMap::Kept {
                            sheet: new_sheet,
                            cell: new_cell,
                        } => {
                            changed |= cell_changed(&cell.sheet, cell.cell, &new_sheet, new_cell);
                            kept_cells.push(PendingCell {
                                sheet: new_sheet,
                                cell: new_cell,
                                raw: cell.raw,
                                typed: cell.typed,
                            });
                        }
                        StructureCellMap::Deleted => {
                            deleted_conflicts.push((cell.sheet, cell.cell, cell.raw, cell.typed));
                        }
                    }
                }
                entry.cells = kept_cells;
                if !entry.ops.is_empty() {
                    let (mapped, refused) = map_pending_ops(&entry.ops, structure);
                    if !refused.is_empty() {
                        changed = true;
                        refused_notices.extend(refused);
                    }
                    entry.ops = mapped;
                }
                if let Some(batch) = entry.batch.as_mut()
                    && !batch.ops.is_empty()
                {
                    let (mapped, refused) = map_pending_ops(&batch.ops, structure);
                    if !refused.is_empty() {
                        changed = true;
                        refused_notices.extend(refused);
                    }
                    batch.ops = mapped;
                }
                let has_ops = !entry.ops.is_empty()
                    || entry
                        .batch
                        .as_ref()
                        .is_some_and(|batch| !batch.ops.is_empty());
                if !entry.cells.is_empty() || has_ops {
                    if allow_advance && !changed && entry.base_rev == prev_seen {
                        entry.base_rev = Some(rev);
                    }
                    kept_entries.push(entry);
                }
            }
            if kept_entries.is_empty() {
                self.spreadsheet.edit.failure_messages.remove(path);
            } else {
                self.spreadsheet
                    .edit
                    .failed_edits
                    .insert(path.clone(), kept_entries);
            }
            self.spreadsheet.edit.sync_failure_compat();
        }

        // In-flight entry coordinates (the server request itself keeps its old addresses).
        if let Some(flight) = self.spreadsheet.edit.in_flight.as_mut()
            && &flight.entry.path == path
            && flight.entry.purpose == EditPurpose::User
        {
            let mut kept_cells = Vec::new();
            for cell in std::mem::take(&mut flight.entry.cells) {
                match map(&cell.sheet, cell.cell) {
                    StructureCellMap::Kept {
                        sheet: new_sheet,
                        cell: new_cell,
                    } => kept_cells.push(PendingCell {
                        sheet: new_sheet,
                        cell: new_cell,
                        raw: cell.raw,
                        typed: cell.typed,
                    }),
                    StructureCellMap::Deleted => {
                        deleted_conflicts.push((cell.sheet, cell.cell, cell.raw, cell.typed));
                    }
                }
            }
            flight.entry.cells = kept_cells;
        }

        // Conflicts follow surviving cells; deleted conflicts keep their typed text.
        for conflict in self
            .spreadsheet
            .edit
            .conflicts
            .iter_mut()
            .filter(|conflict| &conflict.path == path)
        {
            if conflict.deleted {
                continue;
            }
            match map(&conflict.sheet, conflict.cell) {
                StructureCellMap::Kept {
                    sheet: new_sheet,
                    cell: new_cell,
                } => {
                    conflict.sheet = new_sheet;
                    conflict.cell = new_cell;
                    conflict.base_rev = rev;
                }
                StructureCellMap::Deleted => {
                    conflict.deleted = true;
                }
            }
        }

        for (sheet, cell, raw, typed) in deleted_conflicts {
            let conflict_id = self.spreadsheet.edit.next_id();
            let notice = format!(
                "{sheet}!{} was deleted elsewhere; your text is kept.",
                cell.to_a1()
            );
            self.spreadsheet.edit.notice = Some(notice);
            self.spreadsheet.edit.conflicts.push(CellConflict {
                id: conflict_id,
                path: path.clone(),
                sheet,
                cell,
                raw,
                typed,
                base_rev: rev,
                deleted: true,
            });
        }
        if !deleted_notices.is_empty() && self.spreadsheet.edit.notice.is_none() {
            self.spreadsheet.edit.notice = Some(deleted_notices.join(" "));
        }
        if !refused_notices.is_empty() {
            refused_notices.sort();
            refused_notices.dedup();
            let joined = refused_notices.join(" ");
            self.spreadsheet.edit.notice = Some(match self.spreadsheet.edit.notice.take() {
                Some(existing) if !existing.contains(&joined) => format!("{existing} {joined}"),
                Some(existing) => existing,
                None => joined,
            });
        }
    }

    /// Names every Spreadsheet edit that still needs saving before close or quit.
    #[must_use]
    pub fn unsaved_sheet_items(&self) -> Vec<String> {
        let edit = &self.spreadsheet.edit;
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        if edit.mode != EditMode::Select
            && let Some(path) = self.spreadsheet.path.as_ref()
        {
            let cell = edit
                .edit_cell
                .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
            let sheet = edit
                .edit_sheet
                .clone()
                .or_else(|| self.spreadsheet.active_sheet_name().map(str::to_owned))
                .unwrap_or_default();
            push_unsaved_item(&mut items, &mut seen, path, &sheet, cell, "editing");
        }
        for item in &edit.queue {
            match item {
                QueueItem::Edit(entry) => {
                    for cell in &entry.cells {
                        let label = if entry.purpose == EditPurpose::User {
                            "waiting to save"
                        } else {
                            "undo or redo waiting"
                        };
                        push_unsaved_item(
                            &mut items,
                            &mut seen,
                            &entry.path,
                            &cell.sheet,
                            cell.cell,
                            label,
                        );
                    }
                }
                QueueItem::HistoryRequest { path, redo } => {
                    let label = if *redo {
                        "redo waiting"
                    } else {
                        "undo waiting"
                    };
                    if !items.iter().any(|item| item.starts_with(path.as_str())) {
                        items.push(format!("{} ({label})", path.as_str()));
                    }
                }
            }
        }
        if let Some(flight) = &edit.in_flight {
            for cell in &flight.entry.cells {
                let label = if flight.entry.purpose == EditPurpose::User {
                    "saving"
                } else {
                    "undo or redo saving"
                };
                push_unsaved_item(
                    &mut items,
                    &mut seen,
                    &flight.entry.path,
                    &cell.sheet,
                    cell.cell,
                    label,
                );
            }
        }
        if edit.pending_conflict_check.is_some() {
            items.push("Spreadsheet edit waiting for conflict check".to_owned());
        }
        for (path, entries) in &edit.failed_edits {
            for entry in entries {
                for cell in &entry.cells {
                    push_unsaved_item(
                        &mut items,
                        &mut seen,
                        path,
                        &cell.sheet,
                        cell.cell,
                        "could not save",
                    );
                }
            }
        }
        for conflict in &edit.conflicts {
            push_unsaved_item(
                &mut items,
                &mut seen,
                &conflict.path,
                &conflict.sheet,
                conflict.cell,
                "conflict",
            );
        }
        if let Some(warning) = &edit.kept_warning {
            push_unsaved_item(
                &mut items,
                &mut seen,
                &warning.path,
                &warning.sheet,
                warning.cell,
                "Kept Value warning",
            );
        }
        items
    }

    pub(crate) fn show_quit_confirm(
        &mut self,
        action: crate::ui::quit_modal::QuitConfirmAction,
        reason: Option<String>,
    ) {
        if self.quit_confirm.is_some() {
            return;
        }
        let mut items = self.unsaved_sheet_items();
        if let Some(doc) = self.doc.as_ref()
            && (doc.dirty || doc.save_in_flight || doc.conflict.is_some())
        {
            items.push(format!("{} (Page changes)", doc.path.as_str()));
        }
        self.quit_confirm = Some(crate::ui::quit_modal::QuitConfirmState {
            action,
            items,
            reason,
        });
    }

    /// Begins saving Spreadsheet edits and Page changes in the background before leaving.
    pub(crate) fn begin_leave(&mut self, intent: crate::app::LeaveIntent) {
        if self.pending_leave.is_some() || self.quit_confirm.is_some() {
            return;
        }
        if self.spreadsheet.edit.kept_warning.is_some()
            || !self.spreadsheet.edit.conflicts.is_empty()
            || !self.spreadsheet.edit.failed_edits.is_empty()
        {
            let reason = if self.spreadsheet.edit.kept_warning.is_some() {
                "Resolve the Kept Value warning first."
            } else if !self.spreadsheet.edit.conflicts.is_empty() {
                "Resolve the Spreadsheet conflict first."
            } else {
                "Some Spreadsheet edits could not be saved."
            };
            let action = match &intent {
                crate::app::LeaveIntent::Switch {
                    url,
                    token,
                    device_id,
                } => crate::ui::quit_modal::QuitConfirmAction::Switch {
                    url: url.clone(),
                    token: token.clone(),
                    device_id: device_id.clone(),
                },
                crate::app::LeaveIntent::Close => crate::ui::quit_modal::QuitConfirmAction::Close,
                crate::app::LeaveIntent::Quit => crate::ui::quit_modal::QuitConfirmAction::Quit,
            };
            self.show_quit_confirm(action, Some(reason.to_owned()));
            return;
        }
        self.pending_leave = Some(crate::app::PendingLeave {
            intent,
            started: std::time::Instant::now(),
            started_flush: false,
        });
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
            self.spreadsheet.sync_edit_to_selection();
        }
        if self.doc.as_ref().is_some_and(|doc| doc.dirty) {
            self.flush_save(false);
        }
        self.pump_sheet_edits();
    }

    fn handle_sheet_close_or_quit(
        &mut self,
        action: crate::ui::quit_modal::QuitConfirmAction,
    ) -> bool {
        if self.quit_discarding_sheets {
            return true;
        }
        if self.pending_leave.is_some() || self.quit_confirm.is_some() {
            return false;
        }
        if self.spreadsheet.edit.kept_warning.is_some()
            || !self.spreadsheet.edit.conflicts.is_empty()
            || !self.spreadsheet.edit.failed_edits.is_empty()
        {
            let reason = if self.spreadsheet.edit.kept_warning.is_some() {
                "Resolve the Kept Value warning first."
            } else if !self.spreadsheet.edit.conflicts.is_empty() {
                "Resolve the Spreadsheet conflict first."
            } else {
                "Some Spreadsheet edits could not be saved."
            };
            self.show_quit_confirm(action, Some(reason.to_owned()));
            return false;
        }
        let page_busy = self
            .doc
            .as_ref()
            .is_some_and(|doc| doc.dirty || doc.save_in_flight);
        if !self.has_unsaved_sheet_edits() && !page_busy && self.persistence.is_idle() {
            return true;
        }
        let intent = match action {
            crate::ui::quit_modal::QuitConfirmAction::Close => crate::app::LeaveIntent::Close,
            crate::ui::quit_modal::QuitConfirmAction::Quit => crate::app::LeaveIntent::Quit,
            crate::ui::quit_modal::QuitConfirmAction::Switch { .. } => {
                crate::app::LeaveIntent::Close
            }
        };
        self.begin_leave(intent);
        false
    }

    /// Runs close consent, asking once when Spreadsheet edits cannot be saved.
    pub fn handle_close_request(&mut self) -> bool {
        self.handle_sheet_close_or_quit(crate::ui::quit_modal::QuitConfirmAction::Close)
    }

    /// Runs quit consent, asking once when Spreadsheet edits cannot be saved.
    pub fn handle_quit_request(&mut self) -> bool {
        self.handle_sheet_close_or_quit(crate::ui::quit_modal::QuitConfirmAction::Quit)
    }

    pub fn cancel_quit_confirm(&mut self, tx: &mut Tx) {
        self.quit_confirm = None;
        tx.cancel_quit();
    }

    /// Cancels a deferred close, quit or server switch and keeps unsaved text.
    pub fn cancel_pending_leave(&mut self, tx: &mut Tx) {
        self.pending_leave = None;
        self.persistence_flush = None;
        tx.cancel_quit();
    }

    pub fn confirm_quit_without_saving(&mut self, _tx: &mut Tx) {
        let Some(modal) = self.quit_confirm.take() else {
            return;
        };
        match modal.action {
            crate::ui::quit_modal::QuitConfirmAction::Switch {
                url,
                token,
                device_id,
            } => {
                self.apply_remote_switch(url, token, device_id);
            }
            action => {
                self.quit_discarding_sheets = true;
                let intent = match action {
                    crate::ui::quit_modal::QuitConfirmAction::Close => {
                        crate::app::LeaveIntent::Close
                    }
                    crate::ui::quit_modal::QuitConfirmAction::Quit => crate::app::LeaveIntent::Quit,
                    crate::ui::quit_modal::QuitConfirmAction::Switch { .. } => unreachable!(),
                };
                self.pending_leave = Some(crate::app::PendingLeave {
                    intent,
                    started: std::time::Instant::now(),
                    started_flush: true,
                });
                self.persistence_flush = Some(self.persistence.flush_receiver());
            }
        }
    }

    /// Advances a deferred close, quit or server switch without blocking the UI thread.
    pub(crate) fn tick_pending_leave(&mut self, tx: &mut Tx) -> bool {
        let Some(pending) = self.pending_leave.clone() else {
            return false;
        };
        if !self.quit_discarding_sheets {
            let elapsed = pending.started.elapsed();
            let page_failure = self.doc.as_ref().and_then(|doc| {
                if doc.conflict.is_some() {
                    Some("The Page changed elsewhere.".to_owned())
                } else if doc.dirty && !doc.save_in_flight {
                    Some(
                        self.status_notice
                            .clone()
                            .filter(|notice| notice.starts_with("save failed:"))
                            .unwrap_or_else(|| "Could not save the Page.".to_owned()),
                    )
                } else {
                    None
                }
            });
            let sheet_failure = if self.spreadsheet.edit.kept_warning.is_some() {
                Some("Resolve the Kept Value warning first.".to_owned())
            } else if !self.spreadsheet.edit.conflicts.is_empty() {
                Some("Resolve the Spreadsheet conflict first.".to_owned())
            } else if !self.spreadsheet.edit.failed_edits.is_empty() {
                Some(
                    self.spreadsheet
                        .edit
                        .failure_messages
                        .values()
                        .next()
                        .cloned()
                        .unwrap_or_else(|| "Could not save Spreadsheet edits.".to_owned()),
                )
            } else {
                None
            };
            if let Some(reason) = page_failure.or(sheet_failure) {
                self.pending_leave = None;
                self.persistence_flush = None;
                let action = match &pending.intent {
                    crate::app::LeaveIntent::Switch {
                        url,
                        token,
                        device_id,
                    } => crate::ui::quit_modal::QuitConfirmAction::Switch {
                        url: url.clone(),
                        token: token.clone(),
                        device_id: device_id.clone(),
                    },
                    crate::app::LeaveIntent::Close => {
                        crate::ui::quit_modal::QuitConfirmAction::Close
                    }
                    crate::app::LeaveIntent::Quit => crate::ui::quit_modal::QuitConfirmAction::Quit,
                };
                self.show_quit_confirm(action, Some(reason));
                return true;
            }
            if elapsed >= std::time::Duration::from_secs(3) {
                self.pending_leave = None;
                self.persistence_flush = None;
                let action = match &pending.intent {
                    crate::app::LeaveIntent::Switch {
                        url,
                        token,
                        device_id,
                    } => crate::ui::quit_modal::QuitConfirmAction::Switch {
                        url: url.clone(),
                        token: token.clone(),
                        device_id: device_id.clone(),
                    },
                    crate::app::LeaveIntent::Close => {
                        crate::ui::quit_modal::QuitConfirmAction::Close
                    }
                    crate::app::LeaveIntent::Quit => crate::ui::quit_modal::QuitConfirmAction::Quit,
                };
                self.show_quit_confirm(action, Some("Saving took too long.".to_owned()));
                return true;
            }
            let page_idle = self
                .doc
                .as_ref()
                .is_none_or(|doc| !doc.dirty && !doc.save_in_flight);
            if self.has_unsaved_sheet_edits() || !page_idle {
                self.pump_sheet_edits();
                return false;
            }
        }
        if !pending.started_flush {
            self.persistence_flush = Some(self.persistence.flush_receiver());
            if let Some(current) = self.pending_leave.as_mut() {
                current.started_flush = true;
            }
            return true;
        }
        let flush_done = match self.persistence_flush.as_mut().map(|rx| rx.try_recv()) {
            Some(Ok(())) | Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => true,
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => false,
            None => true,
        };
        if !flush_done {
            return false;
        }
        self.persistence_flush = None;
        let Some(pending) = self.pending_leave.take() else {
            return true;
        };
        match pending.intent {
            crate::app::LeaveIntent::Switch {
                url,
                token,
                device_id,
            } => self.apply_remote_switch(url, token, device_id),
            crate::app::LeaveIntent::Close => tx.close_window(),
            crate::app::LeaveIntent::Quit => tx.quit(),
        }
        true
    }

    /// Starts saving any open draft and queued edits without blocking.
    pub fn flush_sheet_edits_async(&mut self) {
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
            self.spreadsheet.sync_edit_to_selection();
        }
        self.pump_sheet_edits();
    }
}

pub(crate) enum StructureCellMap {
    Kept { sheet: String, cell: CellRef },
    Deleted,
}

fn range_covers_cell(ranges: &[ChangedRange], sheet: &str, cell: CellRef) -> bool {
    ranges
        .iter()
        .any(|range| range.sheet == sheet && range.range.contains(cell))
}

fn map_pending_ops(ops: &[EditOp], structure: &StructureChange) -> (Vec<EditOp>, Vec<String>) {
    let mut mapped = Vec::new();
    let mut refused = Vec::new();
    for op in ops {
        match crate::sheet_actions::map_edit_op_through_structure(op, structure) {
            crate::sheet_actions::EditOpMap::Mapped(op) => mapped.push(op),
            crate::sheet_actions::EditOpMap::Refused(message) => refused.push(message),
        }
    }
    (mapped, refused)
}

pub(crate) fn map_cell_through_structure(
    sheet: &str,
    cell: CellRef,
    structure: &StructureChange,
) -> StructureCellMap {
    match crate::sheet_map::map_cell(sheet, cell, structure) {
        Some((sheet, cell)) => StructureCellMap::Kept { sheet, cell },
        None => StructureCellMap::Deleted,
    }
}

fn push_unsaved_item(
    items: &mut Vec<String>,
    seen: &mut HashSet<(String, String, CellRef)>,
    path: &SpreadsheetPath,
    sheet: &str,
    cell: CellRef,
    label: &str,
) {
    if seen.insert((path.as_str().to_owned(), sheet.to_owned(), cell)) {
        items.push(format!(
            "{} {}!{} ({label})",
            path.as_str(),
            sheet,
            cell.to_a1()
        ));
    }
}

fn diff_kept_text(old: &str, new: &str) -> Vec<KeptSheetInput> {
    if new == old {
        return Vec::new();
    }
    if let Some(added) = new.strip_prefix(old) {
        if added.is_empty() {
            return Vec::new();
        }
        return vec![KeptSheetInput::Text(added.to_owned())];
    }
    if let Some(removed) = old.strip_prefix(new) {
        return removed
            .chars()
            .map(|_| {
                KeptSheetInput::Key(KeyEvent {
                    key: Key::Backspace,
                    mods: Mods::default(),
                })
            })
            .collect();
    }
    let mut prefix = 0usize;
    for ((_, a), (_, b)) in old.char_indices().zip(new.char_indices()) {
        if a != b {
            break;
        }
        prefix += a.len_utf8();
    }
    let mut out = Vec::new();
    for _ in old[prefix..].chars() {
        out.push(KeptSheetInput::Key(KeyEvent {
            key: Key::Backspace,
            mods: Mods::default(),
        }));
    }
    if !new[prefix..].is_empty() {
        out.push(KeptSheetInput::Text(new[prefix..].to_owned()));
    }
    out
}

fn command_letter(ev: &KeyEvent) -> Option<char> {
    match &ev.key {
        Key::Command(c) => Some(c.to_ascii_lowercase()),
        Key::Text(t) if ev.mods.cmd && t.chars().count() == 1 => {
            t.chars().next().map(|c| c.to_ascii_lowercase())
        }
        _ => None,
    }
}

fn filter_conflicted_ops(ops: &[EditOp], conflicted: &HashSet<SheetCellRef>) -> Vec<EditOp> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            EditOp::SetCells { sheet, cells } => {
                let kept: Vec<CellAssignment> = cells
                    .0
                    .iter()
                    .filter(|a| {
                        !conflicted.contains(&SheetCellRef {
                            sheet: sheet.clone(),
                            cell: a.cell,
                        })
                    })
                    .cloned()
                    .collect();
                if !kept.is_empty() {
                    out.push(EditOp::SetCells {
                        sheet: sheet.clone(),
                        cells: CellAssignments(kept),
                    });
                }
            }
            EditOp::ClearCells { sheet, cells } => {
                let kept: Vec<rain_core::ClearCell> = cells
                    .0
                    .iter()
                    .filter(|t| {
                        !conflicted.contains(&SheetCellRef {
                            sheet: sheet.clone(),
                            cell: t.cell,
                        })
                    })
                    .cloned()
                    .collect();
                if !kept.is_empty() {
                    out.push(EditOp::ClearCells {
                        sheet: sheet.clone(),
                        cells: rain_core::ClearTargets(kept),
                    });
                }
            }
            EditOp::RestoreCells { restore } => {
                let mut filtered = (**restore).clone();
                for sheet in &mut filtered.sheets {
                    sheet.cells.retain(|entry| {
                        !conflicted.contains(&SheetCellRef {
                            sheet: sheet.sheet.clone(),
                            cell: entry.cell,
                        })
                    });
                }
                filtered
                    .sheets
                    .retain(|sheet| !sheet.cells.is_empty() || sheet.formats.is_some());
                if !filtered.sheets.is_empty() {
                    out.push(EditOp::RestoreCells {
                        restore: Box::new(filtered),
                    });
                }
            }
            other => out.push(other.clone()),
        }
    }
    out
}

fn build_user_batch(base_rev: SpreadsheetRevision, cells: &[PendingCell]) -> Option<EditBatch> {
    if cells.is_empty() {
        return None;
    }
    let mut by_sheet: BTreeMap<String, Vec<CellAssignment>> = BTreeMap::new();
    for cell in cells {
        by_sheet
            .entry(cell.sheet.clone())
            .or_default()
            .push(CellAssignment {
                cell: cell.cell,
                value: CellInput::Typed(cell.typed.clone()),
                kept: None,
            });
    }
    let ops = by_sheet
        .into_iter()
        .map(|(sheet, cells)| EditOp::SetCells {
            sheet,
            cells: CellAssignments(cells),
        })
        .collect();
    Some(EditBatch {
        base_rev,
        ops,
        allow_changed_results: false,
        origin: None,
    })
}

impl RainApp {
    #[must_use]
    pub fn sheet_can_edit(&self) -> bool {
        if self.spreadsheet.path.is_none() {
            return false;
        }
        if self.spreadsheet.damaged_problem.is_some() {
            return false;
        }
        if self.spreadsheet.missing_notice.is_some() {
            return false;
        }
        let Some(overview) = self.spreadsheet.overview.as_ref() else {
            return false;
        };
        if overview.problem.is_some() {
            return false;
        }
        self.spreadsheet.active_sheet_name().is_some()
    }

    fn sync_sheet_region(&mut self) {
        self.spreadsheet.sheet_region = self.sheet_region;
    }

    /// True while the window's own edits for `path` are still queued or in flight.
    pub(crate) fn sheet_has_pending_saves_for(&self, path: &SpreadsheetPath) -> bool {
        self.spreadsheet.edit.has_queued_saves_for(path)
    }

    /// Why an edit of `path` is not saved, if one failed or was refused.
    pub(crate) fn sheet_save_failure_for(&self, path: &SpreadsheetPath) -> Option<String> {
        if let Some(refusal) = self
            .spreadsheet
            .chrome
            .result_refusal
            .as_ref()
            .filter(|refusal| &refusal.path == path)
        {
            return Some(format!("a change was refused: {}", refusal.message));
        }
        if self
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .any(|conflict| &conflict.path == path)
        {
            return Some("a change conflicted with someone else's change".to_owned());
        }
        if let Some(message) = self.spreadsheet.edit.failure_messages.get(path) {
            return Some(message.clone());
        }
        if self
            .spreadsheet
            .edit
            .failed_edit
            .as_ref()
            .is_some_and(|entry| &entry.path == path)
        {
            return Some(
                self.spreadsheet
                    .edit
                    .failure
                    .clone()
                    .unwrap_or_else(|| "a change could not be saved".to_owned()),
            );
        }
        self.spreadsheet
            .edit
            .failed_edits
            .contains_key(path)
            .then(|| "a change could not be saved".to_owned())
    }

    /// Records the revision the person was viewing when this draft began.
    fn capture_sheet_edit_base(&mut self, path: &SpreadsheetPath) {
        if self.spreadsheet.edit.edit_base_rev.is_none() {
            self.spreadsheet.edit.edit_base_rev = self.sheet_base_rev(path);
        }
        self.spreadsheet.edit.draft_path = Some(path.clone());
    }

    fn restore_select_buffer(&mut self) {
        self.spreadsheet.edit.restore_select_buffer();
    }

    pub(crate) fn set_edit_notice(&mut self, text: impl Into<String>) {
        self.spreadsheet.edit.notice = Some(text.into());
    }

    /// Focuses the cell editor overlay (which also accepts IME and typing in Select mode).
    pub(crate) fn focus_sheet_editor(&self, tx: &mut Tx) {
        tx.focus_when_shown(SHEET_CELL_EDITOR_KEY, false);
    }

    fn start_pending_load(
        &mut self,
        path: SpreadsheetPath,
        sheet: String,
        cell: CellRef,
        start: PendingStart,
        origin: EditOrigin,
        start_text: String,
    ) {
        self.spreadsheet.edit.set_both_buffers(&start_text, false);
        let len = start_text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.pending_load = Some(PendingLoadEdit {
            path,
            sheet,
            cell,
            start,
            origin,
            text: start_text.clone(),
            start_text,
            since: Instant::now(),
        });
        self.spreadsheet.edit.arrow_pick_mode = false;
        self.spreadsheet.edit.notice = None;
    }

    fn update_pending_load_text(&mut self, text: String) {
        if let Some(pending) = self.spreadsheet.edit.pending_load.as_mut() {
            pending.text = text.clone();
        }
        self.spreadsheet.edit.set_both_buffers(&text, false);
        let len = text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
    }

    fn kept_input_cell(&self) -> CellRef {
        self.spreadsheet
            .edit
            .pending_load
            .as_ref()
            .map(|pending| pending.cell)
            .or_else(|| {
                self.spreadsheet
                    .edit
                    .kept_paste_wait
                    .as_ref()
                    .map(|wait| wait.cell)
            })
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref())
    }

    fn push_kept_sheet_input(&mut self, input: KeptSheetInput) -> bool {
        if self.spreadsheet.edit.kept_input.len() >= MAX_KEPT_SHEET_INPUTS {
            let cell = self.kept_input_cell();
            self.set_edit_notice(format!(
                "Too many keys were pressed while {} was loading; only the first {} were kept.",
                cell.to_a1(),
                MAX_KEPT_SHEET_INPUTS
            ));
            return false;
        }
        self.spreadsheet.edit.kept_input.push_back(input);
        true
    }

    fn kept_input_is_text(input: &KeptSheetInput) -> bool {
        match input {
            KeptSheetInput::Key(ev) => {
                matches!(&ev.key, Key::Text(text) if !ev.mods.cmd && !text.is_empty())
            }
            KeptSheetInput::Text(text) => !text.is_empty(),
            KeptSheetInput::History { .. } => false,
        }
    }

    fn kept_input_has_text(&self) -> bool {
        self.spreadsheet
            .edit
            .kept_input
            .iter()
            .any(Self::kept_input_is_text)
    }

    fn show_kept_input_on_pending(&mut self) {
        let Some(pending) = self.spreadsheet.edit.pending_load.as_mut() else {
            return;
        };
        let mut text = pending.text.clone();
        for input in &self.spreadsheet.edit.kept_input {
            match input {
                KeptSheetInput::Key(ev) => match &ev.key {
                    Key::Text(more) if !ev.mods.cmd => text.push_str(more),
                    Key::Backspace => {
                        text.pop();
                    }
                    _ => {}
                },
                KeptSheetInput::Text(more) => text.push_str(more),
                KeptSheetInput::History { .. } => {}
            }
        }
        if text != pending.text {
            self.update_pending_load_text(text);
        }
    }

    fn cancel_pending_load_key(&mut self, tx: &mut Tx) {
        self.spreadsheet.edit.pending_load = None;
        self.spreadsheet.edit.kept_input.clear();
        self.spreadsheet.edit.kept_warning = None;
        self.spreadsheet.sync_edit_to_selection();
        tx.focus_when_shown(SHEET_GRID_KEY, false);
    }

    fn handle_pending_load_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.key == Key::Escape {
            self.cancel_pending_load_key(tx);
            return true;
        }
        if self.spreadsheet.edit.kept_input.len() >= MAX_KEPT_SHEET_INPUTS {
            let cell = self.kept_input_cell();
            self.set_edit_notice(format!(
                "Too many keys were pressed while {} was loading; only the first {} were kept.",
                cell.to_a1(),
                MAX_KEPT_SHEET_INPUTS
            ));
            return true;
        }
        let visual = match &ev.key {
            Key::Text(text) if !ev.mods.cmd => Some((true, text.clone())),
            Key::Backspace => Some((false, String::new())),
            _ => None,
        };
        self.spreadsheet
            .edit
            .kept_input
            .push_back(KeptSheetInput::Key(ev.clone()));
        if let Some((append, text)) = visual {
            let mut shown = self
                .spreadsheet
                .edit
                .pending_load
                .as_ref()
                .map(|pending| pending.text.clone())
                .unwrap_or_default();
            if append {
                shown.push_str(&text);
            } else {
                shown.pop();
            }
            self.update_pending_load_text(shown);
        }
        true
    }

    fn note_typed_text_not_applied(&mut self, cell: CellRef) {
        let current = self.spreadsheet.edit.notice.take();
        let msg = match current {
            Some(msg) if msg.contains("the text you typed was not applied") => msg,
            Some(msg) => format!("{msg} The text you typed was not applied."),
            None => format!("{}: the text you typed was not applied.", cell.to_a1()),
        };
        self.set_edit_notice(msg);
    }

    fn current_sheet_save_failure(&self) -> Option<String> {
        let path = self.spreadsheet.path.as_ref()?;
        self.sheet_save_failure_for(path)
    }

    fn kept_stop_triggered(
        &self,
        before_notice: Option<&str>,
        before_warning: bool,
        before_failure: Option<&str>,
    ) -> bool {
        if self.spreadsheet.edit.kept_warning.is_some() && !before_warning {
            return true;
        }
        let failure = self.current_sheet_save_failure();
        if failure.as_deref().is_some() && failure.as_deref() != before_failure {
            return true;
        }
        if let Some(notice) = self.spreadsheet.edit.notice.as_deref()
            && Some(notice) != before_notice
        {
            let lower = notice.to_ascii_lowercase();
            if lower.contains("spilled result")
                || notice.contains("not saved")
                || notice.contains("not applied")
                || lower.contains("could not")
                || lower.contains("cannot")
            {
                return true;
            }
        }
        false
    }

    fn stop_kept_input_after_refusal(&mut self, current_input_text: bool) {
        let dropped_text = current_input_text || self.kept_input_has_text();
        let cell = self.kept_input_cell();
        self.spreadsheet.edit.kept_input.clear();
        if dropped_text {
            self.note_typed_text_not_applied(cell);
        }
    }

    /// Marks the editor TextEdit focused before replay so a later focus sync does not
    /// break the undo group between replayed typing and keys that arrive afterwards.
    fn mark_kept_replay_editor_focused(&mut self) {
        let origin = self.active_edit_origin();
        let target = match origin {
            EditOrigin::Cell => &mut self.spreadsheet.edit.buffer,
            EditOrigin::FormulaBar => &mut self.spreadsheet.edit.formula_buffer,
        };
        if !target.focused {
            target.focused = true;
            self.spreadsheet.edit.kept_marked_focus = Some(origin);
        }
        match origin {
            EditOrigin::Cell => self.spreadsheet.edit.formula_buffer.focused = false,
            EditOrigin::FormulaBar => self.spreadsheet.edit.buffer.focused = false,
        }
    }

    fn clear_kept_replay_editor_focus_when_selecting(&mut self) {
        if self.spreadsheet.edit.mode == EditMode::Select
            && let Some(origin) = self.spreadsheet.edit.kept_marked_focus.take()
            && origin == EditOrigin::FormulaBar
        {
            self.spreadsheet.edit.formula_buffer.focused = false;
        }
    }

    /// Starts an edit that was waiting for the selected cell's contents, once they exist.
    pub(crate) fn advance_pending_sheet_load(&mut self) -> bool {
        let Some(pending) = self.spreadsheet.edit.pending_load.clone() else {
            return false;
        };
        let same_sheet = self.spreadsheet.path.as_ref() == Some(&pending.path)
            && self.spreadsheet.active_sheet_name() == Some(pending.sheet.as_str());
        let selected = (
            self.spreadsheet.selection.anchor.row.saturating_add(1) as u32,
            self.spreadsheet.selection.anchor.col.saturating_add(1) as u32,
        );
        if !same_sheet || selected != (pending.cell.row, pending.cell.column) {
            self.spreadsheet.edit.pending_load = None;
            self.spreadsheet.edit.kept_input.clear();
            if !pending.text.is_empty() {
                self.set_edit_notice(format!(
                    "{} was still loading; the text you typed was not applied.",
                    pending.cell.to_a1()
                ));
            }
            self.spreadsheet.sync_edit_to_selection();
            return true;
        }
        if !self.spreadsheet.cell_contents_known(pending.cell) {
            return false;
        }
        if self.sheet_save_failure_for(&pending.path).is_some() {
            let had_text = !pending.text.is_empty() || self.kept_input_has_text();
            self.spreadsheet.edit.pending_load = None;
            self.spreadsheet.edit.kept_input.clear();
            self.spreadsheet.sync_edit_to_selection();
            if had_text {
                self.note_typed_text_not_applied(pending.cell);
            }
            return true;
        }
        self.spreadsheet.edit.pending_load = None;
        self.spreadsheet.sync_edit_to_selection();
        match pending.start {
            PendingStart::Edit => {
                let path = pending.path.clone();
                let sheet = pending.sheet.clone();
                let cell = pending.cell;
                if self
                    .spreadsheet
                    .cells
                    .get(&cell)
                    .is_some_and(|cell| cell.spilled)
                    && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                {
                    let had_text = !pending.text.is_empty() || self.kept_input_has_text();
                    self.spreadsheet.edit.kept_input.clear();
                    self.set_edit_notice(format!(
                        "{} is a spilled result; edit the formula that spills it.",
                        cell.to_a1()
                    ));
                    if had_text {
                        self.note_typed_text_not_applied(cell);
                    }
                    self.spreadsheet.focus_pending = true;
                    return true;
                }
                if self.spreadsheet.is_kept(cell)
                    && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                {
                    let had_text = self.kept_input_has_text()
                        || (pending.text != pending.start_text && !pending.text.is_empty());
                    self.spreadsheet.edit.kept_input.clear();
                    let base_rev = self
                        .spreadsheet
                        .edit
                        .edit_base_rev
                        .or_else(|| self.sheet_base_rev(&path));
                    self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                        path,
                        sheet,
                        cell,
                        title: format!("{} holds a Kept Value", cell.to_a1()),
                        detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                        action: KeptAction::Edit,
                        append_text: String::new(),
                        base_rev,
                    });
                    self.restore_select_buffer();
                    if had_text {
                        self.note_typed_text_not_applied(cell);
                    }
                    self.spreadsheet.focus_pending = true;
                    return true;
                }
                self.capture_sheet_edit_base(&path);
                self.spreadsheet.edit.mode = EditMode::Edit;
                self.spreadsheet.edit.origin = pending.origin;
                self.spreadsheet.edit.arrow_pick_mode = false;
                let len = self.spreadsheet.edit.buffer.text.len();
                self.spreadsheet.edit.buffer.set_caret(len);
                self.spreadsheet.edit.formula_buffer.set_caret(len);
                self.spreadsheet.edit.notice = None;
                self.spreadsheet.focus_pending = true;
                self.mark_kept_replay_editor_focused();
            }
            PendingStart::Replace => {
                self.start_replace_with_text(pending.start_text.clone());
                self.spreadsheet.focus_pending = true;
                let stopped = self.spreadsheet.edit.kept_warning.is_some()
                    || self
                        .spreadsheet
                        .edit
                        .notice
                        .as_deref()
                        .is_some_and(|notice| {
                            notice.to_ascii_lowercase().contains("spilled result")
                                || notice.contains("not saved")
                                || notice.contains("not applied")
                        })
                    || self.current_sheet_save_failure().is_some();
                if stopped {
                    let kept_keeps_text =
                        self.spreadsheet
                            .edit
                            .kept_warning
                            .as_ref()
                            .is_some_and(|warning| {
                                matches!(warning.action, KeptAction::Replace { .. })
                            });
                    let had_text = if kept_keeps_text {
                        self.kept_input_has_text() || (pending.text != pending.start_text)
                    } else {
                        !pending.text.is_empty() || self.kept_input_has_text()
                    };
                    self.spreadsheet.edit.kept_input.clear();
                    if had_text {
                        self.note_typed_text_not_applied(pending.cell);
                    }
                    return true;
                }
                self.mark_kept_replay_editor_focused();
            }
        }
        true
    }

    fn active_edit_origin(&self) -> EditOrigin {
        if self.spreadsheet.edit.origin == EditOrigin::FormulaBar {
            EditOrigin::FormulaBar
        } else {
            EditOrigin::Cell
        }
    }

    fn start_kept_text_paste(&mut self, tx: &mut Tx) {
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        let origin = self.active_edit_origin();
        let mode = self.spreadsheet.edit.mode;
        if mode == EditMode::Select {
            return;
        }
        self.spreadsheet.edit.kept_paste_next_id = self
            .spreadsheet
            .edit
            .kept_paste_next_id
            .wrapping_add(1)
            .max(1);
        let id = self.spreadsheet.edit.kept_paste_next_id;
        self.spreadsheet.edit.kept_paste_wait = Some(KeptPasteWait {
            id,
            path,
            sheet,
            cell,
            origin,
            mode,
        });
        self.spreadsheet.edit.kept_paste_ready = None;
        tx.read_clipboard(move |app: &mut RainApp, content, _tx| {
            let matches = app
                .spreadsheet
                .edit
                .kept_paste_wait
                .as_ref()
                .is_some_and(|wait| wait.id == id);
            if matches {
                app.spreadsheet.edit.kept_paste_ready =
                    Some(content.has_plain().then(|| content.text().to_owned()));
            }
        });
    }

    fn kept_paste_still_valid(&self, wait: &KeptPasteWait) -> bool {
        self.active_view == ActiveView::Spreadsheet
            && self.spreadsheet.path.as_ref() == Some(&wait.path)
            && self.spreadsheet.active_sheet_name() == Some(wait.sheet.as_str())
            && self.spreadsheet.edit.mode == wait.mode
            && self.spreadsheet.edit.mode != EditMode::Select
            && self.active_edit_origin() == wait.origin
            && self
                .spreadsheet
                .edit
                .edit_cell
                .unwrap_or_else(|| self.spreadsheet.selected_cell_ref())
                == wait.cell
    }

    fn apply_kept_text_paste(&mut self, wait: &KeptPasteWait, text: Option<&str>) {
        if !self.kept_paste_still_valid(wait) {
            return;
        }
        let Some(text) = text else {
            return;
        };
        let edit = match wait.origin {
            EditOrigin::Cell => &mut self.spreadsheet.edit.buffer,
            EditOrigin::FormulaBar => &mut self.spreadsheet.edit.formula_buffer,
        };
        let before = edit.text.clone();
        edit.paste(text);
        if edit.text != before {
            self.handle_sheet_editor_changed_from(wait.origin);
        }
    }

    fn apply_kept_text(&mut self, text: &str, tx: &mut Tx) {
        if self.spreadsheet.edit.mode == EditMode::Select {
            self.start_replace_with_text(text.to_owned());
            if self.spreadsheet.edit.mode != EditMode::Select {
                self.focus_sheet_editor(tx);
            }
            return;
        }
        let origin = self.active_edit_origin();
        let edit = match origin {
            EditOrigin::Cell => &mut self.spreadsheet.edit.buffer,
            EditOrigin::FormulaBar => &mut self.spreadsheet.edit.formula_buffer,
        };
        let before = edit.text.clone();
        edit.paste(text);
        if edit.text != before {
            self.handle_sheet_editor_changed_from(origin);
        }
    }

    fn grid_arrow_target(
        &mut self,
        base: crate::ui::grid::GridCellPos,
        direction: crate::ui::grid::GridDirection,
        cmd: bool,
        shift: bool,
        rows_n: usize,
        cols_n: usize,
    ) -> Option<crate::ui::grid::GridCellPos> {
        use crate::ui::grid::{GridCellPos, GridDirection, GridEdge};
        let step = |pos: GridCellPos, dr: isize, dc: isize| {
            let row = (pos.row as isize + dr).clamp(0, rows_n as isize - 1) as usize;
            let col = (pos.col as isize + dc).clamp(0, cols_n as isize - 1) as usize;
            GridCellPos::new(row, col)
        };
        if !cmd {
            let (dr, dc) = match direction {
                GridDirection::Up => (-1, 0),
                GridDirection::Down => (1, 0),
                GridDirection::Left => (0, -1),
                GridDirection::Right => (0, 1),
            };
            return Some(step(base, dr, dc));
        }
        let sheet_from =
            GridCellPos::new(self.spreadsheet.display_to_sheet_row(base.row), base.col);
        match self.spreadsheet_edge_decision(sheet_from, direction, shift) {
            GridEdge::Move(target) => {
                let display_row = self
                    .spreadsheet
                    .sheet_to_display_row(target.row)
                    .unwrap_or(base.row);
                Some(GridCellPos::new(
                    display_row.min(rows_n - 1),
                    target.col.min(cols_n - 1),
                ))
            }
            GridEdge::Deferred => None,
        }
    }

    fn replay_sheet_grid_nav(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        use crate::ui::grid::{GridCellPos, GridDirection, GridSelection};
        let current = self
            .spreadsheet
            .display_selection(self.spreadsheet.selection);
        let cols_n = MAX_COLS_USIZE.max(1);
        let rows_n = MAX_ROWS_USIZE.max(1);
        let shift = ev.mods.shift;
        let cmd = ev.mods.cmd;
        let clamp =
            |pos: GridCellPos| GridCellPos::new(pos.row.min(rows_n - 1), pos.col.min(cols_n - 1));
        let base = if shift { current.focus } else { current.anchor };
        let extend_cells = |target: GridCellPos, keep: GridCellPos| {
            let target = clamp(target);
            if shift {
                GridSelection::cells(keep, target)
            } else {
                GridSelection::single(target.row, target.col)
            }
        };
        let step = |pos: GridCellPos, dr: isize, dc: isize| -> GridCellPos {
            let row = (pos.row as isize + dr).clamp(0, rows_n as isize - 1) as usize;
            let col = (pos.col as isize + dc).clamp(0, cols_n as isize - 1) as usize;
            GridCellPos::new(row, col)
        };
        let select_all = ev.is_command('a')
            || (cmd && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("a")));
        let next = if select_all {
            GridSelection::cells(
                GridCellPos::new(0, 0),
                GridCellPos::new(rows_n - 1, cols_n - 1),
            )
        } else {
            match &ev.key {
                Key::Left => match self.grid_arrow_target(
                    base,
                    GridDirection::Left,
                    cmd,
                    shift,
                    rows_n,
                    cols_n,
                ) {
                    Some(target) => extend_cells(target, current.anchor),
                    None => return true,
                },
                Key::Right => match self.grid_arrow_target(
                    base,
                    GridDirection::Right,
                    cmd,
                    shift,
                    rows_n,
                    cols_n,
                ) {
                    Some(target) => extend_cells(target, current.anchor),
                    None => return true,
                },
                Key::Up => match self.grid_arrow_target(
                    base,
                    GridDirection::Up,
                    cmd,
                    shift,
                    rows_n,
                    cols_n,
                ) {
                    Some(target) => extend_cells(target, current.anchor),
                    None => return true,
                },
                Key::Down => match self.grid_arrow_target(
                    base,
                    GridDirection::Down,
                    cmd,
                    shift,
                    rows_n,
                    cols_n,
                ) {
                    Some(target) => extend_cells(target, current.anchor),
                    None => return true,
                },
                Key::Tab => {
                    let target = step(base, 0, if shift { -1 } else { 1 });
                    extend_cells(target, current.anchor)
                }
                Key::Enter => {
                    let target = step(base, if shift { -1 } else { 1 }, 0);
                    extend_cells(target, current.anchor)
                }
                Key::PageUp | Key::PageDown => {
                    let sticky_top =
                        HEADING_HEIGHT + self.spreadsheet.frozen().rows as f32 * ROW_HEIGHT;
                    let (_, vp_h) = self.spreadsheet.grid.viewport_size();
                    let page = (((vp_h - sticky_top).max(ROW_HEIGHT) / ROW_HEIGHT)
                        .floor()
                        .max(1.0)) as usize;
                    let delta = if matches!(ev.key, Key::PageUp) {
                        -(page as isize)
                    } else {
                        page as isize
                    };
                    let target = step(base, delta, 0);
                    extend_cells(target, current.anchor)
                }
                Key::Home => {
                    if cmd {
                        GridSelection::single(0, 0)
                    } else {
                        extend_cells(GridCellPos::new(base.row, 0), current.anchor)
                    }
                }
                Key::End => {
                    let end_col = self
                        .spreadsheet
                        .display_used_bounds()
                        .map_or(cols_n - 1, |(_, col)| col.min(cols_n - 1));
                    if cmd {
                        let (end_row, end_col) = self
                            .spreadsheet
                            .display_used_bounds()
                            .map(|(row, col)| (row.min(rows_n - 1), col.min(cols_n - 1)))
                            .unwrap_or((rows_n - 1, cols_n - 1));
                        extend_cells(GridCellPos::new(end_row, end_col), current.anchor)
                    } else {
                        extend_cells(GridCellPos::new(base.row, end_col), current.anchor)
                    }
                }
                _ => return false,
            }
        };
        let sheet_selection = self.spreadsheet.selection_from_display(next);
        self.on_sheet_selection(sheet_selection, tx);
        true
    }

    /// Replays one kept key through the same handlers a freshly pressed key uses.
    /// Returns true when a text paste was queued and the rest waits for its clipboard read.
    fn apply_kept_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.handle_sheet_key_preview(ev, tx) {
            return false;
        }
        if self.spreadsheet.edit.mode == EditMode::Select {
            let _ = self.replay_sheet_grid_nav(ev, tx);
            return false;
        }
        if ev.edit_command_on(KeyPlatform::current()) == Some('v') {
            self.start_kept_text_paste(tx);
            return self.spreadsheet.edit.kept_paste_wait.is_some();
        }
        let origin = self.active_edit_origin();
        let single_line = true;
        let (before, had_selection, out) = {
            let edit = match origin {
                EditOrigin::Cell => &mut self.spreadsheet.edit.buffer,
                EditOrigin::FormulaBar => &mut self.spreadsheet.edit.formula_buffer,
            };
            let before = edit.text.clone();
            let had_selection = edit.has_any_selection();
            let was_single = edit.is_single_line();
            edit.set_single_line(single_line);
            let out = edit.key_in_on(ev, None, KeyPlatform::current());
            edit.set_single_line(was_single);
            (before, had_selection, out)
        };
        let copy = out.copy.filter(|_| had_selection);
        let changed = match origin {
            EditOrigin::Cell => self.spreadsheet.edit.buffer.text != before,
            EditOrigin::FormulaBar => self.spreadsheet.edit.formula_buffer.text != before,
        };
        if let Some(text) = copy {
            tx.copy(text);
        }
        if changed {
            self.handle_sheet_editor_changed_from(origin);
        }
        false
    }

    fn stop_kept_input_if_needed(
        &mut self,
        before_notice: Option<&str>,
        before_warning: bool,
        before_failure: Option<&str>,
        current_input_text: bool,
    ) -> bool {
        if !self.kept_stop_triggered(before_notice, before_warning, before_failure) {
            return false;
        }
        self.stop_kept_input_after_refusal(current_input_text);
        true
    }

    /// Applies kept keys and text in order once the cell contents are known.
    pub(crate) fn resume_kept_sheet_input(&mut self, tx: &mut Tx) -> bool {
        if self.spreadsheet.edit.replaying_kept {
            return false;
        }
        if self.spreadsheet.edit.pending_load.is_some() {
            return false;
        }
        if self.active_view != ActiveView::Spreadsheet {
            self.spreadsheet.edit.kept_input.clear();
            self.spreadsheet.edit.kept_paste_wait = None;
            self.spreadsheet.edit.kept_paste_ready = None;
            return false;
        }
        let mut changed = false;
        if self.spreadsheet.edit.kept_paste_wait.is_some() {
            let Some(ready) = self.spreadsheet.edit.kept_paste_ready.take() else {
                return false;
            };
            let wait = self
                .spreadsheet
                .edit
                .kept_paste_wait
                .take()
                .expect("paste wait checked above");
            if !self.kept_paste_still_valid(&wait) {
                self.spreadsheet.edit.kept_input.clear();
                return true;
            }
            let before_notice = self.spreadsheet.edit.notice.clone();
            let before_warning = self.spreadsheet.edit.kept_warning.is_some();
            let before_failure = self.current_sheet_save_failure();
            self.apply_kept_text_paste(&wait, ready.as_deref());
            changed = true;
            let applied_text = ready.is_some_and(|text| !text.is_empty());
            if self.stop_kept_input_if_needed(
                before_notice.as_deref(),
                before_warning,
                before_failure.as_deref(),
                applied_text,
            ) {
                return true;
            }
        }
        if self.spreadsheet.edit.kept_input.is_empty() {
            return changed;
        }
        if self.spreadsheet.edit.pending_load.is_some() {
            return changed;
        }
        if self.spreadsheet.edit.kept_paste_wait.is_some()
            || self.spreadsheet.clipboard.paste_reads_pending > 0
        {
            return changed;
        }
        if self.current_sheet_save_failure().is_some() {
            self.stop_kept_input_after_refusal(false);
            return true;
        }
        self.spreadsheet.edit.replaying_kept = true;
        while let Some(input) = self.spreadsheet.edit.kept_input.pop_front() {
            changed = true;
            let input_text = Self::kept_input_is_text(&input);
            let before_notice = self.spreadsheet.edit.notice.clone();
            let before_warning = self.spreadsheet.edit.kept_warning.is_some();
            let before_failure = self.current_sheet_save_failure();
            let mut pause_paste = false;
            match input {
                KeptSheetInput::Key(ref ev) => {
                    pause_paste = self.apply_kept_key(ev, tx);
                }
                KeptSheetInput::Text(text) => {
                    self.apply_kept_text(&text, tx);
                }
                KeptSheetInput::History { redo } => {
                    self.process_sheet_history(redo);
                }
            }
            self.clear_kept_replay_editor_focus_when_selecting();
            if pause_paste {
                break;
            }
            if self.spreadsheet.edit.pending_load.is_some() {
                self.show_kept_input_on_pending();
                break;
            }
            if self.spreadsheet.clipboard.paste_reads_pending > 0 {
                break;
            }
            if self.stop_kept_input_if_needed(
                before_notice.as_deref(),
                before_warning,
                before_failure.as_deref(),
                input_text,
            ) {
                break;
            }
        }
        self.spreadsheet.edit.replaying_kept = false;
        changed
    }

    fn start_replace_with_text(&mut self, text: String) {
        self.sync_sheet_region();
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        if !self.spreadsheet.cell_contents_known(cell) {
            self.start_pending_load(
                path,
                sheet,
                cell,
                PendingStart::Replace,
                EditOrigin::Cell,
                text,
            );
            return;
        }
        if self
            .spreadsheet
            .cells
            .get(&cell)
            .is_some_and(|cell| cell.spilled)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.restore_select_buffer();
            self.set_edit_notice(format!(
                "{} is a spilled result; edit the formula that spills it.",
                cell.to_a1()
            ));
            return;
        }
        if self.spreadsheet.is_kept(cell)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            let base_rev = self
                .spreadsheet
                .edit
                .edit_base_rev
                .or_else(|| self.sheet_base_rev(&path));
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: format!("{} holds a Kept Value", cell.to_a1()),
                detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                action: KeptAction::Replace { text },
                append_text: String::new(),
                base_rev,
            });
            self.restore_select_buffer();
            return;
        }
        self.capture_sheet_edit_base(&path);
        self.spreadsheet
            .edit
            .buffer
            .replace_text_recorded(text.clone());
        self.spreadsheet
            .edit
            .formula_buffer
            .replace_text(text.clone());
        let len = text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.mode = EditMode::Replace;
        self.spreadsheet.edit.origin = EditOrigin::Cell;
        self.spreadsheet.edit.arrow_pick_mode = text.starts_with('=');
        self.spreadsheet.edit.notice = None;
    }

    pub fn handle_sheet_editor_changed(&mut self) {
        self.handle_sheet_editor_changed_from(EditOrigin::Cell);
    }

    pub fn handle_sheet_editor_changed_from(&mut self, origin: EditOrigin) {
        self.sync_sheet_region();
        let new_raw = match origin {
            EditOrigin::Cell => self.spreadsheet.edit.buffer.text.clone(),
            EditOrigin::FormulaBar => self.spreadsheet.edit.formula_buffer.text.clone(),
        };
        match origin {
            EditOrigin::Cell => {
                if self.spreadsheet.edit.formula_buffer.text != new_raw {
                    self.spreadsheet
                        .edit
                        .formula_buffer
                        .replace_text(new_raw.clone());
                }
            }
            EditOrigin::FormulaBar => {
                if self.spreadsheet.edit.buffer.text != new_raw {
                    self.spreadsheet.edit.buffer.replace_text(new_raw.clone());
                }
            }
        }
        if let Some(pending) = self.spreadsheet.edit.pending_load.as_mut() {
            let old = pending.text.clone();
            if new_raw != old {
                for input in diff_kept_text(&old, &new_raw) {
                    if !self.push_kept_sheet_input(input) {
                        break;
                    }
                }
                if let Some(pending) = self.spreadsheet.edit.pending_load.as_mut() {
                    pending.text = new_raw;
                }
            }
            return;
        }
        if !self.sheet_can_edit() {
            self.restore_select_buffer();
            return;
        }
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.update_arrow_picking_after_typing(origin);
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            self.restore_select_buffer();
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            self.restore_select_buffer();
            return;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        if !self.spreadsheet.cell_contents_known(cell) {
            self.start_pending_load(
                path,
                sheet,
                cell,
                PendingStart::Replace,
                EditOrigin::Cell,
                new_raw,
            );
            return;
        }
        if self
            .spreadsheet
            .cells
            .get(&cell)
            .is_some_and(|cell| cell.spilled)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.restore_select_buffer();
            self.set_edit_notice(format!(
                "{} is a spilled result; edit the formula that spills it.",
                cell.to_a1()
            ));
            return;
        }
        if self.spreadsheet.is_kept(cell)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            let base_rev = self
                .spreadsheet
                .edit
                .edit_base_rev
                .or_else(|| self.sheet_base_rev(&path));
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: format!("{} holds a Kept Value", cell.to_a1()),
                detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                action: KeptAction::Replace { text: new_raw },
                append_text: String::new(),
                base_rev,
            });
            self.restore_select_buffer();
            return;
        }
        self.capture_sheet_edit_base(&path);
        self.spreadsheet.edit.mode = EditMode::Replace;
        self.spreadsheet.edit.origin = EditOrigin::Cell;
        self.spreadsheet.edit.arrow_pick_mode = new_raw.starts_with('=');
        let len = self.spreadsheet.edit.buffer.text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.notice = None;
    }

    pub fn handle_sheet_editor_focus(&mut self, focused: bool, origin: EditOrigin, tx: &mut Tx) {
        match (focused, origin) {
            (true, EditOrigin::FormulaBar) => {
                if !self.sheet_can_edit() {
                    return;
                }
                let Some(path) = self.spreadsheet.path.clone() else {
                    return;
                };
                let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
                    return;
                };
                let cell = self
                    .spreadsheet
                    .edit
                    .edit_cell
                    .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
                if let Some(pending) = self.spreadsheet.edit.pending_load.as_mut() {
                    if pending.start == PendingStart::Edit {
                        pending.origin = EditOrigin::FormulaBar;
                    }
                    return;
                }
                if self.spreadsheet.edit.mode == EditMode::Select {
                    if !self.spreadsheet.cell_contents_known(cell) {
                        self.start_pending_load(
                            path,
                            sheet,
                            cell,
                            PendingStart::Edit,
                            EditOrigin::FormulaBar,
                            String::new(),
                        );
                        return;
                    }
                    if self
                        .spreadsheet
                        .cells
                        .get(&cell)
                        .is_some_and(|cell| cell.spilled)
                        && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                    {
                        self.set_edit_notice(format!(
                            "{} is a spilled result; edit the formula that spills it.",
                            cell.to_a1()
                        ));
                        self.focus_sheet_editor(tx);
                        return;
                    }
                    if self.spreadsheet.is_kept(cell)
                        && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                    {
                        let base_rev = self
                            .spreadsheet
                            .edit
                            .edit_base_rev
                            .or_else(|| self.sheet_base_rev(&path));
                        self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                            path,
                            sheet,
                            cell,
                            title: format!("{} holds a Kept Value", cell.to_a1()),
                            detail: "Editing replaces the Kept Value and its saved formula."
                                .to_owned(),
                            action: KeptAction::Edit,
                            append_text: String::new(),
                            base_rev,
                        });
                        self.restore_select_buffer();
                        self.focus_sheet_editor(tx);
                        return;
                    }
                    self.capture_sheet_edit_base(&path);
                    self.spreadsheet.edit.mode = EditMode::Edit;
                    self.spreadsheet.edit.arrow_pick_mode = false;
                    let len = self.spreadsheet.edit.formula_buffer.text.len();
                    self.spreadsheet.edit.formula_buffer.set_caret(len);
                    self.spreadsheet.edit.buffer.set_caret(len);
                } else if self.spreadsheet.edit.mode == EditMode::Replace {
                    self.spreadsheet.edit.mode = EditMode::Edit;
                    let len = self.spreadsheet.edit.formula_buffer.text.len();
                    self.spreadsheet.edit.formula_buffer.set_caret(len);
                    self.spreadsheet.edit.buffer.set_caret(len);
                }
                self.spreadsheet.edit.origin = EditOrigin::FormulaBar;
                if !self.spreadsheet.edit.edit_deleted {
                    self.spreadsheet.edit.notice = None;
                }
            }
            (false, EditOrigin::FormulaBar)
                if self.spreadsheet.edit.mode != EditMode::Select
                    && self.spreadsheet.edit.origin == EditOrigin::FormulaBar =>
            {
                // A press on the grid, Sheet tab or toolbar while a reference can be picked
                // must not save the draft before the pick callback sees it.
                if !self.formula_pick_fits() {
                    self.commit_sheet_edit_no_sync();
                    self.restore_edit_origin_selection(tx, true);
                }
            }
            _ => {}
        }
    }

    pub fn begin_sheet_edit_current(&mut self) -> bool {
        self.sync_sheet_region();
        if !self.sheet_can_edit() {
            return false;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return false;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return false;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        if !self.spreadsheet.cell_contents_known(cell) {
            self.start_pending_load(
                path,
                sheet,
                cell,
                PendingStart::Edit,
                EditOrigin::Cell,
                String::new(),
            );
            return false;
        }
        if self
            .spreadsheet
            .cells
            .get(&cell)
            .is_some_and(|cell| cell.spilled)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            self.set_edit_notice(format!(
                "{} is a spilled result; edit the formula that spills it.",
                cell.to_a1()
            ));
            return false;
        }
        if self.spreadsheet.is_kept(cell)
            && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
        {
            let base_rev = self
                .spreadsheet
                .edit
                .edit_base_rev
                .or_else(|| self.sheet_base_rev(&path));
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: format!("{} holds a Kept Value", cell.to_a1()),
                detail: "Editing replaces the Kept Value and its saved formula.".to_owned(),
                action: KeptAction::Edit,
                append_text: String::new(),
                base_rev,
            });
            return false;
        }
        self.capture_sheet_edit_base(&path);
        self.spreadsheet.edit.mode = EditMode::Edit;
        self.spreadsheet.edit.origin = EditOrigin::Cell;
        self.spreadsheet.edit.arrow_pick_mode = false;
        let len = self.spreadsheet.edit.buffer.text.len();
        self.spreadsheet.edit.buffer.set_caret(len);
        self.spreadsheet.edit.formula_buffer.set_caret(len);
        self.spreadsheet.edit.notice = None;
        true
    }

    pub fn on_sheet_selection(&mut self, selection: GridSelection, tx: &mut Tx) {
        self.sync_sheet_region();
        if selection != self.spreadsheet.selection {
            if self.spreadsheet.edit.mode != EditMode::Select {
                self.commit_sheet_edit_no_sync();
            }
            self.spreadsheet.set_selection(selection);
            self.spreadsheet.sync_edit_to_selection();
        }
        self.focus_sheet_editor(tx);
    }

    pub fn handle_sheet_cell_double_press(&mut self) {
        if self.spreadsheet.selection.kind != crate::ui::grid::GridSelectionKind::Cells {
            return;
        }
        self.begin_sheet_edit_current();
        self.spreadsheet.edit.notice = None;
    }

    /// Commits the current edit into the save queue without syncing the buffer back.
    pub fn commit_sheet_edit_no_sync(&mut self) -> bool {
        self.sync_sheet_region();
        if self.spreadsheet.edit.mode == EditMode::Select {
            return false;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            self.spreadsheet.edit.mode = EditMode::Select;
            self.spreadsheet.edit.edit_base_rev = None;
            self.spreadsheet.edit.draft_path = None;
            return false;
        };
        if self.spreadsheet.edit.edit_deleted {
            let address = self
                .spreadsheet
                .edit
                .edit_cell
                .map(|cell| cell.to_a1())
                .unwrap_or_else(|| "This cell".to_owned());
            self.spreadsheet.edit.notice = Some(format!(
                "{address} was deleted elsewhere; your text is kept and not saved."
            ));
            return false;
        }
        let mut raw = self.spreadsheet.edit.buffer.text.clone();
        if raw.starts_with('=')
            && let BracketCompletion::Repaired { text, .. } = complete_formula_brackets(&raw)
        {
            raw = text;
        }
        let edit_cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        let resolved = self.spreadsheet.prepared_formats.resolve(edit_cell);
        let percent_cell = resolved
            .number_format
            .as_deref()
            .is_some_and(|format| format.contains('%'));
        let (normalized, new_value, explicit_percent) =
            parse_edit_cell_text(&raw, &self.sheet_region, percent_cell);
        if new_value == self.spreadsheet.edit.original_value {
            self.spreadsheet.edit.mode = EditMode::Select;
            self.spreadsheet.edit.arrow_pick_mode = false;
            self.spreadsheet.edit.edit_base_rev = None;
            self.spreadsheet.edit.draft_path = None;
            return false;
        }
        let Some(sheet) = self
            .spreadsheet
            .edit
            .edit_sheet
            .clone()
            .or_else(|| self.spreadsheet.active_sheet_name().map(str::to_owned))
        else {
            self.spreadsheet.edit.mode = EditMode::Select;
            self.spreadsheet.edit.arrow_pick_mode = false;
            self.spreadsheet.edit.edit_base_rev = None;
            self.spreadsheet.edit.draft_path = None;
            return false;
        };
        let cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        self.spreadsheet
            .edit
            .supersede_failed_cell(&path, &sheet, cell);
        let base_rev = self
            .spreadsheet
            .edit
            .edit_base_rev
            .take()
            .or_else(|| self.sheet_base_rev(&path));
        let id = self.spreadsheet.edit.next_id();
        let cell_draft = PendingCell {
            sheet: sheet.clone(),
            cell,
            raw: raw.clone(),
            typed: normalized.clone(),
        };
        let overlay = self.spreadsheet.edit.overlay_mut(&path, &sheet, cell);
        overlay.owner = id;
        overlay.raw = raw;
        overlay.typed = normalized;
        overlay.kind = OverlayKind::Unsaved;
        self.spreadsheet
            .edit
            .conflicts
            .retain(|c| !(c.path == path && c.sheet == sheet && c.cell == cell));
        self.spreadsheet.edit.mode = EditMode::Select;
        self.spreadsheet.edit.arrow_pick_mode = false;
        self.spreadsheet.edit.notice = None;
        let mut extra_ops = Vec::new();
        let has_number_format = resolved
            .number_format
            .as_deref()
            .is_some_and(|format| !format.is_empty() && !format.eq_ignore_ascii_case("general"));
        if explicit_percent && !has_number_format {
            extra_ops.push(EditOp::Format {
                sheet: sheet.clone(),
                range: rain_core::FormatRange::Cells(CellRange::single(cell)),
                format: rain_core::CellFormat {
                    number_format: Some("0.0%".to_owned()),
                    ..rain_core::CellFormat::default()
                },
                restore: None,
            });
            self.spreadsheet.apply_optimistic_ops(&extra_ops);
        }
        if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
            history.redo.clear();
        }
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id,
                path: path.clone(),
                purpose: EditPurpose::User,
                cells: vec![cell_draft],
                ops: extra_ops,
                batch: None,
                base_rev,
            }));
        self.pump_sheet_edits();
        true
    }

    pub fn commit_sheet_edit_current(&mut self, tx: &mut Tx) {
        if self.spreadsheet.edit.mode == EditMode::Select {
            return;
        }
        let original_sheet = self.spreadsheet.edit.edit_sheet.clone();
        let original_cell = self.spreadsheet.edit.edit_cell;
        self.commit_sheet_edit_no_sync();
        let moved = original_sheet.as_deref() != self.spreadsheet.active_sheet_name()
            || original_cell.is_some_and(|cell| {
                self.spreadsheet.selection.anchor
                    != crate::ui::grid::GridCellPos::new(
                        cell.row.saturating_sub(1) as usize,
                        cell.column.saturating_sub(1) as usize,
                    )
            });
        if moved {
            self.restore_edit_origin_selection(tx, false);
        } else {
            self.spreadsheet.sync_edit_to_selection();
        }
        self.focus_sheet_editor(tx);
    }

    pub fn commit_sheet_edit_and_move(&mut self, dr: isize, dc: isize, tx: &mut Tx) {
        if self.spreadsheet.edit.mode == EditMode::Select {
            return;
        }
        let original_sheet = self.spreadsheet.edit.edit_sheet.clone();
        let original_cell = self.spreadsheet.edit.edit_cell;
        let on_origin_sheet = original_sheet.as_deref().is_none()
            || original_sheet.as_deref() == self.spreadsheet.active_sheet_name();
        self.commit_sheet_edit_no_sync();
        if !on_origin_sheet {
            self.restore_edit_origin_selection(tx, true);
            return;
        }
        let anchor = original_cell
            .map(|cell| {
                crate::ui::grid::GridCellPos::new(
                    cell.row.saturating_sub(1) as usize,
                    cell.column.saturating_sub(1) as usize,
                )
            })
            .unwrap_or(self.spreadsheet.selection.anchor);
        let display_anchor = self
            .spreadsheet
            .display_selection(GridSelection::single(anchor.row, anchor.col))
            .anchor;
        let display_rows = self.spreadsheet.display_row_count().max(1);
        let display_row =
            (display_anchor.row as isize + dr).clamp(0, display_rows as isize - 1) as usize;
        let row = self.spreadsheet.display_to_sheet_row(display_row);
        let col = (anchor.col as isize + dc).clamp(0, MAX_COLUMNS as isize - 1) as usize;
        let next = GridSelection::single(row, col);
        self.spreadsheet.set_selection(next);
        self.spreadsheet.sync_edit_to_selection();
        self.reveal_sheet_selection(tx);
        self.focus_sheet_editor(tx);
    }

    pub fn cancel_sheet_edit(&mut self, tx: &mut Tx) {
        self.spreadsheet.edit.kept_warning = None;
        if self.spreadsheet.edit.mode == EditMode::Select {
            return;
        }
        let original_sheet = self.spreadsheet.edit.edit_sheet.clone();
        let original_cell = self.spreadsheet.edit.edit_cell;
        self.spreadsheet.edit.mode = EditMode::Select;
        self.spreadsheet.edit.arrow_pick_mode = false;
        if original_sheet.is_some() && original_cell.is_some() {
            self.restore_edit_origin_selection(tx, false);
        } else {
            self.spreadsheet.sync_edit_to_selection();
        }
        self.focus_sheet_editor(tx);
    }

    pub fn clear_sheet_selection(&mut self) {
        self.clear_sheet_selection_inner(false);
    }

    pub(crate) fn clear_sheet_selection_inner(&mut self, allow_hidden: bool) {
        self.sync_sheet_region();
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        self.capture_sheet_edit_base(&path);
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let (top, bottom, left, right) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        let base_rev = self
            .spreadsheet
            .edit
            .edit_base_rev
            .take()
            .or_else(|| self.sheet_base_rev(&path));
        self.clear_sheet_range(
            path,
            sheet,
            top,
            bottom,
            left,
            right,
            allow_hidden,
            base_rev,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn clear_sheet_range(
        &mut self,
        path: SpreadsheetPath,
        sheet: String,
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
        allow_hidden: bool,
        base_rev: Option<SpreadsheetRevision>,
    ) {
        if !allow_hidden {
            let hidden_rows = self.hidden_rows_in_span(&sheet, top as u32, bottom as u32);
            if !hidden_rows.is_empty() {
                let count = hidden_rows.len();
                let noun = if count == 1 { "row" } else { "rows" };
                self.spreadsheet.filters.pending_hidden = Some(
                    crate::sheet_filter::PendingHiddenEdit {
                        path,
                        sheet,
                        hidden_rows,
                        message: format!(
                            "This selection includes {count} hidden {noun}. Clearing will also clear {}.",
                            if count == 1 { "it" } else { "them" }
                        ),
                        action: crate::sheet_filter::HiddenEditAction::ClearSelection {
                            range: crate::grid_coords::clamped_grid_range(top, bottom, left, right),
                        },
                        base_rev,
                    },
                );
                return;
            }
        }
        let rows = bottom.saturating_sub(top).saturating_add(1);
        let cols = right.saturating_sub(left).saturating_add(1);
        if rows.saturating_mul(cols) > rain_core::MAX_EDIT_CELLS {
            self.set_edit_notice("Selection is too large to clear at once.");
            return;
        }
        let mut cells = Vec::new();
        let mut has_kept = false;
        for row in top..=bottom {
            for col in left..=right {
                let cell = crate::grid_coords::clamped_cell_ref(row, col);
                if self
                    .spreadsheet
                    .cells
                    .get(&cell)
                    .is_some_and(|cell| cell.spilled)
                {
                    continue;
                }
                if self.spreadsheet.is_kept(cell)
                    && self.spreadsheet.edit.overlay(&path, &sheet, cell).is_none()
                {
                    has_kept = true;
                }
                cells.push(PendingCell {
                    sheet: sheet.clone(),
                    cell,
                    raw: String::new(),
                    typed: String::new(),
                });
            }
        }
        if cells.is_empty() {
            return;
        }
        if has_kept {
            let cell = cells
                .iter()
                .find(|c| self.spreadsheet.is_kept(c.cell))
                .map(|c| c.cell)
                .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
            self.spreadsheet.edit.kept_warning = Some(KeptWarning {
                path,
                sheet,
                cell,
                title: "The selection includes a Kept Value".to_owned(),
                detail: "Clearing removes Kept Values and their saved formulas.".to_owned(),
                action: KeptAction::Clear { cells },
                append_text: String::new(),
                base_rev,
            });
            return;
        }
        self.enqueue_clear_cells(path, cells, base_rev);
    }

    fn enqueue_clear_cells(
        &mut self,
        path: SpreadsheetPath,
        cells: Vec<PendingCell>,
        base_rev: Option<SpreadsheetRevision>,
    ) {
        self.sync_sheet_region();
        let id = self.spreadsheet.edit.next_id();
        for cell in &cells {
            let overlay = self
                .spreadsheet
                .edit
                .overlay_mut(&path, &cell.sheet, cell.cell);
            overlay.owner = id;
            overlay.raw.clear();
            overlay.typed.clear();
            overlay.kind = OverlayKind::Unsaved;
            self.spreadsheet
                .edit
                .conflicts
                .retain(|c| !(c.path == path && c.sheet == cell.sheet && c.cell == cell.cell));
        }
        if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
            history.redo.clear();
        }
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id,
                path,
                purpose: EditPurpose::User,
                cells,
                ops: Vec::new(),
                batch: None,
                base_rev,
            }));
        self.spreadsheet.sync_edit_to_selection();
        self.pump_sheet_edits();
    }

    /// Queues formatting, width or freeze operations through the same ordered save queue.
    pub fn enqueue_sheet_ops(&mut self, path: SpreadsheetPath, ops: Vec<EditOp>) {
        self.enqueue_sheet_ops_path_checked(path, ops, false);
    }

    pub(crate) fn enqueue_sheet_ops_path_checked(
        &mut self,
        path: SpreadsheetPath,
        ops: Vec<EditOp>,
        allow_hidden: bool,
    ) {
        if ops.is_empty() || !self.sheet_can_edit() {
            return;
        }
        let Some(base_rev) = self.sheet_base_rev(&path) else {
            return;
        };
        if !allow_hidden && self.spreadsheet.path.as_ref() == Some(&path) {
            let selection = self.spreadsheet.selection;
            if let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) {
                let mut hidden_rows = Vec::new();
                let mut verb: Option<&str> = None;
                for op in &ops {
                    match op {
                        EditOp::Format {
                            sheet: target,
                            range,
                            ..
                        } if *target == sheet => {
                            let (top, bottom) = crate::sheet_filter::format_row_span(
                                range,
                                selection.anchor.row as u32,
                                selection.anchor.col as u32,
                            );
                            hidden_rows.extend(self.hidden_rows_in_span(&sheet, top, bottom));
                            verb = Some("formatted");
                        }
                        EditOp::DeleteRows {
                            sheet: target,
                            row,
                            count,
                            ..
                        } if *target == sheet && *row > 0 && *count > 0 => {
                            let top = row.saturating_sub(1);
                            let bottom = row.saturating_add(*count).saturating_sub(2);
                            hidden_rows.extend(self.hidden_rows_in_span(&sheet, top, bottom));
                            verb = Some("deleted");
                        }
                        _ => {}
                    }
                }
                hidden_rows.sort_unstable();
                hidden_rows.dedup();
                if !hidden_rows.is_empty() {
                    let count = hidden_rows.len();
                    let noun = if count == 1 { "row" } else { "rows" };
                    let verb = verb.unwrap_or("changed");
                    self.spreadsheet.filters.pending_hidden = Some(
                        crate::sheet_filter::PendingHiddenEdit {
                            path,
                            sheet,
                            hidden_rows,
                            message: format!(
                                "This selection includes {count} hidden {noun}. Continuing will also have {} {verb}.",
                                if count == 1 { "it" } else { "them" }
                            ),
                            action: crate::sheet_filter::HiddenEditAction::EnqueueOps(ops),
                            base_rev: Some(base_rev),
                        },
                    );
                    return;
                }
            }
        }
        self.enqueue_sheet_ops_with_base(path, ops, base_rev);
    }

    /// Queues operations with an already chosen revision (for a confirmation).
    pub(crate) fn enqueue_sheet_ops_with_base(
        &mut self,
        path: SpreadsheetPath,
        ops: Vec<EditOp>,
        base_rev: SpreadsheetRevision,
    ) {
        if ops.is_empty() {
            return;
        }
        if self.spreadsheet.path.as_ref() == Some(&path) {
            self.spreadsheet.apply_optimistic_ops(&ops);
        }
        if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
            history.redo.clear();
        }
        let id = self.spreadsheet.edit.next_id();
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id,
                path,
                purpose: EditPurpose::User,
                cells: Vec::new(),
                ops,
                batch: None,
                base_rev: Some(base_rev),
            }));
        self.pump_sheet_edits();
    }

    /// Drags a column edge, showing the new width immediately and saving once on release.
    pub fn handle_column_resize(
        &mut self,
        column: usize,
        phase: crate::ui::grid::ColumnResizePhase,
        dx: f32,
        _tx: &mut Tx,
    ) {
        use crate::ui::grid::ColumnResizePhase;
        match phase {
            ColumnResizePhase::Start => {
                if self.sheet_can_edit() {
                    self.spreadsheet.begin_column_resize(column);
                }
            }
            ColumnResizePhase::Move => {
                self.spreadsheet.preview_column_resize(dx);
            }
            ColumnResizePhase::Cancel => {
                self.spreadsheet.cancel_column_resize();
            }
            ColumnResizePhase::End => {
                if let Some(column_state) = &self.spreadsheet.column_resize {
                    let _ = column_state;
                }
                self.spreadsheet.preview_column_resize(dx);
                let changes = self.spreadsheet.finish_column_resize();
                if changes.is_empty() {
                    return;
                }
                let Some(path) = self.spreadsheet.path.clone() else {
                    return;
                };
                let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
                    return;
                };
                let widths = changes
                    .into_iter()
                    .map(|(column, width)| rain_core::ColumnWidth {
                        column,
                        width: Some(width),
                    })
                    .collect();
                self.enqueue_sheet_ops(
                    path,
                    vec![EditOp::SetColumnWidths {
                        sheet,
                        widths,
                        restore: None,
                    }],
                );
            }
        }
    }

    /// Double-click on a column edge: reads all filled cells in that column and fits its width.
    pub fn fit_columns(&mut self, clicked_column0: usize) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let columns: Vec<u32> =
            if self.spreadsheet.selection.kind == crate::ui::grid::GridSelectionKind::Columns {
                let (_, _, left, right) = self.spreadsheet.selection.bounds(
                    rain_core::MAX_ROWS as usize,
                    rain_core::MAX_COLUMNS as usize,
                );
                (left..=right).map(|c| c as u32 + 1).collect()
            } else {
                vec![clicked_column0 as u32 + 1]
            };
        let end_row = self
            .spreadsheet
            .active_sheet_overview()
            .and_then(|sheet| sheet.used_range)
            .map(|range| range.end.row)
            .unwrap_or(1)
            .max(1);
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let epoch = self.spreadsheet.epoch;
        self.rt.spawn(async move {
            let mut widths = Vec::new();
            let mut error = None;
            for column in columns {
                let range = rain_core::CellRange {
                    start: rain_core::CellRef::new(1, column),
                    end: rain_core::CellRef::new(end_row, column),
                };
                let mut from = None;
                let mut widest = 0u32;
                let mut pages = 0usize;
                loop {
                    pages += 1;
                    if pages > 100 {
                        break;
                    }
                    match client
                        .read_spreadsheet_cells(&path, Some(&sheet), Some(range), from, Some(2000))
                        .await
                    {
                        Ok(page) => {
                            for cell in &page.cells {
                                widest = widest.max(measure_cell_width(&cell.displayed));
                            }
                            match page.next {
                                Some(next) => from = Some(next),
                                None => break,
                            }
                        }
                        Err(err) => {
                            error = Some(err);
                            break;
                        }
                    }
                }
                if error.is_some() {
                    break;
                }
                let width = if widest == 0 {
                    crate::spreadsheet::DEFAULT_COL_WIDTH as u32
                } else {
                    widest.clamp(rain_core::MIN_COLUMN_WIDTH, 320)
                };
                widths.push((column, width));
            }
            let _ = tx.send(AppMsg::SpreadsheetFitColumns {
                path,
                epoch,
                sheet,
                widths: error.map_or(Ok(widths), Err),
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub(crate) fn apply_spreadsheet_fit(
        &mut self,
        path: SpreadsheetPath,
        epoch: u64,
        sheet: String,
        widths: Result<Vec<(u32, u32)>, ClientError>,
    ) {
        if self.spreadsheet.path.as_ref() != Some(&path)
            || self.spreadsheet.epoch != epoch
            || self.spreadsheet.active_sheet_name() != Some(sheet.as_str())
        {
            return;
        }
        match widths {
            Ok(widths) if !widths.is_empty() => {
                let changes = widths
                    .into_iter()
                    .map(|(column, width)| rain_core::ColumnWidth {
                        column,
                        width: Some(width),
                    })
                    .collect();
                self.enqueue_sheet_ops(
                    path,
                    vec![EditOp::SetColumnWidths {
                        sheet,
                        widths: changes,
                        restore: None,
                    }],
                );
            }
            Err(error) => {
                self.set_edit_notice(format!("Could not fit column: {error}"));
            }
            _ => {}
        }
    }

    pub fn confirm_sheet_kept_warning(&mut self, tx: &mut Tx) {
        let Some(warning) = self.spreadsheet.edit.kept_warning.take() else {
            return;
        };
        match warning.action {
            KeptAction::Edit => {
                self.spreadsheet.edit.edit_base_rev = warning.base_rev;
                self.spreadsheet.edit.mode = EditMode::Edit;
                self.spreadsheet.edit.origin = EditOrigin::Cell;
                if !warning.append_text.is_empty() {
                    let mut combined = self.spreadsheet.edit.buffer.text.clone();
                    combined.push_str(&warning.append_text);
                    self.spreadsheet.edit.set_both_buffers(&combined, false);
                }
                let len = self.spreadsheet.edit.buffer.text.len();
                self.spreadsheet.edit.buffer.set_caret(len);
                self.spreadsheet.edit.formula_buffer.set_caret(len);
                self.focus_sheet_editor(tx);
            }
            KeptAction::Replace { text } => {
                self.spreadsheet.edit.edit_base_rev = warning.base_rev;
                self.spreadsheet.edit.set_both_buffers(&text, false);
                let len = text.len();
                self.spreadsheet.edit.buffer.set_caret(len);
                self.spreadsheet.edit.formula_buffer.set_caret(len);
                self.spreadsheet.edit.mode = EditMode::Replace;
                self.spreadsheet.edit.origin = EditOrigin::Cell;
                self.focus_sheet_editor(tx);
            }
            KeptAction::Clear { cells } => {
                self.spreadsheet.edit.mode = EditMode::Select;
                self.enqueue_clear_cells(warning.path, cells, warning.base_rev);
                self.focus_sheet_editor(tx);
            }
        }
    }

    pub fn cancel_sheet_kept_warning(&mut self, tx: &mut Tx) {
        if self.spreadsheet.edit.kept_warning.take().is_some() {
            self.restore_select_buffer();
            self.focus_sheet_editor(tx);
        }
    }

    pub fn handle_sheet_key_preview(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.active_view != ActiveView::Spreadsheet {
            return false;
        }
        if self.spreadsheet.sort_dialog.is_some() {
            return self.handle_sort_dialog_key(ev, tx);
        }
        if self.spreadsheet.filters.panel.is_some() {
            if ev.key == Key::Escape {
                self.close_filter_panel(tx);
                return true;
            }
            return false;
        }
        if self.spreadsheet.condfmt.open {
            if ev.key == Key::Escape {
                self.close_condfmt_panel(tx);
                return true;
            }
            if !ev.mods.cmd {
                return false;
            }
        }
        if self.spreadsheet.filters.pending_hidden.is_some() && ev.key == Key::Escape {
            self.cancel_hidden_edit(tx);
            return true;
        }
        if self.spreadsheet.chart_ui.open {
            if ev.key == Key::Escape {
                self.close_sheet_chart_popover(tx);
                return true;
            }
            return false;
        }
        if self.handle_sheet_menu_key(ev, tx) {
            return true;
        }
        if crate::ui::spreadsheet_toolbar::handle_menu_key(self, &ev.key, tx) {
            return true;
        }
        if self.spreadsheet.chrome.rename.is_some()
            || self.spreadsheet.chrome.focused_tab.is_some()
            || self.spreadsheet.chrome.add_focused
        {
            return false;
        }
        if (matches!(&ev.key, Key::ContextMenu)
            || (matches!(&ev.key, Key::Function(10)) && ev.mods.shift))
            && self.spreadsheet.edit.mode == EditMode::Select
            && self.spreadsheet.chrome.focused_tab.is_none()
        {
            self.open_selection_menu_keyboard(tx);
            return true;
        }
        if ev.key == Key::Function(6) {
            tx.focus_when_shown("sheet-tool-bold", false);
            return true;
        }
        if self.spreadsheet.toolbar.focused {
            if ev.key == Key::Escape && self.spreadsheet.toolbar.menu.is_none() {
                self.spreadsheet.toolbar.focused = false;
                tx.focus_when_shown(SHEET_GRID_KEY, false);
                return true;
            }
            return false;
        }
        if ev.key == Key::Escape
            && self.spreadsheet.edit.mode == EditMode::Select
            && self.spreadsheet.edit.kept_warning.is_none()
            && self.spreadsheet.edit.pending_load.is_none()
        {
            self.clear_sheet_clipboard();
            tx.focus_when_shown(SHEET_GRID_KEY, false);
            return true;
        }
        if self.spreadsheet.edit.kept_warning.is_some() {
            if ev.key == Key::Escape {
                self.cancel_sheet_kept_warning(tx);
            }
            return true;
        }
        if self.spreadsheet.edit.pending_load.is_some() {
            return self.handle_pending_load_key(ev, tx);
        }
        if !self.spreadsheet.edit.replaying_kept
            && (self.spreadsheet.edit.kept_paste_wait.is_some()
                || !self.spreadsheet.edit.kept_input.is_empty()
                || self.spreadsheet.clipboard.paste_reads_pending > 0)
        {
            let _ = self.push_kept_sheet_input(KeptSheetInput::Key(ev.clone()));
            return true;
        }
        let mode = self.spreadsheet.edit.mode;
        if mode == EditMode::Select {
            match &ev.key {
                Key::Enter | Key::Function(2) => {
                    if self.begin_sheet_edit_current() {
                        self.focus_sheet_editor(tx);
                    }
                    return true;
                }
                Key::Backspace | Key::Delete => {
                    self.clear_sheet_selection();
                    return true;
                }
                Key::Text(text) if !ev.mods.cmd => {
                    let text = text.clone();
                    self.start_replace_with_text(text);
                    if self.spreadsheet.edit.mode != EditMode::Select {
                        self.focus_sheet_editor(tx);
                    }
                    return true;
                }
                _ => {}
            }
            if let Some(c) = command_letter(ev)
                && !ev.mods.shift
            {
                match c {
                    'c' => {
                        self.start_sheet_copy(false, tx);
                        return true;
                    }
                    'x' => {
                        self.start_sheet_copy(true, tx);
                        return true;
                    }
                    'v' => {
                        self.request_sheet_paste(tx);
                        return true;
                    }
                    'd' => {
                        self.fill_selection_shortcut(true, tx);
                        return true;
                    }
                    'r' => {
                        self.fill_selection_shortcut(false, tx);
                        return true;
                    }
                    _ => {}
                }
            }
            if let Some(c) = command_letter(ev)
                && matches!(c, 'b' | 'i' | 'u')
            {
                crate::ui::spreadsheet_toolbar::handle_format_shortcut(self, c, tx);
                return true;
            }
            if let Some(c) = command_letter(ev)
                && c == 'z'
            {
                self.request_sheet_history(ev.mods.shift);
                return true;
            }
            return false;
        }
        if let Some(c) = command_letter(ev)
            && matches!(c, 'b' | 'i' | 'u')
        {
            crate::ui::spreadsheet_toolbar::handle_format_shortcut(self, c, tx);
            return true;
        }
        if let Some(handled) = self.handle_pick_key_preview(ev, tx) {
            return handled;
        }
        match &ev.key {
            Key::Enter => {
                let dr = if ev.mods.shift { -1 } else { 1 };
                self.commit_sheet_edit_and_move(dr, 0, tx);
                true
            }
            Key::Tab => {
                let dc = if ev.mods.shift { -1 } else { 1 };
                self.commit_sheet_edit_and_move(0, dc, tx);
                true
            }
            Key::Escape => {
                self.cancel_sheet_edit(tx);
                true
            }
            Key::Left | Key::Right | Key::Up | Key::Down if mode == EditMode::Replace => {
                let (dr, dc) = match ev.key {
                    Key::Left => (0, -1),
                    Key::Right => (0, 1),
                    Key::Up => (-1, 0),
                    Key::Down => (1, 0),
                    _ => (0, 0),
                };
                self.commit_sheet_edit_and_move(dr, dc, tx);
                true
            }
            _ => false,
        }
    }

    pub fn request_sheet_history(&mut self, redo: bool) {
        let waiting = self.spreadsheet.edit.pending_load.is_some()
            || (!self.spreadsheet.edit.replaying_kept
                && (!self.spreadsheet.edit.kept_input.is_empty()
                    || self.spreadsheet.edit.kept_paste_wait.is_some()));
        if waiting {
            let _ = self.push_kept_sheet_input(KeptSheetInput::History { redo });
            return;
        }
        self.process_sheet_history(redo);
    }

    pub(crate) fn process_sheet_history(&mut self, redo: bool) {
        self.sync_sheet_region();
        if self.spreadsheet.edit.mode != EditMode::Select {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        if self.spreadsheet.clipboard.paste_reads_pending > 0
            || !self.spreadsheet.clipboard.pending_pastes.is_empty()
            || !self.spreadsheet.clipboard.deferred_history.is_empty()
        {
            self.spreadsheet
                .clipboard
                .deferred_history
                .push_back((path, redo));
            return;
        }
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::HistoryRequest { path, redo });
        self.pump_sheet_edits();
    }

    pub(crate) fn sheet_base_rev(&self, path: &SpreadsheetPath) -> Option<SpreadsheetRevision> {
        self.spreadsheet
            .edit
            .base_revs
            .get(path)
            .copied()
            .or_else(|| {
                (self.spreadsheet.path.as_ref() == Some(path))
                    .then_some(self.spreadsheet.rev)
                    .flatten()
            })
    }

    fn spawn_sheet_edit(&mut self, entry: PendingEdit, batch: EditBatch) {
        let id = entry.id;
        let path = entry.path.clone();
        self.spreadsheet.edit.in_flight = Some(InFlightEdit {
            entry,
            batch: batch.clone(),
            sent_path: path.clone(),
        });
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.edit_spreadsheet(&path, &batch).await;
            let _ = tx.send(AppMsg::SpreadsheetEditReply { path, id, result });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Sends queued edits in order; only one batch is in flight and history waits for its stack.
    pub fn pump_sheet_edits(&mut self) {
        loop {
            if self.spreadsheet.edit.in_flight.is_some()
                || self.spreadsheet.edit.pending_conflict_check.is_some()
            {
                return;
            }
            let Some(item) = self.spreadsheet.edit.queue.pop_front() else {
                return;
            };
            let entry = match item {
                QueueItem::HistoryRequest { path, redo } => {
                    let batch =
                        self.spreadsheet
                            .edit
                            .histories
                            .get_mut(&path)
                            .and_then(|history| {
                                if redo {
                                    history.redo.pop()
                                } else {
                                    history.undo.pop()
                                }
                            });
                    let Some(batch) = batch else {
                        continue;
                    };
                    if self.spreadsheet.path.as_ref() == Some(&path) {
                        self.spreadsheet.apply_optimistic_ops(&batch.ops);
                    }
                    let id = self.spreadsheet.edit.next_id();
                    PendingEdit {
                        id,
                        path,
                        purpose: if redo {
                            EditPurpose::Redo
                        } else {
                            EditPurpose::Undo
                        },
                        cells: Vec::new(),
                        ops: Vec::new(),
                        batch: Some(batch),
                        base_rev: None,
                    }
                }
                QueueItem::Edit(entry) => entry,
            };
            let mut batch = match entry.batch.clone() {
                Some(batch) => batch,
                None => {
                    let Some(base_rev) =
                        entry.base_rev.or_else(|| self.sheet_base_rev(&entry.path))
                    else {
                        self.spreadsheet
                            .edit
                            .queue
                            .push_front(QueueItem::Edit(entry));
                        return;
                    };
                    let mut ops = Vec::new();
                    if !entry.cells.is_empty() {
                        let Some(cell_batch) = build_user_batch(base_rev, &entry.cells) else {
                            continue;
                        };
                        ops.extend(cell_batch.ops);
                    }
                    ops.extend(entry.ops.clone());
                    if ops.is_empty() {
                        continue;
                    }
                    EditBatch {
                        base_rev,
                        ops,
                        allow_changed_results: false,
                        origin: None,
                    }
                }
            };
            batch.origin = Some(self.spreadsheet.edit.window_origin.clone());
            if !crate::sheet_clipboard::ops_contain_cut_paste(&batch.ops) {
                self.cancel_sheet_cut();
            }
            self.spawn_sheet_edit(entry, batch);
            return;
        }
    }

    fn apply_sheet_conflict_result(
        &mut self,
        path: SpreadsheetPath,
        mut entry: PendingEdit,
        sent_batch: EditBatch,
        current_rev: SpreadsheetRevision,
        cells: Vec<SheetCellRef>,
    ) {
        let reply_purpose = entry.purpose;
        let conflicted: HashSet<SheetCellRef> = cells.iter().cloned().collect();
        let mut ranges = Vec::new();
        match entry.purpose {
            EditPurpose::User => {
                if entry.cells.is_empty() && !entry.ops.is_empty() {
                    self.spreadsheet.edit.notice = Some(
                        "That change was not applied because rows, columns or Sheets changed since you saw it."
                            .to_owned(),
                    );
                    if self.spreadsheet.path.as_ref() == Some(&path) {
                        self.spreadsheet.refresh_overview_now();
                    }
                }
                let mut conflicted_cells = Vec::new();
                let mut remaining = Vec::new();
                let cells_to_split = std::mem::take(&mut entry.cells);
                for cell in cells_to_split {
                    let key = SheetCellRef {
                        sheet: cell.sheet.clone(),
                        cell: cell.cell,
                    };
                    if conflicted.is_empty() || conflicted.contains(&key) {
                        conflicted_cells.push(cell);
                    } else {
                        remaining.push(cell);
                    }
                }
                for cell in conflicted_cells {
                    let conflict_id = self.spreadsheet.edit.next_id();
                    let overlay = self
                        .spreadsheet
                        .edit
                        .overlay_mut(&path, &cell.sheet, cell.cell);
                    overlay.owner = conflict_id;
                    overlay.raw = cell.raw.clone();
                    overlay.typed = cell.typed.clone();
                    overlay.kind = OverlayKind::Conflict;
                    self.spreadsheet.edit.conflicts.push(CellConflict {
                        id: conflict_id,
                        path: path.clone(),
                        sheet: cell.sheet.clone(),
                        cell: cell.cell,
                        raw: cell.raw,
                        typed: cell.typed,
                        base_rev: current_rev,
                        deleted: false,
                    });
                    ranges.push(ChangedRange {
                        sheet: cell.sheet,
                        range: CellRange {
                            start: cell.cell,
                            end: cell.cell,
                        },
                    });
                }
                if !remaining.is_empty() {
                    let mut retry = entry;
                    retry.cells = remaining;
                    retry.base_rev = Some(current_rev);
                    self.spreadsheet
                        .edit
                        .queue
                        .push_front(QueueItem::Edit(retry));
                }
            }
            EditPurpose::Undo | EditPurpose::Redo => {
                let names: Vec<String> = cells
                    .iter()
                    .map(|c| format!("{}!{}", c.sheet, c.cell.to_a1()))
                    .collect();
                let label = if names.is_empty() {
                    "That change".to_owned()
                } else {
                    names.join(", ")
                };
                self.spreadsheet.edit.notice =
                    Some(format!("{label} changed by someone else; left alone."));
                if cells.is_empty()
                    && !sent_batch.ops.is_empty()
                    && self.spreadsheet.path.as_ref() == Some(&path)
                {
                    self.spreadsheet.refresh_overview_now();
                }
                let filtered = filter_conflicted_ops(&sent_batch.ops, &conflicted);
                if filtered.is_empty() || sent_batch.requires_full_reindex() || cells.is_empty() {
                    // Nothing safe could be undone; leave the changed cells alone.
                } else {
                    let mut retry = entry;
                    retry.batch = Some(EditBatch {
                        base_rev: current_rev,
                        ops: filtered,
                        allow_changed_results: sent_batch.allow_changed_results,
                        origin: None,
                    });
                    retry.base_rev = Some(current_rev);
                    self.spreadsheet
                        .edit
                        .queue
                        .push_front(QueueItem::Edit(retry));
                }
                for c in &cells {
                    ranges.push(ChangedRange {
                        sheet: c.sheet.clone(),
                        range: CellRange {
                            start: c.cell,
                            end: c.cell,
                        },
                    });
                }
            }
        }
        if self.spreadsheet.path.as_ref() == Some(&path) && !ranges.is_empty() {
            self.spreadsheet
                .apply_sheet_edit_refresh(current_rev, &ranges);
        }
        if reply_purpose == EditPurpose::User
            && self.spreadsheet.path.as_ref() == Some(&path)
            && self.spreadsheet.edit.mode == EditMode::Select
            && self.spreadsheet.edit.queue.is_empty()
            && self.spreadsheet.edit.failed_edit.is_none()
            && let Some(conflict) = self
                .spreadsheet
                .edit
                .conflicts
                .iter()
                .find(|c| {
                    c.path == path
                        && cells
                            .iter()
                            .any(|cell| cell.sheet == c.sheet && cell.cell == c.cell)
                })
                .cloned()
        {
            if let Some(index) = self.spreadsheet.overview.as_ref().and_then(|overview| {
                overview
                    .sheets
                    .iter()
                    .position(|sheet| sheet.name == conflict.sheet)
            }) && index != self.spreadsheet.active_sheet
            {
                self.spreadsheet.set_active_sheet(index);
            }
            let row = conflict.cell.row.saturating_sub(1) as usize;
            let col = conflict.cell.column.saturating_sub(1) as usize;
            self.spreadsheet
                .set_selection(GridSelection::single(row, col));
            self.spreadsheet.sync_edit_to_selection();
        }
    }

    pub(crate) fn apply_sheet_edit_reply(
        &mut self,
        path: SpreadsheetPath,
        id: u64,
        result: Result<EditSpreadsheetResponse, ClientError>,
    ) {
        let Some(in_flight) = self.spreadsheet.edit.in_flight.take() else {
            return;
        };
        if in_flight.entry.id != id || (in_flight.entry.path != path && in_flight.sent_path != path)
        {
            self.spreadsheet.edit.in_flight = Some(in_flight);
            return;
        }
        let sent_path = in_flight.sent_path;
        let mut entry = in_flight.entry;
        let path = entry.path.clone();
        let sent_batch = in_flight.batch;
        match result {
            Ok(response) => {
                self.apply_sheet_revision(
                    &path,
                    response.rev,
                    &response.changed_ranges,
                    response.structure.as_ref(),
                );
                if self.spreadsheet.path.as_ref() == Some(&path) {
                    self.spreadsheet.chrome.result_refusal = None;
                    self.spreadsheet.sheet_notice = None;
                }
                match entry.purpose {
                    EditPurpose::User => {
                        if crate::sheet_clipboard::ops_contain_cut_paste(&sent_batch.ops) {
                            self.spreadsheet.clipboard.active = None;
                        }
                        for cell in &entry.cells {
                            self.spreadsheet.edit.remove_overlay_owned(
                                &path,
                                &cell.sheet,
                                cell.cell,
                                entry.id,
                            );
                        }
                        let history = self
                            .spreadsheet
                            .edit
                            .histories
                            .entry(path.clone())
                            .or_default();
                        history.undo.push(response.reverse.clone());
                        if history.undo.len() > MAX_UNDO_ENTRIES {
                            history.undo.remove(0);
                        }
                        history.redo.clear();
                    }
                    EditPurpose::Undo => {
                        let history = self
                            .spreadsheet
                            .edit
                            .histories
                            .entry(path.clone())
                            .or_default();
                        history.redo.push(response.reverse.clone());
                    }
                    EditPurpose::Redo => {
                        let history = self
                            .spreadsheet
                            .edit
                            .histories
                            .entry(path.clone())
                            .or_default();
                        history.undo.push(response.reverse.clone());
                        if history.undo.len() > MAX_UNDO_ENTRIES {
                            history.undo.remove(0);
                        }
                    }
                }
                if self.spreadsheet.path.as_ref() == Some(&path) {
                    self.spreadsheet.apply_sheet_edit_response(&response);
                    if matches!(entry.purpose, EditPurpose::Undo | EditPurpose::Redo) {
                        let touched = sent_batch.touched_cells();
                        if !touched.is_empty() {
                            self.spreadsheet.edit.pending_reveal = Some((path.clone(), touched));
                        } else if let Some(sheet) = history_focus_sheet(&sent_batch.ops) {
                            self.spreadsheet.chrome.pending_history_sheet =
                                Some((path.clone(), sheet));
                        }
                    }
                    let deleted_sheet = sent_batch.ops.iter().find_map(|op| match op {
                        EditOp::DeleteSheet { sheet, .. } => Some(sheet.clone()),
                        _ => None,
                    });
                    if let Some(deleted) = deleted_sheet {
                        let ref_errors = response
                            .new_errors
                            .iter()
                            .filter(|error| error.error == "#REF!")
                            .count();
                        if ref_errors > 0 {
                            self.spreadsheet.sheet_notice = Some(format!(
                                "Deleted Sheet \"{deleted}\". {ref_errors} formula{} in other Sheets point at it and now show #REF!. Undo restores it.",
                                if ref_errors == 1 { "" } else { "s" }
                            ));
                        }
                    }
                    if matches!(entry.purpose, EditPurpose::User)
                        && let Some(circular) = response
                            .new_errors
                            .iter()
                            .find(|error| error.error == "#CIRC!")
                    {
                        self.spreadsheet.sheet_notice = Some(format!(
                            "Circular reference: {}!{} refers to itself. Change the reference to another cell or undo.",
                            circular.sheet,
                            circular.cell.to_a1()
                        ));
                    }
                }
                self.spreadsheet.edit.failure = None;
                self.spreadsheet.edit.failed_path = None;
            }
            Err(ClientError::ResultChangeRefused {
                message,
                changes,
                total,
            }) if entry.purpose == EditPurpose::User
                && is_structural_entry(&entry, &sent_batch) =>
            {
                self.clear_pending_add_for_ops(&sent_batch.ops);
                let apply_label = result_refusal_label(&sent_batch.ops);
                self.spreadsheet.chrome.result_refusal =
                    Some(crate::sheet_actions::SheetResultRefusal {
                        path: path.clone(),
                        entry,
                        batch: sent_batch,
                        message,
                        changes,
                        total,
                        apply_label,
                    });
                self.spreadsheet.edit.notice = None;
            }
            Err(ClientError::BadRequest(message))
                if entry.purpose == EditPurpose::User
                    && is_structural_entry(&entry, &sent_batch) =>
            {
                self.clear_pending_add_for_ops(&sent_batch.ops);
                self.spreadsheet.edit.notice =
                    Some(crate::sheet_actions::friendly_edit_refusal(&message));
            }
            Err(ClientError::Server {
                status: 413,
                message,
            }) if entry.purpose == EditPurpose::User
                && is_structural_entry(&entry, &sent_batch) =>
            {
                self.clear_pending_add_for_ops(&sent_batch.ops);
                let _ = message;
                self.spreadsheet.edit.notice = Some(crate::sheet_actions::friendly_edit_refusal(
                    "edit batch body is over the limit",
                ));
            }
            Err(ClientError::SpreadsheetConflict {
                current_rev,
                reason,
                ..
            }) if entry.purpose == EditPurpose::User
                && is_structural_entry(&entry, &sent_batch) =>
            {
                self.clear_pending_add_for_ops(&sent_batch.ops);
                self.spreadsheet
                    .edit
                    .base_revs
                    .insert(path.clone(), current_rev);
                if self.spreadsheet.path.as_ref() == Some(&path) {
                    if self.spreadsheet.rev.is_none_or(|rev| rev.0 < current_rev.0) {
                        self.spreadsheet.rev = Some(current_rev);
                    }
                    self.spreadsheet.apply_updated_event(current_rev, &[], None);
                    self.spreadsheet.refresh_overview_now();
                }
                self.spreadsheet.edit.notice =
                    Some(crate::sheet_actions::friendly_edit_refusal(&reason));
            }
            Err(ClientError::SpreadsheetConflict {
                current_rev, cells, ..
            }) => {
                self.spreadsheet
                    .edit
                    .base_revs
                    .insert(path.clone(), current_rev);
                if self.spreadsheet.path.as_ref() == Some(&path)
                    && self.spreadsheet.rev.is_none_or(|rev| rev.0 < current_rev.0)
                {
                    self.spreadsheet.rev = Some(current_rev);
                }
                if entry.purpose == EditPurpose::User && !cells.is_empty() {
                    let id = entry.id;
                    self.spreadsheet.edit.pending_conflict_check = Some(id);
                    let client = self.client.clone();
                    let tx = self.msg_tx.clone();
                    let waker = self.waker.clone();
                    let path_for_task = path.clone();
                    let cells_for_task = cells.clone();
                    self.rt.spawn(async move {
                        let mut fetched: Vec<(String, CellRef, Option<rain_core::SheetCell>)> =
                            Vec::new();
                        let mut error = None;
                        for wanted in &cells_for_task {
                            let range = CellRange {
                                start: wanted.cell,
                                end: wanted.cell,
                            };
                            match client
                                .read_spreadsheet_cells(
                                    &path_for_task,
                                    Some(&wanted.sheet),
                                    Some(range),
                                    None,
                                    Some(1),
                                )
                                .await
                            {
                                Ok(result) => {
                                    let cell = result
                                        .cells
                                        .into_iter()
                                        .find(|cell| cell.cell == wanted.cell);
                                    fetched.push((wanted.sheet.clone(), wanted.cell, cell));
                                }
                                Err(err) => {
                                    error = Some(err);
                                    break;
                                }
                            }
                        }
                        let _ = tx.send(AppMsg::SpreadsheetConflictChecked(
                            crate::spreadsheet_edit::SheetConflictCheck {
                                path: path_for_task,
                                id,
                                entry,
                                sent_batch,
                                current_rev,
                                cells: cells_for_task,
                                fetched,
                                error,
                            },
                        ));
                        if let Some(w) = waker {
                            w();
                        }
                    });
                } else {
                    self.apply_sheet_conflict_result(path, entry, sent_batch, current_rev, cells);
                }
            }
            Err(ClientError::BadRequest(message))
                if entry.purpose == EditPurpose::User
                    && crate::sheet_clipboard::ops_are_clipboard(&sent_batch.ops) =>
            {
                if crate::sheet_clipboard::ops_contain_cut_paste(&sent_batch.ops) {
                    self.spreadsheet.clipboard.active = None;
                }
                self.spreadsheet.edit.notice = Some(message);
            }
            Err(ClientError::NotFound(_)) if path != sent_path => {
                // The file was renamed before this request reached the server, so
                // it never applied; send it once more to the new path.
                entry.batch = Some(EditBatch {
                    base_rev: sent_batch.base_rev,
                    ops: sent_batch.ops.clone(),
                    allow_changed_results: sent_batch.allow_changed_results,
                    origin: sent_batch.origin.clone(),
                });
                entry.base_rev = Some(sent_batch.base_rev);
                self.spreadsheet
                    .edit
                    .queue
                    .push_front(QueueItem::Edit(entry));
            }
            Err(error) if matches!(error, ClientError::NotFound(_)) => {
                let message = format!("Could not save: {error}");
                let failed_id = entry.id;
                self.spreadsheet
                    .edit
                    .add_failed_edit(path.clone(), message, entry);
                self.spreadsheet
                    .edit
                    .retry_failed_on_rename
                    .insert(failed_id);
            }
            Err(error) => {
                let message = format!("Could not save: {error}");
                let refocus = if self.spreadsheet.path.as_ref() == Some(&path)
                    && self.spreadsheet.edit.mode == EditMode::Select
                    && self.spreadsheet.edit.queue.is_empty()
                {
                    if entry.purpose == EditPurpose::User {
                        entry
                            .cells
                            .first()
                            .map(|cell| (cell.sheet.clone(), cell.cell))
                    } else {
                        None
                    }
                } else {
                    None
                };
                self.spreadsheet
                    .edit
                    .add_failed_edit(path.clone(), message, entry);
                if let Some((sheet, cell)) = refocus {
                    if let Some(index) =
                        self.spreadsheet.overview.as_ref().and_then(|overview| {
                            overview.sheets.iter().position(|s| s.name == sheet)
                        })
                        && index != self.spreadsheet.active_sheet
                    {
                        self.spreadsheet.set_active_sheet(index);
                    }
                    let row = cell.row.saturating_sub(1) as usize;
                    let col = cell.column.saturating_sub(1) as usize;
                    self.spreadsheet
                        .set_selection(GridSelection::single(row, col));
                    self.spreadsheet.sync_edit_to_selection();
                }
            }
        }
        self.pump_sheet_edits();
    }

    pub(crate) fn apply_sheet_conflict_checked(
        &mut self,
        check: crate::spreadsheet_edit::SheetConflictCheck,
    ) {
        let crate::spreadsheet_edit::SheetConflictCheck {
            path,
            id,
            entry,
            sent_batch,
            current_rev,
            cells,
            fetched,
            error,
        } = check;
        if self.spreadsheet.edit.pending_conflict_check == Some(id) {
            self.spreadsheet.edit.pending_conflict_check = None;
        }
        if error.is_some() {
            self.apply_sheet_conflict_result(path, entry, sent_batch, current_rev, cells);
            self.pump_sheet_edits();
            return;
        }
        let conflicted: HashSet<SheetCellRef> = cells.iter().cloned().collect();
        let mut all_equal = !cells.is_empty();
        for wanted in &cells {
            let Some(pending) = entry
                .cells
                .iter()
                .find(|cell| cell.sheet == wanted.sheet && cell.cell == wanted.cell)
            else {
                all_equal = false;
                break;
            };
            let expected = if pending.typed.is_empty() {
                None
            } else {
                parse_typed_cell(&pending.typed)
            };
            let actual = fetched
                .iter()
                .find(|(sheet, cell, _)| sheet == &wanted.sheet && cell == &wanted.cell)
                .and_then(|(_, _, cell)| cell.as_ref())
                .map(|cell| cell.contents.clone());
            if actual != expected {
                all_equal = false;
                break;
            }
        }
        if !all_equal {
            self.apply_sheet_conflict_result(path, entry, sent_batch, current_rev, cells);
            self.pump_sheet_edits();
            return;
        }
        // A lost reply already applied this edit; matching server contents mean it is saved.
        for cell in &entry.cells {
            self.spreadsheet
                .edit
                .remove_overlay_owned(&path, &cell.sheet, cell.cell, entry.id);
        }
        if self.spreadsheet.path.as_ref() == Some(&path) {
            for (sheet, cell, fetched_cell) in fetched {
                if self.spreadsheet.active_sheet_name() == Some(sheet.as_str()) {
                    match fetched_cell {
                        Some(cell_data) => {
                            self.spreadsheet.cells.insert(cell, cell_data);
                        }
                        None => {
                            self.spreadsheet.cells.remove(&cell);
                        }
                    }
                }
            }
            if self.spreadsheet.rev.is_none_or(|rev| rev.0 < current_rev.0) {
                self.spreadsheet.rev = Some(current_rev);
            }
        }
        self.spreadsheet
            .edit
            .base_revs
            .insert(path.clone(), current_rev);
        let remaining: Vec<PendingCell> = entry
            .cells
            .iter()
            .filter(|cell| {
                !conflicted.contains(&SheetCellRef {
                    sheet: cell.sheet.clone(),
                    cell: cell.cell,
                })
            })
            .cloned()
            .collect();
        if !remaining.is_empty() {
            let mut retry = entry;
            retry.cells = remaining;
            retry.id = self.spreadsheet.edit.next_id();
            retry.base_rev = Some(current_rev);
            self.spreadsheet
                .edit
                .queue
                .push_front(QueueItem::Edit(retry));
        }
        self.spreadsheet.edit.failure = None;
        self.spreadsheet.edit.failed_path = None;
        self.pump_sheet_edits();
    }

    /// Retries edits that failed only because their file was renamed under them.
    pub(crate) fn retry_failed_edits_after_rename(&mut self, path: &SpreadsheetPath) {
        let mut to_retry = Vec::new();
        if let Some(entries) = self.spreadsheet.edit.failed_edits.get_mut(path) {
            let mut kept = Vec::new();
            for mut entry in std::mem::take(entries) {
                if self
                    .spreadsheet
                    .edit
                    .retry_failed_on_rename
                    .remove(&entry.id)
                {
                    entry.path = path.clone();
                    to_retry.push(entry);
                } else {
                    kept.push(entry);
                }
            }
            *entries = kept;
        }
        if self
            .spreadsheet
            .edit
            .failed_edits
            .get(path)
            .is_some_and(Vec::is_empty)
        {
            self.spreadsheet.edit.failed_edits.remove(path);
            self.spreadsheet.edit.failure_messages.remove(path);
        }
        self.spreadsheet.edit.sync_failure_compat();
        for entry in to_retry.into_iter().rev() {
            self.spreadsheet
                .edit
                .queue
                .push_front(QueueItem::Edit(entry));
        }
        if !self.spreadsheet.edit.queue.is_empty() {
            self.pump_sheet_edits();
        }
    }

    pub fn retry_failed_sheet_save(&mut self, tx: &mut Tx) {
        self.focus_sheet_editor(tx);
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let entries = self.spreadsheet.edit.take_failed_edits_for(&path);
        if entries.is_empty() {
            return;
        }
        for entry in entries.into_iter().rev() {
            self.spreadsheet
                .edit
                .queue
                .push_front(QueueItem::Edit(entry));
        }
        self.pump_sheet_edits();
    }

    pub fn discard_failed_sheet_save(&mut self, tx: &mut Tx) {
        self.focus_sheet_editor(tx);
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let entries = self.spreadsheet.edit.take_failed_edits_for(&path);
        let mut discarded_ops = false;
        for entry in entries {
            if entry.purpose == EditPurpose::User {
                if !entry.ops.is_empty() {
                    discarded_ops = true;
                }
                for cell in &entry.cells {
                    self.spreadsheet.edit.remove_overlay_owned(
                        &path,
                        &cell.sheet,
                        cell.cell,
                        entry.id,
                    );
                }
            }
        }
        if discarded_ops && self.spreadsheet.path.as_ref() == Some(&path) {
            self.spreadsheet.refresh_overview_now();
        }
        self.spreadsheet.sync_edit_to_selection();
    }

    /// Retries every failed edit after the connection returns.
    pub fn retry_all_failed_sheet_edits(&mut self) {
        let all = self.spreadsheet.edit.take_all_failed_edits();
        if all.is_empty() {
            return;
        }
        for (_, entries) in all {
            for entry in entries.into_iter().rev() {
                self.spreadsheet
                    .edit
                    .queue
                    .push_front(QueueItem::Edit(entry));
            }
        }
        self.pump_sheet_edits();
    }

    pub fn resolve_sheet_conflict_keep(&mut self, id: u64, tx: &mut Tx) {
        self.focus_sheet_editor(tx);
        let Some(pos) = self
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .position(|c| c.id == id)
        else {
            return;
        };
        if self.spreadsheet.edit.conflicts[pos].deleted {
            let address = self.spreadsheet.edit.conflicts[pos].cell.to_a1();
            self.spreadsheet.edit.notice = Some(format!(
                "{address} was deleted elsewhere; your text is kept and not saved."
            ));
            return;
        }
        let conflict = self.spreadsheet.edit.conflicts.remove(pos);
        let path = conflict.path.clone();
        let entry_id = self.spreadsheet.edit.next_id();
        let overlay = self
            .spreadsheet
            .edit
            .overlay_mut(&path, &conflict.sheet, conflict.cell);
        overlay.owner = entry_id;
        overlay.raw = conflict.raw.clone();
        overlay.typed = conflict.typed.clone();
        overlay.kind = OverlayKind::Unsaved;
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(PendingEdit {
                id: entry_id,
                path,
                purpose: EditPurpose::User,
                cells: vec![PendingCell {
                    sheet: conflict.sheet,
                    cell: conflict.cell,
                    raw: conflict.raw,
                    typed: conflict.typed,
                }],
                ops: Vec::new(),
                batch: None,
                base_rev: Some(conflict.base_rev),
            }));
        self.spreadsheet.sync_edit_to_selection();
        self.pump_sheet_edits();
    }

    pub fn resolve_sheet_conflict_theirs(&mut self, id: u64, tx: &mut Tx) {
        self.focus_sheet_editor(tx);
        let Some(pos) = self
            .spreadsheet
            .edit
            .conflicts
            .iter()
            .position(|c| c.id == id)
        else {
            return;
        };
        let conflict = self.spreadsheet.edit.conflicts.remove(pos);
        self.spreadsheet.edit.remove_overlay_owned(
            &conflict.path,
            &conflict.sheet,
            conflict.cell,
            conflict.id,
        );
        self.spreadsheet.sync_edit_to_selection();
    }
}

fn is_structural_entry(entry: &PendingEdit, batch: &EditBatch) -> bool {
    entry.cells.is_empty()
        && batch.ops.iter().any(|op| {
            matches!(
                op,
                EditOp::InsertRows { .. }
                    | EditOp::DeleteRows { .. }
                    | EditOp::InsertColumns { .. }
                    | EditOp::DeleteColumns { .. }
                    | EditOp::AddSheet { .. }
                    | EditOp::RenameSheet { .. }
                    | EditOp::MoveSheet { .. }
                    | EditOp::DeleteSheet { .. }
                    | EditOp::Sort { .. }
            )
        })
}

fn result_refusal_label(ops: &[EditOp]) -> String {
    if ops
        .iter()
        .any(|op| matches!(op, EditOp::InsertRows { .. } | EditOp::InsertColumns { .. }))
    {
        "Insert anyway".to_owned()
    } else if ops.iter().any(|op| {
        matches!(
            op,
            EditOp::DeleteRows { .. } | EditOp::DeleteColumns { .. } | EditOp::DeleteSheet { .. }
        )
    }) {
        "Delete anyway".to_owned()
    } else {
        "Apply anyway".to_owned()
    }
}

fn history_focus_sheet(ops: &[EditOp]) -> Option<String> {
    for op in ops {
        match op {
            EditOp::AddSheet { name, .. } | EditOp::RenameSheet { name, .. } => {
                return Some(name.clone());
            }
            EditOp::InsertRows { sheet, .. }
            | EditOp::DeleteRows { sheet, .. }
            | EditOp::InsertColumns { sheet, .. }
            | EditOp::DeleteColumns { sheet, .. }
            | EditOp::MoveSheet { sheet, .. }
            | EditOp::Format { sheet, .. }
            | EditOp::SetColumnWidths { sheet, .. }
            | EditOp::SetCharts { sheet, .. }
            | EditOp::SetFrozen { sheet, .. }
            | EditOp::SetConditionalFormats { sheet, .. }
            | EditOp::Sort { sheet, .. }
            | EditOp::SetCells { sheet, .. }
            | EditOp::ClearCells { sheet, .. } => return Some(sheet.clone()),
            EditOp::Paste { sheet, .. } | EditOp::Fill { sheet, .. } => {
                return Some(sheet.clone());
            }
            EditOp::RestoreCells { restore } => {
                if let Some(first) = restore.sheets.first() {
                    return Some(first.sheet.clone());
                }
            }
            EditOp::DeleteSheet { .. } => {}
        }
    }
    None
}

fn measure_cell_width(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut width = 0.0f32;
    for ch in text.chars() {
        width += match ch {
            '.' | ',' | '\'' | ':' | ' ' => 4.0,
            'm' | 'w' | 'M' | 'W' => 10.5,
            _ => 8.0,
        };
    }
    (width + 14.0).ceil().max(0.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regional_dates_become_iso_and_need_a_year() {
        let us = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        let eu = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
        assert_eq!(normalize_cell_text("12/24/26", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("12/24/2026", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("24.12.2026", &eu), "2026-12-24");
        assert_eq!(normalize_cell_text("2026-12-24", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("Dec 24, 2026", &us), "2026-12-24");
        assert_eq!(normalize_cell_text("24 December 2026", &eu), "2026-12-24");
        assert_eq!(normalize_cell_text("1/2", &us), "1/2");
        assert_eq!(normalize_cell_text("3-4", &us), "3-4");
        assert_eq!(normalize_cell_text("2/30/2026", &us), "2/30/2026");
        assert_eq!(normalize_cell_text("13/24/2026", &us), "13/24/2026");
        assert_eq!(normalize_cell_text("'12/24/26", &us), "'12/24/26");
        assert_eq!(normalize_cell_text("=1/2", &us), "=1/2");
    }

    #[test]
    fn display_text_reads_back_as_the_same_value_in_every_region() {
        let date =
            CellValue::Date(rain_core::SpreadsheetDate::parse("2026-12-24").expect("valid date"));
        let timed = CellValue::Date(
            rain_core::SpreadsheetDate::parse("2026-12-24T10:30:15.5").expect("valid date"),
        );
        let values = [
            CellValue::Text(String::new()),
            CellValue::Text("Name".into()),
            CellValue::Text("12/24/26".into()),
            CellValue::Text("1.234".into()),
            CellValue::Text("1,234".into()),
            CellValue::Text("1.2.26".into()),
            CellValue::Text("TRUE".into()),
            CellValue::Text("'quoted".into()),
            CellValue::Text("=formula".into()),
            CellValue::Text("0123".into()),
            CellValue::Number(0.0),
            CellValue::Number(-0.25),
            CellValue::Number(12.5),
            CellValue::Number(1234.0),
            CellValue::Number(1.234),
            CellValue::Number(1e-7),
            CellValue::Number(1e21),
            CellValue::Bool(true),
            CellValue::Bool(false),
            date,
            timed,
            CellValue::Formula("=SUM(A1:A2)".into()),
            CellValue::Formula("=1,5+2,25".into()),
        ];
        let orders = [DateOrder::Mdy, DateOrder::Dmy, DateOrder::Ymd];
        let marks = [DecimalMark::Dot, DecimalMark::Comma];
        for order in orders {
            for mark in marks {
                let region = SheetRegion::fixed(order, mark);
                for value in &values {
                    let shown = display_cell_text(value, &region);
                    let normalized = normalize_cell_text(&shown, &region);
                    let parsed = parse_typed_cell(&normalized);
                    assert_eq!(
                        parsed.as_ref(),
                        Some(value),
                        "value={value:?} region={region:?} shown={shown:?} normalized={normalized:?}"
                    );
                }
            }
        }
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state
        };
        let pieces = [
            "", "1", "12", "123", "TRUE", "'", "=", "/", ".", ",", "-", "a", " ",
        ];
        for _ in 0..300 {
            let value = match next() % 5 {
                0 => {
                    let sign = if next() % 3 == 0 { -1.0 } else { 1.0 };
                    let whole = (next() % 100_000) as f64;
                    let frac = (next() % 10_000) as f64 / 10_000.0;
                    CellValue::Number(sign * (whole + frac))
                }
                1 => {
                    let mut text = String::new();
                    for _ in 0..(next() % 5) {
                        text.push_str(pieces[(next() as usize) % pieces.len()]);
                    }
                    CellValue::Text(text)
                }
                2 => {
                    let year = 1900 + (next() % 200) as i32;
                    let month = 1 + (next() % 12) as u32;
                    let day = 1 + (next() % 28) as u32;
                    CellValue::Date(
                        rain_core::SpreadsheetDate::parse(&format!(
                            "{year:04}-{month:02}-{day:02}"
                        ))
                        .expect("generated date"),
                    )
                }
                3 => CellValue::Bool(next() % 2 == 0),
                _ => CellValue::Formula(format!("=SUM(A{}:B{})", 1 + next() % 99, 1 + next() % 99)),
            };
            for order in orders {
                for mark in marks {
                    let region = SheetRegion::fixed(order, mark);
                    let shown = display_cell_text(&value, &region);
                    let normalized = normalize_cell_text(&shown, &region);
                    assert_eq!(
                        parse_typed_cell(&normalized).as_ref(),
                        Some(&value),
                        "value={value:?} region={region:?} shown={shown:?} normalized={normalized:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn dot_dates_only_parse_in_comma_decimal_regions() {
        let us = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        let eu = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
        assert_eq!(normalize_cell_text("1.2.26", &us), "1.2.26");
        assert_eq!(
            parse_typed_cell(&normalize_cell_text("1.2.26", &us)),
            Some(CellValue::Text("1.2.26".into()))
        );
        assert_eq!(normalize_cell_text("1.2.26", &eu), "2026-02-01");
    }

    #[test]
    fn regional_decimal_commas_normalize_but_formulas_stay_english() {
        let eu = SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma);
        let us = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        assert_eq!(normalize_cell_text("12,5", &eu), "12.5");
        assert_eq!(normalize_cell_text("1.234,56", &eu), "1234.56");
        assert_eq!(normalize_cell_text("-0,25", &eu), "-0.25");
        assert_eq!(normalize_cell_text("=1,5+2,25", &eu), "=1,5+2,25");
        assert_eq!(normalize_cell_text("1,234", &us), "1234");
        assert_eq!(normalize_cell_text("12,5", &us), "12,5");
        assert_eq!(normalize_cell_text("12,5", &eu), "12.5");
        assert_eq!(normalize_cell_text("'12,5", &eu), "'12,5");
    }
}
