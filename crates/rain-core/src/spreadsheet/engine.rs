//! Private IronCalc wrapper for calculating Spreadsheets.
//!
//! IronCalc types never leave this module. The wrapper is shaped for the
//! server to keep a calculated Spreadsheet loaded, change cells, recalculate,
//! and list which results changed.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

use chrono::Timelike;
use ironcalc_base::Model;
use ironcalc_base::cell::CellValue as IronValue;
use ironcalc_base::expressions::types::Area;
use ironcalc_base::formatter::dates::date_to_serial;
use ironcalc_base::language::get_default_language;
use ironcalc_base::types::{
    Cell as IronCell, CellType as IronCellType, DateSystem, Style as IronStyle,
};

use super::{CellRange, CellRef, CellValue, CellValueType, Sheet, Spreadsheet, SpreadsheetDate};

/// Maximum formula length Rain passes to the engine (Excel's limit).
const MAX_FORMULA_LENGTH: usize = 8_192;
/// Maximum nesting Rain passes to the engine (Excel's limit).
const MAX_FORMULA_DEPTH: usize = 64;
/// Bound operator chains so parser/evaluator recursion cannot exhaust the stack.
const MAX_FORMULA_OPERATORS: usize = 256;
/// Placeholder formula used for a formula Rain rejects before parsing.
const ERROR_FORMULA: &str = "=1+";

/// A formula engine failure contained so it can be reported as a Spreadsheet problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EngineError {
    /// The engine panicked; the message is the panic payload when it was text.
    Panicked(String),
    /// The engine rejected an operation.
    Failed(String),
}

impl EngineError {
    /// Human-readable problem line for the Spreadsheet.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Panicked(message) => format!("formula engine failed: {message}"),
            Self::Failed(message) => format!("formula engine error: {message}"),
        }
    }
}

/// One cell's calculated result, free of engine types.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EngineResult {
    /// Value as displayed under the cell's number format.
    pub(crate) displayed: String,
    /// Type of the displayed result.
    pub(crate) value_type: CellValueType,
    /// Error code, when the result is an error.
    pub(crate) error: Option<String>,
    /// Calculated value used for spilled cells, which have no stored contents.
    pub(crate) value: CellValue,
    /// True when the engine placed a spilled result at this cell.
    pub(crate) spilled: bool,
}

impl EngineResult {
    fn empty() -> Self {
        Self {
            displayed: String::new(),
            value_type: CellValueType::Empty,
            error: None,
            value: CellValue::Text(String::new()),
            spilled: false,
        }
    }
}

/// One result that changed after recalculation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChangedCell {
    /// Sheet name containing the cell.
    pub(crate) sheet: String,
    /// Cell address.
    pub(crate) cell: CellRef,
    /// New result.
    pub(crate) result: EngineResult,
}

/// A loaded Spreadsheet calculation.
pub(crate) struct Engine {
    model: Model<'static>,
    sheet_names: Vec<String>,
    volatile_cells: HashSet<(u32, i32, i32)>,
    baseline: BTreeMap<(u32, i32, i32), EngineResult>,
}

impl Engine {
    /// Builds and evaluates a calculation from a Spreadsheet.
    pub(crate) fn new(spreadsheet: &Spreadsheet) -> Result<Self, EngineError> {
        guarded(|| {
            let mut engine = build(spreadsheet)?;
            engine.model.evaluate();
            engine.baseline = snapshot_results(&engine.model, engine.sheet_names.len())?;
            Ok(engine)
        })
    }

    /// Returns true when the workbook contains a volatile formula.
    pub(crate) fn has_volatile(&self) -> bool {
        !self.volatile_cells.is_empty()
    }

    /// Changes one cell in the calculation without recalculating yet.
    #[allow(dead_code)] // Edit batches use this in #27; the wrapper is shaped now.
    pub(crate) fn set_cell(
        &mut self,
        sheet: &str,
        cell: CellRef,
        value: &CellValue,
    ) -> Result<(), EngineError> {
        guarded(|| {
            let index = self.sheet_index(sheet)?;
            apply_value(&mut self.model, index, cell, value)?;
            let key = (index, cell.row as i32, cell.column as i32);
            self.volatile_cells.remove(&key);
            if let CellValue::Formula(text) = value
                && validate_formula(text)
                && contains_volatile(text)
            {
                self.volatile_cells.insert(key);
            }
            Ok(())
        })
    }

