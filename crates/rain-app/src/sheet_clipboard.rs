//! Spreadsheet copy, cut, paste and fill interactions in the app.

use std::collections::{BTreeSet, VecDeque};

use rain_client::ClientError;
use rain_core::{
    CellFormat, CellRange, CellRef, CellValue, ClipboardBlock, ClipboardCell, EditOp, FormatRange,
    RAIN_SHEET_CLIPBOARD_MIME, SpreadsheetPath, decode_tsv, encode_tsv, fill_preview_value,
};
use rune::{ClipboardContent, Drag, Tx};

use crate::app::{AppMsg, RainApp};
use crate::spreadsheet::{
    HEADING_HEIGHT, HEADING_WIDTH, MAX_COLS_USIZE, MAX_ROWS_USIZE, ROW_HEIGHT, SHEET_GRID_KEY,
};
use crate::spreadsheet_edit::{EditMode, display_cell_text, parse_edit_cell_text};
use crate::ui::grid::{GridSelection, viewport_key};

const TSV_EXACT_AREA: u64 = 100_000;

/// One active copy or cut shown with a dashed outline.
#[derive(Clone, Debug)]
pub struct ActiveSheetClipboard {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub range: CellRange,
    pub cut: bool,
}

/// Live fill-handle drag.
#[derive(Clone, Debug)]
pub struct FillDragState {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub source: CellRange,
    pub pointer: (f32, f32),
}

/// Outline and label shown while dragging the fill handle.
#[derive(Clone, Debug)]
pub struct FillPreview {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub source: CellRange,
    pub target: CellRange,
    pub label: String,
}

/// One copy or cut waiting for the window's earlier edits of the Spreadsheet to save.
#[derive(Clone, Debug)]
pub struct PendingCopy {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub range: CellRange,
    pub cut: bool,
}

/// One paste waiting for a copy, with the place selected when it was pressed.
#[derive(Clone, Debug)]
pub struct PendingPaste {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub selection: GridSelection,
}

/// One fill-to-data request waiting for earlier edits and the refreshed overview.
#[derive(Clone, Debug)]
pub struct PendingFillToData {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub source: CellRange,
}

/// Clipboard and fill gesture state owned by the Spreadsheet screen.
#[derive(Default)]
pub struct SheetClipboardState {
    pub active: Option<ActiveSheetClipboard>,
    pub copy_request: Option<(u64, bool)>,
    pub pending_write: Option<ClipboardContent>,
    /// True for one tick after the clipboard write was handed to the runtime.
    pub write_dispatched: bool,
    /// True when a pending paste was cancelled and its notice must survive copy completion.
    pub keep_copy_notice: bool,
    pub pending_copy: Option<PendingCopy>,
    pub pending_pastes: Vec<PendingPaste>,
    /// Clipboard reads still waiting for the system clipboard callback.
    pub paste_reads_pending: usize,
    /// Undo/redo pressed after a paste whose read has not queued yet.
    pub deferred_history: VecDeque<(SpreadsheetPath, bool)>,
    pub pending_fill_to_data: Option<PendingFillToData>,
    pub next_id: u64,
    pub fill_drag: Option<FillDragState>,
    pub fill_preview: Option<FillPreview>,
    pub fill_to_data_request: Option<u64>,
}

impl SheetClipboardState {
    fn next_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    pub(crate) fn cancel_cut(&mut self) {
        if let Some(active) = &mut self.active
            && active.cut
        {
            self.active = None;
        }
    }

    pub(crate) fn cancel_all(&mut self) {
        self.active = None;
        self.fill_drag = None;
        self.fill_preview = None;
    }

    pub(crate) fn clear_gestures(&mut self) {
        self.fill_drag = None;
        self.fill_preview = None;
    }
}

fn range_from_selection(app: &RainApp) -> Option<CellRange> {
    app.spreadsheet.selection_range()
}

fn selection_rect(app: &RainApp) -> Option<(u32, u32, u32, u32)> {
    let (top, bottom, left, right) = app
        .spreadsheet
        .selection
        .bounds(MAX_ROWS_USIZE, MAX_COLS_USIZE);
    Some((
        top as u32 + 1,
        bottom as u32 + 1,
        left as u32 + 1,
        right as u32 + 1,
    ))
}

/// True when a batch performs a cut-and-paste move.
pub(crate) fn ops_contain_cut_paste(ops: &[EditOp]) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            EditOp::Paste { block, .. }
                if block.source.as_ref().is_some_and(|source| source.cut)
        )
    })
}

/// True when a batch is a paste or fill operation.
pub(crate) fn ops_are_clipboard(ops: &[EditOp]) -> bool {
    ops.iter()
        .any(|op| matches!(op, EditOp::Paste { .. } | EditOp::Fill { .. }))
}

impl RainApp {
    /// True until a requested copy has reached the system clipboard.
    fn clipboard_copy_pending(&self) -> bool {
        let clipboard = &self.spreadsheet.clipboard;
        clipboard.pending_copy.is_some()
            || clipboard.copy_request.is_some()
            || clipboard.pending_write.is_some()
            || clipboard.write_dispatched
    }

    fn report_copy_failure(&mut self, base: String) {
        self.spreadsheet.clipboard.pending_copy = None;
        self.spreadsheet.clipboard.keep_copy_notice = false;
        let pasted_waiting = !self.spreadsheet.clipboard.pending_pastes.is_empty();
        self.spreadsheet.clipboard.pending_pastes.clear();
        self.spreadsheet.edit.notice = Some(if pasted_waiting {
            format!("Nothing was pasted because the copy failed. {base}")
        } else {
            base
        });
    }

    /// Ticks pending clipboard writes, pending copies and fill auto-scroll once per frame.
    pub(crate) fn tick_sheet_clipboard(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        if self.tick_pending_sheet_copy() {
            changed = true;
        }
        let write_finished = self.spreadsheet.clipboard.write_dispatched;
        if let Some(content) = self.spreadsheet.clipboard.pending_write.take() {
            tx.copy_rich(content);
            self.spreadsheet.clipboard.write_dispatched = true;
            changed = true;
        }
        if write_finished {
            self.spreadsheet.clipboard.write_dispatched = false;
            if !self.clipboard_copy_pending() && self.flush_pending_pastes(tx) {
                changed = true;
            }
        }
        if self.flush_deferred_history() {
            changed = true;
        }
        if self.spreadsheet.clipboard.fill_drag.is_some() {
            let _ = self.tick_fill_autoscroll(tx);
        }
        changed
    }

