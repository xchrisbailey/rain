//! Private IronCalc wrapper for calculating Spreadsheets.
//!
//! IronCalc types never leave this module. The wrapper is shaped for the
//! server to keep a calculated Spreadsheet loaded, change cells, recalculate,
//! and list which results changed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use chrono::Timelike;
use ironcalc_base::Model;
use ironcalc_base::cell::CellValue as IronValue;
use ironcalc_base::expressions::parser::{Node, Parser, new_parser_english};
use ironcalc_base::expressions::token::{self, OpSum, OpUnary};
use ironcalc_base::expressions::types::{Area, CellReferenceRC};
use ironcalc_base::formatter::dates::{date_to_serial, serial_to_ymd};
use ironcalc_base::language::get_default_language;
use ironcalc_base::number_format::format_number as iron_format_number;
use ironcalc_base::types::{
    Cell as IronCell, CellType as IronCellType, DateSystem, FormulaValue, Style as IronStyle,
};

use super::formula::formula_result_may_change;
use super::structure::RewriteRecord;
use super::{
    CellRange, CellRef, CellValue, CellValueType, MAX_COLUMNS, MAX_ROWS, ResultChange, Sheet,
    Spreadsheet, SpreadsheetDate, panic_message,
};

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
    "Row",
    "Column",
    "Rows",
    "Columns",
    "Isref",
    "Isformula",
    "Isblank",
    "Type",
    "Errortype",
    "N",
    "Irr",
    "Npv",
    "Xirr",
    "Xnpv",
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
#[derive(Clone, Debug)]
pub(crate) struct EngineResult {
    /// Value as displayed under the cell's number format.
    pub(crate) displayed: String,
    /// Type of the displayed result.
    pub(crate) value_type: CellValueType,
    /// Error code, when the result is an error.
    pub(crate) error: Option<String>,
    /// Cell where the error started, when the engine knows it.
    pub(crate) error_origin: Option<String>,
    /// Engine-provided detail for the error, when there is one.
    pub(crate) error_detail: Option<String>,
    /// Calculated value used for spilled cells, which have no stored contents.
    pub(crate) value: CellValue,
    /// True when the engine placed a spilled result at this cell.
    pub(crate) spilled: bool,
}

impl PartialEq for EngineResult {
    fn eq(&self, other: &Self) -> bool {
        self.displayed == other.displayed
            && self.value_type == other.value_type
            && self.error == other.error
            && self.value == other.value
            && self.spilled == other.spilled
    }
}

