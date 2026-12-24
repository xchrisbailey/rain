//! Importing Excel (.xlsx) and CSV files into a Spreadsheet.
//!
//! The entry points only read their source; nothing touches the vault until
//! the caller saves the resulting Spreadsheet. The report lists everything
//! that changed, was dropped, was kept as a Kept Value, or was not understood.

mod csv;
pub(crate) mod formula;
mod package;
pub mod report_text;
pub(crate) mod xlsx;
mod xml;

use std::fmt;
use std::io::Read as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{CellRef, CellValue, Spreadsheet, SpreadsheetDate, format_number};
use crate::domain::SpreadsheetPath;

/// Maximum source file size accepted for import (50 MB).
pub const MAX_IMPORT_FILE_BYTES: usize = 50 * 1024 * 1024;
/// Maximum unpacked bytes read from an xlsx package (500 MB).
pub const MAX_UNPACKED_BYTES: usize = 500 * 1024 * 1024;
/// Maximum zip entries accepted in one package.
pub const MAX_ZIP_ENTRIES: usize = 4_096;
/// Maximum nesting depth of any XML part.
pub const MAX_XML_DEPTH: usize = 128;
/// Maximum non-empty/styled/shared cells imported from one file.
pub const MAX_IMPORT_CELLS: usize = 1_000_000;
/// Maximum bytes of imported `.sheet` text a server accepts.
pub const MAX_IMPORT_TEXT_BYTES: usize = 200 * 1024 * 1024;
/// Maximum JSON body for an import request, allowing for JSON escaping of the
/// whole imported text limit (worst case six bytes per input byte).
pub const MAX_IMPORT_BODY_BYTES: usize = MAX_IMPORT_TEXT_BYTES * 6 + 1024 * 1024;
/// Maximum format rules produced by one import.
pub const MAX_IMPORT_FORMAT_RULES: usize = 200_000;
/// Maximum notices stored in each report list before the rest are summarised.
pub const MAX_REPORT_NOTICES: usize = 50_000;

/// The kind of source file being imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFormat {
    /// Excel workbook (.xlsx).
    Xlsx,
    /// Comma/tab/semicolon separated text.
    Csv,
}

/// Why something appeared in the import report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// Merged cells were split apart.
    MergedCells,
    /// Hidden rows were made visible.
    HiddenRows,
    /// Hidden columns were made visible.
    HiddenColumns,
    /// A hidden Sheet was made visible.
    HiddenSheet,
    /// Split panes were made frozen/ordinary panes.
    SplitPanes,
    /// Gridlines that were hidden are shown.
    Gridlines,
    /// Rich text runs inside a cell were flattened to plain text.
    RichText,
    /// A colour was mapped to the nearest named colour.
    Color,
    /// A named range was replaced by its ordinary range.
    NamedRange,
    /// A table structured reference became an ordinary range.
    TableReference,
    /// A table style or table definition was simplified to an ordinary range.
    TableStyle,
    /// An array formula was kept with its saved result.
    ArrayFormula,
    /// A time or duration could not be represented as a Rain value.
    TimeOrDuration,
    /// A style feature Rain does not support was dropped.
    Style,
    /// A chart was dropped.
    Chart,
    /// An image or drawing was dropped.
    Image,
    /// Comments were dropped.
    Comment,
    /// Data validation was dropped.
    DataValidation,
    /// Conditional formatting was dropped.
    ConditionalFormatting,
    /// A pivot table was dropped.
    PivotTable,
    /// Macros or VBA were dropped.
    Macro,
    /// A link to another workbook was dropped.
    ExternalLink,
    /// Cell hyperlinks were dropped.
    Hyperlink,
    /// Sheet or workbook protection was dropped.
    Protection,
    /// A filter or auto filter was dropped.
    Filter,
    /// Print settings were dropped.
    PrintSettings,
    /// An unknown package part was found and ignored.
    UnknownPart,
    /// An unknown XML element was found and ignored.
    UnknownElement,
    /// An unknown XML attribute was found and ignored.
    UnknownAttribute,
    /// An unknown relationship type was found and ignored.
    UnknownRelationship,
    /// An unknown extension URI was found and ignored.
    UnknownExtension,
    /// Some other unknown content was found and ignored.
    UnknownContent,
}

