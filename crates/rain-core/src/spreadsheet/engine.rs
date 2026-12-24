//! Private IronCalc wrapper for calculating Spreadsheets.
//!
//! IronCalc types never leave this module. The wrapper is shaped for the
//! server to keep a calculated Spreadsheet loaded, change cells, recalculate,
//! and list which results changed.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use chrono::Timelike;
use ironcalc_base::Model;
use ironcalc_base::cell::CellValue as IronValue;
use ironcalc_base::expressions::parser::{Node, Parser, new_parser_english};
use ironcalc_base::expressions::token::{OpSum, OpUnary};
use ironcalc_base::expressions::types::{Area, CellReferenceRC};
use ironcalc_base::formatter::dates::{date_to_serial, serial_to_ymd};
use ironcalc_base::language::get_default_language;
use ironcalc_base::number_format::format_number as iron_format_number;
use ironcalc_base::types::{
    Cell as IronCell, CellType as IronCellType, DateSystem, Style as IronStyle,
};

use super::{CellRange, CellRef, CellValue, CellValueType, Sheet, Spreadsheet, SpreadsheetDate};

/// Maximum formula length Rain passes to the engine (Excel's limit).
const MAX_FORMULA_LENGTH: usize = 8_192;
/// Maximum nesting Rain passes to the engine (Excel's limit).
const MAX_FORMULA_DEPTH: usize = 64;
/// An unsafe function iterating a written range larger than this is refused.
const MAX_ITERATED_RANGE_CELLS: u128 = 1_000_000;
/// Functions that clip whole rows/columns to the used area or index directly.
const SAFE_RANGE_FUNCTIONS: &[&str] = &[
    "Sum",
    "Count",
    "Counta",
    "Average",
    "Min",
    "Max",
    "Sumif",
    "Sumifs",
    "Countif",
    "Countifs",
    "Averageif",
    "Averageifs",
    "Maxifs",
    "Minifs",
    "Index",
    "Vlookup",
    "Hlookup",
    "Xlookup",
    "Xmatch",
    "Match",
    "Lookup",
];
/// Control functions that choose or wrap values without visiting every cell of a range.
const NON_ITERATING_FUNCTIONS: &[&str] = &[
    "If", "Iferror", "Ifna", "Ifs", "Choose", "Switch", "Let", "Lambda",
];
/// Date-producing functions; results are shown as ISO when no format is saved.
const DATE_FUNCTIONS: &[&str] = &[
    "Date",
    "Datevalue",
    "Edate",
    "Eomonth",
    "Now",
    "Today",
    "Workday",
    "WorkdayIntl",
    "Coupncd",
    "Couppcd",
];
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
    date_cells: HashSet<(u32, i32, i32)>,
    formula_date_cells: HashSet<(u32, i32, i32)>,
}

impl Engine {
    /// Builds and evaluates a calculation from a Spreadsheet.
    pub(crate) fn new(spreadsheet: Arc<Spreadsheet>, timezone: &str) -> Result<Self, EngineError> {
        guarded(|| {
            let mut engine = build(Arc::clone(&spreadsheet), timezone)?;
            engine.model.evaluate();
            engine.baseline = snapshot_results(&engine.model, engine.sheet_names.len())?;
            Ok(engine)
        })
    }

