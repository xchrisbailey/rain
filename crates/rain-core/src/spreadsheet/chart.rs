//! Plain-text `@chart` definitions stored inside a Sheet section.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{CellRange, MAX_COLUMNS, MAX_ROWS};

/// Maximum characters kept in one chart title.
pub const MAX_CHART_TITLE: usize = 200;
/// Maximum number of charts on one Sheet.
pub const MAX_SHEET_CHARTS: usize = 64;

/// Kind of vector chart drawn for a Sheet range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartKind {
    /// Vertical grouped bars per category.
    Bar,
    /// Connected line per series.
    Line,
    /// Donut slices of the first series.
    Pie,
}

impl ChartKind {
    /// Every supported chart kind in picker order.
    pub const ALL: [Self; 3] = [Self::Bar, Self::Line, Self::Pie];

    /// Canonical lowercase keyword used in `.sheet` files.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Line => "line",
            Self::Pie => "pie",
        }
    }

    /// Human-readable label for toolbars and legends.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bar => "Bar",
            Self::Line => "Line",
            Self::Pie => "Pie",
        }
    }

    /// Parses a lowercase or mixed-case chart keyword.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "bar" => Some(Self::Bar),
            "line" => Some(Self::Line),
            "pie" => Some(Self::Pie),
            _ => None,
        }
    }
}

impl fmt::Display for ChartKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One chart defined on a Sheet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetChart {
    /// Stable identifier unique within the Sheet (ASCII letters, digits, `_`, `-`).
    pub id: String,
    /// Chart kind.
    pub kind: ChartKind,
    /// Cell range the chart reads.
    pub range: CellRange,
    /// Chart title; may be empty.
    pub title: String,
}

impl SheetChart {
    /// Validates the identifier, range and title.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() {
            return Err("chart id cannot be empty".to_owned());
        }
        if self.id.chars().count() > 64 {
            return Err("chart id is too long (maximum 64 characters)".to_owned());
        }
        if !self
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "chart id '{}' may only contain ASCII letters, digits, '_' or '-'",
                self.id
            ));
        }
        if self.range.start.row == 0
            || self.range.end.row == 0
            || self.range.start.column == 0
            || self.range.end.column == 0
            || self.range.start.row > MAX_ROWS
            || self.range.end.row > MAX_ROWS
            || self.range.start.column > MAX_COLUMNS
            || self.range.end.column > MAX_COLUMNS
            || self.range.start.row > self.range.end.row
            || self.range.start.column > self.range.end.column
        {
            return Err("chart range is outside spreadsheet limits".to_owned());
        }
        if self.title.chars().any(char::is_control) {
            return Err("chart title cannot contain control characters".to_owned());
        }
        if self.title.chars().count() > MAX_CHART_TITLE {
            return Err(format!(
                "chart title exceeds maximum of {MAX_CHART_TITLE} characters"
            ));
        }
        Ok(())
    }

    /// Title for display, falling back to the chart kind when empty.
    #[must_use]
    pub fn display_title(&self) -> String {
        let trimmed = self.title.trim();
        if trimmed.is_empty() {
            format!("{} Chart", self.kind.label())
        } else {
            trimmed.to_owned()
        }
    }
}
