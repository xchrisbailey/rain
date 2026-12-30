//! Sorting ranges by calculated results, with formulas, formats and Kept Values moving with their rows.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDate, Timelike};
use serde::{Deserialize, Serialize};

use super::edit::validate_conditional_formats;
use super::edit::{EditError, EditOp, validate_cell_ref, validate_kept, validate_sheet_name};
use super::engine::Engine;
use super::formula::{SortReferenceMap, rewrite_formula_for_sort};
use super::structure::{validate_cell_value, validate_formats, validate_preserved};
use super::{
    CellRange, CellRef, CellValue, ExtraAnchor, FormatRange, FormatRule, MAX_COLUMNS, MAX_ROWS,
    PreservedLine, Sheet, SheetSnapshot, Spreadsheet,
};

/// Sort direction for one column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// Smallest first: numbers, then text, FALSE, TRUE, errors; empty last.
    #[serde(rename = "asc", alias = "ascending", alias = "up")]
    Asc,
    /// Largest first, with empty cells still last.
    #[serde(rename = "desc", alias = "descending", alias = "down")]
    Desc,
}

/// One sort key column and its direction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortColumn {
    /// 1-based column number.
    pub column: u32,
    /// Sort direction.
    #[serde(alias = "order")]
    pub direction: SortDirection,
}

/// Exact earlier Sheet state restored by a reversing Sort operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SortRestore {
    /// Sheet state before the sort.
    pub sheet: SheetSnapshot,
    /// Format rules right after the sort, to tell later changes apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_formats: Option<Vec<FormatRule>>,
}

