//! Edit Batches: typed cell operations applied atomically with reversing batches.
//!
//! Every future operation lives in [`EditOp`] so the batch envelope never
//! changes. Validation, application, reversing and conflict tracking for an
//! operation belong next to its variant.
//!
//! Typed cell text in a batch is taken literally, including backslashes, tabs
//! and line breaks; escapes belong to the `.sheet` file only. A leading `'`
//! forces text, `=` starts a formula, `TRUE`/`FALSE` are booleans, and
//! numbers/dates follow the file's own digit-preserving rules. An empty string
//! `""` clears the cell (the cell is empty in the file); a single apostrophe
//! `'` sets an explicit empty text cell.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{self, Deserializer, Visitor};
use serde::ser::{SerializeSeq, Serializer};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::SpreadsheetRevision;

use super::is_false;
use super::sort::{
    SortColumn, SortPlan, SortRestore, apply_sort, plan_sort_sync, validate_sort_op,
};
use super::structure::{
    StructuralCheck, reference_move_for_op, validate_formats, validate_preserved,
    verify_structural_checks_sync,
};
use super::{
    CELL_TEXT_LIMIT, CellFormat, CellRange, CellRef, CellValue, ChangedRange, ColumnsRestore,
    CondFormatOp, ConditionalFormatRule, FormatRange, FormatRule, FormulaRestore, FrozenPanes,
    MAX_COLUMN_WIDTH, MAX_COLUMNS, MAX_ROWS, MAX_SHEET_CHARTS, MIN_COLUMN_WIDTH, PreservedLine,
    RowsRestore, Sheet, SheetChart, SheetRestore, Spreadsheet, SpreadsheetDate, StructureChange,
    apply_format_rule, apply_structural, format_number, is_structural, parse_column_letters,
    parse_number, validate_structural,
};

/// Maximum number of cells one Edit Batch may set or clear.
pub const MAX_EDIT_CELLS: usize = 10_000;
/// Maximum number of conditional formatting rules one Sheet may hold.
pub const MAX_CONDITIONAL_FORMAT_RULES: usize = 1_000;

/// Exact earlier formatting restored by a reversing Format operation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FormatsRestore {
    /// Earlier ordered format rules.
    pub formats: Vec<FormatRule>,
    /// Rules right after the edit, so later changes can be told apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_formats: Option<Vec<FormatRule>>,
    /// Earlier preserved lines and anchors when the operation moved them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) preserved: Option<Vec<PreservedLine>>,
}

/// One column width change in an Edit Batch; `width: None` restores the default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnWidth {
    /// 1-based column number.
    pub column: u32,
    /// New width in points, or `None` for the default width.
    pub width: Option<u32>,
}

/// Exact earlier column widths restored by a reversing SetColumnWidths operation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnWidthsRestore {
    /// Earlier widths, including `None` for columns that had the default width.
    pub widths: Vec<ColumnWidth>,
    /// Widths right after the edit, so later changes can be told apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_widths: Option<Vec<ColumnWidth>>,
}

/// Frozen panes right after a SetFrozen operation, so later changes can be told apart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenRestore {
    /// Frozen panes after the operation.
    pub after: FrozenPanes,
}

/// A cell address qualified by Sheet name, used in conflicts and touched records.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SheetCellRef {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
}

/// One typed cell value as written in JSON.
///
/// A string is taken literally using the typed-cell rules (no file escapes);
/// `""` clears the cell. JSON numbers, booleans and `null` keep their exact
/// number, boolean or clearing meaning.
#[derive(Clone, Debug, PartialEq)]
pub enum CellInput {
    /// Literal typed text (empty clears the cell, `'` forces text, `=` starts a formula).
    Typed(String),
    /// Exact JSON number.
    Number(f64),
    /// JSON boolean.
    Bool(bool),
    /// Clear the cell (JSON `null`).
    Null,
}

impl From<&str> for CellInput {
    fn from(value: &str) -> Self {
        Self::Typed(value.to_owned())
    }
}

impl From<String> for CellInput {
    fn from(value: String) -> Self {
        Self::Typed(value)
    }
}

impl From<f64> for CellInput {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<bool> for CellInput {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl CellInput {
    /// Resolves this input to a cell value, or `None` when the cell is cleared.
    #[must_use]
    pub fn resolve(&self) -> Option<CellValue> {
        match self {
            Self::Typed(raw) => parse_typed_cell(raw),
            Self::Number(number) => Some(CellValue::Number(*number)),
            Self::Bool(value) => Some(CellValue::Bool(*value)),
            Self::Null => None,
        }
    }

    /// Builds a typed input that restores `value` exactly.
    #[must_use]
    pub fn from_cell_value(value: &CellValue) -> Self {
        match value {
            CellValue::Text(text) => Self::Typed(format!("'{text}")),
            CellValue::Number(number) => Self::Number(*number),
            CellValue::Bool(value) => Self::Bool(*value),
            CellValue::Date(date) => Self::Typed(date.to_iso()),
            CellValue::Formula(formula) => Self::Typed(formula.clone()),
        }
    }

    fn validate(&self) -> Result<(), EditError> {
        match self {
            Self::Typed(raw) => {
                let text = raw.strip_prefix('\'').unwrap_or(raw);
                validate_cell_text(text)
            }
            Self::Number(number) => {
                if number.is_finite() {
                    Ok(())
                } else {
                    Err(EditError("cell number must be finite".to_owned()))
                }
            }
            Self::Bool(_) | Self::Null => Ok(()),
        }
    }

    fn is_empty_text(&self) -> bool {
        matches!(self, Self::Typed(raw) if raw.is_empty())
    }
}

impl Serialize for CellInput {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Typed(raw) => serializer.serialize_str(raw),
            Self::Number(number) => serializer.serialize_f64(*number),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Null => serializer.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for CellInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CellInputVisitor;

        impl<'de> Visitor<'de> for CellInputVisitor {
            type Value = CellInput;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string, number, boolean or null cell value")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Typed(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Typed(value))
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Number(value as f64))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Number(value as f64))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if value.is_finite() {
                    Ok(CellInput::Number(value))
                } else {
                    Err(E::custom("cell number must be finite"))
                }
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Null)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(CellInput::Null)
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                CellInput::deserialize(deserializer)
            }
        }

        deserializer.deserialize_any(CellInputVisitor)
    }
}