    /// Clears one cell in the calculation without recalculating yet.
    #[allow(dead_code)] // Edit batches use this in #27; the wrapper is shaped now.
    pub(crate) fn clear_cell(&mut self, sheet: &str, cell: CellRef) -> Result<(), EngineError> {
        guarded(|| {
            let index = self.sheet_index(sheet)?;
            let area = Area {
                sheet: index,
                row: cell.row as i32,
                column: cell.column as i32,
                width: 1,
                height: 1,
            };
            self.model.range_clear_all(&area)?;
            self.volatile_cells
                .remove(&(index, cell.row as i32, cell.column as i32));
            Ok(())
        })
    }

    /// Recalculates every formula and lists the cells whose results changed.
    pub(crate) fn recalculate(&mut self) -> Result<Vec<ChangedCell>, EngineError> {
        guarded(|| {
            self.model.evaluate();
            let new_snapshot = snapshot_results(&self.model, self.sheet_names.len())?;
            let mut changed = Vec::new();
            for (key, result) in &new_snapshot {
                if self.baseline.get(key) != Some(result)
                    && let Some(item) = changed_cell(&self.sheet_names, *key, result.clone())
                {
                    changed.push(item);
                }
            }
            for (key, old) in &self.baseline {
                if !new_snapshot.contains_key(key)
                    && old.value_type != CellValueType::Empty
                    && let Some(item) = changed_cell(&self.sheet_names, *key, EngineResult::empty())
                {
                    changed.push(item);
                }
            }
            changed.sort_by(|a, b| {
                (a.sheet.as_str(), a.cell.row, a.cell.column).cmp(&(
                    b.sheet.as_str(),
                    b.cell.row,
                    b.cell.column,
                ))
            });
            self.baseline = new_snapshot;
            Ok(changed)
        })
    }

    #[allow(dead_code)] // Used by the cell-edit methods above.
    fn sheet_index(&self, sheet: &str) -> Result<u32, String> {
        self.sheet_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(sheet))
            .map(|index| index as u32)
            .ok_or_else(|| format!("sheet '{sheet}' not found"))
    }

    /// Cells with stored values, formulas, or spilled results inside `range`.
    pub(super) fn occupied_cells(
        &self,
        sheet_index: u32,
        range: CellRange,
    ) -> Result<Vec<CellRef>, String> {
        let worksheet = self.model.workbook.worksheet(sheet_index)?;
        let mut cells = Vec::new();
        for (row, column, cell) in worksheet.sheet_data.cells() {
            if matches!(&*cell, IronCell::EmptyCell { .. }) || row < 1 || column < 1 {
                continue;
            }
            let cell_ref = CellRef::new(row as u32, column as u32);
            if range.contains(cell_ref) {
                cells.push(cell_ref);
            }
        }
        Ok(cells)
    }

    /// Bounding range of every cell the engine holds, including spilled results.
    pub(super) fn used_range(&self, sheet_index: u32) -> Result<Option<CellRange>, String> {
        let worksheet = self.model.workbook.worksheet(sheet_index)?;
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for (row, column, cell) in worksheet.sheet_data.cells() {
            if matches!(&*cell, IronCell::EmptyCell { .. }) || row < 1 || column < 1 {
                continue;
            }
            let row = row as u32;
            let column = column as u32;
            bounds = Some(match bounds {
                None => (row, row, column, column),
                Some((min_r, max_r, min_c, max_c)) => (
                    min_r.min(row),
                    max_r.max(row),
                    min_c.min(column),
                    max_c.max(column),
                ),
            });
        }
        let Some((min_row, max_row, min_col, max_col)) = bounds else {
            return Ok(None);
        };
        Ok(Some(CellRange {
            start: CellRef::new(min_row, min_col),
            end: CellRef::new(max_row, max_col),
        }))
    }

    /// Calculated result at one cell, or `None` for an empty engine cell.
    pub(super) fn result_at(
        &self,
        sheet_index: u32,
        cell: CellRef,
    ) -> Result<Option<EngineResult>, String> {
        read_engine_cell(
            &self.model,
            sheet_index,
            cell.row as i32,
            cell.column as i32,
        )
    }
}