impl fmt::Display for NoticeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::MergedCells => "merged_cells",
            Self::HiddenRows => "hidden_rows",
            Self::HiddenColumns => "hidden_columns",
            Self::HiddenSheet => "hidden_sheet",
            Self::SplitPanes => "split_panes",
            Self::Gridlines => "gridlines",
            Self::RichText => "rich_text",
            Self::Color => "color",
            Self::NamedRange => "named_range",
            Self::TableReference => "table_reference",
            Self::TableStyle => "table_style",
            Self::ArrayFormula => "array_formula",
            Self::TimeOrDuration => "time_or_duration",
            Self::Style => "style",
            Self::Chart => "chart",
            Self::Image => "image",
            Self::Comment => "comment",
            Self::DataValidation => "data_validation",
            Self::ConditionalFormatting => "conditional_formatting",
            Self::PivotTable => "pivot_table",
            Self::Macro => "macro",
            Self::ExternalLink => "external_link",
            Self::Hyperlink => "hyperlink",
            Self::Protection => "protection",
            Self::Filter => "filter",
            Self::PrintSettings => "print_settings",
            Self::UnknownPart => "unknown_part",
            Self::UnknownElement => "unknown_element",
            Self::UnknownAttribute => "unknown_attribute",
            Self::UnknownRelationship => "unknown_relationship",
            Self::UnknownExtension => "unknown_extension",
            Self::UnknownContent => "unknown_content",
        };
        f.write_str(name)
    }
}

/// One entry in the changed, dropped or unknown lists of the report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportNotice {
    /// Category of the notice.
    pub kind: NoticeKind,
    /// Where the content was, such as `Sheet1!A1:C3`, a Sheet name, or a package part.
    pub location: String,
    /// What happened, in plain words.
    pub detail: String,
}

/// A Sheet that received a new name because Rain could not keep its old one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetRename {
    /// Original Sheet name from the file.
    pub from: String,
    /// New valid and unique Sheet name.
    pub to: String,
    /// Why the name changed.
    pub reason: String,
}

/// One formula turned into a Kept Value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptValueInfo {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
    /// Formula kept for a later export.
    pub formula: String,
    /// Saved result stored in the cell, if the file had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
    /// Why Rain does not calculate the formula.
    pub reason: String,
}

/// One formula whose Rain result differs from the result Excel saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultDifference {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
    /// Formula text.
    pub formula: String,
    /// Result saved by Excel.
    pub saved: String,
    /// Result Rain calculated.
    pub calculated: String,
    /// Why this difference is expected, when known (for example hidden rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How one CSV column was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CsvColumnOutcome {
    /// Read as dates.
    Dates,
    /// Read as numbers, with a decimal comma when `decimal_comma` is true.
    Numbers {
        /// True for a decimal comma (for example `12,50`).
        decimal_comma: bool,
    },
    /// Kept as text because Rain could not tell what it was.
    KeptText {
        /// Plain reason shown in the report.
        reason: String,
    },
}

/// One CSV column mentioned in the report (not part of the JSON report shape).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvColumnSummary {
    /// Column letter, such as `A`.
    pub column: String,
    /// Heading from the first row, if any.
    pub header: String,
    /// How the column was read.
    pub outcome: CsvColumnOutcome,
}

/// Everything imported or left behind, before anything is saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    /// Original file name.
    pub source: String,
    /// Source format.
    pub format: ImportFormat,
    /// Content changed to fit Rain.
    #[serde(default)]
    pub changed: Vec<ImportNotice>,
    /// Content dropped because Rain does not hold it.
    #[serde(default)]
    pub dropped: Vec<ImportNotice>,
    /// Content not understood and left out rather than silently ignored.
    #[serde(default)]
    pub unknown: Vec<ImportNotice>,
    /// Sheets renamed to be valid and unique in Rain.
    #[serde(default)]
    pub sheet_renames: Vec<SheetRename>,
    /// Formulas converted to Kept Values.
    #[serde(default)]
    pub kept_values: Vec<KeptValueInfo>,
    /// Cells whose recalculated result differs from the result Excel saved.
    #[serde(default)]
    pub result_differences: Vec<ResultDifference>,
    /// Notes about choices that are not losses, such as CSV encoding and delimiter.
    #[serde(default)]
    pub notes: Vec<String>,
    /// True when a notice list reached its cap and later entries were summarised.
    #[serde(default)]
    pub truncated: bool,
    /// CSV columns that were converted or kept as text (internal display data).
    #[serde(skip)]
    pub csv_columns: Vec<CsvColumnSummary>,
    /// True when every CSV cell was kept as text.
    #[serde(skip)]
    pub csv_all_text: bool,
}