/// One cell to set, with typed input or an exact JSON number/boolean/null.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellAssignment {
    /// Cell address.
    pub cell: CellRef,
    /// Cell input: literal typed string, number, boolean, or null to clear.
    #[serde(alias = "contents", alias = "text", alias = "input")]
    pub value: CellInput,
    /// Kept formula restored by a reversing batch, if the cell had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// List of cell assignments; JSON accepts either an array of objects or an object keyed by cell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellAssignments(pub Vec<CellAssignment>);

impl CellAssignments {
    /// Returns the assignments.
    #[must_use]
    pub fn as_slice(&self) -> &[CellAssignment] {
        &self.0
    }
}

impl Serialize for CellAssignments {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for assignment in &self.0 {
            seq.serialize_element(assignment)?;
        }
        seq.end()
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CellAssignmentsRepr {
    List(Vec<CellAssignment>),
    Map(BTreeMap<CellRef, CellInput>),
}

impl<'de> Deserialize<'de> for CellAssignments {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let repr = CellAssignmentsRepr::deserialize(deserializer)?;
        let assignments = match repr {
            CellAssignmentsRepr::List(list) => list,
            CellAssignmentsRepr::Map(map) => map
                .into_iter()
                .map(|(cell, value)| CellAssignment {
                    cell,
                    value,
                    kept: None,
                })
                .collect(),
        };
        Ok(Self(assignments))
    }
}

/// One cell to clear, optionally restoring a kept formula for a reversing batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearCell {
    /// Cell address.
    pub cell: CellRef,
    /// Kept formula restored by a reversing batch, if the cell had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// List of cells to clear; JSON accepts strings or objects.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClearTargets(pub Vec<ClearCell>);

impl ClearTargets {
    /// Returns the targets.
    #[must_use]
    pub fn as_slice(&self) -> &[ClearCell] {
        &self.0
    }
}

impl Serialize for ClearTargets {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for target in &self.0 {
            seq.serialize_element(target)?;
        }
        seq.end()
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ClearTargetsRepr {
    Strings(Vec<CellRef>),
    Objects(Vec<ClearCell>),
}

impl<'de> Deserialize<'de> for ClearTargets {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let repr = ClearTargetsRepr::deserialize(deserializer)?;
        Ok(match repr {
            ClearTargetsRepr::Strings(cells) => Self(
                cells
                    .into_iter()
                    .map(|cell| ClearCell { cell, kept: None })
                    .collect(),
            ),
            ClearTargetsRepr::Objects(objects) => Self(objects),
        })
    }
}

/// One ordered operation in an Edit Batch.
///
/// New operations are added as variants here without changing the batch envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditOp {
    /// Set cells in one Sheet. Setting `""` or `null` clears a cell.
    SetCells {
        /// Sheet name.
        sheet: String,
        /// Cells and values to set.
        cells: CellAssignments,
    },
    /// Clear cells in one Sheet, removing their stored contents.
    ClearCells {
        /// Sheet name.
        sheet: String,
        /// Cells to clear.
        cells: ClearTargets,
    },
    /// Insert rows into one Sheet at 1-based `row`. References follow them.
    InsertRows {
        /// Sheet name.
        sheet: String,
        /// 1-based row where the new rows start.
        row: u32,
        /// Number of rows to insert.
        count: u32,
        /// Deleted state restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<RowsRestore>>,
    },
    /// Delete rows from one Sheet starting at 1-based `row`.
    DeleteRows {
        /// Sheet name.
        sheet: String,
        /// 1-based first row to delete.
        row: u32,
        /// Number of rows to delete.
        count: u32,
        /// Deleted state restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<RowsRestore>>,
    },
    /// Insert columns into one Sheet at 1-based `column`. References follow them.
    InsertColumns {
        /// Sheet name.
        sheet: String,
        /// 1-based column where the new columns start.
        column: u32,
        /// Number of columns to insert.
        count: u32,
        /// Deleted state restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<ColumnsRestore>>,
    },
    /// Delete columns from one Sheet starting at 1-based `column`.
    DeleteColumns {
        /// Sheet name.
        sheet: String,
        /// 1-based first column to delete.
        column: u32,
        /// Number of columns to delete.
        count: u32,
        /// Deleted state restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<ColumnsRestore>>,
    },
    /// Add an empty Sheet, optionally at 0-based `index` (defaults to the end).
    AddSheet {
        /// New Sheet name.
        name: String,
        /// 0-based insertion position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<u32>,
        /// Restored Sheet for the reversal of deleting a Sheet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<SheetRestore>>,
    },
    /// Rename a Sheet and rewrite references to it everywhere.
    RenameSheet {
        /// Existing Sheet name.
        sheet: String,
        /// New Sheet name.
        name: String,
        /// Exact formula texts restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<FormulaRestore>>,
    },
    /// Move a Sheet to 0-based position `index` in tab order.
    MoveSheet {
        /// Existing Sheet name.
        sheet: String,
        /// New 0-based position.
        index: u32,
    },
    /// Delete a Sheet; references to it elsewhere become `#REF!`.
    DeleteSheet {
        /// Existing Sheet name.
        sheet: String,
        /// Exact formula texts restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<FormulaRestore>>,
    },
    /// Format a cell range, whole rows, whole columns or a whole Sheet.
    Format {
        /// Sheet name.
        sheet: String,
        /// Cells/rows/columns the format applies to.
        range: FormatRange,
        /// Attributes to set; unset fields leave earlier values alone.
        format: CellFormat,
        /// Exact earlier rules restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<FormatsRestore>>,
    },
    /// Set or clear column widths without touching cell contents.
    SetColumnWidths {
        /// Sheet name.
        sheet: String,
        /// Column width changes.
        #[serde(deserialize_with = "deserialize_column_widths")]
        widths: Vec<ColumnWidth>,
        /// Exact earlier widths restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<ColumnWidthsRestore>>,
    },
    /// Replace the charts defined on one Sheet.
    SetCharts {
        /// Sheet name.
        sheet: String,
        /// Complete list of charts for the Sheet.
        charts: Vec<SheetChart>,
    },
    /// Set the frozen row and column counts of one Sheet.
    SetFrozen {
        /// Sheet name.
        sheet: String,
        /// Frozen panes.
        frozen: FrozenPanes,
        /// After state restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<FrozenRestore>>,
    },
    /// Replace the ordered conditional formatting rules of one Sheet.
    SetConditionalFormats {
        /// Sheet name.
        sheet: String,
        /// Complete ordered list of rules for the Sheet.
        rules: Vec<ConditionalFormatRule>,
    },
    /// Sort a range by one or more columns using calculated results.
    Sort {
        /// Sheet name.
        sheet: String,
        /// Cell range to sort.
        range: CellRange,
        /// Sort key columns in priority order.
        columns: Vec<SortColumn>,
        /// Leave the first row of the range in place as a heading row.
        #[serde(default, alias = "heading", alias = "has_header", alias = "header")]
        heading_row: bool,
        /// Exact earlier Sheet state restored by a reversing operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Box<SortRestore>>,
    },
    /// Paste a clipboard block at `at`, optionally tiling it across a selection.
    Paste {
        /// Target Sheet name.
        sheet: String,
        /// Top-left destination cell.
        at: CellRef,
        /// Snapshot of the copied or cut range.
        block: super::ClipboardBlock,
        /// Horizontal block repetitions (1 when not tiling).
        #[serde(default = "one_tile")]
        tiles_rows: u32,
        /// Vertical block repetitions (1 when not tiling).
        #[serde(default = "one_tile")]
        tiles_cols: u32,
    },
    /// Fill a range from an adjacent source range, continuing series and formulas.
    Fill {
        /// Sheet name.
        sheet: String,
        /// Source range holding the pattern or series.
        source: CellRange,
        /// Target range adjacent to the source.
        target: CellRange,
        /// 1-based rows hidden by a window filter whose cells must stay untouched.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skip_rows: Vec<u32>,
    },
    /// Restore cells and formatting from a captured snapshot (undo/redo of paste/fill).
    RestoreCells {
        /// Snapshot to restore.
        restore: Box<super::CellEditRestore>,
    },
}