/// Converts a Spreadsheet date to an Excel 1900 serial when the numbering can
/// hold it. Dates before 1900 or after 9999 have no serial.
pub(super) fn spreadsheet_date_serial(date: SpreadsheetDate) -> Option<f64> {
    let serial = date_to_serial(date.date, DateSystem::Excel1900).ok()? as f64;
    let fraction = date.time.map_or(0.0, |time| {
        let seconds = f64::from(time.num_seconds_from_midnight())
            + f64::from(time.nanosecond()) / 1_000_000_000.0;
        seconds / 86_400.0
    });
    let value = serial + fraction;
    value.is_finite().then_some(value)
}

fn build(spreadsheet: &Spreadsheet) -> Result<Engine, String> {
    let mut model = Model::new_empty("Rain", "en", "UTC", "en")?;
    model.workbook.settings.date_system = DateSystem::Excel1900;

    let mut sheet_names = Vec::with_capacity(spreadsheet.sheets.len());
    for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
        if index == 0 {
            model.rename_sheet_by_index(0, &sheet.name)?;
        } else {
            model.add_sheet(&sheet.name)?;
        }
        sheet_names.push(sheet.name.clone());
    }

    let mut volatile_cells = HashSet::new();
    for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
        populate_sheet(&mut model, sheet, index as u32, &mut volatile_cells)?;
    }

    Ok(Engine {
        model,
        sheet_names,
        volatile_cells,
        baseline: BTreeMap::new(),
    })
}

fn populate_sheet(
    model: &mut Model<'static>,
    sheet: &Sheet,
    sheet_index: u32,
    volatile_cells: &mut HashSet<(u32, i32, i32)>,
) -> Result<(), String> {
    let keys: BTreeSet<CellRef> = sheet
        .cells
        .keys()
        .chain(sheet.kept_values.keys())
        .copied()
        .collect();
    for cell in keys {
        let resolved = sheet.cell_format(cell);
        let kept = sheet.kept_values.contains_key(&cell);
        let stored = sheet.cells.get(&cell);
        let mut wrote = false;
        if kept {
            if let Some(value) = stored
                && !matches!(value, CellValue::Formula(_))
            {
                apply_value(model, sheet_index, cell, value)?;
                wrote = true;
            }
        } else if let Some(value) = stored {
            apply_value(model, sheet_index, cell, value)?;
            wrote = true;
            if let CellValue::Formula(text) = value
                && validate_formula(text)
                && contains_volatile(text)
            {
                volatile_cells.insert((sheet_index, cell.row as i32, cell.column as i32));
            }
        }
        if wrote && let Some(number_format) = resolved.number_format {
            apply_number_format(model, sheet_index, cell, &number_format)?;
        }
    }
    Ok(())
}

fn apply_value(
    model: &mut Model<'static>,
    sheet_index: u32,
    cell: CellRef,
    value: &CellValue,
) -> Result<(), String> {
    let row = i32::try_from(cell.row).map_err(|_| "invalid cell row".to_owned())?;
    let column = i32::try_from(cell.column).map_err(|_| "invalid cell column".to_owned())?;
    match value {
        CellValue::Text(text) => model.update_cell_with_text(sheet_index, row, column, text),
        CellValue::Number(number) => {
            model.update_cell_with_number(sheet_index, row, column, *number)
        }
        CellValue::Bool(value) => model.update_cell_with_bool(sheet_index, row, column, *value),
        CellValue::Date(date) => match spreadsheet_date_serial(*date) {
            Some(serial) => model.update_cell_with_number(sheet_index, row, column, serial),
            // Excel numbering cannot address this date. The cell displays ISO from
            // the model, while formulas see #NUM! rather than a coerced 0.
            None => model.update_cell_with_formula(sheet_index, row, column, "=#NUM!".to_owned()),
        },
        CellValue::Formula(text) => {
            let formula = if validate_formula(text) {
                text.clone()
            } else {
                ERROR_FORMULA.to_owned()
            };
            match model.update_cell_with_formula(sheet_index, row, column, formula) {
                Ok(()) => Ok(()),
                Err(_) => model.update_cell_with_formula(
                    sheet_index,
                    row,
                    column,
                    ERROR_FORMULA.to_owned(),
                ),
            }
        }
    }
}

