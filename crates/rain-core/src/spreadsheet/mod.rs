//! Spreadsheet file model, format codec, and range reads.
//!
//! The public types here contain domain data only; file syntax lives in the
//! private `codec` module. The format is documented on [`Spreadsheet::parse`]
//! and [`Spreadsheet::to_text`].
//!
//! Format rules not fixed by the spec are chosen for exact round trips:
//! - The first line is `# rain-spreadsheet 1`. Any other version is rejected.
//! - Sheets are written in order, separated by one blank line. A sheet name is
//!   trimmed, non-empty, has no control characters, and is unique per file
//!   ignoring case because formulas compare sheet names case-insensitively.
//! - `@rows N` starts at row N and column A; `@rows N COL` starts at letter
//!   column COL. Within a run a non-empty line is one row and an empty line is
//!   an empty row; empty lines before a directive or end of file end the run
//!   and mean nothing. A line starting with `@` or `#` ends a run, so placing
//!   one inside rows makes later row lines a problem; write a leading apostrophe
//!   (`'`) to keep that cell as text. Several runs may write the same row; later
//!   cells on the same row win.
//! - Cells use tabs between columns. `\\`, `\t`, `\n` and `\r` escape backslash,
//!   tab, newline and carriage return. Lines may end in LF or CRLF; a trailing
//!   CR at line end is the CRLF terminator, while a literal CR in a cell uses
//!   `\r`. Leading `'` forces text and is doubled on text that starts with `'`.
//!   Text that would otherwise read as a number, ISO date/time, `TRUE`, `FALSE`,
//!   or a formula also gets `'`. A first cell whose text starts with `@` or `#`
//!   gets `'` so it cannot start a directive or comment.
//! - Numbers are finite decimal literals without separators. A whole-number
//!   literal is a number only when writing that number back produces the same
//!   digits, so leading zeros (`02139`) and over-precision integers are text.
//!   Decimal literals with a needless leading zero (`00.5`) are text; trailing
//!   fractional zeros are allowed (`1200.50` is the number 1200.5). Dates are
//!   `YYYY-MM-DD` or `THH:MM[:SS[.fraction]]` with seconds 00..59 (leap second
//!   `23:59:60` is text); formulas start `=`.
//! - `@columns A=130 B=96` updates column widths; later entries win.
//! - `@frozen rows=1 columns=1` sets frozen panes; omitted keys are zero and
//!   the last such line wins.
//! - `@format TARGET STYLES` accepts a cell/range (`A1`, `A1:C4`), columns
//!   (`A:C`), or rows (`1:4`), then any of: `bold`, `italic`, `underline`,
//!   `strike`; their off forms `bold=off`, `italic=off`, `underline=off`,
//!   `strike=off`; `align=auto|left|center|right`; `text=auto|COLOR`;
//!   `fill=none|COLOR`; and one double-quoted number format, where `""` is the
//!   general format. Colors are `rose|amber|green|blue|violet|grey`. Rules apply
//!   in order per attribute, so later lines win including turning an attribute
//!   off; [`Sheet::cell_format`] resolves the resulting format for a cell.
//!   Quoted strings escape `\\` and `"`.
//! - `@condfmt RANGE OP [ARGS] TONE` adds a conditional formatting rule for
//!   a cell range such as `B2:B20 gt 1000 green`. Operators are `gt`, `lt`,
//!   `gte`, `lte`, `eq`, `not_eq`, `between`, `contains` and `not_empty`;
//!   text values use double quotes with `\\` and `"` escapes; tones are
//!   `green|amber|red|blue|violet|accent`. Unknown or malformed `@condfmt`
//!   lines are preserved verbatim.
//! - `@chart ID bar|line|pie RANGE "TITLE"` defines a vector chart over a
//!   cell range; quotes escape `\\` and `"`. Unknown chart kinds or malformed
//!   chart lines are preserved verbatim as unknown `@` lines.
//! - `@kept CELL =FORMULA` stores a kept formula using the same cell escapes.
//! - Unknown `@` lines and `#` comments are preserved verbatim at their place
//!   within the sheet (or in the file preamble before the first sheet).
//! - The writer uses canonical order within each sheet: columns, frozen panes,
//!   format rules, conditional formatting rules, charts, kept values, then `@rows` runs. Consecutive rows share a run
//!   unless starting a new run is shorter than padding with tabs; a row with
//!   far-apart cells may therefore use more than one `@rows` run.
//! - Parsing never writes to disk. Malformed, newer-version or non-UTF-8 files
//!   are returned as damaged plain text naming the problem.

mod calc;
mod chart;
mod clipboard;
mod codec;
mod edit;
mod engine;
pub mod export;
mod fill;
mod format;
mod formula;
mod formula_text;
pub mod import;
mod sort;
pub use export::{
    ExportError, ExportFormat, ExportNotice, ExportNoticeKind, ExportOptions, ExportReport,
    ExportResults, ExportedSpreadsheet, export_csv, export_csv_with_options, export_xlsx,
};
mod structure;

pub use calc::{
    CANCELLATION_REASON, CalcCancelToken, CommittedSpreadsheetEdit, PREPARED_READ_ATTEMPTS,
    PreparedReadSelection, PreparedSpreadsheetRead, PreparedSpreadsheetReadOutcome,
    SpreadsheetDisplaySnapshot,
};
pub(crate) use calc::{CalcQuery, PrecomputedStructural};
pub(crate) use calc::{
    Digest as CalcDigest, EditCalculationRequest, EditCellChange, IndexCalcMode, IndexCalcOutcome,
    SpreadsheetCalculations, Validator, file_validator,
};
pub use chart::{ChartKind, MAX_CHART_TITLE, MAX_SHEET_CHARTS, SheetChart};
pub use clipboard::{
    CellEditRestore, CellRestoreEntry, ClipboardBlock, ClipboardCell, ClipboardFormatRule,
    ClipboardSource, MAX_CLIPBOARD_CELLS, RAIN_SHEET_CLIPBOARD_MIME, SheetCellRestore,
    block_from_tsv, copy_block, decode_tsv, encode_tsv,
};
pub use edit::{
    AppliedEdit, CellAssignment, CellAssignments, CellInput, ClearCell, ClearTargets, ColumnWidth,
    ColumnWidthsRestore, EditBatch, EditError, EditOp, FormatsRestore, FrozenRestore,
    MAX_CONDITIONAL_FORMAT_RULES, MAX_EDIT_CELLS, SheetCellRef, encode_typed_cell,
    parse_typed_cell, typed_cell_text,
};
pub(crate) use engine::{Engine, EngineError, EngineResult, verify_formula_references};
pub use fill::fill_preview_value;
pub use format::{
    CondFormatOp, CondFormatTone, ConditionalFormatRule, apply_format_rule, restored_formats,
    simplify_format_rules, whole_sheet_target,
};
pub use formula::{
    FormulaReference, ReferenceCell, ReferenceKind, adjust_formula, formula_references,
    quote_sheet_name,
};
pub use sort::{SortColumn, SortDirection, SortRestore};
pub use structure::{
    ColumnsRestore, FormulaOverride, FormulaRestore, RowsRestore, SheetRestore, SheetSnapshot,
    StructureChange, StructureMove,
};
pub(crate) use structure::{apply_structural, is_structural, validate_structural};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{NaiveDate, NaiveTime, Timelike};
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::SpreadsheetPath;

/// Maximum row count in a Spreadsheet (matching Excel).
pub const MAX_ROWS: u32 = 1_048_576;
/// Maximum column count in a Spreadsheet (matching Excel; column `XFD`).
pub const MAX_COLUMNS: u32 = 16_384;
/// Maximum cells returned by one range read.
pub const MAX_READ_CELLS: usize = 2_000;
/// Maximum JSON body size accepted for one Edit Batch (64 MiB).
pub const MAX_EDIT_BODY_BYTES: usize = 64 * 1024 * 1024;
/// Current on-disk format version.
pub const FILE_VERSION: u32 = 1;

/// Generates a fresh random origin token for one editing window.
///
/// The server uses it only to recognise that window's own earlier cell
/// revisions; it is never written to a file, event, reply or log.
#[must_use]
pub fn new_edit_origin() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static FALLBACK: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos() as u64);
        let counter = FALLBACK.fetch_add(1, Ordering::Relaxed);
        bytes[..8].copy_from_slice(&nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes());
        bytes[8..].copy_from_slice(&counter.to_le_bytes());
    }
    hex::encode(bytes)
}