fn one_tile() -> u32 {
    1
}

impl EditOp {
    /// Number of cells this operation touches.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        match self {
            Self::SetCells { cells, .. } => cells.0.len(),
            Self::ClearCells { cells, .. } => cells.0.len(),
            // Pasted, filled and restored cells have their own limits so a
            // large paste still fits one Edit Batch.
            Self::Paste { .. } | Self::Fill { .. } | Self::RestoreCells { .. } => 0,
            _ => 0,
        }
    }

    /// Validates this operation against `spreadsheet` without modifying anything.
    pub fn validate(&self, spreadsheet: &Spreadsheet) -> Result<(), EditError> {
        if is_structural(self) {
            return validate_structural(self, spreadsheet);
        }
        match self {
            Self::Paste {
                sheet,
                at,
                block,
                tiles_rows,
                tiles_cols,
            } => {
                return super::clipboard::validate_paste(
                    spreadsheet,
                    sheet,
                    *at,
                    block,
                    *tiles_rows,
                    *tiles_cols,
                );
            }
            Self::Fill {
                sheet,
                source,
                target,
                skip_rows,
            } => {
                for row in skip_rows {
                    if *row == 0 || *row > MAX_ROWS {
                        return Err(EditError(format!(
                            "fill skipped row {row} is outside spreadsheet limits"
                        )));
                    }
                }
                return super::fill::validate_fill(spreadsheet, sheet, *source, *target);
            }
            Self::RestoreCells { restore } => {
                return super::clipboard::validate_restore(spreadsheet, restore);
            }
            _ => {}
        }
        let sheet_name = match self {
            Self::SetCells { sheet, .. }
            | Self::ClearCells { sheet, .. }
            | Self::Format { sheet, .. }
            | Self::SetColumnWidths { sheet, .. }
            | Self::SetCharts { sheet, .. }
            | Self::SetFrozen { sheet, .. }
            | Self::SetConditionalFormats { sheet, .. }
            | Self::Sort { sheet, .. } => sheet,
            _ => unreachable!("structural handled above"),
        };
        validate_sheet_name(sheet_name)?;
        if !spreadsheet
            .sheets
            .iter()
            .any(|sheet| sheet.name == *sheet_name)
        {
            return Err(EditError(format!("sheet '{sheet_name}' not found")));
        }
        match self {
            Self::SetCells { cells, .. } => {
                for assignment in &cells.0 {
                    validate_cell_ref(assignment.cell)?;
                    assignment.value.validate()?;
                    if let Some(kept) = &assignment.kept {
                        validate_kept(kept)?;
                    }
                }
            }
            Self::ClearCells { cells, .. } => {
                for target in &cells.0 {
                    validate_cell_ref(target.cell)?;
                    if let Some(kept) = &target.kept {
                        validate_kept(kept)?;
                    }
                }
            }
            Self::Format { range, restore, .. } => {
                validate_format_range(range)?;
                if let Some(restore) = restore.as_deref() {
                    validate_formats(&restore.formats)?;
                    if let Some(after) = &restore.after_formats {
                        validate_formats(after)?;
                    }
                    if let Some(preserved) = &restore.preserved {
                        validate_preserved(preserved)?;
                    }
                }
            }
            Self::SetColumnWidths {
                widths, restore, ..
            } => {
                let restoring = restore.is_some();
                let list = restore
                    .as_deref()
                    .map_or(widths.as_slice(), |restore| restore.widths.as_slice());
                let after_list = restore
                    .as_deref()
                    .and_then(|restore| restore.after_widths.as_deref())
                    .unwrap_or(&[]);
                for change in list.iter().chain(after_list) {
                    if change.column == 0 || change.column > MAX_COLUMNS {
                        return Err(EditError(format!("column {} out of range", change.column)));
                    }
                    if let Some(width) = change.width {
                        let allowed = if restoring {
                            width <= MAX_COLUMN_WIDTH
                        } else {
                            (MIN_COLUMN_WIDTH..=MAX_COLUMN_WIDTH).contains(&width)
                        };
                        if !allowed {
                            return Err(EditError(format!(
                                "column width {width} must be between {MIN_COLUMN_WIDTH} and {MAX_COLUMN_WIDTH}"
                            )));
                        }
                    }
                }
            }
            Self::SetCharts { charts, .. } => {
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
            }
            Self::SetFrozen {
                frozen, restore, ..
            } => {
                if frozen.rows > MAX_ROWS || frozen.columns > MAX_COLUMNS {
                    return Err(EditError(
                        "frozen panes are outside spreadsheet limits".to_owned(),
                    ));
                }
                if let Some(restore) = restore
                    && (restore.after.rows > MAX_ROWS || restore.after.columns > MAX_COLUMNS)
                {
                    return Err(EditError(
                        "restored frozen panes are outside spreadsheet limits".to_owned(),
                    ));
                }
            }
            Self::SetConditionalFormats { rules, .. } => {
                validate_conditional_formats(rules)?;
            }
            Self::Sort {
                sheet,
                range,
                columns,
                heading_row,
                restore,
            } => {
                validate_sort_op(
                    spreadsheet,
                    sheet,
                    *range,
                    columns,
                    *heading_row,
                    restore.as_deref(),
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Validates and applies this operation in order against the current state,
    /// returning the operations that reverse just this operation.
    pub fn apply(&self, spreadsheet: &mut Spreadsheet) -> Result<Vec<EditOp>, EditError> {
        self.validate(spreadsheet)?;
        if is_structural(self) {
            let before = spreadsheet.clone();
            let mut working = spreadsheet.clone();
            let movement = reference_move_for_op(self);
            let outcome = apply_structural(self, &mut working)?;
            let check = StructuralCheck {
                movement,
                before,
                after: working.clone(),
                rewrites: outcome.rewrites,
                restored_formulas: outcome.restored_formulas,
                restored_cells: outcome.restored_cells,
                reuse_loaded_engine: false,
                is_final: true,
            };
            verify_structural_checks_sync(&[check], false)?;
            *spreadsheet = working;
            return Ok(outcome.reverse);
        }
        if let Self::Sort {
            sheet,
            range,
            columns,
            heading_row,
            restore,
        } = self
        {
            let plan = if restore.is_none() {
                Some(plan_sort_sync(spreadsheet, self)?)
            } else {
                None
            };
            return apply_sort(
                spreadsheet,
                sheet,
                *range,
                columns,
                *heading_row,
                restore.as_deref(),
                plan.as_ref(),
            );
        }
        self.apply_cells_only(spreadsheet)
    }

    fn apply_cells_only(&self, spreadsheet: &mut Spreadsheet) -> Result<Vec<EditOp>, EditError> {
        match self {
            Self::Paste {
                sheet,
                at,
                block,
                tiles_rows,
                tiles_cols,
            } => {
                return super::clipboard::apply_paste(
                    spreadsheet,
                    sheet,
                    *at,
                    block,
                    *tiles_rows,
                    *tiles_cols,
                );
            }
            Self::Fill {
                sheet,
                source,
                target,
                skip_rows,
            } => {
                return super::fill::apply_fill_with_skipped_rows(
                    spreadsheet,
                    sheet,
                    *source,
                    *target,
                    skip_rows,
                );
            }
            Self::RestoreCells { restore } => {
                return super::clipboard::apply_restore(spreadsheet, restore);
            }
            _ => {}
        }
        let sheet_name = match self {
            Self::SetCells { sheet, .. }
            | Self::ClearCells { sheet, .. }
            | Self::Format { sheet, .. }
            | Self::SetColumnWidths { sheet, .. }
            | Self::SetFrozen { sheet, .. }
            | Self::SetConditionalFormats { sheet, .. }
            | Self::SetCharts { sheet, .. } => sheet.clone(),
            _ => return Err(EditError("not a cell operation".to_owned())),
        };
        let sheet_index = spreadsheet
            .sheets
            .iter()
            .position(|sheet| sheet.name == sheet_name)
            .expect("validated sheet");
        if let Self::Format {
            range,
            format,
            restore,
            ..
        } = self
        {
            let sheet = &mut spreadsheet.sheets[sheet_index];
            let before_formats = sheet.formats.clone();
            let before_preserved = sheet.preserved.clone();
            let result_formats = if let Some(restore) = restore.as_deref() {
                if let Some(preserved) = &restore.preserved {
                    sheet.preserved = preserved.clone();
                }
                if let Some(after) = &restore.after_formats {
                    super::restored_formats(&restore.formats, after, &before_formats)
                } else {
                    restore.formats.clone()
                }
            } else {
                apply_format_rule(&before_formats, range, format)
            };
            sheet.formats = result_formats.clone();
            return Ok(vec![EditOp::Format {
                sheet: sheet_name,
                range: range.clone(),
                format: format.clone(),
                restore: Some(Box::new(FormatsRestore {
                    formats: before_formats,
                    after_formats: Some(result_formats),
                    preserved: Some(before_preserved),
                })),
            }]);
        }
        if let Self::SetColumnWidths {
            widths, restore, ..
        } = self
        {
            let sheet = &mut spreadsheet.sheets[sheet_index];
            let changes = restore
                .as_deref()
                .map_or(widths.as_slice(), |restore| restore.widths.as_slice());
            let after_map: BTreeMap<u32, Option<u32>> = restore
                .as_deref()
                .and_then(|restore| restore.after_widths.as_ref())
                .map(|list| {
                    list.iter()
                        .map(|change| (change.column, change.width))
                        .collect()
                })
                .unwrap_or_default();
            let restoring = restore.is_some();
            let mut before_list: Vec<ColumnWidth> = Vec::new();
            let mut after_list: Vec<ColumnWidth> = Vec::new();
            for change in changes {
                let current = sheet.column_widths.get(&change.column).copied();
                before_list.push(ColumnWidth {
                    column: change.column,
                    width: current,
                });
                let result = if restoring {
                    if let Some(after) = after_map.get(&change.column) {
                        if current != *after {
                            current
                        } else {
                            change.width
                        }
                    } else {
                        change.width
                    }
                } else {
                    change.width
                };
                after_list.push(ColumnWidth {
                    column: change.column,
                    width: result,
                });
                match result {
                    Some(width) => {
                        sheet.column_widths.insert(change.column, width);
                    }
                    None => {
                        sheet.column_widths.remove(&change.column);
                    }
                }
            }
            return Ok(vec![EditOp::SetColumnWidths {
                sheet: sheet_name,
                widths: Vec::new(),
                restore: Some(Box::new(ColumnWidthsRestore {
                    widths: before_list,
                    after_widths: Some(after_list),
                })),
            }]);
        }
        if let Self::SetConditionalFormats { rules, .. } = self {
            let sheet = &mut spreadsheet.sheets[sheet_index];
            let before = std::mem::replace(&mut sheet.conditional_formats, rules.clone());
            return Ok(vec![EditOp::SetConditionalFormats {
                sheet: sheet_name,
                rules: before,
            }]);
        }
        if let Self::SetCharts { charts, .. } = self {
            let sheet = &mut spreadsheet.sheets[sheet_index];
            let before = std::mem::replace(&mut sheet.charts, charts.clone());
            return Ok(vec![EditOp::SetCharts {
                sheet: sheet_name,
                charts: before,
            }]);
        }
        if let Self::SetFrozen {
            frozen, restore, ..
        } = self
        {
            let sheet = &mut spreadsheet.sheets[sheet_index];
            let before = sheet.frozen;
            let result = if let Some(restore) = restore.as_deref() {
                if before == restore.after {
                    *frozen
                } else {
                    before
                }
            } else {
                *frozen
            };
            sheet.frozen = result;
            return Ok(vec![EditOp::SetFrozen {
                sheet: sheet_name,
                frozen: before,
                restore: Some(Box::new(FrozenRestore { after: result })),
            }]);
        }
        let mut resolved: Vec<(CellRef, Option<CellValue>, Option<String>)> = Vec::new();
        match self {
            Self::SetCells { cells, .. } => {
                for assignment in &cells.0 {
                    let value = if assignment.value.is_empty_text() {
                        None
                    } else {
                        assignment.value.resolve()
                    };
                    resolved.push((assignment.cell, value, assignment.kept.clone()));
                }
            }
            Self::ClearCells { cells, .. } => {
                for target in &cells.0 {
                    resolved.push((target.cell, None, target.kept.clone()));
                }
            }
            _ => unreachable!(),
        }
        let sheet = &mut spreadsheet.sheets[sheet_index];
        let mut before: BTreeMap<CellRef, Before> = BTreeMap::new();
        for (cell, value, kept) in resolved {
            before.entry(cell).or_insert_with(|| Before {
                value: sheet.cells.get(&cell).cloned(),
                kept: sheet.kept_values.get(&cell).cloned(),
            });
            apply_cell(sheet, cell, value, kept);
        }
        Ok(reverse_for_sheet(&sheet.name, before))
    }

    /// Cells counted against the clipboard batch limit for this operation.
    #[must_use]
    pub fn clipboard_cell_count(&self) -> usize {
        match self {
            Self::Paste {
                block,
                tiles_rows,
                tiles_cols,
                ..
            } => block
                .cell_count()
                .saturating_mul(*tiles_rows as usize)
                .saturating_mul(*tiles_cols as usize),
            Self::Fill { target, .. } => {
                let rows = (target.end.row - target.start.row + 1) as usize;
                let cols = (target.end.column - target.start.column + 1) as usize;
                rows.saturating_mul(cols)
            }
            // Undo snapshots can cover the old and new sides of a move; they are
            // bounded by the edit body limit rather than the clipboard cell limit.
            Self::RestoreCells { .. } => 0,
            _ => 0,
        }
    }

    /// Cells this operation touches (deduplicated within the operation).
    #[must_use]
    pub fn touched_cells(&self) -> Vec<SheetCellRef> {
        match self {
            Self::Paste {
                sheet,
                at,
                block,
                tiles_rows,
                tiles_cols,
            } => {
                let mut out = Vec::new();
                let tiles = [(tiles_rows, tiles_cols)];
                for (tr, tc) in tiles {
                    for tile_row in 0..*tr {
                        for tile_col in 0..*tc {
                            if block.cells.is_empty() {
                                out.push(SheetCellRef {
                                    sheet: sheet.clone(),
                                    cell: *at,
                                });
                            }
                            for cell in &block.cells {
                                out.push(SheetCellRef {
                                    sheet: sheet.clone(),
                                    cell: CellRef::new(
                                        at.row + tile_row * block.rows + cell.row,
                                        at.column + tile_col * block.columns + cell.column,
                                    ),
                                });
                            }
                        }
                    }
                }
                if let Some(source) = &block.source
                    && source.cut
                {
                    for cell in &block.cells {
                        out.push(SheetCellRef {
                            sheet: source.sheet.clone(),
                            cell: CellRef::new(
                                source.range.start.row + cell.row,
                                source.range.start.column + cell.column,
                            ),
                        });
                    }
                }
                out.sort();
                out.dedup();
                return out;
            }
            Self::Fill {
                sheet,
                target,
                skip_rows,
                ..
            } => {
                let mut out = Vec::new();
                for row in target.start.row..=target.end.row {
                    if skip_rows.contains(&row) {
                        continue;
                    }
                    for col in target.start.column..=target.end.column {
                        out.push(SheetCellRef {
                            sheet: sheet.clone(),
                            cell: CellRef::new(row, col),
                        });
                    }
                }
                return out;
            }
            Self::RestoreCells { restore } => {
                let mut out = Vec::new();
                for entry in &restore.sheets {
                    for cell in &entry.cells {
                        out.push(SheetCellRef {
                            sheet: entry.sheet.clone(),
                            cell: cell.cell,
                        });
                    }
                }
                out.sort();
                out.dedup();
                return out;
            }
            _ => {}
        }
        let sheet = match self {
            Self::SetCells { sheet, .. } | Self::ClearCells { sheet, .. } => sheet.clone(),
            _ => return Vec::new(),
        };
        let mut cells = match self {
            Self::SetCells { cells, .. } => cells
                .0
                .iter()
                .map(|assignment| assignment.cell)
                .collect::<Vec<_>>(),
            Self::ClearCells { cells, .. } => {
                cells.0.iter().map(|target| target.cell).collect::<Vec<_>>()
            }
            _ => return Vec::new(),
        };
        cells.sort();
        cells.dedup();
        cells
            .into_iter()
            .map(|cell| SheetCellRef {
                sheet: sheet.clone(),
                cell,
            })
            .collect()
    }
}

fn reverse_for_sheet(sheet_name: &str, before: BTreeMap<CellRef, Before>) -> Vec<EditOp> {
    let mut assignments = Vec::new();
    let mut clears = Vec::new();
    for (cell, previous) in before {
        match previous.value {
            Some(value) => assignments.push(CellAssignment {
                cell,
                value: CellInput::from_cell_value(&value),
                kept: previous.kept,
            }),
            None => clears.push(ClearCell {
                cell,
                kept: previous.kept,
            }),
        }
    }
    let mut ops = Vec::new();
    if !assignments.is_empty() {
        ops.push(EditOp::SetCells {
            sheet: sheet_name.to_owned(),
            cells: CellAssignments(assignments),
        });
    }
    if !clears.is_empty() {
        ops.push(EditOp::ClearCells {
            sheet: sheet_name.to_owned(),
            cells: ClearTargets(clears),
        });
    }
    ops
}

/// A request to change one Spreadsheet; applies completely or not at all.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditBatch {
    /// Revision the writer last saw.
    pub base_rev: SpreadsheetRevision,
    /// Ordered operations.
    #[serde(alias = "operations")]
    pub ops: Vec<EditOp>,
    /// Accept result-check (b) changes without refusing; reference check (a) still runs.
    #[serde(
        default,
        alias = "accept_changed_results",
        skip_serializing_if = "is_false"
    )]
    pub allow_changed_results: bool,
    /// Random origin token of the editing window that sent this batch.
    ///
    /// Conflict checks skip only earlier cell revisions the server recorded
    /// under this same origin. Without one, every later revision is checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl EditBatch {
    /// True when the batch contains any operation this indexer does not know how
    /// to apply incrementally; such edits trigger a full background re-index.
    #[must_use]
    pub fn requires_full_reindex(&self) -> bool {
        self.ops.iter().any(|op| {
            !matches!(
                op,
                EditOp::SetCells { .. }
                    | EditOp::ClearCells { .. }
                    | EditOp::Format { .. }
                    | EditOp::SetColumnWidths { .. }
                    | EditOp::SetCharts { .. }
                    | EditOp::SetFrozen { .. }
                    | EditOp::SetConditionalFormats { .. }
            )
        })
    }

    /// Unique cells this batch touches, sorted by Sheet name and cell address.
    #[must_use]
    pub fn touched_cells(&self) -> Vec<SheetCellRef> {
        let mut cells = BTreeSet::new();
        for op in &self.ops {
            for cell in op.touched_cells() {
                cells.insert(cell);
            }
        }
        cells.into_iter().collect()
    }
}

