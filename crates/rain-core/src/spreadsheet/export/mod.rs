//! Exporting a Spreadsheet to Excel (.xlsx) and CSV.
//!
//! Export is a pure function of the Spreadsheet and a set of calculated
//! results: the caller calculates once (on the same revision) and hands both
//! to [`export_xlsx`] or [`export_csv`]. Limits that Excel cannot hold are
//! never cut silently; they are reported in [`ExportReport`].

mod csv;
mod formula;
pub(crate) mod results;
mod xlsx;

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::Spreadsheet;

pub use results::{ExportCellResult, ExportResults, SheetExportResults};

/// Maximum notices kept in one export report before the rest are summarised.
pub const MAX_EXPORT_NOTICES: usize = 100;

/// Error message used when an export is interrupted by Ctrl-C.
pub(crate) const EXPORT_INTERRUPTED: &str = "export interrupted";

/// Output format of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Excel workbook (.xlsx).
    Xlsx,
    /// Comma separated values (.csv), one Sheet.
    Csv,
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Xlsx => "xlsx",
            Self::Csv => "csv",
        })
    }
}

/// Why an export changed or reported something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportNoticeKind {
    /// A Sheet name was changed to be valid in Excel.
    SheetRenamed,
    /// A cell's text was cut to Excel's 32,767 character limit.
    CellTextTruncated,
    /// A formula was over Excel's 8,192 character limit (its value was written instead).
    FormulaTooLong,
    /// A column width was outside Excel's range.
    ColumnWidthClamped,
    /// Frozen panes were outside Excel's range.
    FrozenPanesClamped,
    /// A date cell was given a date number format so it reads back as a date.
    DateFormatAdded,
    /// A date or time could not be represented exactly as an Excel serial.
    DatePrecision,
    /// A date is outside the Excel 1900 date range.
    DateOutOfRange,
    /// A Kept Value's formula refers to another workbook; its value was written instead.
    KeptValueExternalWorkbook,
    /// A Kept Value formula was not written as a formula.
    KeptValueNotWritten,
    /// A live formula had no calculated result to save.
    FormulaResultMissing,
    /// A formula result was an error code Excel does not understand.
    FormulaErrorUnsupported,
    /// Formatting was too large to represent compactly and was not written.
    StyleRangeTooLarge,
    /// A number format was longer than Excel allows.
    NumberFormatTooLong,
    /// Text cells in CSV could be run as formulas by other apps.
    CsvFormulaPrefix,
    /// Calculation failed, so results could not be saved.
    CalculationFailed,
}

impl fmt::Display for ExportNoticeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SheetRenamed => "sheet_renamed",
            Self::CellTextTruncated => "cell_text_truncated",
            Self::FormulaTooLong => "formula_too_long",
            Self::ColumnWidthClamped => "column_width_clamped",
            Self::FrozenPanesClamped => "frozen_panes_clamped",
            Self::DateFormatAdded => "date_format_added",
            Self::DatePrecision => "date_precision",
            Self::DateOutOfRange => "date_out_of_range",
            Self::KeptValueExternalWorkbook => "kept_value_external_workbook",
            Self::KeptValueNotWritten => "kept_value_not_written",
            Self::FormulaResultMissing => "formula_result_missing",
            Self::FormulaErrorUnsupported => "formula_error_unsupported",
            Self::StyleRangeTooLarge => "style_range_too_large",
            Self::NumberFormatTooLong => "number_format_too_long",
            Self::CsvFormulaPrefix => "csv_formula_prefix",
            Self::CalculationFailed => "calculation_failed",
        })
    }
}

/// One item in an export report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportNotice {
    /// Category of the notice.
    pub kind: ExportNoticeKind,
    /// Where the issue is, such as `Sheet1!A1` or a Sheet name.
    pub location: String,
    /// What happened, in plain words.
    pub detail: String,
}

/// What an export changed, clamped or could not save, before any file is written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    /// Output format.
    pub format: ExportFormat,
    /// Sheet chosen for CSV, when the format is CSV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    /// Count of CSV text cells that another app might run as a formula.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula_like_text_cells: Option<usize>,
    /// Things changed or clamped to fit Excel or CSV.
    #[serde(default)]
    pub notices: Vec<ExportNotice>,
    /// Short notes about choices, such as CSV encoding and line endings.
    #[serde(default)]
    pub notes: Vec<String>,
    /// True when Excel was asked to recalculate the workbook on load.
    #[serde(default)]
    pub recalculate_on_load: bool,
    /// Why recalculation on load was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recalculate_reason: Option<String>,
    /// True when the notice list reached its cap.
    #[serde(default)]
    pub truncated: bool,
}

impl ExportReport {
    pub(crate) fn new(format: ExportFormat) -> Self {
        Self {
            format,
            sheet: None,
            formula_like_text_cells: None,
            notices: Vec::new(),
            notes: Vec::new(),
            recalculate_on_load: false,
            recalculate_reason: None,
            truncated: false,
        }
    }

    pub(crate) fn notice(
        &mut self,
        kind: ExportNoticeKind,
        location: impl Into<String>,
        detail: impl Into<String>,
    ) {
        if self.notices.len() < MAX_EXPORT_NOTICES {
            self.notices.push(ExportNotice {
                kind,
                location: location.into(),
                detail: detail.into(),
            });
        } else {
            self.truncated = true;
        }
    }

    pub(crate) fn note(&mut self, note: impl Into<String>) {
        if self.notes.len() < MAX_EXPORT_NOTICES {
            self.notes.push(note.into());
        } else {
            self.truncated = true;
        }
    }

    pub(crate) fn require_recalculation(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        if !self.recalculate_on_load {
            self.recalculate_on_load = true;
            self.recalculate_reason = Some(reason.clone());
            self.note(format!("Excel will recalculate on load: {reason}"));
        }
    }
}

/// Choices for an export that do not change the Spreadsheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Prefix CSV text cells that could be run as formulas with an apostrophe.
    pub csv_escape_formulas: bool,
}

/// The exported bytes and the report of anything that had to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedSpreadsheet {
    /// File bytes ready to write on the person's machine.
    pub bytes: Vec<u8>,
    /// What changed, clamped or could not be saved.
    pub report: ExportReport,
    /// Revision of the Spreadsheet that was exported, when known.
    pub rev: Option<u64>,
}

/// A refusal to export, with a reason a person can act on.
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct ExportError {
    /// The reason the export was refused.
    pub message: String,
}

impl ExportError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Exports a Spreadsheet and its calculated results to Excel bytes.
pub fn export_xlsx(
    spreadsheet: &Spreadsheet,
    results: &ExportResults,
) -> Result<ExportedSpreadsheet, ExportError> {
    xlsx::write(spreadsheet, results)
}

/// Exports one Sheet's displayed values to CSV bytes.
///
/// `sheet_name` is required when the Spreadsheet has more than one Sheet and
/// must name an existing Sheet when given.
pub fn export_csv(
    spreadsheet: &Spreadsheet,
    results: &ExportResults,
    sheet_name: Option<&str>,
) -> Result<ExportedSpreadsheet, ExportError> {
    csv::write(spreadsheet, results, sheet_name, &ExportOptions::default())
}

/// Exports one Sheet's displayed values to CSV with explicit options.
pub fn export_csv_with_options(
    spreadsheet: &Spreadsheet,
    results: &ExportResults,
    sheet_name: Option<&str>,
    options: &ExportOptions,
) -> Result<ExportedSpreadsheet, ExportError> {
    csv::write(spreadsheet, results, sheet_name, options)
}
