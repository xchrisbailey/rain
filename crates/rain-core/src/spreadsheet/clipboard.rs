//! Copy, cut and paste rules: clipboard snapshots, reference adjustment,
//! formatting carry-over and reversible cell restores.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::edit::{EditError, EditOp, validate_cell_ref, validate_kept};
use super::engine::Engine;
use super::formula::{ReferenceEdit, rewrite_formula};
use super::structure::{validate_cell_value, validate_formats, validate_preserved};
use super::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ColorChoice, FormatRange, FormatRule,
    FormatsRestore, MAX_COLUMNS, MAX_ROWS, Sheet, Spreadsheet,
};

/// Maximum cells one paste, fill or restore batch may cover.
pub const MAX_CLIPBOARD_CELLS: usize = 100_000;

/// MIME type for Rain's own spreadsheet clipboard payload.
pub const RAIN_SHEET_CLIPBOARD_MIME: &str = "application/x-rain-sheet-clipboard";

/// One stored cell inside a clipboard block, at 0-based offsets from its top-left.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipboardCell {
    /// 0-based row offset.
    pub row: u32,
    /// 0-based column offset.
    pub column: u32,
    /// Stored value (the Kept Value's last value when kept is present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<CellValue>,
    /// Kept Value formula, when this cell holds a Kept Value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    /// True when this cell was a spilled result copied as its current value.
    #[serde(default, skip_serializing_if = "is_false")]
    pub spilled: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One clipped format rule inside a clipboard block, using 0-based inclusive offsets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFormatRule {
    /// 0-based first row offset.
    pub start_row: u32,
    /// 0-based last row offset (inclusive).
    pub end_row: u32,
    /// 0-based first column offset.
    pub start_column: u32,
    /// 0-based last column offset (inclusive).
    pub end_column: u32,
    /// Attributes the source rule sets.
    pub format: CellFormat,
}

/// Where a clipboard block was copied or cut from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSource {
    /// Source Sheet name.
    pub sheet: String,
    /// Source range in the Sheet.
    pub range: CellRange,
    /// True when this was a cut rather than a copy.
    #[serde(default)]
    pub cut: bool,
    /// Vault-relative path of the source Spreadsheet, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A snapshot of a copied or cut range, small even for whole columns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipboardBlock {
    /// Height of one block in rows.
    pub rows: u32,
    /// Width of one block in columns.
    pub columns: u32,
    /// Stored cells inside the block, sorted by row then column.
    #[serde(default)]
    pub cells: Vec<ClipboardCell>,
    /// Format rules clipped to the block, in source order.
    #[serde(default)]
    pub formats: Vec<ClipboardFormatRule>,
    /// Source location and cut flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ClipboardSource>,
    /// True when paste should carry formatting (copy within Rain).
    #[serde(default)]
    pub carries_formats: bool,
    /// True when a cut would take only part of a spilled result.
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial_spill: bool,
}

impl ClipboardBlock {
    /// Marks this block as a cut.
    pub fn mark_cut(&mut self) {
        if let Some(source) = &mut self.source {
            source.cut = true;
        }
    }

    /// Number of non-empty cells in one block.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.cells.len().max(1)
    }
}

/// One cell's state in a restorable snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellRestoreEntry {
    /// Cell address.
    pub cell: CellRef,
    /// Value before/after, or None for an empty cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<CellValue>,
    /// Kept Value formula before/after, or None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// Restorable state for one Sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetCellRestore {
    /// Sheet name.
    pub sheet: String,
    /// Cells whose contents or Kept Values changed.
    #[serde(default)]
    pub cells: Vec<CellRestoreEntry>,
    /// Whole earlier format rules, when formatting changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<FormatsRestore>,
}

/// Snapshot used by undo/redo of paste and fill operations.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellEditRestore {
    /// Sheets touched by the operation.
    #[serde(default)]
    pub sheets: Vec<SheetCellRestore>,
}

impl CellEditRestore {
    /// Total cell entries across all Sheets.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.sheets.iter().map(|sheet| sheet.cells.len()).sum()
    }
}