/// Result of applying operations in memory.
#[derive(Clone, Debug, PartialEq)]
pub struct AppliedEdit {
    /// Operations that restore the previous cell contents when applied next.
    pub reverse_ops: Vec<EditOp>,
    /// Cells the batch touched, sorted by Sheet name and cell address.
    pub touched: Vec<SheetCellRef>,
    /// Structural changes made by the batch, when any.
    pub structure: Option<StructureChange>,
    /// Cells whose formula text changed during structural rewrites.
    pub(crate) structure_cells: Vec<SheetCellRef>,
    /// Checks owed for structural operations (run outside the vault lock on the server).
    pub(crate) structural_checks: Vec<StructuralCheck>,
    /// True when the batch only changed formatting, widths or frozen panes.
    pub(crate) style_only: bool,
    /// Ranges whose number format may have changed, needing displayed-value updates.
    pub(crate) number_format_ranges: Vec<ChangedRange>,
}

impl AppliedEdit {
    /// Builds the reversing batch to send back to the server.
    #[must_use]
    pub fn reverse_batch(&self, new_rev: SpreadsheetRevision) -> EditBatch {
        EditBatch {
            base_rev: new_rev,
            ops: self.reverse_ops.clone(),
            allow_changed_results: true,
            origin: None,
        }
    }
}