/// Every formula error code Rain can show in a cell.
pub const FORMULA_ERROR_CODES: &[&str] = &[
    "#NULL!", "#DIV/0!", "#VALUE!", "#REF!", "#NAME?", "#NUM!", "#N/A", "#ERROR!", "#N/IMPL",
    "#SPILL!", "#CALC!", "#CIRC!",
];
/// Maximum characters allowed in one cell value.
pub const CELL_TEXT_LIMIT: usize = 32_767;
/// Maximum changed results and new errors returned by one edit reply.
pub const MAX_CHANGED_RESULTS: usize = 200;
/// Narrowest column width that can be saved, so a column can always be found again.
pub const MIN_COLUMN_WIDTH: u32 = 24;
/// Widest column width that can be saved.
pub const MAX_COLUMN_WIDTH: u32 = 2048;

/// A compact range of cells whose contents or results changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedRange {
    /// Sheet name.
    pub sheet: String,
    /// Inclusive cell range.
    pub range: CellRange,
}

/// A 1-based cell address (`A1` is row 1, column 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CellRef {
    /// 1-based row number.
    pub row: u32,
    /// 1-based column number.
    pub column: u32,
}

impl CellRef {
    /// Creates a cell address without validating bounds.
    #[must_use]
    pub const fn new(row: u32, column: u32) -> Self {
        Self { row, column }
    }

    /// Parses an A1-style address such as `B12` (letters are case-insensitive).
    pub fn parse_a1(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("cell address cannot be empty".to_owned());
        }
        let split = s
            .find(|c: char| c.is_ascii_digit())
            .ok_or_else(|| format!("invalid cell address '{raw}'"))?;
        let (letters, digits) = s.split_at(split);
        if letters.is_empty()
            || !letters.bytes().all(|b| b.is_ascii_alphabetic())
            || digits.is_empty()
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid cell address '{raw}'"));
        }
        let column = parse_column_letters(letters)
            .ok_or_else(|| format!("invalid cell column in '{raw}'"))?;
        let row: u32 = digits
            .parse()
            .map_err(|_| format!("invalid cell row in '{raw}'"))?;
        if row == 0 || row > MAX_ROWS || column == 0 || column > MAX_COLUMNS {
            return Err(format!("cell address out of range: '{raw}'"));
        }
        Ok(Self { row, column })
    }

    /// Returns the A1-style address (`A1`).
    #[must_use]
    pub fn to_a1(self) -> String {
        format!("{}{}", column_letters(self.column), self.row)
    }
}

impl fmt::Display for CellRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", column_letters(self.column), self.row)
    }
}

impl FromStr for CellRef {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_a1(s)
    }
}

impl TryFrom<String> for CellRef {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse_a1(&value)
    }
}

impl From<CellRef> for String {
    fn from(value: CellRef) -> Self {
        value.to_a1()
    }
}

/// A rectangular inclusive cell range (`A1:C4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CellRange {
    /// Top-left cell.
    pub start: CellRef,
    /// Bottom-right cell.
    pub end: CellRef,
}

impl CellRange {
    /// Creates a range, rejecting bounds outside the sheet limits or reversed corners.
    pub fn new(start: CellRef, end: CellRef) -> Result<Self, String> {
        if start.row == 0
            || start.column == 0
            || end.row == 0
            || end.column == 0
            || start.row > MAX_ROWS
            || end.row > MAX_ROWS
            || start.column > MAX_COLUMNS
            || end.column > MAX_COLUMNS
        {
            return Err("range is outside spreadsheet limits".to_owned());
        }
        if start.row > end.row || start.column > end.column {
            return Err("range start must be before or equal to range end".to_owned());
        }
        Ok(Self { start, end })
    }

    /// Creates a single-cell range.
    #[must_use]
    pub const fn single(cell: CellRef) -> Self {
        Self {
            start: cell,
            end: cell,
        }
    }

    /// Parses `A1` or `A1:C4` (whitespace trimmed).
    pub fn parse_a1(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if let Some((a, b)) = s.split_once(':') {
            let start = CellRef::parse_a1(a)?;
            let end = CellRef::parse_a1(b)?;
            Self::new(start, end)
        } else {
            Ok(Self::single(CellRef::parse_a1(s)?))
        }
    }

    /// Returns true when `cell` lies inside this range.
    #[must_use]
    pub const fn contains(&self, cell: CellRef) -> bool {
        cell.row >= self.start.row
            && cell.row <= self.end.row
            && cell.column >= self.start.column
            && cell.column <= self.end.column
    }
}

impl fmt::Display for CellRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}:{}", self.start, self.end)
        }
    }
}

impl FromStr for CellRange {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_a1(s)
    }
}

impl TryFrom<String> for CellRange {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse_a1(&value)
    }
}

impl From<CellRange> for String {
    fn from(value: CellRange) -> Self {
        value.to_string()
    }
}

/// An ISO calendar date with an optional time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SpreadsheetDate {
    /// Calendar date.
    pub date: NaiveDate,
    /// Optional local time.
    pub time: Option<NaiveTime>,
}

impl SpreadsheetDate {
    /// Parses `YYYY-MM-DD` or `YYYY-MM-DDTHH:MM[:SS[.fraction]]`.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() == 10 {
            return NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()
                .map(|date| Self { date, time: None });
        }
        let (date_part, time_part) = raw.split_once('T')?;
        if let Some(second_part) = time_part.split(':').nth(2) {
            let seconds = second_part.split('.').next().unwrap_or("");
            let value = seconds.parse::<u32>().ok()?;
            if value >= 60 {
                return None;
            }
        }
        let date = NaiveDate::parse_from_str(date_part, "%Y-%m-%d").ok()?;
        let time = NaiveTime::parse_from_str(time_part, "%H:%M:%S%.f")
            .or_else(|_| NaiveTime::parse_from_str(time_part, "%H:%M"))
            .ok()?;
        Some(Self {
            date,
            time: Some(time),
        })
    }

    /// Formats the canonical ISO representation.
    #[must_use]
    pub fn to_iso(self) -> String {
        match self.time {
            None => self.date.format("%Y-%m-%d").to_string(),
            Some(time) => {
                let base = format!(
                    "{}T{}",
                    self.date.format("%Y-%m-%d"),
                    time.format("%H:%M:%S")
                );
                let nanos = time.nanosecond();
                if nanos == 0 {
                    base
                } else {
                    format!("{base}.{:09}", nanos)
                        .trim_end_matches('0')
                        .to_owned()
                }
            }
        }
    }
}

impl fmt::Display for SpreadsheetDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_iso())
    }
}

/// Typed contents of one non-empty cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum CellValue {
    /// Plain text.
    Text(String),
    /// Finite number.
    Number(f64),
    /// Boolean value.
    Bool(bool),
    /// ISO date with optional time.
    Date(SpreadsheetDate),
    /// Formula exactly as written, including the leading `=`.
    Formula(String),
}

impl fmt::Display for CellValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(s) => f.write_str(s),
            Self::Number(n) => f.write_str(&format_number(*n)),
            Self::Bool(true) => f.write_str("TRUE"),
            Self::Bool(false) => f.write_str("FALSE"),
            Self::Date(d) => f.write_str(&d.to_iso()),
            Self::Formula(s) => f.write_str(s),
        }
    }
}

/// Frozen row and column counts for a Sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenPanes {
    /// Number of frozen rows from the top.
    pub rows: u32,
    /// Number of frozen columns from the left.
    pub columns: u32,
}

impl FrozenPanes {
    /// Returns true when no panes are frozen.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rows == 0 && self.columns == 0
    }
}

/// Horizontal alignment for formatted cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Alignment {
    /// Automatic/default alignment (not explicitly left, center or right).
    #[default]
    Auto,
    /// Left aligned.
    Left,
    /// Centered.
    Center,
    /// Right aligned.
    Right,
}

impl Alignment {
    /// Returns the format spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    /// Parses a format spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "left" => Some(Self::Left),
            "center" => Some(Self::Center),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Alignment {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct AlignmentVisitor;
        impl Visitor<'_> for AlignmentVisitor {
            type Value = Alignment;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("alignment: one of auto, left, center, right")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Alignment::parse(value).ok_or_else(|| {
                    E::custom(format!(
                        "align must be one of auto, left, center, right; got '{value}'"
                    ))
                })
            }
        }
        deserializer.deserialize_str(AlignmentVisitor)
    }
}

/// Named colors available for cell text and fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamedColor {
    /// Rose.
    Rose,
    /// Amber.
    Amber,
    /// Green.
    Green,
    /// Blue.
    Blue,
    /// Violet.
    Violet,
    /// Grey.
    Grey,
}