impl EngineResult {
    fn empty() -> Self {
        Self {
            displayed: String::new(),
            value_type: CellValueType::Empty,
            error: None,
            error_origin: None,
            error_detail: None,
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
            engine.sync_spill_formats(&spreadsheet)?;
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
    pub(crate) fn recalculate(
        &mut self,
        spreadsheet: &Spreadsheet,
    ) -> Result<Vec<ChangedCell>, EngineError> {
        guarded(|| {
            self.model.evaluate();
            self.sync_spill_formats(spreadsheet)?;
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

    /// All cells with stored values, formulas, or spilled results in one Sheet.
    pub(super) fn all_occupied_cells(&self, sheet_index: u32) -> Result<Vec<CellRef>, String> {
        let worksheet = self.model.workbook.worksheet(sheet_index)?;
        let mut cells = Vec::new();
        for (row, column, cell) in worksheet.sheet_data.cells() {
            if matches!(&*cell, IronCell::EmptyCell { .. }) || row < 1 || column < 1 {
                continue;
            }
            cells.push(CellRef::new(row as u32, column as u32));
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

    /// Extent of a dynamic array formula anchored at `cell`, when present.
    pub(super) fn spill_extent(
        &self,
        sheet_index: u32,
        cell: CellRef,
    ) -> Result<Option<CellRange>, String> {
        let row = i32::try_from(cell.row).map_err(|_| "invalid cell row".to_owned())?;
        let column = i32::try_from(cell.column).map_err(|_| "invalid cell column".to_owned())?;
        let Some(iron_cell) = self
            .model
            .workbook
            .worksheet(sheet_index)?
            .cell(row, column)
        else {
            return Ok(None);
        };
        match &*iron_cell {
            IronCell::ArrayFormula {
                r: (width, height), ..
            } => {
                if *width < 1 || *height < 1 {
                    return Ok(None);
                }
                let end_row = cell
                    .row
                    .checked_add(
                        u32::try_from(*height).map_err(|_| "invalid spill".to_owned())? - 1,
                    )
                    .ok_or_else(|| "spill out of range".to_owned())?;
                let end_column = cell
                    .column
                    .checked_add(u32::try_from(*width).map_err(|_| "invalid spill".to_owned())? - 1)
                    .ok_or_else(|| "spill out of range".to_owned())?;
                CellRange::new(cell, CellRef::new(end_row, end_column)).map(Some)
            }
            _ => Ok(None),
        }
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

impl Engine {
    /// Updates IronCalc number-format styles for stored cells inside `ranges`.
    pub(super) fn apply_format_styles(
        &mut self,
        spreadsheet: &Spreadsheet,
        ranges: &[super::ChangedRange],
    ) -> Result<(), EngineError> {
        guarded(|| {
            for change in ranges {
                let sheet_index = self.sheet_index(&change.sheet)?;
                let Some(sheet) = spreadsheet
                    .sheets
                    .iter()
                    .find(|sheet| sheet.name.eq_ignore_ascii_case(&change.sheet))
                else {
                    continue;
                };
                let mut coords: BTreeSet<CellRef> = BTreeSet::new();
                for (cell, _) in sheet.cells.range(change.range.start..=change.range.end) {
                    if change.range.contains(*cell) {
                        coords.insert(*cell);
                    }
                }
                for (cell, _) in sheet
                    .kept_values
                    .range(change.range.start..=change.range.end)
                {
                    if change.range.contains(*cell) {
                        coords.insert(*cell);
                    }
                }
                for cell in coords {
                    let row = i32::try_from(cell.row).map_err(|_| "invalid cell row".to_owned())?;
                    let column =
                        i32::try_from(cell.column).map_err(|_| "invalid cell column".to_owned())?;
                    let exists = self
                        .model
                        .workbook
                        .worksheet(sheet_index)?
                        .cell(row, column)
                        .is_some();
                    if !exists {
                        continue;
                    }
                    let resolved = sheet.cell_format(cell);
                    let target = resolved
                        .number_format
                        .unwrap_or_else(|| "general".to_owned());
                    let mut style: IronStyle =
                        self.model.get_style_for_cell(sheet_index, row, column)?;
                    if style.num_fmt != target {
                        style.num_fmt = target;
                        self.model
                            .set_cell_style(sheet_index, row, column, &style)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Sheet name for an engine sheet index.
    pub(super) fn sheet_name(&self, sheet_index: u32) -> Option<&str> {
        self.sheet_names
            .get(sheet_index as usize)
            .map(String::as_str)
    }

    /// Returns every spilled cell in the engine together with its anchor cell.
    pub(super) fn spilled_cells(&self) -> Result<Vec<(u32, CellRef, CellRef)>, String> {
        let mut out = Vec::new();
        for sheet_index in 0..self.sheet_names.len() {
            let worksheet = self.model.workbook.worksheet(sheet_index as u32)?;
            for (row, column, cell) in worksheet.sheet_data.cells() {
                if let IronCell::SpillCell { a, .. } = &*cell
                    && row >= 1
                    && column >= 1
                    && a.0 >= 1
                    && a.1 >= 1
                {
                    out.push((
                        sheet_index as u32,
                        CellRef::new(row as u32, column as u32),
                        CellRef::new(a.0 as u32, a.1 as u32),
                    ));
                }
            }
        }
        Ok(out)
    }

    pub(super) fn sync_spill_formats(&mut self, spreadsheet: &Spreadsheet) -> Result<(), String> {
        let mut updates = Vec::new();
        for sheet_index in 0..self.sheet_names.len() {
            let Some(sheet) = spreadsheet.sheets.get(sheet_index) else {
                continue;
            };
            let worksheet = self.model.workbook.worksheet(sheet_index as u32)?;
            for (row, column, cell) in worksheet.sheet_data.cells() {
                let IronCell::SpillCell { a, .. } = &*cell else {
                    continue;
                };
                if row < 1 || column < 1 || a.0 < 1 || a.1 < 1 {
                    continue;
                }
                let cell_ref = CellRef::new(row as u32, column as u32);
                let anchor = CellRef::new(a.0 as u32, a.1 as u32);
                let target = sheet
                    .cell_format(cell_ref)
                    .number_format
                    .or_else(|| sheet.cell_format(anchor).number_format)
                    .unwrap_or_else(|| "general".to_owned());
                updates.push((sheet_index as u32, row, column, target));
            }
        }
        for (sheet_index, row, column, target) in updates {
            let mut style = self.model.get_style_for_cell(sheet_index, row, column)?;
            if style.num_fmt != target {
                style.num_fmt = target;
                self.model
                    .set_cell_style(sheet_index, row, column, &style)?;
            }
        }
        Ok(())
    }

    /// Stores one cell's current displayed result in the baseline used by later edits.
    pub(super) fn refresh_baseline_at(
        &mut self,
        sheet: &str,
        cell: CellRef,
    ) -> Result<(), EngineError> {
        guarded(|| {
            let index = self.sheet_index(sheet)?;
            let key = (index, cell.row as i32, cell.column as i32);
            match read_engine_cell(&self.model, index, key.1, key.2)? {
                Some(result) => {
                    self.baseline.insert(key, result);
                }
                None => {
                    self.baseline.remove(&key);
                }
            }
            Ok(())
        })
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
                && (!matches!(value, CellValue::Formula(_))
                    || matches!(value, CellValue::Formula(text) if is_error_literal_formula(text)))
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

fn is_error_literal_formula(text: &str) -> bool {
    text.strip_prefix('=').is_some_and(|name| {
        ironcalc_base::expressions::token::get_error_by_english_name(name.trim()).is_some()
    })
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
    let (error_origin, error_detail) = match &*cell {
        IronCell::CellFormula {
            v: FormulaValue::Error { d, .. },
            ..
        }
        | IronCell::ArrayFormula {
            v: FormulaValue::Error { d, .. },
            ..
        } => (Some(d.o.clone()), Some(d.m.clone())),
        _ => (None, None),
    };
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
        error_origin,
        error_detail,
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
            if name == "Offset"
                && let Some((base, rest)) = args.split_first()
            {
                if range_violates(base, ctx_row, ctx_col, safe_context || function_safe, false) {
                    return true;
                }
                return rest.iter().any(|arg| {
                    range_violates(arg, ctx_row, ctx_col, function_safe, child_iterating)
                });
            }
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
        Node::ImplicitIntersection { child: right, .. } => {
            // Implicit intersection selects one cell and never visits a whole range.
            let _ = iterating;
            range_violates(right, ctx_row, ctx_col, true, false)
        }
        Node::UnaryKind { right, .. } | Node::SpillRangeOperator { child: right, .. } => {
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

pub(super) fn imported_formula_volatile(text: &str) -> bool {
    contains_volatile(text)
}

/// Checks a formula against Rain's calculation limits without evaluating it.
pub(super) fn imported_formula_supported(
    sheet_names: &[String],
    sheet_name: &str,
    cell: CellRef,
    text: &str,
) -> bool {
    let mut policy = FormulaPolicy::new(sheet_names);
    policy.accepts(sheet_name, cell, text)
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

// ---------------------------------------------------------------------------
// Structural-edit reference and result checks.
// ---------------------------------------------------------------------------

/// Independent description of what a structural operation moves. The formulas
/// module has its own rewrite logic; this enum and the checks below work out
/// expected positions separately so a rewriter mistake cannot hide behind itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReferenceMove {
    None,
    InsertRows { sheet: String, at: u32, count: u32 },
    DeleteRows { sheet: String, at: u32, count: u32 },
    InsertColumns { sheet: String, at: u32, count: u32 },
    DeleteColumns { sheet: String, at: u32, count: u32 },
    RenameSheet { old_name: String, new_name: String },
    DeleteSheet { name: String },
}

fn sheet_names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl ReferenceMove {
    /// Maps an old cell to its new Sheet and cell, or None when it was deleted.
    #[allow(clippy::collapsible_match)]
    pub(crate) fn map_cell(&self, sheet: &str, cell: CellRef) -> Option<(String, CellRef)> {
        match self {
            Self::None => Some((sheet.to_owned(), cell)),
            Self::InsertRows {
                sheet: target,
                at,
                count,
            }
            | Self::InsertColumns {
                sheet: target,
                at,
                count,
            } => {
                if !sheet_names_eq(sheet, target) {
                    return Some((sheet.to_owned(), cell));
                }
                let mut new_cell = cell;
                match self {
                    Self::InsertRows { .. } => {
                        if cell.row >= *at {
                            new_cell.row = cell.row.checked_add(*count)?;
                        }
                    }
                    Self::InsertColumns { .. } => {
                        if cell.column >= *at {
                            new_cell.column = cell.column.checked_add(*count)?;
                        }
                    }
                    _ => {}
                }
                Some((sheet.to_owned(), new_cell))
            }
            Self::DeleteRows {
                sheet: target,
                at,
                count,
            }
            | Self::DeleteColumns {
                sheet: target,
                at,
                count,
            } => {
                if !sheet_names_eq(sheet, target) {
                    return Some((sheet.to_owned(), cell));
                }
                let end = at + count - 1;
                let mut new_cell = cell;
                match self {
                    Self::DeleteRows { .. } => {
                        if cell.row >= *at && cell.row <= end {
                            return None;
                        }
                        if cell.row > end {
                            new_cell.row = cell.row - count;
                        }
                    }
                    Self::DeleteColumns { .. } => {
                        if cell.column >= *at && cell.column <= end {
                            return None;
                        }
                        if cell.column > end {
                            new_cell.column = cell.column - count;
                        }
                    }
                    _ => {}
                }
                Some((sheet.to_owned(), new_cell))
            }
            Self::RenameSheet { old_name, new_name } => {
                if sheet_names_eq(sheet, old_name) {
                    Some((new_name.clone(), cell))
                } else {
                    Some((sheet.to_owned(), cell))
                }
            }
            Self::DeleteSheet { name } => {
                if sheet_names_eq(sheet, name) {
                    None
                } else {
                    Some((sheet.to_owned(), cell))
                }
            }
        }
    }

    fn expected_single(
        &self,
        old_sheet: &str,
        row: u32,
        column: u32,
    ) -> Result<(String, u32, u32), ()> {
        if let Self::DeleteSheet { name } = self
            && sheet_names_eq(old_sheet, name)
        {
            return Err(());
        }
        let expected_sheet = match self {
            Self::RenameSheet { old_name, new_name } if sheet_names_eq(old_sheet, old_name) => {
                new_name.clone()
            }
            _ => old_sheet.to_owned(),
        };
        match self {
            Self::InsertRows { sheet, at, count } if sheet_names_eq(old_sheet, sheet) => {
                let new_row = if row >= *at {
                    row.checked_add(*count)
                        .filter(|r| *r <= MAX_ROWS)
                        .ok_or(())?
                } else {
                    row
                };
                Ok((expected_sheet, new_row, column))
            }
            Self::DeleteRows { sheet, at, count } if sheet_names_eq(old_sheet, sheet) => {
                let end = at + count - 1;
                if row >= *at && row <= end {
                    Err(())
                } else if row > end {
                    Ok((expected_sheet, row - count, column))
                } else {
                    Ok((expected_sheet, row, column))
                }
            }
            Self::InsertColumns { sheet, at, count } if sheet_names_eq(old_sheet, sheet) => {
                let new_column = if column >= *at {
                    column
                        .checked_add(*count)
                        .filter(|c| *c <= MAX_COLUMNS)
                        .ok_or(())?
                } else {
                    column
                };
                Ok((expected_sheet, row, new_column))
            }
            Self::DeleteColumns { sheet, at, count } if sheet_names_eq(old_sheet, sheet) => {
                let end = at + count - 1;
                if column >= *at && column <= end {
                    Err(())
                } else if column > end {
                    Ok((expected_sheet, row, column - count))
                } else {
                    Ok((expected_sheet, row, column))
                }
            }
            _ => Ok((expected_sheet, row, column)),
        }
    }
}

fn parse_formula_node(
    parser: &mut Parser<'static>,
    text: &str,
    sheet: &str,
    row: u32,
    column: u32,
) -> Node {
    let body = text.strip_prefix('=').unwrap_or(text);
    let context = CellReferenceRC {
        sheet: sheet.to_owned(),
        row: row as i32,
        column: column as i32,
    };
    parser.parse(body, &context)
}

fn resolved_target_sheet(
    sheet_name: &Option<String>,
    sheet_index: u32,
    context_sheet: &str,
    sheet_names: &[String],
) -> String {
    if sheet_name.is_some() {
        sheet_names
            .get(sheet_index as usize)
            .cloned()
            .unwrap_or_else(|| sheet_name.clone().unwrap_or_default())
    } else {
        context_sheet.to_owned()
    }
}

#[derive(Clone, Copy)]
struct ReferenceCorner {
    absolute_row: bool,
    absolute_column: bool,
    row: i32,
    column: i32,
}

struct ReferenceSpec<'a> {
    sheet_name: &'a Option<String>,
    sheet_index: u32,
    corner: ReferenceCorner,
}

struct RangeSpec<'a> {
    sheet_name: &'a Option<String>,
    first: ReferenceCorner,
    second: ReferenceCorner,
}

struct NodeCompare<'a> {
    movement: &'a ReferenceMove,
    old_context_sheet: String,
    old_row: u32,
    old_column: u32,
    new_context_sheet: String,
    new_row: u32,
    new_column: u32,
    old_sheet_names: &'a [String],
    new_sheet_names: &'a [String],
}

impl NodeCompare<'_> {
    fn old_abs(&self, absolute: bool, value: i32, origin: u32) -> i32 {
        if absolute {
            value
        } else {
            value + origin as i32
        }
    }

    fn compare_reference(&self, old: &ReferenceSpec<'_>, new: &Node) -> Result<(), String> {
        let old_sheet_name = old.sheet_name;
        let old_sheet_index = old.sheet_index;
        let old_absolute_row = old.corner.absolute_row;
        let old_absolute_column = old.corner.absolute_column;
        let old_row = old.corner.row;
        let old_column = old.corner.column;
        let old_sheet = resolved_target_sheet(
            old_sheet_name,
            old_sheet_index,
            &self.old_context_sheet,
            self.old_sheet_names,
        );
        let old_abs_row = self.old_abs(old_absolute_row, old_row, self.old_row);
        let old_abs_col = self.old_abs(old_absolute_column, old_column, self.old_column);
        if old_abs_row < 1 || old_abs_col < 1 {
            return Err("old reference is outside the sheet".to_owned());
        }
        let expected =
            self.movement
                .expected_single(&old_sheet, old_abs_row as u32, old_abs_col as u32);
        match expected {
            Err(()) => match new {
                Node::ErrorKind(token::Error::REF) => Ok(()),
                _ => Err(format!(
                    "reference to deleted cell {old_sheet}!{} is not #REF!",
                    CellRef::new(old_abs_row as u32, old_abs_col as u32).to_a1()
                )),
            },
            Ok((expected_sheet, expected_row, expected_column)) => match new {
                Node::ReferenceKind {
                    sheet_name,
                    sheet_index,
                    absolute_row,
                    absolute_column,
                    row,
                    column,
                } => {
                    if old_sheet_name.is_some() != sheet_name.is_some() {
                        return Err("reference Sheet qualification changed".to_owned());
                    }
                    if old_absolute_row != *absolute_row || old_absolute_column != *absolute_column
                    {
                        return Err("reference absolute markers changed".to_owned());
                    }
                    let new_sheet = resolved_target_sheet(
                        sheet_name,
                        *sheet_index,
                        &self.new_context_sheet,
                        self.new_sheet_names,
                    );
                    if !sheet_names_eq(&new_sheet, &expected_sheet) {
                        return Err(format!(
                            "reference Sheet changed to '{new_sheet}' instead of '{expected_sheet}'"
                        ));
                    }
                    let new_abs_row = self.new_abs(*absolute_row, *row, self.new_row);
                    let new_abs_col = self.new_abs(*absolute_column, *column, self.new_column);
                    if new_abs_row != expected_row as i32 || new_abs_col != expected_column as i32 {
                        return Err(format!(
                            "reference points to {new_sheet}!{} instead of {expected_sheet}!{}",
                            CellRef::new(new_abs_row.max(1) as u32, new_abs_col.max(1) as u32)
                                .to_a1(),
                            CellRef::new(expected_row, expected_column).to_a1()
                        ));
                    }
                    Ok(())
                }
                _ => Err("reference was replaced by a different expression".to_owned()),
            },
        }
    }

    fn new_abs(&self, absolute: bool, value: i32, origin: u32) -> i32 {
        if absolute {
            value
        } else {
            value + origin as i32
        }
    }

    #[allow(clippy::collapsible_match)]
    fn compare_range(
        &self,
        old_sheet_index: u32,
        old: &RangeSpec<'_>,
        new: &Node,
    ) -> Result<(), String> {
        let old_sheet_name = old.sheet_name;
        let old_abs_row1 = old.first.absolute_row;
        let old_abs_col1 = old.first.absolute_column;
        let old_row1 = old.first.row;
        let old_col1 = old.first.column;
        let old_abs_row2 = old.second.absolute_row;
        let old_abs_col2 = old.second.absolute_column;
        let old_row2 = old.second.row;
        let old_col2 = old.second.column;
        let old_sheet = resolved_target_sheet(
            old_sheet_name,
            old_sheet_index,
            &self.old_context_sheet,
            self.old_sheet_names,
        );
        if matches!(self.movement, ReferenceMove::DeleteSheet { name } if sheet_names_eq(&old_sheet, name))
        {
            return match new {
                Node::ErrorKind(token::Error::REF) => Ok(()),
                _ => Err("reference range to deleted Sheet is not #REF!".to_owned()),
            };
        }
        let expected_sheet = match self.movement {
            ReferenceMove::RenameSheet { old_name, new_name }
                if sheet_names_eq(&old_sheet, old_name) =>
            {
                new_name.clone()
            }
            _ => old_sheet.clone(),
        };
        let r1 = self.old_abs(old_abs_row1, old_row1, self.old_row);
        let c1 = self.old_abs(old_abs_col1, old_col1, self.old_column);
        let r2 = self.old_abs(old_abs_row2, old_row2, self.old_row);
        let c2 = self.old_abs(old_abs_col2, old_col2, self.old_column);
        if r1 < 1 || c1 < 1 || r2 < 1 || c2 < 1 {
            return Err("old range is outside the sheet".to_owned());
        }
        let (r_low, r_high, r_abs_low, r_abs_high) = if r1 <= r2 {
            (r1 as u32, r2 as u32, old_abs_row1, old_abs_row2)
        } else {
            (r2 as u32, r1 as u32, old_abs_row2, old_abs_row1)
        };
        let (c_low, c_high, c_abs_low, c_abs_high) = if c1 <= c2 {
            (c1 as u32, c2 as u32, old_abs_col1, old_abs_col2)
        } else {
            (c2 as u32, c1 as u32, old_abs_col2, old_abs_col1)
        };
        let whole_columns = r_low == 1 && r_high == MAX_ROWS && r_abs_low && r_abs_high;
        let whole_rows = c_low == 1 && c_high == MAX_COLUMNS && c_abs_low && c_abs_high;
        let mut expected_r_low = r_low;
        let mut expected_r_high = r_high;
        let mut expected_c_low = c_low;
        let mut expected_c_high = c_high;
        let mut deleted = false;
        match self.movement {
            ReferenceMove::InsertRows { sheet, at, count } if sheet_names_eq(&old_sheet, sheet) => {
                if !whole_columns {
                    if r_low >= *at {
                        expected_r_low =
                            r_low.checked_add(*count).unwrap_or(MAX_ROWS).min(MAX_ROWS);
                    }
                    if r_high >= *at {
                        expected_r_high =
                            r_high.checked_add(*count).unwrap_or(MAX_ROWS).min(MAX_ROWS);
                    }
                }
            }
            ReferenceMove::DeleteRows { sheet, at, count } if sheet_names_eq(&old_sheet, sheet) => {
                if !whole_columns {
                    let end = at + count - 1;
                    if r_low >= *at && r_high <= end {
                        deleted = true;
                    } else {
                        expected_r_low = if r_low < *at {
                            r_low
                        } else if r_low <= end {
                            *at
                        } else {
                            r_low - count
                        };
                        expected_r_high = if r_high < *at {
                            r_high
                        } else if r_high <= end {
                            at - 1
                        } else {
                            r_high - count
                        };
                    }
                }
            }
            ReferenceMove::InsertColumns { sheet, at, count }
                if sheet_names_eq(&old_sheet, sheet) =>
            {
                if !whole_rows {
                    if c_low >= *at {
                        expected_c_low = c_low
                            .checked_add(*count)
                            .unwrap_or(MAX_COLUMNS)
                            .min(MAX_COLUMNS);
                    }
                    if c_high >= *at {
                        expected_c_high = c_high
                            .checked_add(*count)
                            .unwrap_or(MAX_COLUMNS)
                            .min(MAX_COLUMNS);
                    }
                }
            }
            ReferenceMove::DeleteColumns { sheet, at, count }
                if sheet_names_eq(&old_sheet, sheet) =>
            {
                if !whole_rows {
                    let end = at + count - 1;
                    if c_low >= *at && c_high <= end {
                        deleted = true;
                    } else {
                        expected_c_low = if c_low < *at {
                            c_low
                        } else if c_low <= end {
                            *at
                        } else {
                            c_low - count
                        };
                        expected_c_high = if c_high < *at {
                            c_high
                        } else if c_high <= end {
                            at - 1
                        } else {
                            c_high - count
                        };
                    }
                }
            }
            _ => {}
        }
        if deleted {
            return match new {
                Node::ErrorKind(token::Error::REF) => Ok(()),
                _ => Err("deleted range is not #REF!".to_owned()),
            };
        }
        match new {
            Node::RangeKind {
                sheet_name,
                sheet_index,
                absolute_row1,
                absolute_column1,
                row1,
                column1,
                absolute_row2,
                absolute_column2,
                row2,
                column2,
            } => {
                if old_sheet_name.is_some() != sheet_name.is_some() {
                    return Err("range Sheet qualification changed".to_owned());
                }
                let new_sheet = resolved_target_sheet(
                    sheet_name,
                    *sheet_index,
                    &self.new_context_sheet,
                    self.new_sheet_names,
                );
                if !sheet_names_eq(&new_sheet, &expected_sheet) {
                    return Err(format!(
                        "range Sheet changed to '{new_sheet}' instead of '{expected_sheet}'"
                    ));
                }
                let nr1 = self.new_abs(*absolute_row1, *row1, self.new_row) as u32;
                let nc1 = self.new_abs(*absolute_column1, *column1, self.new_column) as u32;
                let nr2 = self.new_abs(*absolute_row2, *row2, self.new_row) as u32;
                let nc2 = self.new_abs(*absolute_column2, *column2, self.new_column) as u32;
                let (new_r_low, new_r_high, new_r_abs_low, new_r_abs_high) = if nr1 <= nr2 {
                    (nr1, nr2, *absolute_row1, *absolute_row2)
                } else {
                    (nr2, nr1, *absolute_row2, *absolute_row1)
                };
                let (new_c_low, new_c_high, new_c_abs_low, new_c_abs_high) = if nc1 <= nc2 {
                    (nc1, nc2, *absolute_column1, *absolute_column2)
                } else {
                    (nc2, nc1, *absolute_column2, *absolute_column1)
                };
                if new_r_low != expected_r_low
                    || new_r_high != expected_r_high
                    || new_c_low != expected_c_low
                    || new_c_high != expected_c_high
                {
                    return Err(format!(
                        "range points to {new_sheet}!{}:{} instead of {expected_sheet}!{}:{}",
                        CellRef::new(new_r_low, new_c_low).to_a1(),
                        CellRef::new(new_r_high, new_c_high).to_a1(),
                        CellRef::new(expected_r_low, expected_c_low).to_a1(),
                        CellRef::new(expected_r_high, expected_c_high).to_a1()
                    ));
                }
                if r_abs_low != new_r_abs_low
                    || r_abs_high != new_r_abs_high
                    || c_abs_low != new_c_abs_low
                    || c_abs_high != new_c_abs_high
                {
                    return Err("range absolute markers changed".to_owned());
                }
                Ok(())
            }
            _ => Err("range was replaced by a different expression".to_owned()),
        }
    }

    fn compare_wrong_reference(
        &self,
        old_sheet_name: &Option<String>,
        old_abs_row: bool,
        old_abs_col: bool,
        old_row: i32,
        old_col: i32,
        new: &Node,
    ) -> Result<(), String> {
        let (sheet_name, absolute_row, absolute_column, row, column) = match new {
            Node::WrongReferenceKind {
                sheet_name,
                absolute_row,
                absolute_column,
                row,
                column,
            } => (sheet_name, *absolute_row, *absolute_column, *row, *column),
            Node::ReferenceKind {
                sheet_name,
                absolute_row,
                absolute_column,
                row,
                column,
                ..
            } => (sheet_name, *absolute_row, *absolute_column, *row, *column),
            _ => return Err("reference was replaced by a different expression".to_owned()),
        };
        if old_sheet_name.is_some() != sheet_name.is_some()
            || !match (old_sheet_name, sheet_name) {
                (Some(a), Some(b)) => sheet_names_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        {
            return Err("reference Sheet changed".to_owned());
        }
        if old_abs_row != absolute_row || old_abs_col != absolute_column {
            return Err("reference absolute markers changed".to_owned());
        }
        let old_r = self.old_abs(old_abs_row, old_row, self.old_row);
        let old_c = self.old_abs(old_abs_col, old_col, self.old_column);
        let new_r = self.new_abs(absolute_row, row, self.new_row);
        let new_c = self.new_abs(absolute_column, column, self.new_column);
        if old_r != new_r || old_c != new_c {
            return Err("unknown-sheet reference moved".to_owned());
        }
        Ok(())
    }

    fn compare_wrong_range(&self, old: &RangeSpec<'_>, new: &Node) -> Result<(), String> {
        let old_sheet_name = old.sheet_name;
        let old_abs_r1 = old.first.absolute_row;
        let old_abs_c1 = old.first.absolute_column;
        let old_r1 = old.first.row;
        let old_c1 = old.first.column;
        let old_abs_r2 = old.second.absolute_row;
        let old_abs_c2 = old.second.absolute_column;
        let old_r2 = old.second.row;
        let old_c2 = old.second.column;
        let (
            sheet_name,
            absolute_row1,
            absolute_column1,
            row1,
            column1,
            absolute_row2,
            absolute_column2,
            row2,
            column2,
        ) = match new {
            Node::WrongRangeKind {
                sheet_name,
                absolute_row1,
                absolute_column1,
                row1,
                column1,
                absolute_row2,
                absolute_column2,
                row2,
                column2,
            }
            | Node::RangeKind {
                sheet_name,
                absolute_row1,
                absolute_column1,
                row1,
                column1,
                absolute_row2,
                absolute_column2,
                row2,
                column2,
                ..
            } => (
                sheet_name,
                *absolute_row1,
                *absolute_column1,
                *row1,
                *column1,
                *absolute_row2,
                *absolute_column2,
                *row2,
                *column2,
            ),
            _ => return Err("range was replaced by a different expression".to_owned()),
        };
        if old_sheet_name.is_some() != sheet_name.is_some()
            || !match (old_sheet_name, sheet_name) {
                (Some(a), Some(b)) => sheet_names_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        {
            return Err("range Sheet changed".to_owned());
        }
        let old_r1a = self.old_abs(old_abs_r1, old_r1, self.old_row);
        let old_c1a = self.old_abs(old_abs_c1, old_c1, self.old_column);
        let old_r2a = self.old_abs(old_abs_r2, old_r2, self.old_row);
        let old_c2a = self.old_abs(old_abs_c2, old_c2, self.old_column);
        let new_r1a = self.new_abs(absolute_row1, row1, self.new_row);
        let new_c1a = self.new_abs(absolute_column1, column1, self.new_column);
        let new_r2a = self.new_abs(absolute_row2, row2, self.new_row);
        let new_c2a = self.new_abs(absolute_column2, column2, self.new_column);
        if old_r1a != new_r1a || old_c1a != new_c1a || old_r2a != new_r2a || old_c2a != new_c2a {
            return Err("unknown-sheet range moved".to_owned());
        }
        Ok(())
    }

    fn compare_nodes(&self, old: &Node, new: &Node) -> Result<(), String> {
        use Node::*;
        match (old, new) {
            (
                ReferenceKind {
                    sheet_name: osn,
                    sheet_index: osi,
                    absolute_row: oar,
                    absolute_column: oac,
                    row: orow,
                    column: ocol,
                },
                _,
            ) => self.compare_reference(
                &ReferenceSpec {
                    sheet_name: osn,
                    sheet_index: *osi,
                    corner: ReferenceCorner {
                        absolute_row: *oar,
                        absolute_column: *oac,
                        row: *orow,
                        column: *ocol,
                    },
                },
                new,
            ),
            (
                RangeKind {
                    sheet_name: osn,
                    sheet_index: osi,
                    absolute_row1: oar1,
                    absolute_column1: oac1,
                    row1: orow1,
                    column1: ocol1,
                    absolute_row2: oar2,
                    absolute_column2: oac2,
                    row2: orow2,
                    column2: ocol2,
                },
                _,
            ) => self.compare_range(
                *osi,
                &RangeSpec {
                    sheet_name: osn,
                    first: ReferenceCorner {
                        absolute_row: *oar1,
                        absolute_column: *oac1,
                        row: *orow1,
                        column: *ocol1,
                    },
                    second: ReferenceCorner {
                        absolute_row: *oar2,
                        absolute_column: *oac2,
                        row: *orow2,
                        column: *ocol2,
                    },
                },
                new,
            ),
            (
                WrongReferenceKind {
                    sheet_name,
                    absolute_row,
                    absolute_column,
                    row,
                    column,
                },
                _,
            ) => self.compare_wrong_reference(
                sheet_name,
                *absolute_row,
                *absolute_column,
                *row,
                *column,
                new,
            ),
            (
                WrongRangeKind {
                    sheet_name,
                    absolute_row1,
                    absolute_column1,
                    row1,
                    column1,
                    absolute_row2,
                    absolute_column2,
                    row2,
                    column2,
                },
                _,
            ) => self.compare_wrong_range(
                &RangeSpec {
                    sheet_name,
                    first: ReferenceCorner {
                        absolute_row: *absolute_row1,
                        absolute_column: *absolute_column1,
                        row: *row1,
                        column: *column1,
                    },
                    second: ReferenceCorner {
                        absolute_row: *absolute_row2,
                        absolute_column: *absolute_column2,
                        row: *row2,
                        column: *column2,
                    },
                },
                new,
            ),
            (BooleanKind(a), BooleanKind(b)) if a == b => Ok(()),
            (NumberKind(a), NumberKind(b)) if a.to_bits() == b.to_bits() => Ok(()),
            (StringKind(a), StringKind(b)) if a == b => Ok(()),
            (OpRangeKind { left: a, right: b }, OpRangeKind { left: c, right: d }) => {
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (OpIntersectKind { left: a, right: b }, OpIntersectKind { left: c, right: d }) => {
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (OpUnionKind(a), OpUnionKind(b)) => {
                if a.len() != b.len() {
                    return Err("union areas changed".to_owned());
                }
                for (x, y) in a.iter().zip(b) {
                    self.compare_nodes(x, y)?;
                }
                Ok(())
            }
            (OpConcatenateKind { left: a, right: b }, OpConcatenateKind { left: c, right: d }) => {
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (
                OpSumKind {
                    kind: ka,
                    left: a,
                    right: b,
                },
                OpSumKind {
                    kind: kb,
                    left: c,
                    right: d,
                },
            ) => {
                if ka != kb {
                    return Err("operator changed".to_owned());
                }
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (
                OpProductKind {
                    kind: ka,
                    left: a,
                    right: b,
                },
                OpProductKind {
                    kind: kb,
                    left: c,
                    right: d,
                },
            ) => {
                if ka != kb {
                    return Err("operator changed".to_owned());
                }
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (OpPowerKind { left: a, right: b }, OpPowerKind { left: c, right: d }) => {
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (FunctionKind { kind: ka, args: a }, FunctionKind { kind: kb, args: b }) => {
                if ka != kb || a.len() != b.len() {
                    return Err("function changed".to_owned());
                }
                for (x, y) in a.iter().zip(b) {
                    self.compare_nodes(x, y)?;
                }
                Ok(())
            }
            (
                LambdaDefKind {
                    parameters: a,
                    body: b,
                },
                LambdaDefKind {
                    parameters: c,
                    body: d,
                },
            ) => {
                if a != c {
                    return Err("lambda parameters changed".to_owned());
                }
                self.compare_nodes(b, d)
            }
            (LambdaCallKind { lambda: a, args: b }, LambdaCallKind { lambda: c, args: d }) => {
                self.compare_nodes(a, c)?;
                if b.len() != d.len() {
                    return Err("lambda arguments changed".to_owned());
                }
                for (x, y) in b.iter().zip(d) {
                    self.compare_nodes(x, y)?;
                }
                Ok(())
            }
            (
                NamedFunctionKind {
                    id: ia,
                    name: na,
                    args: a,
                },
                NamedFunctionKind {
                    id: ib,
                    name: nb,
                    args: b,
                },
            ) => {
                if ia != ib || na != nb || a.len() != b.len() {
                    return Err("named function changed".to_owned());
                }
                for (x, y) in a.iter().zip(b) {
                    self.compare_nodes(x, y)?;
                }
                Ok(())
            }
            (ArrayKind(a), ArrayKind(b)) if a == b => Ok(()),
            (
                DefinedNameKind {
                    name: na,
                    scope: sa,
                    formula: fa,
                    sheet: sha,
                },
                DefinedNameKind {
                    name: nb,
                    scope: sb,
                    formula: fb,
                    sheet: shb,
                },
            ) => {
                if na != nb || fa != fb || sa != sb || sha != shb {
                    Err("defined name changed".to_owned())
                } else {
                    Ok(())
                }
            }
            (TableNameKind(a), TableNameKind(b)) if a == b => Ok(()),
            (NamedVariableKind { name: na, id: ia }, NamedVariableKind { name: nb, id: ib })
                if na == nb && ia == ib =>
            {
                Ok(())
            }
            (
                ImplicitIntersection {
                    automatic: aa,
                    child: a,
                },
                ImplicitIntersection {
                    automatic: ab,
                    child: b,
                },
            ) => {
                if aa != ab {
                    return Err("implicit intersection changed".to_owned());
                }
                self.compare_nodes(a, b)
            }
            (SpillRangeOperator { child: a }, SpillRangeOperator { child: b }) => {
                self.compare_nodes(a, b)
            }
            (
                CompareKind {
                    kind: ka,
                    left: a,
                    right: b,
                },
                CompareKind {
                    kind: kb,
                    left: c,
                    right: d,
                },
            ) => {
                if ka != kb {
                    return Err("comparison changed".to_owned());
                }
                self.compare_nodes(a, c)?;
                self.compare_nodes(b, d)
            }
            (UnaryKind { kind: ka, right: a }, UnaryKind { kind: kb, right: b }) => {
                if ka != kb {
                    return Err("unary operator changed".to_owned());
                }
                self.compare_nodes(a, b)
            }
            (ErrorKind(a), ErrorKind(b)) if a == b => Ok(()),
            (EmptyArgKind, EmptyArgKind) => Ok(()),
            _ => Err(format!("formula structure changed: {old:?} -> {new:?}")),
        }
    }
}

/// Checks every formula in the Spreadsheet against independently expected
/// reference movement. Returns an error naming the first offending cell.
pub(crate) fn verify_formula_references(
    old: &Spreadsheet,
    new: &Spreadsheet,
    movement: &ReferenceMove,
    restored_formulas: &BTreeSet<(String, CellRef, bool)>,
) -> Result<(), String> {
    let old_names: Vec<String> = old.sheets.iter().map(|s| s.name.clone()).collect();
    let new_names: Vec<String> = new.sheets.iter().map(|s| s.name.clone()).collect();
    let mut old_parser = new_parser_english(old_names.clone(), Vec::new(), HashMap::new());
    let mut new_parser = new_parser_english(new_names.clone(), Vec::new(), HashMap::new());
    for old_sheet in &old.sheets {
        let mut formulas: Vec<(CellRef, String, bool)> = Vec::new();
        for (cell, value) in &old_sheet.cells {
            if let CellValue::Formula(text) = value {
                formulas.push((*cell, text.clone(), false));
            }
        }
        for (cell, text) in &old_sheet.kept_values {
            formulas.push((*cell, text.clone(), true));
        }
        formulas.sort_by_key(|(cell, _, _)| *cell);
        for (old_cell, old_text, kept) in formulas {
            let Some((new_sheet_name, new_cell)) = movement.map_cell(&old_sheet.name, old_cell)
            else {
                continue;
            };
            if restored_formulas.contains(&(new_sheet_name.clone(), new_cell, kept)) {
                continue;
            }
            let Some(new_sheet) = new.sheet(&new_sheet_name) else {
                return Err(format!(
                    "reference check failed for {}!{}: Sheet '{new_sheet_name}' is missing",
                    old_sheet.name,
                    old_cell.to_a1()
                ));
            };
            let new_text = if kept {
                new_sheet.kept_values.get(&new_cell).cloned()
            } else {
                match new_sheet.cells.get(&new_cell) {
                    Some(CellValue::Formula(text)) => Some(text.clone()),
                    _ => None,
                }
            };
            let Some(new_text) = new_text else {
                return Err(format!(
                    "reference check failed for {new_sheet_name}!{}: formula disappeared",
                    new_cell.to_a1()
                ));
            };
            let old_node = parse_formula_node(
                &mut old_parser,
                &old_text,
                &old_sheet.name,
                old_cell.row,
                old_cell.column,
            );
            let new_node = parse_formula_node(
                &mut new_parser,
                &new_text,
                &new_sheet_name,
                new_cell.row,
                new_cell.column,
            );
            let label = format!("{new_sheet_name}!{}", new_cell.to_a1());
            match (&old_node, &new_node) {
                (Node::ParseErrorKind(_), _) | (_, Node::ParseErrorKind(_)) => {
                    if old_text != new_text {
                        return Err(format!(
                            "reference check failed for {label}: formula cannot be parsed and its text changed"
                        ));
                    }
                    continue;
                }
                _ => {}
            }
            let compare = NodeCompare {
                movement,
                old_context_sheet: old_sheet.name.clone(),
                old_row: old_cell.row,
                old_column: old_cell.column,
                new_context_sheet: new_sheet_name.clone(),
                new_row: new_cell.row,
                new_column: new_cell.column,
                old_sheet_names: &old_names,
                new_sheet_names: &new_names,
            };
            if let Err(reason) = compare.compare_nodes(&old_node, &new_node) {
                return Err(format!("reference check failed for {label}: {reason}"));
            }
        }
    }
    Ok(())
}

/// A reference from a parsed formula, in absolute coordinates on the old Sheet.
enum FormulaRef {
    Single {
        sheet: String,
        cell: CellRef,
    },
    Range {
        sheet: String,
        start: CellRef,
        end: CellRef,
    },
}

fn collect_formula_references(
    parser: &mut Parser<'static>,
    text: &str,
    context_sheet: &str,
    row: u32,
    column: u32,
    sheet_names: &[String],
) -> Vec<FormulaRef> {
    let node = parse_formula_node(parser, text, context_sheet, row, column);
    let mut refs = Vec::new();
    collect_node_refs(
        &node,
        context_sheet,
        row as i32,
        column as i32,
        sheet_names,
        &mut refs,
    );
    refs
}

fn collect_node_refs(
    node: &Node,
    context_sheet: &str,
    ctx_row: i32,
    ctx_column: i32,
    sheet_names: &[String],
    refs: &mut Vec<FormulaRef>,
) {
    let abs = |absolute: bool, value: i32, origin: i32| -> i32 {
        if absolute { value } else { value + origin }
    };
    match node {
        Node::ReferenceKind {
            sheet_name,
            sheet_index,
            absolute_row,
            absolute_column,
            row,
            column,
        } => {
            let sheet = resolved_target_sheet(sheet_name, *sheet_index, context_sheet, sheet_names);
            let r = abs(*absolute_row, *row, ctx_row);
            let c = abs(*absolute_column, *column, ctx_column);
            if r >= 1 && c >= 1 {
                refs.push(FormulaRef::Single {
                    sheet,
                    cell: CellRef::new(r as u32, c as u32),
                });
            }
        }
        Node::RangeKind {
            sheet_name,
            sheet_index,
            absolute_row1,
            absolute_column1,
            row1,
            column1,
            absolute_row2,
            absolute_column2,
            row2,
            column2,
        } => {
            let sheet = resolved_target_sheet(sheet_name, *sheet_index, context_sheet, sheet_names);
            let r1 = abs(*absolute_row1, *row1, ctx_row);
            let c1 = abs(*absolute_column1, *column1, ctx_column);
            let r2 = abs(*absolute_row2, *row2, ctx_row);
            let c2 = abs(*absolute_column2, *column2, ctx_column);
            if r1 >= 1 && c1 >= 1 && r2 >= 1 && c2 >= 1 {
                refs.push(FormulaRef::Range {
                    sheet,
                    start: CellRef::new(r1.min(r2) as u32, c1.min(c2) as u32),
                    end: CellRef::new(r1.max(r2) as u32, c1.max(c2) as u32),
                });
            }
        }
        Node::OpRangeKind { left, right }
        | Node::OpIntersectKind { left, right }
        | Node::OpConcatenateKind { left, right }
        | Node::OpSumKind { left, right, .. }
        | Node::OpProductKind { left, right, .. }
        | Node::OpPowerKind { left, right }
        | Node::CompareKind { left, right, .. } => {
            collect_node_refs(left, context_sheet, ctx_row, ctx_column, sheet_names, refs);
            collect_node_refs(right, context_sheet, ctx_row, ctx_column, sheet_names, refs);
        }
        Node::OpUnionKind(areas) => {
            for area in areas {
                collect_node_refs(area, context_sheet, ctx_row, ctx_column, sheet_names, refs);
            }
        }
        Node::FunctionKind { args, .. } | Node::NamedFunctionKind { args, .. } => {
            for arg in args {
                collect_node_refs(arg, context_sheet, ctx_row, ctx_column, sheet_names, refs);
            }
        }
        Node::LambdaDefKind { body, .. } => {
            collect_node_refs(body, context_sheet, ctx_row, ctx_column, sheet_names, refs);
        }
        Node::LambdaCallKind { lambda, args } => {
            collect_node_refs(
                lambda,
                context_sheet,
                ctx_row,
                ctx_column,
                sheet_names,
                refs,
            );
            for arg in args {
                collect_node_refs(arg, context_sheet, ctx_row, ctx_column, sheet_names, refs);
            }
        }
        Node::ImplicitIntersection { child, .. } | Node::SpillRangeOperator { child } => {
            collect_node_refs(child, context_sheet, ctx_row, ctx_column, sheet_names, refs);
        }
        Node::UnaryKind { right, .. } => {
            collect_node_refs(right, context_sheet, ctx_row, ctx_column, sheet_names, refs);
        }
        _ => {}
    }
}

/// A result-check refusal with up to five named cells and the total count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResultCheckFailure {
    pub(crate) message: String,
    pub(crate) changes: Vec<ResultChange>,
    pub(crate) total: usize,
}

fn position_function_name(text: &str) -> Option<&'static str> {
    const NAMES: &[&str] = &[
        "INDEX",
        "OFFSET",
        "INDIRECT",
        "ROW",
        "COLUMN",
        "ROWS",
        "COLUMNS",
        "SHEET",
        "SHEETS",
        "CELL",
        "INFO",
        "FORMULATEXT",
        "COUNTBLANK",
    ];
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            index = skip_double_quoted_chars(&chars, index);
            continue;
        }
        if ch == '\'' {
            index = skip_single_quoted_chars(&chars, index);
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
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
            if look < chars.len()
                && chars[look] == '('
                && let Some(found) = NAMES
                    .iter()
                    .find(|candidate| name.eq_ignore_ascii_case(candidate))
            {
                return Some(found);
            }
        } else {
            index += 1;
        }
    }
    None
}

fn skip_double_quoted_chars(chars: &[char], start: usize) -> usize {
    let mut index = start + 1;
    while index < chars.len() {
        if chars[index] == '"' {
            if index + 1 < chars.len() && chars[index + 1] == '"' {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    chars.len()
}

fn skip_single_quoted_chars(chars: &[char], start: usize) -> usize {
    let mut index = start + 1;
    while index < chars.len() {
        if chars[index] == '\'' {
            if index + 1 < chars.len() && chars[index + 1] == '\'' {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    chars.len()
}

fn result_change_reason(text: &str) -> String {
    if let Some(name) = position_function_name(text) {
        format!("it finds cells by position ({name})")
    } else {
        "its result changed without a legitimate cause".to_owned()
    }
}

/// Check (b): compares old and new results for a structural operation and
/// refuses only a changed cell that no legitimate cause explains.
pub(crate) struct RestoredCheck<'a> {
    pub(crate) formulas: &'a BTreeSet<(String, CellRef, bool)>,
    pub(crate) cells: &'a BTreeSet<(String, CellRef)>,
}

pub(crate) fn check_structural_results(
    old_engine: &Engine,
    new_engine: &Engine,
    old_spreadsheet: &Spreadsheet,
    new_spreadsheet: &Spreadsheet,
    movement: &ReferenceMove,
    rewrites: &[RewriteRecord],
    restored: RestoredCheck<'_>,
) -> Result<(), ResultCheckFailure> {
    if matches!(movement, ReferenceMove::None) {
        return Ok(());
    }
    let new_sheet_indices: HashMap<&str, usize> = new_engine
        .sheet_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();
    let mut changed: HashMap<String, BTreeSet<CellRef>> = HashMap::new();
    for (sheet, cell) in restored.cells {
        changed
            .entry(sheet.to_lowercase())
            .or_default()
            .insert(*cell);
    }
    for (&(sheet_index, row, column), old_result) in &old_engine.baseline {
        let Some(old_sheet) = old_engine.sheet_names.get(sheet_index as usize) else {
            continue;
        };
        if row < 1 || column < 1 {
            continue;
        }
        let cell = CellRef::new(row as u32, column as u32);
        let considered_changed = match movement.map_cell(old_sheet, cell) {
            None => true,
            Some((new_sheet, new_cell)) => {
                let new_result = new_sheet_indices
                    .get(new_sheet.as_str())
                    .and_then(|index| new_engine.result_at(*index as u32, new_cell).ok().flatten());
                new_result.as_ref() != Some(old_result)
            }
        };
        if considered_changed {
            changed
                .entry(old_sheet.to_lowercase())
                .or_default()
                .insert(cell);
        }
    }

    let mut rewrite_flags: HashMap<(String, CellRef), bool> = HashMap::new();
    for record in rewrites {
        rewrite_flags.insert(
            (record.new_sheet.to_lowercase(), record.new_cell),
            record.introduced_ref_error,
        );
    }
    let old_names: Vec<String> = old_spreadsheet
        .sheets
        .iter()
        .map(|s| s.name.clone())
        .collect();
    let mut parser = new_parser_english(old_names.clone(), Vec::new(), HashMap::new());
    let mut changes: Vec<ResultChange> = Vec::new();
    let mut total = 0usize;
    for old_sheet in &old_spreadsheet.sheets {
        for (cell, value) in &old_sheet.cells {
            let CellValue::Formula(old_text) = value else {
                continue;
            };
            if old_sheet.kept_values.contains_key(cell) {
                continue;
            }
            let Some((new_sheet_name, new_cell)) = movement.map_cell(&old_sheet.name, *cell) else {
                continue;
            };
            let Some(new_index) = new_sheet_indices.get(new_sheet_name.as_str()) else {
                continue;
            };
            let Some(old_index) = old_engine
                .sheet_names
                .iter()
                .position(|name| name == &old_sheet.name)
            else {
                continue;
            };
            let old_result = old_engine
                .result_at(old_index as u32, *cell)
                .map_err(|error| ResultCheckFailure {
                    message: format!(
                        "result check failed for {}!{}: {error}",
                        old_sheet.name,
                        cell.to_a1()
                    ),
                    changes: Vec::new(),
                    total: 0,
                })?;
            let new_result =
                new_engine
                    .result_at(*new_index as u32, new_cell)
                    .map_err(|error| ResultCheckFailure {
                        message: format!(
                            "result check failed for {new_sheet_name}!{}: {error}",
                            new_cell.to_a1()
                        ),
                        changes: Vec::new(),
                        total: 0,
                    })?;
            if old_result == new_result {
                continue;
            }
            if restored
                .formulas
                .contains(&(new_sheet_name.clone(), new_cell, false))
            {
                continue;
            }
            let new_text = new_spreadsheet
                .sheet(&new_sheet_name)
                .and_then(|sheet| match sheet.cells.get(&new_cell) {
                    Some(CellValue::Formula(text)) => Some(text.as_str()),
                    _ => sheet.kept_values.get(&new_cell).map(String::as_str),
                })
                .unwrap_or(old_text.as_str());
            if formula_result_may_change(old_text) || formula_result_may_change(new_text) {
                continue;
            }
            if rewrite_flags
                .get(&(new_sheet_name.to_lowercase(), new_cell))
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            // Position and size functions read the shape of a range, not just
            // the cells inside it; any result change must be agreed to.
            let positional = position_function_name(old_text).is_some()
                || position_function_name(new_text).is_some();
            let mut explained = false;
            if !positional {
                let refs = collect_formula_references(
                    &mut parser,
                    old_text,
                    &old_sheet.name,
                    cell.row,
                    cell.column,
                    &old_names,
                );
                for reference in refs {
                    match reference {
                        FormulaRef::Single { sheet, cell } => {
                            if changed
                                .get(&sheet.to_lowercase())
                                .is_some_and(|set| set.contains(&cell))
                            {
                                explained = true;
                                break;
                            }
                        }
                        FormulaRef::Range { sheet, start, end } => {
                            if let Some(set) = changed.get(&sheet.to_lowercase()) {
                                let hit = set
                                    .range(start..=CellRef::new(end.row, MAX_COLUMNS))
                                    .any(|cell| {
                                        cell.row >= start.row
                                            && cell.row <= end.row
                                            && cell.column >= start.column
                                            && cell.column <= end.column
                                    });
                                if hit {
                                    explained = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if !explained {
                total += 1;
                if changes.len() < 5 {
                    let old_displayed = old_result
                        .as_ref()
                        .map(|result| result.displayed.clone())
                        .unwrap_or_default();
                    let new_displayed = new_result
                        .as_ref()
                        .map(|result| result.displayed.clone())
                        .unwrap_or_default();
                    changes.push(ResultChange {
                        sheet: new_sheet_name.clone(),
                        cell: new_cell,
                        old: old_displayed,
                        new: new_displayed,
                        reason: result_change_reason(new_text),
                    });
                }
            }
        }
    }
    if total == 0 {
        return Ok(());
    }
    let mut parts: Vec<String> = changes
        .iter()
        .map(|change| {
            format!(
                "{}!{} would show {} instead of {}, because {}",
                change.sheet,
                change.cell.to_a1(),
                change.new,
                change.old,
                change.reason
            )
        })
        .collect();
    if total > changes.len() {
        parts.push(format!("and {} more", total - changes.len()));
    }
    let message = format!(
        "{} ({} cell{} would change)",
        parts.join("; "),
        total,
        if total == 1 { "" } else { "s" }
    );
    Err(ResultCheckFailure {
        message,
        changes,
        total,
    })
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
        let changed = engine.recalculate(&spreadsheet).expect("recalculate");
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
        let changed = engine
            .recalculate(&spreadsheet)
            .expect("recalculate after clear");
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
        let error = engine
            .recalculate(&spreadsheet)
            .expect_err("panic is contained");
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
        let changed = engine.recalculate(&spreadsheet).expect("recalculate");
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