/// A batch failed validation or could not be applied. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct EditError(pub String);

#[derive(Clone, Debug)]
struct Before {
    value: Option<CellValue>,
    kept: Option<String>,
}

impl Spreadsheet {
    /// Validates and applies an Edit Batch's operations in memory, atomically.
    ///
    /// Operations are validated and applied in order against the state so far;
    /// a failure leaves the Spreadsheet untouched.
    pub fn apply_edit(&mut self, ops: &[EditOp]) -> Result<AppliedEdit, EditError> {
        self.apply_edit_with_policy(ops, false)
    }

    /// Applies a whole Edit Batch in memory, honoring its result-check opt-in.
    pub fn apply_batch(&mut self, batch: &EditBatch) -> Result<AppliedEdit, EditError> {
        self.apply_edit_with_policy(&batch.ops, batch.allow_changed_results)
    }

    fn apply_edit_with_policy(
        &mut self,
        ops: &[EditOp],
        allow_changed_results: bool,
    ) -> Result<AppliedEdit, EditError> {
        validate_batch(ops)?;
        let mut working = self.clone();
        let mut planner = |spreadsheet: &Spreadsheet, op: &EditOp| plan_sort_sync(spreadsheet, op);
        let applied = working.apply_edit_in_place_with(ops, &mut planner)?;
        verify_structural_checks_sync(&applied.structural_checks, allow_changed_results)?;
        *self = working;
        Ok(applied)
    }