impl NamedColor {
    /// Returns the format spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rose => "rose",
            Self::Amber => "amber",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Violet => "violet",
            Self::Grey => "grey",
        }
    }

    /// Parses a format spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "rose" => Some(Self::Rose),
            "amber" => Some(Self::Amber),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "violet" => Some(Self::Violet),
            "grey" => Some(Self::Grey),
            _ => None,
        }
    }
}

/// A rule's choice for text or fill color: leave earlier rules alone, clear
/// the color, or set a named color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorChoice {
    /// Clear to no color (spelled `auto` for text and `none` for fill).
    Auto,
    /// Set a named color.
    Named(NamedColor),
}

/// Format attributes named by one `@format` rule.
///
/// `None` means unset (do not change earlier rules). Boolean attributes use
/// `Some(true)` for on and `Some(false)` for `=off`; alignment uses
/// [`Alignment::Auto`] to clear; number formats use `Some("")` for general.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellFormat {
    /// Bold text: `None` unset, `Some(true)` bold, `Some(false)` `bold=off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    /// Italic text: `None` unset, `Some(true)` italic, `Some(false)` `italic=off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    /// Underlined text: `None` unset, `Some(true)` underline, `Some(false)` `underline=off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    /// Struck-through text: `None` unset, `Some(true)` strike, `Some(false)` `strike=off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strike: Option<bool>,
    /// Horizontal alignment; `Some(Alignment::Auto)` clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Alignment>,
    /// Text color choice; `Some(ColorChoice::Auto)` clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ColorChoice>,
    /// Fill color choice; `Some(ColorChoice::Auto)` clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<ColorChoice>,
    /// Spreadsheet number format; `Some("")` clears to general.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_format: Option<String>,
}

impl CellFormat {
    /// Returns true when no attribute is mentioned by the rule.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bold.is_none()
            && self.italic.is_none()
            && self.underline.is_none()
            && self.strike.is_none()
            && self.align.is_none()
            && self.text.is_none()
            && self.fill.is_none()
            && self.number_format.is_none()
    }
}

/// The format that applies to one cell after applying matching rules in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCellFormat {
    /// Whether text is bold.
    pub bold: bool,
    /// Whether text is italic.
    pub italic: bool,
    /// Whether text is underlined.
    pub underline: bool,
    /// Whether text is struck through.
    pub strike: bool,
    /// Resolved horizontal alignment (`Auto` when untouched).
    pub align: Alignment,
    /// Resolved text color, or `None` for normal text.
    pub text: Option<NamedColor>,
    /// Resolved fill color, or `None` for no fill.
    pub fill: Option<NamedColor>,
    /// Resolved number format, or `None` for general.
    pub number_format: Option<String>,
}

impl<'de> Deserialize<'de> for ColorChoice {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ColorChoiceVisitor;
        const ALLOWED: &str =
            "rose, amber, green, blue, violet, grey, none, auto (or {\"named\": \"blue\"})";
        impl<'de> Visitor<'de> for ColorChoiceVisitor {
            type Value = ColorChoice;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a colour: one of {ALLOWED}")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "auto" | "none" => Ok(ColorChoice::Auto),
                    other => NamedColor::parse(other)
                        .map(ColorChoice::Named)
                        .ok_or_else(|| {
                            E::custom(format!("colour must be one of {ALLOWED}; got '{other}'"))
                        }),
                }
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(de::Error::custom(format!(
                        "colour must be one of {ALLOWED}"
                    )));
                };
                if key != "named" {
                    return Err(de::Error::custom(format!(
                        "colour object key must be 'named' (one of {ALLOWED}); got '{key}'"
                    )));
                }
                let raw = map.next_value::<String>()?;
                let color = NamedColor::parse(&raw).ok_or_else(|| {
                    de::Error::custom(format!("colour must be one of {ALLOWED}; got '{raw}'"))
                })?;
                Ok(ColorChoice::Named(color))
            }
        }
        deserializer.deserialize_any(ColorChoiceVisitor)
    }
}

/// Target of a format rule: a cell/range, whole columns, or whole rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(into = "FormatRangeRepr")]
pub enum FormatRange {
    /// Cell or rectangular range.
    Cells(CellRange),
    /// Whole columns \`from..=to\`.
    Columns {
        /// First column (1-based).
        from: u32,
        /// Last column (1-based).
        to: u32,
    },
    /// Whole rows \`from..=to\`.
    Rows {
        /// First row (1-based).
        from: u32,
        /// Last row (1-based).
        to: u32,
    },
}

/// JSON shape for FormatRange; serde's tagged newtype cannot hold a string-valued range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum FormatRangeRepr {
    Cells { range: CellRange },
    Columns { from: u32, to: u32 },
    Rows { from: u32, to: u32 },
}

impl From<FormatRange> for FormatRangeRepr {
    fn from(value: FormatRange) -> Self {
        match value {
            FormatRange::Cells(range) => Self::Cells { range },
            FormatRange::Columns { from, to } => Self::Columns { from, to },
            FormatRange::Rows { from, to } => Self::Rows { from, to },
        }
    }
}

impl From<FormatRangeRepr> for FormatRange {
    fn from(value: FormatRangeRepr) -> Self {
        match value {
            FormatRangeRepr::Cells { range } => Self::Cells(range),
            FormatRangeRepr::Columns { from, to } => Self::Columns { from, to },
            FormatRangeRepr::Rows { from, to } => Self::Rows { from, to },
        }
    }
}

impl FormatRange {
    /// Parses a compact JSON/CLI target string: A1, B2:C5, A:C, 2:4 or * for the whole Sheet.
    pub fn parse_input(raw: &str) -> Result<Self, String> {
        let text = raw.trim();
        if text == "*" || text.eq_ignore_ascii_case("all") {
            return Ok(whole_sheet_target());
        }
        let allowed = "allowed: A1, B2:C5, A:C, 2:4, * (whole Sheet), or {\"kind\": \"cells\", \"range\": \"B2:C5\"}";
        if text.is_empty() {
            return Err(format!("format range is empty; {allowed}"));
        }
        if let Some((a, b)) = text.split_once(':') {
            if a.is_empty() || b.is_empty() {
                return Err(format!("invalid format range '{raw}'; {allowed}"));
            }
            if a.chars().all(|c| c.is_ascii_digit()) && b.chars().all(|c| c.is_ascii_digit()) {
                let from: u32 = a
                    .parse()
                    .map_err(|_| format!("invalid row '{a}' in format range; {allowed}"))?;
                let to: u32 = b
                    .parse()
                    .map_err(|_| format!("invalid row '{b}' in format range; {allowed}"))?;
                if from == 0 || to == 0 || from > to || to > MAX_ROWS {
                    return Err(format!(
                        "invalid row range '{raw}': rows must be between 1 and {MAX_ROWS} with start <= end; {allowed}"
                    ));
                }
                return Ok(FormatRange::Rows { from, to });
            }
            if a.chars().all(|c| c.is_ascii_alphabetic())
                && b.chars().all(|c| c.is_ascii_alphabetic())
            {
                let from = parse_column_letters(a)
                    .ok_or_else(|| format!("invalid column '{a}' in format range; {allowed}"))?;
                let to = parse_column_letters(b)
                    .ok_or_else(|| format!("invalid column '{b}' in format range; {allowed}"))?;
                if from == 0 || to == 0 || from > to || to > MAX_COLUMNS {
                    return Err(format!(
                        "invalid column range '{raw}': columns must be between A and XFD with start <= end; {allowed}"
                    ));
                }
                return Ok(FormatRange::Columns { from, to });
            }
            let range = CellRange::parse_a1(text)
                .map_err(|reason| format!("invalid format range '{raw}': {reason}; {allowed}"))?;
            return Ok(FormatRange::Cells(range));
        }
        let cell = CellRef::parse_a1(text)
            .map_err(|reason| format!("invalid format range '{raw}': {reason}; {allowed}"))?;
        Ok(FormatRange::Cells(CellRange::single(cell)))
    }
}

impl<'de> Deserialize<'de> for FormatRange {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Input {
            Text(String),
            Object(FormatRangeRepr),
        }
        match Input::deserialize(deserializer)? {
            Input::Text(text) => FormatRange::parse_input(&text).map_err(de::Error::custom),
            Input::Object(object) => Ok(object.into()),
        }
    }
}

