//! Row, column and Sheet menus, Sheet tabs, inline rename and result refusals.

use std::collections::BTreeSet;

use rain_core::{
    CellRange, CellRef, EditBatch, EditOp, MAX_COLUMNS, MAX_ROWS, ResultChange, SpreadsheetPath,
    StructureChange, StructureMove,
};
use rune::{Key, TextEdit, Tx};

use crate::app::RainApp;
use crate::spreadsheet::{HEADING_HEIGHT, HEADING_WIDTH, SHEET_GRID_KEY};
use crate::spreadsheet_edit::{EditMode, PendingEdit, QueueItem};
use crate::ui::grid::{GridCellPos, GridSelection, GridSelectionKind};

pub const SHEET_TAB_RENAME_KEY: &str = "sheet-tab-rename";
pub const SHEET_TAB_ADD_KEY: &str = "sheet-tab-add";
pub const SHEET_MENU_ITEM_PREFIX: &str = "sheet-menu-";
pub const SHEET_REFUSAL_APPLY_KEY: &str = "sheet-refusal-apply";
pub const SHEET_REFUSAL_CANCEL_KEY: &str = "sheet-refusal-cancel";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SheetMenuTarget {
    Rows {
        sheet: String,
        top: u32,
        bottom: u32,
    },
    Columns {
        sheet: String,
        left: u32,
        right: u32,
    },
    Selection {
        sheet: String,
        top: u32,
        bottom: u32,
        left: u32,
        right: u32,
    },
    Sheet {
        index: usize,
        name: String,
    },
}