impl ImportReport {
    pub(crate) fn new(source: impl Into<String>, format: ImportFormat) -> Self {
        Self {
            source: source.into(),
            format,
            changed: Vec::new(),
            dropped: Vec::new(),
            unknown: Vec::new(),
            sheet_renames: Vec::new(),
            kept_values: Vec::new(),
            result_differences: Vec::new(),
            notes: Vec::new(),
            truncated: false,
            csv_columns: Vec::new(),
            csv_all_text: false,
        }
    }

    pub(crate) fn csv_column(
        &mut self,
        column: impl Into<String>,
        header: impl Into<String>,
        outcome: CsvColumnOutcome,
    ) {
        self.csv_columns.push(CsvColumnSummary {
            column: column.into(),
            header: header.into(),
            outcome,
        });
    }

    fn cap<T>(list: &mut [T], truncated: &mut bool) {
        if list.len() >= MAX_REPORT_NOTICES {
            *truncated = true;
        }
    }

    pub(crate) fn changed(
        &mut self,
        kind: NoticeKind,
        location: impl Into<String>,
        detail: impl Into<String>,
    ) {
        Self::cap(&mut self.changed, &mut self.truncated);
        if self.changed.len() < MAX_REPORT_NOTICES {
            self.changed.push(ImportNotice {
                kind,
                location: location.into(),
                detail: detail.into(),
            });
        }
    }

    pub(crate) fn dropped(
        &mut self,
        kind: NoticeKind,
        location: impl Into<String>,
        detail: impl Into<String>,
    ) {
        Self::cap(&mut self.dropped, &mut self.truncated);
        if self.dropped.len() < MAX_REPORT_NOTICES {
            self.dropped.push(ImportNotice {
                kind,
                location: location.into(),
                detail: detail.into(),
            });
        }
    }

    pub(crate) fn unknown(
        &mut self,
        kind: NoticeKind,
        location: impl Into<String>,
        detail: impl Into<String>,
    ) {
        Self::cap(&mut self.unknown, &mut self.truncated);
        if self.unknown.len() < MAX_REPORT_NOTICES {
            self.unknown.push(ImportNotice {
                kind,
                location: location.into(),
                detail: detail.into(),
            });
        }
    }

    pub(crate) fn note(&mut self, note: impl Into<String>) {
        if self.notes.len() < MAX_REPORT_NOTICES {
            self.notes.push(note.into());
        } else {
            self.truncated = true;
        }
    }
}

/// Options that change how an import is read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOptions {
    /// Keep every CSV cell as text, with no number, date or boolean conversion.
    #[serde(default)]
    pub csv_all_text: bool,
}

/// A refusal to import a file, with a reason a person can act on.
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct ImportError {
    /// The reason the import was refused.
    pub message: String,
}

impl ImportError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// The result of reading an import source: the report and the Spreadsheet it would create.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportPlan {
    /// What changed, was dropped, was kept, or was unknown.
    pub report: ImportReport,
    /// The Spreadsheet that would be saved.
    pub spreadsheet: Spreadsheet,
}

impl ImportPlan {
    /// Canonical `.sheet` text for the Spreadsheet this plan would save.
    #[must_use]
    pub fn to_text(&self) -> String {
        self.spreadsheet.to_text()
    }
}