impl fmt::Display for FormatRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cells(range) => write!(f, "{range}"),
            Self::Columns { from, to } => {
                write!(f, "{}:{}", column_letters(*from), column_letters(*to))
            }
            Self::Rows { from, to } => write!(f, "{from}:{to}"),
        }
    }
}

/// Resolves the formatting that applies to `cell` after all matching rules.
#[must_use]
pub fn resolve_format(rules: &[FormatRule], cell: CellRef) -> ResolvedCellFormat {
    let mut resolved = ResolvedCellFormat::default();
    for rule in rules {
        if !format_range_contains(&rule.target, cell) {
            continue;
        }
        if let Some(value) = rule.format.bold {
            resolved.bold = value;
        }
        if let Some(value) = rule.format.italic {
            resolved.italic = value;
        }
        if let Some(value) = rule.format.underline {
            resolved.underline = value;
        }
        if let Some(value) = rule.format.strike {
            resolved.strike = value;
        }
        if let Some(value) = rule.format.align {
            resolved.align = value;
        }
        if let Some(choice) = rule.format.text {
            resolved.text = match choice {
                ColorChoice::Auto => None,
                ColorChoice::Named(color) => Some(color),
            };
        }
        if let Some(choice) = rule.format.fill {
            resolved.fill = match choice {
                ColorChoice::Auto => None,
                ColorChoice::Named(color) => Some(color),
            };
        }
        if let Some(number_format) = &rule.format.number_format {
            resolved.number_format = if number_format.is_empty() {
                None
            } else {
                Some(number_format.clone())
            };
        }
    }
    resolved
}

fn format_range_contains(target: &FormatRange, cell: CellRef) -> bool {
    match target {
        FormatRange::Cells(range) => range.contains(cell),
        FormatRange::Columns { from, to } => cell.column >= *from && cell.column <= *to,
        FormatRange::Rows { from, to } => cell.row >= *from && cell.row <= *to,
    }
}

/// One ordered formatting rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatRule {
    /// Cells/rows/columns the rule applies to.
    pub target: FormatRange,
    /// Attributes set by this rule.
    pub format: CellFormat,
}

/// A comment or unknown `@` line retained verbatim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PreservedLine {
    pub(super) text: String,
    pub(super) anchor: ExtraAnchor,
}

/// Placement anchor inside a sheet's canonical line order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum ExtraAnchor {
    AfterSheet,
    AfterColumns,
    AfterFrozen,
    AfterFormat(usize),
    AfterCondFmt(usize),
    AfterChart(usize),
    AfterKept(CellRef),
    BeforeRow(u32),
}

/// One named grid inside a [`Spreadsheet`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    /// Sheet name shown on the tab.
    pub name: String,
    /// Sparse non-empty cells keyed by address.
    pub cells: BTreeMap<CellRef, CellValue>,
    /// Column widths keyed by 1-based column number.
    pub column_widths: BTreeMap<u32, u32>,
    /// Frozen panes.
    pub frozen: FrozenPanes,
    /// Ordered format rules (later rules win per attribute).
    pub formats: Vec<FormatRule>,
    /// Ordered plain-text conditional formatting rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_formats: Vec<ConditionalFormatRule>,
    /// Kept formulas keyed by cell, including leading `=`.
    pub kept_values: BTreeMap<CellRef, String>,
    /// Vector charts defined on this Sheet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub charts: Vec<SheetChart>,
    #[serde(skip)]
    pub(super) preserved: Vec<PreservedLine>,
}

impl Sheet {
    /// Creates an empty Sheet with the given name.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cells: BTreeMap::new(),
            column_widths: BTreeMap::new(),
            frozen: FrozenPanes::default(),
            formats: Vec::new(),
            conditional_formats: Vec::new(),
            kept_values: BTreeMap::new(),
            charts: Vec::new(),
            preserved: Vec::new(),
        }
    }

    /// Returns the smallest range covering all non-empty cells, if any.
    #[must_use]
    pub fn used_range(&self) -> Option<CellRange> {
        let mut iter = self.cells.keys();
        let first = *iter.next()?;
        let mut min_row = first.row;
        let mut max_row = first.row;
        let mut min_col = first.column;
        let mut max_col = first.column;
        for cell in iter {
            min_row = min_row.min(cell.row);
            max_row = max_row.max(cell.row);
            min_col = min_col.min(cell.column);
            max_col = max_col.max(cell.column);
        }
        Some(CellRange {
            start: CellRef::new(min_row, min_col),
            end: CellRef::new(max_row, max_col),
        })
    }

    /// Resolves the formatting that applies to `cell` after all matching rules.
    ///
    /// Rules apply in order per attribute; a rule that mentions an attribute
    /// replaces the earlier value, including clearing it.
    #[must_use]
    pub fn cell_format(&self, cell: CellRef) -> ResolvedCellFormat {
        resolve_format(&self.formats, cell)
    }

    fn overview(&self) -> SheetOverview {
        SheetOverview {
            name: self.name.clone(),
            cells: self.cells.len(),
            used_range: self.used_range(),
            frozen: self.frozen,
            column_widths: self.column_widths.clone(),
            formats: self.formats.len(),
            conditional_formats: self.conditional_formats.clone(),
            kept_values: self.kept_values.len(),
            format_rules: self.formats.clone(),
            kept_cells: self.kept_values.keys().copied().collect(),
            charts: self.charts.clone(),
        }
    }
}

/// Type of a cell's displayed result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellValueType {
    /// No value.
    Empty,
    /// Numeric value.
    Number,
    /// Text value.
    Text,
    /// Boolean value.
    Boolean,
    /// Date value.
    Date,
    /// Error value.
    Error,
}

/// One cell returned by a range read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetCell {
    /// Cell address.
    pub cell: CellRef,
    /// Cell contents as stored in the file, with formulas kept exactly as typed.
    /// Kept Values carry their kept formula here.
    pub contents: CellValue,
    /// Value shown for the cell after applying its saved number format.
    pub displayed: String,
    /// Type of the displayed result.
    #[serde(rename = "type")]
    pub value_type: CellValueType,
    /// Error code shown by the cell, when it is an error.
    #[serde(default)]
    pub error: Option<String>,
    /// Cell where the error started, when the engine knows it (for example Sheet1!B2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_origin: Option<String>,
    /// Engine-provided detail for the error, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
    /// True for a live result; false for a Kept Value or failed calculation.
    pub live: bool,
    /// True when this cell's result was calculated (or is a normal literal).
    pub calculated: bool,
    /// True for a spilled result that has no stored contents of its own.
    #[serde(default, skip_serializing_if = "is_false")]
    pub spilled: bool,
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}

/// A capped page of cells from one Sheet range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellPage {
    /// Returned cells in row-major order.
    pub cells: Vec<SheetCell>,
    /// Next cell to pass as `from` when more cells remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<CellRef>,
}

/// Sum, average and filled-cell count for one range of a Sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpreadsheetStats {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
    /// Sheet name.
    pub sheet: String,
    /// Requested range.
    pub range: CellRange,
    /// Sum of numeric results in the range.
    pub sum: f64,
    /// Average of numeric results, or `None` when there are none.
    pub average: Option<f64>,
    /// Number of filled cells in the range.
    pub count: usize,
    /// Number of numeric results in the range (used to combine visible row runs).
    #[serde(default)]
    pub numeric_count: usize,
    /// First parse problem when the file is malformed or newer.
    #[serde(default)]
    pub problem: Option<SpreadsheetParseError>,
    /// Raw file text when the file is malformed or newer.
    #[serde(default)]
    pub text: Option<String>,
    /// Reason calculation failed (timeout, panic, or capacity).
    #[serde(default)]
    pub calculation_problem: Option<String>,
}

/// Direction for keyboard data-edge jumps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Target of a keyboard data-edge jump from one cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpreadsheetEdge {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
    /// Sheet name.
    pub sheet: String,
    /// Starting cell.
    pub from: CellRef,
    /// Jump direction.
    pub direction: EdgeDirection,
    /// Destination cell.
    pub target: CellRef,
    /// First parse problem when the file is malformed or newer.
    #[serde(default)]
    pub problem: Option<SpreadsheetParseError>,
    /// Raw file text when the file is malformed or newer.
    #[serde(default)]
    pub text: Option<String>,
    /// Reason calculation failed (timeout, panic, or capacity).
    #[serde(default)]
    pub calculation_problem: Option<String>,
}

/// First problem found while parsing a Spreadsheet file.
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("line {line}: {message}")]
pub struct SpreadsheetParseError {
    /// 1-based line number of the first problem.
    pub line: usize,
    /// Human-readable description.
    pub message: String,
}