    /// Applies an Edit Batch in place; callers must discard the Spreadsheet on error.
    pub(crate) fn apply_edit_in_place(&mut self, ops: &[EditOp]) -> Result<AppliedEdit, EditError> {
        let mut planner = |spreadsheet: &Spreadsheet, op: &EditOp| plan_sort_sync(spreadsheet, op);
        self.apply_edit_in_place_with(ops, &mut planner)
    }

    /// Applies an Edit Batch in place, planning sorts through `planner` so
    /// server callers can run the calculation with its time limit.
    pub(crate) fn apply_edit_in_place_with(
        &mut self,
        ops: &[EditOp],
        planner: &mut dyn FnMut(&Spreadsheet, &EditOp) -> Result<SortPlan, EditError>,
    ) -> Result<AppliedEdit, EditError> {
        validate_batch(ops)?;
        let mut touched = BTreeSet::new();
        let mut reversals: Vec<Vec<EditOp>> = Vec::with_capacity(ops.len());
        let mut structure: Option<StructureChange> = None;
        let mut structure_cells = Vec::new();
        let mut structural_checks = Vec::new();
        let mut number_format_ranges = Vec::new();
        for (op_index, op) in ops.iter().enumerate() {
            if let EditOp::Format {
                sheet,
                range,
                format,
                restore,
            } = op
            {
                let range = if restore.is_some() {
                    Some(super::whole_sheet_target())
                } else if format.number_format.is_some() {
                    Some(range.clone())
                } else {
                    None
                };
                if let Some(range) = range {
                    let rect = format_range_cell_range(&range);
                    number_format_ranges.push(ChangedRange {
                        sheet: sheet.clone(),
                        range: rect,
                    });
                }
            }
            op.validate(self)?;
            let mut touched_here = op.touched_cells();
            if let EditOp::Sort {
                sheet,
                range,
                columns,
                heading_row,
                restore,
            } = op
            {
                let before_cells = sort_cells_in_range(self, sheet, *range);
                let plan = if restore.is_none() {
                    Some(planner(self, op)?)
                } else {
                    None
                };
                let reverse = apply_sort(
                    self,
                    sheet,
                    *range,
                    columns,
                    *heading_row,
                    restore.as_deref(),
                    plan.as_ref(),
                )?;
                let after_cells = sort_cells_in_range(self, sheet, *range);
                touched_here.extend(before_cells);
                touched_here.extend(after_cells);
                touched_here.sort();
                touched_here.dedup();
                reversals.push(reverse);
            } else if is_structural(op) {
                let before = self.clone();
                let movement = reference_move_for_op(op);
                let outcome = apply_structural(op, self)?;
                let check = StructuralCheck {
                    movement,
                    before,
                    after: self.clone(),
                    rewrites: outcome.rewrites,
                    restored_formulas: outcome.restored_formulas,
                    restored_cells: outcome.restored_cells,
                    reuse_loaded_engine: op_index == 0,
                    is_final: op_index == ops.len() - 1,
                };
                structural_checks.push(check);
                if let Some(current) = &mut structure {
                    match op {
                        EditOp::RenameSheet { sheet, name, .. } => {
                            let new_name = name.trim();
                            for moved in &mut current.rows_or_columns_moved {
                                if moved == sheet {
                                    *moved = new_name.to_owned();
                                }
                            }
                        }
                        EditOp::DeleteSheet { sheet, .. } => {
                            current.rows_or_columns_moved.retain(|name| name != sheet);
                        }
                        _ => {}
                    }
                    current.merge(&outcome.structure);
                } else {
                    structure = Some(outcome.structure.clone());
                }
                structure_cells.extend(outcome.structure_cells);
                reversals.push(outcome.reverse);
            } else {
                let reverse = op.apply_cells_only(self)?;
                reversals.push(reverse);
            }
            touched.extend(touched_here);
        }
        if let Some(structure) = structure.as_mut() {
            structure.rewritten_ranges = super::compact_changed_ranges(&structure_cells);
        }
        let reverse_ops = reversals.into_iter().rev().flatten().collect();
        Ok(AppliedEdit {
            reverse_ops,
            touched: touched.into_iter().collect(),
            structure,
            structure_cells,
            structural_checks,
            style_only: ops.iter().all(|op| {
                matches!(
                    op,
                    EditOp::Format { .. }
                        | EditOp::SetColumnWidths { .. }
                        | EditOp::SetCharts { .. }
                        | EditOp::SetFrozen { .. }
                        | EditOp::SetConditionalFormats { .. }
                )
            }),
            number_format_ranges,
        })
    }
}