fn apply_number_format(
    model: &mut Model<'static>,
    sheet_index: u32,
    cell: CellRef,
    number_format: &str,
) -> Result<(), String> {
    let row = i32::try_from(cell.row).map_err(|_| "invalid cell row".to_owned())?;
    let column = i32::try_from(cell.column).map_err(|_| "invalid cell column".to_owned())?;
    let mut style: IronStyle = model.get_style_for_cell(sheet_index, row, column)?;
    style.num_fmt = number_format.to_owned();
    model.set_cell_style(sheet_index, row, column, &style)
}

fn read_engine_cell(
    model: &Model<'static>,
    sheet_index: u32,
    row: i32,
    column: i32,
) -> Result<Option<EngineResult>, String> {
    let Some(cell) = model.workbook.worksheet(sheet_index)?.cell(row, column) else {
        return Ok(None);
    };
    if matches!(&*cell, IronCell::EmptyCell { .. }) {
        return Ok(None);
    }
    let spilled = matches!(&*cell, IronCell::SpillCell { .. });
    let cell_type = model.get_cell_type(sheet_index, row, column)?;
    let value = model.get_cell_value_by_index(sheet_index, row, column)?;
    let formatted = model.get_formatted_cell_value(sheet_index, row, column)?;
    let is_error = matches!(cell_type, IronCellType::ErrorValue);
    let (value_type, error, stored_value) = match value {
        IronValue::None => (CellValueType::Empty, None, CellValue::Text(String::new())),
        IronValue::Number(number) => (CellValueType::Number, None, CellValue::Number(number)),
        IronValue::Boolean(value) => (CellValueType::Boolean, None, CellValue::Bool(value)),
        IronValue::String(text) => {
            if is_error {
                (
                    CellValueType::Error,
                    Some(formatted.clone()),
                    CellValue::Text(text),
                )
            } else {
                (CellValueType::Text, None, CellValue::Text(text))
            }
        }
    };
    Ok(Some(EngineResult {
        displayed: formatted,
        value_type,
        error,
        value: stored_value,
        spilled,
    }))
}

fn snapshot_results(
    model: &Model<'static>,
    sheet_count: usize,
) -> Result<BTreeMap<(u32, i32, i32), EngineResult>, String> {
    let mut snapshot = BTreeMap::new();
    for sheet_index in 0..sheet_count {
        let worksheet = model.workbook.worksheet(sheet_index as u32)?;
        for (row, column, cell) in worksheet.sheet_data.cells() {
            if matches!(&*cell, IronCell::EmptyCell { .. }) || row < 1 || column < 1 {
                continue;
            }
            if let Some(result) = read_engine_cell(model, sheet_index as u32, row, column)? {
                snapshot.insert((sheet_index as u32, row, column), result);
            }
        }
    }
    Ok(snapshot)
}

fn changed_cell(
    sheet_names: &[String],
    key: (u32, i32, i32),
    result: EngineResult,
) -> Option<ChangedCell> {
    let sheet = sheet_names.get(key.0 as usize)?.clone();
    if key.1 < 1 || key.2 < 1 {
        return None;
    }
    Some(ChangedCell {
        sheet,
        cell: CellRef::new(key.1 as u32, key.2 as u32),
        result,
    })
}

pub(super) fn guarded<T>(operation: impl FnOnce() -> Result<T, String>) -> Result<T, EngineError> {
    match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(message)) => Err(EngineError::Failed(message)),
        Err(payload) => Err(EngineError::Panicked(panic_message(&*payload))),
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_owned()
    }
}

fn validate_formula(text: &str) -> bool {
    if !text.starts_with('=') || text.chars().count() > MAX_FORMULA_LENGTH {
        return false;
    }
    if max_nesting_depth(text) > MAX_FORMULA_DEPTH {
        return false;
    }
    if operator_count(text) > MAX_FORMULA_OPERATORS {
        return false;
    }
    if !has_identifier(text, "LAMBDA") {
        return true;
    }
    let language = get_default_language();
    let mut found = None;
    scan_identifiers(text, |name, followed_by_call| {
        if followed_by_call && language.functions.lookup(name).is_none() {
            found = Some(());
            return true;
        }
        false
    });
    found.is_none()
}