impl SpreadsheetParseError {
    pub(super) fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    pub(super) fn calculation(message: impl Into<String>) -> Self {
        Self {
            line: 0,
            message: message.into(),
        }
    }
}

/// A complete Spreadsheet parsed from one `.sheet` file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spreadsheet {
    /// Sheets in tab order.
    pub sheets: Vec<Sheet>,
    #[serde(skip)]
    pub(super) preamble: Vec<String>,
}

impl Spreadsheet {
    /// Creates a Spreadsheet from Sheets with no preserved unknown lines.
    #[must_use]
    pub fn new(sheets: Vec<Sheet>) -> Self {
        Self {
            sheets,
            preamble: Vec::new(),
        }
    }

    /// Parses a `.sheet` file, returning the first malformed line on failure.
    ///
    /// Parsing is pure: it never writes to disk or rewrites its input.
    pub fn parse(input: &str) -> Result<Self, SpreadsheetParseError> {
        codec::parse(input)
    }

    /// Serializes the Spreadsheet into canonical deterministic `.sheet` bytes.
    ///
    /// The same Spreadsheet always produces the same text. Unknown `@` lines
    /// and `#` comments are emitted verbatim at their anchored place.
    #[must_use]
    pub fn to_text(&self) -> String {
        codec::serialize(self)
    }

    /// Returns the first Sheet with the exact name.
    #[must_use]
    pub fn sheet(&self, name: &str) -> Option<&Sheet> {
        self.sheets.iter().find(|s| s.name == name)
    }

    /// Returns sheet names in tab order.
    #[must_use]
    pub fn sheet_names(&self) -> Vec<String> {
        self.sheets.iter().map(|s| s.name.clone()).collect()
    }

    /// Calculates and reads cells from a named Sheet and range.
    ///
    /// Returns `Ok(None)` when the Sheet does not exist. A calculation failure
    /// or engine panic is returned as a [`SpreadsheetParseError`] with line 0.
    pub fn calculate_cells(
        &self,
        sheet_name: &str,
        range: CellRange,
        from: Option<CellRef>,
        limit: usize,
    ) -> Result<Option<CellPage>, SpreadsheetParseError> {
        let Some((index, _)) = self
            .sheets
            .iter()
            .enumerate()
            .find(|(_, sheet)| sheet.name == sheet_name)
        else {
            return Ok(None);
        };
        let page =
            calc::calculate_cells_once(Arc::new(self.clone()), index as u32, range, from, limit)?;
        Ok(Some(page))
    }

    /// Reads cells from a named Sheet and range with an optional continuation cursor.
    ///
    /// This convenience form drops calculation failures; use [`Self::calculate_cells`]
    /// when a problem must be reported.
    #[must_use]
    pub fn read_cells(
        &self,
        sheet: &str,
        range: CellRange,
        from: Option<CellRef>,
        limit: usize,
    ) -> Option<CellPage> {
        self.calculate_cells(sheet, range, from, limit)
            .ok()
            .flatten()
    }

    /// Builds the overview returned by `rain sheet info`.
    #[must_use]
    pub fn overview(
        &self,
        path: SpreadsheetPath,
        rev: crate::domain::SpreadsheetRevision,
    ) -> SpreadsheetOverview {
        SpreadsheetOverview {
            path,
            rev,
            sheets: self.sheets.iter().map(Sheet::overview).collect(),
            problem: None,
            text: None,
        }
    }
}

impl fmt::Display for Spreadsheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

/// List entry for one Spreadsheet file in the vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpreadsheetSummary {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
    /// Current Spreadsheet revision.
    pub rev: crate::domain::SpreadsheetRevision,
    /// Sheet names when the file parsed.
    #[serde(default)]
    pub sheets: Vec<String>,
    /// First parse problem when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SpreadsheetParseError>,
}

/// Per-Sheet summary inside [`SpreadsheetOverview`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetOverview {
    /// Sheet name.
    pub name: String,
    /// Count of non-empty cells.
    pub cells: usize,
    /// Bounding range of non-empty cells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_range: Option<CellRange>,
    /// Frozen panes.
    pub frozen: FrozenPanes,
    /// Column widths keyed by 1-based column number.
    #[serde(default)]
    pub column_widths: BTreeMap<u32, u32>,
    /// Number of format rules.
    pub formats: usize,
    /// Ordered format rules for the whole Sheet.
    #[serde(default)]
    pub format_rules: Vec<FormatRule>,
    /// Ordered conditional formatting rules for the whole Sheet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_formats: Vec<ConditionalFormatRule>,
    /// Number of kept values.
    pub kept_values: usize,
    /// Cells that hold a Kept Value.
    #[serde(default)]
    pub kept_cells: Vec<CellRef>,
    /// Charts defined on this Sheet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub charts: Vec<SheetChart>,
}

/// Overview of one Spreadsheet file, or its plain text when malformed/newer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpreadsheetOverview {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
    /// Current Spreadsheet revision.
    pub rev: crate::domain::SpreadsheetRevision,
    /// Per-Sheet summaries (empty for an invalid file).
    #[serde(default)]
    pub sheets: Vec<SheetOverview>,
    /// First parse problem when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SpreadsheetParseError>,
    /// Raw file text when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Result of reading a cell range from one Spreadsheet file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpreadsheetCells {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
    /// Requested Sheet name.
    pub sheet: String,
    /// Requested range.
    pub range: CellRange,
    /// Returned cells in row-major order (at most 2,000).
    pub cells: Vec<SheetCell>,
    /// Next cell cursor to continue from, if more cells remain.
    #[serde(default)]
    pub next: Option<CellRef>,
    /// First parse problem when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SpreadsheetParseError>,
    /// Raw file text when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Reason calculation failed (timeout, panic, or capacity); contents are still returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calculation_problem: Option<String>,
}

/// Formula errors found in one Sheet, up to a requested limit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpreadsheetErrors {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
    /// Sheet name.
    pub sheet: String,
    /// First few cells whose result is an error, in row-major order.
    pub cells: Vec<SheetCell>,
    /// First parse problem when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SpreadsheetParseError>,
    /// Raw file text when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Reason calculation failed (timeout, panic, or capacity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calculation_problem: Option<String>,
}

/// One changed cell result included in an edit reply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangedResult {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
    /// Cell contents after the edit.
    pub contents: CellValue,
    /// Displayed value after applying the cell's saved number format.
    pub displayed: String,
    /// Type of the displayed result.
    #[serde(rename = "type")]
    pub value_type: CellValueType,
    /// Error code shown by the cell, when it is an error.
    #[serde(default)]
    pub error: Option<String>,
    /// Cell where the error started, when the engine knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_origin: Option<String>,
    /// Engine-provided detail for the error, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
    /// True for a live result; false for a Kept Value or failed calculation.
    pub live: bool,
    /// True when this cell's result was calculated.
    pub calculated: bool,
    /// True for a spilled result that has no stored contents of its own.
    #[serde(default, skip_serializing_if = "is_false")]
    pub spilled: bool,
}

/// One cell whose result would change without a legitimate cause.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultChange {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
    /// Displayed result before the edit.
    pub old: String,
    /// Displayed result after the edit.
    pub new: String,
    /// Why the result changed.
    pub reason: String,
}

/// One new formula error introduced by an edit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewCellError {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
    /// Displayed error code.
    pub error: String,
}

/// Reply to applying an Edit Batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditSpreadsheetResponse {
    /// Spreadsheet path.
    pub path: SpreadsheetPath,
    /// New revision after the edit.
    pub rev: crate::domain::SpreadsheetRevision,
    /// True when results were recalculated; false when calculation failed or timed out.
    pub calculated: bool,
    /// False when this edit may have changed results beyond those listed in
    /// `changed` (for example when the previous engine was unavailable).
    pub changed_results_known: bool,
    /// Reason results were not calculated, when `calculated` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calculation_problem: Option<String>,
    /// Up to 200 changed results, sorted by Sheet and cell.
    pub changed: Vec<ChangedResult>,
    /// Total number of changed results before capping.
    pub changed_total: usize,
    /// Up to 200 new formula errors.
    pub new_errors: Vec<NewCellError>,
    /// Batch that restores the previous cell contents when applied next.
    pub reverse: EditBatch,
    /// Compact ranges covering edited cells and results that changed.
    pub changed_ranges: Vec<ChangedRange>,
    /// Structural changes made by this edit, when rows, columns or Sheets changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure: Option<StructureChange>,
    /// False when the structural result comparison was skipped (timeout or calculation failure).
    #[serde(default = "default_true")]
    pub results_compared: bool,
    /// Why results were not compared, when results_compared is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison_problem: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Reply to creating a Spreadsheet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSpreadsheetResponse {
    /// Created Spreadsheet path.
    pub path: SpreadsheetPath,
    /// Initial revision.
    pub rev: crate::domain::SpreadsheetRevision,
}