fn sort_cells_in_range(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    range: CellRange,
) -> Vec<SheetCellRef> {
    let Some(sheet) = spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.name == sheet_name)
    else {
        return Vec::new();
    };
    let mut cells: Vec<CellRef> = sheet
        .cells
        .keys()
        .chain(sheet.kept_values.keys())
        .copied()
        .filter(|cell| range.contains(*cell))
        .collect();
    cells.sort();
    cells.dedup();
    cells
        .into_iter()
        .map(|cell| SheetCellRef {
            sheet: sheet_name.to_owned(),
            cell,
        })
        .collect()
}

fn deserialize_column_widths<'de, D>(deserializer: D) -> Result<Vec<ColumnWidth>, D::Error>
where
    D: Deserializer<'de>,
{
    struct WidthsVisitor;
    impl<'de> Visitor<'de> for WidthsVisitor {
        type Value = Vec<ColumnWidth>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(
                "a map of column letters to widths such as {\"B\": 90, \"D\": null}, or a list of {\"column\": 2, \"width\": 90} objects",
            )
        }
        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                let column = parse_column_letters(&key).ok_or_else(|| {
                    de::Error::custom(format!(
                        "invalid column '{key}': use column letters such as A, B or AA"
                    ))
                })?;
                if column == 0 || column > MAX_COLUMNS {
                    return Err(de::Error::custom(format!(
                        "invalid column '{key}': column must be between A and XFD"
                    )));
                }
                let width = map.next_value::<Option<u32>>()?;
                out.push(ColumnWidth { column, width });
            }
            Ok(out)
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(item) = seq.next_element::<ColumnWidth>()? {
                out.push(item);
            }
            Ok(out)
        }
    }
    deserializer.deserialize_any(WidthsVisitor)
}

