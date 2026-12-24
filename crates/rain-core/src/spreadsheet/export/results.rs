use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::super::engine::Engine;
use super::super::{CellRange, CellRef, CellValue, CellValueType, Spreadsheet, build_sheet_cell};
use super::ExportError;

/// One cell's calculated result, independent of the engine.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportCellResult {
    /// Raw calculated value (dates from formulas remain their numeric serial).
    pub value: CellValue,
    /// Type of the calculated value.
    pub value_type: CellValueType,
    /// Value shown after applying the saved number format.
    pub displayed: String,
    /// Error code when the result is an error.
    pub error: Option<String>,
    /// True when this cell holds a spilled result rather than its own contents.
    pub spilled: bool,
}

/// Calculated results for one Sheet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SheetExportResults {
    /// Sheet name.
    pub name: String,
    /// Results keyed by cell address.
    pub cells: BTreeMap<CellRef, ExportCellResult>,
    /// Dynamic array spill extents keyed by their anchor cell.
    pub spill_extents: BTreeMap<CellRef, CellRange>,
}

/// Calculated results for a whole Spreadsheet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExportResults {
    /// One entry per Sheet in tab order.
    pub sheets: Vec<SheetExportResults>,
    /// Why results could not be calculated, when calculation failed.
    pub calculation_problem: Option<String>,
}

impl ExportResults {
    /// Calculates results for every cell of `spreadsheet` in UTC.
    pub fn calculate(spreadsheet: &Spreadsheet) -> Result<Self, ExportError> {
        Self::calculate_with_timezone(spreadsheet, "UTC")
    }

    /// Calculates results using the given IANA time zone for `NOW` and `TODAY`.
    pub fn calculate_with_timezone(
        spreadsheet: &Spreadsheet,
        timezone: &str,
    ) -> Result<Self, ExportError> {
        Ok(
            match calculate_arc(Arc::new(spreadsheet.clone()), timezone) {
                Ok(results) => results,
                Err(message) => Self::failed(message),
            },
        )
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self {
            sheets: Vec::new(),
            calculation_problem: Some(message.into()),
        }
    }

    pub(crate) fn sheet(&self, index: usize, name: &str) -> Option<&SheetExportResults> {
        self.sheets
            .get(index)
            .filter(|sheet| sheet.name == name)
            .or_else(|| self.sheets.iter().find(|sheet| sheet.name == name))
    }
}

pub(crate) fn calculate_arc(
    spreadsheet: Arc<Spreadsheet>,
    timezone: &str,
) -> Result<ExportResults, String> {
    let engine =
        Engine::new(Arc::clone(&spreadsheet), timezone).map_err(|error| error.message())?;
    let mut sheets = Vec::with_capacity(spreadsheet.sheets.len());
    for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
        let sheet_index = index as u32;
        let mut coords: BTreeSet<CellRef> = BTreeSet::new();
        coords.extend(sheet.cells.keys().copied());
        coords.extend(sheet.kept_values.keys().copied());
        for cell in engine.all_occupied_cells(sheet_index)? {
            coords.insert(cell);
        }
        let mut cells = BTreeMap::new();
        let mut spill_extents = BTreeMap::new();
        for cell in coords {
            let result = engine.result_at(sheet_index, cell)?;
            let built = build_sheet_cell(sheet, &engine, sheet_index, cell)?;
            let (value, value_type, error, spilled) = match result {
                Some(result) => (result.value, built.value_type, result.error, result.spilled),
                None => {
                    let Some(stored) = sheet.cells.get(&cell) else {
                        continue;
                    };
                    (stored.clone(), built.value_type, None, false)
                }
            };
            cells.insert(
                cell,
                ExportCellResult {
                    value,
                    value_type,
                    displayed: built.displayed,
                    error,
                    spilled,
                },
            );
            if let Some(extent) = engine.spill_extent(sheet_index, cell)? {
                spill_extents.insert(cell, extent);
            }
        }
        sheets.push(SheetExportResults {
            name: sheet.name.clone(),
            cells,
            spill_extents,
        });
    }
    Ok(ExportResults {
        sheets,
        calculation_problem: None,
    })
}

/// Runs the export calculation on a large-stack worker with a time limit,
/// checking the file digest before and after so contents and results always
/// come from the same revision.
pub(crate) fn calculate_in_worker_cancellable(
    spreadsheet: Arc<Spreadsheet>,
    timezone: String,
    timeout: Duration,
    validator: super::super::calc::Validator,
    digest: super::super::calc::Digest,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<ExportResults>, String> {
    if cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::SeqCst))
    {
        return Err(super::EXPORT_INTERRUPTED.to_owned());
    }
    if validator().as_ref() != Some(&digest) {
        return Ok(None);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_spreadsheet = Arc::clone(&spreadsheet);
    let worker_validator = Arc::clone(&validator);
    let worker_digest = digest;
    std::thread::Builder::new()
        .name("rain-export-calc".to_owned())
        .stack_size(128 * 1024 * 1024)
        .spawn(move || {
            if worker_validator().as_ref() != Some(&worker_digest) {
                let _ = tx.send(Ok(None));
                return;
            }
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                calculate_arc(worker_spreadsheet, &timezone)
            }));
            let outcome = match outcome {
                Ok(Ok(results)) => {
                    if worker_validator().as_ref() == Some(&worker_digest) {
                        Ok(Some(results))
                    } else {
                        Ok(None)
                    }
                }
                Ok(Err(message)) => Err(message),
                Err(payload) => Err(format!(
                    "formula engine panicked: {}",
                    panic_message(&*payload)
                )),
            };
            let _ = tx.send(outcome);
        })
        .map_err(|error| format!("could not start calculation worker: {error}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        if cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Err(super::EXPORT_INTERRUPTED.to_owned());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Spreadsheet took too long to calculate".to_owned());
        }
        let wait = match &cancel {
            Some(_) => remaining.min(Duration::from_millis(20)),
            None => remaining,
        };
        match rx.recv_timeout(wait) {
            Ok(Ok(Some(results))) => return Ok(Some(results)),
            Ok(Ok(None)) => return Ok(None),
            Ok(Err(message)) => return Err(message),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cancel.is_none() {
                    return Err("Spreadsheet took too long to calculate".to_owned());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("calculation worker stopped unexpectedly".to_owned());
            }
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_owned()
    }
}