fn operator_count(text: &str) -> usize {
    let mut count = 0usize;
    let mut state = ScanState::Code;
    let mut chars = text.chars().peekable();
    let mut index = 0usize;
    while let Some(ch) = chars.next() {
        if index == 0 && ch == '=' {
            index += 1;
            continue;
        }
        index += 1;
        match state {
            ScanState::Code => match ch {
                '"' => state = ScanState::DoubleQuoted,
                '\'' => state = ScanState::SingleQuoted,
                '+' | '-' | '*' | '/' | '^' | '&' | '=' | '<' | '>' | ',' | ';' | '%' | '@' => {
                    count += 1
                }
                _ => {}
            },
            ScanState::DoubleQuoted => {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        index += 1;
                    } else {
                        state = ScanState::Code;
                    }
                }
            }
            ScanState::SingleQuoted => {
                if ch == '\'' {
                    if chars.peek() == Some(&'\'') {
                        chars.next();
                        index += 1;
                    } else {
                        state = ScanState::Code;
                    }
                }
            }
        }
    }
    count
}

fn max_nesting_depth(text: &str) -> usize {
    let mut depth: isize = 0;
    let mut max_depth = 0usize;
    let mut state = ScanState::Code;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match state {
            ScanState::Code => match ch {
                '"' => state = ScanState::DoubleQuoted,
                '\'' => state = ScanState::SingleQuoted,
                '(' | '{' | '[' => {
                    depth += 1;
                    if depth > 0 {
                        max_depth = max_depth.max(depth as usize);
                    }
                }
                ')' | '}' | ']' => depth -= 1,
                _ => {}
            },
            ScanState::DoubleQuoted => {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                    } else {
                        state = ScanState::Code;
                    }
                }
            }
            ScanState::SingleQuoted => {
                if ch == '\'' {
                    if chars.peek() == Some(&'\'') {
                        chars.next();
                    } else {
                        state = ScanState::Code;
                    }
                }
            }
        }
    }
    max_depth
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Code,
    DoubleQuoted,
    SingleQuoted,
}

fn has_identifier(text: &str, wanted: &str) -> bool {
    let mut found = false;
    scan_identifiers(text, |name, _| {
        if name.eq_ignore_ascii_case(wanted) {
            found = true;
            return true;
        }
        false
    });
    found
}

fn contains_volatile(text: &str) -> bool {
    const VOLATILE: [&str; 5] = ["NOW", "TODAY", "RAND", "RANDBETWEEN", "RANDARRAY"];
    let mut found = false;
    scan_identifiers(text, |name, followed_by_call| {
        if followed_by_call
            && VOLATILE
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        {
            found = true;
            return true;
        }
        false
    });
    found
}