    /// Returns true when a formula cell's unformatted numeric result is a date.
    pub(super) fn formula_returns_date(&self, sheet_index: u32, cell: CellRef) -> bool {
        self.formula_date_cells
            .contains(&(sheet_index, cell.row as i32, cell.column as i32))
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
            let sheet_name = self
                .sheet_names
                .get(index as usize)
                .cloned()
                .ok_or_else(|| format!("sheet '{sheet}' not found"))?;
            let mut policy = FormulaPolicy::new(&self.sheet_names);
            let accepted = apply_value(
                &mut self.model,
                &sheet_name,
                index,
                cell,
                value,
                &mut policy,
            )?;
            let key = (index, cell.row as i32, cell.column as i32);
            self.volatile_cells.remove(&key);
            self.formula_date_cells.remove(&key);
            self.date_cells.remove(&key);
            match value {
                CellValue::Date(_) => {
                    self.date_cells.insert(key);
                }
                CellValue::Formula(text) if accepted && contains_volatile(text) => {
                    self.volatile_cells.insert(key);
                }
                _ => {}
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
            let key = (index, cell.row as i32, cell.column as i32);
            self.volatile_cells.remove(&key);
            self.formula_date_cells.remove(&key);
            self.date_cells.remove(&key);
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

/// Lists results that differ between an old and a new calculation.
pub(super) fn diff_engines(old: &Engine, new: &Engine) -> Result<Vec<ChangedCell>, String> {
    let old_indices: HashMap<&str, u32> = old
        .sheet_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index as u32))
        .collect();
    let new_indices: HashMap<&str, u32> = new
        .sheet_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index as u32))
        .collect();
    let mut changed = Vec::new();
    for (&(new_index, row, column), new_result) in &new.baseline {
        let Some(name) = new.sheet_names.get(new_index as usize) else {
            continue;
        };
        let old_result = old_indices
            .get(name.as_str())
            .and_then(|old_index| old.baseline.get(&(*old_index, row, column)));
        if old_result != Some(new_result) && row >= 1 && column >= 1 {
            changed.push(ChangedCell {
                sheet: name.clone(),
                cell: CellRef::new(row as u32, column as u32),
                result: new_result.clone(),
            });
        }
    }
    for (&(old_index, row, column), old_result) in &old.baseline {
        let Some(name) = old.sheet_names.get(old_index as usize) else {
            continue;
        };
        let new_has_cell = new_indices
            .get(name.as_str())
            .is_some_and(|new_index| new.baseline.contains_key(&(*new_index, row, column)));
        if !new_has_cell && old_result.value_type != CellValueType::Empty && row >= 1 && column >= 1
        {
            changed.push(ChangedCell {
                sheet: name.clone(),
                cell: CellRef::new(row as u32, column as u32),
                result: EngineResult::empty(),
            });
        }
    }
    changed.sort_by(|a, b| {
        (a.sheet.as_str(), a.cell.row, a.cell.column).cmp(&(
            b.sheet.as_str(),
            b.cell.row,
            b.cell.column,
        ))
    });
    Ok(changed)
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

fn build(spreadsheet: Arc<Spreadsheet>, timezone: &str) -> Result<Engine, String> {
    let mut model = Model::new_empty("Rain", "en", "UTC", "en")?;
    model.set_timezone(timezone)?;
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

    let mut date_cells = HashSet::new();
    for (sheet_index, sheet) in spreadsheet.sheets.iter().enumerate() {
        for (cell, value) in &sheet.cells {
            if matches!(value, CellValue::Date(_)) && !sheet.kept_values.contains_key(cell) {
                date_cells.insert((sheet_index as u32, cell.row as i32, cell.column as i32));
            }
        }
    }

    let mut policy = FormulaPolicy::new(&sheet_names);
    let mut volatile_cells = HashSet::new();
    for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
        populate_sheet(
            &mut model,
            sheet,
            index as u32,
            &mut volatile_cells,
            &mut policy,
        )?;
    }
    let formula_date_cells = compute_formula_dates(&spreadsheet, &sheet_names);

    Ok(Engine {
        model,
        sheet_names,
        volatile_cells,
        baseline: BTreeMap::new(),
        date_cells,
        formula_date_cells,
    })
}

