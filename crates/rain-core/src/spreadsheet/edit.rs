//! Edit Batches: typed cell operations applied atomically with reversing batches.
//!
//! Every future operation lives in [`EditOp`] so the batch envelope never
//! changes. Validation, application, reversing and conflict tracking for an
//! operation belong next to its variant.

use std::collections::{BTreeMap, BTreeSet};

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::SpreadsheetRevision;

use super::{CELL_TEXT_LIMIT, CellRef, CellValue, MAX_COLUMNS, MAX_ROWS, Sheet, Spreadsheet};

/// Maximum number of cells one Edit Batch may set or clear.
pub const MAX_EDIT_CELLS: usize = 10_000;

/// A cell address qualified by Sheet name, used in conflicts and touched records.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SheetCellRef {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
}

/// One cell to set, with typed input interpreted using the file format's rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellAssignment {
    /// Cell address.
    pub cell: CellRef,
    /// Typed cell text as it would appear in the file format (for example `=SUM(A1:A2)`, `02139`, `'text`).
    #[serde(alias = "contents", alias = "text", alias = "input")]
    pub value: String,
    /// Kept formula restored by a reversing batch, if the cell had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// List of cell assignments; JSON accepts either an array of objects or an object keyed by cell.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CellAssignments(pub Vec<CellAssignment>);