/// Picks a free vault path for an import, following the source file name.
///
/// Existing paths are compared case-insensitively so a case-insensitive file
/// system never overwrites a Spreadsheet. A free name gets ` (2)`, ` (3)`,
/// and so on; an explicit destination is checked by the caller.
pub fn free_import_target(
    source_file_name: &str,
    existing: &[String],
) -> Result<SpreadsheetPath, ImportError> {
    let file_name = Path::new(source_file_name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| source_file_name.to_owned());
    let stem = Path::new(&file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let mut cleaned = cleaned.trim().trim_start_matches('.').trim().to_owned();
    if cleaned.is_empty()
        || cleaned.eq_ignore_ascii_case(".rain")
        || cleaned.eq_ignore_ascii_case(".git")
    {
        cleaned = "Imported".to_owned();
    }
    let existing_lower: Vec<String> = existing.iter().map(|path| path.to_lowercase()).collect();
    for suffix in 1u32..=10_000 {
        let candidate = if suffix == 1 {
            format!("{cleaned}.sheet")
        } else {
            format!("{cleaned} ({suffix}).sheet")
        };
        if !existing_lower.contains(&candidate.to_lowercase()) {
            return SpreadsheetPath::new(&candidate)
                .map_err(|error| ImportError::new(error.to_string()));
        }
    }
    Err(ImportError::new(
        "could not find a free Spreadsheet name for the import",
    ))
}

/// Reads a source file and returns a plan without saving anything.
///
/// The file is opened read-only and never modified.
pub fn plan_import_file(path: &Path) -> Result<ImportPlan, ImportError> {
    plan_import_file_with_options(path, &ImportOptions::default())
}

/// Reads a source file with options and returns a plan without saving anything.
pub fn plan_import_file_with_options(
    path: &Path,
    options: &ImportOptions,
) -> Result<ImportPlan, ImportError> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| ImportError::new("import source has no file name"))?;
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".xls") {
        return Err(ImportError::new(
            "legacy .xls files are not supported; save the file as .xlsx or CSV",
        ));
    }
    let meta = std::fs::metadata(path)
        .map_err(|error| ImportError::new(format!("cannot read {file_name}: {error}")))?;
    if meta.len() > MAX_IMPORT_FILE_BYTES as u64 {
        return Err(ImportError::new(format!(
            "file is {} bytes; the import limit is {MAX_IMPORT_FILE_BYTES} bytes",
            meta.len()
        )));
    }
    let file = std::fs::File::open(path).map_err(|error| {
        ImportError::new(format!("cannot open {file_name} for reading: {error}"))
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_IMPORT_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ImportError::new(format!("cannot read {file_name}: {error}")))?;
    if bytes.len() > MAX_IMPORT_FILE_BYTES {
        return Err(ImportError::new(format!(
            "file exceeds the import limit of {MAX_IMPORT_FILE_BYTES} bytes"
        )));
    }
    plan_import_bytes_with_options(&file_name, &bytes, options)
}

/// Reads bytes with a source file name and returns a plan without touching the vault.
pub fn plan_import_bytes(file_name: &str, bytes: &[u8]) -> Result<ImportPlan, ImportError> {
    plan_import_bytes_with_options(file_name, bytes, &ImportOptions::default())
}