fn validate_format_range(range: &FormatRange) -> Result<(), EditError> {
    match range {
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
    Ok(())
}

pub(crate) fn validate_conditional_formats(
    rules: &[ConditionalFormatRule],
) -> Result<(), EditError> {
    if rules.len() > MAX_CONDITIONAL_FORMAT_RULES {
        return Err(EditError(format!(
            "a Sheet can have at most {MAX_CONDITIONAL_FORMAT_RULES} conditional formatting rules"
        )));
    }
    for rule in rules {
        validate_format_range(&FormatRange::Cells(rule.range))?;
        let numbers_ok = match &rule.op {
            CondFormatOp::Gt(value)
            | CondFormatOp::Lt(value)
            | CondFormatOp::Gte(value)
            | CondFormatOp::Lte(value) => value.is_finite(),
            CondFormatOp::Between { min, max } => min.is_finite() && max.is_finite() && min <= max,
            CondFormatOp::Eq(text) | CondFormatOp::NotEq(text) | CondFormatOp::Contains(text) => {
                !text.contains('\0') && text.chars().count() <= CELL_TEXT_LIMIT
            }
            CondFormatOp::NotEmpty => true,
        };
        if !numbers_ok {
            return Err(EditError(
                "conditional formatting rule has an invalid value".to_owned(),
            ));
        }
    }
    Ok(())
}

fn format_range_cell_range(range: &FormatRange) -> super::CellRange {
    match range {
        FormatRange::Cells(range) => *range,
        FormatRange::Columns { from, to } => super::CellRange {
            start: CellRef::new(1, *from),
            end: CellRef::new(MAX_ROWS, *to),
        },
        FormatRange::Rows { from, to } => super::CellRange {
            start: CellRef::new(*from, 1),
            end: CellRef::new(*to, MAX_COLUMNS),
        },
    }
}

fn validate_batch(ops: &[EditOp]) -> Result<(), EditError> {
    if ops.is_empty() {
        return Err(EditError("edit batch has no operations".to_owned()));
    }
    let total_cells: usize = ops.iter().map(EditOp::cell_count).sum();
    if total_cells > MAX_EDIT_CELLS {
        return Err(EditError(format!(
            "edit batch has {total_cells} cells; maximum is {MAX_EDIT_CELLS}"
        )));
    }
    let clipboard_cells: usize = ops.iter().map(EditOp::clipboard_cell_count).sum();
    if clipboard_cells > super::MAX_CLIPBOARD_CELLS {
        return Err(EditError(format!(
            "edit batch has {clipboard_cells} pasted, filled or restored cells; maximum is {}",
            super::MAX_CLIPBOARD_CELLS
        )));
    }
    Ok(())
}

fn apply_cell(sheet: &mut Sheet, cell: CellRef, value: Option<CellValue>, kept: Option<String>) {
    match value {
        Some(value) => {
            sheet.cells.insert(cell, value);
        }
        None => {
            sheet.cells.remove(&cell);
        }
    }
    sheet.kept_values.remove(&cell);
    if let Some(formula) = kept {
        sheet.kept_values.insert(cell, formula);
    }
}

/// Parses literal typed cell text. `None` means the empty cell (`""`).
#[must_use]
pub fn parse_typed_cell(raw: &str) -> Option<CellValue> {
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        return Some(CellValue::Text(rest.to_owned()));
    }
    if raw.starts_with('=') {
        return Some(CellValue::Formula(raw.to_owned()));
    }
    if raw == "TRUE" {
        return Some(CellValue::Bool(true));
    }
    if raw == "FALSE" {
        return Some(CellValue::Bool(false));
    }
    if let Some(number) = parse_number(raw) {
        return Some(CellValue::Number(number));
    }
    if let Some(number) = super::parse_percent_number(raw) {
        return Some(CellValue::Number(number));
    }
    if let Some(date) = SpreadsheetDate::parse(raw) {
        return Some(CellValue::Date(date));
    }
    Some(CellValue::Text(raw.to_owned()))
}

/// Returns the shortest text that parses back to `value` through [`parse_typed_cell`].
#[must_use]
pub fn typed_cell_text(value: &CellValue) -> String {
    match value {
        CellValue::Text(text) => {
            if parse_typed_cell(text) == Some(value.clone()) {
                text.clone()
            } else {
                format!("'{text}")
            }
        }
        CellValue::Number(number) => {
            let candidate = format_number(*number);
            match parse_typed_cell(&candidate) {
                Some(CellValue::Number(parsed)) if parsed == *number => candidate,
                _ => format!("{number}"),
            }
        }
        CellValue::Bool(true) => "TRUE".to_owned(),
        CellValue::Bool(false) => "FALSE".to_owned(),
        CellValue::Date(date) => date.to_iso(),
        CellValue::Formula(formula) => formula.clone(),
    }
}

/// Encodes a value as literal typed text that reads back as the same value.
#[must_use]
pub fn encode_typed_cell(value: &CellValue) -> String {
    typed_cell_text(value)
}

pub(super) fn validate_sheet_name(name: &str) -> Result<(), EditError> {
    if name.trim().is_empty() {
        return Err(EditError("sheet name cannot be empty".to_owned()));
    }
    if name.chars().any(char::is_control) {
        return Err(EditError(
            "sheet name cannot contain control characters".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_range(range: CellRange) -> Result<(), EditError> {
    validate_cell_ref(range.start)?;
    validate_cell_ref(range.end)?;
    if range.start.row > range.end.row || range.start.column > range.end.column {
        return Err(EditError(
            "range start must be before or equal to range end".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_cell_ref(cell: CellRef) -> Result<(), EditError> {
    if cell.row == 0 || cell.row > MAX_ROWS || cell.column == 0 || cell.column > MAX_COLUMNS {
        return Err(EditError(format!(
            "cell address out of range: {}",
            cell.to_a1()
        )));
    }
    Ok(())
}

pub(super) fn validate_cell_text(text: &str) -> Result<(), EditError> {
    if text.contains('\0') {
        return Err(EditError("cell text cannot contain null bytes".to_owned()));
    }
    if text.chars().count() > CELL_TEXT_LIMIT {
        return Err(EditError(format!(
            "cell text exceeds maximum of {CELL_TEXT_LIMIT} characters"
        )));
    }
    Ok(())
}

pub(super) fn validate_kept(kept: &str) -> Result<(), EditError> {
    validate_cell_text(kept)?;
    if !kept.starts_with('=') {
        return Err(EditError("kept formula must start with '='".to_owned()));
    }
    Ok(())
}