/// Copies a Sheet range into a compact clipboard block.
pub fn copy_block(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    range: CellRange,
) -> Result<ClipboardBlock, EditError> {
    let sheet = spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    validate_range(range)?;
    let mut cells: BTreeMap<(u32, u32), ClipboardCell> = BTreeMap::new();
    for (cell, value) in &sheet.cells {
        if range.contains(*cell) {
            cells.insert(
                (cell.row - range.start.row, cell.column - range.start.column),
                ClipboardCell {
                    row: cell.row - range.start.row,
                    column: cell.column - range.start.column,
                    value: Some(value.clone()),
                    kept: sheet.kept_values.get(cell).cloned(),
                    spilled: false,
                },
            );
        }
    }
    for (cell, kept) in &sheet.kept_values {
        if range.contains(*cell) {
            cells
                .entry((cell.row - range.start.row, cell.column - range.start.column))
                .or_insert_with(|| ClipboardCell {
                    row: cell.row - range.start.row,
                    column: cell.column - range.start.column,
                    value: None,
                    kept: None,
                    spilled: false,
                })
                .kept = Some(kept.clone());
        }
    }
    let formats = clip_formats(&sheet.formats, range);
    Ok(ClipboardBlock {
        rows: range.end.row - range.start.row + 1,
        columns: range.end.column - range.start.column + 1,
        cells: cells.into_values().collect(),
        formats,
        source: Some(ClipboardSource {
            sheet: sheet_name.to_owned(),
            range,
            cut: false,
            path: None,
        }),
        carries_formats: true,
        partial_spill: false,
    })
}

/// Copies a range using calculated results, turning spilled cells whose anchor
/// is outside the range into their current values and shown formatting.
#[allow(dead_code)]
pub(crate) fn copy_block_with_engine(
    spreadsheet: &Spreadsheet,
    sheet: &Sheet,
    sheet_index: u32,
    range: CellRange,
    engine: &Engine,
) -> Result<ClipboardBlock, String> {
    let mut block =
        copy_block(spreadsheet, &sheet.name, range).map_err(|error| error.to_string())?;
    let mut cells_by_offset: BTreeMap<(u32, u32), ClipboardCell> = block
        .cells
        .into_iter()
        .map(|cell| ((cell.row, cell.column), cell))
        .collect();
    let spilled = engine.spilled_cells()?;
    let mut groups: BTreeMap<CellRef, Vec<CellRef>> = BTreeMap::new();
    for (index, cell, anchor) in &spilled {
        if *index == sheet_index {
            let entry = groups.entry(*anchor).or_default();
            entry.push(*anchor);
            entry.push(*cell);
        }
    }
    for coords in groups.values() {
        let intersect = coords.iter().any(|coord| range.contains(*coord));
        let all = coords.iter().all(|coord| range.contains(*coord));
        if intersect && !all {
            block.partial_spill = true;
            break;
        }
    }
    for (index, cell, anchor) in spilled {
        if index != sheet_index || !range.contains(cell) || range.contains(anchor) {
            continue;
        }
        let row = cell.row - range.start.row;
        let column = cell.column - range.start.column;
        if cells_by_offset.contains_key(&(row, column)) {
            continue;
        }
        let Some(result) = engine.result_at(sheet_index, cell)? else {
            continue;
        };
        let mut value = result.value;
        if let Some(error) = result.error {
            value = CellValue::Text(error);
        } else if let CellValue::Number(serial) = value
            && engine.formula_returns_date(sheet_index, anchor)
            && let Some(iso) = super::engine::serial_to_iso_date(serial)
            && let Some(date) = super::SpreadsheetDate::parse(&iso)
        {
            value = CellValue::Date(date);
        }
        cells_by_offset.insert(
            (row, column),
            ClipboardCell {
                row,
                column,
                value: Some(value),
                kept: None,
                spilled: true,
            },
        );
        if sheet.cell_format(cell).number_format.is_none()
            && let Some(number_format) = sheet.cell_format(anchor).number_format
        {
            block.formats.push(ClipboardFormatRule {
                start_row: row,
                end_row: row,
                start_column: column,
                end_column: column,
                format: CellFormat {
                    number_format: Some(number_format),
                    ..CellFormat::default()
                },
            });
        }
    }
    block.cells = cells_by_offset.into_values().collect();
    Ok(block)
}