fn populate_sheet(
    model: &mut Model<'static>,
    sheet: &Sheet,
    sheet_index: u32,
    volatile_cells: &mut HashSet<(u32, i32, i32)>,
    policy: &mut FormulaPolicy,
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
                apply_value(model, &sheet.name, sheet_index, cell, value, policy)?;
                wrote = true;
            }
        } else if let Some(value) = stored {
            let accepted = apply_value(model, &sheet.name, sheet_index, cell, value, policy)?;
            wrote = true;
            if let CellValue::Formula(text) = value
                && accepted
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
    sheet_name: &str,
    sheet_index: u32,
    cell: CellRef,
    value: &CellValue,
    policy: &mut FormulaPolicy,
) -> Result<bool, String> {
    let row = i32::try_from(cell.row).map_err(|_| "invalid cell row".to_owned())?;
    let column = i32::try_from(cell.column).map_err(|_| "invalid cell column".to_owned())?;
    match value {
        CellValue::Text(text) => {
            model.update_cell_with_text(sheet_index, row, column, text)?;
            Ok(true)
        }
        CellValue::Number(number) => {
            model.update_cell_with_number(sheet_index, row, column, *number)?;
            Ok(true)
        }
        CellValue::Bool(value) => {
            model.update_cell_with_bool(sheet_index, row, column, *value)?;
            Ok(true)
        }
        CellValue::Date(date) => {
            match spreadsheet_date_serial(*date) {
                Some(serial) => {
                    model.update_cell_with_number(sheet_index, row, column, serial)?;
                }
                // Excel numbering cannot address this date. The cell displays ISO from
                // the model, while formulas see #NUM! rather than a coerced 0.
                None => {
                    model.update_cell_with_formula(
                        sheet_index,
                        row,
                        column,
                        "=#NUM!".to_owned(),
                    )?;
                }
            }
            Ok(true)
        }
        CellValue::Formula(text) => {
            let accepted = policy.accepts(sheet_name, cell, text);
            let formula = if accepted {
                text.clone()
            } else {
                ERROR_FORMULA.to_owned()
            };
            match model.update_cell_with_formula(sheet_index, row, column, formula) {
                Ok(()) => Ok(accepted),
                Err(_) => {
                    model.update_cell_with_formula(
                        sheet_index,
                        row,
                        column,
                        ERROR_FORMULA.to_owned(),
                    )?;
                    Ok(false)
                }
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

struct FormulaPolicy {
    sheet_names: Vec<String>,
    parser: Parser<'static>,
}

impl FormulaPolicy {
    fn new(sheet_names: &[String]) -> Self {
        Self {
            sheet_names: sheet_names.to_vec(),
            parser: new_parser_english(sheet_names.to_vec(), Vec::new(), HashMap::new()),
        }
    }

    fn accepts(&mut self, sheet_name: &str, cell: CellRef, text: &str) -> bool {
        if !validate_formula(text) {
            return false;
        }
        if !text.contains('(') {
            return true;
        }
        let Some(body) = text.strip_prefix('=') else {
            return false;
        };
        let context = CellReferenceRC {
            sheet: sheet_name.to_owned(),
            row: cell.row as i32,
            column: cell.column as i32,
        };
        let node = self.parser.parse(body, &context);
        if matches!(node, Node::ParseErrorKind(_)) {
            return true;
        }
        let _ = &self.sheet_names;
        !range_violates(&node, context.row, context.column, false, false)
    }
}

fn range_violates(
    node: &Node,
    ctx_row: i32,
    ctx_col: i32,
    safe_context: bool,
    iterating: bool,
) -> bool {
    match node {
        Node::RangeKind {
            absolute_row1,
            absolute_column1,
            row1,
            column1,
            absolute_row2,
            absolute_column2,
            row2,
            column2,
            ..
        } => {
            if safe_context {
                return false;
            }
            let r1 = if *absolute_row1 {
                *row1
            } else {
                *row1 + ctx_row
            };
            let r2 = if *absolute_row2 {
                *row2
            } else {
                *row2 + ctx_row
            };
            let c1 = if *absolute_column1 {
                *column1
            } else {
                *column1 + ctx_col
            };
            let c2 = if *absolute_column2 {
                *column2
            } else {
                *column2 + ctx_col
            };
            let rows = u128::from((r2 - r1).unsigned_abs()) + 1;
            let columns = u128::from((c2 - c1).unsigned_abs()) + 1;
            rows * columns > MAX_ITERATED_RANGE_CELLS
        }
        Node::FunctionKind { kind, args } => {
            let name = format!("{kind:?}");
            let function_safe = SAFE_RANGE_FUNCTIONS.contains(&name.as_str());
            if name == "Indirect" {
                let area = args
                    .first()
                    .and_then(constant_string)
                    .and_then(|text| literal_range_area(&text));
                if iterating {
                    // An iterating function must see a written-out, bounded target.
                    if area.is_none_or(|area| area > MAX_ITERATED_RANGE_CELLS) {
                        return true;
                    }
                } else if area.is_some_and(|area| area > MAX_ITERATED_RANGE_CELLS) {
                    return true;
                }
            }
            if name == "Offset" && iterating && !offset_written_out(args, ctx_row, ctx_col) {
                return true;
            }
            let child_iterating =
                iterating || (!function_safe && !NON_ITERATING_FUNCTIONS.contains(&name.as_str()));
            args.iter()
                .any(|arg| range_violates(arg, ctx_row, ctx_col, function_safe, child_iterating))
        }
        Node::OpRangeKind { left, right }
        | Node::OpIntersectKind { left, right }
        | Node::OpConcatenateKind { left, right }
        | Node::OpSumKind { left, right, .. }
        | Node::OpProductKind { left, right, .. }
        | Node::OpPowerKind { left, right }
        | Node::CompareKind { left, right, .. } => {
            range_violates(left, ctx_row, ctx_col, safe_context, iterating)
                || range_violates(right, ctx_row, ctx_col, safe_context, iterating)
        }
        Node::OpUnionKind(areas) => areas
            .iter()
            .any(|area| range_violates(area, ctx_row, ctx_col, safe_context, iterating)),
        Node::UnaryKind { right, .. }
        | Node::ImplicitIntersection { child: right, .. }
        | Node::SpillRangeOperator { child: right, .. } => {
            range_violates(right, ctx_row, ctx_col, safe_context, iterating)
        }
        Node::LambdaDefKind { body, .. } => {
            range_violates(body, ctx_row, ctx_col, safe_context, iterating)
        }
        Node::LambdaCallKind { lambda, args } => {
            range_violates(lambda, ctx_row, ctx_col, safe_context, iterating)
                || args
                    .iter()
                    .any(|arg| range_violates(arg, ctx_row, ctx_col, safe_context, iterating))
        }
        Node::NamedFunctionKind { args, .. } => args
            .iter()
            .any(|arg| range_violates(arg, ctx_row, ctx_col, safe_context, true)),
        _ => false,
    }
}

fn constant_string(node: &Node) -> Option<String> {
    match node {
        Node::StringKind(text) => Some(text.clone()),
        Node::NumberKind(number) => Some(format!("{number}")),
        Node::BooleanKind(value) => Some(if *value { "TRUE" } else { "FALSE" }.to_owned()),
        Node::OpConcatenateKind { left, right } => Some(format!(
            "{}{}",
            constant_string(left)?,
            constant_string(right)?
        )),
        _ => None,
    }
}

fn constant_number(node: &Node) -> Option<f64> {
    match node {
        Node::NumberKind(number) => Some(*number),
        Node::UnaryKind {
            kind: OpUnary::Minus,
            right,
        } => constant_number(right).map(|value| -value),
        _ => None,
    }
}

fn offset_written_out(args: &[Node], ctx_row: i32, ctx_col: i32) -> bool {
    if !(3..=5).contains(&args.len()) {
        return false;
    }
    let (base_rows, base_cols) = match &args[0] {
        Node::ReferenceKind {
            absolute_row,
            absolute_column,
            row,
            column,
            ..
        } => {
            let row = if *absolute_row { *row } else { *row + ctx_row };
            let column = if *absolute_column {
                *column
            } else {
                *column + ctx_col
            };
            (
                if row >= 1 { 1u128 } else { 0 },
                if column >= 1 { 1u128 } else { 0 },
            )
        }
        Node::RangeKind {
            absolute_row1,
            absolute_column1,
            row1,
            column1,
            absolute_row2,
            absolute_column2,
            row2,
            column2,
            ..
        } => {
            let r1 = if *absolute_row1 {
                *row1
            } else {
                *row1 + ctx_row
            };
            let r2 = if *absolute_row2 {
                *row2
            } else {
                *row2 + ctx_row
            };
            let c1 = if *absolute_column1 {
                *column1
            } else {
                *column1 + ctx_col
            };
            let c2 = if *absolute_column2 {
                *column2
            } else {
                *column2 + ctx_col
            };
            (
                u128::from((r2 - r1).unsigned_abs()) + 1,
                u128::from((c2 - c1).unsigned_abs()) + 1,
            )
        }
        _ => return false,
    };
    let Some(_rows_offset) = constant_number(&args[1]) else {
        return false;
    };
    let Some(_cols_offset) = constant_number(&args[2]) else {
        return false;
    };
    let height = match args.get(3) {
        Some(node) => match constant_number(node) {
            Some(value) if value >= 1.0 => value.floor() as u128,
            _ => return false,
        },
        None => base_rows,
    };
    let width = match args.get(4) {
        Some(node) => match constant_number(node) {
            Some(value) if value >= 1.0 => value.floor() as u128,
            _ => return false,
        },
        None => base_cols,
    };
    height
        .checked_mul(width)
        .is_some_and(|area| area <= MAX_ITERATED_RANGE_CELLS)
}

fn literal_range_area(raw: &str) -> Option<u128> {
    let reference = raw.rsplit_once('!').map_or(raw, |(_, reference)| reference);
    let (start, end) = reference
        .split_once(':')
        .map_or((reference, reference), |(a, b)| (a, b));
    let (row1, column1) = parse_a1_bounds(start)?;
    let (row2, column2) = parse_a1_bounds(end)?;
    let rows = (row2 - row1).abs() + 1;
    let columns = (column2 - column1).abs() + 1;
    let rows = u128::try_from(rows).ok()?;
    let columns = u128::try_from(columns).ok()?;
    Some(rows * columns)
}

fn parse_a1_bounds(raw: &str) -> Option<(i64, i64)> {
    let text = raw.trim().trim_start_matches('$');
    if text.is_empty() {
        return None;
    }
    let letters_end = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    let letters = &text[..letters_end];
    let digits = text[letters_end..].trim_start_matches('$');
    let column = if letters.is_empty() {
        1
    } else {
        let mut value = 0i64;
        for byte in letters.bytes() {
            let digit = i64::from(byte.to_ascii_uppercase() - b'A' + 1);
            if !(1..=26).contains(&digit) {
                return None;
            }
            value = value * 26 + digit;
        }
        value
    };
    let row = if digits.is_empty() {
        1_048_576
    } else {
        digits.parse::<i64>().ok()?
    };
    Some((row, column))
}

struct DateAnalyzer<'a> {
    spreadsheet: &'a Spreadsheet,
    sheet_names: &'a [String],
    parser: Parser<'static>,
    memo: HashMap<(u32, i32, i32), bool>,
    visiting: HashSet<(u32, i32, i32)>,
}

impl<'a> DateAnalyzer<'a> {
    fn new(spreadsheet: &'a Spreadsheet, sheet_names: &'a [String]) -> Self {
        Self {
            spreadsheet,
            sheet_names,
            parser: new_parser_english(sheet_names.to_vec(), Vec::new(), HashMap::new()),
            memo: HashMap::new(),
            visiting: HashSet::new(),
        }
    }

    fn run(&mut self) -> HashSet<(u32, i32, i32)> {
        let mut result = HashSet::new();
        for (sheet_index, sheet) in self.spreadsheet.sheets.iter().enumerate() {
            for (cell, value) in &sheet.cells {
                if matches!(value, CellValue::Formula(_))
                    && !sheet.kept_values.contains_key(cell)
                    && self.analyze_cell(sheet_index as u32, cell.row as i32, cell.column as i32, 0)
                {
                    result.insert((sheet_index as u32, cell.row as i32, cell.column as i32));
                }
            }
        }
        result
    }

    fn analyze_cell(&mut self, sheet_index: u32, row: i32, column: i32, depth: usize) -> bool {
        let key = (sheet_index, row, column);
        if let Some(&value) = self.memo.get(&key) {
            return value;
        }
        if depth > 64 || self.visiting.contains(&key) || row < 1 || column < 1 {
            return false;
        }
        let Some(sheet) = self.spreadsheet.sheets.get(sheet_index as usize) else {
            return false;
        };
        let Ok(cell_row) = u32::try_from(row) else {
            return false;
        };
        let Ok(cell_column) = u32::try_from(column) else {
            return false;
        };
        let cell_ref = CellRef::new(cell_row, cell_column);
        if sheet.kept_values.contains_key(&cell_ref) {
            self.memo.insert(key, false);
            return false;
        }
        let value = sheet.cells.get(&cell_ref).cloned();
        let result = match value {
            Some(CellValue::Date(_)) => true,
            Some(CellValue::Formula(text)) => {
                self.visiting.insert(key);
                let Some(sheet_name) = self.sheet_names.get(sheet_index as usize).cloned() else {
                    self.visiting.remove(&key);
                    self.memo.insert(key, false);
                    return false;
                };
                let body = text.strip_prefix('=').unwrap_or(&text).to_owned();
                let context = CellReferenceRC {
                    sheet: sheet_name,
                    row,
                    column,
                };
                let node = self.parser.parse(&body, &context);
                let value = if matches!(node, Node::ParseErrorKind(_)) {
                    false
                } else {
                    self.analyze_node(&node, row, column, depth + 1)
                };
                self.visiting.remove(&key);
                value
            }
            _ => false,
        };
        self.memo.insert(key, result);
        result
    }

    fn analyze_node(&mut self, node: &Node, ctx_row: i32, ctx_col: i32, depth: usize) -> bool {
        match node {
            Node::ReferenceKind {
                sheet_index,
                absolute_row,
                absolute_column,
                row,
                column,
                ..
            } => {
                let row = if *absolute_row { *row } else { *row + ctx_row };
                let column = if *absolute_column {
                    *column
                } else {
                    *column + ctx_col
                };
                self.analyze_cell(*sheet_index, row, column, depth)
            }
            Node::OpSumKind { kind, left, right } => {
                let left_date = self.analyze_node(left, ctx_row, ctx_col, depth);
                let right_date = self.analyze_node(right, ctx_row, ctx_col, depth);
                match kind {
                    OpSum::Add => left_date != right_date,
                    OpSum::Minus => left_date && !right_date,
                }
            }
            Node::UnaryKind { .. } => false,
            Node::FunctionKind { kind, args } => {
                let name = format!("{kind:?}");
                if DATE_FUNCTIONS.contains(&name.as_str()) {
                    return true;
                }
                if name == "If" && args.len() >= 3 {
                    let yes = self.analyze_node(&args[1], ctx_row, ctx_col, depth);
                    let no = self.analyze_node(&args[2], ctx_row, ctx_col, depth);
                    return yes && no;
                }
                false
            }
            Node::ImplicitIntersection { child, .. } | Node::SpillRangeOperator { child, .. } => {
                self.analyze_node(child, ctx_row, ctx_col, depth)
            }
            Node::LambdaDefKind { body, .. } => self.analyze_node(body, ctx_row, ctx_col, depth),
            _ => false,
        }
    }
}

fn compute_formula_dates(
    spreadsheet: &Spreadsheet,
    sheet_names: &[String],
) -> HashSet<(u32, i32, i32)> {
    DateAnalyzer::new(spreadsheet, sheet_names).run()
}

/// Converts an Excel 1900 date serial into the same ISO style date cells use.
pub(super) fn serial_to_iso_date(serial: f64) -> Option<String> {
    if !serial.is_finite() || serial < 1.0 {
        return None;
    }
    let mut day = serial.floor() as i64;
    let fraction = serial - serial.floor();
    let mut micros = (fraction * 86_400_000_000.0).round() as i64;
    if micros >= 86_400_000_000 {
        day += 1;
        micros -= 86_400_000_000;
    }
    let mut ymd = serial_to_ymd(day, DateSystem::Excel1900).ok()?;
    if ymd.day == 0 || (ymd.year == 1900 && ymd.month == 2 && ymd.day == 29) {
        return None;
    }
    ymd.year = ymd.year.max(1);
    let date = format!("{:04}-{:02}-{:02}", ymd.year, ymd.month, ymd.day);
    if micros == 0 {
        Some(date)
    } else {
        let seconds = micros / 1_000_000;
        let fraction = micros % 1_000_000;
        let hours = seconds / 3_600;
        let minutes = (seconds % 3_600) / 60;
        let secs = seconds % 60;
        if fraction == 0 {
            Some(format!("{date}T{hours:02}:{minutes:02}:{secs:02}"))
        } else {
            let fraction = format!("{fraction:06}");
            let fraction = fraction.trim_end_matches('0');
            Some(format!(
                "{date}T{hours:02}:{minutes:02}:{secs:02}.{fraction}"
            ))
        }
    }
}

/// Formats a literal cell when the engine cannot provide its result.
pub(super) fn fallback_display(
    value: &CellValue,
    number_format: Option<&str>,
) -> (String, CellValueType) {
    match value {
        CellValue::Text(text) => (text.clone(), CellValueType::Text),
        CellValue::Number(number) => {
            if let Some(number_format) = number_format {
                let formatted =
                    iron_format_number(*number, number_format, "en", DateSystem::Excel1900);
                if formatted.error.is_none() {
                    return (formatted.text, CellValueType::Number);
                }
            }
            (super::format_number(*number), CellValueType::Number)
        }
        CellValue::Bool(true) => ("TRUE".to_owned(), CellValueType::Boolean),
        CellValue::Bool(false) => ("FALSE".to_owned(), CellValueType::Boolean),
        CellValue::Date(date) => (date.to_iso(), CellValueType::Date),
        CellValue::Formula(_) => (String::new(), CellValueType::Empty),
    }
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
        let spreadsheet = Arc::new(Spreadsheet::new(vec![sheet]));
        let mut engine = Engine::new(Arc::clone(&spreadsheet), "UTC").expect("engine builds");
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
        let spreadsheet = Arc::new(Spreadsheet::new(vec![sheet]));
        let mut engine = Engine::new(Arc::clone(&spreadsheet), "UTC").expect("engine builds");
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
