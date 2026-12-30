//! Structural Edit operations: rows, columns and Sheets.
//!
//! Data, formats, widths, frozen panes, preserved lines and formulas move with
//! their rows, columns and Sheets. Formulas are rewritten only where a
//! reference moved (see `formula.rs`); deleted cells and Sheets become
//! `#REF!`. Reversing operations carry the deleted state they restore so undo
//! returns the exact earlier bytes, including formulas that became `#REF!`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::edit::{
    EditError, EditOp, validate_cell_ref, validate_cell_text, validate_conditional_formats,
    validate_kept, validate_sheet_name,
};
use super::engine::{
    ReferenceMove, RestoredCheck, check_structural_results, verify_formula_references,
};
use super::formula::{ReferenceEdit, rewrite_formula};
use super::{
    CellRange, CellRef, CellValue, ConditionalFormatRule, Engine, ExtraAnchor, FormatRange,
    FormatRule, FrozenPanes, MAX_COLUMNS, MAX_ROWS, MAX_SHEET_CHARTS, PreservedLine, Sheet,
    SheetCellRef, SheetChart, Spreadsheet,
};

mod formula_map_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{FormulaOverride, SheetCellRef};

    pub fn serialize<S>(
        map: &BTreeMap<SheetCellRef, FormulaOverride>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let entries: Vec<(&SheetCellRef, &FormulaOverride)> = map.iter().collect();
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<SheetCellRef, FormulaOverride>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries: Vec<(SheetCellRef, FormulaOverride)> = Vec::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

mod u32_map_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S>(map: &BTreeMap<u32, u32>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let entries: Vec<(&u32, &u32)> = map.iter().collect();
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<u32, u32>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries: Vec<(u32, u32)> = Vec::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

mod option_u32_map_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S>(map: &Option<BTreeMap<u32, u32>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match map {
            Some(map) => {
                let entries: Vec<(&u32, &u32)> = map.iter().collect();
                entries.serialize(serializer)
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<BTreeMap<u32, u32>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries: Option<Vec<(u32, u32)>> = Option::deserialize(deserializer)?;
        Ok(entries.map(|items| items.into_iter().collect()))
    }
}

/// A summary of structural changes for clients and conflict messages.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureChange {
    /// Sheet names whose rows or columns moved, inserted or deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows_or_columns_moved: Vec<String>,
    /// True when Sheets were added, renamed, reordered or deleted.
    #[serde(default)]
    pub sheets_changed: bool,
    /// Ordered moves that let a client carry pending cell text to its new address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<StructureMove>,
    /// Ranges of cells whose stored formulas were rewritten by this change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewritten_ranges: Vec<super::ChangedRange>,
}

/// One structural move, in the order it was applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StructureMove {
    /// Rows inserted before the 1-based row.
    InsertRows {
        /// Sheet name.
        sheet: String,
        /// 1-based row where the new rows start.
        row: u32,
        /// Number of rows inserted.
        count: u32,
    },
    /// Rows deleted starting at the 1-based row.
    DeleteRows {
        /// Sheet name.
        sheet: String,
        /// 1-based first deleted row.
        row: u32,
        /// Number of rows deleted.
        count: u32,
    },
    /// Columns inserted before the 1-based column.
    InsertColumns {
        /// Sheet name.
        sheet: String,
        /// 1-based column where the new columns start.
        column: u32,
        /// Number of columns inserted.
        count: u32,
    },
    /// Columns deleted starting at the 1-based column.
    DeleteColumns {
        /// Sheet name.
        sheet: String,
        /// 1-based first deleted column.
        column: u32,
        /// Number of columns deleted.
        count: u32,
    },
    /// Sheet renamed.
    RenameSheet {
        /// Previous Sheet name.
        sheet: String,
        /// New Sheet name.
        name: String,
    },
    /// Sheet added; no existing cell moves.
    AddSheet {
        /// New Sheet name.
        name: String,
    },
    /// Sheet moved in tab order; cells stay at their addresses.
    MoveSheet {
        /// Sheet name.
        sheet: String,
    },
    /// Sheet deleted.
    DeleteSheet {
        /// Deleted Sheet name.
        sheet: String,
    },
}

impl StructureChange {
    pub(crate) fn merge(&mut self, other: &StructureChange) {
        for name in &other.rows_or_columns_moved {
            if !self.rows_or_columns_moved.contains(name) {
                self.rows_or_columns_moved.push(name.clone());
            }
        }
        self.sheets_changed |= other.sheets_changed;
        self.moves.extend(other.moves.iter().cloned());
        self.rewritten_ranges
            .extend(other.rewritten_ranges.iter().cloned());
    }
}

/// Formula text overrides for one cell, for its cell formula and/or its Kept Value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormulaOverride {
    /// Exact earlier cell formula text, when it must be restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell: Option<String>,
    /// Exact earlier Kept Value formula text, when it must be restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

fn restored_formula_keys(
    formulas: &BTreeMap<SheetCellRef, FormulaOverride>,
) -> BTreeSet<(String, CellRef, bool)> {
    let mut keys = BTreeSet::new();
    for (key, entry) in formulas {
        if entry.cell.is_some() {
            keys.insert((key.sheet.clone(), key.cell, false));
        }
        if entry.kept.is_some() {
            keys.insert((key.sheet.clone(), key.cell, true));
        }
    }
    keys
}

fn add_formula_override(
    map: &mut BTreeMap<SheetCellRef, FormulaOverride>,
    key: SheetCellRef,
    kept: bool,
    text: String,
) {
    let entry = map.entry(key).or_insert(FormulaOverride {
        cell: None,
        kept: None,
    });
    if kept {
        entry.kept = Some(text);
    } else {
        entry.cell = Some(text);
    }
}

/// Formula text overrides used by a reversing operation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FormulaRestore {
    /// Cell (on its Sheet) to restore to the exact earlier formula text.
    #[serde(
        default,
        with = "formula_map_serde",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub formulas: BTreeMap<SheetCellRef, FormulaOverride>,
}

/// State restored by the reversal of a row insert or delete.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RowsRestore {
    /// Deleted cells to put back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cells: BTreeMap<CellRef, CellValue>,
    /// Deleted Kept Values to put back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept: BTreeMap<CellRef, String>,
    /// Earlier format rules, when they must be restored exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<FormatRule>>,
    /// Format rules right after the structural edit, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_formats: Option<Vec<FormatRule>>,
    /// Earlier conditional formatting rules, when they must be restored exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_formats: Option<Vec<ConditionalFormatRule>>,
    /// Conditional formatting rules right after the structural edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_conditional_formats: Option<Vec<ConditionalFormatRule>>,
    /// Earlier frozen panes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<FrozenPanes>,
    /// Frozen panes right after the structural edit, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_frozen: Option<FrozenPanes>,
    /// Earlier charts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charts: Option<Vec<SheetChart>>,
    /// Charts right after the structural edit, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_charts: Option<Vec<SheetChart>>,
    /// Earlier preserved lines and anchors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) preserved: Option<Vec<PreservedLine>>,
    /// Exact formula texts to restore after the structural move.
    #[serde(
        default,
        with = "formula_map_serde",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub formulas: BTreeMap<SheetCellRef, FormulaOverride>,
}

/// State restored by the reversal of a column insert or delete.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColumnsRestore {
    /// Deleted cells to put back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cells: BTreeMap<CellRef, CellValue>,
    /// Deleted Kept Values to put back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept: BTreeMap<CellRef, String>,
    /// Earlier format rules, when they must be restored exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<FormatRule>>,
    /// Format rules right after the structural edit, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_formats: Option<Vec<FormatRule>>,
    /// Earlier conditional formatting rules, when they must be restored exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_formats: Option<Vec<ConditionalFormatRule>>,
    /// Conditional formatting rules right after the structural edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_conditional_formats: Option<Vec<ConditionalFormatRule>>,
    /// Earlier frozen panes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<FrozenPanes>,
    /// Frozen panes right after the structural edit, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_frozen: Option<FrozenPanes>,
    /// Earlier charts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charts: Option<Vec<SheetChart>>,
    /// Charts right after the structural edit, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_charts: Option<Vec<SheetChart>>,
    /// Earlier column widths.
    #[serde(
        default,
        with = "option_u32_map_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub column_widths: Option<BTreeMap<u32, u32>>,
    /// Column widths right after the structural edit, to tell later changes apart.
    #[serde(
        default,
        with = "option_u32_map_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub after_widths: Option<BTreeMap<u32, u32>>,
    /// Earlier preserved lines and anchors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) preserved: Option<Vec<PreservedLine>>,
    /// Exact formula texts to restore after the structural move.
    #[serde(
        default,
        with = "formula_map_serde",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub formulas: BTreeMap<SheetCellRef, FormulaOverride>,
}

/// A complete Sheet snapshot used to undo deleting a Sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetSnapshot {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cells: BTreeMap<CellRef, CellValue>,
    #[serde(default, with = "u32_map_serde")]
    pub column_widths: BTreeMap<u32, u32>,
    #[serde(default)]
    pub frozen: FrozenPanes,
    #[serde(default)]
    pub formats: Vec<FormatRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_formats: Vec<ConditionalFormatRule>,
    #[serde(default)]
    pub kept_values: BTreeMap<CellRef, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub charts: Vec<SheetChart>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) preserved: Vec<PreservedLine>,
}

/// State restored by the reversal of deleting a Sheet, or added by an AddSheet
/// that is undoing a deletion.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SheetRestore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<SheetSnapshot>,
    #[serde(
        default,
        with = "formula_map_serde",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub formulas: BTreeMap<SheetCellRef, FormulaOverride>,
}