    fn tick_pending_sheet_copy(&mut self) -> bool {
        let Some(pending) = self.spreadsheet.clipboard.pending_copy.clone() else {
            return false;
        };
        if let Some(reason) = self.sheet_save_failure_for(&pending.path) {
            self.report_copy_failure(format!("Could not copy because {reason}."));
            return true;
        }
        if self.sheet_has_pending_saves_for(&pending.path) {
            return false;
        }
        self.spreadsheet.clipboard.pending_copy = None;
        self.start_sheet_copy_read(pending.path, pending.sheet, pending.range, pending.cut);
        true
    }

    /// Copies at the selected range, waiting for earlier saves of the Spreadsheet first.
    pub(crate) fn start_sheet_copy(&mut self, cut: bool, _tx: &mut Tx) {
        if self.spreadsheet.edit.mode != EditMode::Select || !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let Some(range) = range_from_selection(self) else {
            return;
        };
        self.spreadsheet.clipboard.clear_gestures();
        self.spreadsheet.clipboard.keep_copy_notice = false;
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            self.report_copy_failure(format!("Could not copy because {reason}."));
            return;
        }
        if self.sheet_has_pending_saves_for(&path) {
            self.spreadsheet.clipboard.pending_copy = Some(PendingCopy {
                path,
                sheet,
                range,
                cut,
            });
            return;
        }
        self.spreadsheet.clipboard.pending_copy = None;
        self.start_sheet_copy_read(path, sheet, range, cut);
    }

    fn start_sheet_copy_read(
        &mut self,
        path: SpreadsheetPath,
        sheet: String,
        range: CellRange,
        cut: bool,
    ) {
        let top0 = range.start.row - 1;
        let bottom0 = range.end.row - 1;
        let hidden_rows = self
            .spreadsheet
            .filters
            .active_filter(&sheet)
            .map(|filter| filter.hidden_rows_in_span(top0, bottom0))
            .unwrap_or_default();
        if cut && !hidden_rows.is_empty() {
            self.report_copy_failure(
                "Cannot cut while rows are hidden by a filter. Copy the shown rows instead."
                    .to_owned(),
            );
            return;
        }
        let filtered_offsets = if hidden_rows.is_empty() {
            None
        } else {
            let filter = self.spreadsheet.filters.active_filter(&sheet);
            let offsets: Vec<u32> = filter
                .map(|filter| {
                    let mut offsets = Vec::new();
                    for (start, end) in filter.visible_runs(top0, bottom0) {
                        for row in start..=end {
                            offsets.push(row.saturating_sub(top0));
                        }
                    }
                    offsets
                })
                .unwrap_or_default();
            Some(offsets)
        };
        let sel_cols = (range.end.column - range.start.column + 1) as usize;
        let request_id = self.spreadsheet.clipboard.next_id();
        self.spreadsheet.clipboard.copy_request = Some((request_id, cut));
        self.spreadsheet.clipboard.clear_gestures();
        let client = self.client.clone();
        let tx_msg = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result: Result<(ClipboardBlock, String), ClientError> = async {
                let block = client
                    .read_spreadsheet_clipboard(&path, &sheet, range)
                    .await?;
                let tsv = copy_displayed_tsv(&client, &path, &sheet, range).await?;
                if let Some(offsets) = filtered_offsets {
                    let block = filter_clipboard_block(block, &offsets);
                    let tsv = filter_tsv_rows(&tsv, &offsets, sel_cols);
                    Ok((block, tsv))
                } else {
                    Ok((block, tsv))
                }
            }
            .await;
            let _ = tx_msg.send(AppMsg::SheetClipboardCopied {
                request_id,
                path,
                sheet,
                range,
                cut,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub(crate) fn apply_sheet_clipboard_copied(
        &mut self,
        request_id: u64,
        path: SpreadsheetPath,
        sheet: String,
        range: CellRange,
        cut: bool,
        result: Result<(ClipboardBlock, String), ClientError>,
    ) -> bool {
        if self.spreadsheet.clipboard.copy_request != Some((request_id, cut)) {
            return false;
        }
        self.spreadsheet.clipboard.copy_request = None;
        match result {
            Ok((mut block, tsv)) => {
                if cut && (block.cells.iter().any(|cell| cell.spilled) || block.partial_spill) {
                    self.spreadsheet.clipboard.active = None;
                    self.report_copy_failure(
                        "Cannot cut part of a spilled result; copy it or cut the formula cell instead."
                            .to_owned(),
                    );
                    return true;
                }
                if cut {
                    block.mark_cut();
                }
                if let Some(source) = &mut block.source {
                    source.path = Some(path.to_string());
                }
                let Ok(json) = serde_json::to_vec(&block) else {
                    return false;
                };
                let mut content = ClipboardContent::new(tsv);
                if json.len() <= 32 * 1024 * 1024 {
                    content = content.with_type(RAIN_SHEET_CLIPBOARD_MIME, json);
                }
                self.spreadsheet.clipboard.pending_write = Some(content);
                self.spreadsheet.clipboard.active = Some(ActiveSheetClipboard {
                    path,
                    sheet,
                    range,
                    cut,
                });
                if !self.spreadsheet.clipboard.keep_copy_notice {
                    self.spreadsheet.edit.notice = None;
                }
                self.spreadsheet.clipboard.keep_copy_notice = false;
            }
            Err(error) => {
                self.report_copy_failure(format!("Could not copy: {error}"));
            }
        }
        true
    }

    /// Carries pending clipboard work along when the Spreadsheet file is renamed.
    pub(crate) fn rename_clipboard_path(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        if let Some(copy) = self.spreadsheet.clipboard.pending_copy.as_mut()
            && &copy.path == from
        {
            copy.path = to.clone();
        }
        for paste in &mut self.spreadsheet.clipboard.pending_pastes {
            if &paste.path == from {
                paste.path = to.clone();
            }
        }
        if let Some(fill) = self.spreadsheet.clipboard.pending_fill_to_data.as_mut()
            && &fill.path == from
        {
            fill.path = to.clone();
        }
        if let Some(active) = self.spreadsheet.clipboard.active.as_mut()
            && &active.path == from
        {
            active.path = to.clone();
        }
    }

    /// Carries pending clipboard ranges and targets through a structure change.
    pub(crate) fn map_pending_clipboard_through_structure(
        &mut self,
        path: &SpreadsheetPath,
        structure: &rain_core::StructureChange,
    ) {
        if let Some(active) = &mut self.spreadsheet.clipboard.active
            && &active.path == path
        {
            match crate::sheet_map::map_sheet(&active.sheet, structure).and_then(|sheet| {
                crate::sheet_map::map_range(&active.sheet, active.range, structure)
                    .map(|range| (sheet, range))
            }) {
                Some((sheet, range)) => {
                    active.sheet = sheet;
                    active.range = range;
                }
                None => self.spreadsheet.clipboard.active = None,
            }
        }
        if let Some(pending) = self.spreadsheet.clipboard.pending_copy.clone()
            && &pending.path == path
        {
            match crate::sheet_map::map_sheet(&pending.sheet, structure).and_then(|sheet| {
                crate::sheet_map::map_range(&pending.sheet, pending.range, structure)
                    .map(|range| (sheet, range))
            }) {
                Some((sheet, range)) => {
                    if let Some(copy) = self.spreadsheet.clipboard.pending_copy.as_mut() {
                        copy.sheet = sheet;
                        copy.range = range;
                    }
                }
                None => {
                    self.report_copy_failure(
                        "Could not copy because the cells changed.".to_owned(),
                    );
                }
            }
        }
        if self
            .spreadsheet
            .clipboard
            .pending_pastes
            .iter()
            .any(|paste| &paste.path == path)
        {
            let pastes = std::mem::take(&mut self.spreadsheet.clipboard.pending_pastes);
            let mut kept = Vec::new();
            let mut cancelled = false;
            for mut paste in pastes {
                if &paste.path != path {
                    kept.push(paste);
                    continue;
                }
                let Some(sheet) = crate::sheet_map::map_sheet(&paste.sheet, structure) else {
                    cancelled = true;
                    continue;
                };
                paste.selection =
                    crate::sheet_map::map_selection(&paste.sheet, paste.selection, structure);
                paste.sheet = sheet;
                kept.push(paste);
            }
            if cancelled {
                self.spreadsheet.edit.notice =
                    Some("Nothing was pasted because the Sheet changed while copying.".to_owned());
                self.spreadsheet.clipboard.keep_copy_notice = true;
            }
            self.spreadsheet.clipboard.pending_pastes = kept;
        }
        if let Some(pending) = self.spreadsheet.clipboard.pending_fill_to_data.clone()
            && &pending.path == path
        {
            let mapped = crate::sheet_map::map_sheet(&pending.sheet, structure).and_then(|sheet| {
                crate::sheet_map::map_range(&pending.sheet, pending.source, structure)
                    .map(|source| (sheet, source))
            });
            match mapped {
                Some((sheet, source)) => {
                    if let Some(fill) = self.spreadsheet.clipboard.pending_fill_to_data.as_mut() {
                        fill.sheet = sheet;
                        fill.source = source;
                    }
                }
                None => self.spreadsheet.clipboard.pending_fill_to_data = None,
            }
        }
    }

    fn flush_pending_pastes(&mut self, tx: &mut Tx) -> bool {
        if self.spreadsheet.clipboard.pending_pastes.is_empty() {
            return false;
        }
        let pastes = std::mem::take(&mut self.spreadsheet.clipboard.pending_pastes);
        let mut changed = false;
        let active_sheet = self.spreadsheet.active_sheet_name().map(str::to_owned);
        for paste in pastes {
            if self.active_view != crate::app::ActiveView::Spreadsheet
                || self.spreadsheet.path.as_ref() != Some(&paste.path)
                || active_sheet.as_deref() != Some(paste.sheet.as_str())
                || self.spreadsheet.selection != paste.selection
            {
                self.spreadsheet.edit.notice = Some(
                    "Nothing was pasted because the selection, Sheet or file changed while copying."
                        .to_owned(),
                );
                continue;
            }
            self.request_sheet_paste_now(tx);
            changed = true;
        }
        changed
    }

    pub(crate) fn request_sheet_paste(&mut self, tx: &mut Tx) {
        if self.spreadsheet.edit.mode != EditMode::Select || !self.sheet_can_edit() {
            return;
        }
        if self.clipboard_copy_pending() {
            if let (Some(path), Some(sheet)) = (
                self.spreadsheet.path.clone(),
                self.spreadsheet.active_sheet_name().map(str::to_owned),
            ) {
                self.spreadsheet
                    .clipboard
                    .pending_pastes
                    .push(PendingPaste {
                        path,
                        sheet,
                        selection: self.spreadsheet.selection,
                    });
            }
            return;
        }
        self.request_sheet_paste_now(tx);
    }

    fn request_sheet_paste_now(&mut self, tx: &mut Tx) {
        let (Some(path), Some(sheet)) = (
            self.spreadsheet.path.clone(),
            self.spreadsheet.active_sheet_name().map(str::to_owned),
        ) else {
            return;
        };
        let place = PendingPaste {
            path,
            sheet,
            selection: self.spreadsheet.selection,
        };
        let format_place = place.clone();
        let text_place = place.clone();
        self.spreadsheet.clipboard.paste_reads_pending += 1;
        tx.read_clipboard_format(
            RAIN_SHEET_CLIPBOARD_MIME,
            move |app: &mut RainApp, data, tx| {
                if !app.paste_place_is_current(&format_place) {
                    app.note_paste_place_changed(&format_place);
                    app.finish_paste_read();
                    return;
                }
                if let Some(bytes) = data
                    && let Ok(block) = serde_json::from_slice::<ClipboardBlock>(&bytes)
                {
                    app.start_paste_block(block);
                    app.finish_paste_read();
                    return;
                }
                tx.read_clipboard(move |app: &mut RainApp, content, _tx| {
                    if app.paste_place_is_current(&text_place) {
                        let text = content.text().to_owned();
                        app.start_paste_external_text(&text);
                    } else {
                        app.note_paste_place_changed(&text_place);
                    }
                    app.finish_paste_read();
                });
            },
        );
    }

    fn paste_place_is_current(&self, place: &PendingPaste) -> bool {
        self.active_view == crate::app::ActiveView::Spreadsheet
            && self.spreadsheet.path.as_ref() == Some(&place.path)
            && self.spreadsheet.active_sheet_name() == Some(place.sheet.as_str())
            && self.spreadsheet.selection == place.selection
    }

    fn note_paste_place_changed(&mut self, place: &PendingPaste) {
        let reason = if self.active_view != crate::app::ActiveView::Spreadsheet
            || self.spreadsheet.path.as_ref() != Some(&place.path)
        {
            "the file changed"
        } else if self.spreadsheet.active_sheet_name() != Some(place.sheet.as_str()) {
            "the Sheet changed"
        } else {
            "the selection moved"
        };
        self.spreadsheet.edit.notice = Some(format!(
            "Nothing was pasted because {reason} while copying."
        ));
    }

    fn finish_paste_read(&mut self) {
        self.spreadsheet.clipboard.paste_reads_pending = self
            .spreadsheet
            .clipboard
            .paste_reads_pending
            .saturating_sub(1);
        let _ = self.flush_deferred_history();
    }

    /// Starts undo or redo that was pressed after a paste still reading the clipboard.
    pub(crate) fn flush_deferred_history(&mut self) -> bool {
        if self.spreadsheet.clipboard.paste_reads_pending > 0
            || !self.spreadsheet.clipboard.pending_pastes.is_empty()
            || self.spreadsheet.clipboard.deferred_history.is_empty()
        {
            return false;
        }
        let deferred = std::mem::take(&mut self.spreadsheet.clipboard.deferred_history);
        for (path, redo) in deferred {
            self.spreadsheet
                .edit
                .queue
                .push_back(crate::spreadsheet_edit::QueueItem::HistoryRequest { path, redo });
        }
        self.pump_sheet_edits();
        true
    }

    fn paste_target(&self, block: &ClipboardBlock) -> Result<(CellRef, u32, u32, u64), String> {
        let (top, bottom, left, right) = selection_rect(self).ok_or("no selection")?;
        let sel_rows = u64::from(bottom - top + 1);
        let sel_cols = u64::from(right - left + 1);
        let block_rows = u64::from(block.rows.max(1));
        let block_cols = u64::from(block.columns.max(1));
        let tiled = sel_rows % block_rows == 0 && sel_cols % block_cols == 0;
        let tiles_rows = if tiled {
            (sel_rows / block_rows).max(1)
        } else {
            1
        };
        let tiles_cols = if tiled {
            (sel_cols / block_cols).max(1)
        } else {
            1
        };
        let total_rows = block_rows * tiles_rows;
        let total_cols = block_cols * tiles_cols;
        let end_row = u64::from(top) + total_rows - 1;
        let end_col = u64::from(left) + total_cols - 1;
        if end_row > u64::from(rain_core::MAX_ROWS) {
            return Err(format!(
                "Paste would go past row {} (the last row).",
                rain_core::MAX_ROWS
            ));
        }
        if end_col > u64::from(rain_core::MAX_COLUMNS) {
            return Err(format!(
                "Paste would go past column XFD (column {}).",
                rain_core::MAX_COLUMNS
            ));
        }
        let count = (block.cell_count() as u64)
            .saturating_mul(tiles_rows)
            .saturating_mul(tiles_cols);
        if count > rain_core::MAX_CLIPBOARD_CELLS as u64 {
            return Err(format!(
                "Paste is too large: {count} cells; one Edit Batch allows at most {}.",
                rain_core::MAX_CLIPBOARD_CELLS
            ));
        }
        Ok((
            CellRef::new(top, left),
            tiles_rows as u32,
            tiles_cols as u32,
            count,
        ))
    }

    pub(crate) fn start_paste_block(&mut self, mut block: ClipboardBlock) {
        if self.spreadsheet.edit.mode != EditMode::Select || !self.sheet_can_edit() {
            return;
        }
        let (Some(path), Some(sheet)) = (
            self.spreadsheet.path.clone(),
            self.spreadsheet.active_sheet_name().map(str::to_owned),
        ) else {
            return;
        };
        if let Some(source) = &mut block.source
            && source.cut
        {
            let active_matches = self
                .spreadsheet
                .clipboard
                .active
                .as_ref()
                .is_some_and(|active| {
                    active.cut
                        && active.path == path
                        && active.sheet == source.sheet
                        && active.range == source.range
                });
            if !active_matches || source.path.as_deref() != Some(path.as_str()) {
                source.cut = false;
            }
        }
        let (at, tiles_rows, tiles_cols, _) = match self.paste_target(&block) {
            Ok(target) => target,
            Err(message) => {
                self.spreadsheet.edit.notice = Some(message);
                return;
            }
        };
        if block.source.as_ref().is_some_and(|source| source.cut)
            && u64::from(tiles_rows) * u64::from(tiles_cols) > 1
        {
            self.spreadsheet.edit.notice =
                Some("A cut range can only be pasted once at a time.".to_owned());
            return;
        }
        if block.source.as_ref().is_some_and(|source| source.cut) {
            // A second quick paste must be a copy, not another cut of cells already moved.
            self.spreadsheet.clipboard.cancel_cut();
        }
        let block_cells = block.cells.len();
        let op = EditOp::Paste {
            sheet,
            at,
            block,
            tiles_rows,
            tiles_cols,
        };
        let _ = block_cells;
        self.enqueue_clipboard_ops(path, vec![op]);
    }

    pub(crate) fn start_paste_external_text(&mut self, text: &str) {
        if self.spreadsheet.edit.mode != EditMode::Select || !self.sheet_can_edit() {
            return;
        }
        if text.is_empty() {
            return;
        }
        let rows = decode_tsv(text);
        if rows.is_empty() {
            return;
        }
        let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
        let mut cells = Vec::new();
        let mut percents = BTreeSet::new();
        for (r, row) in rows.iter().enumerate() {
            for c in 0..max_cols {
                let raw = row.get(c).map(String::as_str).unwrap_or("");
                if raw.is_empty() {
                    continue;
                }
                let (_normalized, value, explicit_percent) =
                    parse_edit_cell_text(raw, &self.spreadsheet.sheet_region, false);
                if let Some(value) = value {
                    if explicit_percent {
                        percents.insert((r as u32, c as u32));
                    }
                    cells.push(ClipboardCell {
                        row: r as u32,
                        column: c as u32,
                        value: Some(value),
                        kept: None,
                        spilled: false,
                    });
                }
            }
        }
        let block = ClipboardBlock {
            rows: rows.len() as u32,
            columns: max_cols as u32,
            cells,
            formats: Vec::new(),
            source: None,
            carries_formats: false,
            partial_spill: false,
        };
        let (at, tiles_rows, tiles_cols, _) = match self.paste_target(&block) {
            Ok(target) => target,
            Err(message) => {
                self.spreadsheet.edit.notice = Some(message);
                return;
            }
        };
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let mut ops = vec![EditOp::Paste {
            sheet: sheet.clone(),
            at,
            block,
            tiles_rows,
            tiles_cols,
        }];
        if !percents.is_empty() {
            for tile_row in 0..tiles_rows {
                for tile_col in 0..tiles_cols {
                    for (r, c) in &percents {
                        let cell = CellRef::new(
                            at.row + tile_row * rows.len() as u32 + r,
                            at.column + tile_col * max_cols as u32 + c,
                        );
                        ops.push(EditOp::Format {
                            sheet: sheet.clone(),
                            range: FormatRange::Cells(CellRange::single(cell)),
                            format: CellFormat {
                                number_format: Some("0.0%".to_owned()),
                                ..CellFormat::default()
                            },
                            restore: None,
                        });
                    }
                }
            }
        }
        self.enqueue_clipboard_ops(path, ops);
    }

    pub(crate) fn enqueue_clipboard_ops(&mut self, path: SpreadsheetPath, ops: Vec<EditOp>) {
        self.enqueue_clipboard_ops_checked(path, ops, false);
    }

    pub(crate) fn enqueue_clipboard_ops_checked(
        &mut self,
        path: SpreadsheetPath,
        ops: Vec<EditOp>,
        allow_hidden: bool,
    ) {
        if ops.is_empty() {
            return;
        }
        let Some(base_rev) = self.sheet_base_rev(&path) else {
            return;
        };
        if !allow_hidden && self.spreadsheet.path.as_ref() == Some(&path) {
            let mut hidden_rows = Vec::new();
            let mut sheet_name = None;
            for op in &ops {
                if let EditOp::Paste {
                    sheet,
                    at,
                    block,
                    tiles_rows,
                    tiles_cols: _,
                } = op
                {
                    let end_row = at.row
                        + tiles_rows
                            .saturating_mul(block.rows.max(1))
                            .saturating_sub(1);
                    hidden_rows.extend(self.hidden_rows_in_span(
                        sheet,
                        at.row.saturating_sub(1),
                        end_row.saturating_sub(1),
                    ));
                    sheet_name = Some(sheet.clone());
                }
            }
            hidden_rows.sort_unstable();
            hidden_rows.dedup();
            if let Some(sheet) = sheet_name
                && !hidden_rows.is_empty()
            {
                let count = hidden_rows.len();
                let noun = if count == 1 { "row" } else { "rows" };
                self.spreadsheet.filters.pending_hidden =
                    Some(crate::sheet_filter::PendingHiddenEdit {
                        path,
                        sheet,
                        hidden_rows,
                        message: format!(
                            "This paste covers {count} hidden {noun}. Pasting will overwrite {}.",
                            if count == 1 { "it" } else { "them" }
                        ),
                        action: crate::sheet_filter::HiddenEditAction::PasteOps(ops),
                        base_rev: Some(base_rev),
                    });
                return;
            }
        }
        self.enqueue_clipboard_ops_with_base(path, ops, base_rev);
    }

    /// Queues clipboard operations with an already chosen revision (for a confirmation).
    pub(crate) fn enqueue_clipboard_ops_with_base(
        &mut self,
        path: SpreadsheetPath,
        ops: Vec<EditOp>,
        base_rev: rain_core::SpreadsheetRevision,
    ) {
        if ops.is_empty() {
            return;
        }
        if let Some(history) = self.spreadsheet.edit.histories.get_mut(&path) {
            history.redo.clear();
        }
        let id = self.spreadsheet.edit.next_id();
        self.spreadsheet
            .edit
            .queue
            .push_back(crate::spreadsheet_edit::QueueItem::Edit(
                crate::spreadsheet_edit::PendingEdit {
                    id,
                    path,
                    purpose: crate::spreadsheet_edit::EditPurpose::User,
                    cells: Vec::new(),
                    ops,
                    batch: None,
                    base_rev: Some(base_rev),
                },
            ));
        self.pump_sheet_edits();
    }

    pub(crate) fn handle_fill_handle_drag(
        &mut self,
        d: &mut Drag,
        handle_left: f32,
        handle_top: f32,
        tx: &mut Tx,
    ) {
        if self.spreadsheet.edit.mode != EditMode::Select {
            return;
        }
        let pointer = (handle_left + d.x, handle_top + d.y);
        match d.phase {
            rune::Phase::Down => {
                if d.clicks >= 2 {
                    self.start_fill_to_data(tx);
                    return;
                }
                if !self.sheet_can_edit() {
                    return;
                }
                let (Some(path), Some(sheet), Some(source)) = (
                    self.spreadsheet.path.clone(),
                    self.spreadsheet.active_sheet_name().map(str::to_owned),
                    range_from_selection(self),
                ) else {
                    return;
                };
                self.cancel_sheet_cut();
                self.spreadsheet.clipboard.fill_drag = Some(FillDragState {
                    path,
                    sheet,
                    source,
                    pointer,
                });
                self.spreadsheet.clipboard.fill_preview = None;
            }
            rune::Phase::Move => {
                if let Some(drag) = &mut self.spreadsheet.clipboard.fill_drag {
                    drag.pointer = pointer;
                }
                if d.dx.abs() + d.dy.abs() < 4.0 {
                    self.spreadsheet.clipboard.fill_preview = None;
                    return;
                }
                self.update_fill_preview();
                self.tick_fill_autoscroll(tx);
            }
            rune::Phase::Up => {
                let drag = self.spreadsheet.clipboard.fill_drag.take();
                let preview = self.spreadsheet.clipboard.fill_preview.take();
                if d.cancelled() || d.escaped() {
                    return;
                }
                let Some(preview) = preview else {
                    return;
                };
                let Some(drag) = drag else {
                    return;
                };
                if preview.path != drag.path || preview.sheet != drag.sheet {
                    return;
                }
                self.commit_fill(drag.path, drag.sheet, preview.source, preview.target);
            }
        }
    }

    fn update_fill_preview(&mut self) {
        let Some(drag) = self.spreadsheet.clipboard.fill_drag.clone() else {
            self.spreadsheet.clipboard.fill_preview = None;
            return;
        };
        if self.spreadsheet.path.as_ref() != Some(&drag.path)
            || self.spreadsheet.active_sheet_name() != Some(drag.sheet.as_str())
        {
            self.spreadsheet.clipboard.fill_preview = None;
            return;
        }
        let pos = self
            .spreadsheet
            .grid_cell_pos_at(drag.pointer.0, drag.pointer.1);
        let Some(cell) = crate::grid_coords::cell_ref(pos.row, pos.col) else {
            return;
        };
        let (row, col) = (cell.row, cell.column);
        let source = drag.source;
        let dr_down = row.saturating_sub(source.end.row);
        let dr_up = source.start.row.saturating_sub(row);
        let dc_right = col.saturating_sub(source.end.column);
        let dc_left = source.start.column.saturating_sub(col);
        let vertical = dr_down.max(dr_up);
        let horizontal = dc_right.max(dc_left);
        let target = if vertical == 0 && horizontal == 0 {
            None
        } else if vertical >= horizontal {
            if row > source.end.row {
                CellRange::new(
                    CellRef::new(source.end.row + 1, source.start.column),
                    CellRef::new(row.min(rain_core::MAX_ROWS), source.end.column),
                )
                .ok()
            } else {
                CellRange::new(
                    CellRef::new(row.max(1), source.start.column),
                    CellRef::new(source.start.row - 1, source.end.column),
                )
                .ok()
            }
        } else if col > source.end.column {
            CellRange::new(
                CellRef::new(source.start.row, source.end.column + 1),
                CellRef::new(source.end.row, col.min(rain_core::MAX_COLUMNS)),
            )
            .ok()
        } else {
            CellRange::new(
                CellRef::new(source.start.row, col.max(1)),
                CellRef::new(source.end.row, source.start.column - 1),
            )
            .ok()
        };
        let Some(target) = target else {
            self.spreadsheet.clipboard.fill_preview = None;
            return;
        };
        let label = self.fill_preview_label(source, target, vertical >= horizontal);
        self.spreadsheet.clipboard.fill_preview = Some(FillPreview {
            path: drag.path,
            sheet: drag.sheet,
            source,
            target,
            label,
        });
    }

    fn fill_preview_label(&self, source: CellRange, target: CellRange, vertical: bool) -> String {
        let value_at = |cell: CellRef| -> Option<CellValue> {
            if let Some(overlay) = self.spreadsheet.active_overlay(cell) {
                return rain_core::parse_typed_cell(&overlay.typed);
            }
            self.spreadsheet
                .cells
                .get(&cell)
                .map(|cell| cell.contents.clone())
        };
        let values: Vec<Option<CellValue>> = if vertical {
            (source.start.row..=source.end.row)
                .map(|row| value_at(CellRef::new(row, target.end.column)))
                .collect()
        } else {
            (source.start.column..=source.end.column)
                .map(|col| value_at(CellRef::new(target.end.row, col)))
                .collect()
        };
        let offset = if vertical {
            i64::from(target.end.row) - i64::from(source.start.row)
        } else {
            i64::from(target.end.column) - i64::from(source.start.column)
        };
        match fill_preview_value(&values, offset) {
            Some(value) => display_cell_text(&value, &self.spreadsheet.sheet_region),
            None => String::new(),
        }
    }

    fn tick_fill_autoscroll(&mut self, tx: &mut Tx) -> bool {
        let Some(drag) = &self.spreadsheet.clipboard.fill_drag else {
            return false;
        };
        let (x, y) = drag.pointer;
        let (vp_w, vp_h) = self.spreadsheet.grid.viewport_size();
        if vp_w <= 0.0 || vp_h <= 0.0 {
            return false;
        }
        let margin = 24.0;
        let speed = 28.0f32;
        let mut dx = 0.0f64;
        let mut dy = 0.0f64;
        if y > vp_h - margin {
            dy = f64::from(speed);
        } else if y < HEADING_HEIGHT + ROW_HEIGHT {
            dy = -f64::from(speed);
        }
        if x > vp_w - margin {
            dx = f64::from(speed);
        } else if x < HEADING_WIDTH + 20.0 {
            dx = -f64::from(speed);
        }
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        tx.scroll_by_f64(
            viewport_key(SHEET_GRID_KEY),
            (dx != 0.0).then_some(dx),
            (dy != 0.0).then_some(dy),
        );
        true
    }

    fn commit_fill(
        &mut self,
        path: SpreadsheetPath,
        sheet: String,
        source: CellRange,
        target: CellRange,
    ) {
        if !self.sheet_can_edit() {
            return;
        }
        let rows = u64::from(target.end.row - target.start.row + 1);
        let cols = u64::from(target.end.column - target.start.column + 1);
        let count = rows.saturating_mul(cols);
        if count > rain_core::MAX_CLIPBOARD_CELLS as u64 {
            self.spreadsheet.edit.notice = Some(format!(
                "Fill is too large: {count} cells; one Edit Batch allows at most {}.",
                rain_core::MAX_CLIPBOARD_CELLS
            ));
            return;
        }
        let skip_rows = self
            .spreadsheet
            .filters
            .active_filter(&sheet)
            .map(|filter| {
                filter
                    .hidden_rows_in_span(
                        target.start.row.saturating_sub(1),
                        target.end.row.saturating_sub(1),
                    )
                    .into_iter()
                    .map(|row| row + 1)
                    .collect()
            })
            .unwrap_or_default();
        self.enqueue_clipboard_ops(
            path,
            vec![EditOp::Fill {
                sheet,
                source,
                target,
                skip_rows,
            }],
        );
    }

    pub(crate) fn fill_selection_shortcut(&mut self, down: bool, _tx: &mut Tx) {
        if self.spreadsheet.edit.mode != EditMode::Select || !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let Some((top, bottom, left, right)) = selection_rect(self) else {
            return;
        };
        let (source, target) = if down {
            if bottom > top {
                (
                    CellRange {
                        start: CellRef::new(top, left),
                        end: CellRef::new(top, right),
                    },
                    CellRange {
                        start: CellRef::new(top + 1, left),
                        end: CellRef::new(bottom, right),
                    },
                )
            } else {
                if top <= 1 {
                    self.spreadsheet.edit.notice =
                        Some("Cmd+D needs a cell above when one row is selected.".to_owned());
                    return;
                }
                (
                    CellRange {
                        start: CellRef::new(top - 1, left),
                        end: CellRef::new(top - 1, right),
                    },
                    CellRange {
                        start: CellRef::new(top, left),
                        end: CellRef::new(top, right),
                    },
                )
            }
        } else if right > left {
            (
                CellRange {
                    start: CellRef::new(top, left),
                    end: CellRef::new(bottom, left),
                },
                CellRange {
                    start: CellRef::new(top, left + 1),
                    end: CellRef::new(bottom, right),
                },
            )
        } else {
            if left <= 1 {
                self.spreadsheet.edit.notice =
                    Some("Cmd+R needs a cell to the left when one column is selected.".to_owned());
                return;
            }
            (
                CellRange {
                    start: CellRef::new(top, left - 1),
                    end: CellRef::new(bottom, left - 1),
                },
                CellRange {
                    start: CellRef::new(top, left),
                    end: CellRef::new(bottom, left),
                },
            )
        };
        self.commit_fill(path, sheet, source, target);
    }

    fn start_fill_to_data(&mut self, _tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let (Some(path), Some(sheet), Some(source)) = (
            self.spreadsheet.path.clone(),
            self.spreadsheet.active_sheet_name().map(str::to_owned),
            range_from_selection(self),
        ) else {
            return;
        };
        if source.end.row >= rain_core::MAX_ROWS {
            return;
        }
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            self.set_edit_notice(format!("Could not fill because {reason}."));
            return;
        }
        if self.sheet_has_pending_saves_for(&path) || !self.spreadsheet.overview_is_current() {
            self.spreadsheet.clipboard.pending_fill_to_data = Some(PendingFillToData {
                path,
                sheet,
                source,
            });
            return;
        }
        self.begin_fill_to_data(path, sheet, source);
    }

    pub(crate) fn tick_pending_fill_to_data(&mut self) -> bool {
        let Some(pending) = self.spreadsheet.clipboard.pending_fill_to_data.clone() else {
            return false;
        };
        if self.spreadsheet.path.as_ref() != Some(&pending.path)
            || self.spreadsheet.active_sheet_name() != Some(pending.sheet.as_str())
            || range_from_selection(self) != Some(pending.source)
        {
            self.spreadsheet.clipboard.pending_fill_to_data = None;
            self.set_edit_notice("Nothing was filled because the selection or Sheet changed.");
            return true;
        }
        if let Some(reason) = self.sheet_save_failure_for(&pending.path) {
            self.spreadsheet.clipboard.pending_fill_to_data = None;
            self.set_edit_notice(format!("Could not fill because {reason}."));
            return true;
        }
        if self.sheet_has_pending_saves_for(&pending.path)
            || !self.spreadsheet.overview_is_current()
        {
            return false;
        }
        self.spreadsheet.clipboard.pending_fill_to_data = None;
        self.begin_fill_to_data(pending.path, pending.sheet, pending.source);
        true
    }

    fn begin_fill_to_data(&mut self, path: SpreadsheetPath, sheet: String, source: CellRange) {
        if source.end.row >= rain_core::MAX_ROWS {
            return;
        }
        let used_end = self
            .spreadsheet
            .active_sheet_overview()
            .and_then(|sheet| sheet.used_range)
            .map(|range| range.end.row)
            .unwrap_or(source.end.row)
            .max(source.end.row);
        if used_end <= source.end.row {
            return;
        }
        let request_id = {
            let state = &mut self.spreadsheet.clipboard;
            let id = state.next_id();
            state.fill_to_data_request = Some(id);
            id
        };
        let client = self.client.clone();
        let tx_msg = self.msg_tx.clone();
        let waker = self.waker.clone();
        let mut neighbors = Vec::new();
        if source.start.column > 1 {
            neighbors.push(source.start.column - 1);
        }
        if source.end.column < rain_core::MAX_COLUMNS {
            neighbors.push(source.end.column + 1);
        }
        self.rt.spawn(async move {
            let mut best: Option<u32> = None;
            let mut error = None;
            for column in neighbors {
                let range = CellRange {
                    start: CellRef::new(source.end.row + 1, column),
                    end: CellRef::new(used_end, column),
                };
                let mut rows = BTreeSet::new();
                let mut from = None;
                let mut pages = 0usize;
                loop {
                    pages += 1;
                    if pages > 200 {
                        break;
                    }
                    match client
                        .read_spreadsheet_cells(&path, Some(&sheet), Some(range), from, Some(2000))
                        .await
                    {
                        Ok(page) => {
                            for cell in page.cells {
                                rows.insert(cell.cell.row);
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
                let mut end = source.end.row;
                while rows.contains(&(end + 1)) {
                    end += 1;
                }
                if end > source.end.row {
                    best = Some(best.map_or(end, |old| old.max(end)));
                }
            }
            let result = match error {
                Some(err) => Err(err),
                None => Ok(best),
            };
            let _ = tx_msg.send(AppMsg::SheetFillToData {
                request_id,
                path,
                sheet,
                source,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    pub(crate) fn apply_sheet_fill_to_data(
        &mut self,
        request_id: u64,
        path: SpreadsheetPath,
        sheet: String,
        source: CellRange,
        result: Result<Option<u32>, ClientError>,
    ) -> bool {
        if self.spreadsheet.clipboard.fill_to_data_request != Some(request_id) {
            return false;
        }
        self.spreadsheet.clipboard.fill_to_data_request = None;
        match result {
            Ok(Some(end_row)) => {
                if self.spreadsheet.path.as_ref() != Some(&path)
                    || self.spreadsheet.active_sheet_name() != Some(sheet.as_str())
                    || range_from_selection(self) != Some(source)
                {
                    return false;
                }
                let target = CellRange {
                    start: CellRef::new(source.end.row + 1, source.start.column),
                    end: CellRef::new(end_row, source.end.column),
                };
                self.commit_fill(path, sheet, source, target);
            }
            Ok(None) => {}
            Err(error) => {
                self.spreadsheet.edit.notice = Some(format!("Could not fill: {error}"));
            }
        }
        true
    }

    pub(crate) fn cancel_sheet_cut(&mut self) {
        self.spreadsheet.clipboard.cancel_cut();
    }

    pub(crate) fn clear_sheet_clipboard(&mut self) {
        self.spreadsheet.clipboard.cancel_all();
    }
}

fn filter_clipboard_block(block: ClipboardBlock, offsets: &[u32]) -> ClipboardBlock {
    let mut row_map: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    for (new_row, old_row) in offsets.iter().enumerate() {
        row_map.insert(*old_row, new_row as u32);
    }
    let mut cells: Vec<ClipboardCell> = block
        .cells
        .into_iter()
        .filter_map(|mut cell| {
            let new_row = *row_map.get(&cell.row)?;
            cell.row = new_row;
            Some(cell)
        })
        .collect();
    cells.sort_by_key(|cell| (cell.row, cell.column));
    let mut formats = Vec::new();
    for rule in block.formats {
        let mut mapped_rows: Vec<u32> = (rule.start_row..=rule.end_row)
            .filter_map(|old_row| row_map.get(&old_row).copied())
            .collect();
        mapped_rows.sort_unstable();
        mapped_rows.dedup();
        let mut iter = mapped_rows.into_iter();
        let Some(mut start) = iter.next() else {
            continue;
        };
        let mut last = start;
        for row in iter {
            if row == last.saturating_add(1) {
                last = row;
            } else {
                formats.push(rain_core::ClipboardFormatRule {
                    start_row: start,
                    end_row: last,
                    start_column: rule.start_column,
                    end_column: rule.end_column,
                    format: rule.format.clone(),
                });
                start = row;
                last = row;
            }
        }
        formats.push(rain_core::ClipboardFormatRule {
            start_row: start,
            end_row: last,
            start_column: rule.start_column,
            end_column: rule.end_column,
            format: rule.format.clone(),
        });
    }
    ClipboardBlock {
        rows: offsets.len().max(1) as u32,
        columns: block.columns,
        cells,
        formats,
        source: block.source,
        carries_formats: block.carries_formats,
        partial_spill: block.partial_spill,
    }
}

fn filter_tsv_rows(tsv: &str, offsets: &[u32], columns: usize) -> String {
    let rows = decode_tsv(tsv);
    let mut out: Vec<Vec<String>> = Vec::with_capacity(offsets.len());
    for offset in offsets {
        let row = rows.get(*offset as usize);
        let mut mapped = Vec::with_capacity(columns);
        for col in 0..columns {
            mapped.push(
                row.and_then(|row| row.get(col))
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        out.push(mapped);
    }
    encode_tsv(&out)
}

async fn copy_displayed_tsv(
    client: &rain_client::RainClient,
    path: &SpreadsheetPath,
    sheet: &str,
    range: CellRange,
) -> Result<String, ClientError> {
    let mut cells = Vec::new();
    let mut from = None;
    let mut pages = 0usize;
    loop {
        pages += 1;
        if pages > 200 {
            break;
        }
        let page = client
            .read_spreadsheet_cells(path, Some(sheet), Some(range), from, Some(2000))
            .await?;
        let next = page.next;
        cells.extend(page.cells);
        match next {
            Some(next) => from = Some(next),
            None => break,
        }
    }
    let sel_rows = u64::from(range.end.row - range.start.row + 1);
    let sel_cols = u64::from(range.end.column - range.start.column + 1);
    let mut max_rel_row = 0u64;
    let mut max_rel_col = 0u64;
    for cell in &cells {
        if cell.cell.row >= range.start.row && cell.cell.column >= range.start.column {
            max_rel_row = max_rel_row.max(u64::from(cell.cell.row - range.start.row) + 1);
            max_rel_col = max_rel_col.max(u64::from(cell.cell.column - range.start.column) + 1);
        }
    }
    let (rows, cols) = if sel_rows.saturating_mul(sel_cols) <= TSV_EXACT_AREA {
        (sel_rows.max(1) as usize, sel_cols.max(1) as usize)
    } else {
        (max_rel_row.max(1) as usize, max_rel_col.max(1) as usize)
    };
    let mut grid = vec![vec![String::new(); cols]; rows];
    for cell in cells {
        if cell.cell.row < range.start.row || cell.cell.column < range.start.column {
            continue;
        }
        let r = (cell.cell.row - range.start.row) as usize;
        let c = (cell.cell.column - range.start.column) as usize;
        if r < rows && c < cols {
            grid[r][c] = cell.displayed;
        }
    }
    Ok(encode_tsv(&grid))
}
