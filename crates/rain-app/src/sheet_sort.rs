//! Sort dialog state and table range recognition for the Spreadsheet window.

use rain_core::{CellRange, CellRef, EditOp, SortColumn, SortDirection, SpreadsheetPath};
use rune::{Key, KeyEvent, Tx};

use crate::app::RainApp;
use crate::sheet_filter::{ColumnKind, TableBounds, column_kind, detect_table};
use crate::spreadsheet::SpreadsheetState;
use crate::spreadsheet_edit::EditMode;

pub const SORT_DIALOG_KEY: &str = "sheet-sort-dialog";
pub const SORT_HEADING_KEY: &str = "sheet-sort-heading";
pub const SORT_APPLY_KEY: &str = "sheet-sort-apply";
pub const SORT_CANCEL_KEY: &str = "sheet-sort-cancel";
pub const SORT_ERROR_KEY: &str = "sheet-sort-error";
pub const SORT_OUTLINE_KEY: &str = "sheet-sort-outline";

pub fn sort_column_key(col0: usize) -> String {
    format!("sheet-sort-col-{col0}")
}

#[derive(Clone, Debug, PartialEq)]
pub struct SortDialogState {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub range: CellRange,
    pub heading_row: bool,
    pub order: Vec<SortColumn>,
    pub focus: usize,
    pub error: Option<String>,
    pub multi: bool,
}

impl SortDialogState {
    pub fn range_columns(&self) -> Vec<u32> {
        (self.range.start.column..=self.range.end.column).collect()
    }

    pub fn controls(&self) -> usize {
        1 + self.range_columns().len() + 2
    }

    pub fn apply_index(&self) -> usize {
        1 + self.range_columns().len()
    }

    pub fn cancel_index(&self) -> usize {
        self.apply_index() + 1
    }

    pub fn direction_for(&self, column: u32) -> Option<SortDirection> {
        self.order
            .iter()
            .find(|entry| entry.column == column)
            .map(|entry| entry.direction)
    }

    pub fn cycle_column(&mut self, column: u32) {
        if let Some(index) = self
            .order
            .iter()
            .position(|entry| entry.column == column)
        {
            match self.order[index].direction {
                SortDirection::Asc => {
                    self.order[index].direction = SortDirection::Desc;
                }
                SortDirection::Desc => {
                    self.order.remove(index);
                }
            }
        } else {
            self.order.push(SortColumn {
                column,
                direction: SortDirection::Asc,
            });
        }
        self.error = None;
    }

    pub fn control_key(&self, index: usize) -> String {
        let columns = self.range_columns();
        if index == 0 {
            SORT_HEADING_KEY.to_owned()
        } else if index <= columns.len() {
            sort_column_key((columns[index - 1] - 1) as usize)
        } else if index == self.apply_index() {
            SORT_APPLY_KEY.to_owned()
        } else {
            SORT_CANCEL_KEY.to_owned()
        }
    }
}

/// Sort menu label for the given column kind and direction.
pub fn sort_action_label(kind: ColumnKind, direction: SortDirection) -> &'static str {
    match (kind, direction) {
        (ColumnKind::Number, SortDirection::Asc) => "Smallest first",
        (ColumnKind::Number, SortDirection::Desc) => "Largest first",
        (ColumnKind::Date, SortDirection::Asc) => "Oldest first",
        (ColumnKind::Date, SortDirection::Desc) => "Newest first",
        (ColumnKind::Text, SortDirection::Asc) => "Sort A to Z",
        (ColumnKind::Text, SortDirection::Desc) => "Sort Z to A",
    }
}

pub fn sort_column_kind(state: &SpreadsheetState, table: TableBounds, column0: u32) -> ColumnKind {
    column_kind(state, table, column0)
}

/// Detects the table around a selected column/cell for sorting.
pub fn sort_table_around(state: &SpreadsheetState, column0: usize) -> Option<TableBounds> {
    let table = detect_table(state, column0)?;
    let selected_col = column0 as u32;
    if selected_col < table.start_col || selected_col > table.end_col {
        return None;
    }
    Some(table)
}

pub fn range_from_table(table: TableBounds) -> CellRange {
    CellRange {
        start: CellRef::new(table.start_row + 1, table.start_col + 1),
        end: CellRef::new(table.end_row + 1, table.end_col + 1),
    }
}