/// Bounding range used by a default range read, including spilled results.
pub(crate) fn calculated_used_range(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
) -> Result<Option<CellRange>, EngineError> {
    engine::guarded(|| {
        let engine_range = engine.used_range(sheet_index)?;
        Ok(merge_ranges(sheet.used_range(), engine_range))
    })
}

const MAX_CHANGED_RANGES_PER_SHEET: usize = 256;

/// Groups changed cells into compact rectangular ranges per Sheet.
pub(crate) fn compact_changed_ranges(coords: &[SheetCellRef]) -> Vec<ChangedRange> {
    if coords.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&SheetCellRef> = coords.iter().collect();
    sorted.sort_unstable_by(|a, b| {
        (a.sheet.as_str(), a.cell.row, a.cell.column).cmp(&(
            b.sheet.as_str(),
            b.cell.row,
            b.cell.column,
        ))
    });
    let mut out = Vec::new();
    let mut start = 0;
    while start < sorted.len() {
        let sheet = sorted[start].sheet.clone();
        let mut end = start + 1;
        while end < sorted.len() && sorted[end].sheet == sheet {
            end += 1;
        }
        out.extend(compact_sheet_ranges(&sheet, &sorted[start..end]));
        start = end;
    }
    out
}

fn compact_sheet_ranges(sheet: &str, cells: &[&SheetCellRef]) -> Vec<ChangedRange> {
    let mut done: Vec<(u32, u32, u32, u32)> = Vec::new();
    let mut active: BTreeMap<(u32, u32), (u32, u32)> = BTreeMap::new();
    let mut index = 0;
    while index < cells.len() {
        let row = cells[index].cell.row;
        let mut segments: Vec<(u32, u32)> = Vec::new();
        while index < cells.len() && cells[index].cell.row == row {
            let start_col = cells[index].cell.column;
            let mut end_col = start_col;
            index += 1;
            while index < cells.len()
                && cells[index].cell.row == row
                && cells[index].cell.column == end_col + 1
            {
                end_col = cells[index].cell.column;
                index += 1;
            }
            segments.push((start_col, end_col));
        }
        let mut next_active = BTreeMap::new();
        for (start_col, end_col) in segments {
            match active.remove(&(start_col, end_col)) {
                Some((start_row, last_row)) if last_row + 1 == row => {
                    next_active.insert((start_col, end_col), (start_row, row));
                }
                Some((start_row, last_row)) => {
                    done.push((start_row, last_row, start_col, end_col));
                    next_active.insert((start_col, end_col), (row, row));
                }
                None => {
                    next_active.insert((start_col, end_col), (row, row));
                }
            }
        }
        for ((start_col, end_col), (start_row, last_row)) in active {
            done.push((start_row, last_row, start_col, end_col));
        }
        active = next_active;
    }
    for ((start_col, end_col), (start_row, last_row)) in active {
        done.push((start_row, last_row, start_col, end_col));
    }
    let ranges: Vec<ChangedRange> = if done.len() > MAX_CHANGED_RANGES_PER_SHEET {
        let mut min_row = u32::MAX;
        let mut max_row = 0;
        let mut min_col = u32::MAX;
        let mut max_col = 0;
        for item in cells {
            min_row = min_row.min(item.cell.row);
            max_row = max_row.max(item.cell.row);
            min_col = min_col.min(item.cell.column);
            max_col = max_col.max(item.cell.column);
        }
        vec![ChangedRange {
            sheet: sheet.to_owned(),
            range: CellRange {
                start: CellRef::new(min_row, min_col),
                end: CellRef::new(max_row, max_col),
            },
        }]
    } else {
        done.into_iter()
            .map(|(r1, r2, c1, c2)| ChangedRange {
                sheet: sheet.to_owned(),
                range: CellRange {
                    start: CellRef::new(r1, c1),
                    end: CellRef::new(r2, c2),
                },
            })
            .collect()
    };
    ranges
}

/// Used ranges of every Sheet that contains formulas (including kept formulas).
pub(crate) fn formula_sheet_ranges(spreadsheet: &Spreadsheet) -> Vec<ChangedRange> {
    spreadsheet
        .sheets
        .iter()
        .filter(|sheet| {
            !sheet.kept_values.is_empty()
                || sheet
                    .cells
                    .values()
                    .any(|value| matches!(value, CellValue::Formula(_)))
        })
        .filter_map(|sheet| {
            let range = sheet.used_range().or_else(|| {
                sheet
                    .kept_values
                    .keys()
                    .next()
                    .map(|cell| CellRange::single(*cell))
            })?;
            Some(ChangedRange {
                sheet: sheet.name.clone(),
                range,
            })
        })
        .collect()
}

/// Compact ranges covering everything a structural edit moved or rewrote.
pub(crate) fn structural_changed_ranges(
    old: &Spreadsheet,
    new: &Spreadsheet,
    structure: &StructureChange,
    structure_cells: &[SheetCellRef],
) -> Vec<ChangedRange> {
    let mut ranges = Vec::new();
    for sheet_name in &structure.rows_or_columns_moved {
        let new_range = new.sheet(sheet_name).and_then(Sheet::used_range);
        let old_range = old.sheet(sheet_name).and_then(Sheet::used_range);
        if let Some(range) = merge_ranges(old_range, new_range) {
            ranges.push(ChangedRange {
                sheet: sheet_name.clone(),
                range,
            });
        }
    }
    for range in compact_changed_ranges(structure_cells) {
        let covered = ranges.iter().any(|existing| {
            existing.sheet == range.sheet
                && existing.range.contains(range.range.start)
                && existing.range.contains(range.range.end)
        });
        if !covered {
            ranges.push(range);
        }
    }
    ranges
}

/// Appends structural ranges to a reply's changed ranges without duplicating covered ones.
pub(crate) fn append_changed_ranges(
    mut ranges: Vec<ChangedRange>,
    extra: &[ChangedRange],
) -> Vec<ChangedRange> {
    for range in extra {
        let covered = ranges.iter().any(|existing| {
            existing.sheet == range.sheet
                && existing.range.contains(range.range.start)
                && existing.range.contains(range.range.end)
        });
        if !covered {
            ranges.push(range.clone());
        }
    }
    ranges
}

/// Ranges for a reply/event whose changed results are not known.
pub(crate) fn unknown_changed_ranges(
    coords: &[SheetCellRef],
    formula_ranges: &[ChangedRange],
) -> Vec<ChangedRange> {
    let mut ranges = formula_ranges.to_vec();
    for range in compact_changed_ranges(coords) {
        let covered = ranges.iter().any(|existing| {
            existing.sheet == range.sheet
                && existing.range.contains(range.range.start)
                && existing.range.contains(range.range.end)
        });
        if !covered {
            ranges.push(range);
        }
    }
    ranges
}

fn merge_ranges(first: Option<CellRange>, second: Option<CellRange>) -> Option<CellRange> {
    match (first, second) {
        (None, None) => None,
        (Some(range), None) | (None, Some(range)) => Some(range),
        (Some(first), Some(second)) => Some(CellRange {
            start: CellRef::new(
                first.start.row.min(second.start.row),
                first.start.column.min(second.start.column),
            ),
            end: CellRef::new(
                first.end.row.max(second.end.row),
                first.end.column.max(second.end.column),
            ),
        }),
    }
}

/// Sums numeric results and counts filled cells in `range` using a prepared Engine.
pub(crate) fn read_stats_with_engine(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    range: CellRange,
) -> Result<(f64, Option<f64>, usize, usize), EngineError> {
    engine::guarded(|| read_stats_inner(sheet, engine, sheet_index, range))
}

