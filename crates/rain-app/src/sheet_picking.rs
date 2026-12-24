//! Formula reference picking during cell and formula-bar editing.

use rain_core::{CellRange, CellRef, MAX_COLUMNS, MAX_ROWS, ReferenceKind};
use rune::{Key, KeyEvent, Tx};

use crate::app::{ActiveView, RainApp};
use crate::reference_pick::{
    addition_separator, cycle_reference_absolute, format_cell_selection, format_whole_columns,
    format_whole_rows, insert_reference, last_picked_reference, may_insert_reference,
    replace_picked,
};
use crate::spreadsheet::SHEET_GRID_KEY;
use crate::spreadsheet_edit::{
    EditMode, EditOrigin, SHEET_CELL_EDITOR_KEY, SHEET_FORMULA_INPUT_KEY,
};
use crate::ui::grid::{
    GridCellPos, GridPointerPhase, GridPointerPick, GridSelection, GridSelectionKind,
};

impl RainApp {
    /// Key that should hold focus for the current edit surface.
    pub(crate) fn editor_focus_key(&self) -> &'static str {
        let edit = &self.spreadsheet.edit;
        if edit.mode == EditMode::Select {
            return SHEET_GRID_KEY;
        }
        let active = self.spreadsheet.active_sheet_name();
        let on_edit_sheet = active.is_some() && active == edit.edit_sheet.as_deref();
        if !on_edit_sheet || edit.origin == EditOrigin::FormulaBar {
            SHEET_FORMULA_INPUT_KEY
        } else {
            SHEET_CELL_EDITOR_KEY
        }
    }

    pub(crate) fn focus_edit_surface(&self, tx: &mut Tx) {
        tx.focus_when_shown(self.editor_focus_key(), false);
    }

    pub(crate) fn active_edit_text_and_caret(&self) -> (String, usize) {
        let edit = &self.spreadsheet.edit;
        match edit.origin {
            EditOrigin::Cell => (edit.buffer.text.clone(), edit.buffer.focus),
            EditOrigin::FormulaBar => (edit.formula_buffer.text.clone(), edit.formula_buffer.focus),
        }
    }

    /// True when a click on another Sheet tab may keep the edit open for picking.
    pub(crate) fn formula_pick_fits(&self) -> bool {
        if self.spreadsheet.edit.mode == EditMode::Select {
            return false;
        }
        let (text, caret) = self.active_edit_text_and_caret();
        if !text.starts_with('=') {
            return false;
        }
        may_insert_reference(&text, caret).is_some()
            || (self.spreadsheet.edit.arrow_pick_mode
                && last_picked_reference(&text, caret).is_some())
    }

    fn apply_picked_text(&mut self, text: String, caret: usize) {
        let edit = &mut self.spreadsheet.edit;
        edit.buffer.replace_text_recorded(text.clone());
        edit.formula_buffer.replace_text(text);
        edit.buffer.set_caret(caret);
        edit.formula_buffer.set_caret(caret);
        edit.arrow_pick_mode = true;
    }

    /// Re-checks whether arrows should pick after typed text in an existing formula.
    pub(crate) fn update_arrow_picking_after_typing(&mut self, origin: EditOrigin) {
        let (text, caret) = match origin {
            EditOrigin::Cell => {
                let edit = &self.spreadsheet.edit;
                (edit.buffer.text.clone(), edit.buffer.focus)
            }
            EditOrigin::FormulaBar => {
                let edit = &self.spreadsheet.edit;
                (edit.formula_buffer.text.clone(), edit.formula_buffer.focus)
            }
        };
        let edit = &mut self.spreadsheet.edit;
        if !text.starts_with('=') {
            edit.arrow_pick_mode = false;
            return;
        }
        if may_insert_reference(&text, caret).is_some() {
            edit.arrow_pick_mode = true;
        }
    }

    fn reference_for_grid_selection(
        &self,
        selection: GridSelection,
        target_sheet: &str,
        edit_sheet: &str,
    ) -> String {
        let (top, bottom, left, right) = selection.bounds(
            rain_core::MAX_ROWS as usize,
            rain_core::MAX_COLUMNS as usize,
        );
        match selection.kind {
            GridSelectionKind::Rows => {
                format_whole_rows(target_sheet, edit_sheet, top as u32 + 1, bottom as u32 + 1)
            }
            GridSelectionKind::Columns => {
                format_whole_columns(target_sheet, edit_sheet, left as u32 + 1, right as u32 + 1)
            }
            GridSelectionKind::Cells => format_cell_selection(
                target_sheet,
                edit_sheet,
                CellRange {
                    start: CellRef::new(top as u32 + 1, left as u32 + 1),
                    end: CellRef::new(bottom as u32 + 1, right as u32 + 1),
                },
            ),
        }
    }

    fn select_picked_range(&mut self, range: CellRange, kind: GridSelectionKind) {
        let top = range.start.row.min(range.end.row).saturating_sub(1) as usize;
        let bottom = range.start.row.max(range.end.row).saturating_sub(1) as usize;
        let left = range.start.column.min(range.end.column).saturating_sub(1) as usize;
        let right = range.start.column.max(range.end.column).saturating_sub(1) as usize;
        let next = match kind {
            GridSelectionKind::Cells => {
                if top == bottom && left == right {
                    GridSelection::single(top, left)
                } else {
                    GridSelection::cells(
                        GridCellPos::new(top, left),
                        GridCellPos::new(bottom, right),
                    )
                }
            }
            GridSelectionKind::Rows => GridSelection {
                anchor: GridCellPos::new(top, 0),
                focus: GridCellPos::new(bottom, 0),
                kind: GridSelectionKind::Rows,
            },
            GridSelectionKind::Columns => GridSelection {
                anchor: GridCellPos::new(0, left),
                focus: GridCellPos::new(0, right),
                kind: GridSelectionKind::Columns,
            },
        };
        self.spreadsheet.set_selection(next);
    }

    /// Handles a pointer down or drag on the grid while a formula is being edited.
    pub(crate) fn handle_grid_pointer_pick(&mut self, pick: GridPointerPick, tx: &mut Tx) -> bool {
        if self.active_view != ActiveView::Spreadsheet
            || !self.sheet_can_edit()
            || self.spreadsheet.edit.mode == EditMode::Select
        {
            return false;
        }
        let (text, caret) = self.active_edit_text_and_caret();
        if !text.starts_with('=') {
            return false;
        }
        let Some(edit_sheet) = self.spreadsheet.edit.edit_sheet.clone() else {
            return false;
        };
        let Some(target_sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return false;
        };
        let editable =
            self.spreadsheet.edit.arrow_pick_mode || may_insert_reference(&text, caret).is_some();
        if !editable {
            return false;
        }
        let reference =
            self.reference_for_grid_selection(pick.selection, &target_sheet, &edit_sheet);
        let region = self.spreadsheet.sheet_region;
        let outcome = if pick.mods.cmd
            && pick.phase == GridPointerPhase::Down
            && let Some(separator) = addition_separator(&text, caret, region)
        {
            let mut next = String::with_capacity(text.len() + separator.len() + reference.len());
            next.push_str(&text[..caret]);
            next.push_str(separator);
            next.push_str(&reference);
            next.push_str(&text[caret..]);
            let caret = caret + separator.len() + reference.len();
            Some(crate::reference_pick::TextEditOutcome { text: next, caret })
        } else if self.spreadsheet.edit.arrow_pick_mode
            && last_picked_reference(&text, caret).is_some()
        {
            replace_picked(&text, caret, &reference)
        } else {
            may_insert_reference(&text, caret).map(|at| insert_reference(&text, at, &reference))
        };
        let Some(outcome) = outcome else {
            return false;
        };
        self.apply_picked_text(outcome.text, outcome.caret);
        self.spreadsheet.set_selection(pick.selection);
        self.focus_edit_surface(tx);
        true
    }

    /// Picks the cell being edited from a click on its own editor box.
    pub(crate) fn handle_self_cell_pick(&mut self, tx: &mut Tx) -> bool {
        if self.active_view != ActiveView::Spreadsheet
            || !self.sheet_can_edit()
            || self.spreadsheet.edit.mode == EditMode::Select
        {
            return false;
        }
        let (text, caret) = self.active_edit_text_and_caret();
        if !text.starts_with('=') {
            return false;
        }
        let editable =
            self.spreadsheet.edit.arrow_pick_mode || may_insert_reference(&text, caret).is_some();
        if !editable {
            return false;
        }
        let Some(edit_sheet) = self.spreadsheet.edit.edit_sheet.clone() else {
            return false;
        };
        let Some(cell) = self.spreadsheet.edit.edit_cell else {
            return false;
        };
        let Some(target_sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return false;
        };
        let reference = crate::reference_pick::format_cell_selection(
            &target_sheet,
            &edit_sheet,
            CellRange::single(cell),
        );
        let outcome = if self.spreadsheet.edit.arrow_pick_mode
            && last_picked_reference(&text, caret).is_some()
        {
            replace_picked(&text, caret, &reference)
        } else {
            may_insert_reference(&text, caret).map(|at| insert_reference(&text, at, &reference))
        };
        let Some(outcome) = outcome else {
            return false;
        };
        self.apply_picked_text(outcome.text, outcome.caret);
        self.focus_edit_surface(tx);
        true
    }

    fn cell_from_target(
        row: i64,
        column: i64,
        moved_row: i64,
        moved_column: i64,
    ) -> (CellRef, CellRef) {
        let clamp = |value: i64, max: i64| value.clamp(1, max);
        let a = CellRef::new(
            clamp(row, MAX_ROWS as i64) as u32,
            clamp(column, MAX_COLUMNS as i64) as u32,
        );
        let b = CellRef::new(
            clamp(moved_row, MAX_ROWS as i64) as u32,
            clamp(moved_column, MAX_COLUMNS as i64) as u32,
        );
        let range = CellRange {
            start: CellRef::new(a.row.min(b.row), a.column.min(b.column)),
            end: CellRef::new(a.row.max(b.row), a.column.max(b.column)),
        };
        (range.start, range.end)
    }

    fn arrow_pick(&mut self, key: &Key, shift: bool) -> bool {
        let (text, caret) = self.active_edit_text_and_caret();
        if !text.starts_with('=') {
            return false;
        }
        let Some(edit_sheet) = self.spreadsheet.edit.edit_sheet.clone() else {
            return false;
        };
        let Some(visible_sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return false;
        };
        let (dr, dc): (i64, i64) = match key {
            Key::Left => (0, -1),
            Key::Right => (0, 1),
            Key::Up => (-1, 0),
            Key::Down => (1, 0),
            _ => return false,
        };
        if let Some(picked) = last_picked_reference(&text, caret) {
            let replacement: Option<(String, CellRange, GridSelectionKind)> = match &picked.kind {
                ReferenceKind::Cells { start, end } => {
                    let end = end.unwrap_or(*start);
                    let (row1, col1) = (i64::from(start.row), i64::from(start.column));
                    let (row2, col2) = (i64::from(end.row), i64::from(end.column));
                    let move_row_a = |delta: i64| {
                        if delta == 0 {
                            row1 as u32
                        } else {
                            self.spreadsheet
                                .shift_visible_row(&visible_sheet, row1 as u32, delta)
                        }
                    };
                    let move_row_b = |delta: i64| {
                        if delta == 0 {
                            row2 as u32
                        } else {
                            self.spreadsheet
                                .shift_visible_row(&visible_sheet, row2 as u32, delta)
                        }
                    };
                    let (a_row, a_col, b_row, b_col) = if shift {
                        (row1, col1, i64::from(move_row_b(dr)), col2 + dc)
                    } else {
                        (
                            i64::from(move_row_a(dr)),
                            col1 + dc,
                            i64::from(move_row_b(dr)),
                            col2 + dc,
                        )
                    };
                    let (a, b) = Self::cell_from_target(a_row, a_col, b_row, b_col);
                    let range = CellRange {
                        start: CellRef::new(a.row.min(b.row), a.column.min(b.column)),
                        end: CellRef::new(a.row.max(b.row), a.column.max(b.column)),
                    };
                    let text = format_cell_selection(&visible_sheet, &edit_sheet, range);
                    Some((text, range, GridSelectionKind::Cells))
                }
                ReferenceKind::Columns { start, end, .. } => {
                    if dr != 0 {
                        return false;
                    }
                    let (a, b) = if shift {
                        (i64::from(*start), i64::from(*end) + dc)
                    } else {
                        (i64::from(*start) + dc, i64::from(*end) + dc)
                    };
                    let clamp = |v: i64| v.clamp(1, MAX_COLUMNS as i64) as u32;
                    let (a, b) = (clamp(a), clamp(b));
                    let (left, right) = (a.min(b), a.max(b));
                    let range = CellRange {
                        start: CellRef::new(1, left),
                        end: CellRef::new(MAX_ROWS, right),
                    };
                    let text = format_whole_columns(&visible_sheet, &edit_sheet, left, right);
                    Some((text, range, GridSelectionKind::Columns))
                }
                ReferenceKind::Rows { start, end, .. } => {
                    if dc != 0 {
                        return false;
                    }
                    let (a, b) = if shift {
                        (
                            i64::from(*start),
                            i64::from(self.spreadsheet.shift_visible_row(&visible_sheet, *end, dr)),
                        )
                    } else {
                        (
                            i64::from(self.spreadsheet.shift_visible_row(
                                &visible_sheet,
                                *start,
                                dr,
                            )),
                            i64::from(self.spreadsheet.shift_visible_row(&visible_sheet, *end, dr)),
                        )
                    };
                    let clamp = |v: i64| v.clamp(1, MAX_ROWS as i64) as u32;
                    let (a, b) = (clamp(a), clamp(b));
                    let (top, bottom) = (a.min(b), a.max(b));
                    let range = CellRange {
                        start: CellRef::new(top, 1),
                        end: CellRef::new(bottom, MAX_COLUMNS),
                    };
                    let text = format_whole_rows(&visible_sheet, &edit_sheet, top, bottom);
                    Some((text, range, GridSelectionKind::Rows))
                }
            };
            let Some((reference, range, kind)) = replacement else {
                return false;
            };
            let Some(outcome) = replace_picked(&text, caret, &reference) else {
                return false;
            };
            self.apply_picked_text(outcome.text, outcome.caret);
            self.select_picked_range(range, kind);
            return true;
        }
        let Some(at) = may_insert_reference(&text, caret) else {
            return false;
        };
        let edit_cell = self
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| self.spreadsheet.selected_cell_ref());
        let base = if visible_sheet == edit_sheet {
            edit_cell
        } else {
            let anchor = self.spreadsheet.selection.anchor;
            CellRef::new(
                anchor.row.saturating_add(1) as u32,
                anchor.col.saturating_add(1) as u32,
            )
        };
        let (row, column) = (i64::from(base.row), i64::from(base.column));
        let moved_row = if dr == 0 {
            row
        } else {
            i64::from(
                self.spreadsheet
                    .shift_visible_row(&visible_sheet, base.row, dr),
            )
        };
        let range = if shift {
            let (a, b) = Self::cell_from_target(row, column, moved_row, column + dc);
            CellRange {
                start: CellRef::new(a.row.min(b.row), a.column.min(b.column)),
                end: CellRef::new(a.row.max(b.row), a.column.max(b.column)),
            }
        } else {
            let cell = CellRef::new(
                moved_row.clamp(1, MAX_ROWS as i64) as u32,
                (column + dc).clamp(1, MAX_COLUMNS as i64) as u32,
            );
            CellRange {
                start: cell,
                end: cell,
            }
        };
        let reference = format_cell_selection(&visible_sheet, &edit_sheet, range);
        let outcome = insert_reference(&text, at, &reference);
        self.apply_picked_text(outcome.text, outcome.caret);
        self.select_picked_range(range, GridSelectionKind::Cells);
        true
    }

    /// Handles F2, F4 and arrow-key picking while a cell is being edited.
    ///
    /// Returns Some(true) when the key was consumed, Some(false) when the focused text
    /// field should handle the key itself, and None when the normal edit key handler applies.
    pub(crate) fn handle_pick_key_preview(&mut self, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
        if self.active_view != ActiveView::Spreadsheet
            || self.spreadsheet.edit.mode == EditMode::Select
        {
            return None;
        }
        if !self.sheet_can_edit() {
            return None;
        }
        match &ev.key {
            Key::Function(2) => {
                if self.spreadsheet.edit.mode == EditMode::Replace
                    && !self.spreadsheet.edit.buffer.text.starts_with('=')
                {
                    self.spreadsheet.edit.mode = EditMode::Edit;
                    self.spreadsheet.edit.arrow_pick_mode = false;
                } else {
                    self.spreadsheet.edit.arrow_pick_mode = !self.spreadsheet.edit.arrow_pick_mode;
                }
                self.focus_edit_surface(tx);
                Some(true)
            }
            Key::Function(4) => {
                let (text, caret) = self.active_edit_text_and_caret();
                if let Some(outcome) = cycle_reference_absolute(&text, caret) {
                    self.apply_picked_text(outcome.text, outcome.caret);
                    self.focus_edit_surface(tx);
                }
                Some(true)
            }
            Key::Left | Key::Right | Key::Up | Key::Down => {
                let is_formula = self.spreadsheet.edit.buffer.text.starts_with('=');
                if !is_formula {
                    return None;
                }
                if ev.mods.cmd || ev.mods.alt || ev.mods.ctrl {
                    return Some(false);
                }
                if !self.spreadsheet.edit.arrow_pick_mode {
                    return Some(false);
                }
                let applied = self.arrow_pick(&ev.key, ev.mods.shift);
                if applied {
                    self.focus_edit_surface(tx);
                }
                Some(applied)
            }
            _ => None,
        }
    }

    /// Switches back to the edited cell's Sheet and selects that cell.
    pub(crate) fn restore_edit_origin_selection(&mut self, tx: &mut Tx, focus: bool) {
        let Some(sheet) = self.spreadsheet.edit.edit_sheet.clone() else {
            return;
        };
        let Some(cell) = self.spreadsheet.edit.edit_cell else {
            return;
        };
        if self.spreadsheet.active_sheet_name() != Some(sheet.as_str()) {
            let index = self.spreadsheet.overview.as_ref().and_then(|overview| {
                overview
                    .sheets
                    .iter()
                    .position(|item| item.name.to_lowercase() == sheet.to_lowercase())
            });
            if let Some(index) = index {
                self.spreadsheet.set_active_sheet(index);
            }
        }
        if self.spreadsheet.active_sheet_name() == Some(sheet.as_str()) {
            let selection = GridSelection::single(
                cell.row.saturating_sub(1) as usize,
                cell.column.saturating_sub(1) as usize,
            );
            self.spreadsheet.set_selection(selection);
            self.spreadsheet.reveal_pending = true;
            self.spreadsheet.sync_edit_to_selection();
        }
        if focus {
            let key = if self.spreadsheet.edit.mode == EditMode::Select {
                SHEET_GRID_KEY
            } else {
                SHEET_CELL_EDITOR_KEY
            };
            tx.focus_when_shown(key, false);
        }
    }
}