impl CellAssignments {
    /// Returns the assignments.
    #[must_use]
    pub fn as_slice(&self) -> &[CellAssignment] {
        &self.0
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CellAssignmentsRepr {
    List(Vec<CellAssignment>),
    Map(BTreeMap<CellRef, serde_json::Value>),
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
                .map(|(cell, raw)| {
                    let value = match raw {
                        serde_json::Value::String(text) => text,
                        serde_json::Value::Bool(flag) => {
                            if flag {
                                "TRUE".to_owned()
                            } else {
                                "FALSE".to_owned()
                            }
                        }
                        serde_json::Value::Number(number) => number.to_string(),
                        serde_json::Value::Null => String::new(),
                        _ => return Err(de::Error::custom("cell value must be text")),
                    };
                    Ok(CellAssignment {
                        cell,
                        value,
                        kept: None,
                    })
                })
                .collect::<Result<Vec<_>, D::Error>>()?,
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
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ClearTargets(pub Vec<ClearCell>);

impl ClearTargets {
    /// Returns the targets.
    #[must_use]
    pub fn as_slice(&self) -> &[ClearCell] {
        &self.0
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
    /// Set cells in one Sheet.
    SetCells {
        /// Sheet name.
        sheet: String,
        /// Cells and typed values to set.
        cells: CellAssignments,
    },
    /// Clear cells in one Sheet, removing their stored contents.
    ClearCells {
        /// Sheet name.
        sheet: String,
        /// Cells to clear.
        cells: ClearTargets,
    },
}

impl EditOp {
    /// Number of cells this operation touches.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        match self {
            Self::SetCells { cells, .. } => cells.0.len(),
            Self::ClearCells { cells, .. } => cells.0.len(),
        }
    }

    /// Validates this operation against `spreadsheet` without modifying anything.
    pub fn validate(&self, spreadsheet: &Spreadsheet) -> Result<(), EditError> {
        let sheet_name = match self {
            Self::SetCells { sheet, .. } | Self::ClearCells { sheet, .. } => sheet,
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
                    validate_cell_text(&assignment.value)?;
                    if let Some(kept) = &assignment.kept {
                        validate_kept(kept)?;
                    }
                    parse_typed_cell(&assignment.value).map_err(|error| {
                        EditError(format!(
                            "invalid value for {}!{}: {error}",
                            sheet_name,
                            assignment.cell.to_a1()
                        ))
                    })?;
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
        }
        Ok(())
    }

    /// Cells this operation touches (deduplicated within the operation).
    #[must_use]
    pub fn touched_cells(&self) -> Vec<SheetCellRef> {
        let sheet = match self {
            Self::SetCells { sheet, .. } | Self::ClearCells { sheet, .. } => sheet.clone(),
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

/// A request to change one Spreadsheet; applies completely or not at all.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditBatch {
    /// Revision the writer last saw.
    pub base_rev: SpreadsheetRevision,
    /// Ordered operations.
    #[serde(alias = "operations")]
    pub ops: Vec<EditOp>,
}

impl EditBatch {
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
    /// Cells the batch touched, sorted by Sheet order and cell address.
    pub touched: Vec<SheetCellRef>,
}

impl AppliedEdit {
    /// Builds the reversing batch to send back to the server.
    #[must_use]
    pub fn reverse_batch(&self, new_rev: SpreadsheetRevision) -> EditBatch {
        EditBatch {
            base_rev: new_rev,
            ops: self.reverse_ops.clone(),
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

type ResolvedCell = (CellRef, Option<CellValue>, Option<String>);

impl Spreadsheet {
    /// Validates and applies an Edit Batch's operations in memory.
    ///
    /// All operations are validated before the first mutation, so either the
    /// whole batch applies or nothing changes.
    pub fn apply_edit(&mut self, ops: &[EditOp]) -> Result<AppliedEdit, EditError> {
        if ops.is_empty() {
            return Err(EditError("edit batch has no operations".to_owned()));
        }
        let total_cells: usize = ops.iter().map(EditOp::cell_count).sum();
        if total_cells > MAX_EDIT_CELLS {
            return Err(EditError(format!(
                "edit batch has {total_cells} cells; maximum is {MAX_EDIT_CELLS}"
            )));
        }
        for op in ops {
            op.validate(self)?;
        }

        let mut before: BTreeMap<usize, BTreeMap<CellRef, Before>> = BTreeMap::new();
        for op in ops {
            let (sheet_name, cells): (&str, Vec<ResolvedCell>) = match op {
                EditOp::SetCells { sheet, cells } => (
                    sheet,
                    cells
                        .0
                        .iter()
                        .map(|assignment| {
                            let value =
                                parse_typed_cell(&assignment.value).expect("validated typed cell");
                            (assignment.cell, Some(value), assignment.kept.clone())
                        })
                        .collect(),
                ),
                EditOp::ClearCells { sheet, cells } => (
                    sheet,
                    cells
                        .0
                        .iter()
                        .map(|target| (target.cell, None, target.kept.clone()))
                        .collect(),
                ),
            };
            let sheet_index = self
                .sheets
                .iter()
                .position(|candidate| candidate.name == sheet_name)
                .expect("validated sheet");
            let sheet = &mut self.sheets[sheet_index];
            let sheet_before = before.entry(sheet_index).or_default();
            for (cell, new_value, kept) in cells {
                sheet_before.entry(cell).or_insert_with(|| Before {
                    value: sheet.cells.get(&cell).cloned(),
                    kept: sheet.kept_values.get(&cell).cloned(),
                });
                apply_cell(sheet, cell, new_value, kept);
            }
        }

        let mut reverse_ops = Vec::new();
        let mut touched = Vec::new();
        for (sheet_index, cells) in before {
            let sheet = &self.sheets[sheet_index];
            let mut assignments = Vec::new();
            let mut clears = Vec::new();
            for (cell, previous) in cells {
                touched.push(SheetCellRef {
                    sheet: sheet.name.clone(),
                    cell,
                });
                match previous.value {
                    Some(value) => assignments.push(CellAssignment {
                        cell,
                        value: encode_typed_cell(&value),
                        kept: previous.kept,
                    }),
                    None => clears.push(ClearCell {
                        cell,
                        kept: previous.kept,
                    }),
                }
            }
            if !assignments.is_empty() {
                reverse_ops.push(EditOp::SetCells {
                    sheet: sheet.name.clone(),
                    cells: CellAssignments(assignments),
                });
            }
            if !clears.is_empty() {
                reverse_ops.push(EditOp::ClearCells {
                    sheet: sheet.name.clone(),
                    cells: ClearTargets(clears),
                });
            }
        }
        Ok(AppliedEdit {
            reverse_ops,
            touched,
        })
    }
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

/// Parses typed cell text using the file format's own cell rules.
pub fn parse_typed_cell(raw: &str) -> Result<CellValue, String> {
    super::codec::parse_typed_cell(raw)
}

/// Encodes a cell value as typed text that reads back as the same type and digits.
#[must_use]
pub fn encode_typed_cell(value: &CellValue) -> String {
    super::codec::encode_typed_cell(value)
}

fn validate_sheet_name(name: &str) -> Result<(), EditError> {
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

fn validate_cell_ref(cell: CellRef) -> Result<(), EditError> {
    if cell.row == 0 || cell.row > MAX_ROWS || cell.column == 0 || cell.column > MAX_COLUMNS {
        return Err(EditError(format!(
            "cell address out of range: {}",
            cell.to_a1()
        )));
    }
    Ok(())
}

fn validate_cell_text(text: &str) -> Result<(), EditError> {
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

fn validate_kept(kept: &str) -> Result<(), EditError> {
    validate_cell_text(kept)?;
    if !kept.starts_with('=') {
        return Err(EditError("kept formula must start with '='".to_owned()));
    }
    Ok(())
}