fn read_stats_inner(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    range: CellRange,
) -> Result<(f64, Option<f64>, usize, usize), String> {
    let mut coords: BTreeSet<CellRef> = BTreeSet::new();
    for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
        if range.contains(*cell) {
            coords.insert(*cell);
        }
    }
    for cell in engine.occupied_cells(sheet_index, range)? {
        coords.insert(cell);
    }
    let mut sum = 0.0f64;
    let mut numeric_count = 0usize;
    let mut count = 0usize;
    for cell in coords {
        let built = build_sheet_cell(sheet, engine, sheet_index, cell)?;
        count += 1;
        if built.value_type != CellValueType::Number {
            continue;
        }
        let value = match engine.result_at(sheet_index, cell)? {
            Some(result) => match result.value {
                CellValue::Number(number) => Some(number),
                _ => None,
            },
            None => match sheet.cells.get(&cell) {
                Some(CellValue::Number(number)) => Some(*number),
                _ => None,
            },
        };
        if let Some(number) = value
            && number.is_finite()
        {
            sum += number;
            numeric_count += 1;
        }
    }
    let average = (numeric_count > 0).then_some(sum / numeric_count as f64);
    Ok((sum, average, count, numeric_count))
}

/// Finds the data-edge destination from `from` in `direction`.
pub(crate) fn read_edge_with_engine(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    from: CellRef,
    direction: EdgeDirection,
) -> Result<CellRef, EngineError> {
    engine::guarded(|| read_edge_inner(sheet, engine, sheet_index, from, direction))
}

fn read_edge_inner(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    from: CellRef,
    direction: EdgeDirection,
) -> Result<CellRef, String> {
    let vertical = matches!(direction, EdgeDirection::Up | EdgeDirection::Down);
    let positive = matches!(direction, EdgeDirection::Down | EdgeDirection::Right);
    let mut filled: BTreeSet<u32> = BTreeSet::new();
    let (line_start, line_end) = if vertical {
        (
            CellRef::new(1, from.column),
            CellRef::new(MAX_ROWS, from.column),
        )
    } else {
        (
            CellRef::new(from.row, 1),
            CellRef::new(from.row, MAX_COLUMNS),
        )
    };
    for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
        if vertical {
            if cell.column == from.column && cell.row >= line_start.row && cell.row <= line_end.row
            {
                filled.insert(cell.row);
            }
        } else if cell.row == from.row
            && cell.column >= line_start.column
            && cell.column <= line_end.column
        {
            filled.insert(cell.column);
        }
    }
    let range = CellRange::new(line_start, line_end).map_err(|error| error.to_string())?;
    for cell in engine.occupied_cells(sheet_index, range)? {
        if vertical {
            if cell.column == from.column {
                filled.insert(cell.row);
            }
        } else if cell.row == from.row {
            filled.insert(cell.column);
        }
    }
    let current = if vertical { from.row } else { from.column };
    let maximum = if vertical { MAX_ROWS } else { MAX_COLUMNS };
    let target = if positive {
        let next = current.saturating_add(1);
        if next <= maximum && filled.contains(&next) {
            let mut end = next;
            while end < maximum && filled.contains(&(end + 1)) {
                end += 1;
            }
            end
        } else {
            filled.range(next..).next().copied().unwrap_or(maximum)
        }
    } else if current > 1 && filled.contains(&(current - 1)) {
        let mut start = current - 1;
        while start > 1 && filled.contains(&(start - 1)) {
            start -= 1;
        }
        start
    } else {
        filled.range(..current).next_back().copied().unwrap_or(1)
    };
    Ok(if vertical {
        CellRef::new(target, from.column)
    } else {
        CellRef::new(from.row, target)
    })
}

/// Reads a calculated range from one Sheet using a prepared Engine.
pub(crate) fn read_cells_with_engine(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    range: CellRange,
    from: Option<CellRef>,
    limit: usize,
) -> Result<CellPage, EngineError> {
    engine::guarded(|| read_cells_inner(sheet, engine, sheet_index, range, from, limit))
}

fn read_cells_inner(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    range: CellRange,
    from: Option<CellRef>,
    limit: usize,
) -> Result<CellPage, String> {
    let mut coords: BTreeSet<CellRef> = BTreeSet::new();
    for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
        if range.contains(*cell) {
            coords.insert(*cell);
        }
    }
    for cell in engine.occupied_cells(sheet_index, range)? {
        coords.insert(cell);
    }
    let cap = limit.min(MAX_READ_CELLS);
    let mut cells = Vec::new();
    let mut next = None;
    let mut iter = coords
        .into_iter()
        .filter(|cell| from.is_none_or(|cursor| *cell >= cursor));
    while cells.len() < cap {
        let Some(cell) = iter.next() else {
            break;
        };
        cells.push(build_sheet_cell(sheet, engine, sheet_index, cell)?);
    }
    if let Some(cell) = iter.next() {
        next = Some(cell);
    }
    Ok(CellPage { cells, next })
}

/// Finds the first few formula errors in a Sheet using a prepared Engine.
pub(crate) fn read_errors_with_engine(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    limit: usize,
) -> Result<Vec<SheetCell>, EngineError> {
    engine::guarded(|| read_errors_inner(sheet, engine, sheet_index, limit))
}

fn read_errors_inner(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    limit: usize,
) -> Result<Vec<SheetCell>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let coords: BTreeSet<CellRef> = sheet
        .cells
        .iter()
        .filter_map(|(cell, value)| matches!(value, CellValue::Formula(_)).then_some(*cell))
        .chain(sheet.kept_values.keys().copied())
        .collect();
    let mut errors = Vec::new();
    for cell in coords {
        let built = build_sheet_cell(sheet, engine, sheet_index, cell)?;
        if built.error.is_some() {
            errors.push(built);
            if errors.len() >= limit {
                break;
            }
        }
    }
    Ok(errors)
}

fn build_sheet_cell(
    sheet: &Sheet,
    engine: &Engine,
    sheet_index: u32,
    cell: CellRef,
) -> Result<SheetCell, String> {
    let resolved = sheet.cell_format(cell);
    let has_number_format = resolved.number_format.is_some();
    let engine_result = engine.result_at(sheet_index, cell)?;

    if let Some(formula) = sheet.kept_values.get(&cell) {
        let (mut displayed, mut value_type, mut error, mut error_origin, mut error_detail, spilled) = (
            String::new(),
            CellValueType::Empty,
            None,
            None,
            None,
            engine_result.as_ref().is_some_and(|result| result.spilled),
        );
        if let Some(stored) = sheet.cells.get(&cell) {
            if let CellValue::Date(date) = stored {
                let (text, kind) = date_display(*date, has_number_format, engine_result.as_ref());
                displayed = text;
                value_type = kind;
            } else if !matches!(stored, CellValue::Formula(_)) {
                if let Some(result) = &engine_result {
                    displayed.clone_from(&result.displayed);
                    value_type = result.value_type;
                    error.clone_from(&result.error);
                    error_origin.clone_from(&result.error_origin);
                    error_detail.clone_from(&result.error_detail);
                } else {
                    let fallback = fallback_result(stored);
                    displayed = fallback.displayed;
                    value_type = fallback.value_type;
                }
            } else if let Some(result) = &engine_result {
                displayed.clone_from(&result.displayed);
                value_type = result.value_type;
                error.clone_from(&result.error);
                error_origin.clone_from(&result.error_origin);
                error_detail.clone_from(&result.error_detail);
            }
        }
        return Ok(SheetCell {
            cell,
            contents: CellValue::Formula(formula.clone()),
            displayed,
            value_type,
            error,
            error_origin,
            error_detail,
            live: false,
            calculated: false,
            spilled,
        });
    }

    if let Some(stored) = sheet.cells.get(&cell) {
        if let CellValue::Date(date) = stored {
            let (displayed, value_type) =
                date_display(*date, has_number_format, engine_result.as_ref());
            return Ok(SheetCell {
                cell,
                contents: stored.clone(),
                displayed,
                value_type,
                error: None,
                error_origin: None,
                error_detail: None,
                live: true,
                calculated: true,
                spilled: false,
            });
        }
        let mut result = engine_result.unwrap_or_else(|| fallback_result(stored));
        if !has_number_format
            && !result.spilled
            && result.error.is_none()
            && matches!(stored, CellValue::Formula(_))
            && result.value_type == CellValueType::Number
            && engine.formula_returns_date(sheet_index, cell)
            && let CellValue::Number(serial) = result.value
            && let Some(iso) = engine::serial_to_iso_date(serial)
        {
            result.displayed = iso;
            result.value_type = CellValueType::Date;
        }
        return Ok(SheetCell {
            cell,
            contents: stored.clone(),
            displayed: result.displayed,
            value_type: result.value_type,
            error: result.error,
            error_origin: result.error_origin,
            error_detail: result.error_detail,
            live: true,
            calculated: true,
            spilled: result.spilled,
        });
    }

    let result = engine_result.unwrap_or_else(empty_result);
    Ok(SheetCell {
        cell,
        contents: result.value.clone(),
        displayed: result.displayed,
        value_type: result.value_type,
        error: result.error,
        error_origin: result.error_origin,
        error_detail: result.error_detail,
        live: true,
        calculated: true,
        spilled: result.spilled,
    })
}