fn validate_range(range: CellRange) -> Result<(), EditError> {
    validate_cell_ref(range.start)?;
    validate_cell_ref(range.end)?;
    if range.start.row > range.end.row || range.start.column > range.end.column {
        return Err(EditError(
            "range start must be before or equal to range end".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn clip_formats(rules: &[FormatRule], range: CellRange) -> Vec<ClipboardFormatRule> {
    let mut out = Vec::new();
    for rule in rules {
        if rule.format.is_empty() {
            continue;
        }
        let Some(rect) = intersect_target(&rule.target, range) else {
            continue;
        };
        out.push(ClipboardFormatRule {
            start_row: rect.start.row - range.start.row,
            end_row: rect.end.row - range.start.row,
            start_column: rect.start.column - range.start.column,
            end_column: rect.end.column - range.start.column,
            format: rule.format.clone(),
        });
    }
    out
}

fn intersect_target(target: &FormatRange, range: CellRange) -> Option<CellRange> {
    let (r1, r2, c1, c2) = match target {
        FormatRange::Cells(r) => (r.start.row, r.end.row, r.start.column, r.end.column),
        FormatRange::Columns { from, to } => (1, MAX_ROWS, *from, *to),
        FormatRange::Rows { from, to } => (*from, *to, 1, MAX_COLUMNS),
    };
    let r1 = r1.max(range.start.row);
    let r2 = r2.min(range.end.row);
    let c1 = c1.max(range.start.column);
    let c2 = c2.min(range.end.column);
    if r1 > r2 || c1 > c2 {
        return None;
    }
    CellRange::new(CellRef::new(r1, c1), CellRef::new(r2, c2)).ok()
}

fn format_range_from_rect(r1: u32, r2: u32, c1: u32, c2: u32) -> FormatRange {
    if c1 == 1 && c2 == MAX_COLUMNS {
        if r1 == 1 && r2 == MAX_ROWS {
            FormatRange::Cells(CellRange {
                start: CellRef::new(1, 1),
                end: CellRef::new(MAX_ROWS, MAX_COLUMNS),
            })
        } else {
            FormatRange::Rows { from: r1, to: r2 }
        }
    } else if r1 == 1 && r2 == MAX_ROWS {
        FormatRange::Columns { from: c1, to: c2 }
    } else {
        FormatRange::Cells(CellRange {
            start: CellRef::new(r1, c1),
            end: CellRef::new(r2, c2),
        })
    }
}

pub(crate) fn clear_format() -> CellFormat {
    CellFormat {
        bold: Some(false),
        italic: Some(false),
        underline: Some(false),
        strike: Some(false),
        align: Some(Alignment::Auto),
        text: Some(ColorChoice::Auto),
        fill: Some(ColorChoice::Auto),
        number_format: Some(String::new()),
    }
}

pub(crate) fn rect_format(range: CellRange) -> FormatRange {
    format_range_from_rect(
        range.start.row,
        range.end.row,
        range.start.column,
        range.end.column,
    )
}

fn target_rect(
    at: CellRef,
    block: &ClipboardBlock,
    tiles_rows: u32,
    tiles_cols: u32,
) -> Result<CellRange, EditError> {
    if block.rows == 0 || block.columns == 0 {
        return Err(EditError("clipboard block is empty".to_owned()));
    }
    if tiles_rows == 0 || tiles_cols == 0 {
        return Err(EditError("paste must cover at least one block".to_owned()));
    }
    let total_rows = block
        .rows
        .checked_mul(tiles_rows)
        .ok_or_else(|| EditError("paste is too large".to_owned()))?;
    let total_cols = block
        .columns
        .checked_mul(tiles_cols)
        .ok_or_else(|| EditError("paste is too large".to_owned()))?;
    let end_row = at
        .row
        .checked_add(total_rows - 1)
        .filter(|row| *row <= MAX_ROWS)
        .ok_or_else(|| EditError(format!("paste would go past row {MAX_ROWS} (the last row)")))?;
    let end_col = at
        .column
        .checked_add(total_cols - 1)
        .filter(|col| *col <= MAX_COLUMNS)
        .ok_or_else(|| {
            EditError(format!(
                "paste would go past column XFD (column {MAX_COLUMNS})"
            ))
        })?;
    CellRange::new(at, CellRef::new(end_row, end_col)).map_err(EditError)
}

fn validate_block(block: &ClipboardBlock) -> Result<(), EditError> {
    if block.rows == 0 || block.rows > MAX_ROWS {
        return Err(EditError(
            "clipboard block height is outside limits".to_owned(),
        ));
    }
    if block.columns == 0 || block.columns > MAX_COLUMNS {
        return Err(EditError(
            "clipboard block width is outside limits".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for cell in &block.cells {
        if cell.row >= block.rows || cell.column >= block.columns {
            return Err(EditError(
                "clipboard cell lies outside its block".to_owned(),
            ));
        }
        if cell.value.is_none() && cell.kept.is_none() {
            return Err(EditError(
                "clipboard cell has neither a value nor a Kept Value".to_owned(),
            ));
        }
        if !seen.insert((cell.row, cell.column)) {
            return Err(EditError("clipboard block lists a cell twice".to_owned()));
        }
        if let Some(value) = &cell.value {
            validate_cell_value(value)?;
        }
        if let Some(kept) = &cell.kept {
            validate_kept(kept)?;
        }
    }
    for rule in &block.formats {
        if rule.start_row > rule.end_row
            || rule.end_row >= block.rows
            || rule.start_column > rule.end_column
            || rule.end_column >= block.columns
        {
            return Err(EditError(
                "clipboard format lies outside its block".to_owned(),
            ));
        }
    }
    if let Some(source) = &block.source {
        validate_range(source.range)?;
        let rows = source.range.end.row - source.range.start.row + 1;
        let cols = source.range.end.column - source.range.start.column + 1;
        if source.cut && (rows != block.rows || cols != block.columns) {
            return Err(EditError(
                "cut clipboard source does not match its block size".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_fill_spills(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    range: CellRange,
) -> Result<(), EditError> {
    spill_conflict(spreadsheet, sheet_name, range, "fill")
}

fn spill_conflict(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    range: CellRange,
    action: &str,
) -> Result<(), EditError> {
    let sheet = spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    if !sheet
        .cells
        .values()
        .any(|value| matches!(value, CellValue::Formula(_)))
    {
        return Ok(());
    }
    let Ok(engine) = Engine::new(Arc::new(spreadsheet.clone()), "UTC") else {
        return Ok(());
    };
    if let Ok(spilled) = engine.spilled_cells() {
        for (sheet_index, spilled_cell, anchor) in spilled {
            if engine.sheet_name(sheet_index) != Some(sheet_name) {
                continue;
            }
            if range.contains(spilled_cell) {
                return Err(EditError(format!(
                    "Cannot {action} onto spilled cells; edit the formula at {} instead.",
                    anchor.to_a1()
                )));
            }
            if range.contains(anchor) {
                return Err(EditError(format!(
                    "Cannot {action} over {} because its formula spills into other cells.",
                    anchor.to_a1()
                )));
            }
        }
    }
    Ok(())
}

fn range_partials_spill(
    spreadsheet: &Spreadsheet,
    sheet: &Sheet,
    sheet_index: u32,
    range: CellRange,
) -> Result<bool, EditError> {
    if !sheet
        .cells
        .values()
        .any(|value| matches!(value, CellValue::Formula(_)))
    {
        return Ok(false);
    }
    let engine = Engine::new(Arc::new(spreadsheet.clone()), "UTC").map_err(|error| {
        EditError(format!(
            "cannot check spilled cells because results were not calculated: {}",
            error.message()
        ))
    })?;
    let spilled = engine.spilled_cells().map_err(EditError)?;
    let mut groups: BTreeMap<CellRef, Vec<CellRef>> = BTreeMap::new();
    for (index, cell, anchor) in spilled {
        if index == sheet_index {
            let entry = groups.entry(anchor).or_default();
            entry.push(anchor);
            entry.push(cell);
        }
    }
    Ok(groups.values().any(|coords| {
        let intersect = coords.iter().any(|coord| range.contains(*coord));
        let all = coords.iter().all(|coord| range.contains(*coord));
        intersect && !all
    }))
}

/// Validates a paste operation.
pub(crate) fn validate_paste(
    spreadsheet: &Spreadsheet,
    sheet_name: &str,
    at: CellRef,
    block: &ClipboardBlock,
    tiles_rows: u32,
    tiles_cols: u32,
) -> Result<(), EditError> {
    validate_block(block)?;
    let target = target_rect(at, block, tiles_rows, tiles_cols)?;
    let count = (block.cell_count() as u64)
        .saturating_mul(u64::from(tiles_rows))
        .saturating_mul(u64::from(tiles_cols));
    if count > MAX_CLIPBOARD_CELLS as u64 {
        return Err(EditError(format!(
            "paste is too large: {count} cells; one Edit Batch allows at most {MAX_CLIPBOARD_CELLS}"
        )));
    }
    let _sheet = spreadsheet
        .sheets
        .iter()
        .find(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    validate_cell_ref(at)?;
    if let Some(source) = &block.source
        && source.cut
    {
        if tiles_rows != 1 || tiles_cols != 1 {
            return Err(EditError(
                "A cut range can only be pasted once at a time.".to_owned(),
            ));
        }
        let source_sheet = spreadsheet
            .sheets
            .iter()
            .find(|sheet| sheet.name == source.sheet)
            .ok_or_else(|| {
                EditError(format!(
                    "The Sheet '{}' you cut from no longer exists.",
                    source.sheet
                ))
            })?;
        let source_index = spreadsheet
            .sheets
            .iter()
            .position(|sheet| sheet.name == source.sheet)
            .expect("source sheet exists") as u32;
        if block.cells.iter().any(|cell| cell.spilled)
            || block.partial_spill
            || range_partials_spill(spreadsheet, source_sheet, source_index, source.range)?
        {
            return Err(EditError(
                "Cannot cut part of a spilled result; copy it or cut the formula cell instead."
                    .to_owned(),
            ));
        }
        verify_cut_source(source_sheet, block, source)?;
    }
    spill_conflict(spreadsheet, sheet_name, target, "paste")?;
    Ok(())
}

fn verify_cut_source(
    sheet: &Sheet,
    block: &ClipboardBlock,
    source: &ClipboardSource,
) -> Result<(), EditError> {
    let expected = &block.cells;
    let mut current: BTreeMap<(u32, u32), (Option<CellValue>, Option<String>)> = BTreeMap::new();
    for (cell, value) in &sheet.cells {
        if source.range.contains(*cell) {
            current.insert(
                (
                    cell.row - source.range.start.row,
                    cell.column - source.range.start.column,
                ),
                (Some(value.clone()), sheet.kept_values.get(cell).cloned()),
            );
        }
    }
    for (cell, kept) in &sheet.kept_values {
        if source.range.contains(*cell) {
            current
                .entry((
                    cell.row - source.range.start.row,
                    cell.column - source.range.start.column,
                ))
                .or_insert((None, None))
                .1 = Some(kept.clone());
        }
    }
    let expected_map: BTreeMap<(u32, u32), (Option<CellValue>, Option<String>)> = expected
        .iter()
        .map(|cell| {
            (
                (cell.row, cell.column),
                (cell.value.clone(), cell.kept.clone()),
            )
        })
        .collect();
    if current != expected_map
        || (block.carries_formats && clip_formats(&sheet.formats, source.range) != block.formats)
    {
        return Err(EditError(
            "The cells you cut have changed since; copy them again.".to_owned(),
        ));
    }
    Ok(())
}

fn shift_formula_text(text: &str, rows: i64, cols: i64) -> String {
    if rows == 0 && cols == 0 {
        return text.to_owned();
    }
    rewrite_formula(text, "", &ReferenceEdit::Shift { rows, cols }).text
}

fn adjusted_cell_value(value: &CellValue, rows: i64, cols: i64) -> CellValue {
    match value {
        CellValue::Formula(text) => CellValue::Formula(shift_formula_text(text, rows, cols)),
        other => other.clone(),
    }
}

fn adjusted_kept(kept: Option<&String>, rows: i64, cols: i64) -> Option<String> {
    kept.map(|formula| shift_formula_text(formula, rows, cols))
}

fn write_cell(sheet: &mut Sheet, cell: CellRef, value: Option<CellValue>, kept: Option<String>) {
    match value {
        Some(value) => {
            sheet.cells.insert(cell, value);
        }
        None => {
            sheet.cells.remove(&cell);
        }
    }
    match kept {
        Some(kept) => {
            sheet.kept_values.insert(cell, kept);
        }
        None => {
            sheet.kept_values.remove(&cell);
        }
    }
}

struct FormulaRewrite {
    sheet: String,
    cell: CellRef,
    kept: bool,
    new_text: String,
}

fn plan_cut_rewrites(
    spreadsheet: &Spreadsheet,
    source_sheet: &str,
    source_range: CellRange,
    dest_sheet: &str,
    dest_anchor: CellRef,
    target: CellRange,
) -> Vec<FormulaRewrite> {
    let edit = ReferenceEdit::MoveCells {
        source_sheet: source_sheet.to_owned(),
        source_range,
        dest_sheet: dest_sheet.to_owned(),
        dest_anchor,
    };
    let mut rewrites = Vec::new();
    for sheet in &spreadsheet.sheets {
        for (cell, value) in &sheet.cells {
            if sheet.name == source_sheet && source_range.contains(*cell) {
                continue;
            }
            if sheet.name == dest_sheet && target.contains(*cell) {
                continue;
            }
            if let CellValue::Formula(text) = value {
                let outcome = rewrite_formula(text, &sheet.name, &edit);
                if outcome.changed {
                    rewrites.push(FormulaRewrite {
                        sheet: sheet.name.clone(),
                        cell: *cell,
                        kept: false,
                        new_text: outcome.text,
                    });
                }
            }
        }
        for (cell, text) in &sheet.kept_values {
            if sheet.name == source_sheet && source_range.contains(*cell) {
                continue;
            }
            if sheet.name == dest_sheet && target.contains(*cell) {
                continue;
            }
            let outcome = rewrite_formula(text, &sheet.name, &edit);
            if outcome.changed {
                rewrites.push(FormulaRewrite {
                    sheet: sheet.name.clone(),
                    cell: *cell,
                    kept: true,
                    new_text: outcome.text,
                });
            }
        }
    }
    rewrites
}

/// Applies a validated paste and returns the reversing operations.
pub(crate) fn apply_paste(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    at: CellRef,
    block: &ClipboardBlock,
    tiles_rows: u32,
    tiles_cols: u32,
) -> Result<Vec<EditOp>, EditError> {
    let target = target_rect(at, block, tiles_rows, tiles_cols)?;
    let cut_source = block
        .source
        .as_ref()
        .filter(|source| source.cut)
        .map(|source| (source.sheet.clone(), source.range));
    let copy_source = block
        .source
        .as_ref()
        .filter(|source| !source.cut)
        .map(|source| source.range);

    let mut before_cells: BTreeMap<(String, CellRef), (Option<CellValue>, Option<String>)> =
        BTreeMap::new();
    let mut final_cells: BTreeMap<(String, CellRef), (Option<CellValue>, Option<String>)> =
        BTreeMap::new();

    // Existing cells in the pasted area are cleared unless a block cell replaces them.
    {
        let target_sheet = spreadsheet
            .sheets
            .iter()
            .find(|sheet| sheet.name == sheet_name)
            .expect("validated sheet");
        let mut existing: BTreeSet<CellRef> = BTreeSet::new();
        for cell in target_sheet
            .cells
            .keys()
            .chain(target_sheet.kept_values.keys())
        {
            if target.contains(*cell) {
                existing.insert(*cell);
            }
        }
        for cell in existing {
            final_cells.insert((sheet_name.to_owned(), cell), (None, None));
        }
    }

    // Cut clears the source range; formulas elsewhere follow the moved cells.
    if let Some((source_sheet, source_range)) = &cut_source {
        let sheet = spreadsheet
            .sheets
            .iter()
            .find(|sheet| sheet.name == *source_sheet)
            .expect("validated source");
        for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
            if source_range.contains(*cell) {
                final_cells.insert((source_sheet.clone(), *cell), (None, None));
            }
        }
        for rewrite in plan_cut_rewrites(
            spreadsheet,
            source_sheet,
            *source_range,
            sheet_name,
            at,
            target,
        ) {
            let sheet = spreadsheet
                .sheets
                .iter()
                .find(|sheet| sheet.name == rewrite.sheet)
                .expect("sheet exists");
            let entry = final_cells
                .entry((rewrite.sheet.clone(), rewrite.cell))
                .or_insert_with(|| {
                    (
                        sheet.cells.get(&rewrite.cell).cloned(),
                        sheet.kept_values.get(&rewrite.cell).cloned(),
                    )
                });
            if rewrite.kept {
                entry.1 = Some(rewrite.new_text);
            } else {
                entry.0 = Some(CellValue::Formula(rewrite.new_text));
            }
        }
    }

    // Place block cells for each tile.
    for tile_row in 0..tiles_rows {
        for tile_col in 0..tiles_cols {
            let tile_row_off = tile_row * block.rows;
            let tile_col_off = tile_col * block.columns;
            for cell in &block.cells {
                let dest = CellRef::new(
                    at.row + tile_row_off + cell.row,
                    at.column + tile_col_off + cell.column,
                );
                let (rows, cols) = if let Some(source_range) = copy_source {
                    let src = CellRef::new(
                        source_range.start.row + cell.row,
                        source_range.start.column + cell.column,
                    );
                    (
                        i64::from(dest.row) - i64::from(src.row),
                        i64::from(dest.column) - i64::from(src.column),
                    )
                } else {
                    (0, 0)
                };
                let value = cell
                    .value
                    .as_ref()
                    .map(|value| adjusted_cell_value(value, rows, cols));
                let kept = adjusted_kept(cell.kept.as_ref(), rows, cols);
                final_cells.insert((sheet_name.to_owned(), dest), (value, kept));
            }
        }
    }

    // Capture before state for every changed cell.
    for (sheet, cell) in final_cells.keys() {
        let source = spreadsheet
            .sheets
            .iter()
            .find(|s| s.name == *sheet)
            .expect("sheet exists");
        before_cells.insert(
            (sheet.clone(), *cell),
            (
                source.cells.get(cell).cloned(),
                source.kept_values.get(cell).cloned(),
            ),
        );
    }

    // Join before map into the final restore layout before mutating.
    let mut restore_cells: BTreeMap<String, Vec<CellRestoreEntry>> = BTreeMap::new();
    for ((sheet, cell), (value, kept)) in &before_cells {
        restore_cells
            .entry(sheet.clone())
            .or_default()
            .push(CellRestoreEntry {
                cell: *cell,
                value: value.clone(),
                kept: kept.clone(),
            });
    }

    // Formatting: capture affected sheets before applying rules.
    let mut formats_before: BTreeMap<String, FormatsRestore> = BTreeMap::new();
    let mut format_sheets: Vec<String> = Vec::new();
    if block.carries_formats {
        format_sheets.push(sheet_name.to_owned());
    }
    if let Some((source_sheet, _)) = &cut_source
        && !format_sheets.contains(source_sheet)
    {
        format_sheets.push(source_sheet.clone());
    }
    for name in &format_sheets {
        let sheet = spreadsheet
            .sheets
            .iter()
            .find(|sheet| sheet.name == *name)
            .expect("format sheet exists");
        formats_before.insert(
            name.clone(),
            FormatsRestore {
                formats: sheet.formats.clone(),
                after_formats: None,
                preserved: Some(sheet.preserved.clone()),
            },
        );
    }

    for name in &format_sheets {
        let sheet_idx = spreadsheet
            .sheets
            .iter()
            .position(|sheet| sheet.name == *name)
            .expect("format sheet exists");
        let original = spreadsheet.sheets[sheet_idx].formats.clone();
        let mut rules = original;
        if let Some((source_sheet, source_range)) = &cut_source
            && source_sheet == name
        {
            rules.push(FormatRule {
                target: rect_format(*source_range),
                format: clear_format(),
            });
        }
        if name == sheet_name && block.carries_formats {
            rules.push(FormatRule {
                target: rect_format(target),
                format: clear_format(),
            });
            for tile_row in 0..tiles_rows {
                for tile_col in 0..tiles_cols {
                    let row_off = tile_row * block.rows;
                    let col_off = tile_col * block.columns;
                    for format in &block.formats {
                        if format.start_row == 0
                            && format.end_row + 1 == block.rows
                            && format.start_column == 0
                            && format.end_column + 1 == block.columns
                        {
                            rules.push(FormatRule {
                                target: rect_format(target),
                                format: format.format.clone(),
                            });
                            continue;
                        }
                        let r1 = at.row + row_off + format.start_row;
                        let r2 = at.row + row_off + format.end_row;
                        let c1 = at.column + col_off + format.start_column;
                        let c2 = at.column + col_off + format.end_column;
                        rules.push(FormatRule {
                            target: format_range_from_rect(r1, r2, c1, c2),
                            format: format.format.clone(),
                        });
                    }
                }
            }
        }
        let simplified = super::simplify_format_rules(&rules);
        spreadsheet.sheets[sheet_idx].formats = simplified;
        if let Some(entry) = formats_before.get_mut(name) {
            entry.after_formats = Some(spreadsheet.sheets[sheet_idx].formats.clone());
        }
    }

    // Apply cell changes.
    for ((sheet_name, cell), (value, kept)) in final_cells {
        let sheet = spreadsheet
            .sheets
            .iter_mut()
            .find(|sheet| sheet.name == sheet_name)
            .expect("sheet exists");
        write_cell(sheet, cell, value, kept);
    }

    let mut restore_map: BTreeMap<String, SheetCellRestore> = BTreeMap::new();
    for (sheet, cells) in restore_cells {
        restore_map.insert(
            sheet.clone(),
            SheetCellRestore {
                sheet,
                cells,
                formats: None,
            },
        );
    }
    for sheet in format_sheets {
        restore_map
            .entry(sheet.clone())
            .or_insert_with(|| SheetCellRestore {
                sheet,
                cells: Vec::new(),
                formats: None,
            });
    }
    let restore_sheets: Vec<SheetCellRestore> = restore_map
        .into_values()
        .map(|mut entry| {
            entry.cells.sort_by_key(|cell| cell.cell);
            entry.formats = formats_before.remove(&entry.sheet);
            entry
        })
        .collect();

    Ok(vec![EditOp::RestoreCells {
        restore: Box::new(CellEditRestore {
            sheets: restore_sheets,
        }),
    }])
}

/// Validates a restore operation.
pub(crate) fn validate_restore(
    spreadsheet: &Spreadsheet,
    restore: &CellEditRestore,
) -> Result<(), EditError> {
    for sheet_restore in &restore.sheets {
        if !spreadsheet
            .sheets
            .iter()
            .any(|sheet| sheet.name == sheet_restore.sheet)
        {
            return Err(EditError(format!(
                "sheet '{}' not found",
                sheet_restore.sheet
            )));
        }
        let mut seen = BTreeSet::new();
        for entry in &sheet_restore.cells {
            validate_cell_ref(entry.cell)?;
            if !seen.insert(entry.cell) {
                return Err(EditError("restore lists a cell twice".to_owned()));
            }
            if let Some(value) = &entry.value {
                validate_cell_value(value)?;
            }
            if let Some(kept) = &entry.kept {
                validate_kept(kept)?;
            }
        }
        if let Some(formats) = &sheet_restore.formats {
            validate_formats(&formats.formats)?;
            if let Some(after) = &formats.after_formats {
                validate_formats(after)?;
            }
            if let Some(preserved) = &formats.preserved {
                validate_preserved(preserved)?;
            }
        }
    }
    Ok(())
}

/// Applies a restore snapshot and returns the reverse snapshot.
pub(crate) fn apply_restore(
    spreadsheet: &mut Spreadsheet,
    restore: &CellEditRestore,
) -> Result<Vec<EditOp>, EditError> {
    let mut after_sheets: BTreeMap<String, SheetCellRestore> = BTreeMap::new();
    for sheet_restore in &restore.sheets {
        let sheet = spreadsheet
            .sheets
            .iter()
            .find(|sheet| sheet.name == sheet_restore.sheet)
            .expect("validated sheet");
        let entry = after_sheets
            .entry(sheet.name.clone())
            .or_insert_with(|| SheetCellRestore {
                sheet: sheet.name.clone(),
                cells: Vec::new(),
                formats: None,
            });
        for cell in &sheet_restore.cells {
            entry.cells.push(CellRestoreEntry {
                cell: cell.cell,
                value: sheet.cells.get(&cell.cell).cloned(),
                kept: sheet.kept_values.get(&cell.cell).cloned(),
            });
        }
        if sheet_restore.formats.is_some() {
            entry.formats = Some(FormatsRestore {
                formats: sheet.formats.clone(),
                after_formats: None,
                preserved: Some(sheet.preserved.clone()),
            });
        }
    }

    for sheet_restore in &restore.sheets {
        let sheet = spreadsheet
            .sheets
            .iter_mut()
            .find(|sheet| sheet.name == sheet_restore.sheet)
            .expect("validated sheet");
        for cell in &sheet_restore.cells {
            write_cell(sheet, cell.cell, cell.value.clone(), cell.kept.clone());
        }
        if let Some(formats) = &sheet_restore.formats {
            sheet.formats = if let Some(after) = &formats.after_formats {
                super::restored_formats(&formats.formats, after, &sheet.formats)
            } else {
                formats.formats.clone()
            };
            if let Some(preserved) = &formats.preserved {
                sheet.preserved = preserved.clone();
            }
        }
        if let Some(entry) = after_sheets.get_mut(&sheet_restore.sheet)
            && entry.formats.is_some()
        {
            entry.formats.as_mut().expect("checked").after_formats = Some(sheet.formats.clone());
        }
    }

    let restore_sheets: Vec<SheetCellRestore> = after_sheets.into_values().collect();
    Ok(vec![EditOp::RestoreCells {
        restore: Box::new(CellEditRestore {
            sheets: restore_sheets,
        }),
    }])
}

/// Encodes fields as tab-separated text, quoting fields with tabs, newlines or quotes.
#[must_use]
pub fn encode_tsv(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for (row_index, row) in rows.iter().enumerate() {
        if row_index > 0 {
            out.push('\n');
        }
        for (col_index, field) in row.iter().enumerate() {
            if col_index > 0 {
                out.push('\t');
            }
            if field.contains(['\t', '\n', '\r', '"']) {
                out.push('"');
                for ch in field.chars() {
                    if ch == '"' {
                        out.push('"');
                    }
                    out.push(ch);
                }
                out.push('"');
            } else {
                out.push_str(field);
            }
        }
    }
    out
}

/// Decodes tab-separated text, accepting quoted fields with tabs, newlines and quotes.
#[must_use]
pub fn decode_tsv(text: &str) -> Vec<Vec<String>> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;
    let mut field_quoted = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() && !field_quoted => {
                in_quotes = true;
                field_quoted = true;
            }
            '\t' => {
                row.push(std::mem::take(&mut field));
                field_quoted = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                field_quoted = false;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                field_quoted = false;
            }
            other => field.push(other),
        }
    }
    if !field.is_empty() || !row.is_empty() || field_quoted {
        row.push(field);
        rows.push(row);
    }
    if rows.len() > 1
        && rows
            .last()
            .is_some_and(|last| last.len() == 1 && last[0].is_empty())
    {
        rows.pop();
    }
    rows
}

/// Turns external tab-separated text into a paste block with no formatting.
#[must_use]
pub fn block_from_tsv(
    rows: &[Vec<String>],
    parse: impl Fn(&str) -> Option<CellValue>,
) -> ClipboardBlock {
    let height = rows.len().max(1) as u32;
    let width = rows.iter().map(Vec::len).max().unwrap_or(1).max(1) as u32;
    let mut cells = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, field) in row.iter().enumerate() {
            if field.is_empty() {
                continue;
            }
            if let Some(value) = parse(field) {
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
    ClipboardBlock {
        rows: height,
        columns: width,
        cells,
        formats: Vec::new(),
        source: None,
        carries_formats: false,
        partial_spill: false,
    }
}
