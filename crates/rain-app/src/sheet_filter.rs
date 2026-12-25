//! Window-only row filters: value lists, simple conditions, hidden rows and their data.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rain_core::{CellRange, CellRef, CellValueType, SpreadsheetPath};
use rune::TextEdit;

use crate::app::RainApp;
use crate::spreadsheet::SpreadsheetState;
use crate::ui::grid::{GridCellPos, GridSelection};

/// Key used for empty cells in a value-list filter.
pub const EMPTY_FILTER_KEY: &str = "\u{0}";

/// Inclusive 0-based bounds of the table a filter or sort applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableBounds {
    pub start_row: u32,
    pub end_row: u32,
    pub start_col: u32,
    pub end_col: u32,
    pub heading_row: bool,
}

impl TableBounds {
    pub fn data_start_row(self) -> u32 {
        self.start_row + u32::from(self.heading_row)
    }

    pub fn data_end_row(self) -> u32 {
        self.end_row
    }

    pub fn data_row_count(self) -> u32 {
        self.data_end_row()
            .saturating_sub(self.data_start_row())
            .saturating_add(1)
    }

    pub fn contains_cell(self, row0: u32, col0: u32) -> bool {
        row0 >= self.start_row
            && row0 <= self.end_row
            && col0 >= self.start_col
            && col0 <= self.end_col
    }
}

/// Finds the surrounding table around a selected column or cell and whether
/// its first row looks like a heading row.
pub fn detect_table(state: &SpreadsheetState, _column0: usize) -> Option<TableBounds> {
    let used = state.active_sheet_overview()?.used_range?;
    let start_row = used.start.row - 1;
    let mut end_row = used.end.row - 1;
    let start_col = used.start.column - 1;
    let end_col = used.end.column - 1;
    if _column0 as u32 >= rain_core::MAX_COLUMNS {
        return None;
    }
    let heading_row = detect_heading_row(state, start_row, end_row, start_col, end_col);
    // A total row directly under the data normally stays in place.
    while end_row > start_row + u32::from(heading_row)
        && row_looks_like_total(state, end_row, start_col, end_col)
    {
        end_row -= 1;
    }
    Some(TableBounds {
        start_row,
        end_row,
        start_col,
        end_col,
        heading_row,
    })
}

fn row_looks_like_total(state: &SpreadsheetState, row: u32, start_col: u32, end_col: u32) -> bool {
    let mut first = None;
    let mut has_formula = false;
    for col in start_col..=end_col {
        if let Some(cell) = state.cells.get(&CellRef::new(row + 1, col + 1)) {
            if first.is_none() && !cell.displayed.trim().is_empty() {
                first = Some(cell);
            }
            if matches!(cell.contents, rain_core::CellValue::Formula(_)) {
                has_formula = true;
            }
        }
    }
    let label = first
        .map(|cell| match &cell.contents {
            rain_core::CellValue::Text(text) => text.trim().to_lowercase(),
            _ => cell.displayed.trim().to_lowercase(),
        })
        .unwrap_or_default();
    label == "total"
        || label == "totals"
        || label == "subtotal"
        || label == "subtotals"
        || label == "sum"
        || label.starts_with("total ")
        || label.starts_with("grand total")
        || (has_formula && label.is_empty())
}

/// Recognises a heading row from cell types and bold formatting in the loaded blocks.
pub fn detect_heading_row(
    state: &SpreadsheetState,
    start_row: u32,
    end_row: u32,
    start_col: u32,
    end_col: u32,
) -> bool {
    if end_row <= start_row {
        return false;
    }
    let cell_in_row = |row: u32, col: u32| -> Option<&rain_core::SheetCell> {
        state.cells.get(&CellRef::new(row + 1, col + 1))
    };
    let mut first_non_empty = 0usize;
    let mut first_all_text = true;
    for col in start_col..=end_col {
        match cell_in_row(start_row, col) {
            Some(cell) if !cell.displayed.is_empty() || cell.value_type != CellValueType::Empty => {
                first_non_empty += 1;
                if cell.value_type != CellValueType::Text {
                    first_all_text = false;
                }
            }
            _ => {}
        }
    }
    let mut below_has_non_text = false;
    for row in (start_row + 1)..=end_row.min(start_row + 60) {
        for col in start_col..=end_col {
            if let Some(cell) = cell_in_row(row, col)
                && matches!(
                    cell.value_type,
                    CellValueType::Number | CellValueType::Date | CellValueType::Boolean
                )
            {
                below_has_non_text = true;
                break;
            }
        }
        if below_has_non_text {
            break;
        }
    }
    let mut first_bold = false;
    let mut second_bold = false;
    for col in start_col..=end_col {
        first_bold |= state
            .prepared_formats
            .resolve(CellRef::new(start_row + 1, col + 1))
            .bold;
        second_bold |= state
            .prepared_formats
            .resolve(CellRef::new(start_row + 2, col + 1))
            .bold;
    }
    (first_non_empty > 0 && first_all_text && below_has_non_text) || (first_bold && !second_bold)
}

/// Whether a table column mostly holds numbers or dates, for labels and conditions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
    Number,
    Date,
    Text,
}

fn looks_like_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

pub fn column_kind(state: &SpreadsheetState, table: TableBounds, column0: u32) -> ColumnKind {
    column_kind_known(state, table, column0).unwrap_or(ColumnKind::Text)
}

/// Column kind when every scanned cell has loaded contents; None while any is unknown.
pub fn column_kind_known(
    state: &SpreadsheetState,
    table: TableBounds,
    column0: u32,
) -> Option<ColumnKind> {
    let mut numbers = 0usize;
    let mut dates = 0usize;
    let mut others = 0usize;
    let data_start = table.data_start_row();
    for row in data_start..=table.data_end_row().min(data_start.saturating_add(120)) {
        let cell_ref = CellRef::new(row + 1, column0 + 1);
        if !state.cell_contents_known(cell_ref) {
            return None;
        }
        if let Some(cell) = state.cells.get(&cell_ref) {
            let displayed = cell.displayed.trim();
            if displayed.is_empty() && cell.value_type == CellValueType::Empty {
                continue;
            }
            match cell.value_type {
                CellValueType::Number => numbers += 1,
                CellValueType::Date => dates += 1,
                CellValueType::Empty => {
                    if parse_displayed_number(displayed).is_some() {
                        numbers += 1;
                    } else if looks_like_iso_date(displayed) {
                        dates += 1;
                    }
                }
                CellValueType::Text => {
                    // Formula results may be shown without a numeric type; follow the displayed result.
                    if matches!(cell.contents, rain_core::CellValue::Formula(_)) {
                        if parse_displayed_number(displayed).is_some() {
                            numbers += 1;
                        } else if looks_like_iso_date(displayed) {
                            dates += 1;
                        } else {
                            others += 1;
                        }
                    } else {
                        others += 1;
                    }
                }
                _ => others += 1,
            }
        }
    }
    Some(if numbers > 0 && others == 0 && dates == 0 {
        ColumnKind::Number
    } else if dates > 0 && others == 0 && numbers == 0 {
        ColumnKind::Date
    } else {
        ColumnKind::Text
    })
}