impl RainApp {
    pub(crate) fn open_sort_dialog(
        &mut self,
        column0: usize,
        direction: SortDirection,
        multi: bool,
        tx: &mut Tx,
    ) {
        if !self.sheet_can_edit() {
            return;
        }
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let Some(table) = sort_table_around(&self.spreadsheet, column0) else {
            self.spreadsheet.edit.notice =
                Some("Select a cell or column in a table to sort.".to_owned());
            return;
        };
        let range = range_from_table(table);
        if range.end.row <= range.start.row && table.heading_row {
            self.spreadsheet.edit.notice = Some("This table has no data rows to sort.".to_owned());
            return;
        }
        let column = column0 as u32 + 1;
        if column < range.start.column || column > range.end.column {
            self.spreadsheet.edit.notice =
                Some("Select a column inside the table to sort.".to_owned());
            return;
        }
        let stage = SortDialogState {
            path,
            sheet,
            range,
            heading_row: table.heading_row,
            order: vec![SortColumn { column, direction }],
            focus: 0,
            error: None,
            multi,
        };
        let apply = stage.apply_index();
        let key = stage.control_key(apply);
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.filters.panel = None;
        self.spreadsheet.sort_dialog = Some(SortDialogState {
            focus: apply,
            ..stage
        });
        tx.focus_when_shown(&key, false);
    }

    pub(crate) fn close_sort_dialog(&mut self, tx: &mut Tx) {
        if self.spreadsheet.sort_dialog.take().is_some() {
            self.focus_sheet_surface(tx);
        }
    }

    pub(crate) fn apply_sort_dialog(&mut self, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.clone() else {
            return;
        };
        if self.spreadsheet.path.as_ref() != Some(&dialog.path)
            || self.spreadsheet.active_sheet_name() != Some(dialog.sheet.as_str())
        {
            self.spreadsheet.sort_dialog = None;
            return;
        }
        if self.spreadsheet.filters.has_filter(&dialog.sheet) {
            if let Some(active) = self.spreadsheet.sort_dialog.as_mut() {
                active.error = Some(
                    "Clear the filter before sorting. Sorting would also move hidden rows."
                        .to_owned(),
                );
            }
            return;
        }
        if dialog.order.is_empty() {
            if let Some(active) = self.spreadsheet.sort_dialog.as_mut() {
                active.error = Some("Choose at least one column to sort by.".to_owned());
            }
            return;
        }
        let op = EditOp::Sort {
            sheet: dialog.sheet.clone(),
            range: dialog.range,
            columns: dialog.order.clone(),
            heading_row: dialog.heading_row,
            restore: None,
        };
        self.spreadsheet.sort_dialog = None;
        self.enqueue_sheet_ops_path_checked(dialog.path, vec![op], false);
        self.focus_sheet_surface(tx);
    }

    pub(crate) fn handle_sort_dialog_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(dialog) = self.spreadsheet.sort_dialog.clone() else {
            return false;
        };
        let controls = dialog.controls();
        match &ev.key {
            Key::Escape => {
                self.close_sort_dialog(tx);
            }
            Key::Tab => {
                let next = if ev.mods.shift {
                    (dialog.focus + controls - 1) % controls
                } else {
                    (dialog.focus + 1) % controls
                };
                self.focus_sort_control(next, tx);
            }
            Key::Down => {
                self.focus_sort_control((dialog.focus + 1) % controls, tx);
            }
            Key::Up => {
                self.focus_sort_control((dialog.focus + controls - 1) % controls, tx);
            }
            Key::Home => self.focus_sort_control(0, tx),
            Key::End => self.focus_sort_control(controls - 1, tx),
            Key::Enter => {
                self.activate_sort_control(dialog.focus, tx);
            }
            Key::Text(text) if text == " " => {
                self.activate_sort_control(dialog.focus, tx);
            }
            Key::Right | Key::Left if dialog.focus >= 1 && dialog.focus <= dialog.range_columns().len() => {
                let columns = dialog.range_columns();
                let column = columns[dialog.focus - 1];
                if let Some(active) = self.spreadsheet.sort_dialog.as_mut() {
                    active.cycle_column(column);
                    active.error = None;
                }
            }
            _ => {}
        }
        true
    }

    fn focus_sort_control(&mut self, index: usize, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        dialog.focus = index.min(dialog.controls().saturating_sub(1));
        let key = dialog.control_key(dialog.focus);
        tx.focus_when_shown(&key, false);
    }

    pub(crate) fn activate_sort_control(&mut self, index: usize, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        let columns = dialog.range_columns();
        if index == 0 {
            dialog.heading_row = !dialog.heading_row;
            dialog.error = None;
        } else if index <= columns.len() {
            let column = columns[index - 1];
            dialog.cycle_column(column);
        } else if index == dialog.apply_index() {
            self.apply_sort_dialog(tx);
        } else {
            self.close_sort_dialog(tx);
        }
    }
}