fn date_display(
    date: SpreadsheetDate,
    has_number_format: bool,
    engine_result: Option<&EngineResult>,
) -> (String, CellValueType) {
    if has_number_format
        && engine::spreadsheet_date_serial(date).is_some()
        && let Some(result) = engine_result
    {
        return (result.displayed.clone(), CellValueType::Date);
    }
    (date.to_iso(), CellValueType::Date)
}

fn fallback_result(value: &CellValue) -> EngineResult {
    match value {
        CellValue::Text(text) => EngineResult {
            displayed: text.clone(),
            value_type: CellValueType::Text,
            error: None,
            error_origin: None,
            error_detail: None,
            value: CellValue::Text(text.clone()),
            spilled: false,
        },
        CellValue::Number(number) => EngineResult {
            displayed: format_number(*number),
            value_type: CellValueType::Number,
            error: None,
            error_origin: None,
            error_detail: None,
            value: CellValue::Number(*number),
            spilled: false,
        },
        CellValue::Bool(value) => EngineResult {
            displayed: if *value { "TRUE" } else { "FALSE" }.to_owned(),
            value_type: CellValueType::Boolean,
            error: None,
            error_origin: None,
            error_detail: None,
            value: CellValue::Bool(*value),
            spilled: false,
        },
        CellValue::Date(date) => EngineResult {
            displayed: date.to_iso(),
            value_type: CellValueType::Date,
            error: None,
            error_origin: None,
            error_detail: None,
            value: CellValue::Date(*date),
            spilled: false,
        },
        CellValue::Formula(_) => empty_result(),
    }
}

fn empty_result() -> EngineResult {
    EngineResult {
        displayed: String::new(),
        value_type: CellValueType::Empty,
        error: None,
        error_origin: None,
        error_detail: None,
        value: CellValue::Text(String::new()),
        spilled: false,
    }
}

/// Builds a failure reply that keeps every stored cell's contents visible.
pub(crate) fn uncalculated_cells(
    path: SpreadsheetPath,
    sheet: &Sheet,
    range: Option<CellRange>,
    from: Option<CellRef>,
    limit: usize,
    reason: String,
) -> SpreadsheetCells {
    let range = range.unwrap_or_else(|| {
        sheet
            .used_range()
            .unwrap_or(CellRange::single(CellRef::new(1, 1)))
    });
    let coords: BTreeSet<CellRef> = sheet
        .cells
        .keys()
        .chain(sheet.kept_values.keys())
        .copied()
        .filter(|cell| range.contains(*cell))
        .collect();
    let cap = limit.min(MAX_READ_CELLS);
    let mut cells = Vec::new();
    let mut next = None;
    let mut iter = coords
        .into_iter()
        .filter(|cell| from.is_none_or(|cursor| *cell >= cursor));
    while cells.len() < cap {
        let Some(cell) = iter.next() else {
            break;
        };
        let number_format = sheet.cell_format(cell).number_format;
        let (contents, displayed, value_type) = if let Some(formula) = sheet.kept_values.get(&cell)
        {
            let (displayed, value_type) = match sheet.cells.get(&cell) {
                Some(stored) if !matches!(stored, CellValue::Formula(_)) => {
                    engine::fallback_display(stored, number_format.as_deref())
                }
                _ => (String::new(), CellValueType::Empty),
            };
            (CellValue::Formula(formula.clone()), displayed, value_type)
        } else if let Some(stored) = sheet.cells.get(&cell) {
            let (displayed, value_type) =
                engine::fallback_display(stored, number_format.as_deref());
            (stored.clone(), displayed, value_type)
        } else {
            (
                CellValue::Text(String::new()),
                String::new(),
                CellValueType::Empty,
            )
        };
        cells.push(SheetCell {
            cell,
            contents,
            displayed,
            value_type,
            error: None,
            error_origin: None,
            error_detail: None,
            live: false,
            calculated: false,
            spilled: false,
        });
    }
    if let Some(cell) = iter.next() {
        next = Some(cell);
    }
    SpreadsheetCells {
        path,
        sheet: sheet.name.clone(),
        range,
        cells,
        next,
        problem: None,
        text: None,
        calculation_problem: Some(reason),
    }
}

pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_owned()
    }
}

pub fn column_letters(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        out.push((b'A' + rem as u8) as char);
        column = (column - 1) / 26;
    }
    out.iter().rev().collect()
}

pub(super) fn parse_column_letters(raw: &str) -> Option<u32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut value: u32 = 0;
    for b in raw.bytes() {
        let digit = (b.to_ascii_uppercase() - b'A') as u32 + 1;
        value = value.checked_mul(26)?.checked_add(digit)?;
        if value > MAX_COLUMNS {
            return None;
        }
    }
    Some(value)
}

pub(super) fn parse_number(raw: &str) -> Option<f64> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let negative = bytes[i] == b'-';
    if negative {
        i += 1;
        if i == bytes.len() {
            return None;
        }
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return None;
    }
    let int_part = &raw[int_start..i];
    if int_part.len() > 1 && int_part.starts_with('0') {
        return None;
    }
    let mut frac_part = "";
    let has_dot = i < bytes.len() && bytes[i] == b'.';
    if has_dot {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return None;
        }
        frac_part = &raw[frac_start..i];
    }
    if i != bytes.len() {
        return None;
    }

    let value = raw.parse::<f64>().ok().filter(|n| n.is_finite())?;
    let sign = if negative { "-" } else { "" };
    let expected = if has_dot {
        let trimmed = frac_part.trim_end_matches('0');
        if trimmed.is_empty() {
            format!("{sign}{int_part}")
        } else {
            format!("{sign}{int_part}.{trimmed}")
        }
    } else {
        raw.to_owned()
    };
    if format_number(value) != expected {
        return None;
    }
    Some(value)
}

/// Moves a decimal point in a decimal literal string, keeping exact digits.
///
/// places is positive to move right (0.05 -> 5) and negative to move left
/// (1.1 -> 0.011). The decimal mark is written as given and both dot and comma
/// are accepted in the input.
#[must_use]
pub fn move_decimal_point(text: &str, places: i32, decimal_mark: char) -> Option<String> {
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    if rest.is_empty() {
        return None;
    }
    let mut digits = String::new();
    let mut frac_len = 0usize;
    let mut seen_dot = false;
    for ch in rest.chars() {
        if ch == '.' || ch == ',' {
            if seen_dot {
                return None;
            }
            seen_dot = true;
        } else if ch.is_ascii_digit() {
            digits.push(ch);
            if seen_dot {
                frac_len += 1;
            }
        } else {
            return None;
        }
    }
    if digits.is_empty() {
        return None;
    }
    let int_len = digits.len() - frac_len;
    let pos = int_len as i32 + places;
    let mut out = if pos <= 0 {
        format!("0.{}{}", "0".repeat((-pos) as usize), digits)
    } else if pos as usize >= digits.len() {
        format!("{}{}", digits, "0".repeat(pos as usize - digits.len()))
    } else {
        let split = pos as usize;
        format!("{}.{}", &digits[..split], &digits[split..])
    };
    if let Some((int_part, frac_part)) = out.split_once('.') {
        let int_trim = int_part.trim_start_matches('0');
        let int_trim = if int_trim.is_empty() { "0" } else { int_trim };
        let frac_trim = frac_part.trim_end_matches('0');
        out = if frac_trim.is_empty() {
            int_trim.to_owned()
        } else {
            format!("{int_trim}.{frac_trim}")
        };
    } else {
        let trimmed = out.trim_start_matches('0');
        out = if trimmed.is_empty() {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        };
    }
    if decimal_mark != '.' {
        out = out.replace('.', &decimal_mark.to_string());
    }
    if negative && out.chars().any(|c| c != '0' && c != decimal_mark) {
        out.insert(0, '-');
    }
    Some(out)
}

pub(super) fn parse_percent_number(raw: &str) -> Option<f64> {
    let body = raw.strip_suffix('%')?;
    parse_number(body)?;
    let shifted = move_decimal_point(body, -2, '.')?;
    parse_number(&shifted)
}

pub(super) fn format_number(n: f64) -> String {
    if n == 0.0 {
        "0".to_owned()
    } else {
        format!("{n}")
    }
}

pub(super) fn escape_cell_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}