/// One formula text change made by a structural operation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RewriteRecord {
    pub(crate) old_sheet: String,
    pub(crate) old_cell: CellRef,
    pub(crate) new_sheet: String,
    pub(crate) new_cell: CellRef,
    pub(crate) old_text: String,
    pub(crate) new_text: String,
    pub(crate) kept: bool,
    pub(crate) introduced_ref_error: bool,
    pub(crate) range_extent_changed: bool,
    pub(crate) out_of_bounds: bool,
    pub(crate) noncanonical: bool,
}

/// Checks owed for one structural operation, run after the batch is applied.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StructuralCheck {
    pub(crate) movement: ReferenceMove,
    pub(crate) before: Spreadsheet,
    pub(crate) after: Spreadsheet,
    pub(crate) rewrites: Vec<RewriteRecord>,
    pub(crate) restored_formulas: BTreeSet<(String, CellRef, bool)>,
    pub(crate) restored_cells: BTreeSet<(String, CellRef)>,
    pub(crate) reuse_loaded_engine: bool,
    pub(crate) is_final: bool,
}

/// Independent movement description for one structural edit operation.
pub(crate) fn reference_move_for_op(op: &EditOp) -> ReferenceMove {
    match op {
        EditOp::InsertRows {
            sheet, row, count, ..
        } => ReferenceMove::InsertRows {
            sheet: sheet.clone(),
            at: *row,
            count: *count,
        },
        EditOp::DeleteRows {
            sheet, row, count, ..
        } => ReferenceMove::DeleteRows {
            sheet: sheet.clone(),
            at: *row,
            count: *count,
        },
        EditOp::InsertColumns {
            sheet,
            column,
            count,
            ..
        } => ReferenceMove::InsertColumns {
            sheet: sheet.clone(),
            at: *column,
            count: *count,
        },
        EditOp::DeleteColumns {
            sheet,
            column,
            count,
            ..
        } => ReferenceMove::DeleteColumns {
            sheet: sheet.clone(),
            at: *column,
            count: *count,
        },
        EditOp::RenameSheet { sheet, name, .. } => ReferenceMove::RenameSheet {
            old_name: sheet.clone(),
            new_name: name.trim().to_owned(),
        },
        EditOp::DeleteSheet { sheet, .. } => ReferenceMove::DeleteSheet {
            name: sheet.clone(),
        },
        EditOp::AddSheet { .. } | EditOp::MoveSheet { .. } => ReferenceMove::None,
        _ => ReferenceMove::None,
    }
}

/// Result of applying one structural operation.
#[derive(Clone, Debug)]
pub(crate) struct StructuralOutcome {
    pub(crate) reverse: Vec<EditOp>,
    pub(crate) structure: StructureChange,
    pub(crate) rewrites: Vec<RewriteRecord>,
    pub(crate) structure_cells: Vec<SheetCellRef>,
    pub(crate) restored_formulas: BTreeSet<(String, CellRef, bool)>,
    pub(crate) restored_cells: BTreeSet<(String, CellRef)>,
}

/// True for operations that change Sheet structure rather than only cells.
pub(crate) fn is_structural(op: &EditOp) -> bool {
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
    )
}