/// Resolved order of one sort: old row -> new row for the data rows.
#[derive(Clone, Debug)]
pub(crate) struct SortPlan {
    pub(crate) row_map: BTreeMap<u32, u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SortValue {
    Empty,
    Number(f64),
    Text(String),
    Bool(bool),
    Error(String),
}

/// Calculated values needed to order a range, from one revision.
#[derive(Clone, Debug, Default)]
pub(crate) struct SortInputs {
    /// Sort keys keyed by (row, column).
    pub(crate) values: BTreeMap<(u32, u32), SortValue>,
    /// Every spilled cell on the Sheet with its anchor.
    pub(crate) spills: Vec<(CellRef, CellRef)>,
}

pub(crate) fn validate_sort_op(
    spreadsheet: &Spreadsheet,
    sheet: &str,
    range: CellRange,
    columns: &[SortColumn],
    heading_row: bool,
    restore: Option<&SortRestore>,
) -> Result<(), EditError> {
    validate_sheet_name(sheet)?;
    validate_cell_ref(range.start)?;
    validate_cell_ref(range.end)?;
    if range.start.row > range.end.row || range.start.column > range.end.column {
        return Err(EditError(
            "sort range start must be before or equal to range end".to_owned(),
        ));
    }
    if !spreadsheet.sheets.iter().any(|entry| entry.name == sheet) {
        return Err(EditError(format!("sheet '{sheet}' not found")));
    }
    if columns.is_empty() {
        return Err(EditError(
            "sort needs at least one column to sort by".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for column in columns {
        if column.column < range.start.column || column.column > range.end.column {
            return Err(EditError(format!(
                "sort column {} is outside the range {range} (columns {}..={})",
                column.column, range.start.column, range.end.column
            )));
        }
        if !seen.insert(column.column) {
            return Err(EditError(format!(
                "sort column {} is listed more than once",
                column.column
            )));
        }
    }
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    if first_data > range.end.row {
        return Err(EditError(
            "sort range has no data rows below its heading row".to_owned(),
        ));
    }
    if let Some(restore) = restore {
        validate_sheet_snapshot(&restore.sheet, sheet)?;
        if let Some(after) = &restore.after_formats {
            validate_formats(after)?;
        }
    }
    Ok(())
}

fn validate_sheet_snapshot(
    snapshot: &SheetSnapshot,
    expected_sheet: &str,
) -> Result<(), EditError> {
    if !snapshot.name.is_empty() && snapshot.name != expected_sheet {
        return Err(EditError(
            "sort restore Sheet name does not match the sorted Sheet".to_owned(),
        ));
    }
    for (cell, value) in &snapshot.cells {
        validate_cell_ref(*cell)?;
        validate_cell_value(value)?;
    }
    for (cell, text) in &snapshot.kept_values {
        validate_cell_ref(*cell)?;
        validate_kept(text)?;
    }
    validate_formats(&snapshot.formats)?;
    validate_conditional_formats(&snapshot.conditional_formats)?;
    validate_preserved(&snapshot.preserved)?;
    if snapshot.frozen.rows > MAX_ROWS || snapshot.frozen.columns > MAX_COLUMNS {
        return Err(EditError(
            "restored frozen panes are outside spreadsheet limits".to_owned(),
        ));
    }
    for column in snapshot.column_widths.keys() {
        if *column == 0 || *column > MAX_COLUMNS {
            return Err(EditError(format!("column {column} out of range")));
        }
    }
    Ok(())
}

fn date_serial(date: super::SpreadsheetDate) -> f64 {
    let base = NaiveDate::from_ymd_opt(1899, 12, 30).expect("fixed date");
    let days = date.date.signed_duration_since(base).num_days() as f64;
    match date.time {
        None => days,
        Some(time) => {
            let seconds = f64::from(time.num_seconds_from_midnight())
                + f64::from(time.nanosecond()) / 1_000_000_000.0;
            days + seconds / 86_400.0
        }
    }
}

fn stored_value(value: &CellValue) -> SortValue {
    match value {
        CellValue::Text(text) => SortValue::Text(text.clone()),
        CellValue::Number(number) => SortValue::Number(*number),
        CellValue::Bool(value) => SortValue::Bool(*value),
        CellValue::Date(date) => SortValue::Number(date_serial(*date)),
        CellValue::Formula(_) => SortValue::Empty,
    }
}

/// Reads calculated sort keys and spilled cells from a calculated engine.
pub(crate) fn collect_sort_inputs(
    spreadsheet: &Spreadsheet,
    engine: &Engine,
    sheet_index: u32,
    sheet_name: &str,
    range: CellRange,
    heading_row: bool,
    columns: &[SortColumn],
) -> Result<SortInputs, EditError> {
    let sheet = &spreadsheet.sheets[sheet_index as usize];
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    let mut inputs = SortInputs::default();
    for (index, cell, anchor) in engine.spilled_cells().map_err(|reason| {
        EditError(format!(
            "could not read spilled cells before sorting: {reason}"
        ))
    })? {
        if index == sheet_index {
            inputs.spills.push((cell, anchor));
        }
    }
    for row in first_data..=range.end.row {
        for sort_column in columns {
            let cell = CellRef::new(row, sort_column.column);
            let result = engine.result_at(sheet_index, cell).map_err(|reason| {
                EditError(format!(
                    "could not read the calculated result of {sheet_name}!{} for sorting: {reason}",
                    cell.to_a1()
                ))
            })?;
            let value = match result {
                Some(result) => {
                    if result.error.is_some() || result.value_type == super::CellValueType::Error {
                        SortValue::Error(result.error.unwrap_or_else(|| result.displayed.clone()))
                    } else if result.value_type == super::CellValueType::Empty {
                        SortValue::Empty
                    } else {
                        match &result.value {
                            CellValue::Number(number) => SortValue::Number(*number),
                            CellValue::Date(date) => SortValue::Number(date_serial(*date)),
                            CellValue::Text(text) => SortValue::Text(text.clone()),
                            CellValue::Bool(value) => SortValue::Bool(*value),
                            CellValue::Formula(_) => sheet
                                .cells
                                .get(&cell)
                                .map_or(SortValue::Empty, stored_value),
                        }
                    }
                }
                None => sheet
                    .cells
                    .get(&cell)
                    .map_or(SortValue::Empty, stored_value),
            };
            inputs.values.insert((row, sort_column.column), value);
        }
    }
    Ok(inputs)
}

/// Plans one sort from calculated inputs without changing the Spreadsheet.
pub(crate) fn plan_sort(
    _spreadsheet: &Spreadsheet,
    sheet_name: &str,
    range: CellRange,
    columns: &[SortColumn],
    heading_row: bool,
    inputs: &SortInputs,
) -> Result<SortPlan, EditError> {
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    for (anchor, cells) in spills_by_anchor(&inputs.spills) {
        let footprint: Vec<CellRef> = std::iter::once(anchor)
            .chain(cells.iter().copied())
            .collect();
        let inside: Vec<CellRef> = footprint
            .iter()
            .copied()
            .filter(|cell| range.contains(*cell))
            .collect();
        if inside.is_empty() {
            continue;
        }
        if inside.len() == footprint.len() {
            return Err(EditError(format!(
                "Cannot sort: the range includes a spilled result from {sheet_name}!{anchor}. Sort a range without spilled cells."
            )));
        }
        let first_inside = inside[0].to_a1();
        return Err(EditError(format!(
            "Cannot sort: the range cuts through a spilled result from {sheet_name}!{anchor} ({first_inside} is inside it)."
        )));
    }
    let rows: Vec<u32> = (first_data..=range.end.row).collect();
    let mut order = rows.clone();
    order.sort_by(|a, b| {
        for sort_column in columns {
            let left = inputs
                .values
                .get(&(*a, sort_column.column))
                .cloned()
                .unwrap_or(SortValue::Empty);
            let right = inputs
                .values
                .get(&(*b, sort_column.column))
                .cloned()
                .unwrap_or(SortValue::Empty);
            let ordering = compare_sort_values(&left, &right, sort_column.direction);
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        // Stable: equal keys stay in their original row order.
        a.cmp(b)
    });
    let mut row_map = BTreeMap::new();
    for (index, old_row) in order.into_iter().enumerate() {
        row_map.insert(old_row, first_data + index as u32);
    }
    Ok(SortPlan { row_map })
}

/// Plans a sort synchronously for in-memory callers such as tests.
pub(crate) fn plan_sort_sync(
    spreadsheet: &Spreadsheet,
    op: &EditOp,
) -> Result<SortPlan, EditError> {
    let EditOp::Sort {
        sheet,
        range,
        columns,
        heading_row,
        restore: None,
        ..
    } = op
    else {
        return Err(EditError("sort needs calculated results".to_owned()));
    };
    let sheet_index = spreadsheet
        .sheets
        .iter()
        .position(|entry| entry.name == *sheet)
        .ok_or_else(|| EditError(format!("sheet '{sheet}' not found")))?
        as u32;
    let engine = Engine::new(std::sync::Arc::new(spreadsheet.clone()), "UTC").map_err(|error| {
        EditError(format!(
            "Cannot sort: calculated results are not available ({}).",
            error.message()
        ))
    })?;
    let inputs = collect_sort_inputs(
        spreadsheet,
        &engine,
        sheet_index,
        sheet,
        *range,
        *heading_row,
        columns,
    )?;
    plan_sort(spreadsheet, sheet, *range, columns, *heading_row, &inputs)
}

fn spills_by_anchor(spills: &[(CellRef, CellRef)]) -> Vec<(CellRef, Vec<CellRef>)> {
    let mut grouped: BTreeMap<CellRef, Vec<CellRef>> = BTreeMap::new();
    for (cell, anchor) in spills {
        grouped.entry(*anchor).or_default().push(*cell);
    }
    grouped.into_iter().collect()
}

fn category(value: &SortValue) -> u8 {
    match value {
        SortValue::Number(_) => 0,
        SortValue::Text(_) => 1,
        SortValue::Bool(_) => 2,
        SortValue::Error(_) => 3,
        SortValue::Empty => 4,
    }
}

fn compare_sort_values(left: &SortValue, right: &SortValue, direction: SortDirection) -> Ordering {
    let (left_cat, right_cat) = (category(left), category(right));
    if left_cat == 4 || right_cat == 4 {
        // Empty cells stay last in both directions.
        return left_cat.cmp(&right_cat);
    }
    let base = if left_cat != right_cat {
        left_cat.cmp(&right_cat)
    } else {
        match (left, right) {
            (SortValue::Number(a), SortValue::Number(b)) => a.total_cmp(b),
            (SortValue::Text(a), SortValue::Text(b)) => compare_text(a, b),
            (SortValue::Bool(a), SortValue::Bool(b)) => a.cmp(b),
            (SortValue::Error(a), SortValue::Error(b)) => a.cmp(b),
            _ => Ordering::Equal,
        }
    };
    match direction {
        SortDirection::Asc => base,
        SortDirection::Desc => base.reverse(),
    }
}

fn fold_accent(ch: char) -> char {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'æ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' | 'ð' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'œ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        'ß' => 's',
        other => other,
    }
}

fn fold_text(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(fold_accent)
        .collect()
}

fn digit_run_end(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_ascii_digit() {
        index += 1;
    }
    index
}

fn compare_digit_runs(a: &[char], b: &[char]) -> Ordering {
    let a_trim = a.iter().skip_while(|ch| **ch == '0').collect::<Vec<_>>();
    let b_trim = b.iter().skip_while(|ch| **ch == '0').collect::<Vec<_>>();
    let length = a_trim.len().cmp(&b_trim.len());
    if length != Ordering::Equal {
        return length;
    }
    for (left, right) in a_trim.iter().zip(b_trim.iter()) {
        let ordering = left.cmp(right);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_text(a: &str, b: &str) -> Ordering {
    let folded_a: Vec<char> = fold_text(a).chars().collect();
    let folded_b: Vec<char> = fold_text(b).chars().collect();
    let mut ia = 0;
    let mut ib = 0;
    while ia < folded_a.len() && ib < folded_b.len() {
        let (ca, cb) = (folded_a[ia], folded_b[ib]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let end_a = digit_run_end(&folded_a, ia);
            let end_b = digit_run_end(&folded_b, ib);
            let ordering = compare_digit_runs(&folded_a[ia..end_a], &folded_b[ib..end_b]);
            if ordering != Ordering::Equal {
                return ordering;
            }
            ia = end_a;
            ib = end_b;
            continue;
        }
        let ordering = ca.cmp(&cb);
        if ordering != Ordering::Equal {
            return ordering;
        }
        ia += 1;
        ib += 1;
    }
    folded_a.len().cmp(&folded_b.len())
}

fn snapshot_sheet(sheet: &Sheet) -> SheetSnapshot {
    SheetSnapshot {
        name: sheet.name.clone(),
        cells: sheet.cells.clone(),
        column_widths: sheet.column_widths.clone(),
        frozen: sheet.frozen,
        formats: sheet.formats.clone(),
        conditional_formats: sheet.conditional_formats.clone(),
        kept_values: sheet.kept_values.clone(),
        charts: sheet.charts.clone(),
        preserved: sheet.preserved.clone(),
    }
}

fn rect_of_range(range: CellRange) -> (u32, u32, u32, u32) {
    (
        range.start.row,
        range.end.row,
        range.start.column,
        range.end.column,
    )
}

fn cells_in_range(sheet: &Sheet, range: CellRange) -> Vec<CellRef> {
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
}

/// Applies a Sort operation. Forward sorts need a planned row order; restore operations
/// put the earlier Sheet snapshot back and return the opposite snapshot for redo.
pub(crate) fn apply_sort(
    spreadsheet: &mut Spreadsheet,
    sheet_name: &str,
    range: CellRange,
    columns: &[SortColumn],
    heading_row: bool,
    restore: Option<&SortRestore>,
    plan: Option<&SortPlan>,
) -> Result<Vec<EditOp>, EditError> {
    let sheet_index = spreadsheet
        .sheets
        .iter()
        .position(|sheet| sheet.name == sheet_name)
        .ok_or_else(|| EditError(format!("sheet '{sheet_name}' not found")))?;
    let before = snapshot_sheet(&spreadsheet.sheets[sheet_index]);
    if let Some(restore) = restore {
        validate_sheet_snapshot(&restore.sheet, sheet_name)?;
        let current = spreadsheet.sheets[sheet_index].clone();
        let mut cells = current.cells.clone();
        cells.retain(|cell, _| !range.contains(*cell));
        for (cell, value) in &restore.sheet.cells {
            if range.contains(*cell) {
                cells.insert(*cell, value.clone());
            }
        }
        let mut kept_values = current.kept_values.clone();
        kept_values.retain(|cell, _| !range.contains(*cell));
        for (cell, text) in &restore.sheet.kept_values {
            if range.contains(*cell) {
                kept_values.insert(*cell, text.clone());
            }
        }
        let formats = if let Some(after) = &restore.after_formats {
            super::restored_formats(&restore.sheet.formats, after, &current.formats)
        } else {
            restore.sheet.formats.clone()
        };
        spreadsheet.sheets[sheet_index] = Sheet {
            name: current.name.clone(),
            cells,
            column_widths: current.column_widths.clone(),
            frozen: current.frozen,
            formats: formats.clone(),
            conditional_formats: current.conditional_formats.clone(),
            kept_values,
            charts: restore.sheet.charts.clone(),
            preserved: restore.sheet.preserved.clone(),
        };
        let reverse = EditOp::Sort {
            sheet: sheet_name.to_owned(),
            range,
            columns: columns.to_vec(),
            heading_row,
            restore: Some(Box::new(SortRestore {
                sheet: before,
                after_formats: Some(formats),
            })),
        };
        return Ok(vec![reverse]);
    }
    let Some(plan) = plan else {
        return Err(EditError(
            "sort needs calculated results from the same revision".to_owned(),
        ));
    };
    let working = spreadsheet.sheets[sheet_index].clone();
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    let data_range = CellRange {
        start: CellRef::new(first_data, range.start.column),
        end: CellRef::new(range.end.row, range.end.column),
    };
    let sort_map = SortReferenceMap {
        sheet: sheet_name,
        range,
        heading_row,
        row_map: &plan.row_map,
    };

    let mut cells = working.cells.clone();
    let mut kept_values = working.kept_values.clone();
    for cell in cells_in_range(&working, data_range) {
        cells.remove(&cell);
        kept_values.remove(&cell);
    }
    let original_cells: Vec<(CellRef, CellValue)> = working
        .cells
        .iter()
        .filter(|(cell, _)| data_range.contains(**cell))
        .map(|(cell, value)| (*cell, value.clone()))
        .collect();
    for (cell, value) in original_cells {
        let new_row = plan.row_map.get(&cell.row).copied().unwrap_or(cell.row);
        let target = CellRef::new(new_row, cell.column);
        let value = match value {
            CellValue::Formula(text) => {
                CellValue::Formula(rewrite_sorted_formula(sheet_name, cell, &text, &sort_map)?)
            }
            other => other,
        };
        cells.insert(target, value);
    }
    let original_kept: Vec<(CellRef, String)> = working
        .kept_values
        .iter()
        .filter(|(cell, _)| data_range.contains(**cell))
        .map(|(cell, text)| (*cell, text.clone()))
        .collect();
    for (cell, text) in original_kept {
        let new_row = plan.row_map.get(&cell.row).copied().unwrap_or(cell.row);
        let target = CellRef::new(new_row, cell.column);
        let rewritten = rewrite_formula_for_sort(&text, sheet_name, cell.row, &sort_map)
            .map_err(|reason| {
                EditError(format!(
                    "Cannot sort: {sheet_name}!{} has a Kept Value that {reason}.",
                    cell.to_a1()
                ))
            })?
            .text;
        kept_values.insert(target, rewritten);
    }

    let new_formats =
        move_formats_through_sort(&working.formats, range, heading_row, &plan.row_map);
    let mut preserved = working.preserved.clone();
    move_preserved_through_sort(
        &mut preserved,
        range,
        heading_row,
        &plan.row_map,
        &working.formats,
        &new_formats,
    );
    let after_formats = new_formats.clone();
    spreadsheet.sheets[sheet_index] = Sheet {
        name: working.name,
        cells,
        column_widths: working.column_widths,
        frozen: working.frozen,
        formats: new_formats,
        conditional_formats: working.conditional_formats,
        kept_values,
        charts: working.charts,
        preserved,
    };
    Ok(vec![EditOp::Sort {
        sheet: sheet_name.to_owned(),
        range,
        columns: columns.to_vec(),
        heading_row,
        restore: Some(Box::new(SortRestore {
            sheet: before,
            after_formats: Some(after_formats),
        })),
    }])
}

fn rewrite_sorted_formula(
    sheet_name: &str,
    cell: CellRef,
    text: &str,
    sort_map: &SortReferenceMap<'_>,
) -> Result<String, EditError> {
    rewrite_formula_for_sort(text, sheet_name, cell.row, sort_map)
        .map(|outcome| outcome.text)
        .map_err(|reason| {
            EditError(format!(
                "Cannot sort: {sheet_name}!{} has a formula that {reason}.",
                cell.to_a1()
            ))
        })
}

fn split_rect_outside(
    outer: (u32, u32, u32, u32),
    inner: (u32, u32, u32, u32),
) -> Vec<(u32, u32, u32, u32)> {
    let (r1, r2, c1, c2) = outer;
    let (ir1, ir2, ic1, ic2) = inner;
    let mut out = Vec::new();
    if r1 < ir1 {
        out.push((r1, ir1 - 1, c1, c2));
    }
    if ir2 < r2 {
        out.push((ir2 + 1, r2, c1, c2));
    }
    if c1 < ic1 {
        out.push((ir1, ir2, c1, ic1 - 1));
    }
    if ic2 < c2 {
        out.push((ir1, ir2, ic2 + 1, c2));
    }
    out
}

fn cells_target(r1: u32, r2: u32, c1: u32, c2: u32) -> FormatRange {
    FormatRange::Cells(CellRange {
        start: CellRef::new(r1, c1),
        end: CellRef::new(r2, c2),
    })
}

/// Maps mapped row pieces into runs of consecutive destination rows.
fn map_rows_to_runs(rows: &[u32], row_map: &BTreeMap<u32, u32>) -> Vec<(u32, u32)> {
    let mut destinations: Vec<u32> = rows
        .iter()
        .filter_map(|row| row_map.get(row).copied())
        .collect();
    destinations.sort_unstable();
    destinations.dedup();
    let mut runs = Vec::new();
    let mut iter = destinations.into_iter();
    let Some(first) = iter.next() else {
        return runs;
    };
    let mut start = first;
    let mut last = first;
    for row in iter {
        if row == last.saturating_add(1) {
            last = row;
        } else {
            runs.push((start, last));
            start = row;
            last = row;
        }
    }
    runs.push((start, last));
    runs
}

fn move_formats_through_sort(
    formats: &[FormatRule],
    range: CellRange,
    heading_row: bool,
    row_map: &BTreeMap<u32, u32>,
) -> Vec<FormatRule> {
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    let data_rows = first_data..=range.end.row;
    let mut out = Vec::with_capacity(formats.len());
    for rule in formats {
        match &rule.target {
            FormatRange::Columns { .. } => out.push(rule.clone()),
            FormatRange::Rows { from, to } => {
                let low = (*from).max(first_data);
                let high = (*to).min(range.end.row);
                if low > high {
                    out.push(rule.clone());
                    continue;
                }
                if *from < low {
                    out.push(FormatRule {
                        target: FormatRange::Rows {
                            from: *from,
                            to: low - 1,
                        },
                        format: rule.format.clone(),
                    });
                }
                let rows: Vec<u32> = (low..=high).collect();
                for (start, end) in map_rows_to_runs(&rows, row_map) {
                    out.push(FormatRule {
                        target: FormatRange::Rows {
                            from: start,
                            to: end,
                        },
                        format: rule.format.clone(),
                    });
                }
                if high < *to {
                    out.push(FormatRule {
                        target: FormatRange::Rows {
                            from: high + 1,
                            to: *to,
                        },
                        format: rule.format.clone(),
                    });
                }
            }
            FormatRange::Cells(cells) => {
                let (r1, r2, c1, c2) = rect_of_range(*cells);
                let ir1 = r1.max(first_data);
                let ir2 = r2.min(range.end.row);
                let ic1 = c1.max(range.start.column);
                let ic2 = c2.min(range.end.column);
                if ir1 > ir2 || ic1 > ic2 {
                    out.push(rule.clone());
                    continue;
                }
                for (pr1, pr2, pc1, pc2) in
                    split_rect_outside((r1, r2, c1, c2), (ir1, ir2, ic1, ic2))
                {
                    out.push(FormatRule {
                        target: cells_target(pr1, pr2, pc1, pc2),
                        format: rule.format.clone(),
                    });
                }
                let rows: Vec<u32> = (ir1..=ir2).collect();
                for (start, end) in map_rows_to_runs(&rows, row_map) {
                    out.push(FormatRule {
                        target: cells_target(start, end, ic1, ic2),
                        format: rule.format.clone(),
                    });
                }
            }
        }
    }
    let _ = data_rows;
    out
}

fn move_preserved_through_sort(
    preserved: &mut [PreservedLine],
    range: CellRange,
    heading_row: bool,
    row_map: &BTreeMap<u32, u32>,
    old_formats: &[FormatRule],
    new_formats: &[FormatRule],
) {
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    let mut end_index: Vec<Option<usize>> = vec![None; old_formats.len()];
    let mut new_cursor = 0usize;
    for (old_index, old_rule) in old_formats.iter().enumerate() {
        let expected = rule_piece_count(old_rule, range, first_data, row_map);
        if expected == 0 {
            continue;
        }
        if new_cursor + expected <= new_formats.len() {
            end_index[old_index] = Some(new_cursor + expected - 1);
        }
        new_cursor += expected;
    }
    for line in preserved {
        line.anchor = match &line.anchor {
            ExtraAnchor::BeforeRow(row) if row_map.contains_key(row) => {
                ExtraAnchor::BeforeRow(*row_map.get(row).expect("checked"))
            }
            ExtraAnchor::AfterKept(cell)
                if cell.column >= range.start.column
                    && cell.column <= range.end.column
                    && row_map.contains_key(&cell.row) =>
            {
                ExtraAnchor::AfterKept(CellRef::new(
                    *row_map.get(&cell.row).expect("checked"),
                    cell.column,
                ))
            }
            ExtraAnchor::AfterFormat(index) => match end_index.get(*index).copied().flatten() {
                Some(new_index) => ExtraAnchor::AfterFormat(new_index),
                None => ExtraAnchor::AfterFormat((*index).min(new_formats.len().saturating_sub(1))),
            },
            other => other.clone(),
        };
    }
}

fn rule_piece_count(
    rule: &FormatRule,
    range: CellRange,
    first_data: u32,
    row_map: &BTreeMap<u32, u32>,
) -> usize {
    match &rule.target {
        FormatRange::Columns { .. } => 1,
        FormatRange::Rows { from, to } => {
            let low = (*from).max(first_data);
            let high = (*to).min(range.end.row);
            if low > high {
                return 1;
            }
            let mut count = 0;
            if *from < low {
                count += 1;
            }
            let rows: Vec<u32> = (low..=high).collect();
            count += map_rows_to_runs(&rows, row_map).len();
            if high < *to {
                count += 1;
            }
            count
        }
        FormatRange::Cells(cells) => {
            let (r1, r2, c1, c2) = rect_of_range(*cells);
            let ir1 = r1.max(first_data);
            let ir2 = r2.min(range.end.row);
            let ic1 = c1.max(range.start.column);
            let ic2 = c2.min(range.end.column);
            if ir1 > ir2 || ic1 > ic2 {
                return 1;
            }
            let outside = split_rect_outside((r1, r2, c1, c2), (ir1, ir2, ic1, ic2)).len();
            let rows: Vec<u32> = (ir1..=ir2).collect();
            outside + map_rows_to_runs(&rows, row_map).len()
        }
    }
}
