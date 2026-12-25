//! Sort dialog state and table range recognition for the Spreadsheet window.

use rain_core::{CellRange, CellRef, EditOp, SortColumn, SortDirection, SpreadsheetPath};
use rune::{Key, KeyEvent, Tx};

use crate::app::RainApp;
use crate::sheet_filter::{ColumnKind, TableBounds, column_kind, column_kind_known, detect_table};
use crate::spreadsheet::SpreadsheetState;
use crate::spreadsheet_edit::EditMode;

pub const SORT_DIALOG_KEY: &str = "sheet-sort-dialog";
pub const SORT_HEADING_KEY: &str = "sheet-sort-heading";
pub const SORT_APPLY_KEY: &str = "sheet-sort-apply";
pub const SORT_CANCEL_KEY: &str = "sheet-sort-cancel";
pub const SORT_ERROR_KEY: &str = "sheet-sort-error";
pub const SORT_OUTLINE_KEY: &str = "sheet-sort-outline";
pub const SORT_ADD_KEY: &str = "sheet-sort-add";

pub fn sort_level_column_key(level: usize) -> String {
    format!("sheet-sort-col-{level}")
}

pub fn sort_level_direction_key(level: usize) -> String {
    format!("sheet-sort-dir-{level}")
}

pub fn sort_level_remove_key(level: usize) -> String {
    format!("sheet-sort-remove-{level}")
}

pub fn sort_option_key(level: usize, field: SortField, option: usize) -> String {
    match field {
        SortField::Column => format!("sheet-sort-option-col-{level}-{option}"),
        SortField::Direction => format!("sheet-sort-option-dir-{level}-{option}"),
    }
}