/// Validates a structural operation without modifying the Spreadsheet.
pub(crate) fn validate_structural(op: &EditOp, spreadsheet: &Spreadsheet) -> Result<(), EditError> {
    match op {
        EditOp::InsertRows {
            sheet,
            row,
            count,
            restore,
        } => {
            validate_axis(spreadsheet, sheet, Axis::Rows, true, *row, *count)?;
            validate_rows_restore(restore.as_deref())
        }
        EditOp::DeleteRows {
            sheet,
            row,
            count,
            restore,
        } => {
            validate_axis(spreadsheet, sheet, Axis::Rows, false, *row, *count)?;
            validate_rows_restore(restore.as_deref())
        }
        EditOp::InsertColumns {
            sheet,
            column,
            count,
            restore,
        } => {
            validate_axis(spreadsheet, sheet, Axis::Columns, true, *column, *count)?;
            validate_columns_restore(restore.as_deref())
        }
        EditOp::DeleteColumns {
            sheet,
            column,
            count,
            restore,
        } => {
            validate_axis(spreadsheet, sheet, Axis::Columns, false, *column, *count)?;
            validate_columns_restore(restore.as_deref())
        }
        EditOp::AddSheet {
            name,
            index,
            restore,
        } => {
            let name = name.trim();
            validate_sheet_name(name)?;
            if spreadsheet
                .sheets
                .iter()
                .any(|sheet| sheet.name.to_lowercase() == name.to_lowercase())
            {
                return Err(EditError(format!("sheet '{name}' already exists")));
            }
            let index = index.unwrap_or(spreadsheet.sheets.len() as u32);
            if index as usize > spreadsheet.sheets.len() {
                return Err(EditError(format!(
                    "sheet index {index} out of range (0..={})",
                    spreadsheet.sheets.len()
                )));
            }
            if let Some(restore) = restore.as_deref() {
                validate_sheet_restore(restore, Some(name))?;
            }
            Ok(())
        }
        EditOp::RenameSheet {
            sheet,
            name,
            restore,
        } => {
            let Some(target) = spreadsheet.sheets.iter().position(|s| s.name == *sheet) else {
                return Err(EditError(format!("sheet '{sheet}' not found")));
            };
            let new_name = name.trim();
            validate_sheet_name(new_name)?;
            if spreadsheet.sheets.iter().enumerate().any(|(index, s)| {
                index != target && s.name.to_lowercase() == new_name.to_lowercase()
            }) {
                return Err(EditError(format!("sheet '{new_name}' already exists")));
            }
            if let Some(restore) = restore.as_deref() {
                validate_formula_restore(restore)?;
            }
            Ok(())
        }
        EditOp::MoveSheet { sheet, index } => {
            let Some(_) = spreadsheet.sheets.iter().position(|s| s.name == *sheet) else {
                return Err(EditError(format!("sheet '{sheet}' not found")));
            };
            if *index as usize >= spreadsheet.sheets.len() {
                return Err(EditError(format!(
                    "sheet index {index} out of range (0..{})",
                    spreadsheet.sheets.len()
                )));
            }
            Ok(())
        }
        EditOp::DeleteSheet { sheet, restore } => {
            let Some(_) = spreadsheet.sheets.iter().position(|s| s.name == *sheet) else {
                return Err(EditError(format!("sheet '{sheet}' not found")));
            };
            if spreadsheet.sheets.len() <= 1 {
                return Err(EditError(
                    "cannot delete the last remaining Sheet".to_owned(),
                ));
            }
            if let Some(restore) = restore.as_deref() {
                validate_formula_restore(restore)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_formula_restore(restore: &FormulaRestore) -> Result<(), EditError> {
    for (key, entry) in &restore.formulas {
        validate_cell_ref(key.cell)?;
        validate_sheet_name(&key.sheet)?;
        if let Some(text) = &entry.cell {
            validate_kept(text)?;
        }
        if let Some(text) = &entry.kept {
            validate_kept(text)?;
        }
    }
    Ok(())
}

fn validate_rows_restore(restore: Option<&RowsRestore>) -> Result<(), EditError> {
    let Some(restore) = restore else {
        return Ok(());
    };
    for (cell, value) in &restore.cells {
        validate_cell_ref(*cell)?;
        validate_cell_value(value)?;
    }
    for (cell, text) in &restore.kept {
        validate_cell_ref(*cell)?;
        validate_kept(text)?;
    }
    if let Some(formats) = &restore.formats {
        validate_formats(formats)?;
    }
    if let Some(after) = &restore.after_formats {
        validate_formats(after)?;
    }
    if let Some(rules) = &restore.conditional_formats {
        validate_conditional_formats(rules)?;
    }
    if let Some(rules) = &restore.after_conditional_formats {
        validate_conditional_formats(rules)?;
    }
    if let Some(frozen) = &restore.frozen {
        validate_frozen(*frozen)?;
    }
    if let Some(frozen) = restore.after_frozen {
        validate_frozen(frozen)?;
    }
    if let Some(charts) = &restore.charts {
        validate_charts(charts)?;
    }
    if let Some(charts) = &restore.after_charts {
        validate_charts(charts)?;
    }
    if let Some(preserved) = &restore.preserved {
        validate_preserved(preserved)?;
    }
    validate_formula_restore(&FormulaRestore {
        formulas: restore.formulas.clone(),
    })
}

fn validate_columns_restore(restore: Option<&ColumnsRestore>) -> Result<(), EditError> {
    let Some(restore) = restore else {
        return Ok(());
    };
    for (cell, value) in &restore.cells {
        validate_cell_ref(*cell)?;
        validate_cell_value(value)?;
    }
    for (cell, text) in &restore.kept {
        validate_cell_ref(*cell)?;
        validate_kept(text)?;
    }
    if let Some(formats) = &restore.formats {
        validate_formats(formats)?;
    }
    if let Some(after) = &restore.after_formats {
        validate_formats(after)?;
    }
    if let Some(rules) = &restore.conditional_formats {
        validate_conditional_formats(rules)?;
    }
    if let Some(rules) = &restore.after_conditional_formats {
        validate_conditional_formats(rules)?;
    }
    if let Some(frozen) = &restore.frozen {
        validate_frozen(*frozen)?;
    }
    if let Some(frozen) = restore.after_frozen {
        validate_frozen(frozen)?;
    }
    if let Some(charts) = &restore.charts {
        validate_charts(charts)?;
    }
    if let Some(charts) = &restore.after_charts {
        validate_charts(charts)?;
    }
    if let Some(widths) = &restore.column_widths {
        for column in widths.keys() {
            if *column == 0 || *column > MAX_COLUMNS {
                return Err(EditError(format!("column {column} out of range")));
            }
        }
    }
    if let Some(widths) = &restore.after_widths {
        for column in widths.keys() {
            if *column == 0 || *column > MAX_COLUMNS {
                return Err(EditError(format!("column {column} out of range")));
            }
        }
    }
    if let Some(preserved) = &restore.preserved {
        validate_preserved(preserved)?;
    }
    validate_formula_restore(&FormulaRestore {
        formulas: restore.formulas.clone(),
    })
}

fn validate_sheet_restore(
    restore: &SheetRestore,
    expected_name: Option<&str>,
) -> Result<(), EditError> {
    if let Some(snapshot) = &restore.sheet {
        validate_sheet_name(snapshot.name.trim())?;
        if let Some(expected) = expected_name
            && snapshot.name.trim().to_lowercase() != expected.to_lowercase()
        {
            return Err(EditError(
                "restored Sheet name does not match add_sheet name".to_owned(),
            ));
        }
        if !snapshot
            .cells
            .keys()
            .chain(snapshot.kept_values.keys())
            .all(|cell| {
                cell.row >= 1
                    && cell.row <= MAX_ROWS
                    && cell.column >= 1
                    && cell.column <= MAX_COLUMNS
            })
        {
            return Err(EditError(
                "restored Sheet has a cell outside spreadsheet limits".to_owned(),
            ));
        }
        for value in snapshot.cells.values() {
            validate_cell_value(value)?;
        }
        for text in snapshot.kept_values.values() {
            validate_kept(text)?;
        }
        validate_formats(&snapshot.formats)?;
        validate_conditional_formats(&snapshot.conditional_formats)?;
        validate_frozen(snapshot.frozen)?;
        for column in snapshot.column_widths.keys() {
            if *column == 0 || *column > MAX_COLUMNS {
                return Err(EditError(format!("column {column} out of range")));
            }
        }
        validate_preserved(&snapshot.preserved)?;
    }
    validate_formula_restore(&FormulaRestore {
        formulas: restore.formulas.clone(),
    })
}

pub(crate) fn validate_cell_value(value: &CellValue) -> Result<(), EditError> {
    match value {
        CellValue::Text(text) | CellValue::Formula(text) => validate_cell_text(text),
        CellValue::Number(number) if !number.is_finite() => {
            Err(EditError("cell number must be finite".to_owned()))
        }
        CellValue::Number(_) | CellValue::Bool(_) | CellValue::Date(_) => Ok(()),
    }
}

pub(crate) fn validate_formats(formats: &[FormatRule]) -> Result<(), EditError> {
    for rule in formats {
        match &rule.target {
            FormatRange::Cells(range) => {
                if range.start.row == 0
                    || range.end.row > MAX_ROWS
                    || range.start.column == 0
                    || range.end.column > MAX_COLUMNS
                    || range.start.row > range.end.row
                    || range.start.column > range.end.column
                {
                    return Err(EditError(
                        "format range is outside spreadsheet limits".to_owned(),
                    ));
                }
            }
            FormatRange::Columns { from, to } => {
                if *from == 0 || *to > MAX_COLUMNS || from > to {
                    return Err(EditError(
                        "format columns are outside spreadsheet limits".to_owned(),
                    ));
                }
            }
            FormatRange::Rows { from, to } => {
                if *from == 0 || *to > MAX_ROWS || from > to {
                    return Err(EditError(
                        "format rows are outside spreadsheet limits".to_owned(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_charts(charts: &[SheetChart]) -> Result<(), EditError> {
    if charts.len() > MAX_SHEET_CHARTS {
        return Err(EditError(format!(
            "a Sheet may have at most {MAX_SHEET_CHARTS} charts"
        )));
    }
    let mut seen = BTreeSet::new();
    for chart in charts {
        chart.validate().map_err(EditError)?;
        if !seen.insert(chart.id.as_str()) {
            return Err(EditError(format!("duplicate chart id '{}'", chart.id)));
        }
    }
    Ok(())
}

fn validate_frozen(frozen: FrozenPanes) -> Result<(), EditError> {
    if frozen.rows > MAX_ROWS || frozen.columns > MAX_COLUMNS {
        return Err(EditError(
            "frozen panes are outside spreadsheet limits".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_preserved(preserved: &[PreservedLine]) -> Result<(), EditError> {
    for line in preserved {
        match &line.anchor {
            ExtraAnchor::BeforeRow(row) if *row == 0 || *row > MAX_ROWS => {
                return Err(EditError(
                    "preserved line row is outside spreadsheet limits".to_owned(),
                ));
            }
            ExtraAnchor::AfterKept(cell) => validate_cell_ref(*cell)?,
            _ => {}
        }
    }
    Ok(())
}

fn validate_axis(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    axis: Axis,
    insert: bool,
    at: u32,
    count: u32,
) -> Result<(), EditError> {
    validate_sheet_name(sheet_name)?;
    let Some(sheet) = spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.name == sheet_name)
    else {
        return Err(EditError(format!("sheet '{sheet_name}' not found")));
    };
    let (limit, noun) = match axis {
        Axis::Rows => (MAX_ROWS, "row"),
        Axis::Columns => (MAX_COLUMNS, "column"),
    };
    if at == 0 || at > limit {
        return Err(EditError(format!("{noun} must be between 1 and {limit}")));
    }
    if count == 0 || count > limit {
        return Err(EditError(format!(
            "{noun} count must be between 1 and {limit}"
        )));
    }
    let Some(end) = at.checked_add(count - 1) else {
        return Err(EditError(format!("{noun} range is out of bounds")));
    };
    if end > limit {
        return Err(EditError(format!(
            "{noun}s {at}..{end} are outside the sheet ({limit})"
        )));
    }
    if insert {
        let place = match axis {
            Axis::Rows => "last row",
            Axis::Columns => "last column",
        };
        for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
            let value = axis.coord(*cell);
            if value >= at && value.checked_add(count).is_none_or(|new| new > limit) {
                return Err(EditError(format!(
                    "inserting {noun}s at {noun} {at} would push filled cells past the {place}"
                )));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Rows,
    Columns,
}

impl Axis {
    fn limit(self) -> u32 {
        match self {
            Self::Rows => MAX_ROWS,
            Self::Columns => MAX_COLUMNS,
        }
    }

    fn coord(self, cell: CellRef) -> u32 {
        match self {
            Self::Rows => cell.row,
            Self::Columns => cell.column,
        }
    }

    fn set_coord(self, cell: &mut CellRef, value: u32) {
        match self {
            Self::Rows => cell.row = value,
            Self::Columns => cell.column = value,
        }
    }
}

#[derive(Clone, Copy)]
struct AxisMove {
    axis: Axis,
    insert: bool,
    at: u32,
    count: u32,
}

impl AxisMove {
    fn end(self) -> u32 {
        self.at + self.count - 1
    }

    fn move_value(self, value: u32) -> Option<u32> {
        if self.insert {
            if value >= self.at {
                value.checked_add(self.count)
            } else {
                Some(value)
            }
        } else if value >= self.at && value <= self.end() {
            None
        } else if value > self.end() {
            Some(value - self.count)
        } else {
            Some(value)
        }
    }

    fn move_clamped(self, value: u32) -> u32 {
        self.move_value(value)
            .unwrap_or(self.at)
            .min(self.axis.limit())
    }

    fn move_range_clamped(self, low: u32, high: u32) -> (u32, u32) {
        if self.insert {
            let new_low = self.move_clamped(low);
            let new_high = self.move_clamped(high);
            (new_low.min(new_high), new_low.max(new_high))
        } else {
            let end = self.end();
            if low >= self.at && high <= end {
                return (
                    self.at.min(self.axis.limit()),
                    self.at.min(self.axis.limit()),
                );
            }
            let new_low = if low < self.at {
                low
            } else if low <= end {
                self.at
            } else {
                low - self.count
            };
            let new_high = if high < self.at {
                high
            } else if high <= end {
                self.at - 1
            } else {
                high - self.count
            };
            (new_low.min(new_high), new_low.max(new_high))
        }
    }

    fn move_cell(self, cell: CellRef) -> Option<CellRef> {
        let value = self.axis.coord(cell);
        let moved = self.move_value(value)?;
        let mut new_cell = cell;
        self.axis.set_coord(&mut new_cell, moved);
        Some(new_cell)
    }

    fn inverse_cell(self, target_sheet: &str, sheet: &str, cell: CellRef) -> Option<CellRef> {
        if !sheet.eq_ignore_ascii_case(target_sheet) {
            return Some(cell);
        }
        let value = self.axis.coord(cell);
        let old_value = if self.insert {
            if value < self.at {
                value
            } else if value < self.at + self.count {
                return None;
            } else {
                value - self.count
            }
        } else if value >= self.at {
            let old = value.checked_add(self.count)?;
            if old > self.axis.limit() {
                return None;
            }
            old
        } else {
            value
        };
        let mut old_cell = cell;
        self.axis.set_coord(&mut old_cell, old_value);
        Some(old_cell)
    }

    fn reverse(self) -> Self {
        Self {
            axis: self.axis,
            insert: !self.insert,
            at: self.at,
            count: self.count,
        }
    }

    fn reference_edit(self, sheet: &str) -> ReferenceEdit {
        match (self.axis, self.insert) {
            (Axis::Rows, true) => ReferenceEdit::InsertRows {
                sheet: sheet.to_owned(),
                at: self.at,
                count: self.count,
            },
            (Axis::Rows, false) => ReferenceEdit::DeleteRows {
                sheet: sheet.to_owned(),
                at: self.at,
                count: self.count,
            },
            (Axis::Columns, true) => ReferenceEdit::InsertColumns {
                sheet: sheet.to_owned(),
                at: self.at,
                count: self.count,
            },
            (Axis::Columns, false) => ReferenceEdit::DeleteColumns {
                sheet: sheet.to_owned(),
                at: self.at,
                count: self.count,
            },
        }
    }
}

/// Applies a structural operation to a Spreadsheet, assuming validation passed.
pub(crate) fn apply_structural(
    op: &EditOp,
    spreadsheet: &mut Spreadsheet,
) -> Result<StructuralOutcome, EditError> {
    let mut outcome = match op {
        EditOp::InsertRows {
            sheet,
            row,
            count,
            restore,
        } => apply_axis(
            spreadsheet,
            sheet,
            AxisMove {
                axis: Axis::Rows,
                insert: true,
                at: *row,
                count: *count,
            },
            restore.as_deref().map(AxisRestore::Rows),
        ),
        EditOp::DeleteRows {
            sheet,
            row,
            count,
            restore,
        } => apply_axis(
            spreadsheet,
            sheet,
            AxisMove {
                axis: Axis::Rows,
                insert: false,
                at: *row,
                count: *count,
            },
            restore.as_deref().map(AxisRestore::Rows),
        ),
        EditOp::InsertColumns {
            sheet,
            column,
            count,
            restore,
        } => apply_axis(
            spreadsheet,
            sheet,
            AxisMove {
                axis: Axis::Columns,
                insert: true,
                at: *column,
                count: *count,
            },
            restore.as_deref().map(AxisRestore::Columns),
        ),
        EditOp::DeleteColumns {
            sheet,
            column,
            count,
            restore,
        } => apply_axis(
            spreadsheet,
            sheet,
            AxisMove {
                axis: Axis::Columns,
                insert: false,
                at: *column,
                count: *count,
            },
            restore.as_deref().map(AxisRestore::Columns),
        ),
        EditOp::AddSheet {
            name,
            index,
            restore,
        } => apply_add_sheet(spreadsheet, name, *index, restore.as_deref()),
        EditOp::RenameSheet {
            sheet,
            name,
            restore,
        } => apply_rename_sheet(spreadsheet, sheet, name, restore.as_deref()),
        EditOp::MoveSheet { sheet, index } => apply_move_sheet(spreadsheet, sheet, *index),
        EditOp::DeleteSheet { sheet, restore } => {
            apply_delete_sheet(spreadsheet, sheet, restore.as_deref())
        }
        _ => Err(EditError("not a structural operation".to_owned())),
    }?;
    let movement = match op {
        EditOp::InsertRows {
            sheet, row, count, ..
        } => Some(StructureMove::InsertRows {
            sheet: sheet.clone(),
            row: *row,
            count: *count,
        }),
        EditOp::DeleteRows {
            sheet, row, count, ..
        } => Some(StructureMove::DeleteRows {
            sheet: sheet.clone(),
            row: *row,
            count: *count,
        }),
        EditOp::InsertColumns {
            sheet,
            column,
            count,
            ..
        } => Some(StructureMove::InsertColumns {
            sheet: sheet.clone(),
            column: *column,
            count: *count,
        }),
        EditOp::DeleteColumns {
            sheet,
            column,
            count,
            ..
        } => Some(StructureMove::DeleteColumns {
            sheet: sheet.clone(),
            column: *column,
            count: *count,
        }),
        EditOp::RenameSheet { sheet, name, .. } => Some(StructureMove::RenameSheet {
            sheet: sheet.clone(),
            name: name.trim().to_owned(),
        }),
        EditOp::AddSheet { name, .. } => Some(StructureMove::AddSheet {
            name: name.trim().to_owned(),
        }),
        EditOp::MoveSheet { sheet, .. } => Some(StructureMove::MoveSheet {
            sheet: sheet.clone(),
        }),
        EditOp::DeleteSheet { sheet, .. } => Some(StructureMove::DeleteSheet {
            sheet: sheet.clone(),
        }),
        _ => None,
    };
    if let Some(movement) = movement {
        outcome.structure.moves.push(movement);
    }
    Ok(outcome)
}

enum AxisRestore<'a> {
    Rows(&'a RowsRestore),
    Columns(&'a ColumnsRestore),
}

impl<'a> AxisRestore<'a> {
    fn cells(&self) -> &BTreeMap<CellRef, CellValue> {
        match self {
            Self::Rows(r) => &r.cells,
            Self::Columns(r) => &r.cells,
        }
    }

    fn kept(&self) -> &BTreeMap<CellRef, String> {
        match self {
            Self::Rows(r) => &r.kept,
            Self::Columns(r) => &r.kept,
        }
    }

    fn frozen(&self) -> Option<FrozenPanes> {
        match self {
            Self::Rows(r) => r.frozen,
            Self::Columns(r) => r.frozen,
        }
    }

    fn after_frozen(&self) -> Option<FrozenPanes> {
        match self {
            Self::Rows(r) => r.after_frozen,
            Self::Columns(r) => r.after_frozen,
        }
    }

    fn formats(&self) -> Option<&Vec<FormatRule>> {
        match self {
            Self::Rows(r) => r.formats.as_ref(),
            Self::Columns(r) => r.formats.as_ref(),
        }
    }

    fn after_formats(&self) -> Option<&Vec<FormatRule>> {
        match self {
            Self::Rows(r) => r.after_formats.as_ref(),
            Self::Columns(r) => r.after_formats.as_ref(),
        }
    }

    fn conditional_formats(&self) -> Option<&Vec<ConditionalFormatRule>> {
        match self {
            Self::Rows(r) => r.conditional_formats.as_ref(),
            Self::Columns(r) => r.conditional_formats.as_ref(),
        }
    }

    fn after_conditional_formats(&self) -> Option<&Vec<ConditionalFormatRule>> {
        match self {
            Self::Rows(r) => r.after_conditional_formats.as_ref(),
            Self::Columns(r) => r.after_conditional_formats.as_ref(),
        }
    }

    fn charts(&self) -> Option<&Vec<SheetChart>> {
        match self {
            Self::Rows(r) => r.charts.as_ref(),
            Self::Columns(r) => r.charts.as_ref(),
        }
    }

    fn after_charts(&self) -> Option<&Vec<SheetChart>> {
        match self {
            Self::Rows(r) => r.after_charts.as_ref(),
            Self::Columns(r) => r.after_charts.as_ref(),
        }
    }

    fn preserved(&self) -> Option<&Vec<PreservedLine>> {
        match self {
            Self::Rows(r) => r.preserved.as_ref(),
            Self::Columns(r) => r.preserved.as_ref(),
        }
    }

    fn column_widths(&self) -> Option<&BTreeMap<u32, u32>> {
        match self {
            Self::Rows(_) => None,
            Self::Columns(r) => r.column_widths.as_ref(),
        }
    }

    fn after_widths(&self) -> Option<&BTreeMap<u32, u32>> {
        match self {
            Self::Rows(_) => None,
            Self::Columns(r) => r.after_widths.as_ref(),
        }
    }

    fn formulas(&self) -> &BTreeMap<SheetCellRef, FormulaOverride> {
        match self {
            Self::Rows(r) => &r.formulas,
            Self::Columns(r) => &r.formulas,
        }
    }
}

fn apply_axis(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    movement: AxisMove,
    restore: Option<AxisRestore<'_>>,
) -> Result<StructuralOutcome, EditError> {
    let target_index = spreadsheet
        .sheets
        .iter()
        .position(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    let target_name = spreadsheet.sheets[target_index].name.clone();
    let reference_edit = movement.reference_edit(&target_name);

    let mut deleted_cells = BTreeMap::new();
    let mut deleted_kept = BTreeMap::new();
    let mut before_formula_texts: BTreeMap<(String, CellRef, bool), String> = BTreeMap::new();
    for sheet in &spreadsheet.sheets {
        for (cell, value) in &sheet.cells {
            if let CellValue::Formula(text) = value {
                before_formula_texts.insert((sheet.name.clone(), *cell, false), text.clone());
            }
        }
        for (cell, text) in &sheet.kept_values {
            before_formula_texts.insert((sheet.name.clone(), *cell, true), text.clone());
        }
    }
    let old_formats;
    let old_conditional_formats;
    let old_frozen;
    let old_charts;
    let old_preserved;
    let old_widths;
    {
        let sheet = &spreadsheet.sheets[target_index];
        old_formats = sheet.formats.clone();
        old_conditional_formats = sheet.conditional_formats.clone();
        old_frozen = sheet.frozen;
        old_charts = sheet.charts.clone();
        old_preserved = sheet.preserved.clone();
        old_widths = sheet.column_widths.clone();
        if !movement.insert {
            let end = movement.end();
            for (cell, value) in &sheet.cells {
                let coord = movement.axis.coord(*cell);
                if coord >= movement.at && coord <= end {
                    deleted_cells.insert(*cell, value.clone());
                }
            }
            for (cell, text) in &sheet.kept_values {
                let coord = movement.axis.coord(*cell);
                if coord >= movement.at && coord <= end {
                    deleted_kept.insert(*cell, text.clone());
                }
            }
        }
    }

    let mut rewrites = Vec::new();
    {
        let sheet = &mut spreadsheet.sheets[target_index];
        let old_cells = std::mem::take(&mut sheet.cells);
        let mut new_cells = BTreeMap::new();
        for (cell, value) in old_cells {
            let Some(new_cell) = movement.move_cell(cell) else {
                continue;
            };
            let value = match value {
                CellValue::Formula(text) => {
                    let outcome = rewrite_formula(&text, &target_name, &reference_edit);
                    if outcome.out_of_bounds {
                        return Err(axis_overflow_error(movement, &target_name, cell));
                    }
                    if outcome.changed {
                        let new_text = outcome.text.clone();
                        rewrites.push(RewriteRecord {
                            old_sheet: target_name.clone(),
                            old_cell: cell,
                            new_sheet: target_name.clone(),
                            new_cell,
                            old_text: text,
                            new_text: new_text.clone(),
                            kept: false,
                            introduced_ref_error: outcome.introduced_ref_error,
                            range_extent_changed: outcome.range_extent_changed,
                            out_of_bounds: outcome.out_of_bounds,
                            noncanonical: outcome.noncanonical,
                        });
                        CellValue::Formula(new_text)
                    } else {
                        CellValue::Formula(text)
                    }
                }
                other => other,
            };
            new_cells.insert(new_cell, value);
        }
        sheet.cells = new_cells;

        let old_kept = std::mem::take(&mut sheet.kept_values);
        let mut new_kept = BTreeMap::new();
        for (cell, text) in old_kept {
            let Some(new_cell) = movement.move_cell(cell) else {
                continue;
            };
            let outcome = rewrite_formula(&text, &target_name, &reference_edit);
            if outcome.out_of_bounds {
                return Err(axis_overflow_error(movement, &target_name, cell));
            }
            if outcome.changed {
                let new_text = outcome.text.clone();
                rewrites.push(RewriteRecord {
                    old_sheet: target_name.clone(),
                    old_cell: cell,
                    new_sheet: target_name.clone(),
                    new_cell,
                    old_text: text,
                    new_text: new_text.clone(),
                    kept: true,
                    introduced_ref_error: outcome.introduced_ref_error,
                    range_extent_changed: outcome.range_extent_changed,
                    out_of_bounds: outcome.out_of_bounds,
                    noncanonical: outcome.noncanonical,
                });
                new_kept.insert(new_cell, new_text);
            } else {
                new_kept.insert(new_cell, text);
            }
        }
        sheet.kept_values = new_kept;

        if movement.axis == Axis::Columns {
            let widths = std::mem::take(&mut sheet.column_widths);
            let mut new_widths = BTreeMap::new();
            for (column, width) in widths {
                if let Some(new_column) = movement.move_value(column)
                    && new_column <= MAX_COLUMNS
                {
                    new_widths.insert(new_column, width);
                }
            }
            sheet.column_widths = new_widths;
        }
        transform_frozen(&mut sheet.frozen, movement);
        transform_conditional_formats(&mut sheet.conditional_formats, movement);
        sheet.charts = transform_charts_only(&sheet.charts, movement);
        transform_formats_and_preserved(sheet, movement);
    }

    for index in 0..spreadsheet.sheets.len() {
        if index == target_index {
            continue;
        }
        let context = spreadsheet.sheets[index].name.clone();
        let old_cells = std::mem::take(&mut spreadsheet.sheets[index].cells);
        let mut new_cells = BTreeMap::new();
        for (cell, value) in old_cells {
            let value = match value {
                CellValue::Formula(text) => {
                    let outcome = rewrite_formula(&text, &context, &reference_edit);
                    if outcome.out_of_bounds {
                        return Err(axis_overflow_error(movement, &context, cell));
                    }
                    if outcome.changed {
                        let new_text = outcome.text.clone();
                        rewrites.push(RewriteRecord {
                            old_sheet: context.clone(),
                            old_cell: cell,
                            new_sheet: context.clone(),
                            new_cell: cell,
                            old_text: text,
                            new_text: new_text.clone(),
                            kept: false,
                            introduced_ref_error: outcome.introduced_ref_error,
                            range_extent_changed: outcome.range_extent_changed,
                            out_of_bounds: outcome.out_of_bounds,
                            noncanonical: outcome.noncanonical,
                        });
                        CellValue::Formula(new_text)
                    } else {
                        CellValue::Formula(text)
                    }
                }
                other => other,
            };
            new_cells.insert(cell, value);
        }
        spreadsheet.sheets[index].cells = new_cells;

        let old_kept = std::mem::take(&mut spreadsheet.sheets[index].kept_values);
        let mut new_kept = BTreeMap::new();
        for (cell, text) in old_kept {
            let outcome = rewrite_formula(&text, &context, &reference_edit);
            if outcome.out_of_bounds {
                return Err(axis_overflow_error(movement, &context, cell));
            }
            if outcome.changed {
                let new_text = outcome.text.clone();
                rewrites.push(RewriteRecord {
                    old_sheet: context.clone(),
                    old_cell: cell,
                    new_sheet: context.clone(),
                    new_cell: cell,
                    old_text: text,
                    new_text: new_text.clone(),
                    kept: true,
                    introduced_ref_error: outcome.introduced_ref_error,
                    range_extent_changed: outcome.range_extent_changed,
                    out_of_bounds: outcome.out_of_bounds,
                    noncanonical: outcome.noncanonical,
                });
                new_kept.insert(cell, new_text);
            } else {
                new_kept.insert(cell, text);
            }
        }
        spreadsheet.sheets[index].kept_values = new_kept;
    }

    if let Some(restore) = &restore {
        let sheet = &mut spreadsheet.sheets[target_index];
        for (cell, value) in restore.cells() {
            sheet.cells.insert(*cell, value.clone());
        }
        for (cell, text) in restore.kept() {
            sheet.kept_values.insert(*cell, text.clone());
        }
        if let Some(formats) = restore.formats() {
            sheet.formats = if let Some(after) = restore.after_formats() {
                let after_in_geometry = transform_formats_only(after, movement);
                super::restored_formats(formats, &after_in_geometry, &sheet.formats)
            } else {
                formats.clone()
            };
        }
        if let Some(rules) = restore.conditional_formats() {
            sheet.conditional_formats = if let Some(after) = restore.after_conditional_formats() {
                let after_in_geometry = transform_conditional_formats_only(after, movement);
                if sheet.conditional_formats == after_in_geometry {
                    rules.clone()
                } else {
                    sheet.conditional_formats.clone()
                }
            } else {
                rules.clone()
            };
        }
        if let Some(before_frozen) = restore.frozen() {
            let desired = if let Some(after) = restore.after_frozen() {
                if old_frozen == after {
                    before_frozen
                } else {
                    old_frozen
                }
            } else {
                before_frozen
            };
            sheet.frozen = desired;
        }
        if let Some(charts) = restore.charts() {
            sheet.charts = if let Some(after) = restore.after_charts() {
                let after_in_geometry = transform_charts_only(after, movement);
                if sheet.charts == after_in_geometry {
                    charts.clone()
                } else {
                    sheet.charts.clone()
                }
            } else {
                charts.clone()
            };
        }
        if let Some(preserved) = restore.preserved() {
            sheet.preserved = preserved.clone();
        }
        if let Some(widths) = restore.column_widths() {
            let merged = if let Some(after) = restore.after_widths() {
                let after_in_geometry = transform_widths_only(after, movement);
                let current = sheet.column_widths.clone();
                let mut columns: BTreeSet<u32> = BTreeSet::new();
                columns.extend(widths.keys().copied());
                columns.extend(after_in_geometry.keys().copied());
                columns.extend(current.keys().copied());
                let mut result = BTreeMap::new();
                for column in columns {
                    let before_value = widths.get(&column).copied();
                    let after_value = after_in_geometry.get(&column).copied();
                    let current_value = current.get(&column).copied();
                    let desired = if current_value == after_value {
                        before_value
                    } else {
                        current_value
                    };
                    if let Some(width) = desired {
                        result.insert(column, width);
                    }
                }
                result
            } else {
                widths.clone()
            };
            sheet.column_widths = merged;
        }
        apply_formula_restore(spreadsheet, restore.formulas())?;
    }

    let reverse_edit = movement.reverse().reference_edit(&target_name);
    let mut formula_restore = BTreeMap::new();
    for sheet in &spreadsheet.sheets {
        let sheet_name = sheet.name.clone();
        for (cell, value) in &sheet.cells {
            let CellValue::Formula(text) = value else {
                continue;
            };
            let Some(old_cell) = movement.inverse_cell(&target_name, &sheet_name, *cell) else {
                continue;
            };
            let Some(old_text) = before_formula_texts
                .get(&(sheet_name.clone(), old_cell, false))
                .cloned()
            else {
                continue;
            };
            let predicted = rewrite_formula(text, &sheet_name, &reverse_edit);
            if predicted.text != old_text {
                add_formula_override(
                    &mut formula_restore,
                    SheetCellRef {
                        sheet: sheet_name.clone(),
                        cell: old_cell,
                    },
                    false,
                    old_text,
                );
            }
        }
        for (cell, text) in &sheet.kept_values {
            let Some(old_cell) = movement.inverse_cell(&target_name, &sheet_name, *cell) else {
                continue;
            };
            let Some(old_text) = before_formula_texts
                .get(&(sheet_name.clone(), old_cell, true))
                .cloned()
            else {
                continue;
            };
            let predicted = rewrite_formula(text, &sheet_name, &reverse_edit);
            if predicted.text != old_text {
                add_formula_override(
                    &mut formula_restore,
                    SheetCellRef {
                        sheet: sheet_name.clone(),
                        cell: old_cell,
                    },
                    true,
                    old_text,
                );
            }
        }
    }

    let reverse_op = match movement.axis {
        Axis::Rows => {
            let restore_payload = RowsRestore {
                cells: deleted_cells,
                kept: deleted_kept,
                formats: Some(old_formats),
                after_formats: Some(spreadsheet.sheets[target_index].formats.clone()),
                conditional_formats: Some(old_conditional_formats),
                after_conditional_formats: Some(
                    spreadsheet.sheets[target_index].conditional_formats.clone(),
                ),
                frozen: Some(old_frozen),
                after_frozen: Some(spreadsheet.sheets[target_index].frozen),
                charts: Some(old_charts),
                after_charts: Some(spreadsheet.sheets[target_index].charts.clone()),
                preserved: Some(old_preserved),
                formulas: formula_restore,
            };
            if movement.insert {
                EditOp::DeleteRows {
                    sheet: target_name.clone(),
                    row: movement.at,
                    count: movement.count,
                    restore: Some(Box::new(restore_payload)),
                }
            } else {
                EditOp::InsertRows {
                    sheet: target_name.clone(),
                    row: movement.at,
                    count: movement.count,
                    restore: Some(Box::new(restore_payload)),
                }
            }
        }
        Axis::Columns => {
            let restore_payload = ColumnsRestore {
                cells: deleted_cells,
                kept: deleted_kept,
                formats: Some(old_formats),
                after_formats: Some(spreadsheet.sheets[target_index].formats.clone()),
                conditional_formats: Some(old_conditional_formats),
                after_conditional_formats: Some(
                    spreadsheet.sheets[target_index].conditional_formats.clone(),
                ),
                frozen: Some(old_frozen),
                after_frozen: Some(spreadsheet.sheets[target_index].frozen),
                charts: Some(old_charts),
                after_charts: Some(spreadsheet.sheets[target_index].charts.clone()),
                column_widths: Some(old_widths),
                after_widths: Some(spreadsheet.sheets[target_index].column_widths.clone()),
                preserved: Some(old_preserved),
                formulas: formula_restore,
            };
            if movement.insert {
                EditOp::DeleteColumns {
                    sheet: target_name.clone(),
                    column: movement.at,
                    count: movement.count,
                    restore: Some(Box::new(restore_payload)),
                }
            } else {
                EditOp::InsertColumns {
                    sheet: target_name.clone(),
                    column: movement.at,
                    count: movement.count,
                    restore: Some(Box::new(restore_payload)),
                }
            }
        }
    };

    let mut structure_cells: Vec<SheetCellRef> = rewrites
        .iter()
        .map(|record| SheetCellRef {
            sheet: record.new_sheet.clone(),
            cell: record.new_cell,
        })
        .collect();
    let mut restored_formulas = BTreeSet::new();
    let mut restored_cells = BTreeSet::new();
    if let Some(restore) = &restore {
        structure_cells.extend(restore.formulas().keys().cloned());
        restored_formulas.extend(restored_formula_keys(restore.formulas()));
        for cell in restore.cells().keys().chain(restore.kept().keys()) {
            restored_cells.insert((target_name.clone(), *cell));
        }
    }
    Ok(StructuralOutcome {
        reverse: vec![reverse_op],
        structure: StructureChange {
            rows_or_columns_moved: vec![target_name],
            sheets_changed: false,
            moves: Vec::new(),
            rewritten_ranges: Vec::new(),
        },
        rewrites,
        structure_cells,
        restored_formulas,
        restored_cells,
    })
}

fn axis_overflow_error(movement: AxisMove, sheet: &str, cell: CellRef) -> EditError {
    let noun = match movement.axis {
        Axis::Rows => "row",
        Axis::Columns => "column",
    };
    EditError(format!(
        "inserting {noun}s would push a reference in {sheet}!{cell} past the last {noun}"
    ))
}

fn transform_frozen(frozen: &mut FrozenPanes, movement: AxisMove) {
    match movement.axis {
        Axis::Rows => {
            let count = &mut frozen.rows;
            if movement.insert {
                if movement.at <= *count {
                    *count = count.saturating_add(movement.count).min(MAX_ROWS);
                }
            } else if movement.at <= *count {
                let overlap = (*count).min(movement.end()) - movement.at + 1;
                *count -= overlap;
            }
        }
        Axis::Columns => {
            let count = &mut frozen.columns;
            if movement.insert {
                if movement.at <= *count {
                    *count = count.saturating_add(movement.count).min(MAX_COLUMNS);
                }
            } else if movement.at <= *count {
                let overlap = (*count).min(movement.end()) - movement.at + 1;
                *count -= overlap;
            }
        }
    }
}

fn transform_format_target(target: &FormatRange, movement: AxisMove) -> Option<FormatRange> {
    match (target, movement.axis) {
        (FormatRange::Rows { from, to }, Axis::Rows)
        | (FormatRange::Columns { from, to }, Axis::Columns) => {
            if !movement.insert {
                let end = movement.end();
                if *from >= movement.at && *to <= end {
                    return None;
                }
            }
            let (new_from, new_to) = movement.move_range_clamped(*from, *to);
            Some(match movement.axis {
                Axis::Rows => FormatRange::Rows {
                    from: new_from,
                    to: new_to,
                },
                Axis::Columns => FormatRange::Columns {
                    from: new_from,
                    to: new_to,
                },
            })
        }
        (FormatRange::Rows { .. }, Axis::Columns) | (FormatRange::Columns { .. }, Axis::Rows) => {
            Some(target.clone())
        }
        (FormatRange::Cells(range), Axis::Rows) => {
            if !movement.insert {
                let end = movement.end();
                if range.start.row >= movement.at && range.end.row <= end {
                    return None;
                }
            }
            let (new_from, new_to) = movement.move_range_clamped(range.start.row, range.end.row);
            Some(FormatRange::Cells(super::CellRange {
                start: CellRef::new(new_from, range.start.column),
                end: CellRef::new(new_to, range.end.column),
            }))
        }
        (FormatRange::Cells(range), Axis::Columns) => {
            if !movement.insert {
                let end = movement.end();
                if range.start.column >= movement.at && range.end.column <= end {
                    return None;
                }
            }
            let (new_from, new_to) =
                movement.move_range_clamped(range.start.column, range.end.column);
            Some(FormatRange::Cells(super::CellRange {
                start: CellRef::new(range.start.row, new_from),
                end: CellRef::new(range.end.row, new_to),
            }))
        }
    }
}

fn transform_widths_only(widths: &BTreeMap<u32, u32>, movement: AxisMove) -> BTreeMap<u32, u32> {
    let mut out = BTreeMap::new();
    if movement.axis != Axis::Columns {
        return widths.clone();
    }
    for (column, width) in widths {
        if let Some(new_column) = movement.move_value(*column)
            && new_column <= MAX_COLUMNS
        {
            out.insert(new_column, *width);
        }
    }
    out
}

fn transform_conditional_range(range: CellRange, movement: AxisMove) -> Option<CellRange> {
    match movement.axis {
        Axis::Rows => {
            if !movement.insert {
                let end = movement.end();
                if range.start.row >= movement.at && range.end.row <= end {
                    return None;
                }
            }
            let (new_start, new_end) = movement.move_range_clamped(range.start.row, range.end.row);
            CellRange::new(
                CellRef::new(new_start, range.start.column),
                CellRef::new(new_end, range.end.column),
            )
            .ok()
        }
        Axis::Columns => {
            if !movement.insert {
                let end = movement.end();
                if range.start.column >= movement.at && range.end.column <= end {
                    return None;
                }
            }
            let (new_start, new_end) =
                movement.move_range_clamped(range.start.column, range.end.column);
            CellRange::new(
                CellRef::new(range.start.row, new_start),
                CellRef::new(range.end.row, new_end),
            )
            .ok()
        }
    }
}

fn transform_conditional_formats(rules: &mut Vec<ConditionalFormatRule>, movement: AxisMove) {
    *rules = transform_conditional_formats_only(rules, movement);
}

fn transform_conditional_formats_only(
    rules: &[ConditionalFormatRule],
    movement: AxisMove,
) -> Vec<ConditionalFormatRule> {
    rules
        .iter()
        .filter_map(|rule| {
            transform_conditional_range(rule.range, movement).map(|range| ConditionalFormatRule {
                range,
                op: rule.op.clone(),
                tone: rule.tone,
            })
        })
        .collect()
}

fn transform_formats_only(rules: &[FormatRule], movement: AxisMove) -> Vec<FormatRule> {
    rules
        .iter()
        .filter_map(|rule| {
            transform_format_target(&rule.target, movement).map(|target| FormatRule {
                target,
                format: rule.format.clone(),
            })
        })
        .collect()
}

fn transform_chart_range(range: super::CellRange, movement: AxisMove) -> Option<super::CellRange> {
    match movement.axis {
        Axis::Rows => {
            if !movement.insert {
                let end = movement.end();
                if range.start.row >= movement.at && range.end.row <= end {
                    return None;
                }
            }
            let (new_from, new_to) = movement.move_range_clamped(range.start.row, range.end.row);
            Some(super::CellRange {
                start: CellRef::new(new_from, range.start.column),
                end: CellRef::new(new_to, range.end.column),
            })
        }
        Axis::Columns => {
            if !movement.insert {
                let end = movement.end();
                if range.start.column >= movement.at && range.end.column <= end {
                    return None;
                }
            }
            let (new_from, new_to) =
                movement.move_range_clamped(range.start.column, range.end.column);
            Some(super::CellRange {
                start: CellRef::new(range.start.row, new_from),
                end: CellRef::new(range.end.row, new_to),
            })
        }
    }
}

fn transform_charts_only(charts: &[SheetChart], movement: AxisMove) -> Vec<SheetChart> {
    charts
        .iter()
        .filter_map(|chart| {
            transform_chart_range(chart.range, movement).map(|range| SheetChart {
                range,
                ..chart.clone()
            })
        })
        .collect()
}

fn transform_formats_and_preserved(sheet: &mut Sheet, movement: AxisMove) {
    let old_formats = std::mem::take(&mut sheet.formats);
    let mut new_formats = Vec::with_capacity(old_formats.len());
    let mut mapping: Vec<Option<usize>> = Vec::with_capacity(old_formats.len());
    for rule in old_formats {
        if let Some(target) = transform_format_target(&rule.target, movement) {
            let new_index = new_formats.len();
            mapping.push(Some(new_index));
            new_formats.push(FormatRule {
                target,
                format: rule.format,
            });
        } else {
            mapping.push(None);
        }
    }
    sheet.formats = new_formats;
    for line in &mut sheet.preserved {
        line.anchor = match &line.anchor {
            ExtraAnchor::BeforeRow(row) if movement.axis == Axis::Rows => {
                let new_row = match movement.move_value(*row) {
                    Some(value) => value,
                    None => movement.at,
                };
                ExtraAnchor::BeforeRow(new_row.min(MAX_ROWS))
            }
            ExtraAnchor::AfterKept(cell) => {
                let mut moved = *cell;
                let coord = movement.axis.coord(*cell);
                if let Some(new_value) = movement.move_value(coord) {
                    movement
                        .axis
                        .set_coord(&mut moved, new_value.min(movement.axis.limit()));
                }
                ExtraAnchor::AfterKept(moved)
            }
            ExtraAnchor::AfterFormat(index) => match mapping.get(*index).copied().flatten() {
                Some(new_index) => ExtraAnchor::AfterFormat(new_index),
                None => {
                    let kept_before = mapping
                        .iter()
                        .take((*index).min(mapping.len()))
                        .filter(|item| item.is_some())
                        .count();
                    if kept_before == 0 {
                        ExtraAnchor::AfterFrozen
                    } else {
                        ExtraAnchor::AfterFormat(kept_before - 1)
                    }
                }
            },
            ExtraAnchor::AfterCondFmt(index) => {
                let count = sheet.conditional_formats.len();
                ExtraAnchor::AfterCondFmt((*index).min(count.saturating_sub(1)))
            }
            ExtraAnchor::AfterChart(index) => {
                ExtraAnchor::AfterChart((*index).min(sheet.charts.len().saturating_sub(1)))
            }
            other => other.clone(),
        };
    }
}

fn apply_formula_restore(
    spreadsheet: &mut Spreadsheet,
    formulas: &BTreeMap<SheetCellRef, FormulaOverride>,
) -> Result<(), EditError> {
    for (key, entry) in formulas {
        let Some(sheet) = spreadsheet
            .sheets
            .iter_mut()
            .find(|sheet| sheet.name == key.sheet)
        else {
            return Err(EditError(format!(
                "restore references missing Sheet '{}'",
                key.sheet
            )));
        };
        if let Some(text) = &entry.cell {
            if matches!(sheet.cells.get(&key.cell), Some(CellValue::Formula(_))) {
                sheet
                    .cells
                    .insert(key.cell, CellValue::Formula(text.clone()));
            } else {
                return Err(EditError(format!(
                    "restore references missing formula cell {}!{}",
                    key.sheet,
                    key.cell.to_a1()
                )));
            }
        }
        if let Some(text) = &entry.kept {
            if let Some(slot) = sheet.kept_values.get_mut(&key.cell) {
                *slot = text.clone();
            } else {
                return Err(EditError(format!(
                    "restore references missing kept formula cell {}!{}",
                    key.sheet,
                    key.cell.to_a1()
                )));
            }
        }
    }
    Ok(())
}

fn apply_add_sheet(
    spreadsheet: &mut Spreadsheet,
    name: &str,
    index: Option<u32>,
    restore: Option<&SheetRestore>,
) -> Result<StructuralOutcome, EditError> {
    let name = name.trim().to_owned();
    let mut formulas_to_restore = BTreeMap::new();
    for sheet in &spreadsheet.sheets {
        for (cell, value) in &sheet.cells {
            if let CellValue::Formula(text) = value {
                let outcome = rewrite_formula(
                    text,
                    &sheet.name,
                    &ReferenceEdit::DeleteSheet { name: name.clone() },
                );
                if outcome.changed {
                    add_formula_override(
                        &mut formulas_to_restore,
                        SheetCellRef {
                            sheet: sheet.name.clone(),
                            cell: *cell,
                        },
                        false,
                        text.clone(),
                    );
                }
            }
        }
        for (cell, text) in &sheet.kept_values {
            let outcome = rewrite_formula(
                text,
                &sheet.name,
                &ReferenceEdit::DeleteSheet { name: name.clone() },
            );
            if outcome.changed {
                add_formula_override(
                    &mut formulas_to_restore,
                    SheetCellRef {
                        sheet: sheet.name.clone(),
                        cell: *cell,
                    },
                    true,
                    text.clone(),
                );
            }
        }
    }
    let insertion_index = index.unwrap_or(spreadsheet.sheets.len() as u32) as usize;
    let snapshot = restore.and_then(|r| r.sheet.as_ref());
    let new_sheet = if let Some(snapshot) = snapshot {
        Sheet {
            name: snapshot.name.trim().to_owned(),
            cells: snapshot.cells.clone(),
            column_widths: snapshot.column_widths.clone(),
            frozen: snapshot.frozen,
            formats: snapshot.formats.clone(),
            conditional_formats: snapshot.conditional_formats.clone(),
            kept_values: snapshot.kept_values.clone(),
            charts: snapshot.charts.clone(),
            preserved: snapshot.preserved.clone(),
        }
    } else {
        Sheet::new(name.clone())
    };
    spreadsheet.sheets.insert(insertion_index, new_sheet);
    let mut structure_cells = Vec::new();
    let mut restored_formulas = BTreeSet::new();
    if let Some(restore) = restore {
        apply_formula_restore(spreadsheet, &restore.formulas)?;
        for key in restore.formulas.keys() {
            structure_cells.push(key.clone());
        }
        restored_formulas.extend(restored_formula_keys(&restore.formulas));
    }
    let reverse_restore = if formulas_to_restore.is_empty() {
        None
    } else {
        Some(Box::new(FormulaRestore {
            formulas: formulas_to_restore,
        }))
    };
    Ok(StructuralOutcome {
        reverse: vec![EditOp::DeleteSheet {
            sheet: name,
            restore: reverse_restore,
        }],
        structure: StructureChange {
            rows_or_columns_moved: Vec::new(),
            sheets_changed: true,
            moves: Vec::new(),
            rewritten_ranges: Vec::new(),
        },
        rewrites: Vec::new(),
        structure_cells,
        restored_formulas,
        restored_cells: BTreeSet::new(),
    })
}

fn apply_rename_sheet(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    new_name: &str,
    restore: Option<&FormulaRestore>,
) -> Result<StructuralOutcome, EditError> {
    let new_name = new_name.trim().to_owned();
    let target_index = spreadsheet
        .sheets
        .iter()
        .position(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    let old_name = spreadsheet.sheets[target_index].name.clone();
    if old_name == new_name {
        let restored_formulas = restore
            .map(|restore| restored_formula_keys(&restore.formulas))
            .unwrap_or_default();
        if let Some(restore) = restore {
            apply_formula_restore(spreadsheet, &restore.formulas)?;
        }
        return Ok(StructuralOutcome {
            reverse: vec![EditOp::RenameSheet {
                sheet: old_name.clone(),
                name: old_name,
                restore: None,
            }],
            structure: StructureChange {
                rows_or_columns_moved: Vec::new(),
                sheets_changed: true,
                moves: Vec::new(),
                rewritten_ranges: Vec::new(),
            },
            rewrites: Vec::new(),
            structure_cells: Vec::new(),
            restored_formulas,
            restored_cells: BTreeSet::new(),
        });
    }
    let reference_edit = ReferenceEdit::RenameSheet {
        old_name: old_name.clone(),
        new_name: new_name.clone(),
    };
    let mut rewrites = Vec::new();
    for (index, sheet) in spreadsheet.sheets.iter_mut().enumerate() {
        let context = sheet.name.clone();
        let old_sheet_name = context.clone();
        let new_sheet_name = if index == target_index {
            new_name.clone()
        } else {
            context.clone()
        };
        for (cell, value) in sheet.cells.iter_mut() {
            if let CellValue::Formula(text) = value {
                let outcome = rewrite_formula(text, &context, &reference_edit);
                if outcome.changed {
                    let new_text = outcome.text.clone();
                    rewrites.push(RewriteRecord {
                        old_sheet: old_sheet_name.clone(),
                        old_cell: *cell,
                        new_sheet: new_sheet_name.clone(),
                        new_cell: *cell,
                        old_text: text.clone(),
                        new_text: new_text.clone(),
                        kept: false,
                        introduced_ref_error: outcome.introduced_ref_error,
                        range_extent_changed: outcome.range_extent_changed,
                        out_of_bounds: outcome.out_of_bounds,
                        noncanonical: outcome.noncanonical,
                    });
                    *text = new_text;
                }
            }
        }
        for (cell, text) in sheet.kept_values.iter_mut() {
            let outcome = rewrite_formula(text, &context, &reference_edit);
            if outcome.changed {
                let new_text = outcome.text.clone();
                rewrites.push(RewriteRecord {
                    old_sheet: old_sheet_name.clone(),
                    old_cell: *cell,
                    new_sheet: new_sheet_name.clone(),
                    new_cell: *cell,
                    old_text: text.clone(),
                    new_text: new_text.clone(),
                    kept: true,
                    introduced_ref_error: outcome.introduced_ref_error,
                    range_extent_changed: outcome.range_extent_changed,
                    out_of_bounds: outcome.out_of_bounds,
                    noncanonical: outcome.noncanonical,
                });
                *text = new_text;
            }
        }
    }
    spreadsheet.sheets[target_index].name = new_name.clone();
    let mut restored_formulas = BTreeSet::new();
    if let Some(restore) = restore {
        apply_formula_restore(spreadsheet, &restore.formulas)?;
        restored_formulas.extend(restored_formula_keys(&restore.formulas));
    }
    let reverse_edit = ReferenceEdit::RenameSheet {
        old_name: new_name.clone(),
        new_name: old_name.clone(),
    };
    let mut formula_restore = BTreeMap::new();
    for record in &rewrites {
        let predicted = rewrite_formula(&record.new_text, &record.new_sheet, &reverse_edit);
        if predicted.text != record.old_text {
            add_formula_override(
                &mut formula_restore,
                SheetCellRef {
                    sheet: record.old_sheet.clone(),
                    cell: record.old_cell,
                },
                record.kept,
                record.old_text.clone(),
            );
        }
    }
    let reverse_restore = if formula_restore.is_empty() {
        None
    } else {
        Some(Box::new(FormulaRestore {
            formulas: formula_restore,
        }))
    };
    let structure_cells: Vec<SheetCellRef> = rewrites
        .iter()
        .map(|record| SheetCellRef {
            sheet: record.new_sheet.clone(),
            cell: record.new_cell,
        })
        .collect();
    Ok(StructuralOutcome {
        reverse: vec![EditOp::RenameSheet {
            sheet: new_name,
            name: old_name,
            restore: reverse_restore,
        }],
        structure: StructureChange {
            rows_or_columns_moved: Vec::new(),
            sheets_changed: true,
            moves: Vec::new(),
            rewritten_ranges: Vec::new(),
        },
        rewrites,
        structure_cells,
        restored_formulas,
        restored_cells: BTreeSet::new(),
    })
}

fn apply_move_sheet(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    index: u32,
) -> Result<StructuralOutcome, EditError> {
    let old_index = spreadsheet
        .sheets
        .iter()
        .position(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    let sheet = spreadsheet.sheets.remove(old_index);
    let name = sheet.name.clone();
    spreadsheet.sheets.insert(index as usize, sheet);
    Ok(StructuralOutcome {
        reverse: vec![EditOp::MoveSheet {
            sheet: name,
            index: old_index as u32,
        }],
        structure: StructureChange {
            rows_or_columns_moved: Vec::new(),
            sheets_changed: true,
            moves: Vec::new(),
            rewritten_ranges: Vec::new(),
        },
        rewrites: Vec::new(),
        structure_cells: Vec::new(),
        restored_formulas: BTreeSet::new(),
        restored_cells: BTreeSet::new(),
    })
}

fn apply_delete_sheet(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    restore: Option<&FormulaRestore>,
) -> Result<StructuralOutcome, EditError> {
    let target_index = spreadsheet
        .sheets
        .iter()
        .position(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    let old_name = spreadsheet.sheets[target_index].name.clone();
    let sheet = spreadsheet.sheets.remove(target_index);
    let snapshot = SheetSnapshot {
        name: sheet.name.clone(),
        cells: sheet.cells.clone(),
        column_widths: sheet.column_widths.clone(),
        frozen: sheet.frozen,
        formats: sheet.formats.clone(),
        conditional_formats: sheet.conditional_formats.clone(),
        kept_values: sheet.kept_values.clone(),
        charts: sheet.charts.clone(),
        preserved: sheet.preserved.clone(),
    };
    let reference_edit = ReferenceEdit::DeleteSheet {
        name: old_name.clone(),
    };
    let mut rewrites = Vec::new();
    for sheet in &mut spreadsheet.sheets {
        let context = sheet.name.clone();
        for (cell, value) in sheet.cells.iter_mut() {
            if let CellValue::Formula(text) = value {
                let outcome = rewrite_formula(text, &context, &reference_edit);
                if outcome.changed {
                    let new_text = outcome.text.clone();
                    rewrites.push(RewriteRecord {
                        old_sheet: context.clone(),
                        old_cell: *cell,
                        new_sheet: context.clone(),
                        new_cell: *cell,
                        old_text: text.clone(),
                        new_text: new_text.clone(),
                        kept: false,
                        introduced_ref_error: outcome.introduced_ref_error,
                        range_extent_changed: outcome.range_extent_changed,
                        out_of_bounds: outcome.out_of_bounds,
                        noncanonical: outcome.noncanonical,
                    });
                    *text = new_text;
                }
            }
        }
        for (cell, text) in sheet.kept_values.iter_mut() {
            let outcome = rewrite_formula(text, &context, &reference_edit);
            if outcome.changed {
                let new_text = outcome.text.clone();
                rewrites.push(RewriteRecord {
                    old_sheet: context.clone(),
                    old_cell: *cell,
                    new_sheet: context.clone(),
                    new_cell: *cell,
                    old_text: text.clone(),
                    new_text: new_text.clone(),
                    kept: true,
                    introduced_ref_error: outcome.introduced_ref_error,
                    range_extent_changed: outcome.range_extent_changed,
                    out_of_bounds: outcome.out_of_bounds,
                    noncanonical: outcome.noncanonical,
                });
                *text = new_text;
            }
        }
    }
    let mut restored_formulas = BTreeSet::new();
    if let Some(restore) = restore {
        apply_formula_restore(spreadsheet, &restore.formulas)?;
        restored_formulas.extend(restored_formula_keys(&restore.formulas));
    }
    let structure_cells: Vec<SheetCellRef> = rewrites
        .iter()
        .map(|record| SheetCellRef {
            sheet: record.new_sheet.clone(),
            cell: record.new_cell,
        })
        .collect();
    let reverse = if restore.is_some() {
        vec![EditOp::AddSheet {
            name: old_name,
            index: None,
            restore: None,
        }]
    } else {
        let mut formulas: BTreeMap<SheetCellRef, FormulaOverride> = BTreeMap::new();
        for record in &rewrites {
            add_formula_override(
                &mut formulas,
                SheetCellRef {
                    sheet: record.old_sheet.clone(),
                    cell: record.old_cell,
                },
                record.kept,
                record.old_text.clone(),
            );
        }
        vec![EditOp::AddSheet {
            name: old_name,
            index: Some(target_index as u32),
            restore: Some(Box::new(SheetRestore {
                sheet: Some(snapshot),
                formulas,
            })),
        }]
    };
    Ok(StructuralOutcome {
        reverse,
        structure: StructureChange {
            rows_or_columns_moved: Vec::new(),
            sheets_changed: true,
            moves: Vec::new(),
            rewritten_ranges: Vec::new(),
        },
        rewrites,
        structure_cells,
        restored_formulas,
        restored_cells: BTreeSet::new(),
    })
}

/// Runs both checks synchronously for in-memory callers such as tests.
pub(crate) fn verify_structural_checks_sync(
    checks: &[StructuralCheck],
    allow_changed_results: bool,
) -> Result<(), EditError> {
    for check in checks {
        verify_formula_references(
            &check.before,
            &check.after,
            &check.movement,
            &check.restored_formulas,
        )
        .map_err(EditError)?;
        let old_engine = Engine::new(Arc::new(check.before.clone()), "UTC")
            .map_err(|error| EditError(format!("could not check results: {}", error.message())))?;
        let new_engine = Engine::new(Arc::new(check.after.clone()), "UTC")
            .map_err(|error| EditError(format!("could not check results: {}", error.message())))?;
        if let Err(failure) = check_structural_results(
            &old_engine,
            &new_engine,
            &check.before,
            &check.after,
            &check.movement,
            &check.rewrites,
            RestoredCheck {
                formulas: &check.restored_formulas,
                cells: &check.restored_cells,
            },
        ) && !allow_changed_results
        {
            return Err(EditError(failure.message));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spreadsheet::{CellValue, EditOp, Sheet};

    #[test]
    fn reference_check_refuses_a_misplaced_reference_and_names_the_cell() {
        let mut before = Spreadsheet::new(vec![Sheet::new("Sheet1")]);
        before.sheets[0]
            .cells
            .insert(CellRef::new(1, 1), CellValue::Number(1.0));
        before.sheets[0]
            .cells
            .insert(CellRef::new(2, 1), CellValue::Number(2.0));
        before.sheets[0]
            .cells
            .insert(CellRef::new(1, 2), CellValue::Formula("=A1".into()));
        let mut after = before.clone();
        after.sheets[0]
            .cells
            .insert(CellRef::new(1, 2), CellValue::Formula("=A2".into()));
        let movement = reference_move_for_op(&EditOp::AddSheet {
            name: "Other".into(),
            index: None,
            restore: None,
        });
        let error =
            verify_formula_references(&before, &after, &movement, &BTreeSet::new()).unwrap_err();
        assert!(error.contains("Sheet1!B1"), "{error}");
        assert!(error.contains("instead of"), "{error}");
    }

    #[test]
    fn result_check_refuses_unexplained_change_and_allows_dependency_change() {
        let mut before = Spreadsheet::new(vec![Sheet::new("Sheet1")]);
        before.sheets[0]
            .cells
            .insert(CellRef::new(1, 1), CellValue::Number(1.0));
        before.sheets[0]
            .cells
            .insert(CellRef::new(2, 1), CellValue::Number(2.0));
        before.sheets[0]
            .cells
            .insert(CellRef::new(1, 2), CellValue::Formula("=A1".into()));
        let mut after = before.clone();
        after.sheets[0]
            .cells
            .insert(CellRef::new(1, 1), CellValue::Number(5.0));
        let movement = ReferenceMove::RenameSheet {
            old_name: "Sheet1".into(),
            new_name: "Sheet1".into(),
        };
        let record = RewriteRecord {
            old_sheet: "Sheet1".into(),
            old_cell: CellRef::new(1, 2),
            new_sheet: "Sheet1".into(),
            new_cell: CellRef::new(1, 2),
            old_text: "=A1".into(),
            new_text: "=A1".into(),
            kept: false,
            introduced_ref_error: false,
            range_extent_changed: false,
            out_of_bounds: false,
            noncanonical: false,
        };
        let old_engine = Engine::new(Arc::new(before.clone()), "UTC").unwrap();
        let new_engine = Engine::new(Arc::new(after.clone()), "UTC").unwrap();
        check_structural_results(
            &old_engine,
            &new_engine,
            &before,
            &after,
            &movement,
            &[record],
            RestoredCheck {
                formulas: &BTreeSet::new(),
                cells: &BTreeSet::new(),
            },
        )
        .unwrap();
        before.sheets[0]
            .cells
            .insert(CellRef::new(1, 4), CellValue::Formula("=1+1".into()));
        let mut after = before.clone();
        after.sheets[0]
            .cells
            .insert(CellRef::new(1, 4), CellValue::Formula("=3".into()));
        let old_engine = Engine::new(Arc::new(before.clone()), "UTC").unwrap();
        let new_engine = Engine::new(Arc::new(after.clone()), "UTC").unwrap();
        let error = check_structural_results(
            &old_engine,
            &new_engine,
            &before,
            &after,
            &movement,
            &[],
            RestoredCheck {
                formulas: &BTreeSet::new(),
                cells: &BTreeSet::new(),
            },
        )
        .unwrap_err();
        assert!(error.message.contains("Sheet1!D1"), "{}", error.message);
    }
}