/// Reads bytes with options and returns a plan without touching the vault.
pub fn plan_import_bytes_with_options(
    file_name: &str,
    bytes: &[u8],
    options: &ImportOptions,
) -> Result<ImportPlan, ImportError> {
    if bytes.len() > MAX_IMPORT_FILE_BYTES {
        return Err(ImportError::new(format!(
            "file is {} bytes; the import limit is {MAX_IMPORT_FILE_BYTES} bytes",
            bytes.len()
        )));
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".xls") {
        return Err(ImportError::new(
            "legacy .xls files are not supported; save the file as .xlsx or CSV",
        ));
    }
    let format = if lower.ends_with(".xlsx") || lower.ends_with(".xlsm") {
        ImportFormat::Xlsx
    } else if lower.ends_with(".csv") || lower.ends_with(".tsv") {
        ImportFormat::Csv
    } else {
        return Err(ImportError::new(format!(
            "unsupported import file type for {file_name}; expected .xlsx or .csv"
        )));
    };
    let result = catch_unwind(AssertUnwindSafe(|| match format {
        ImportFormat::Csv => csv::plan(file_name, bytes, options),
        ImportFormat::Xlsx => xlsx::plan(file_name, bytes),
    }));
    match result {
        Ok(result) => result,
        Err(payload) => Err(ImportError::new(format!(
            "import refused after an internal parser failure: {}",
            panic_message(&*payload)
        ))),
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

/// Converts a cell value into the literal cell used for a Kept Value.
pub(crate) fn literal_for_cached(
    cached: &CachedValue,
    date_format: bool,
    date_system: xlsx::DateSystem,
) -> CellValue {
    match cached {
        CachedValue::Number(number) => {
            if date_format && let Some(date) = date_from_serial(*number, date_system) {
                CellValue::Date(date)
            } else {
                CellValue::Number(*number)
            }
        }
        CachedValue::Text(text) => CellValue::Text(text.clone()),
        CachedValue::Bool(value) => CellValue::Bool(*value),
        CachedValue::Error(error) => {
            if ironcalc_base::expressions::token::get_error_by_english_name(error.trim()).is_some()
            {
                CellValue::Formula(format!("={}", error.trim()))
            } else {
                CellValue::Text(error.clone())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CachedValue {
    Number(f64),
    Text(String),
    Bool(bool),
    Error(String),
}

pub(crate) fn date_from_serial(serial: f64, system: xlsx::DateSystem) -> Option<SpreadsheetDate> {
    if !serial.is_finite() || serial < 0.0 || serial >= 2_958_466.0 {
        return None;
    }
    let mut day = serial.floor() as i64;
    let mut fraction = serial - serial.floor();
    if fraction < 0.0 {
        fraction = 0.0;
    }
    if fraction >= 1.0 - 1e-12 {
        day += 1;
        fraction = 0.0;
    }
    if day == 0 {
        // Excel shows serial 0 as 0 January 1900; there is no such real date.
        return None;
    }
    let ymd = ironcalc_base::formatter::dates::serial_to_ymd(
        day,
        match system {
            xlsx::DateSystem::Excel1900 => ironcalc_base::types::DateSystem::Excel1900,
            xlsx::DateSystem::Excel1904 => ironcalc_base::types::DateSystem::Excel1904,
        },
    )
    .ok()?;
    if ymd.day == 0 || (ymd.year == 1900 && ymd.month == 2 && ymd.day == 29) {
        return None;
    }
    let date = chrono::NaiveDate::from_ymd_opt(ymd.year, ymd.month, ymd.day)?;
    if fraction <= 0.0 {
        return Some(SpreadsheetDate { date, time: None });
    }
    let total_nanos = (fraction * 86_400_000_000_000.0).round() as i64;
    let total_nanos = total_nanos.clamp(0, 86_400_000_000_000 - 1);
    let seconds = total_nanos / 1_000_000_000;
    let nanos = total_nanos % 1_000_000_000;
    let time = chrono::NaiveTime::from_hms_nano_opt(
        (seconds / 3_600) as u32,
        ((seconds % 3_600) / 60) as u32,
        (seconds % 60) as u32,
        nanos as u32,
    )?;
    Some(SpreadsheetDate {
        date,
        time: Some(time),
    })
}

/// Returns a Sheet name Rain accepts, or a reason it cannot be kept verbatim.
pub(crate) fn rain_sheet_name_problem(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("Sheet name is empty");
    }
    if name.trim() != name {
        return Some("Sheet name has leading or trailing whitespace");
    }
    if name.chars().any(char::is_control) {
        return Some("Sheet name contains a control character");
    }
    None
}

/// Builds a valid Sheet name from a file stem.
pub(crate) fn sheet_name_from_stem(stem: &str) -> String {
    let cleaned: String = stem
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Sheet1".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Picks a unique valid Sheet name, appending ` (2)`, ` (3)`, and so on.
pub(crate) fn unique_sheet_name(base: &str, used: &[String]) -> String {
    let base = sheet_name_from_stem(base);
    if !used.iter().any(|name| name.eq_ignore_ascii_case(&base)) {
        return base;
    }
    for suffix in 2u32..=100_000 {
        let candidate = format!("{base} ({suffix})");
        if !used
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    format!("{base} ({})", 100_001)
}

/// Formats a cached value for the report.
pub(crate) fn describe_cached(value: &CachedValue) -> String {
    match value {
        CachedValue::Number(n) => format_number(*n),
        CachedValue::Text(s) => s.clone(),
        CachedValue::Bool(true) => "TRUE".to_owned(),
        CachedValue::Bool(false) => "FALSE".to_owned(),
        CachedValue::Error(e) => e.clone(),
    }
}