pub fn sort_dropdown_key(level: usize, field: SortField) -> String {
    match field {
        SortField::Column => format!("sheet-sort-dropdown-col-{level}"),
        SortField::Direction => format!("sheet-sort-dropdown-dir-{level}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortField {
    Column,
    Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortFocus {
    Heading,
    LevelColumn(usize),
    LevelDirection(usize),
    LevelRemove(usize),
    Add,
    Apply,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SortDropdownState {
    pub level: usize,
    pub field: SortField,
    pub highlight: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SortDialogState {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub range: CellRange,
    pub heading_row: bool,
    pub order: Vec<SortColumn>,
    pub focus: SortFocus,
    pub error: Option<String>,
    pub multi: bool,
    pub dropdown: Option<SortDropdownState>,
}

impl SortDialogState {
    pub fn range_columns(&self) -> Vec<u32> {
        (self.range.start.column..=self.range.end.column).collect()
    }

    pub fn table_bounds(&self) -> TableBounds {
        TableBounds {
            start_row: self.range.start.row - 1,
            end_row: self.range.end.row - 1,
            start_col: self.range.start.column - 1,
            end_col: self.range.end.column - 1,
            heading_row: self.heading_row,
        }
    }

    /// Rows that will actually move. With a heading row the first row stays put.
    pub fn moving_range(&self) -> CellRange {
        if self.heading_row && self.range.start.row < self.range.end.row {
            CellRange {
                start: CellRef::new(self.range.start.row + 1, self.range.start.column),
                end: self.range.end,
            }
        } else {
            self.range
        }
    }

    pub fn moving_row_count(&self) -> u32 {
        let range = self.moving_range();
        range
            .end
            .row
            .saturating_sub(range.start.row)
            .saturating_add(1)
    }

    pub fn direction_for(&self, column: u32) -> Option<SortDirection> {
        self.order
            .iter()
            .find(|entry| entry.column == column)
            .map(|entry| entry.direction)
    }

    pub fn column_kind_for_level(
        &self,
        state: &SpreadsheetState,
        level: usize,
    ) -> Option<ColumnKind> {
        self.order.get(level).and_then(|entry| {
            column_kind_known(state, self.table_bounds(), entry.column.saturating_sub(1))
        })
    }

    pub fn column_options(&self, level: usize) -> Vec<u32> {
        let Some(current) = self.order.get(level).map(|entry| entry.column) else {
            return Vec::new();
        };
        self.range_columns()
            .into_iter()
            .filter(|column| {
                *column == current
                    || !self
                        .order
                        .iter()
                        .enumerate()
                        .any(|(other, entry)| other != level && entry.column == *column)
            })
            .collect()
    }

    pub fn unused_columns(&self) -> Vec<u32> {
        self.range_columns()
            .into_iter()
            .filter(|column| !self.order.iter().any(|entry| entry.column == *column))
            .collect()
    }

    pub fn has_remove_controls(&self) -> bool {
        self.order.len() > 1
    }

    pub fn controls(&self) -> Vec<SortFocus> {
        let mut out = vec![SortFocus::Heading];
        let remove = self.has_remove_controls();
        for level in 0..self.order.len() {
            out.push(SortFocus::LevelColumn(level));
            out.push(SortFocus::LevelDirection(level));
            if remove {
                out.push(SortFocus::LevelRemove(level));
            }
        }
        if !self.unused_columns().is_empty() {
            out.push(SortFocus::Add);
        }
        out.push(SortFocus::Apply);
        out.push(SortFocus::Cancel);
        out
    }

    pub fn control_key_for(&self, focus: SortFocus) -> String {
        match focus {
            SortFocus::Heading => SORT_HEADING_KEY.to_owned(),
            SortFocus::LevelColumn(level) => sort_level_column_key(level),
            SortFocus::LevelDirection(level) => sort_level_direction_key(level),
            SortFocus::LevelRemove(level) => sort_level_remove_key(level),
            SortFocus::Add => SORT_ADD_KEY.to_owned(),
            SortFocus::Apply => SORT_APPLY_KEY.to_owned(),
            SortFocus::Cancel => SORT_CANCEL_KEY.to_owned(),
        }
    }

    pub fn control_key(&self) -> String {
        self.control_key_for(self.focus)
    }

    fn options_for(&self, level: usize, field: SortField) -> usize {
        match field {
            SortField::Column => self.column_options(level).len(),
            SortField::Direction => 2,
        }
    }
}

/// Direction wording shown inside the sort dialog. Unknown kinds use neutral words.
pub fn sort_direction_label(kind: Option<ColumnKind>, direction: SortDirection) -> &'static str {
    match (kind, direction) {
        (Some(ColumnKind::Number), SortDirection::Asc) => "Smallest first",
        (Some(ColumnKind::Number), SortDirection::Desc) => "Largest first",
        (Some(ColumnKind::Date), SortDirection::Asc) => "Oldest first",
        (Some(ColumnKind::Date), SortDirection::Desc) => "Newest first",
        (Some(ColumnKind::Text), SortDirection::Asc) => "A to Z",
        (Some(ColumnKind::Text), SortDirection::Desc) => "Z to A",
        (None, SortDirection::Asc) => "Ascending",
        (None, SortDirection::Desc) => "Descending",
    }
}

/// Column-menu wording: a complete action sentence. Unknown kinds use neutral words.
pub fn sort_menu_label(kind: Option<ColumnKind>, direction: SortDirection) -> &'static str {
    match (kind, direction) {
        (Some(ColumnKind::Number), SortDirection::Asc) => "Sort smallest first",
        (Some(ColumnKind::Number), SortDirection::Desc) => "Sort largest first",
        (Some(ColumnKind::Date), SortDirection::Asc) => "Sort oldest first",
        (Some(ColumnKind::Date), SortDirection::Desc) => "Sort newest first",
        (Some(ColumnKind::Text), SortDirection::Asc) => "Sort A to Z",
        (Some(ColumnKind::Text), SortDirection::Desc) => "Sort Z to A",
        (None, SortDirection::Asc) => "Sort ascending",
        (None, SortDirection::Desc) => "Sort descending",
    }
}

pub fn sort_column_kind(
    state: &SpreadsheetState,
    table: TableBounds,
    column0: u32,
) -> Option<ColumnKind> {
    column_kind_known(state, table, column0).or_else(|| {
        Some(column_kind(state, table, column0)).filter(|kind| *kind != ColumnKind::Text)
    })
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
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            self.spreadsheet.edit.notice = Some(format!("Could not sort because {reason}."));
            return;
        }
        if self.sheet_has_pending_saves_for(&path) || !self.spreadsheet.overview_is_current() {
            self.spreadsheet.pending_dialog = Some(crate::spreadsheet::PendingSheetDialog::Sort {
                path,
                sheet,
                column0,
                direction,
                multi,
            });
            return;
        }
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
            focus: SortFocus::Apply,
            error: None,
            multi,
            dropdown: None,
        };
        let key = stage.control_key();
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.filters.panel = None;
        self.spreadsheet.sort_dialog = Some(stage);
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

    fn focus_sort(&mut self, focus: SortFocus, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        dialog.focus = focus;
        dialog.dropdown = None;
        let key = dialog.control_key();
        tx.focus_when_shown(&key, false);
    }

    pub(crate) fn sort_dialog_toggle_heading(&mut self, tx: &mut Tx) {
        if let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() {
            dialog.heading_row = !dialog.heading_row;
            dialog.error = None;
            dialog.dropdown = None;
            let key = dialog.control_key();
            tx.focus_when_shown(&key, false);
        }
    }

    pub(crate) fn sort_dialog_add_level(&mut self, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        let Some(column) = dialog.unused_columns().into_iter().next() else {
            return;
        };
        dialog.order.push(SortColumn {
            column,
            direction: SortDirection::Asc,
        });
        let level = dialog.order.len() - 1;
        dialog.error = None;
        dialog.dropdown = None;
        self.focus_sort(SortFocus::LevelColumn(level), tx);
    }

    pub(crate) fn sort_dialog_remove_level(&mut self, level: usize, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        if dialog.order.len() <= 1 || level >= dialog.order.len() {
            return;
        }
        dialog.order.remove(level);
        dialog.error = None;
        dialog.dropdown = None;
        let next_level = level.min(dialog.order.len().saturating_sub(1));
        self.focus_sort(SortFocus::LevelDirection(next_level), tx);
    }

    pub(crate) fn sort_dialog_open_dropdown(
        &mut self,
        level: usize,
        field: SortField,
        tx: &mut Tx,
    ) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        if level >= dialog.order.len() {
            return;
        }
        let already = dialog
            .dropdown
            .as_ref()
            .is_some_and(|open| open.level == level && open.field == field);
        if already {
            dialog.dropdown = None;
            let key = dialog.control_key_for(match field {
                SortField::Column => SortFocus::LevelColumn(level),
                SortField::Direction => SortFocus::LevelDirection(level),
            });
            tx.focus_when_shown(&key, false);
            return;
        }
        let highlight = match field {
            SortField::Column => {
                let current = dialog.order[level].column;
                dialog
                    .column_options(level)
                    .iter()
                    .position(|column| *column == current)
                    .unwrap_or(0)
            }
            SortField::Direction => match dialog.order[level].direction {
                SortDirection::Asc => 0,
                SortDirection::Desc => 1,
            },
        };
        dialog.focus = match field {
            SortField::Column => SortFocus::LevelColumn(level),
            SortField::Direction => SortFocus::LevelDirection(level),
        };
        dialog.dropdown = Some(SortDropdownState {
            level,
            field,
            highlight,
        });
        let key = dialog.control_key();
        tx.focus_when_shown(&key, false);
    }

    pub(crate) fn sort_dialog_select_option(
        &mut self,
        level: usize,
        field: SortField,
        option: usize,
        tx: &mut Tx,
    ) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        if level >= dialog.order.len() {
            return;
        }
        match field {
            SortField::Column => {
                let columns = dialog.column_options(level);
                let Some(column) = columns.get(option).copied() else {
                    return;
                };
                dialog.order[level].column = column;
            }
            SortField::Direction => {
                dialog.order[level].direction = if option == 0 {
                    SortDirection::Asc
                } else {
                    SortDirection::Desc
                };
            }
        }
        dialog.error = None;
        dialog.dropdown = None;
        let key = dialog.control_key_for(match field {
            SortField::Column => SortFocus::LevelColumn(level),
            SortField::Direction => SortFocus::LevelDirection(level),
        });
        tx.focus_when_shown(&key, false);
    }

    fn move_sort_focus(&mut self, delta: isize, tx: &mut Tx) {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() else {
            return;
        };
        let controls = dialog.controls();
        if controls.is_empty() {
            return;
        }
        let current = controls
            .iter()
            .position(|control| *control == dialog.focus)
            .unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(controls.len() as isize) as usize;
        let focus = controls[next];
        dialog.focus = focus;
        dialog.dropdown = None;
        let key = dialog.control_key();
        tx.focus_when_shown(&key, false);
    }

    fn sort_dropdown_option_count(&self, dropdown: &SortDropdownState) -> usize {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_ref() else {
            return 0;
        };
        dialog.options_for(dropdown.level, dropdown.field)
    }

    fn handle_sort_dropdown_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(dialog) = self.spreadsheet.sort_dialog.as_ref() else {
            return false;
        };
        let Some(open) = dialog.dropdown.clone() else {
            return false;
        };
        let count = self.sort_dropdown_option_count(&open);
        match &ev.key {
            Key::Escape => {
                if let Some(dialog) = self.spreadsheet.sort_dialog.as_mut() {
                    dialog.dropdown = None;
                    let key = dialog.control_key();
                    tx.focus_when_shown(&key, false);
                }
            }
            Key::Up => {
                if count > 0
                    && let Some(dialog) = self.spreadsheet.sort_dialog.as_mut()
                    && let Some(open) = dialog.dropdown.as_mut()
                {
                    open.highlight = (open.highlight + count - 1) % count;
                }
            }
            Key::Down => {
                if count > 0
                    && let Some(dialog) = self.spreadsheet.sort_dialog.as_mut()
                    && let Some(open) = dialog.dropdown.as_mut()
                {
                    open.highlight = (open.highlight + 1) % count;
                }
            }
            Key::Home => {
                if let Some(dialog) = self.spreadsheet.sort_dialog.as_mut()
                    && let Some(open) = dialog.dropdown.as_mut()
                {
                    open.highlight = 0;
                }
            }
            Key::End => {
                if let Some(dialog) = self.spreadsheet.sort_dialog.as_mut()
                    && let Some(open) = dialog.dropdown.as_mut()
                {
                    open.highlight = count.saturating_sub(1);
                }
            }
            Key::Enter => {
                self.sort_dialog_select_option(open.level, open.field, open.highlight, tx);
            }
            Key::Text(text) if text == " " => {
                self.sort_dialog_select_option(open.level, open.field, open.highlight, tx);
            }
            Key::Tab => {
                let delta = if ev.mods.shift { -1 } else { 1 };
                self.move_sort_focus(delta, tx);
            }
            _ => {}
        }
        true
    }

    pub(crate) fn handle_sort_dialog_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self
            .spreadsheet
            .sort_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.dropdown.is_some())
        {
            return self.handle_sort_dropdown_key(ev, tx);
        }
        let Some(dialog) = self.spreadsheet.sort_dialog.as_ref() else {
            return false;
        };
        let focus = dialog.focus;
        match &ev.key {
            Key::Escape => {
                self.close_sort_dialog(tx);
            }
            Key::Tab => {
                self.move_sort_focus(if ev.mods.shift { -1 } else { 1 }, tx);
            }
            Key::Down | Key::Right => {
                self.move_sort_focus(1, tx);
            }
            Key::Up | Key::Left => {
                self.move_sort_focus(-1, tx);
            }
            Key::Home => self.focus_sort(SortFocus::Heading, tx),
            Key::End => self.focus_sort(SortFocus::Cancel, tx),
            Key::Enter => self.activate_sort_focus(focus, tx),
            Key::Text(text) if text == " " => self.activate_sort_focus(focus, tx),
            _ => {}
        }
        true
    }

    pub(crate) fn activate_sort_focus(&mut self, focus: SortFocus, tx: &mut Tx) {
        match focus {
            SortFocus::Heading => self.sort_dialog_toggle_heading(tx),
            SortFocus::LevelColumn(level) => {
                self.sort_dialog_open_dropdown(level, SortField::Column, tx);
            }
            SortFocus::LevelDirection(level) => {
                self.sort_dialog_open_dropdown(level, SortField::Direction, tx);
            }
            SortFocus::LevelRemove(level) => self.sort_dialog_remove_level(level, tx),
            SortFocus::Add => self.sort_dialog_add_level(tx),
            SortFocus::Apply => self.apply_sort_dialog(tx),
            SortFocus::Cancel => self.close_sort_dialog(tx),
        }
    }
}