#[derive(Clone, Debug)]
pub struct SheetMenuState {
    pub target: SheetMenuTarget,
    pub anchor: [f32; 2],
    pub focus: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetMenuAction {
    InsertRowsAbove,
    InsertRowsBelow,
    DeleteRows,
    InsertColumnsLeft,
    InsertColumnsRight,
    DeleteColumns,
    RenameSheet,
    MoveSheetLeft,
    MoveSheetRight,
    DeleteSheet,
    SortAscending,
    SortDescending,
    SortMultiple,
    FilterColumn,
    ClearFilterColumn,
}

#[derive(Clone, Debug)]
pub struct SheetMenuEntry {
    pub key: &'static str,
    pub label: String,
    pub action: SheetMenuAction,
    pub disabled: bool,
    pub reason: Option<String>,
}

pub struct SheetRenameState {
    pub sheet: String,
    pub edit: TextEdit,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct SheetDragState {
    pub source: Option<usize>,
    pub target_gap: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct DraggedSheet {
    pub from: usize,
    pub name: String,
}

pub struct SheetResultRefusal {
    pub path: SpreadsheetPath,
    pub entry: PendingEdit,
    pub batch: EditBatch,
    pub message: String,
    pub changes: Vec<ResultChange>,
    pub total: usize,
    pub apply_label: String,
}

#[derive(Default)]
pub struct SheetChromeState {
    pub menu: Option<SheetMenuState>,
    pub rename: Option<SheetRenameState>,
    pub drag: SheetDragState,
    pub result_refusal: Option<SheetResultRefusal>,
    pub pending_open_sheet: Option<String>,
    pub pending_history_sheet: Option<(SpreadsheetPath, String)>,
    pub grid_rect: Option<[f32; 4]>,
    pub tab_rects: std::collections::HashMap<usize, [f32; 4]>,
    pub tabs_viewport_rect: Option<[f32; 4]>,
    pub tab_scroll_target: Option<usize>,
    pub focused_tab: Option<usize>,
    pub add_focused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetAxis {
    Rows,
    Columns,
}

impl SheetChromeState {
    pub fn close_menu(&mut self) {
        self.menu = None;
    }
}

pub fn column_label(mut col: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    chars.reverse();
    String::from_utf8(chars).unwrap_or_default()
}

fn row_selection_range(left: u32, right: u32) -> String {
    if left == right {
        left.to_string()
    } else {
        format!("{left}-{right}")
    }
}

fn col_selection_range(left: u32, right: u32) -> String {
    let left_label = column_label(left.saturating_sub(1) as usize);
    if left == right {
        left_label
    } else {
        format!(
            "{}-{}",
            left_label,
            column_label(right.saturating_sub(1) as usize)
        )
    }
}

fn rows_entries(top: u32, bottom: u32, rows: &mut Vec<SheetMenuEntry>) {
    let count = bottom.saturating_sub(top).saturating_add(1);
    let noun = if count == 1 { "row" } else { "rows" };
    let below_row = bottom.saturating_add(1);
    let below_fits = bottom < MAX_ROWS
        && below_row
            .checked_add(count.saturating_sub(1))
            .is_some_and(|end| end <= MAX_ROWS);
    let above_fits = top >= 1
        && top
            .checked_add(count.saturating_sub(1))
            .is_some_and(|end| end <= MAX_ROWS);
    rows.push(SheetMenuEntry {
        key: "sheet-menu-row-insert-above",
        label: format!("Insert {count} {noun} above"),
        action: SheetMenuAction::InsertRowsAbove,
        disabled: !above_fits,
        reason: (!above_fits)
            .then(|| "Rows cannot be inserted above the top of the Sheet.".to_owned()),
    });
    rows.push(SheetMenuEntry {
        key: "sheet-menu-row-insert-below",
        label: format!("Insert {count} {noun} below"),
        action: SheetMenuAction::InsertRowsBelow,
        disabled: !below_fits,
        reason: (!below_fits).then(|| "Cannot insert rows below the last row.".to_owned()),
    });
    let delete_label = if count == 1 {
        format!("Delete row {top}")
    } else {
        format!("Delete rows {}", row_selection_range(top, bottom))
    };
    rows.push(SheetMenuEntry {
        key: "sheet-menu-row-delete",
        label: delete_label,
        action: SheetMenuAction::DeleteRows,
        disabled: false,
        reason: None,
    });
}

fn cols_entries(left: u32, right: u32, entries: &mut Vec<SheetMenuEntry>) {
    let count = right.saturating_sub(left).saturating_add(1);
    let noun = if count == 1 { "column" } else { "columns" };
    let right_col = right.saturating_add(1);
    let right_fits = right < MAX_COLUMNS
        && right_col
            .checked_add(count.saturating_sub(1))
            .is_some_and(|end| end <= MAX_COLUMNS);
    let left_fits = left >= 1
        && left
            .checked_add(count.saturating_sub(1))
            .is_some_and(|end| end <= MAX_COLUMNS);
    entries.push(SheetMenuEntry {
        key: "sheet-menu-col-insert-left",
        label: format!("Insert {count} {noun} left"),
        action: SheetMenuAction::InsertColumnsLeft,
        disabled: !left_fits,
        reason: (!left_fits).then(|| "Columns cannot be inserted left of column A.".to_owned()),
    });
    entries.push(SheetMenuEntry {
        key: "sheet-menu-col-insert-right",
        label: format!("Insert {count} {noun} right"),
        action: SheetMenuAction::InsertColumnsRight,
        disabled: !right_fits,
        reason: (!right_fits)
            .then(|| "Cannot insert columns to the right of the last column.".to_owned()),
    });
    let delete_label = if count == 1 {
        format!("Delete column {}", col_selection_range(left, right))
    } else {
        format!("Delete columns {}", col_selection_range(left, right))
    };
    entries.push(SheetMenuEntry {
        key: "sheet-menu-col-delete",
        label: delete_label,
        action: SheetMenuAction::DeleteColumns,
        disabled: false,
        reason: None,
    });
}

impl RainApp {
    fn column_tool_entries(&self, left: u32, entries: &mut Vec<SheetMenuEntry>) {
        let col0 = left.saturating_sub(1) as usize;
        let table = crate::sheet_sort::sort_table_around(&self.spreadsheet, col0);
        let kind = table
            .map(|table| crate::sheet_filter::column_kind(&self.spreadsheet, table, col0 as u32))
            .unwrap_or(crate::sheet_filter::ColumnKind::Text);
        let has_table = table.is_some();
        let reason = (!has_table)
            .then(|| "Select a cell or column in a table to sort or filter.".to_owned());
        entries.push(SheetMenuEntry {
            key: "sheet-menu-col-sort-asc",
            label: crate::sheet_sort::sort_action_label(
                kind,
                rain_core::SortDirection::Asc,
            )
            .to_owned(),
            action: SheetMenuAction::SortAscending,
            disabled: !has_table,
            reason: reason.clone(),
        });
        entries.push(SheetMenuEntry {
            key: "sheet-menu-col-sort-desc",
            label: crate::sheet_sort::sort_action_label(
                kind,
                rain_core::SortDirection::Desc,
            )
            .to_owned(),
            action: SheetMenuAction::SortDescending,
            disabled: !has_table,
            reason: reason.clone(),
        });
        entries.push(SheetMenuEntry {
            key: "sheet-menu-col-sort-multi",
            label: "Sort...".to_owned(),
            action: SheetMenuAction::SortMultiple,
            disabled: !has_table,
            reason: reason.clone(),
        });
        let filtered = self
            .spreadsheet
            .active_sheet_name()
            .and_then(|sheet| self.spreadsheet.filters.active_filter(sheet))
            .is_some_and(|filter| filter.columns.contains_key(&(left - 1)));
        entries.push(SheetMenuEntry {
            key: "sheet-menu-col-filter",
            label: if filtered {
                "Edit filter...".to_owned()
            } else {
                "Filter...".to_owned()
            },
            action: SheetMenuAction::FilterColumn,
            disabled: !has_table,
            reason,
        });
        if filtered {
            entries.push(SheetMenuEntry {
                key: "sheet-menu-col-clear-filter",
                label: "Clear filter".to_owned(),
                action: SheetMenuAction::ClearFilterColumn,
                disabled: false,
                reason: None,
            });
        }
    }

    #[must_use]
    pub fn sheet_menu_entries(&self) -> Vec<SheetMenuEntry> {
        let Some(menu) = &self.spreadsheet.chrome.menu else {
            return Vec::new();
        };
        let target = menu.target.clone();
        let mut entries = Vec::new();
        match &target {
            SheetMenuTarget::Rows { top, bottom, .. } => {
                rows_entries(*top, *bottom, &mut entries);
            }
            SheetMenuTarget::Columns { left, right, .. } => {
                cols_entries(*left, *right, &mut entries);
                self.column_tool_entries(*left, &mut entries);
            }
            SheetMenuTarget::Selection {
                top,
                bottom,
                left,
                right,
                ..
            } => {
                rows_entries(*top, *bottom, &mut entries);
                cols_entries(*left, *right, &mut entries);
                self.column_tool_entries(*left, &mut entries);
            }
            SheetMenuTarget::Sheet { index, name } => {
                let count = self
                    .spreadsheet
                    .overview
                    .as_ref()
                    .map(|overview| overview.sheets.len())
                    .unwrap_or(1);
                let last = count <= 1;
                entries.push(SheetMenuEntry {
                    key: "sheet-menu-sheet-rename",
                    label: "Rename Sheet".to_owned(),
                    action: SheetMenuAction::RenameSheet,
                    disabled: false,
                    reason: None,
                });
                entries.push(SheetMenuEntry {
                    key: "sheet-menu-sheet-left",
                    label: "Move Sheet Left".to_owned(),
                    action: SheetMenuAction::MoveSheetLeft,
                    disabled: *index == 0,
                    reason: None,
                });
                entries.push(SheetMenuEntry {
                    key: "sheet-menu-sheet-right",
                    label: "Move Sheet Right".to_owned(),
                    action: SheetMenuAction::MoveSheetRight,
                    disabled: *index + 1 >= count,
                    reason: None,
                });
                entries.push(SheetMenuEntry {
                    key: "sheet-menu-sheet-delete",
                    label: "Delete Sheet".to_owned(),
                    action: SheetMenuAction::DeleteSheet,
                    disabled: last,
                    reason: last.then(|| {
                        format!(
                            "The last Sheet cannot be deleted. \"{name}\" is the only Sheet in this Spreadsheet."
                        )
                    }),
                });
            }
        }
        entries
    }

    fn focus_menu_first(&mut self, tx: &mut Tx) {
        let entries = self.sheet_menu_entries();
        let index = entries.iter().position(|e| !e.disabled).unwrap_or(0);
        if let Some(menu) = self.spreadsheet.chrome.menu.as_mut() {
            menu.focus = index;
        }
        if let Some(entry) = entries.get(index) {
            tx.focus_when_shown(entry.key, false);
        }
    }

    pub fn focus_sheet_surface(&self, tx: &mut Tx) {
        let key = if self.spreadsheet.edit.mode == EditMode::Select {
            SHEET_GRID_KEY
        } else {
            crate::spreadsheet_edit::SHEET_CELL_EDITOR_KEY
        };
        tx.focus_when_shown(key, false);
    }

    fn open_menu(&mut self, target: SheetMenuTarget, anchor: [f32; 2], tx: &mut Tx) {
        self.spreadsheet.chrome.rename = None;
        self.spreadsheet.chrome.result_refusal = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.chrome.menu = Some(SheetMenuState {
            target,
            anchor,
            focus: 0,
        });
        self.focus_menu_first(tx);
    }

    pub fn open_row_heading_menu(&mut self, row0: usize, anchor: [f32; 2], tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let (top, bottom, _, _) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        let inside = matches!(
            self.spreadsheet.selection.kind,
            GridSelectionKind::Rows | GridSelectionKind::Cells
        ) && row0 >= top
            && row0 <= bottom;
        if !inside {
            if self.spreadsheet.edit.mode != EditMode::Select {
                self.commit_sheet_edit_no_sync();
            }
            self.spreadsheet.set_selection(GridSelection {
                anchor: GridCellPos::new(row0, 0),
                focus: GridCellPos::new(row0, 0),
                kind: GridSelectionKind::Rows,
            });
            self.spreadsheet.sync_edit_to_selection();
        }
        let (top, bottom, _, _) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        self.open_menu(
            SheetMenuTarget::Rows {
                sheet,
                top: top as u32 + 1,
                bottom: bottom as u32 + 1,
            },
            anchor,
            tx,
        );
    }

    pub fn open_column_heading_menu(&mut self, col0: usize, anchor: [f32; 2], tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let (_, _, left, right) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        let inside = matches!(
            self.spreadsheet.selection.kind,
            GridSelectionKind::Columns | GridSelectionKind::Cells
        ) && col0 >= left
            && col0 <= right;
        if !inside {
            if self.spreadsheet.edit.mode != EditMode::Select {
                self.commit_sheet_edit_no_sync();
            }
            self.spreadsheet.set_selection(GridSelection {
                anchor: GridCellPos::new(0, col0),
                focus: GridCellPos::new(0, col0),
                kind: GridSelectionKind::Columns,
            });
            self.spreadsheet.sync_edit_to_selection();
        }
        let (_, _, left, right) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        self.open_menu(
            SheetMenuTarget::Columns {
                sheet,
                left: left as u32 + 1,
                right: right as u32 + 1,
            },
            anchor,
            tx,
        );
    }

    pub fn open_selection_menu_keyboard(&mut self, tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let (top, bottom, left, right) = self
            .spreadsheet
            .selection
            .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
        let target = match self.spreadsheet.selection.kind {
            GridSelectionKind::Rows => SheetMenuTarget::Rows {
                sheet,
                top: top as u32 + 1,
                bottom: bottom as u32 + 1,
            },
            GridSelectionKind::Columns => SheetMenuTarget::Columns {
                sheet,
                left: left as u32 + 1,
                right: right as u32 + 1,
            },
            GridSelectionKind::Cells => SheetMenuTarget::Selection {
                sheet,
                top: top as u32 + 1,
                bottom: bottom as u32 + 1,
                left: left as u32 + 1,
                right: right as u32 + 1,
            },
        };
        let anchor = self
            .spreadsheet
            .chrome
            .grid_rect
            .map(|rect| {
                [
                    rect[0] + HEADING_WIDTH + 8.0,
                    rect[1] + HEADING_HEIGHT + 8.0,
                ]
            })
            .unwrap_or([120.0, 160.0]);
        self.open_menu(target, anchor, tx);
    }

    pub fn open_sheet_menu(&mut self, index: usize, anchor: [f32; 2], tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(name) = self
            .spreadsheet
            .overview
            .as_ref()
            .and_then(|overview| overview.sheets.get(index))
            .map(|sheet| sheet.name.clone())
        else {
            return;
        };
        self.open_menu(SheetMenuTarget::Sheet { index, name }, anchor, tx);
    }

    pub fn open_sheet_menu_with_press(
        &mut self,
        index: usize,
        press: rune::PointerPress,
        tx: &mut Tx,
    ) {
        self.open_sheet_menu(index, [press.x, press.y], tx);
    }

    pub fn close_sheet_menu(&mut self, tx: &mut Tx) {
        if self.spreadsheet.chrome.menu.take().is_some() {
            self.spreadsheet.toolbar.menu = None;
            self.focus_sheet_surface(tx);
        }
    }

    /// Handles keys while a Sheet, row or column menu is open.
    pub fn handle_sheet_menu_key(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        if self.spreadsheet.chrome.menu.is_none() {
            return false;
        }
        let all = self.sheet_menu_entries();
        let enabled: Vec<usize> = all
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.disabled)
            .map(|(index, _)| index)
            .collect();
        if enabled.is_empty() {
            return false;
        }
        let current_raw = self
            .spreadsheet
            .chrome
            .menu
            .as_ref()
            .map(|m| m.focus)
            .unwrap_or(0);
        let current_pos = enabled
            .iter()
            .position(|index| *index == current_raw)
            .unwrap_or(0);
        match &ev.key {
            Key::Escape => {
                self.close_sheet_menu(tx);
                true
            }
            Key::Down | Key::Up => {
                let pos = if matches!(ev.key, Key::Down) {
                    (current_pos + 1) % enabled.len()
                } else if current_pos == 0 {
                    enabled.len() - 1
                } else {
                    current_pos - 1
                };
                let next = enabled[pos];
                if let Some(menu) = self.spreadsheet.chrome.menu.as_mut() {
                    menu.focus = next;
                }
                tx.focus_when_shown(all[next].key, false);
                true
            }
            Key::Home | Key::End => {
                let pos = if matches!(ev.key, Key::Home) {
                    0
                } else {
                    enabled.len() - 1
                };
                let next = enabled[pos];
                if let Some(menu) = self.spreadsheet.chrome.menu.as_mut() {
                    menu.focus = next;
                }
                tx.focus_when_shown(all[next].key, false);
                true
            }
            Key::Enter => {
                let action = all[enabled[current_pos]].action;
                self.run_sheet_menu_action(action, tx);
                true
            }
            Key::Text(text) if text == " " => {
                let action = all[enabled[current_pos]].action;
                self.run_sheet_menu_action(action, tx);
                true
            }
            _ => true,
        }
    }

    pub fn run_sheet_menu_action(&mut self, action: SheetMenuAction, tx: &mut Tx) {
        let entries = self.sheet_menu_entries();
        let Some(entry) = entries.into_iter().find(|e| e.action == action) else {
            return;
        };
        let Some(menu) = self.spreadsheet.chrome.menu.take() else {
            return;
        };
        self.spreadsheet.toolbar.menu = None;
        if entry.disabled {
            if let Some(reason) = entry.reason {
                self.spreadsheet.edit.notice = Some(reason);
            }
            self.focus_sheet_surface(tx);
            return;
        }
        let focus_surface = self.apply_menu_action(action, &menu.target, tx);
        if focus_surface {
            self.focus_sheet_surface(tx);
        }
    }

    fn apply_menu_action(
        &mut self,
        action: SheetMenuAction,
        target: &SheetMenuTarget,
        tx: &mut Tx,
    ) -> bool {
        match action {
            SheetMenuAction::InsertRowsAbove => {
                if let Some((sheet, top, bottom)) = match target {
                    SheetMenuTarget::Rows { sheet, top, bottom }
                    | SheetMenuTarget::Selection {
                        sheet, top, bottom, ..
                    } => Some((sheet.clone(), *top, *bottom)),
                    _ => None,
                } {
                    let count = bottom.saturating_sub(top).saturating_add(1);
                    self.enqueue_structural_op(EditOp::InsertRows {
                        sheet,
                        row: top,
                        count,
                        restore: None,
                    });
                }
            }
            SheetMenuAction::InsertRowsBelow => {
                if let Some((sheet, top, bottom)) = match target {
                    SheetMenuTarget::Rows { sheet, top, bottom }
                    | SheetMenuTarget::Selection {
                        sheet, top, bottom, ..
                    } => Some((sheet.clone(), *top, *bottom)),
                    _ => None,
                } {
                    let count = bottom.saturating_sub(top).saturating_add(1);
                    let row = bottom.saturating_add(1);
                    if row > MAX_ROWS
                        || row
                            .checked_add(count.saturating_sub(1))
                            .is_none_or(|end| end > MAX_ROWS)
                    {
                        self.spreadsheet.edit.notice =
                            Some("Cannot insert rows below the last row.".to_owned());
                    } else {
                        self.enqueue_structural_op(EditOp::InsertRows {
                            sheet,
                            row,
                            count,
                            restore: None,
                        });
                    }
                }
            }
            SheetMenuAction::DeleteRows => {
                if let Some((sheet, top, bottom)) = match target {
                    SheetMenuTarget::Rows { sheet, top, bottom }
                    | SheetMenuTarget::Selection {
                        sheet, top, bottom, ..
                    } => Some((sheet.clone(), *top, *bottom)),
                    _ => None,
                } {
                    let count = bottom.saturating_sub(top).saturating_add(1);
                    self.enqueue_structural_op(EditOp::DeleteRows {
                        sheet,
                        row: top,
                        count,
                        restore: None,
                    });
                }
            }
            SheetMenuAction::InsertColumnsLeft => {
                if let Some((sheet, left, right)) = match target {
                    SheetMenuTarget::Columns { sheet, left, right }
                    | SheetMenuTarget::Selection {
                        sheet, left, right, ..
                    } => Some((sheet.clone(), *left, *right)),
                    _ => None,
                } {
                    let count = right.saturating_sub(left).saturating_add(1);
                    self.enqueue_structural_op(EditOp::InsertColumns {
                        sheet,
                        column: left,
                        count,
                        restore: None,
                    });
                }
            }
            SheetMenuAction::InsertColumnsRight => {
                if let Some((sheet, left, right)) = match target {
                    SheetMenuTarget::Columns { sheet, left, right }
                    | SheetMenuTarget::Selection {
                        sheet, left, right, ..
                    } => Some((sheet.clone(), *left, *right)),
                    _ => None,
                } {
                    let count = right.saturating_sub(left).saturating_add(1);
                    let column = right.saturating_add(1);
                    if column > MAX_COLUMNS
                        || column
                            .checked_add(count.saturating_sub(1))
                            .is_none_or(|end| end > MAX_COLUMNS)
                    {
                        self.spreadsheet.edit.notice = Some(
                            "Cannot insert columns to the right of the last column.".to_owned(),
                        );
                    } else {
                        self.enqueue_structural_op(EditOp::InsertColumns {
                            sheet,
                            column,
                            count,
                            restore: None,
                        });
                    }
                }
            }
            SheetMenuAction::DeleteColumns => {
                if let Some((sheet, left, right)) = match target {
                    SheetMenuTarget::Columns { sheet, left, right }
                    | SheetMenuTarget::Selection {
                        sheet, left, right, ..
                    } => Some((sheet.clone(), *left, *right)),
                    _ => None,
                } {
                    let count = right.saturating_sub(left).saturating_add(1);
                    self.enqueue_structural_op(EditOp::DeleteColumns {
                        sheet,
                        column: left,
                        count,
                        restore: None,
                    });
                }
            }
            SheetMenuAction::RenameSheet => {
                if let SheetMenuTarget::Sheet { name, .. } = target {
                    self.start_sheet_rename_named(name, tx);
                    return false;
                }
            }
            SheetMenuAction::MoveSheetLeft | SheetMenuAction::MoveSheetRight => {
                if let SheetMenuTarget::Sheet { name, .. } = target {
                    let Some(index) = self.sheet_index_by_name(name) else {
                        return true;
                    };
                    let count = self
                        .spreadsheet
                        .overview
                        .as_ref()
                        .map(|overview| overview.sheets.len())
                        .unwrap_or(0);
                    let target_index = if action == SheetMenuAction::MoveSheetLeft {
                        index.checked_sub(1)
                    } else {
                        (index + 1 < count).then_some(index + 1)
                    };
                    if let Some(target_index) = target_index {
                        self.enqueue_structural_op(EditOp::MoveSheet {
                            sheet: name.clone(),
                            index: target_index as u32,
                        });
                    }
                }
            }
            SheetMenuAction::DeleteSheet => {
                if let SheetMenuTarget::Sheet { name, .. } = target {
                    let count = self
                        .spreadsheet
                        .overview
                        .as_ref()
                        .map(|overview| overview.sheets.len())
                        .unwrap_or(0);
                    if count <= 1 {
                        self.spreadsheet.edit.notice = Some(
                            "The last Sheet cannot be deleted. A Spreadsheet needs at least one Sheet."
                                .to_owned(),
                        );
                    } else if self.spreadsheet.edit.mode != EditMode::Select
                        && self.spreadsheet.active_sheet_name() == Some(name.as_str())
                    {
                        self.commit_sheet_edit_no_sync();
                    }
                    if count > 1 {
                        self.enqueue_structural_op(EditOp::DeleteSheet {
                            sheet: name.clone(),
                            restore: None,
                        });
                    }
                }
            }
            SheetMenuAction::SortAscending
            | SheetMenuAction::SortDescending
            | SheetMenuAction::SortMultiple
            | SheetMenuAction::FilterColumn
            | SheetMenuAction::ClearFilterColumn => {
                let Some(left) = (match target {
                    SheetMenuTarget::Columns { left, .. }
                    | SheetMenuTarget::Selection { left, .. } => Some(*left),
                    _ => None,
                }) else {
                    return true;
                };
                let col0 = left.saturating_sub(1) as usize;
                match action {
                    SheetMenuAction::SortAscending => {
                        self.open_sort_dialog(col0, rain_core::SortDirection::Asc, false, tx);
                        return false;
                    }
                    SheetMenuAction::SortDescending => {
                        self.open_sort_dialog(col0, rain_core::SortDirection::Desc, false, tx);
                        return false;
                    }
                    SheetMenuAction::SortMultiple => {
                        self.open_sort_dialog(col0, rain_core::SortDirection::Asc, true, tx);
                        return false;
                    }
                    SheetMenuAction::FilterColumn => {
                        self.open_filter_panel(col0, tx);
                        return false;
                    }
                    SheetMenuAction::ClearFilterColumn => {
                        self.clear_filter_column(col0 as u32);
                    }
                    _ => {}
                }
            }
        }
        true
    }

    fn enqueue_structural_op(&mut self, op: EditOp) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        self.spreadsheet.chrome.result_refusal = None;
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.chrome.drag = SheetDragState::default();
        self.enqueue_sheet_ops(path, vec![op]);
    }

    fn sheet_index_by_name(&self, name: &str) -> Option<usize> {
        self.spreadsheet
            .overview
            .as_ref()?
            .sheets
            .iter()
            .position(|sheet| sheet.name == name)
    }

    fn reserved_sheet_names(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        if let Some(overview) = &self.spreadsheet.overview {
            for sheet in &overview.sheets {
                names.insert(sheet.name.to_lowercase());
            }
        }
        let mut add_ops = |ops: &[EditOp]| {
            for op in ops {
                match op {
                    EditOp::AddSheet { name, .. } | EditOp::RenameSheet { name, .. } => {
                        names.insert(name.trim().to_lowercase());
                    }
                    _ => {}
                }
            }
        };
        for item in &self.spreadsheet.edit.queue {
            if let QueueItem::Edit(entry) = item {
                add_ops(&entry.ops);
                if let Some(batch) = &entry.batch {
                    add_ops(&batch.ops);
                }
            }
        }
        if let Some(flight) = &self.spreadsheet.edit.in_flight {
            add_ops(&flight.batch.ops);
        }
        for entries in self.spreadsheet.edit.failed_edits.values() {
            for entry in entries {
                add_ops(&entry.ops);
            }
        }
        names
    }

    pub fn add_sheet(&mut self, tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let reserved = self.reserved_sheet_names();
        let mut index = 1u32;
        let name = loop {
            let candidate = format!("Sheet{index}");
            if !reserved.contains(&candidate.to_lowercase()) {
                break candidate;
            }
            index += 1;
        };
        if self.spreadsheet.edit.mode != EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.chrome.rename = None;
        self.spreadsheet.chrome.result_refusal = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.chrome.pending_open_sheet = Some(name.clone());
        self.enqueue_sheet_ops(
            path,
            vec![EditOp::AddSheet {
                name,
                index: None,
                restore: None,
            }],
        );
        self.focus_sheet_surface(tx);
    }

    pub fn start_sheet_rename_named(&mut self, name: &str, tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(index) = self.sheet_index_by_name(name) else {
            return;
        };
        self.start_sheet_rename(index, tx);
    }

    pub fn start_sheet_rename(&mut self, index: usize, tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(name) = self
            .spreadsheet
            .overview
            .as_ref()
            .and_then(|overview| overview.sheets.get(index))
            .map(|sheet| sheet.name.clone())
        else {
            return;
        };
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.chrome.result_refusal = None;
        let mut edit = TextEdit::new(&name);
        let len = name.len();
        edit.set_selection(0, len);
        self.spreadsheet.chrome.rename = Some(SheetRenameState {
            sheet: name,
            edit,
            error: None,
        });
        tx.focus_when_shown(SHEET_TAB_RENAME_KEY, false);
    }

    pub fn cancel_sheet_rename(&mut self, tx: &mut Tx) {
        if self.spreadsheet.chrome.rename.take().is_some() {
            self.focus_sheet_surface(tx);
        }
    }

    pub fn submit_sheet_rename(&mut self, tx: &mut Tx) {
        let Some(rename) = self.spreadsheet.chrome.rename.take() else {
            return;
        };
        let raw = rename.edit.text.trim().to_owned();
        let error = if raw.is_empty() {
            Some("A Sheet name cannot be empty.".to_owned())
        } else if raw.chars().any(char::is_control) {
            Some("A Sheet name cannot contain control characters.".to_owned())
        } else if self.spreadsheet.overview.as_ref().is_some_and(|overview| {
            overview
                .sheets
                .iter()
                .any(|sheet| sheet.name != rename.sheet && sheet.name.eq_ignore_ascii_case(&raw))
        }) {
            Some(format!("A Sheet named \"{raw}\" already exists."))
        } else {
            None
        };
        if let Some(error) = error {
            let mut edit = rename.edit;
            let len = edit.text.len();
            edit.set_selection(0, len);
            self.spreadsheet.chrome.rename = Some(SheetRenameState {
                sheet: rename.sheet,
                edit,
                error: Some(error),
            });
            tx.focus_when_shown(SHEET_TAB_RENAME_KEY, false);
            return;
        }
        if raw != rename.sheet {
            let sheet = rename.sheet;
            self.enqueue_structural_op(EditOp::RenameSheet {
                sheet,
                name: raw,
                restore: None,
            });
        }
        self.focus_sheet_surface(tx);
    }

    pub fn drop_sheet_drag(&mut self, from: usize, gap: usize, tx: &mut Tx) {
        self.spreadsheet.chrome.drag = SheetDragState::default();
        if !self.sheet_can_edit() {
            return;
        }
        let count = self
            .spreadsheet
            .overview
            .as_ref()
            .map(|overview| overview.sheets.len())
            .unwrap_or(0);
        if from >= count {
            return;
        }
        let target = if gap > from {
            gap.saturating_sub(1)
        } else {
            gap
        };
        let target = target.min(count.saturating_sub(1));
        if target == from {
            self.focus_sheet_surface(tx);
            return;
        }
        let Some(sheet) = self
            .spreadsheet
            .overview
            .as_ref()
            .and_then(|overview| overview.sheets.get(from))
            .map(|sheet| sheet.name.clone())
        else {
            return;
        };
        self.enqueue_structural_op(EditOp::MoveSheet {
            sheet,
            index: target as u32,
        });
        self.focus_sheet_surface(tx);
    }

    pub fn accept_sheet_result_refusal(&mut self, tx: &mut Tx) {
        let Some(refusal) = self.spreadsheet.chrome.result_refusal.take() else {
            return;
        };
        if self.spreadsheet.path.as_ref() != Some(&refusal.path) {
            return;
        }
        let Some(base_rev) = self.sheet_base_rev(&refusal.path) else {
            self.focus_sheet_surface(tx);
            return;
        };
        let mut batch = refusal.batch;
        batch.base_rev = base_rev;
        batch.allow_changed_results = true;
        batch.own_revs.clear();
        let mut entry = refusal.entry;
        entry.id = self.spreadsheet.edit.next_id();
        entry.base_rev = Some(base_rev);
        entry.ops.clear();
        entry.batch = Some(batch);
        self.spreadsheet
            .edit
            .queue
            .push_back(QueueItem::Edit(entry));
        self.pump_sheet_edits();
        self.focus_sheet_surface(tx);
    }

    pub fn cancel_sheet_result_refusal(&mut self, tx: &mut Tx) {
        let Some(refusal) = self.spreadsheet.chrome.result_refusal.take() else {
            return;
        };
        for cell in &refusal.entry.cells {
            self.spreadsheet.edit.remove_overlay_owned(
                &refusal.path,
                &cell.sheet,
                cell.cell,
                refusal.entry.id,
            );
        }
        self.focus_sheet_surface(tx);
    }

    pub(crate) fn clear_pending_add_for_ops(&mut self, ops: &[EditOp]) {
        let added: Vec<&str> = ops
            .iter()
            .filter_map(|op| match op {
                EditOp::AddSheet { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        if let Some(pending) = self.spreadsheet.chrome.pending_open_sheet.as_deref()
            && added.contains(&pending)
        {
            self.spreadsheet.chrome.pending_open_sheet = None;
        }
    }

    pub(crate) fn apply_sheet_structure_to_chrome(
        &mut self,
        path: &SpreadsheetPath,
        structure: &StructureChange,
    ) {
        if self.spreadsheet.path.as_ref() != Some(path) {
            return;
        }
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.chrome.drag = SheetDragState::default();
        if let Some(rename) = self.spreadsheet.chrome.rename.as_mut() {
            for movement in &structure.moves {
                if let StructureMove::RenameSheet { sheet, name } = movement
                    && rename.sheet == *sheet
                {
                    rename.sheet = name.clone();
                }
            }
        }
    }
}

fn axis_rename_or_delete(sheet: &mut Option<String>, movement: &StructureMove) -> bool {
    match movement {
        StructureMove::RenameSheet { sheet: old, name } => {
            if sheet.as_deref() == Some(old.as_str()) {
                *sheet = Some(name.clone());
            }
        }
        StructureMove::DeleteSheet { sheet: deleted }
            if sheet.as_deref() == Some(deleted.as_str()) =>
        {
            *sheet = None;
            return false;
        }
        _ => {}
    }
    true
}

pub fn map_selection_through_structure(
    sheet: &str,
    selection: GridSelection,
    structure: &StructureChange,
) -> GridSelection {
    if structure.moves.is_empty() {
        if structure
            .rows_or_columns_moved
            .iter()
            .any(|name| name == sheet)
            || structure.sheets_changed
        {
            return selection;
        }
        return selection;
    }
    let map_row = |start_sheet: &str, start_row: u32| -> Option<(String, u32)> {
        let mut current_sheet = Some(start_sheet.to_owned());
        let mut row = start_row;
        let mut deleted = false;
        for movement in &structure.moves {
            current_sheet.as_ref()?;
            if !axis_rename_or_delete(&mut current_sheet, movement) {
                return None;
            }
            let sheet_name = current_sheet.clone()?;
            if deleted {
                continue;
            }
            match movement {
                StructureMove::InsertRows {
                    sheet: moved,
                    row: at,
                    count,
                } if moved == &sheet_name => {
                    if row >= *at {
                        row = row.checked_add(*count)?;
                        if row > MAX_ROWS {
                            deleted = true;
                        }
                    }
                }
                StructureMove::DeleteRows {
                    sheet: moved,
                    row: at,
                    count,
                } if moved == &sheet_name => {
                    let end = at.saturating_add(*count).saturating_sub(1);
                    if row >= *at && row <= end {
                        deleted = true;
                    } else if row > end {
                        row = row.saturating_sub(*count);
                    }
                }
                _ => {}
            }
        }
        current_sheet.map(|sheet| (sheet, row))
    };
    let map_col = |start_sheet: &str, start_col: u32| -> Option<(String, u32)> {
        let mut current_sheet = Some(start_sheet.to_owned());
        let mut col = start_col;
        let mut deleted = false;
        for movement in &structure.moves {
            current_sheet.as_ref()?;
            if !axis_rename_or_delete(&mut current_sheet, movement) {
                return None;
            }
            let sheet_name = current_sheet.clone()?;
            if deleted {
                continue;
            }
            match movement {
                StructureMove::InsertColumns {
                    sheet: moved,
                    column: at,
                    count,
                } if moved == &sheet_name => {
                    if col >= *at {
                        col = col.checked_add(*count)?;
                        if col > MAX_COLUMNS {
                            deleted = true;
                        }
                    }
                }
                StructureMove::DeleteColumns {
                    sheet: moved,
                    column: at,
                    count,
                } if moved == &sheet_name => {
                    let end = at.saturating_add(*count).saturating_sub(1);
                    if col >= *at && col <= end {
                        deleted = true;
                    } else if col > end {
                        col = col.saturating_sub(*count);
                    }
                }
                _ => {}
            }
        }
        current_sheet.map(|sheet| (sheet, col))
    };

    let anchor_row = selection.anchor.row as u32 + 1;
    let anchor_col = selection.anchor.col as u32 + 1;
    let focus_row = selection.focus.row as u32 + 1;
    let focus_col = selection.focus.col as u32 + 1;
    match selection.kind {
        GridSelectionKind::Rows => {
            let row_a = map_row(sheet, anchor_row)
                .map(|(_, row)| row)
                .unwrap_or(anchor_row);
            let row_f = map_row(sheet, focus_row)
                .map(|(_, row)| row)
                .unwrap_or(focus_row);
            GridSelection {
                anchor: GridCellPos::new(row_a.min(MAX_ROWS) as usize - 1, 0),
                focus: GridCellPos::new(row_f.min(MAX_ROWS) as usize - 1, 0),
                kind: GridSelectionKind::Rows,
            }
        }
        GridSelectionKind::Columns => {
            let col_a = map_col(sheet, anchor_col)
                .map(|(_, col)| col)
                .unwrap_or(anchor_col);
            let col_f = map_col(sheet, focus_col)
                .map(|(_, col)| col)
                .unwrap_or(focus_col);
            GridSelection {
                anchor: GridCellPos::new(0, col_a.min(MAX_COLUMNS) as usize - 1),
                focus: GridCellPos::new(0, col_f.min(MAX_COLUMNS) as usize - 1),
                kind: GridSelectionKind::Columns,
            }
        }
        GridSelectionKind::Cells => {
            let map_cell = |row: u32, col: u32| -> (u32, u32) {
                let mapped_sheet = map_row(sheet, row)
                    .map(|(s, _)| s)
                    .or_else(|| map_col(sheet, col).map(|(s, _)| s));
                if mapped_sheet.is_none() {
                    return (row, col);
                }
                let row = map_row(sheet, row).map(|(_, r)| r).unwrap_or(row);
                let col = map_col(sheet, col).map(|(_, c)| c).unwrap_or(col);
                (row.min(MAX_ROWS), col.min(MAX_COLUMNS))
            };
            let (ar, ac) = map_cell(anchor_row, anchor_col);
            let (fr, fc) = map_cell(focus_row, focus_col);
            GridSelection {
                anchor: GridCellPos::new(ar as usize - 1, ac as usize - 1),
                focus: GridCellPos::new(fr as usize - 1, fc as usize - 1),
                kind: GridSelectionKind::Cells,
            }
        }
    }
}

pub fn apply_structure_to_overview_names(
    overview: &mut rain_core::SpreadsheetOverview,
    structure: &StructureChange,
) {
    for movement in &structure.moves {
        if let StructureMove::RenameSheet { sheet, name } = movement
            && let Some(entry) = overview.sheets.iter_mut().find(|s| s.name == *sheet)
        {
            entry.name = name.clone();
        }
    }
}

pub fn map_sheet_name_through_structure(
    sheet: &str,
    structure: &StructureChange,
) -> Option<String> {
    let mut current = sheet.to_owned();
    for movement in &structure.moves {
        match movement {
            StructureMove::RenameSheet { sheet: old, name } if current == *old => {
                current = name.clone();
            }
            StructureMove::DeleteSheet { sheet: deleted } if current == *deleted => {
                return None;
            }
            _ => {}
        }
    }
    Some(current)
}

fn map_cell_for_sheet(
    sheet: &str,
    row: u32,
    col: u32,
    structure: &StructureChange,
) -> Option<(String, u32, u32)> {
    let mut current = sheet.to_owned();
    let mut row = row;
    let mut col = col;
    let mut row_deleted = false;
    let mut col_deleted = false;
    for movement in &structure.moves {
        match movement {
            StructureMove::RenameSheet { sheet: old, name } if current == *old => {
                current = name.clone();
            }
            StructureMove::DeleteSheet { sheet: deleted } if current == *deleted => {
                return None;
            }
            StructureMove::InsertRows {
                sheet: moved,
                row: at,
                count,
            } if current == *moved && !row_deleted => {
                if row >= *at {
                    row = row.checked_add(*count)?;
                    if row > MAX_ROWS {
                        row_deleted = true;
                    }
                }
            }
            StructureMove::DeleteRows {
                sheet: moved,
                row: at,
                count,
            } if current == *moved && !row_deleted => {
                let end = at.saturating_add(*count).saturating_sub(1);
                if row >= *at && row <= end {
                    row_deleted = true;
                } else if row > end {
                    row = row.saturating_sub(*count);
                }
            }
            StructureMove::InsertColumns {
                sheet: moved,
                column: at,
                count,
            } if current == *moved && !col_deleted => {
                if col >= *at {
                    col = col.checked_add(*count)?;
                    if col > MAX_COLUMNS {
                        col_deleted = true;
                    }
                }
            }
            StructureMove::DeleteColumns {
                sheet: moved,
                column: at,
                count,
            } if current == *moved && !col_deleted => {
                let end = at.saturating_add(*count).saturating_sub(1);
                if col >= *at && col <= end {
                    col_deleted = true;
                } else if col > end {
                    col = col.saturating_sub(*count);
                }
            }
            _ => {}
        }
    }
    if row_deleted || col_deleted {
        None
    } else {
        Some((current, row, col))
    }
}

pub fn map_edit_op_through_structure(op: &EditOp, structure: &StructureChange) -> Option<EditOp> {
    if structure.moves.is_empty() {
        return Some(op.clone());
    }
    match op {
        EditOp::SetCells { sheet, cells } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let mut kept = Vec::new();
            for assignment in &cells.0 {
                if let Some((mapped_sheet, row, col)) = map_cell_for_sheet(
                    sheet,
                    assignment.cell.row,
                    assignment.cell.column,
                    structure,
                ) && mapped_sheet == new_sheet
                {
                    let mut assignment = assignment.clone();
                    assignment.cell = CellRef::new(row, col);
                    kept.push(assignment);
                }
            }
            if kept.is_empty() {
                None
            } else {
                Some(EditOp::SetCells {
                    sheet: new_sheet,
                    cells: rain_core::CellAssignments(kept),
                })
            }
        }
        EditOp::ClearCells { sheet, cells } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let mut kept = Vec::new();
            for target in &cells.0 {
                if let Some((mapped_sheet, row, col)) =
                    map_cell_for_sheet(sheet, target.cell.row, target.cell.column, structure)
                    && mapped_sheet == new_sheet
                {
                    let mut target = target.clone();
                    target.cell = CellRef::new(row, col);
                    kept.push(target);
                }
            }
            if kept.is_empty() {
                None
            } else {
                Some(EditOp::ClearCells {
                    sheet: new_sheet,
                    cells: rain_core::ClearTargets(kept),
                })
            }
        }
        EditOp::InsertRows {
            sheet,
            row,
            count,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let mapped = map_cell_for_sheet(sheet, *row, 1, structure)
                .map(|(_, row, _)| row)
                .unwrap_or(*row);
            Some(EditOp::InsertRows {
                sheet: new_sheet,
                row: mapped,
                count: *count,
                restore: restore.clone(),
            })
        }
        EditOp::DeleteRows {
            sheet,
            row,
            count,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let mapped = map_cell_for_sheet(sheet, *row, 1, structure)
                .map(|(_, row, _)| row)
                .unwrap_or(*row);
            Some(EditOp::DeleteRows {
                sheet: new_sheet,
                row: mapped,
                count: *count,
                restore: restore.clone(),
            })
        }
        EditOp::InsertColumns {
            sheet,
            column,
            count,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let mapped = map_cell_for_sheet(sheet, 1, *column, structure)
                .map(|(_, _, column)| column)
                .unwrap_or(*column);
            Some(EditOp::InsertColumns {
                sheet: new_sheet,
                column: mapped,
                count: *count,
                restore: restore.clone(),
            })
        }
        EditOp::DeleteColumns {
            sheet,
            column,
            count,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let mapped = map_cell_for_sheet(sheet, 1, *column, structure)
                .map(|(_, _, column)| column)
                .unwrap_or(*column);
            Some(EditOp::DeleteColumns {
                sheet: new_sheet,
                column: mapped,
                count: *count,
                restore: restore.clone(),
            })
        }
        EditOp::AddSheet { .. } => Some(op.clone()),
        EditOp::RenameSheet {
            sheet,
            name,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            Some(EditOp::RenameSheet {
                sheet: new_sheet,
                name: name.clone(),
                restore: restore.clone(),
            })
        }
        EditOp::MoveSheet { sheet, index } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            Some(EditOp::MoveSheet {
                sheet: new_sheet,
                index: *index,
            })
        }
        EditOp::DeleteSheet { sheet, restore } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            Some(EditOp::DeleteSheet {
                sheet: new_sheet,
                restore: restore.clone(),
            })
        }
        EditOp::Format {
            sheet,
            range,
            format,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let map_pos = |row: u32, col: u32| {
                map_cell_for_sheet(sheet, row, col, structure)
                    .map(|(_, r, c)| (r, c))
                    .unwrap_or((row, col))
            };
            let range = match range {
                rain_core::FormatRange::Cells(cells) => {
                    let (r1, c1) = map_pos(cells.start.row, cells.start.column);
                    let (r2, c2) = map_pos(cells.end.row, cells.end.column);
                    rain_core::FormatRange::Cells(CellRange {
                        start: CellRef::new(r1.min(r2), c1.min(c2)),
                        end: CellRef::new(r1.max(r2), c1.max(c2)),
                    })
                }
                rain_core::FormatRange::Rows { from, to } => {
                    let (r1, _) = map_pos(*from, 1);
                    let (r2, _) = map_pos(*to, 1);
                    rain_core::FormatRange::Rows {
                        from: r1.min(r2),
                        to: r1.max(r2),
                    }
                }
                rain_core::FormatRange::Columns { from, to } => {
                    let (_, c1) = map_pos(1, *from);
                    let (_, c2) = map_pos(1, *to);
                    rain_core::FormatRange::Columns {
                        from: c1.min(c2),
                        to: c1.max(c2),
                    }
                }
            };
            Some(EditOp::Format {
                sheet: new_sheet,
                range,
                format: format.clone(),
                restore: restore.clone(),
            })
        }
        EditOp::SetColumnWidths {
            sheet,
            widths,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let map_widths = |items: &[rain_core::ColumnWidth]| {
                items
                    .iter()
                    .map(|change| {
                        let column = map_cell_for_sheet(sheet, 1, change.column, structure)
                            .map(|(_, _, col)| col)
                            .unwrap_or(change.column);
                        rain_core::ColumnWidth {
                            column,
                            width: change.width,
                        }
                    })
                    .collect::<Vec<_>>()
            };
            Some(EditOp::SetColumnWidths {
                sheet: new_sheet,
                widths: map_widths(widths),
                restore: restore.clone(),
            })
        }
        EditOp::SetFrozen { sheet, frozen } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            Some(EditOp::SetFrozen {
                sheet: new_sheet,
                frozen: *frozen,
            })
        }
        EditOp::Sort {
            sheet,
            range,
            columns,
            heading_row,
            restore,
        } => {
            let new_sheet = map_sheet_name_through_structure(sheet, structure)?;
            let map_pos = |row: u32, col: u32| {
                map_cell_for_sheet(sheet, row, col, structure)
                    .map(|(_, r, c)| (r, c))
                    .unwrap_or((row, col))
            };
            let (r1, c1) = map_pos(range.start.row, range.start.column);
            let (r2, c2) = map_pos(range.end.row, range.end.column);
            let columns = columns
                .iter()
                .map(|column| {
                    let mapped = map_cell_for_sheet(sheet, 1, column.column, structure)
                        .map(|(_, _, col)| col)
                        .unwrap_or(column.column);
                    rain_core::SortColumn {
                        column: mapped,
                        direction: column.direction,
                    }
                })
                .collect();
            Some(EditOp::Sort {
                sheet: new_sheet,
                range: CellRange {
                    start: CellRef::new(r1.min(r2), c1.min(c2)),
                    end: CellRef::new(r1.max(r2), c1.max(c2)),
                },
                columns,
                heading_row: *heading_row,
                restore: restore.clone(),
            })
        }
        EditOp::Paste { .. } | EditOp::Fill { .. } => None,
        EditOp::RestoreCells { .. } => Some(op.clone()),
    }
}

pub fn friendly_edit_refusal(message: &str) -> String {
    let raw = message.trim();
    if let Some(rest) = raw.strip_prefix("reference check failed for ") {
        return format!("This change would break a formula at {rest}.");
    }
    if raw.starts_with("edit batch body is ") {
        return "This change is too large to send in one batch. Split it into smaller parts."
            .to_owned();
    }
    if raw.contains("base revision is older than the server's recorded history") {
        return "The Spreadsheet changed since you last saw it, so this change was not applied. Reload and try again."
            .to_owned();
    }
    if raw.contains("changed outside Rain") {
        return "The Spreadsheet was changed outside Rain, so this change was not applied. It has been reloaded; try again."
            .to_owned();
    }
    if raw.ends_with("since the base revision") {
        return format!(
            "This change was not applied because {raw}. The Spreadsheet has been refreshed; try again."
        );
    }
    let mut chars = raw.chars();
    let mut out = String::new();
    if let Some(first) = chars.next() {
        out.extend(first.to_uppercase());
        out.push_str(chars.as_str());
    }
    if !out.ends_with('.') && !out.ends_with('!') && !out.ends_with('?') {
        out.push('.');
    }
    out
}