/// Heading text shown in the first table row for this column, when there is one.
pub fn column_heading_name(
    state: &SpreadsheetState,
    table: TableBounds,
    column0: u32,
) -> Option<String> {
    if !table.heading_row || column0 >= rain_core::MAX_COLUMNS {
        return None;
    }
    let cell = state
        .cells
        .get(&CellRef::new(table.start_row + 1, column0 + 1))?;
    let name = cell.displayed.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberOp {
    Equals,
    MoreThan,
    LessThan,
    Between,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextOp {
    Contains,
    StartsWith,
    Is,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterCondition {
    Number { op: NumberOp, a: String, b: String },
    Text { op: TextOp, text: String },
    Empty,
    NotEmpty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnFilter {
    /// Value list filter. `all` means every value is shown except the keys in
    /// `keys`; otherwise only the keys in `keys` are shown.
    Values {
        all: bool,
        keys: BTreeSet<String>,
    },
    Conditions {
        rule: FilterCondition,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FilteredValue {
    pub displayed: String,
    pub value_type: CellValueType,
    pub error: Option<String>,
    pub empty: bool,
    /// Parsed numeric value of `displayed`, prepared off the UI thread.
    pub number: Option<f64>,
}

impl Default for FilteredValue {
    fn default() -> Self {
        Self {
            displayed: String::new(),
            value_type: CellValueType::Empty,
            error: None,
            empty: true,
            number: None,
        }
    }
}

/// One fetched column of displayed values and its distinct list, built off the UI thread.
#[derive(Clone, Debug, Default)]
pub struct FilterValueTable {
    pub values: Vec<FilteredValue>,
    pub distinct: Vec<(String, u32)>,
}

/// One fetched column of displayed values for a filtered table.
#[derive(Clone, Debug, Default)]
pub struct ColumnCache {
    pub values: Vec<FilteredValue>,
    pub distinct: Vec<(String, u32)>,
    pub loaded: bool,
    pub generation: u64,
    pub needs_refresh: bool,
    pub in_flight: Option<(u64, u64)>,
    pub failed: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SheetFilter {
    pub table: TableBounds,
    pub columns: BTreeMap<u32, ColumnFilter>,
    pub caches: HashMap<u32, ColumnCache>,
    /// Rows hidden by the filters, sorted, excluding pinned rows.
    pub effective_hidden: Vec<usize>,
    /// Rows hidden by the filters before pinning, sorted.
    raw_hidden: Vec<usize>,
    /// Rows kept visible while their cell is being edited.
    pub pinned: BTreeSet<usize>,
}

impl SheetFilter {
    pub fn new(table: TableBounds) -> Self {
        Self {
            table,
            columns: BTreeMap::new(),
            caches: HashMap::new(),
            effective_hidden: Vec::new(),
            raw_hidden: Vec::new(),
            pinned: BTreeSet::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        !self.columns.is_empty()
    }

    pub fn is_hidden(&self, row0: usize) -> bool {
        self.effective_hidden.binary_search(&row0).is_ok()
    }

    pub fn hidden_count(&self) -> usize {
        self.effective_hidden.len()
    }

    pub fn display_row_count(&self, total_rows: usize) -> usize {
        total_rows.saturating_sub(self.effective_hidden.len())
    }

    pub fn hidden_before(&self, sheet_row: usize) -> usize {
        self.effective_hidden.partition_point(|&h| h < sheet_row)
    }

    /// Maps a visible displayed row to the real 0-based Sheet row.
    pub fn to_sheet_row(&self, display_row: usize, total_rows: usize) -> usize {
        if self.effective_hidden.is_empty() {
            return display_row.min(total_rows.saturating_sub(1));
        }
        let max_display = total_rows.saturating_sub(self.effective_hidden.len());
        let display_row = display_row.min(max_display.saturating_sub(1));
        let target = display_row + 1;
        let mut low = 0usize;
        let mut high = total_rows.saturating_sub(1);
        while low < high {
            let mid = low + (high - low) / 2;
            let hidden_le = self.effective_hidden.partition_point(|&h| h <= mid);
            let rank = (mid + 1).saturating_sub(hidden_le);
            if rank >= target {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        low.min(total_rows.saturating_sub(1))
    }

    /// Maps a real 0-based Sheet row to its displayed row, or None when hidden.
    pub fn to_display_row(&self, sheet_row: usize) -> Option<usize> {
        if self.effective_hidden.binary_search(&sheet_row).is_ok() {
            None
        } else {
            Some(sheet_row - self.effective_hidden.partition_point(|&h| h < sheet_row))
        }
    }

    pub fn shown_table_rows(&self) -> usize {
        let total = self.table.data_row_count() as usize;
        total.saturating_sub(
            self.effective_hidden
                .iter()
                .filter(|&&row| {
                    row >= self.table.data_start_row() as usize
                        && row <= self.table.data_end_row() as usize
                })
                .count(),
        )
    }

    pub fn total_table_rows(&self) -> usize {
        self.table.data_row_count() as usize
    }

    pub fn mark_dirty(&mut self) {
        for cache in self.caches.values_mut() {
            cache.generation = cache.generation.wrapping_add(1);
            cache.needs_refresh = true;
            cache.in_flight = None;
        }
    }

    pub fn recompute_hidden(&mut self) {
        if self.columns.is_empty() {
            self.raw_hidden.clear();
            self.rebuild_effective();
            return;
        }
        let mut hidden = Vec::new();
        let data_start = self.table.data_start_row() as usize;
        let data_end = self.table.data_end_row() as usize;
        let ready_columns: Vec<(&u32, &ColumnFilter, &ColumnCache)> = self
            .columns
            .iter()
            .filter_map(|(col, filter)| {
                let cache = self.caches.get(col)?;
                cache.loaded.then_some((col, filter, cache))
            })
            .collect();
        if ready_columns.is_empty() {
            self.raw_hidden.clear();
            self.rebuild_effective();
            return;
        }
        let empty = FilteredValue::default();
        let compiled: Vec<CompiledFilter> = ready_columns
            .iter()
            .map(|(_, filter, _)| CompiledFilter::from_filter(filter))
            .collect();
        for row in data_start..=data_end {
            let matches =
                ready_columns
                    .iter()
                    .zip(compiled.iter())
                    .all(|((_, _, cache), filter)| {
                        let value = cache
                            .values
                            .get(row.saturating_sub(data_start))
                            .unwrap_or(&empty);
                        filter.matches(value)
                    });
            if !matches {
                hidden.push(row);
            }
        }
        self.raw_hidden = hidden;
        self.rebuild_effective();
    }

    pub fn set_pinned(&mut self, rows: BTreeSet<usize>) {
        if self.pinned != rows {
            self.pinned = rows;
            self.rebuild_effective();
        }
    }

    fn rebuild_effective(&mut self) {
        if self.pinned.is_empty() {
            self.effective_hidden = self.raw_hidden.clone();
        } else {
            self.effective_hidden = self
                .raw_hidden
                .iter()
                .copied()
                .filter(|row| !self.pinned.contains(row))
                .collect();
        }
    }

    /// Visible runs of Sheet rows inside a selection row span, 0-based inclusive.
    pub fn visible_runs(&self, top0: u32, bottom0: u32) -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        let mut start = top0;
        let first = self
            .effective_hidden
            .partition_point(|&h| h < top0 as usize);
        for &hidden in &self.effective_hidden[first..] {
            if hidden > bottom0 as usize {
                break;
            }
            let hidden = hidden as u32;
            if hidden > start {
                runs.push((start, hidden - 1));
            }
            start = hidden + 1;
        }
        if start <= bottom0 {
            runs.push((start, bottom0));
        }
        runs
    }

    pub fn hidden_rows_in_span(&self, top0: u32, bottom0: u32) -> Vec<u32> {
        let first = self
            .effective_hidden
            .partition_point(|&h| h < top0 as usize);
        self.effective_hidden[first..]
            .iter()
            .take_while(|&&h| h <= bottom0 as usize)
            .map(|&h| h as u32)
            .collect()
    }
}

fn parse_displayed_number(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        let value: f64 = trimmed.parse().ok()?;
        return (value.is_finite()).then_some(value);
    }
    let mut cleaned = String::new();
    let mut percent = false;
    for ch in trimmed.chars() {
        match ch {
            '$' | '€' | '£' | '¥' | ',' | ' ' | '\u{a0}' | '\'' => {}
            '%' => percent = true,
            _ => cleaned.push(ch),
        }
    }
    let value: f64 = cleaned.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(if percent { value / 100.0 } else { value })
}

pub fn condition_matches(value: &FilteredValue, rule: &FilterCondition) -> bool {
    match rule {
        FilterCondition::Empty => value.empty,
        FilterCondition::NotEmpty => !value.empty,
        FilterCondition::Number { op, a, b } => {
            if value.empty {
                return false;
            }
            let Some(number) = parse_displayed_number(&value.displayed) else {
                return false;
            };
            let Some(left) = parse_displayed_number(a) else {
                return false;
            };
            match op {
                NumberOp::Equals => (number - left).abs() <= 1e-9 * left.abs().max(1.0),
                NumberOp::MoreThan => number > left,
                NumberOp::LessThan => number < left,
                NumberOp::Between => {
                    let Some(right) = parse_displayed_number(b) else {
                        return false;
                    };
                    let (low, high) = if left <= right {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    number >= low && number <= high
                }
            }
        }
        FilterCondition::Text { op, text } => {
            if value.displayed.is_ascii() && text.is_ascii() {
                match op {
                    TextOp::Contains => contains_ascii_case_insensitive(&value.displayed, text),
                    TextOp::StartsWith => value
                        .displayed
                        .get(..text.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(text)),
                    TextOp::Is => value.displayed.eq_ignore_ascii_case(text),
                }
            } else {
                let haystack = value.displayed.to_lowercase();
                let needle = text.to_lowercase();
                match op {
                    TextOp::Contains => haystack.contains(&needle),
                    TextOp::StartsWith => haystack.starts_with(&needle),
                    TextOp::Is => haystack == needle,
                }
            }
        }
    }
}

enum CompiledFilter {
    Values {
        all: bool,
        keys: BTreeSet<String>,
    },
    Number {
        op: NumberOp,
        left: Option<f64>,
        right: Option<f64>,
    },
    Text {
        op: TextOp,
        text: String,
        lower: String,
    },
    Empty,
    NotEmpty,
}

impl CompiledFilter {
    fn from_filter(filter: &ColumnFilter) -> Self {
        match filter {
            ColumnFilter::Values { all, keys } => Self::Values {
                all: *all,
                keys: keys.clone(),
            },
            ColumnFilter::Conditions { rule } => match rule {
                FilterCondition::Empty => Self::Empty,
                FilterCondition::NotEmpty => Self::NotEmpty,
                FilterCondition::Number { op, a, b } => Self::Number {
                    op: *op,
                    left: parse_displayed_number(a),
                    right: parse_displayed_number(b),
                },
                FilterCondition::Text { op, text } => Self::Text {
                    op: *op,
                    text: text.clone(),
                    lower: text.to_lowercase(),
                },
            },
        }
    }

    fn matches(&self, value: &FilteredValue) -> bool {
        match self {
            Self::Values { all, keys } => {
                let key = if value.empty {
                    EMPTY_FILTER_KEY
                } else {
                    value.displayed.as_str()
                };
                if *all {
                    !keys.contains(key)
                } else {
                    keys.contains(key)
                }
            }
            Self::Empty => value.empty,
            Self::NotEmpty => !value.empty,
            Self::Number { op, left, right } => {
                if value.empty {
                    return false;
                }
                let Some(number) = value.number else {
                    return false;
                };
                let Some(left) = *left else {
                    return false;
                };
                match op {
                    NumberOp::Equals => (number - left).abs() <= 1e-9 * left.abs().max(1.0),
                    NumberOp::MoreThan => number > left,
                    NumberOp::LessThan => number < left,
                    NumberOp::Between => {
                        let Some(right) = *right else {
                            return false;
                        };
                        let (low, high) = if left <= right {
                            (left, right)
                        } else {
                            (right, left)
                        };
                        number >= low && number <= high
                    }
                }
            }
            Self::Text { op, text, lower } => {
                if value.displayed.is_ascii() && text.is_ascii() {
                    match op {
                        TextOp::Contains => contains_ascii_case_insensitive(&value.displayed, text),
                        TextOp::StartsWith => value
                            .displayed
                            .get(..text.len())
                            .is_some_and(|head| head.eq_ignore_ascii_case(text)),
                        TextOp::Is => value.displayed.eq_ignore_ascii_case(text),
                    }
                } else {
                    let haystack = value.displayed.to_lowercase();
                    match op {
                        TextOp::Contains => haystack.contains(lower),
                        TextOp::StartsWith => haystack.starts_with(lower),
                        TextOp::Is => haystack == *lower,
                    }
                }
            }
        }
    }
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hay = haystack.as_bytes();
    let pat = needle.as_bytes();
    hay.windows(pat.len())
        .any(|window| window.eq_ignore_ascii_case(pat))
}

pub fn column_filter_matches(value: &FilteredValue, filter: &ColumnFilter) -> bool {
    match filter {
        ColumnFilter::Values { all, keys } => {
            let key = if value.empty {
                EMPTY_FILTER_KEY
            } else {
                value.displayed.as_str()
            };
            if *all {
                !keys.contains(key)
            } else {
                keys.contains(key)
            }
        }
        ColumnFilter::Conditions { rule } => condition_matches(value, rule),
    }
}

/// One column value fetch request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterValuesRequest {
    pub request_id: u64,
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub column: u32,
    pub data_start_row: u32,
    pub data_end_row: u32,
    pub epoch: u64,
    pub generation: u64,
}

/// One filtered selection statistics request over the visible row runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilteredStatsRequest {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub epoch: u64,
    pub rev: u64,
    pub selection: CellRange,
    pub runs: Vec<CellRange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterTab {
    Values,
    Conditions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterFocus {
    Search,
    ValueList,
    TabValues,
    TabConditions,
    All,
    None,
    Condition,
    ConditionA,
    ConditionB,
    Apply,
    Cancel,
    ClearColumn,
}

pub struct FilterPanelState {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub column: u32,
    pub table: TableBounds,
    pub kind: ColumnKind,
    pub tab: FilterTab,
    pub search: TextEdit,
    pub condition_a: TextEdit,
    pub condition_b: TextEdit,
    pub selected_all: bool,
    pub selected_keys: BTreeSet<String>,
    /// Indices into the column's cached distinct list matching the search box.
    pub visible_indices: Vec<usize>,
    /// Bumped whenever `visible_indices` or its value keys change.
    pub visible_version: u64,
    pub selection_initialized: bool,
    pub condition: FilterCondition,
    pub focus: FilterFocus,
    pub error: Option<String>,
}

impl FilterPanelState {
    pub fn new(
        path: SpreadsheetPath,
        sheet: String,
        column: u32,
        table: TableBounds,
        kind: ColumnKind,
    ) -> Self {
        let condition = match kind {
            ColumnKind::Number => FilterCondition::Number {
                op: NumberOp::Equals,
                a: String::new(),
                b: String::new(),
            },
            ColumnKind::Date | ColumnKind::Text => FilterCondition::Text {
                op: TextOp::Contains,
                text: String::new(),
            },
        };
        Self {
            path,
            sheet,
            column,
            table,
            kind,
            tab: FilterTab::Values,
            search: TextEdit::new(""),
            condition_a: TextEdit::new(""),
            condition_b: TextEdit::new(""),
            selected_all: true,
            selected_keys: BTreeSet::new(),
            visible_indices: Vec::new(),
            visible_version: 0,
            selection_initialized: false,
            condition,
            focus: FilterFocus::Search,
            error: None,
        }
    }

    pub fn search_text(&self) -> String {
        self.search.text.clone()
    }

    pub fn is_selected(&self, key: &str) -> bool {
        if self.selected_all {
            !self.selected_keys.contains(key)
        } else {
            self.selected_keys.contains(key)
        }
    }

    pub fn toggle_value(&mut self, key: &str) {
        if !self.selected_keys.remove(key) {
            self.selected_keys.insert(key.to_owned());
        }
    }

    pub fn set_all(&mut self, all: bool) {
        self.selected_all = all;
        self.selected_keys.clear();
    }
}

/// A change that would also touch hidden rows and needs confirmation.
#[derive(Clone, Debug)]
pub enum HiddenEditAction {
    ClearSelection { range: rain_core::CellRange },
    EnqueueOps(Vec<rain_core::EditOp>),
    PasteOps(Vec<rain_core::EditOp>),
}

#[derive(Clone, Debug)]
pub struct PendingHiddenEdit {
    pub path: SpreadsheetPath,
    pub sheet: String,
    pub hidden_rows: Vec<u32>,
    pub message: String,
    pub action: HiddenEditAction,
    /// Revision the person saw when the question was asked.
    pub base_rev: Option<rain_core::SpreadsheetRevision>,
}

#[derive(Default)]
pub struct FilterState {
    pub sheets: HashMap<String, SheetFilter>,
    pub panel: Option<FilterPanelState>,
    pub pending_hidden: Option<PendingHiddenEdit>,
    pub next_request: u64,
}

impl FilterState {
    pub fn reset(&mut self) {
        self.sheets.clear();
        self.panel = None;
        self.pending_hidden = None;
        self.next_request = 0;
    }

    pub fn clear_panel(&mut self) {
        self.panel = None;
    }

    pub fn active(&self, sheet: &str) -> Option<&SheetFilter> {
        self.sheets
            .get(sheet)
            .filter(|filter| filter.is_active() || !filter.caches.is_empty())
    }

    pub fn active_filter(&self, sheet: &str) -> Option<&SheetFilter> {
        self.sheets.get(sheet).filter(|filter| filter.is_active())
    }

    pub fn active_filter_mut(&mut self, sheet: &str) -> Option<&mut SheetFilter> {
        self.sheets
            .get_mut(sheet)
            .filter(|filter| filter.is_active())
    }

    pub fn has_filter(&self, sheet: &str) -> bool {
        self.active_filter(sheet).is_some()
    }

    pub fn ensure_sheet(&mut self, sheet: &str, table: TableBounds) -> &mut SheetFilter {
        let entry = self
            .sheets
            .entry(sheet.to_owned())
            .or_insert_with(|| SheetFilter::new(table));
        if !entry.is_active() && entry.caches.is_empty() {
            entry.table = table;
        }
        entry
    }

    pub fn ensure_cache(&mut self, sheet: &str, table: TableBounds, column: u32) -> bool {
        let entry = self.ensure_sheet(sheet, table);
        if entry.caches.contains_key(&column) {
            return false;
        }
        entry.caches.insert(column, ColumnCache::default());
        true
    }

    pub fn set_column_filter(
        &mut self,
        sheet: &str,
        table: TableBounds,
        column: u32,
        filter: Option<ColumnFilter>,
    ) {
        let entry = self.ensure_sheet(sheet, table);
        if !entry.is_active() {
            entry.table = table;
        }
        match filter {
            Some(filter) => {
                entry.columns.insert(column, filter);
            }
            None => {
                entry.columns.remove(&column);
            }
        }
        if entry.columns.is_empty() && entry.caches.is_empty() {
            self.sheets.remove(sheet);
            return;
        }
        entry.recompute_hidden();
    }

    pub fn clear_all(&mut self, sheet: &str) {
        if let Some(entry) = self.sheets.get_mut(sheet) {
            entry.columns.clear();
            entry.raw_hidden.clear();
            entry.effective_hidden.clear();
            if entry.caches.is_empty() && entry.pinned.is_empty() {
                self.sheets.remove(sheet);
            }
        }
        if self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.sheet == sheet)
        {
            self.panel = None;
        }
    }

    pub fn clear_column(&mut self, sheet: &str, column: u32) {
        if let Some(entry) = self.sheets.get_mut(sheet) {
            entry.columns.remove(&column);
            entry.recompute_hidden();
            if entry.columns.is_empty() && entry.caches.is_empty() && entry.pinned.is_empty() {
                self.sheets.remove(sheet);
            }
        }
    }

    pub fn invalidate_sheet(&mut self, sheet: &str) {
        if let Some(entry) = self.sheets.get_mut(sheet) {
            entry.mark_dirty();
        }
    }

    pub fn invalidate_all(&mut self) {
        for entry in self.sheets.values_mut() {
            entry.mark_dirty();
        }
    }

    /// Applies a structure change to the filter columns and table bounds.
    pub fn apply_structure(&mut self, structure: &rain_core::StructureChange) {
        for movement in &structure.moves {
            match movement {
                rain_core::StructureMove::RenameSheet { sheet, name } => {
                    if let Some(entry) = self.sheets.remove(sheet) {
                        self.sheets.insert(name.clone(), entry);
                    }
                    if let Some(panel) = &mut self.panel
                        && panel.sheet == *sheet
                    {
                        panel.sheet = name.clone();
                    }
                }
                rain_core::StructureMove::DeleteSheet { sheet } => {
                    self.sheets.remove(sheet);
                    if self
                        .panel
                        .as_ref()
                        .is_some_and(|panel| panel.sheet == *sheet)
                    {
                        self.panel = None;
                    }
                }
                rain_core::StructureMove::InsertColumns {
                    sheet,
                    column,
                    count,
                } => {
                    if let Some(entry) = self.sheets.get_mut(sheet) {
                        remap_filter_columns(entry, Some((*column, *count)), None);
                    }
                    if let Some(panel) = &mut self.panel
                        && panel.sheet == *sheet
                    {
                        if panel.column + 1 >= *column {
                            panel.column += *count;
                        }
                        panel.table.start_col =
                            shift_col(panel.table.start_col, *column, *count, true)
                                .unwrap_or(panel.table.start_col);
                        panel.table.end_col = shift_col(panel.table.end_col, *column, *count, true)
                            .unwrap_or(panel.table.end_col);
                    }
                }
                rain_core::StructureMove::DeleteColumns {
                    sheet,
                    column,
                    count,
                } => {
                    if let Some(entry) = self.sheets.get_mut(sheet) {
                        remap_filter_columns(entry, None, Some((*column, *count)));
                    }
                    if let Some(panel) = &mut self.panel
                        && panel.sheet == *sheet
                    {
                        let col1 = panel.column + 1;
                        if col1 >= *column && col1 < column.saturating_add(*count) {
                            self.panel = None;
                        } else if col1 >= column.saturating_add(*count) {
                            panel.column -= *count;
                        }
                    }
                }
                rain_core::StructureMove::InsertRows { sheet, row, count } => {
                    if let Some(entry) = self.sheets.get_mut(sheet)
                        && entry.table.start_row + 1 >= *row
                    {
                        entry.table.start_row += *count;
                        entry.table.end_row += *count;
                        for cache in entry.caches.values_mut() {
                            cache.needs_refresh = true;
                            cache.generation = cache.generation.wrapping_add(1);
                            cache.in_flight = None;
                        }
                    }
                    if let Some(panel) = &mut self.panel
                        && panel.sheet == *sheet
                        && panel.table.start_row + 1 >= *row
                    {
                        panel.table.start_row += *count;
                        panel.table.end_row += *count;
                    }
                }
                rain_core::StructureMove::DeleteRows { sheet, row, count } => {
                    if let Some(entry) = self.sheets.get_mut(sheet) {
                        let end = row.saturating_add(*count - 1);
                        if entry.table.start_row + 1 >= *row {
                            entry.table.start_row = entry.table.start_row.saturating_sub(*count);
                        } else if entry.table.start_row < end {
                            entry.table.start_row = row.saturating_sub(1);
                        }
                        if entry.table.end_row + 1 > end {
                            entry.table.end_row = entry
                                .table
                                .end_row
                                .saturating_sub(*count)
                                .max(entry.table.start_row);
                        }
                        entry.mark_dirty();
                    }
                    if let Some(panel) = &mut self.panel
                        && panel.sheet == *sheet
                    {
                        let end = row.saturating_add(*count - 1);
                        if panel.table.start_row + 1 >= *row {
                            panel.table.start_row = panel.table.start_row.saturating_sub(*count);
                        }
                        if panel.table.end_row + 1 > end {
                            panel.table.end_row = panel
                                .table
                                .end_row
                                .saturating_sub(*count)
                                .max(panel.table.start_row);
                        }
                    }
                }
                _ => {}
            }
        }
        self.invalidate_all();
    }

    /// Plans background value fetches for the active Sheet.
    pub fn plan_value_fetches(
        &mut self,
        active_sheet: &str,
        path: &SpreadsheetPath,
        epoch: u64,
    ) -> Vec<FilterValuesRequest> {
        let mut requests = Vec::new();
        let mut needed: BTreeMap<String, Vec<(u32, TableBounds)>> = BTreeMap::new();
        if let Some(panel) = &self.panel {
            needed
                .entry(panel.sheet.clone())
                .or_default()
                .push((panel.column, panel.table));
        }
        for (sheet, entry) in &self.sheets {
            for column in entry.columns.keys() {
                needed
                    .entry(sheet.clone())
                    .or_default()
                    .push((*column, entry.table));
            }
        }
        for (sheet, items) in needed {
            if sheet != active_sheet {
                continue;
            }
            let Some(entry) = self.sheets.get_mut(&sheet) else {
                continue;
            };
            for (column, table) in items {
                let cache = entry.caches.entry(column).or_default();
                if cache.in_flight.is_some() {
                    continue;
                }
                if cache.loaded && !cache.needs_refresh {
                    continue;
                }
                if cache.failed.is_some() && !cache.needs_refresh && cache.loaded {
                    continue;
                }
                self.next_request = self.next_request.wrapping_add(1);
                let request_id = self.next_request;
                cache.in_flight = Some((request_id, cache.generation));
                requests.push(FilterValuesRequest {
                    request_id,
                    path: path.clone(),
                    sheet: sheet.clone(),
                    column,
                    data_start_row: table.data_start_row(),
                    data_end_row: table.data_end_row(),
                    epoch,
                    generation: cache.generation,
                });
            }
        }
        requests
    }

    /// Applies fetched displayed values for one column.
    pub fn apply_values(
        &mut self,
        request: &FilterValuesRequest,
        result: Result<FilterValueTable, String>,
    ) -> Option<String> {
        let entry = self.sheets.get_mut(&request.sheet)?;
        let cache = entry.caches.get_mut(&request.column)?;
        if cache.generation != request.generation
            || cache.in_flight != Some((request.request_id, request.generation))
        {
            return None;
        }
        cache.in_flight = None;
        match result {
            Ok(table) => {
                cache.values = table.values;
                cache.distinct = table.distinct;
                cache.loaded = true;
                cache.needs_refresh = false;
                cache.failed = None;
                entry.recompute_hidden();
                if let Some(panel) = &mut self.panel
                    && panel.sheet == request.sheet
                    && panel.column == request.column
                {
                    if !panel.selection_initialized {
                        initialize_panel_selection(panel, entry);
                    } else {
                        refresh_panel_visible_indices(entry, panel);
                    }
                }
                Some(request.sheet.clone())
            }
            Err(reason) => {
                cache.failed = Some(reason);
                None
            }
        }
    }
}

fn initialize_panel_selection(panel: &mut FilterPanelState, entry: &SheetFilter) {
    let existing = entry.columns.get(&panel.column).cloned();
    match existing {
        Some(ColumnFilter::Values { all, keys }) => {
            panel.selected_all = all;
            panel.selected_keys = keys;
            panel.tab = FilterTab::Values;
        }
        Some(ColumnFilter::Conditions { rule }) => {
            match &rule {
                FilterCondition::Number { op, a, b } => {
                    panel.condition = FilterCondition::Number {
                        op: *op,
                        a: String::new(),
                        b: String::new(),
                    };
                    panel.condition_a = TextEdit::new(a);
                    panel.condition_b = TextEdit::new(b);
                }
                FilterCondition::Text { op, text } => {
                    panel.condition = FilterCondition::Text {
                        op: *op,
                        text: String::new(),
                    };
                    panel.condition_a = TextEdit::new(text);
                }
                other => panel.condition = other.clone(),
            }
            panel.tab = FilterTab::Conditions;
        }
        None => {
            panel.set_all(true);
            panel.tab = FilterTab::Values;
        }
    }
    panel.selection_initialized = true;
    refresh_panel_visible_indices(entry, panel);
}

pub fn refresh_panel_visible_indices(entry: &SheetFilter, panel: &mut FilterPanelState) {
    panel.visible_version = panel.visible_version.wrapping_add(1);
    let Some(cache) = entry.caches.get(&panel.column) else {
        panel.visible_indices.clear();
        return;
    };
    let search = panel.search_text().to_lowercase();
    if search.is_empty() {
        panel.visible_indices = (0..cache.distinct.len()).collect();
    } else {
        panel.visible_indices = cache
            .distinct
            .iter()
            .enumerate()
            .filter(|(_, (key, _))| {
                filter_value_label(key).to_lowercase().contains(&search)
                    || key.to_lowercase().contains(&search)
            })
            .map(|(index, _)| index)
            .collect();
    }
}

/// Builds the stored values and sorted distinct value list off the UI thread.
pub fn build_value_table(mut values: Vec<FilteredValue>) -> FilterValueTable {
    for value in &mut values {
        if !value.empty {
            value.number = parse_displayed_number(&value.displayed);
        }
    }
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for value in &values {
        let key = if value.empty {
            EMPTY_FILTER_KEY.to_owned()
        } else {
            value.displayed.clone()
        };
        *counts.entry(key).or_insert(0) += 1;
    }
    let mut distinct: Vec<(String, u32)> = counts.into_iter().collect();
    distinct.sort_by(|(a, _), (b, _)| {
        if a == EMPTY_FILTER_KEY {
            return std::cmp::Ordering::Greater;
        }
        if b == EMPTY_FILTER_KEY {
            return std::cmp::Ordering::Less;
        }
        let a_num = parse_displayed_number(a);
        let b_num = parse_displayed_number(b);
        match (a_num, b_num) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            _ => a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)),
        }
    });
    FilterValueTable { values, distinct }
}

pub fn filter_panel_selected_count(panel: &FilterPanelState, entry: &SheetFilter) -> usize {
    let Some(cache) = entry.caches.get(&panel.column) else {
        return 0;
    };
    if panel.selected_all {
        cache
            .distinct
            .iter()
            .filter(|(key, _)| !panel.selected_keys.contains(key))
            .count()
    } else {
        cache
            .distinct
            .iter()
            .filter(|(key, _)| panel.selected_keys.contains(key))
            .count()
    }
}

/// Why Apply is unavailable, or None when the current tab can be applied.
pub fn filter_panel_apply_reason(
    panel: &FilterPanelState,
    entry: &SheetFilter,
) -> Option<&'static str> {
    if panel.tab != FilterTab::Values {
        return None;
    }
    if !panel.selection_initialized {
        return Some("Values are still loading.");
    }
    if filter_panel_selected_count(panel, entry) == 0 {
        return Some("Tick at least one value to apply the filter.");
    }
    None
}

pub fn distinct_value_keys(entry: &SheetFilter, column: u32) -> Vec<(String, u32)> {
    entry
        .caches
        .get(&column)
        .map(|cache| cache.distinct.clone())
        .unwrap_or_default()
}

pub fn filter_value_label(key: &str) -> String {
    if key == EMPTY_FILTER_KEY {
        "(Empty)".to_owned()
    } else {
        key.to_owned()
    }
}

fn shift_col(col0: u32, column1: u32, count: u32, insert: bool) -> Option<u32> {
    crate::sheet_map::shift_axis(col0 + 1, column1, count, insert, rain_core::MAX_COLUMNS)
        .map(|column| column - 1)
}

fn remap_filter_columns(
    entry: &mut SheetFilter,
    insert: Option<(u32, u32)>,
    delete: Option<(u32, u32)>,
) {
    let mut columns = BTreeMap::new();
    let mut caches = HashMap::new();
    for (col0, filter) in std::mem::take(&mut entry.columns) {
        let mapped = if let Some((column, count)) = insert {
            shift_col(col0, column, count, true)
        } else if let Some((column, count)) = delete {
            shift_col(col0, column, count, false)
        } else {
            Some(col0)
        };
        if let Some(mapped) = mapped {
            columns.insert(mapped, filter);
        }
    }
    for (col0, cache) in std::mem::take(&mut entry.caches) {
        let mapped = if let Some((column, count)) = insert {
            shift_col(col0, column, count, true)
        } else if let Some((column, count)) = delete {
            shift_col(col0, column, count, false)
        } else {
            Some(col0)
        };
        if let Some(mapped) = mapped {
            caches.insert(mapped, cache);
        }
    }
    entry.columns = columns;
    entry.caches = caches;
    entry.table.start_col = if let Some((column, count)) = insert {
        shift_col(entry.table.start_col, column, count, true).unwrap_or(entry.table.start_col)
    } else if let Some((column, count)) = delete {
        shift_col(entry.table.start_col, column, count, false).unwrap_or(entry.table.start_col)
    } else {
        entry.table.start_col
    };
    entry.table.end_col = if let Some((column, count)) = insert {
        shift_col(entry.table.end_col, column, count, true).unwrap_or(entry.table.end_col)
    } else if let Some((column, count)) = delete {
        shift_col(entry.table.end_col, column, count, false).unwrap_or(entry.table.start_col)
    } else {
        entry.table.end_col
    };
    entry.mark_dirty();
    entry.recompute_hidden();
}

/// Converts a selection between Sheet coordinates and displayed (visible) coordinates.
pub fn selection_to_display(filter: &SheetFilter, selection: GridSelection) -> GridSelection {
    let anchor_row = filter
        .to_display_row(selection.anchor.row)
        .unwrap_or_else(|| nearest_visible(filter, selection.anchor.row));
    let focus_row = filter
        .to_display_row(selection.focus.row)
        .unwrap_or_else(|| nearest_visible(filter, selection.focus.row));
    GridSelection {
        anchor: GridCellPos::new(anchor_row, selection.anchor.col),
        focus: GridCellPos::new(focus_row, selection.focus.col),
        kind: selection.kind,
    }
}

fn nearest_visible(filter: &SheetFilter, sheet_row: usize) -> usize {
    let mut row = sheet_row;
    while filter.is_hidden(row) && row > 0 {
        row -= 1;
    }
    filter.to_display_row(row).unwrap_or(0)
}

pub fn selection_from_display(
    filter: &SheetFilter,
    total_rows: usize,
    selection: GridSelection,
) -> GridSelection {
    GridSelection {
        anchor: GridCellPos::new(
            filter.to_sheet_row(selection.anchor.row, total_rows),
            selection.anchor.col,
        ),
        focus: GridCellPos::new(
            filter.to_sheet_row(selection.focus.row, total_rows),
            selection.focus.col,
        ),
        kind: selection.kind,
    }
}

/// Rows that should stay visible while their cells are being edited.
pub fn pinned_rows_for_state(
    edit_mode: bool,
    edit_cell: Option<CellRef>,
    selection: GridSelection,
    overlays: impl Iterator<Item = CellRef>,
) -> BTreeSet<usize> {
    let mut rows = BTreeSet::new();
    if edit_mode {
        let cell = edit_cell.unwrap_or(CellRef::new(
            selection.anchor.row as u32 + 1,
            selection.anchor.col as u32 + 1,
        ));
        rows.insert(cell.row.saturating_sub(1) as usize);
    }
    for cell in overlays {
        rows.insert(cell.row.saturating_sub(1) as usize);
    }
    rows
}

/// Converts a format target to a 0-based inclusive row span and column span.
pub fn format_row_span(
    range: &rain_core::FormatRange,
    _sheet_row0: u32,
    _column0: u32,
) -> (u32, u32) {
    match range {
        rain_core::FormatRange::Cells(cells) => (cells.start.row - 1, cells.end.row - 1),
        rain_core::FormatRange::Rows { from, to } => (*from - 1, *to - 1),
        rain_core::FormatRange::Columns { .. } => (0, rain_core::MAX_ROWS - 1),
    }
}

/// Builds a server stats range for one visible run.
pub fn stats_run_range(selection: CellRange, run_top0: u32, run_bottom0: u32) -> Option<CellRange> {
    CellRange::new(
        CellRef::new(run_top0 + 1, selection.start.column),
        CellRef::new(run_bottom0 + 1, selection.end.column),
    )
    .ok()
}

/// Up to `limit` distinct values matching the search box, with their stable list index.
pub fn filter_values_for_panel(
    entry: &SheetFilter,
    panel: &FilterPanelState,
    limit: usize,
) -> Vec<(usize, String, u32)> {
    let search = panel.search_text().to_lowercase();
    let Some(cache) = entry.caches.get(&panel.column) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(limit.min(cache.distinct.len()));
    for (index, (key, count)) in cache.distinct.iter().enumerate() {
        if out.len() >= limit {
            break;
        }
        if !search.is_empty() {
            let label = filter_value_label(key).to_lowercase();
            if !label.contains(&search) && !key.to_lowercase().contains(&search) {
                continue;
            }
        }
        out.push((index, key.clone(), *count));
    }
    out
}

/// Returns the value list key for a cell's displayed contents.
pub fn displayed_key(value: &FilteredValue) -> String {
    if value.empty {
        EMPTY_FILTER_KEY.to_owned()
    } else {
        value.displayed.clone()
    }
}

/// Makes a small value for tests.
pub fn value_from_cell(cell: &rain_core::SheetCell) -> FilteredValue {
    FilteredValue {
        displayed: cell.displayed.clone(),
        value_type: cell.value_type,
        error: cell.error.clone(),
        empty: false,
        number: parse_displayed_number(&cell.displayed),
    }
}

pub const FILTER_PANEL_KEY: &str = "sheet-filter-panel";
pub const FILTER_SEARCH_KEY: &str = "sheet-filter-search";
pub const FILTER_COND_A_KEY: &str = "sheet-filter-cond-a";
pub const FILTER_COND_B_KEY: &str = "sheet-filter-cond-b";
pub const FILTER_APPLY_KEY: &str = "sheet-filter-apply";
pub const FILTER_CANCEL_KEY: &str = "sheet-filter-cancel";
pub const FILTER_CLEAR_COLUMN_KEY: &str = "sheet-filter-clear-column";
pub const FILTER_ALL_KEY: &str = "sheet-filter-all";
pub const FILTER_NONE_KEY: &str = "sheet-filter-none";
pub const FILTER_TAB_VALUES_KEY: &str = "sheet-filter-tab-values";
pub const FILTER_TAB_CONDITIONS_KEY: &str = "sheet-filter-tab-conditions";
pub const FILTER_STATUS_KEY: &str = "sheet-filter-status";
pub const FILTER_CLEAR_ALL_KEY: &str = "sheet-filter-clear-all";
pub const FILTER_BACKDROP_KEY: &str = "sheet-filter-backdrop";
pub const HIDDEN_CONFIRM_KEY: &str = "sheet-hidden-confirm";
pub const HIDDEN_CANCEL_KEY: &str = "sheet-hidden-cancel";
pub const HIDDEN_WARNING_KEY: &str = "sheet-hidden-warning";

pub fn filter_value_key(index: usize) -> String {
    format!("sheet-filter-value-{index}")
}

impl RainApp {
    pub(crate) fn open_filter_panel(&mut self, col0: usize, tx: &mut rune::Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        if self.spreadsheet.edit.mode != crate::spreadsheet_edit::EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        if let Some(reason) = self.sheet_save_failure_for(&path) {
            self.spreadsheet.edit.notice = Some(format!("Could not filter because {reason}."));
            return;
        }
        if self.sheet_has_pending_saves_for(&path) || !self.spreadsheet.overview_is_current() {
            self.spreadsheet.pending_dialog =
                Some(crate::spreadsheet::PendingSheetDialog::Filter {
                    path,
                    sheet,
                    column0: col0,
                });
            return;
        }
        let Some(detected) = detect_table(&self.spreadsheet, col0) else {
            self.spreadsheet.edit.notice =
                Some("Select a cell or column in a table to filter.".to_owned());
            return;
        };
        if (col0 as u32) < detected.start_col || (col0 as u32) > detected.end_col {
            self.spreadsheet.edit.notice =
                Some("Select a column inside the table to filter.".to_owned());
            return;
        }
        let table = self
            .spreadsheet
            .filters
            .active_filter(&sheet)
            .map(|filter| filter.table)
            .unwrap_or(detected);
        let kind = column_kind(&self.spreadsheet, table, col0 as u32);
        let mut panel =
            FilterPanelState::new(path.clone(), sheet.clone(), col0 as u32, table, kind);
        self.spreadsheet
            .filters
            .ensure_cache(&sheet, table, col0 as u32);
        if let Some(entry) = self.spreadsheet.filters.sheets.get(&sheet)
            && entry
                .caches
                .get(&(col0 as u32))
                .is_some_and(|cache| cache.loaded)
        {
            initialize_panel_selection(&mut panel, entry);
        }
        panel.focus = FilterFocus::Search;
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.sort_dialog = None;
        self.spreadsheet.filters.panel = Some(panel);
        tx.focus_when_shown(FILTER_SEARCH_KEY, false);
    }

    pub(crate) fn close_filter_panel(&mut self, tx: &mut rune::Tx) {
        if self.spreadsheet.filters.panel.take().is_some() {
            self.focus_sheet_surface(tx);
        }
    }

    pub(crate) fn filter_panel_toggle_value(&mut self, key: &str) {
        let Some(panel) = self.spreadsheet.filters.panel.as_mut() else {
            return;
        };
        panel.toggle_value(key);
        panel.error = None;
    }

    pub(crate) fn filter_panel_all(&mut self, all: bool) {
        let Some(panel) = self.spreadsheet.filters.panel.as_mut() else {
            return;
        };
        panel.set_all(all);
        panel.error = None;
    }

    pub(crate) fn filter_panel_set_condition(&mut self, choice: FilterCondition) {
        if let Some(panel) = self.spreadsheet.filters.panel.as_mut() {
            panel.condition = choice;
            panel.tab = FilterTab::Conditions;
            panel.error = None;
        }
    }

    pub(crate) fn refresh_filter_panel_visible(&mut self) {
        let Some(panel) = self.spreadsheet.filters.panel.as_mut() else {
            return;
        };
        let sheet = panel.sheet.clone();
        if let Some(entry) = self.spreadsheet.filters.sheets.get(&sheet) {
            refresh_panel_visible_indices(entry, panel);
        }
    }

    pub(crate) fn filter_panel_apply(&mut self, tx: &mut rune::Tx) {
        let Some(mut panel) = self.spreadsheet.filters.panel.take() else {
            return;
        };
        if matches!(panel.tab, FilterTab::Values) {
            let reason = self
                .spreadsheet
                .filters
                .sheets
                .get(&panel.sheet)
                .and_then(|entry| filter_panel_apply_reason(&panel, entry))
                .map(str::to_owned);
            if let Some(reason) = reason {
                panel.error = Some(reason);
                self.spreadsheet.filters.panel = Some(panel);
                return;
            }
        }
        let kind_filter = match panel.tab {
            FilterTab::Values => ColumnFilter::Values {
                all: panel.selected_all,
                keys: panel.selected_keys.clone(),
            },
            FilterTab::Conditions => match &panel.condition {
                FilterCondition::Empty => ColumnFilter::Conditions {
                    rule: FilterCondition::Empty,
                },
                FilterCondition::NotEmpty => ColumnFilter::Conditions {
                    rule: FilterCondition::NotEmpty,
                },
                FilterCondition::Number { op, .. } => {
                    let a = panel.condition_a.text.trim().to_owned();
                    let b = panel.condition_b.text.trim().to_owned();
                    if parse_displayed_number(&a).is_none() {
                        let mut panel = panel;
                        panel.error = Some("Enter a number to compare with.".to_owned());
                        self.spreadsheet.filters.panel = Some(panel);
                        return;
                    }
                    if *op == NumberOp::Between && parse_displayed_number(&b).is_none() {
                        let mut panel = panel;
                        panel.error = Some("Enter the top of the range as a number.".to_owned());
                        self.spreadsheet.filters.panel = Some(panel);
                        return;
                    }
                    ColumnFilter::Conditions {
                        rule: FilterCondition::Number { op: *op, a, b },
                    }
                }
                FilterCondition::Text { op, .. } => ColumnFilter::Conditions {
                    rule: FilterCondition::Text {
                        op: *op,
                        text: panel.condition_a.text.clone(),
                    },
                },
            },
        };
        self.spreadsheet.filters.set_column_filter(
            &panel.sheet,
            panel.table,
            panel.column,
            Some(kind_filter),
        );
        self.spreadsheet.normalize_selection_for_filter();
        self.spreadsheet.reset_stats_schedule();
        self.spreadsheet.filters.pending_hidden = None;
        self.focus_sheet_surface(tx);
    }

    pub(crate) fn clear_filter_all(&mut self) {
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        if self.spreadsheet.filters.sheets.contains_key(&sheet) {
            self.spreadsheet.filters.clear_all(&sheet);
            self.spreadsheet.filters.pending_hidden = None;
            self.spreadsheet.normalize_selection_for_filter();
            self.spreadsheet.reset_stats_schedule();
        }
    }

    pub(crate) fn clear_filter_column(&mut self, col0: u32) {
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        self.spreadsheet.filters.clear_column(&sheet, col0);
        self.spreadsheet.filters.pending_hidden = None;
        self.spreadsheet.normalize_selection_for_filter();
        self.spreadsheet.reset_stats_schedule();
    }

    /// Rows hidden by the active filter inside a 0-based row span.
    pub(crate) fn hidden_rows_in_span(&self, sheet: &str, top0: u32, bottom0: u32) -> Vec<u32> {
        self.spreadsheet
            .filters
            .active_filter(sheet)
            .map(|filter| filter.hidden_rows_in_span(top0, bottom0))
            .unwrap_or_default()
    }

    pub(crate) fn confirm_hidden_edit(&mut self, tx: &mut rune::Tx) {
        let Some(pending) = self.spreadsheet.filters.pending_hidden.take() else {
            return;
        };
        let still_same_sheet = self.spreadsheet.path.as_ref() == Some(&pending.path)
            && self.spreadsheet.active_sheet_name() == Some(pending.sheet.as_str());
        if !still_same_sheet {
            self.spreadsheet.edit.notice = Some(
                "The Sheet or file changed, so the hidden-row change was not applied.".to_owned(),
            );
            self.focus_sheet_surface(tx);
            return;
        }
        let Some(base_rev) = pending.base_rev else {
            self.spreadsheet.edit.notice = Some(
                "The Spreadsheet changed, so the hidden-row change was not applied.".to_owned(),
            );
            self.focus_sheet_surface(tx);
            return;
        };
        match pending.action {
            HiddenEditAction::ClearSelection { range } => {
                let top = range.start.row.saturating_sub(1) as usize;
                let bottom = range.end.row.saturating_sub(1) as usize;
                let left = range.start.column.saturating_sub(1) as usize;
                let right = range.end.column.saturating_sub(1) as usize;
                self.clear_sheet_range(
                    pending.path,
                    pending.sheet,
                    top,
                    bottom,
                    left,
                    right,
                    true,
                    Some(base_rev),
                );
            }
            HiddenEditAction::EnqueueOps(ops) => {
                self.enqueue_sheet_ops_with_base(pending.path, ops, base_rev);
            }
            HiddenEditAction::PasteOps(ops) => {
                self.enqueue_clipboard_ops_with_base(pending.path, ops, base_rev);
            }
        }
        self.focus_sheet_surface(tx);
    }

    pub(crate) fn cancel_hidden_edit(&mut self, tx: &mut rune::Tx) {
        if self.spreadsheet.filters.pending_hidden.take().is_some() {
            self.spreadsheet.edit.notice = None;
            self.focus_sheet_surface(tx);
        }
    }
}

/// True when a condition rule has a type that goes with a column kind.
pub fn condition_choices(kind: ColumnKind) -> Vec<(&'static str, FilterCondition)> {
    let mut out = Vec::new();
    match kind {
        ColumnKind::Number => {
            out.push((
                "Equals",
                FilterCondition::Number {
                    op: NumberOp::Equals,
                    a: String::new(),
                    b: String::new(),
                },
            ));
            out.push((
                "More than",
                FilterCondition::Number {
                    op: NumberOp::MoreThan,
                    a: String::new(),
                    b: String::new(),
                },
            ));
            out.push((
                "Less than",
                FilterCondition::Number {
                    op: NumberOp::LessThan,
                    a: String::new(),
                    b: String::new(),
                },
            ));
            out.push((
                "Between",
                FilterCondition::Number {
                    op: NumberOp::Between,
                    a: String::new(),
                    b: String::new(),
                },
            ));
        }
        ColumnKind::Date | ColumnKind::Text => {
            out.push((
                "Contains",
                FilterCondition::Text {
                    op: TextOp::Contains,
                    text: String::new(),
                },
            ));
            out.push((
                "Starts with",
                FilterCondition::Text {
                    op: TextOp::StartsWith,
                    text: String::new(),
                },
            ));
            out.push((
                "Is",
                FilterCondition::Text {
                    op: TextOp::Is,
                    text: String::new(),
                },
            ));
        }
    }
    out.push(("Empty", FilterCondition::Empty));
    out.push(("Not empty", FilterCondition::NotEmpty));
    out
}
