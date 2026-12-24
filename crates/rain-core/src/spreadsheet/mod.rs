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
//! - `@kept CELL =FORMULA` stores a kept formula using the same cell escapes.
//! - Unknown `@` lines and `#` comments are preserved verbatim at their place
//!   within the sheet (or in the file preamble before the first sheet).
//! - The writer uses canonical order within each sheet: columns, frozen panes,
//!   format rules, kept values, then `@rows` runs. Consecutive rows share a run
//!   unless starting a new run is shorter than padding with tabs; a row with
//!   far-apart cells may therefore use more than one `@rows` run.
//! - Parsing never writes to disk. Malformed, newer-version or non-UTF-8 files
//!   are returned as damaged plain text naming the problem.

mod codec;

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{NaiveDate, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::SpreadsheetPath;

/// Maximum row count in a Spreadsheet (matching Excel).
pub const MAX_ROWS: u32 = 1_048_576;
/// Maximum column count in a Spreadsheet (matching Excel; column `XFD`).
pub const MAX_COLUMNS: u32 = 16_384;
/// Maximum cells returned by one range read.
pub const MAX_READ_CELLS: usize = 2_000;
/// Current on-disk format version.
pub const FILE_VERSION: u32 = 1;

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// Target of a format rule: a cell/range, whole columns, or whole rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FormatRange {
    /// Cell or rectangular range.
    Cells(CellRange),
    /// Whole columns `from..=to`.
    Columns {
        /// First column (1-based).
        from: u32,
        /// Last column (1-based).
        to: u32,
    },
    /// Whole rows `from..=to`.
    Rows {
        /// First row (1-based).
        from: u32,
        /// Last row (1-based).
        to: u32,
    },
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreservedLine {
    pub(super) text: String,
    pub(super) anchor: ExtraAnchor,
}

/// Placement anchor inside a sheet's canonical line order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExtraAnchor {
    AfterSheet,
    AfterColumns,
    AfterFrozen,
    AfterFormat(usize),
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
    /// Kept formulas keyed by cell, including leading `=`.
    pub kept_values: BTreeMap<CellRef, String>,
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
            kept_values: BTreeMap::new(),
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
        let mut resolved = ResolvedCellFormat::default();
        for rule in &self.formats {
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

    /// Reads non-empty cells in `range`, starting at the cursor `from` (inclusive).
    ///
    /// At most `limit.min(MAX_READ_CELLS)` cells are returned. When more cells
    /// remain, [`CellPage::next`] names the cell to pass as `from` next time.
    #[must_use]
    pub fn read_cells(&self, range: CellRange, from: Option<CellRef>, limit: usize) -> CellPage {
        let cap = limit.min(MAX_READ_CELLS);
        let mut cells = Vec::new();
        let mut next = None;
        let mut iter = self
            .cells
            .iter()
            .filter(|(cell, _)| range.contains(**cell) && from.is_none_or(|f| **cell >= f));
        while cells.len() < cap {
            let Some((cell, value)) = iter.next() else {
                break;
            };
            cells.push(SheetCell {
                cell: *cell,
                value: value.clone(),
            });
        }
        if let Some((cell, _)) = iter.next() {
            next = Some(*cell);
        }
        CellPage { cells, next }
    }

    fn overview(&self) -> SheetOverview {
        SheetOverview {
            name: self.name.clone(),
            cells: self.cells.len(),
            used_range: self.used_range(),
            frozen: self.frozen,
            column_widths: self.column_widths.clone(),
            formats: self.formats.len(),
            kept_values: self.kept_values.len(),
        }
    }
}

/// One cell returned by a range read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetCell {
    /// Cell address.
    pub cell: CellRef,
    /// Typed value.
    pub value: CellValue,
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

    /// Reads cells from a named Sheet and range with an optional continuation cursor.
    #[must_use]
    pub fn read_cells(
        &self,
        sheet: &str,
        range: CellRange,
        from: Option<CellRef>,
        limit: usize,
    ) -> Option<CellPage> {
        self.sheet(sheet).map(|s| s.read_cells(range, from, limit))
    }

    /// Builds the overview returned by `rain sheet info`.
    #[must_use]
    pub fn overview(&self, path: SpreadsheetPath) -> SpreadsheetOverview {
        SpreadsheetOverview {
            path,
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
    /// Sheet names when the file parsed.
    #[serde(default)]
    pub sheets: Vec<String>,
    /// First parse problem when the file is malformed or newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SpreadsheetParseError>,
}

/// Per-Sheet summary inside [`SpreadsheetOverview`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Number of kept values.
    pub kept_values: usize,
}

/// Overview of one Spreadsheet file, or its plain text when malformed/newer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpreadsheetOverview {
    /// Vault-relative path ending in `.sheet`.
    pub path: SpreadsheetPath,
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
}

pub(super) fn column_letters(mut column: u32) -> String {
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