/// Scans identifiers outside quoted strings. The callback receives the
/// identifier and whether whitespace and `(` follow it; returning true stops.
fn scan_identifiers(text: &str, mut visit: impl FnMut(&str, bool) -> bool) {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    let mut state = ScanState::Code;
    while index < chars.len() {
        let ch = chars[index];
        match state {
            ScanState::Code => {
                if ch == '"' {
                    state = ScanState::DoubleQuoted;
                    index += 1;
                } else if ch == '\'' {
                    state = ScanState::SingleQuoted;
                    index += 1;
                } else if ch.is_ascii_alphabetic() || ch == '_' {
                    let start = index;
                    index += 1;
                    while index < chars.len()
                        && (chars[index].is_ascii_alphanumeric()
                            || chars[index] == '_'
                            || chars[index] == '.')
                    {
                        index += 1;
                    }
                    let name: String = chars[start..index].iter().collect();
                    let mut look = index;
                    while look < chars.len() && chars[look].is_whitespace() {
                        look += 1;
                    }
                    let followed_by_call = look < chars.len() && chars[look] == '(';
                    if visit(&name, followed_by_call) {
                        return;
                    }
                } else {
                    index += 1;
                }
            }
            ScanState::DoubleQuoted => {
                if ch == '"' {
                    if index + 1 < chars.len() && chars[index + 1] == '"' {
                        index += 2;
                    } else {
                        state = ScanState::Code;
                        index += 1;
                    }
                } else {
                    index += 1;
                }
            }
            ScanState::SingleQuoted => {
                if ch == '\'' {
                    if index + 1 < chars.len() && chars[index + 1] == '\'' {
                        index += 2;
                    } else {
                        state = ScanState::Code;
                        index += 1;
                    }
                } else {
                    index += 1;
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::spreadsheet::{CellValue, Sheet, Spreadsheet};

    fn cell(a1: &str) -> CellRef {
        CellRef::parse_a1(a1).expect("test address")
    }

    #[test]
    fn applies_cell_changes_and_lists_changed_results() {
        let mut sheet = Sheet::new("Sheet1");
        sheet.cells.insert(cell("A1"), CellValue::Number(1.0));
        sheet.cells.insert(cell("A2"), CellValue::Number(2.0));
        sheet
            .cells
            .insert(cell("B1"), CellValue::Formula("=SUM(A1:A2)".into()));
        let spreadsheet = Spreadsheet::new(vec![sheet]);
        let mut engine = Engine::new(&spreadsheet).expect("engine builds");
        assert_eq!(
            engine
                .result_at(0, cell("B1"))
                .expect("query")
                .expect("result")
                .displayed,
            "3"
        );

        engine
            .set_cell("Sheet1", cell("A1"), &CellValue::Number(10.0))
            .expect("set cell");
        let changed = engine.recalculate().expect("recalculate");
        let a1 = changed
            .iter()
            .find(|change| change.cell == cell("A1"))
            .expect("A1 changed");
        assert_eq!(a1.sheet, "Sheet1");
        assert_eq!(a1.result.displayed, "10");
        let b1 = changed
            .iter()
            .find(|change| change.cell == cell("B1"))
            .expect("B1 changed");
        assert_eq!(b1.result.displayed, "12");

        engine.clear_cell("Sheet1", cell("A1")).expect("clear cell");
        let changed = engine.recalculate().expect("recalculate after clear");
        let b1 = changed
            .iter()
            .find(|change| change.cell == cell("B1"))
            .expect("B1 changed after clear");
        assert_eq!(b1.result.displayed, "2");
        let a1 = changed
            .iter()
            .find(|change| change.cell == cell("A1"))
            .expect("cleared A1 reported");
        assert_eq!(a1.result.value_type, CellValueType::Empty);

        engine
            .set_cell(
                "Sheet1",
                cell("D1"),
                &CellValue::Formula("=TEXT(LAMBDA(x,x),\"0\")".into()),
            )
            .expect("set panic formula");
        let error = engine.recalculate().expect_err("panic is contained");
        assert!(matches!(error, EngineError::Panicked(_)), "{error:?}");
    }

    #[test]
    #[ignore = "timing benchmark; run with --ignored --release --nocapture"]
    fn benchmarks_100_000_formula_recalculation() {
        let rows = 100_000u32;
        let mut sheet = Sheet::new("Bench");
        sheet
            .cells
            .insert(cell("A1"), CellValue::Formula("=1".into()));
        for row in 2..=rows {
            sheet.cells.insert(
                CellRef::new(row, 1),
                CellValue::Formula(format!("=A{}+1", row - 1)),
            );
        }
        let spreadsheet = Spreadsheet::new(vec![sheet]);
        let mut engine = Engine::new(&spreadsheet).expect("engine builds");
        engine
            .set_cell("Bench", cell("A1"), &CellValue::Number(2.0))
            .expect("set A1");
        let started = std::time::Instant::now();
        let changed = engine.recalculate().expect("recalculate");
        let wrapper_elapsed = started.elapsed();
        assert_eq!(changed.len(), rows as usize);

        engine
            .set_cell("Bench", cell("A1"), &CellValue::Number(3.0))
            .expect("set A1 again");
        let started = std::time::Instant::now();
        engine.model.evaluate();
        let pure_elapsed = started.elapsed();
        eprintln!(
            "100,000 formulas: wrapper recalculate {wrapper_elapsed:?}, pure engine evaluate {pure_elapsed:?}"
        );
    }
}
