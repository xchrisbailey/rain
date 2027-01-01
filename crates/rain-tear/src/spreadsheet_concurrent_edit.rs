//! Model test driving a real RainServer with concurrent RainClient clients,
//! outside .sheet edits and restarts against an independent spreadsheet model.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use rain_client::{ClientError, EventSubscription, RainClient};
use rain_core::spreadsheet::{CELL_TEXT_LIMIT, MAX_CONDITIONAL_FORMAT_RULES};
use rain_core::{
    Alignment, CellAssignment, CellAssignments, CellFormat, CellInput, CellRange, CellRef,
    CellValue, ChartKind, ClearCell, ClearTargets, ColorChoice, ColumnWidth, CondFormatOp,
    CondFormatTone, ConditionalFormatRule, EditBatch, EditOp, FormatRange, FormatRule,
    MAX_COLUMN_WIDTH, MAX_COLUMNS, MAX_ROWS, MAX_SHEET_CHARTS, MIN_COLUMN_WIDTH, NamedColor,
    SheetChart, SortColumn, SortDirection, SpreadsheetPath, SpreadsheetRevision, VaultEvent,
    apply_format_rule,
};
use rain_server::{FaultInjection, RainServer, ServerConfig, ServerHandle};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const CLIENT_COUNT: usize = 3;
const PATH_COUNT: usize = 3;
const PATH_NAMES: [&str; PATH_COUNT] = ["One.sheet", "Two.sheet", "Three.sheet"];
const SHEET_POOL: [&str; 5] = ["S1", "S2", "S3", "S4", "S5"];
const TOKEN_PREFIX_TEXT: &str = "mk";
const TOKEN_PREFIX_OUTSIDE: &str = "ox";

fn path_name(slot: u8) -> &'static str {
    PATH_NAMES[slot as usize % PATH_COUNT]
}

type Coord = (u32, u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum MCell {
    Text(String),
    Number(i64),
    Formula(String),
}

mod coord_map_serde {
    use super::{Coord, MCell};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<Coord, MCell>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let list: Vec<(&Coord, &MCell)> = map.iter().collect();
        list.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<Coord, MCell>, D::Error> {
        let list = Vec::<(Coord, MCell)>::deserialize(deserializer)?;
        Ok(list.into_iter().collect())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct MSheet {
    name: String,
    #[serde(with = "coord_map_serde")]
    cells: BTreeMap<Coord, MCell>,
    #[serde(default)]
    column_widths: BTreeMap<u32, u32>,
    #[serde(default)]
    formats: Vec<FormatRule>,
    #[serde(default)]
    conditional_formats: Vec<ConditionalFormatRule>,
    #[serde(default)]
    charts: Vec<SheetChart>,
}

impl MSheet {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cells: BTreeMap::new(),
            column_widths: BTreeMap::new(),
            formats: Vec::new(),
            conditional_formats: Vec::new(),
            charts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct BookModel {
    sheets: Vec<MSheet>,
}

impl BookModel {
    fn new(name: &str) -> Self {
        Self {
            sheets: vec![MSheet::new(name)],
        }
    }

    fn sheet_idx(&self, name: &str) -> Option<usize> {
        self.sheets.iter().position(|s| s.name == name)
    }

    fn sheet_mut(&mut self, name: &str) -> Option<&mut MSheet> {
        self.sheets.iter_mut().find(|s| s.name == name)
    }

    fn has_sheet_ci(&self, name: &str) -> bool {
        self.sheets
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TouchedModel {
    All,
    Cells { cells: Vec<(String, u32, u32)> },
    Formatting,
    Structure,
}

#[derive(Clone, Debug)]
struct RevModel {
    rev: u64,
    history: VecDeque<(u64, TouchedModel)>,
}

#[derive(Clone, Debug)]
struct ModelState {
    books: BTreeMap<String, BookModel>,
    revs: BTreeMap<String, RevModel>,
    trash: Vec<BookModel>,
}

fn col_letters(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let rem = ((column - 1) % 26) as u8;
        out.push((b'A' + rem) as char);
        column = (column - 1) / 26;
    }
    out.iter().rev().collect()
}

fn parse_col_letters(raw: &str) -> Option<u32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut value = 0u32;
    for b in raw.bytes() {
        value = value
            .checked_mul(26)?
            .checked_add(u32::from(b.to_ascii_uppercase() - b'A' + 1))?;
    }
    Some(value)
}

fn parse_a1(raw: &str) -> Option<Coord> {
    let split = raw.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = raw.split_at(split);
    let col = parse_col_letters(letters)?;
    let row: u32 = digits.parse().ok()?;
    (row > 0 && col > 0).then_some((row, col))
}

fn a1(coord: Coord) -> String {
    format!("{}{}", col_letters(coord.1), coord.0)
}

fn parse_formula_range(text: &str) -> Option<(Coord, Coord)> {
    let rest = text.strip_prefix("=SUM(")?.strip_suffix(')')?;
    if rest.contains("#REF") {
        return None;
    }
    if let Some((a, b)) = rest.split_once(':') {
        Some((parse_a1(a.trim())?, parse_a1(b.trim())?))
    } else {
        let c = parse_a1(rest.trim())?;
        Some((c, c))
    }
}

fn render_formula_range(start: Coord, end: Coord) -> String {
    format!("=SUM({}:{})", a1(start), a1(end))
}

fn map_insert(value: u32, at: u32, count: u32) -> u32 {
    if value >= at { value + count } else { value }
}

fn map_delete_range(low: u32, high: u32, at: u32, count: u32) -> Option<(u32, u32)> {
    let end = at + count - 1;
    if low >= at && high <= end {
        return None;
    }
    let new_low = if low < at {
        low
    } else if low <= end {
        at
    } else {
        low - count
    };
    let new_high = if high < at {
        high
    } else if high <= end {
        at - 1
    } else {
        high - count
    };
    (new_low <= new_high).then_some((new_low, new_high))
}

fn rewrite_formula_axis(text: &str, rows: bool, insert: bool, at: u32, count: u32) -> String {
    let Some((start, end)) = parse_formula_range(text) else {
        return text.to_owned();
    };
    let (s_axis, e_axis) = if rows {
        (start.0, end.0)
    } else {
        (start.1, end.1)
    };
    let mapped = if insert {
        Some((map_insert(s_axis, at, count), map_insert(e_axis, at, count)))
    } else {
        let low = s_axis.min(e_axis);
        let high = s_axis.max(e_axis);
        match map_delete_range(low, high, at, count) {
            Some((new_low, new_high)) => {
                if s_axis <= e_axis {
                    Some((new_low, new_high))
                } else {
                    Some((new_high, new_low))
                }
            }
            None => None,
        }
    };
    let Some((new_s, new_e)) = mapped else {
        return "=SUM(#REF!)".to_owned();
    };
    let new_start = if rows {
        (new_s, start.1)
    } else {
        (start.0, new_s)
    };
    let new_end = if rows { (new_e, end.1) } else { (end.0, new_e) };
    render_formula_range(new_start, new_end)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Rows,
    Columns,
}

impl Axis {
    fn limit(self) -> u32 {
        match self {
            Self::Rows => MAX_ROWS,
            Self::Columns => MAX_COLUMNS,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AxisMove {
    axis: Axis,
    insert: bool,
    at: u32,
    count: u32,
}

impl AxisMove {
    fn end(self) -> u32 {
        self.at + self.count - 1
    }

    fn move_value(self, value: u32) -> Option<u32> {
        if self.insert {
            if value >= self.at {
                value.checked_add(self.count)
            } else {
                Some(value)
            }
        } else if value >= self.at && value <= self.end() {
            None
        } else if value > self.end() {
            Some(value - self.count)
        } else {
            Some(value)
        }
    }

    fn move_clamped(self, value: u32) -> u32 {
        self.move_value(value)
            .unwrap_or(self.at)
            .min(self.axis.limit())
    }

    fn move_range_clamped(self, low: u32, high: u32) -> (u32, u32) {
        if self.insert {
            let new_low = self.move_clamped(low);
            let new_high = self.move_clamped(high);
            (new_low.min(new_high), new_low.max(new_high))
        } else {
            let end = self.end();
            if low >= self.at && high <= end {
                let clamped = self.at.min(self.axis.limit());
                return (clamped, clamped);
            }
            let new_low = if low < self.at {
                low
            } else if low <= end {
                self.at
            } else {
                low - self.count
            };
            let new_high = if high < self.at {
                high
            } else if high <= end {
                self.at - 1
            } else {
                high - self.count
            };
            (new_low.min(new_high), new_low.max(new_high))
        }
    }
}

fn transform_format_target_model(target: &FormatRange, movement: AxisMove) -> Option<FormatRange> {
    match (target, movement.axis) {
        (FormatRange::Rows { from, to }, Axis::Rows)
        | (FormatRange::Columns { from, to }, Axis::Columns) => {
            if !movement.insert {
                let end = movement.end();
                if *from >= movement.at && *to <= end {
                    return None;
                }
            }
            let (new_from, new_to) = movement.move_range_clamped(*from, *to);
            Some(match movement.axis {
                Axis::Rows => FormatRange::Rows {
                    from: new_from,
                    to: new_to,
                },
                Axis::Columns => FormatRange::Columns {
                    from: new_from,
                    to: new_to,
                },
            })
        }
        (FormatRange::Rows { .. }, Axis::Columns) | (FormatRange::Columns { .. }, Axis::Rows) => {
            Some(target.clone())
        }
        (FormatRange::Cells(range), Axis::Rows) => {
            if !movement.insert {
                let end = movement.end();
                if range.start.row >= movement.at && range.end.row <= end {
                    return None;
                }
            }
            let (new_from, new_to) = movement.move_range_clamped(range.start.row, range.end.row);
            Some(FormatRange::Cells(CellRange {
                start: CellRef::new(new_from, range.start.column),
                end: CellRef::new(new_to, range.end.column),
            }))
        }
        (FormatRange::Cells(range), Axis::Columns) => {
            if !movement.insert {
                let end = movement.end();
                if range.start.column >= movement.at && range.end.column <= end {
                    return None;
                }
            }
            let (new_from, new_to) =
                movement.move_range_clamped(range.start.column, range.end.column);
            Some(FormatRange::Cells(CellRange {
                start: CellRef::new(range.start.row, new_from),
                end: CellRef::new(range.end.row, new_to),
            }))
        }
    }
}

fn transform_formats_only_model(rules: &[FormatRule], movement: AxisMove) -> Vec<FormatRule> {
    rules
        .iter()
        .filter_map(|rule| {
            transform_format_target_model(&rule.target, movement).map(|target| FormatRule {
                target,
                format: rule.format.clone(),
            })
        })
        .collect()
}

fn transform_conditional_range_model(range: CellRange, movement: AxisMove) -> Option<CellRange> {
    match movement.axis {
        Axis::Rows => {
            if !movement.insert {
                let end = movement.end();
                if range.start.row >= movement.at && range.end.row <= end {
                    return None;
                }
            }
            let (new_start, new_end) = movement.move_range_clamped(range.start.row, range.end.row);
            CellRange::new(
                CellRef::new(new_start, range.start.column),
                CellRef::new(new_end, range.end.column),
            )
            .ok()
        }
        Axis::Columns => {
            if !movement.insert {
                let end = movement.end();
                if range.start.column >= movement.at && range.end.column <= end {
                    return None;
                }
            }
            let (new_start, new_end) =
                movement.move_range_clamped(range.start.column, range.end.column);
            CellRange::new(
                CellRef::new(range.start.row, new_start),
                CellRef::new(range.end.row, new_end),
            )
            .ok()
        }
    }
}

fn transform_conditional_formats_only_model(
    rules: &[ConditionalFormatRule],
    movement: AxisMove,
) -> Vec<ConditionalFormatRule> {
    rules
        .iter()
        .filter_map(|rule| {
            transform_conditional_range_model(rule.range, movement).map(|range| {
                ConditionalFormatRule {
                    range,
                    op: rule.op.clone(),
                    tone: rule.tone,
                }
            })
        })
        .collect()
}

fn transform_chart_range_model(range: CellRange, movement: AxisMove) -> Option<CellRange> {
    match movement.axis {
        Axis::Rows => {
            if !movement.insert {
                let end = movement.end();
                if range.start.row >= movement.at && range.end.row <= end {
                    return None;
                }
            }
            let (new_from, new_to) = movement.move_range_clamped(range.start.row, range.end.row);
            Some(CellRange {
                start: CellRef::new(new_from, range.start.column),
                end: CellRef::new(new_to, range.end.column),
            })
        }
        Axis::Columns => {
            if !movement.insert {
                let end = movement.end();
                if range.start.column >= movement.at && range.end.column <= end {
                    return None;
                }
            }
            let (new_from, new_to) =
                movement.move_range_clamped(range.start.column, range.end.column);
            Some(CellRange {
                start: CellRef::new(range.start.row, new_from),
                end: CellRef::new(range.end.row, new_to),
            })
        }
    }
}

fn transform_charts_only_model(charts: &[SheetChart], movement: AxisMove) -> Vec<SheetChart> {
    charts
        .iter()
        .filter_map(|chart| {
            transform_chart_range_model(chart.range, movement).map(|range| SheetChart {
                range,
                ..chart.clone()
            })
        })
        .collect()
}

fn transform_widths_only_model(
    widths: &BTreeMap<u32, u32>,
    movement: AxisMove,
) -> BTreeMap<u32, u32> {
    let mut out = BTreeMap::new();
    if movement.axis != Axis::Columns {
        return widths.clone();
    }
    for (column, width) in widths {
        if let Some(new_column) = movement.move_value(*column)
            && new_column <= MAX_COLUMNS
        {
            out.insert(new_column, *width);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
struct AxisStyle {
    formats: Vec<FormatRule>,
    conditional_formats: Vec<ConditionalFormatRule>,
    charts: Vec<SheetChart>,
    column_widths: BTreeMap<u32, u32>,
}

impl AxisStyle {
    fn capture(sheet: &MSheet) -> Self {
        Self {
            formats: sheet.formats.clone(),
            conditional_formats: sheet.conditional_formats.clone(),
            charts: sheet.charts.clone(),
            column_widths: sheet.column_widths.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct AxisStyleRestore {
    formats: Vec<FormatRule>,
    after_formats: Vec<FormatRule>,
    conditional_formats: Vec<ConditionalFormatRule>,
    after_conditional_formats: Vec<ConditionalFormatRule>,
    charts: Vec<SheetChart>,
    after_charts: Vec<SheetChart>,
    column_widths: Option<BTreeMap<u32, u32>>,
    after_column_widths: Option<BTreeMap<u32, u32>>,
}

impl AxisStyleRestore {
    fn between(old: AxisStyle, new: AxisStyle, columns: bool) -> Self {
        Self {
            formats: old.formats,
            after_formats: new.formats,
            conditional_formats: old.conditional_formats,
            after_conditional_formats: new.conditional_formats,
            charts: old.charts,
            after_charts: new.charts,
            column_widths: columns.then_some(old.column_widths),
            after_column_widths: columns.then_some(new.column_widths),
        }
    }
}

fn apply_axis_style_geometry(sheet: &mut MSheet, movement: AxisMove) {
    sheet.formats = transform_formats_only_model(&sheet.formats, movement);
    sheet.conditional_formats =
        transform_conditional_formats_only_model(&sheet.conditional_formats, movement);
    sheet.charts = transform_charts_only_model(&sheet.charts, movement);
    if movement.axis == Axis::Columns {
        sheet.column_widths = transform_widths_only_model(&sheet.column_widths, movement);
    }
}

fn apply_axis_style_restore(sheet: &mut MSheet, movement: AxisMove, restore: &AxisStyleRestore) {
    let after_formats = transform_formats_only_model(&restore.after_formats, movement);
    sheet.formats =
        rain_core::spreadsheet::restored_formats(&restore.formats, &after_formats, &sheet.formats);
    let after_conditional =
        transform_conditional_formats_only_model(&restore.after_conditional_formats, movement);
    if sheet.conditional_formats == after_conditional {
        sheet.conditional_formats = restore.conditional_formats.clone();
    }
    let after_charts = transform_charts_only_model(&restore.after_charts, movement);
    if sheet.charts == after_charts {
        sheet.charts = restore.charts.clone();
    }
    if let (Some(before_widths), Some(after_widths)) =
        (&restore.column_widths, &restore.after_column_widths)
    {
        let after_in_geometry = transform_widths_only_model(after_widths, movement);
        let current = sheet.column_widths.clone();
        let mut columns: BTreeSet<u32> = BTreeSet::new();
        columns.extend(before_widths.keys().copied());
        columns.extend(after_in_geometry.keys().copied());
        columns.extend(current.keys().copied());
        let mut result = BTreeMap::new();
        for column in columns {
            let before_value = before_widths.get(&column).copied();
            let after_value = after_in_geometry.get(&column).copied();
            let current_value = current.get(&column).copied();
            let desired = if current_value == after_value {
                before_value
            } else {
                current_value
            };
            if let Some(width) = desired {
                result.insert(column, width);
            }
        }
        sheet.column_widths = result;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WidthChange {
    column: u32,
    width: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WidthMerge {
    column: u32,
    before: Option<u32>,
    after: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
struct SortSnapshot {
    cells: BTreeMap<Coord, MCell>,
    formats: Vec<FormatRule>,
    charts: Vec<SheetChart>,
    after_formats: Vec<FormatRule>,
}

fn cells_in_range(sheet: &MSheet, range: CellRange) -> BTreeMap<Coord, MCell> {
    sheet
        .cells
        .iter()
        .filter(|((row, col), _)| range.contains(CellRef::new(*row, *col)))
        .map(|(&coord, value)| (coord, value.clone()))
        .collect()
}

#[derive(Clone, Debug)]
enum MSortValue {
    Empty,
    Number(f64),
    Text(String),
    Error(String),
}

fn fold_accent_model(ch: char) -> char {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'æ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' | 'ð' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'œ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        'ß' => 's',
        other => other,
    }
}

fn fold_text_model(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(fold_accent_model)
        .collect()
}

fn digit_run_end_model(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_ascii_digit() {
        index += 1;
    }
    index
}

fn compare_digit_runs_model(a: &[char], b: &[char]) -> std::cmp::Ordering {
    let a_trim: Vec<&char> = a.iter().skip_while(|ch| **ch == '0').collect();
    let b_trim: Vec<&char> = b.iter().skip_while(|ch| **ch == '0').collect();
    let length = a_trim.len().cmp(&b_trim.len());
    if length != std::cmp::Ordering::Equal {
        return length;
    }
    for (left, right) in a_trim.iter().zip(b_trim.iter()) {
        let ordering = left.cmp(right);
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

fn compare_text_model(a: &str, b: &str) -> std::cmp::Ordering {
    let folded_a: Vec<char> = fold_text_model(a).chars().collect();
    let folded_b: Vec<char> = fold_text_model(b).chars().collect();
    let mut ia = 0;
    let mut ib = 0;
    while ia < folded_a.len() && ib < folded_b.len() {
        let (ca, cb) = (folded_a[ia], folded_b[ib]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let end_a = digit_run_end_model(&folded_a, ia);
            let end_b = digit_run_end_model(&folded_b, ib);
            let ordering = compare_digit_runs_model(&folded_a[ia..end_a], &folded_b[ib..end_b]);
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
            ia = end_a;
            ib = end_b;
            continue;
        }
        let ordering = ca.cmp(&cb);
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
        ia += 1;
        ib += 1;
    }
    folded_a.len().cmp(&folded_b.len())
}

fn sort_category(value: &MSortValue) -> u8 {
    match value {
        MSortValue::Number(_) => 0,
        MSortValue::Text(_) => 1,
        MSortValue::Error(_) => 3,
        MSortValue::Empty => 4,
    }
}

fn compare_sort_values_model(
    left: &MSortValue,
    right: &MSortValue,
    direction: SortDirection,
) -> std::cmp::Ordering {
    let (left_cat, right_cat) = (sort_category(left), sort_category(right));
    if left_cat == 4 || right_cat == 4 {
        return left_cat.cmp(&right_cat);
    }
    let base = if left_cat != right_cat {
        left_cat.cmp(&right_cat)
    } else {
        match (left, right) {
            (MSortValue::Number(a), MSortValue::Number(b)) => a.total_cmp(b),
            (MSortValue::Text(a), MSortValue::Text(b)) => compare_text_model(a, b),
            (MSortValue::Error(a), MSortValue::Error(b)) => a.cmp(b),
            _ => std::cmp::Ordering::Equal,
        }
    };
    match direction {
        SortDirection::Asc => base,
        SortDirection::Desc => base.reverse(),
    }
}

fn sort_value_at(book: &BookModel, sheet_idx: usize, row: u32, col: u32) -> MSortValue {
    match book.sheets[sheet_idx].cells.get(&(row, col)) {
        None => MSortValue::Empty,
        Some(MCell::Text(text)) => MSortValue::Text(text.clone()),
        Some(MCell::Number(n)) => MSortValue::Number(*n as f64),
        Some(MCell::Formula(_)) => {
            let mut stack = BTreeSet::new();
            match eval_cell(book, sheet_idx, (row, col), &mut stack) {
                Ok(Some(n)) => MSortValue::Number(n as f64),
                Ok(None) => MSortValue::Empty,
                Err(err) => MSortValue::Error(err),
            }
        }
    }
}

fn rewrite_formula_for_sort_model(
    text: &str,
    formula_row: u32,
    range: CellRange,
    heading_row: bool,
    row_map: &BTreeMap<u32, u32>,
) -> Result<String, String> {
    let Some(&own_new_row) = row_map.get(&formula_row) else {
        return Ok(text.to_owned());
    };
    let Some((start, end)) = parse_formula_range(text) else {
        return Ok(text.to_owned());
    };
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    let last_data = range.end.row;
    let low_row = start.0.min(end.0);
    let high_row = start.0.max(end.0);
    let low_col = start.1.min(end.1);
    let high_col = start.1.max(end.1);
    let moved_rows_low = low_row.max(first_data);
    let moved_rows_high = high_row.min(last_data);
    let moved_cols_low = low_col.max(range.start.column);
    let moved_cols_high = high_col.min(range.end.column);
    if moved_rows_low > moved_rows_high || moved_cols_low > moved_cols_high {
        return Ok(text.to_owned());
    }
    let only_own_row = low_row == formula_row && high_row == formula_row;
    if !only_own_row {
        let hits_other_row = moved_rows_low <= formula_row.saturating_sub(1)
            || moved_rows_high >= formula_row.saturating_add(1);
        if hits_other_row {
            return Err(format!(
                "refers to {}:{} in another row of the sort range",
                a1(start),
                a1(end)
            ));
        }
        return Err(format!(
            "refers to {}:{} which only partly overlaps the sort range",
            a1(start),
            a1(end)
        ));
    }
    if moved_cols_low != low_col || moved_cols_high != high_col {
        return Err(format!(
            "refers to {}:{} which only partly overlaps the sort range",
            a1(start),
            a1(end)
        ));
    }
    let new_start = if own_new_row != start.0 {
        (own_new_row, start.1)
    } else {
        start
    };
    let new_end = if own_new_row != end.0 {
        (own_new_row, end.1)
    } else {
        end
    };
    Ok(render_formula_range(new_start, new_end))
}

fn split_rect_outside_model(
    outer: (u32, u32, u32, u32),
    inner: (u32, u32, u32, u32),
) -> Vec<(u32, u32, u32, u32)> {
    let (r1, r2, c1, c2) = outer;
    let (ir1, ir2, ic1, ic2) = inner;
    let mut out = Vec::new();
    if r1 < ir1 {
        out.push((r1, ir1 - 1, c1, c2));
    }
    if ir2 < r2 {
        out.push((ir2 + 1, r2, c1, c2));
    }
    if c1 < ic1 {
        out.push((ir1, ir2, c1, ic1 - 1));
    }
    if ic2 < c2 {
        out.push((ir1, ir2, ic2 + 1, c2));
    }
    out
}

fn cells_target_model(r1: u32, r2: u32, c1: u32, c2: u32) -> FormatRange {
    FormatRange::Cells(CellRange {
        start: CellRef::new(r1, c1),
        end: CellRef::new(r2, c2),
    })
}

fn map_rows_to_runs_model(rows: &[u32], row_map: &BTreeMap<u32, u32>) -> Vec<(u32, u32)> {
    let mut destinations: Vec<u32> = rows
        .iter()
        .filter_map(|row| row_map.get(row).copied())
        .collect();
    destinations.sort_unstable();
    destinations.dedup();
    let mut runs = Vec::new();
    let mut iter = destinations.into_iter();
    let Some(first) = iter.next() else {
        return runs;
    };
    let mut start = first;
    let mut last = first;
    for row in iter {
        if row == last.saturating_add(1) {
            last = row;
        } else {
            runs.push((start, last));
            start = row;
            last = row;
        }
    }
    runs.push((start, last));
    runs
}

fn move_formats_through_sort_model(
    formats: &[FormatRule],
    range: CellRange,
    heading_row: bool,
    row_map: &BTreeMap<u32, u32>,
) -> Vec<FormatRule> {
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    let mut out = Vec::with_capacity(formats.len());
    for rule in formats {
        match &rule.target {
            FormatRange::Columns { .. } => out.push(rule.clone()),
            FormatRange::Rows { from, to } => {
                let low = (*from).max(first_data);
                let high = (*to).min(range.end.row);
                if low > high {
                    out.push(rule.clone());
                    continue;
                }
                if *from < low {
                    out.push(FormatRule {
                        target: FormatRange::Rows {
                            from: *from,
                            to: low - 1,
                        },
                        format: rule.format.clone(),
                    });
                }
                let rows: Vec<u32> = (low..=high).collect();
                for (start, end) in map_rows_to_runs_model(&rows, row_map) {
                    out.push(FormatRule {
                        target: FormatRange::Rows {
                            from: start,
                            to: end,
                        },
                        format: rule.format.clone(),
                    });
                }
                if high < *to {
                    out.push(FormatRule {
                        target: FormatRange::Rows {
                            from: high + 1,
                            to: *to,
                        },
                        format: rule.format.clone(),
                    });
                }
            }
            FormatRange::Cells(cells) => {
                let (r1, r2) = (cells.start.row, cells.end.row);
                let (c1, c2) = (cells.start.column, cells.end.column);
                let ir1 = r1.max(first_data);
                let ir2 = r2.min(range.end.row);
                let ic1 = c1.max(range.start.column);
                let ic2 = c2.min(range.end.column);
                if ir1 > ir2 || ic1 > ic2 {
                    out.push(rule.clone());
                    continue;
                }
                for (pr1, pr2, pc1, pc2) in
                    split_rect_outside_model((r1, r2, c1, c2), (ir1, ir2, ic1, ic2))
                {
                    out.push(FormatRule {
                        target: cells_target_model(pr1, pr2, pc1, pc2),
                        format: rule.format.clone(),
                    });
                }
                let rows: Vec<u32> = (ir1..=ir2).collect();
                for (start, end) in map_rows_to_runs_model(&rows, row_map) {
                    out.push(FormatRule {
                        target: cells_target_model(start, end, ic1, ic2),
                        format: rule.format.clone(),
                    });
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    RestoreCells {
        sheet: String,
        cells: BTreeMap<Coord, Option<MCell>>,
    },
    ApplyFormat {
        sheet: String,
        range: FormatRange,
        format: CellFormat,
    },
    RestoreFormats {
        sheet: String,
        before: Vec<FormatRule>,
        after: Vec<FormatRule>,
    },
    SetColumnWidths {
        sheet: String,
        changes: Vec<WidthChange>,
    },
    MergeColumnWidths {
        sheet: String,
        changes: Vec<WidthMerge>,
    },
    SetConditionalFormats {
        sheet: String,
        rules: Vec<ConditionalFormatRule>,
    },
    SetCharts {
        sheet: String,
        charts: Vec<SheetChart>,
    },
    Sort {
        sheet: String,
        range: CellRange,
        columns: Vec<SortColumn>,
        heading_row: bool,
        restore: Option<SortSnapshot>,
    },
    InsertRows {
        sheet: String,
        at: u32,
        count: u32,
        restore: Option<BTreeMap<Coord, MCell>>,
        restore_formulas: BTreeMap<Coord, String>,
        styles: Option<AxisStyleRestore>,
    },
    DeleteRows {
        sheet: String,
        at: u32,
        count: u32,
        styles: Option<AxisStyleRestore>,
    },
    InsertCols {
        sheet: String,
        at: u32,
        count: u32,
        restore: Option<BTreeMap<Coord, MCell>>,
        restore_formulas: BTreeMap<Coord, String>,
        styles: Option<AxisStyleRestore>,
    },
    DeleteCols {
        sheet: String,
        at: u32,
        count: u32,
        styles: Option<AxisStyleRestore>,
    },
    AddSheet {
        name: String,
        index: usize,
        restore: Option<MSheet>,
    },
    DeleteSheet {
        sheet: String,
    },
    RenameSheet {
        from: String,
        to: String,
    },
    MoveSheet {
        sheet: String,
        index: usize,
    },
}

fn apply_sort_forward(
    book: &mut BookModel,
    sheet: &str,
    range: CellRange,
    columns: &[SortColumn],
    heading_row: bool,
) -> Result<Step, String> {
    if columns.is_empty() {
        return Err("sort needs at least one column to sort by".to_owned());
    }
    let mut seen = BTreeSet::new();
    for column in columns {
        if column.column < range.start.column || column.column > range.end.column {
            return Err(format!(
                "sort column {} is outside the range {range}",
                column.column
            ));
        }
        if !seen.insert(column.column) {
            return Err(format!(
                "sort column {} is listed more than once",
                column.column
            ));
        }
    }
    let first_data = if heading_row {
        range.start.row.saturating_add(1)
    } else {
        range.start.row
    };
    if first_data > range.end.row {
        return Err("sort range has no data rows below its heading row".to_owned());
    }
    let Some(sheet_idx) = book.sheet_idx(sheet) else {
        return Err(format!("sheet '{sheet}' not found"));
    };
    let mut keys: BTreeMap<(u32, u32), MSortValue> = BTreeMap::new();
    for row in first_data..=range.end.row {
        for column in columns {
            keys.insert(
                (row, column.column),
                sort_value_at(book, sheet_idx, row, column.column),
            );
        }
    }
    let rows: Vec<u32> = (first_data..=range.end.row).collect();
    let mut order = rows.clone();
    order.sort_by(|a, b| {
        for sort_column in columns {
            let left = keys
                .get(&(*a, sort_column.column))
                .cloned()
                .unwrap_or(MSortValue::Empty);
            let right = keys
                .get(&(*b, sort_column.column))
                .cloned()
                .unwrap_or(MSortValue::Empty);
            let ordering = compare_sort_values_model(&left, &right, sort_column.direction);
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
        }
        a.cmp(b)
    });
    let mut row_map = BTreeMap::new();
    for (index, old_row) in order.into_iter().enumerate() {
        row_map.insert(old_row, first_data + index as u32);
    }
    let old_sheet = book.sheets[sheet_idx].clone();
    let snapshot_cells = cells_in_range(&old_sheet, range);
    let snapshot_formats = old_sheet.formats.clone();
    let snapshot_charts = old_sheet.charts.clone();
    let mut working = old_sheet.clone();
    let data_range = CellRange {
        start: CellRef::new(first_data, range.start.column),
        end: CellRef::new(range.end.row, range.end.column),
    };
    let mut moved = Vec::new();
    let mut retained = BTreeMap::new();
    for (coord, value) in &working.cells {
        let cell = CellRef::new(coord.0, coord.1);
        if data_range.contains(cell) {
            let new_row = row_map.get(&coord.0).copied().unwrap_or(coord.0);
            let new_value = match value {
                MCell::Formula(text) => MCell::Formula(rewrite_formula_for_sort_model(
                    text,
                    coord.0,
                    range,
                    heading_row,
                    &row_map,
                )?),
                other => other.clone(),
            };
            moved.push(((new_row, coord.1), new_value));
        } else {
            retained.insert(*coord, value.clone());
        }
    }
    for (coord, value) in moved {
        retained.insert(coord, value);
    }
    working.cells = retained;
    working.formats =
        move_formats_through_sort_model(&snapshot_formats, range, heading_row, &row_map);
    book.sheets[sheet_idx] = working;
    Ok(Step::Sort {
        sheet: sheet.to_owned(),
        range,
        columns: columns.to_vec(),
        heading_row,
        restore: Some(SortSnapshot {
            cells: snapshot_cells,
            formats: snapshot_formats,
            charts: snapshot_charts,
            after_formats: book.sheets[sheet_idx].formats.clone(),
        }),
    })
}

fn apply_sort_restore(
    book: &mut BookModel,
    sheet: &str,
    range: CellRange,
    columns: &[SortColumn],
    heading_row: bool,
    snapshot: &SortSnapshot,
) -> Result<Step, String> {
    let Some(idx) = book.sheet_idx(sheet) else {
        return Err(format!("sheet '{sheet}' not found"));
    };
    let current = book.sheets[idx].clone();
    let current_cells = cells_in_range(&current, range);
    let current_formats = current.formats.clone();
    let current_charts = current.charts.clone();
    let mut cells = current.cells.clone();
    cells.retain(|coord, _| !range.contains(CellRef::new(coord.0, coord.1)));
    for (coord, value) in &snapshot.cells {
        if range.contains(CellRef::new(coord.0, coord.1)) {
            cells.insert(*coord, value.clone());
        }
    }
    let formats = rain_core::spreadsheet::restored_formats(
        &snapshot.formats,
        &snapshot.after_formats,
        &current_formats,
    );
    let updated = &mut book.sheets[idx];
    updated.cells = cells;
    updated.formats = formats.clone();
    updated.charts = snapshot.charts.clone();
    Ok(Step::Sort {
        sheet: sheet.to_owned(),
        range,
        columns: columns.to_vec(),
        heading_row,
        restore: Some(SortSnapshot {
            cells: current_cells,
            formats: current_formats,
            charts: current_charts,
            after_formats: formats,
        }),
    })
}

impl Step {
    fn touched_cells(&self) -> Vec<(String, u32, u32)> {
        match self {
            Self::RestoreCells { sheet, cells } => {
                cells.keys().map(|&(r, c)| (sheet.clone(), r, c)).collect()
            }
            _ => Vec::new(),
        }
    }

    fn is_structural(&self) -> bool {
        matches!(
            self,
            Self::InsertRows { .. }
                | Self::DeleteRows { .. }
                | Self::InsertCols { .. }
                | Self::DeleteCols { .. }
                | Self::AddSheet { .. }
                | Self::DeleteSheet { .. }
                | Self::RenameSheet { .. }
                | Self::MoveSheet { .. }
        )
    }

    fn is_style_only(&self) -> bool {
        matches!(
            self,
            Self::ApplyFormat { .. }
                | Self::RestoreFormats { .. }
                | Self::SetColumnWidths { .. }
                | Self::MergeColumnWidths { .. }
                | Self::SetConditionalFormats { .. }
                | Self::SetCharts { .. }
        )
    }

    /// Applies this step to one Spreadsheet, returning the step that undoes it.
    fn apply(&self, book: &mut BookModel) -> Result<Step, String> {
        match self {
            Self::RestoreCells { sheet, cells } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let mut before = BTreeMap::new();
                for (&coord, value) in cells {
                    if coord.0 == 0 || coord.1 == 0 || coord.0 > 1_048_576 || coord.1 > 16_384 {
                        return Err(format!("cell address out of range: {}", a1(coord)));
                    }
                    if let Some(v) = value {
                        validate_model_cell(v)?;
                    }
                    before.insert(coord, sh.cells.get(&coord).cloned());
                    match value {
                        Some(v) => {
                            sh.cells.insert(coord, v.clone());
                        }
                        None => {
                            sh.cells.remove(&coord);
                        }
                    }
                }
                Ok(Self::RestoreCells {
                    sheet: sheet.clone(),
                    cells: before,
                })
            }
            Self::ApplyFormat {
                sheet,
                range,
                format,
            } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let before = sh.formats.clone();
                let after = apply_format_rule(&before, range, format);
                sh.formats = after.clone();
                Ok(Self::RestoreFormats {
                    sheet: sheet.clone(),
                    before,
                    after,
                })
            }
            Self::RestoreFormats {
                sheet,
                before,
                after,
            } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let current = sh.formats.clone();
                let result = rain_core::spreadsheet::restored_formats(before, after, &current);
                sh.formats = result.clone();
                Ok(Self::RestoreFormats {
                    sheet: sheet.clone(),
                    before: current,
                    after: result,
                })
            }
            Self::SetColumnWidths { sheet, changes } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let mut merges = Vec::new();
                for change in changes {
                    let old = sh.column_widths.get(&change.column).copied();
                    match change.width {
                        Some(width) => {
                            sh.column_widths.insert(change.column, width);
                        }
                        None => {
                            sh.column_widths.remove(&change.column);
                        }
                    }
                    merges.push(WidthMerge {
                        column: change.column,
                        before: old,
                        after: change.width,
                    });
                }
                Ok(Self::MergeColumnWidths {
                    sheet: sheet.clone(),
                    changes: merges,
                })
            }
            Self::MergeColumnWidths { sheet, changes } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let mut next = Vec::new();
                for change in changes {
                    let current = sh.column_widths.get(&change.column).copied();
                    let desired = if current == change.after {
                        change.before
                    } else {
                        current
                    };
                    match desired {
                        Some(width) => {
                            sh.column_widths.insert(change.column, width);
                        }
                        None => {
                            sh.column_widths.remove(&change.column);
                        }
                    }
                    next.push(WidthMerge {
                        column: change.column,
                        before: current,
                        after: desired,
                    });
                }
                Ok(Self::MergeColumnWidths {
                    sheet: sheet.clone(),
                    changes: next,
                })
            }
            Self::SetConditionalFormats { sheet, rules } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let old = std::mem::replace(&mut sh.conditional_formats, rules.clone());
                Ok(Self::SetConditionalFormats {
                    sheet: sheet.clone(),
                    rules: old,
                })
            }
            Self::SetCharts { sheet, charts } => {
                let Some(sh) = book.sheet_mut(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let old = std::mem::replace(&mut sh.charts, charts.clone());
                Ok(Self::SetCharts {
                    sheet: sheet.clone(),
                    charts: old,
                })
            }
            Self::Sort {
                sheet,
                range,
                columns,
                heading_row,
                restore,
            } => {
                if let Some(snapshot) = restore {
                    apply_sort_restore(book, sheet, *range, columns, *heading_row, snapshot)
                } else {
                    apply_sort_forward(book, sheet, *range, columns, *heading_row)
                }
            }
            Self::InsertRows {
                sheet,
                at,
                count,
                restore,
                restore_formulas,
                styles,
            } => {
                if *count == 0 || *at == 0 || *at + *count - 1 > 1_048_576 {
                    return Err("row range out of range".to_owned());
                }
                let Some(idx) = book.sheet_idx(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let old_style = AxisStyle::capture(&book.sheets[idx]);
                let old_cells = std::mem::take(&mut book.sheets[idx].cells);
                let mut new_cells = BTreeMap::new();
                for (coord, value) in old_cells {
                    let new_coord = (map_insert(coord.0, *at, *count), coord.1);
                    let new_value = match value {
                        MCell::Formula(text) => {
                            MCell::Formula(rewrite_formula_axis(&text, true, true, *at, *count))
                        }
                        other => other,
                    };
                    new_cells.insert(new_coord, new_value);
                }
                if let Some(cells) = restore {
                    for (coord, value) in cells {
                        new_cells.insert(*coord, value.clone());
                    }
                }
                book.sheets[idx].cells = new_cells;
                for (coord, old_text) in restore_formulas {
                    let Some(cell) = book.sheets[idx].cells.get_mut(coord) else {
                        return Err("restore references missing formula cell".to_owned());
                    };
                    if matches!(cell, MCell::Formula(_)) {
                        *cell = MCell::Formula(old_text.clone());
                    } else {
                        return Err("restore references missing formula cell".to_owned());
                    }
                }
                let movement = AxisMove {
                    axis: Axis::Rows,
                    insert: true,
                    at: *at,
                    count: *count,
                };
                apply_axis_style_geometry(&mut book.sheets[idx], movement);
                if let Some(restore_styles) = styles {
                    apply_axis_style_restore(&mut book.sheets[idx], movement, restore_styles);
                }
                let new_style = AxisStyle::capture(&book.sheets[idx]);
                Ok(Self::DeleteRows {
                    sheet: sheet.clone(),
                    at: *at,
                    count: *count,
                    styles: Some(AxisStyleRestore::between(old_style, new_style, false)),
                })
            }
            Self::DeleteRows {
                sheet,
                at,
                count,
                styles,
            } => {
                if *count == 0 || *at == 0 || *at + *count - 1 > 1_048_576 {
                    return Err("row range out of range".to_owned());
                }
                let Some(idx) = book.sheet_idx(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let old_style = AxisStyle::capture(&book.sheets[idx]);
                let end = *at + *count - 1;
                let old_cells = std::mem::take(&mut book.sheets[idx].cells);
                let mut new_cells = BTreeMap::new();
                let mut deleted = BTreeMap::new();
                let mut restore_formulas = BTreeMap::new();
                for (coord, value) in old_cells {
                    if coord.0 >= *at && coord.0 <= end {
                        deleted.insert(coord, value);
                        continue;
                    }
                    let old_formula = match &value {
                        MCell::Formula(text) => Some(text.clone()),
                        _ => None,
                    };
                    let new_coord = if coord.0 > end {
                        (coord.0 - *count, coord.1)
                    } else {
                        coord
                    };
                    let new_value = match value {
                        MCell::Formula(text) => {
                            let rewritten = rewrite_formula_axis(&text, true, false, *at, *count);
                            if old_formula.as_deref() != Some(rewritten.as_str()) {
                                restore_formulas.insert(coord, text);
                            }
                            MCell::Formula(rewritten)
                        }
                        other => other,
                    };
                    new_cells.insert(new_coord, new_value);
                }
                book.sheets[idx].cells = new_cells;
                let movement = AxisMove {
                    axis: Axis::Rows,
                    insert: false,
                    at: *at,
                    count: *count,
                };
                apply_axis_style_geometry(&mut book.sheets[idx], movement);
                if let Some(restore_styles) = styles {
                    apply_axis_style_restore(&mut book.sheets[idx], movement, restore_styles);
                }
                let new_style = AxisStyle::capture(&book.sheets[idx]);
                Ok(Self::InsertRows {
                    sheet: sheet.clone(),
                    at: *at,
                    count: *count,
                    restore: Some(deleted),
                    restore_formulas,
                    styles: Some(AxisStyleRestore::between(old_style, new_style, false)),
                })
            }
            Self::InsertCols {
                sheet,
                at,
                count,
                restore,
                restore_formulas,
                styles,
            } => {
                if *count == 0 || *at == 0 || *at + *count - 1 > 16_384 {
                    return Err("column range out of range".to_owned());
                }
                let Some(idx) = book.sheet_idx(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let old_style = AxisStyle::capture(&book.sheets[idx]);
                let old_cells = std::mem::take(&mut book.sheets[idx].cells);
                let mut new_cells = BTreeMap::new();
                for (coord, value) in old_cells {
                    let new_coord = (coord.0, map_insert(coord.1, *at, *count));
                    let new_value = match value {
                        MCell::Formula(text) => {
                            MCell::Formula(rewrite_formula_axis(&text, false, true, *at, *count))
                        }
                        other => other,
                    };
                    new_cells.insert(new_coord, new_value);
                }
                if let Some(cells) = restore {
                    for (coord, value) in cells {
                        new_cells.insert(*coord, value.clone());
                    }
                }
                book.sheets[idx].cells = new_cells;
                for (coord, old_text) in restore_formulas {
                    let Some(cell) = book.sheets[idx].cells.get_mut(coord) else {
                        return Err("restore references missing formula cell".to_owned());
                    };
                    if matches!(cell, MCell::Formula(_)) {
                        *cell = MCell::Formula(old_text.clone());
                    } else {
                        return Err("restore references missing formula cell".to_owned());
                    }
                }
                let movement = AxisMove {
                    axis: Axis::Columns,
                    insert: true,
                    at: *at,
                    count: *count,
                };
                apply_axis_style_geometry(&mut book.sheets[idx], movement);
                if let Some(restore_styles) = styles {
                    apply_axis_style_restore(&mut book.sheets[idx], movement, restore_styles);
                }
                let new_style = AxisStyle::capture(&book.sheets[idx]);
                Ok(Self::DeleteCols {
                    sheet: sheet.clone(),
                    at: *at,
                    count: *count,
                    styles: Some(AxisStyleRestore::between(old_style, new_style, true)),
                })
            }
            Self::DeleteCols {
                sheet,
                at,
                count,
                styles,
            } => {
                if *count == 0 || *at == 0 || *at + *count - 1 > 16_384 {
                    return Err("column range out of range".to_owned());
                }
                let Some(idx) = book.sheet_idx(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                let old_style = AxisStyle::capture(&book.sheets[idx]);
                let end = *at + *count - 1;
                let old_cells = std::mem::take(&mut book.sheets[idx].cells);
                let mut new_cells = BTreeMap::new();
                let mut deleted = BTreeMap::new();
                let mut restore_formulas = BTreeMap::new();
                for (coord, value) in old_cells {
                    if coord.1 >= *at && coord.1 <= end {
                        deleted.insert(coord, value);
                        continue;
                    }
                    let old_formula = match &value {
                        MCell::Formula(text) => Some(text.clone()),
                        _ => None,
                    };
                    let new_coord = if coord.1 > end {
                        (coord.0, coord.1 - *count)
                    } else {
                        coord
                    };
                    let new_value = match value {
                        MCell::Formula(text) => {
                            let rewritten = rewrite_formula_axis(&text, false, false, *at, *count);
                            if old_formula.as_deref() != Some(rewritten.as_str()) {
                                restore_formulas.insert(coord, text);
                            }
                            MCell::Formula(rewritten)
                        }
                        other => other,
                    };
                    new_cells.insert(new_coord, new_value);
                }
                book.sheets[idx].cells = new_cells;
                let movement = AxisMove {
                    axis: Axis::Columns,
                    insert: false,
                    at: *at,
                    count: *count,
                };
                apply_axis_style_geometry(&mut book.sheets[idx], movement);
                if let Some(restore_styles) = styles {
                    apply_axis_style_restore(&mut book.sheets[idx], movement, restore_styles);
                }
                let new_style = AxisStyle::capture(&book.sheets[idx]);
                Ok(Self::InsertCols {
                    sheet: sheet.clone(),
                    at: *at,
                    count: *count,
                    restore: Some(deleted),
                    restore_formulas,
                    styles: Some(AxisStyleRestore::between(old_style, new_style, true)),
                })
            }
            Self::AddSheet {
                name,
                index,
                restore,
            } => {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err("sheet name cannot be empty".to_owned());
                }
                if book.has_sheet_ci(trimmed) {
                    return Err(format!("sheet '{trimmed}' already exists"));
                }
                if *index > book.sheets.len() {
                    return Err(format!("sheet index {index} out of range"));
                }
                let sheet = match restore {
                    Some(sheet) => sheet.clone(),
                    None => MSheet::new(trimmed),
                };
                book.sheets.insert(*index, sheet);
                Ok(Self::DeleteSheet {
                    sheet: trimmed.to_owned(),
                })
            }
            Self::DeleteSheet { sheet } => {
                let Some(index) = book.sheet_idx(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                if book.sheets.len() <= 1 {
                    return Err("cannot delete the last remaining Sheet".to_owned());
                }
                let removed = book.sheets.remove(index);
                Ok(Self::AddSheet {
                    name: removed.name.clone(),
                    index,
                    restore: Some(removed),
                })
            }
            Self::RenameSheet { from, to } => {
                let trimmed = to.trim();
                if trimmed.is_empty() {
                    return Err("sheet name cannot be empty".to_owned());
                }
                let Some(index) = book.sheet_idx(from) else {
                    return Err(format!("sheet '{from}' not found"));
                };
                if book
                    .sheets
                    .iter()
                    .enumerate()
                    .any(|(i, s)| i != index && s.name.eq_ignore_ascii_case(trimmed))
                {
                    return Err(format!("sheet '{trimmed}' already exists"));
                }
                book.sheets[index].name = trimmed.to_owned();
                Ok(Self::RenameSheet {
                    from: trimmed.to_owned(),
                    to: from.clone(),
                })
            }
            Self::MoveSheet { sheet, index } => {
                let Some(from) = book.sheet_idx(sheet) else {
                    return Err(format!("sheet '{sheet}' not found"));
                };
                if *index >= book.sheets.len() {
                    return Err(format!("sheet index {index} out of range"));
                }
                let removed = book.sheets.remove(from);
                book.sheets.insert(*index, removed);
                Ok(Self::MoveSheet {
                    sheet: sheet.clone(),
                    index: from,
                })
            }
        }
    }
}

fn validate_model_cell(cell: &MCell) -> Result<(), String> {
    match cell {
        MCell::Text(text) => {
            if text.contains('\0') {
                return Err("cell text cannot contain null bytes".to_owned());
            }
            if text.chars().count() > 32_767 {
                return Err("cell text too long".to_owned());
            }
            Ok(())
        }
        MCell::Number(n) => {
            if n.unsigned_abs() > 9_007_199_254_740_992 {
                return Err("number out of precise range".to_owned());
            }
            Ok(())
        }
        MCell::Formula(text) => {
            if !text.starts_with('=') {
                return Err("formula must start with =".to_owned());
            }
            validate_model_cell(&MCell::Text(text.clone()))
        }
    }
}

fn resolve_text_cell(value: &SpecValue, token: &str) -> MCell {
    match value {
        SpecValue::Number { n } => MCell::Number(*n),
        SpecValue::Text => MCell::Text(token.to_owned()),
        SpecValue::FormulaSum {
            start_row,
            start_col,
            end_row,
            end_col,
        } => MCell::Formula(render_formula_range(
            (*start_row, *start_col),
            (*end_row, *end_col),
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SpecValue {
    Number {
        n: i64,
    },
    Text,
    FormulaSum {
        start_row: u32,
        start_col: u32,
        end_row: u32,
        end_col: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecCell {
    row: u32,
    col: u32,
    value: SpecValue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SpecOp {
    SetCells {
        sheet: String,
        cells: Vec<SpecCell>,
    },
    ClearCells {
        sheet: String,
        cells: Vec<(u32, u32)>,
    },
    InsertRows {
        sheet: String,
        at: u32,
        count: u32,
    },
    DeleteRows {
        sheet: String,
        at: u32,
        count: u32,
    },
    InsertCols {
        sheet: String,
        at: u32,
        count: u32,
    },
    DeleteCols {
        sheet: String,
        at: u32,
        count: u32,
    },
    AddSheet {
        name: String,
        index: Option<u32>,
    },
    RenameSheet {
        sheet: String,
        to: String,
    },
    MoveSheet {
        sheet: String,
        index: u32,
    },
    DeleteSheet {
        sheet: String,
    },
    Format {
        sheet: String,
        range: FormatRange,
        format: CellFormat,
    },
    SetColumnWidths {
        sheet: String,
        widths: Vec<ColumnWidth>,
    },
    SetConditionalFormats {
        sheet: String,
        rules: Vec<ConditionalFormatRule>,
    },
    SetCharts {
        sheet: String,
        charts: Vec<SheetChart>,
    },
    Sort {
        sheet: String,
        range: CellRange,
        columns: Vec<SortColumn>,
        heading_row: bool,
    },
}

fn validate_format_range_model(range: &FormatRange) -> Result<(), String> {
    match range {
        FormatRange::Cells(range) => {
            if range.start.row == 0
                || range.end.row > MAX_ROWS
                || range.start.column == 0
                || range.end.column > MAX_COLUMNS
                || range.start.row > range.end.row
                || range.start.column > range.end.column
            {
                return Err("format range is outside spreadsheet limits".to_owned());
            }
        }
        FormatRange::Columns { from, to } => {
            if *from == 0 || *to > MAX_COLUMNS || from > to {
                return Err("format columns are outside spreadsheet limits".to_owned());
            }
        }
        FormatRange::Rows { from, to } => {
            if *from == 0 || *to > MAX_ROWS || from > to {
                return Err("format rows are outside spreadsheet limits".to_owned());
            }
        }
    }
    Ok(())
}

fn validate_conditional_formats_model(rules: &[ConditionalFormatRule]) -> Result<(), String> {
    if rules.len() > MAX_CONDITIONAL_FORMAT_RULES {
        return Err("too many conditional formatting rules".to_owned());
    }
    for rule in rules {
        validate_format_range_model(&FormatRange::Cells(rule.range))?;
        let numbers_ok = match &rule.op {
            CondFormatOp::Gt(value)
            | CondFormatOp::Lt(value)
            | CondFormatOp::Gte(value)
            | CondFormatOp::Lte(value) => value.is_finite(),
            CondFormatOp::Between { min, max } => min.is_finite() && max.is_finite() && min <= max,
            CondFormatOp::Eq(text) | CondFormatOp::NotEq(text) | CondFormatOp::Contains(text) => {
                !text.contains('\0') && text.chars().count() <= CELL_TEXT_LIMIT
            }
            CondFormatOp::NotEmpty => true,
        };
        if !numbers_ok {
            return Err("conditional formatting rule has an invalid value".to_owned());
        }
    }
    Ok(())
}

fn validate_charts_model(charts: &[SheetChart]) -> Result<(), String> {
    if charts.len() > MAX_SHEET_CHARTS {
        return Err("too many charts".to_owned());
    }
    let mut seen = BTreeSet::new();
    for chart in charts {
        chart.validate()?;
        if !seen.insert(chart.id.as_str()) {
            return Err(format!("duplicate chart id '{}'", chart.id));
        }
    }
    Ok(())
}

/// Applies one operation spec in the independent model, returning inverse steps.
type SpecApplyOutcome = (Vec<Step>, Vec<CellKey>);

fn apply_spec_op(
    book: &mut BookModel,
    op: &SpecOp,
    token: &str,
) -> Result<SpecApplyOutcome, String> {
    let mut inverse = Vec::new();
    let mut touched = Vec::new();
    match op {
        SpecOp::SetCells { sheet, cells } => {
            if !book.sheet_idx(sheet).is_some() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            let mut map = BTreeMap::new();
            for cell in cells {
                map.insert(
                    (cell.row, cell.col),
                    Some(resolve_text_cell(&cell.value, token)),
                );
                touched.push((sheet.clone(), cell.row, cell.col));
            }
            let step = Step::RestoreCells {
                sheet: sheet.clone(),
                cells: map,
            };
            let inv = step.apply(book)?;
            inverse.push(inv);
        }
        SpecOp::ClearCells { sheet, cells } => {
            if !book.sheet_idx(sheet).is_some() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            let mut map = BTreeMap::new();
            for &(row, col) in cells {
                map.insert((row, col), None);
                touched.push((sheet.clone(), row, col));
            }
            let step = Step::RestoreCells {
                sheet: sheet.clone(),
                cells: map,
            };
            let inv = step.apply(book)?;
            inverse.push(inv);
        }
        SpecOp::InsertRows { sheet, at, count } => {
            let step = Step::InsertRows {
                sheet: sheet.clone(),
                at: *at,
                count: *count,
                restore: None,
                restore_formulas: BTreeMap::new(),
                styles: None,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::DeleteRows { sheet, at, count } => {
            let step = Step::DeleteRows {
                sheet: sheet.clone(),
                at: *at,
                count: *count,
                styles: None,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::InsertCols { sheet, at, count } => {
            let step = Step::InsertCols {
                sheet: sheet.clone(),
                at: *at,
                count: *count,
                restore: None,
                restore_formulas: BTreeMap::new(),
                styles: None,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::DeleteCols { sheet, at, count } => {
            let step = Step::DeleteCols {
                sheet: sheet.clone(),
                at: *at,
                count: *count,
                styles: None,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::AddSheet { name, index } => {
            let idx = index.map(|i| i as usize).unwrap_or(book.sheets.len());
            if index.is_some() && idx > book.sheets.len() {
                return Err(format!("sheet index {idx} out of range"));
            }
            let step = Step::AddSheet {
                name: name.clone(),
                index: idx,
                restore: None,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::RenameSheet { sheet, to } => {
            let step = Step::RenameSheet {
                from: sheet.clone(),
                to: to.clone(),
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::MoveSheet { sheet, index } => {
            let step = Step::MoveSheet {
                sheet: sheet.clone(),
                index: *index as usize,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::DeleteSheet { sheet } => {
            let step = Step::DeleteSheet {
                sheet: sheet.clone(),
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::Format {
            sheet,
            range,
            format,
        } => {
            if book.sheet_idx(sheet).is_none() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            validate_format_range_model(range)?;
            let step = Step::ApplyFormat {
                sheet: sheet.clone(),
                range: range.clone(),
                format: format.clone(),
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::SetColumnWidths { sheet, widths } => {
            if book.sheet_idx(sheet).is_none() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            let mut changes = Vec::new();
            for change in widths {
                if change.column == 0 || change.column > MAX_COLUMNS {
                    return Err(format!("column {} out of range", change.column));
                }
                if let Some(width) = change.width
                    && !(MIN_COLUMN_WIDTH..=MAX_COLUMN_WIDTH).contains(&width)
                {
                    return Err(format!("column width {width} out of range"));
                }
                changes.push(WidthChange {
                    column: change.column,
                    width: change.width,
                });
            }
            let step = Step::SetColumnWidths {
                sheet: sheet.clone(),
                changes,
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::SetConditionalFormats { sheet, rules } => {
            if book.sheet_idx(sheet).is_none() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            validate_conditional_formats_model(rules)?;
            let step = Step::SetConditionalFormats {
                sheet: sheet.clone(),
                rules: rules.clone(),
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::SetCharts { sheet, charts } => {
            if book.sheet_idx(sheet).is_none() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            validate_charts_model(charts)?;
            let step = Step::SetCharts {
                sheet: sheet.clone(),
                charts: charts.clone(),
            };
            inverse.push(step.apply(book)?);
        }
        SpecOp::Sort {
            sheet,
            range,
            columns,
            heading_row,
        } => {
            if book.sheet_idx(sheet).is_none() {
                return Err(format!("sheet '{sheet}' not found"));
            }
            let step = Step::Sort {
                sheet: sheet.clone(),
                range: *range,
                columns: columns.clone(),
                heading_row: *heading_row,
                restore: None,
            };
            inverse.push(step.apply(book)?);
        }
    }
    Ok((inverse, touched))
}

fn spec_op_to_editop(op: &SpecOp, token: &str) -> EditOp {
    match op {
        SpecOp::SetCells { sheet, cells } => EditOp::SetCells {
            sheet: sheet.clone(),
            cells: CellAssignments(
                cells
                    .iter()
                    .map(|c| CellAssignment {
                        cell: CellRef::new(c.row, c.col),
                        value: match &c.value {
                            SpecValue::Number { n } => CellInput::Number(*n as f64),
                            SpecValue::Text => CellInput::from(token.to_owned()),
                            SpecValue::FormulaSum {
                                start_row,
                                start_col,
                                end_row,
                                end_col,
                            } => CellInput::from(render_formula_range(
                                (*start_row, *start_col),
                                (*end_row, *end_col),
                            )),
                        },
                        kept: None,
                    })
                    .collect(),
            ),
        },
        SpecOp::ClearCells { sheet, cells } => EditOp::ClearCells {
            sheet: sheet.clone(),
            cells: ClearTargets(
                cells
                    .iter()
                    .map(|&(row, col)| ClearCell {
                        cell: CellRef::new(row, col),
                        kept: None,
                    })
                    .collect(),
            ),
        },
        SpecOp::InsertRows { sheet, at, count } => EditOp::InsertRows {
            sheet: sheet.clone(),
            row: *at,
            count: *count,
            restore: None,
        },
        SpecOp::DeleteRows { sheet, at, count } => EditOp::DeleteRows {
            sheet: sheet.clone(),
            row: *at,
            count: *count,
            restore: None,
        },
        SpecOp::InsertCols { sheet, at, count } => EditOp::InsertColumns {
            sheet: sheet.clone(),
            column: *at,
            count: *count,
            restore: None,
        },
        SpecOp::DeleteCols { sheet, at, count } => EditOp::DeleteColumns {
            sheet: sheet.clone(),
            column: *at,
            count: *count,
            restore: None,
        },
        SpecOp::AddSheet { name, index } => EditOp::AddSheet {
            name: name.clone(),
            index: *index,
            restore: None,
        },
        SpecOp::RenameSheet { sheet, to } => EditOp::RenameSheet {
            sheet: sheet.clone(),
            name: to.clone(),
            restore: None,
        },
        SpecOp::MoveSheet { sheet, index } => EditOp::MoveSheet {
            sheet: sheet.clone(),
            index: *index,
        },
        SpecOp::DeleteSheet { sheet } => EditOp::DeleteSheet {
            sheet: sheet.clone(),
            restore: None,
        },
        SpecOp::Format {
            sheet,
            range,
            format,
        } => EditOp::Format {
            sheet: sheet.clone(),
            range: range.clone(),
            format: format.clone(),
            restore: None,
        },
        SpecOp::SetColumnWidths { sheet, widths } => EditOp::SetColumnWidths {
            sheet: sheet.clone(),
            widths: widths.clone(),
            restore: None,
        },
        SpecOp::SetConditionalFormats { sheet, rules } => EditOp::SetConditionalFormats {
            sheet: sheet.clone(),
            rules: rules.clone(),
        },
        SpecOp::SetCharts { sheet, charts } => EditOp::SetCharts {
            sheet: sheet.clone(),
            charts: charts.clone(),
        },
        SpecOp::Sort {
            sheet,
            range,
            columns,
            heading_row,
        } => EditOp::Sort {
            sheet: sheet.clone(),
            range: *range,
            columns: columns.clone(),
            heading_row: *heading_row,
            restore: None,
        },
    }
}

fn eval_cell(
    book: &BookModel,
    sheet_idx: usize,
    coord: Coord,
    stack: &mut BTreeSet<(usize, Coord)>,
) -> Result<Option<i64>, String> {
    let cell = book.sheets[sheet_idx].cells.get(&coord);
    match cell {
        None => Ok(None),
        Some(MCell::Text(_)) => Ok(None),
        Some(MCell::Number(n)) => Ok(Some(*n)),
        Some(MCell::Formula(text)) => {
            if !stack.insert((sheet_idx, coord)) {
                return Err("#CIRC!".to_owned());
            }
            let result = eval_formula(book, sheet_idx, text, stack);
            stack.remove(&(sheet_idx, coord));
            result.map(Some)
        }
    }
}

fn eval_formula(
    book: &BookModel,
    sheet_idx: usize,
    text: &str,
    stack: &mut BTreeSet<(usize, Coord)>,
) -> Result<i64, String> {
    if text.contains("#REF!") {
        return Err("#REF!".to_owned());
    }
    let Some((s, e)) = parse_formula_range(text) else {
        return Err("#VALUE!".to_owned());
    };
    let r1 = s.0.min(e.0);
    let r2 = s.0.max(e.0);
    let c1 = s.1.min(e.1);
    let c2 = s.1.max(e.1);
    let mut sum = 0i64;
    let coords: Vec<Coord> = book.sheets[sheet_idx]
        .cells
        .keys()
        .filter(|&&(r, c)| r >= r1 && r <= r2 && c >= c1 && c <= c2)
        .copied()
        .collect();
    for coord in coords {
        if let Some(n) = eval_cell(book, sheet_idx, coord, stack)? {
            sum = sum.checked_add(n).ok_or_else(|| "#NUM!".to_owned())?;
        }
    }
    Ok(sum)
}

fn format_target_contains_model(target: &FormatRange, coord: Coord) -> bool {
    match target {
        FormatRange::Cells(range) => range.contains(CellRef::new(coord.0, coord.1)),
        FormatRange::Columns { from, to } => coord.1 >= *from && coord.1 <= *to,
        FormatRange::Rows { from, to } => coord.0 >= *from && coord.0 <= *to,
    }
}

fn cell_number_format_model(sheet: &MSheet, coord: Coord) -> Option<String> {
    let mut out = None;
    for rule in &sheet.formats {
        if let Some(number_format) = &rule.format.number_format
            && format_target_contains_model(&rule.target, coord)
        {
            out = if number_format.is_empty() {
                None
            } else {
                Some(number_format.clone())
            };
        }
    }
    out
}

fn group_thousands(digits: &str) -> String {
    let mut out = String::new();
    let len = digits.len();
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn display_number_with_format(value: f64, format: Option<&str>) -> String {
    match format {
        None | Some("") => format!("{}", value as i64),
        Some("0") => format!("{value:.0}"),
        Some("0.00") => format!("{value:.2}"),
        Some("$#,##0") => {
            let rounded = value.round() as i64;
            if rounded < 0 {
                format!(
                    "-{}{}",
                    '$',
                    group_thousands(&rounded.unsigned_abs().to_string())
                )
            } else {
                format!("{}{}", '$', group_thousands(&rounded.to_string()))
            }
        }
        Some(_) => format!("{}", value as i64),
    }
}

fn expected_display(
    book: &BookModel,
    sheet_idx: usize,
    coord: Coord,
    cell: &MCell,
) -> (String, Option<String>) {
    let number_format = cell_number_format_model(&book.sheets[sheet_idx], coord);
    match cell {
        MCell::Text(t) => (t.clone(), None),
        MCell::Number(n) => (
            display_number_with_format(*n as f64, number_format.as_deref()),
            None,
        ),
        MCell::Formula(_) => {
            let mut stack = BTreeSet::new();
            match eval_cell(book, sheet_idx, coord, &mut stack) {
                Ok(Some(n)) => (
                    display_number_with_format(n as f64, number_format.as_deref()),
                    None,
                ),
                Ok(None) => (String::new(), None),
                Err(e) => (e.clone(), Some(e)),
            }
        }
    }
}

fn collect_text_tokens(
    books: &BTreeMap<String, BookModel>,
) -> BTreeMap<String, (String, String, Coord)> {
    let mut out = BTreeMap::new();
    for (path, book) in books {
        for sheet in &book.sheets {
            for (&coord, cell) in &sheet.cells {
                if let MCell::Text(text) = cell
                    && (text.starts_with(TOKEN_PREFIX_TEXT)
                        || text.starts_with(TOKEN_PREFIX_OUTSIDE))
                {
                    out.insert(text.clone(), (path.clone(), sheet.name.clone(), coord));
                }
            }
        }
    }
    out
}

fn directive_rest_model<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(name)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn parse_cell_ref_model(raw: &str) -> Result<CellRef, String> {
    let (row, col) = parse_a1(raw.trim()).ok_or_else(|| format!("invalid cell '{raw}'"))?;
    if row == 0 || row > MAX_ROWS || col == 0 || col > MAX_COLUMNS {
        return Err(format!("cell out of range '{raw}'"));
    }
    Ok(CellRef::new(row, col))
}

fn parse_format_target_model(raw: &str) -> Result<FormatRange, String> {
    if let Some((a, b)) = raw.split_once(':') {
        if a.is_empty() || b.is_empty() {
            return Err(format!("invalid format target '{raw}'"));
        }
        if a.chars().all(|c| c.is_ascii_digit()) && b.chars().all(|c| c.is_ascii_digit()) {
            let from: u32 = a.parse().map_err(|_| format!("invalid row '{a}'"))?;
            let to: u32 = b.parse().map_err(|_| format!("invalid row '{b}'"))?;
            if from == 0 || to == 0 || from > to || to > MAX_ROWS {
                return Err(format!("invalid row range '{raw}'"));
            }
            return Ok(FormatRange::Rows { from, to });
        }
        if a.chars().all(|c| c.is_ascii_alphabetic()) && b.chars().all(|c| c.is_ascii_alphabetic())
        {
            let from = parse_col_letters(a).ok_or_else(|| format!("invalid column '{a}'"))?;
            let to = parse_col_letters(b).ok_or_else(|| format!("invalid column '{b}'"))?;
            if from == 0 || to == 0 || from > to || to > MAX_COLUMNS {
                return Err(format!("invalid column range '{raw}'"));
            }
            return Ok(FormatRange::Columns { from, to });
        }
        let start = parse_cell_ref_model(a)?;
        let end = parse_cell_ref_model(b)?;
        let range = CellRange::new(start, end)?;
        Ok(FormatRange::Cells(range))
    } else {
        let cell = parse_cell_ref_model(raw)?;
        Ok(FormatRange::Cells(CellRange::single(cell)))
    }
}

fn parse_format_styles_model(raw: &str) -> Result<CellFormat, String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    let mut format = CellFormat::default();
    let mut any = false;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let mut value = String::new();
            let mut closed = false;
            while i < chars.len() {
                match chars[i] {
                    '"' => {
                        i += 1;
                        closed = true;
                        break;
                    }
                    '\\' => {
                        i += 1;
                        if i >= chars.len() {
                            return Err("unterminated escape in number format".to_owned());
                        }
                        match chars[i] {
                            '"' | '\\' => value.push(chars[i]),
                            other => {
                                return Err(format!("unknown escape '\\{other}' in number format"));
                            }
                        }
                    }
                    c => value.push(c),
                }
                i += 1;
            }
            if !closed {
                return Err("unterminated quoted number format".to_owned());
            }
            if i < chars.len() && !chars[i].is_whitespace() {
                return Err("expected whitespace after quoted number format".to_owned());
            }
            format.number_format = Some(value);
            any = true;
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            let token: String = chars[start..i].iter().collect();
            match token.as_str() {
                "bold" => format.bold = Some(true),
                "bold=off" => format.bold = Some(false),
                "italic" => format.italic = Some(true),
                "italic=off" => format.italic = Some(false),
                "underline" => format.underline = Some(true),
                "underline=off" => format.underline = Some(false),
                "strike" => format.strike = Some(true),
                "strike=off" => format.strike = Some(false),
                other => {
                    if let Some(value) = other.strip_prefix("align=") {
                        format.align = Some(
                            Alignment::parse(value)
                                .ok_or_else(|| format!("invalid alignment '{value}'"))?,
                        );
                    } else if let Some(value) = other.strip_prefix("text=") {
                        let choice = if value == "auto" {
                            ColorChoice::Auto
                        } else {
                            ColorChoice::Named(
                                NamedColor::parse(value)
                                    .ok_or_else(|| format!("invalid text color '{value}'"))?,
                            )
                        };
                        format.text = Some(choice);
                    } else if let Some(value) = other.strip_prefix("fill=") {
                        let choice = if value == "none" {
                            ColorChoice::Auto
                        } else {
                            ColorChoice::Named(
                                NamedColor::parse(value)
                                    .ok_or_else(|| format!("invalid fill color '{value}'"))?,
                            )
                        };
                        format.fill = Some(choice);
                    } else {
                        return Err(format!("unknown format option '{other}'"));
                    }
                }
            }
            any = true;
        }
    }
    if !any {
        return Err("@format needs at least one style".to_owned());
    }
    Ok(format)
}

fn parse_format_line_model(rest: &str) -> Result<FormatRule, String> {
    let rest = rest.trim();
    let split = rest
        .find(char::is_whitespace)
        .ok_or_else(|| "@format needs a target and at least one style".to_owned())?;
    let target_raw = &rest[..split];
    let styles_raw = rest[split..].trim();
    if styles_raw.is_empty() {
        return Err("@format needs at least one style".to_owned());
    }
    Ok(FormatRule {
        target: parse_format_target_model(target_raw)?,
        format: parse_format_styles_model(styles_raw)?,
    })
}

fn condfmt_tokens_model(raw: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = raw.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let mut value = String::new();
            let mut closed = false;
            while i < chars.len() {
                match chars[i] {
                    '"' => {
                        i += 1;
                        closed = true;
                        break;
                    }
                    '\\' => {
                        i += 1;
                        if i >= chars.len() {
                            return None;
                        }
                        match chars[i] {
                            '"' | '\\' => value.push(chars[i]),
                            'n' => value.push('\n'),
                            't' => value.push('\t'),
                            'r' => value.push('\r'),
                            _ => return None,
                        }
                    }
                    c => value.push(c),
                }
                i += 1;
            }
            if !closed || (i < chars.len() && !chars[i].is_whitespace()) {
                return None;
            }
            tokens.push(value);
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        }
    }
    Some(tokens)
}

fn parse_condfmt_number_model(raw: &str) -> Option<f64> {
    let value: f64 = raw.trim().parse().ok()?;
    value.is_finite().then_some(value)
}

fn parse_condfmt_line_model(rest: &str) -> Result<ConditionalFormatRule, String> {
    let tokens = condfmt_tokens_model(rest).ok_or_else(|| "bad @condfmt tokens".to_owned())?;
    if tokens.len() < 3 {
        return Err("bad @condfmt".to_owned());
    }
    let range = CellRange::parse_a1(&tokens[0])?;
    let op_name = tokens[1].to_ascii_lowercase();
    let op = match op_name.as_str() {
        "gt" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt gt".to_owned());
            }
            CondFormatOp::Gt(
                parse_condfmt_number_model(&tokens[2])
                    .ok_or_else(|| "bad @condfmt number".to_owned())?,
            )
        }
        "lt" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt lt".to_owned());
            }
            CondFormatOp::Lt(
                parse_condfmt_number_model(&tokens[2])
                    .ok_or_else(|| "bad @condfmt number".to_owned())?,
            )
        }
        "gte" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt gte".to_owned());
            }
            CondFormatOp::Gte(
                parse_condfmt_number_model(&tokens[2])
                    .ok_or_else(|| "bad @condfmt number".to_owned())?,
            )
        }
        "lte" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt lte".to_owned());
            }
            CondFormatOp::Lte(
                parse_condfmt_number_model(&tokens[2])
                    .ok_or_else(|| "bad @condfmt number".to_owned())?,
            )
        }
        "between" => {
            if tokens.len() != 5 {
                return Err("bad @condfmt between".to_owned());
            }
            let min = parse_condfmt_number_model(&tokens[2])
                .ok_or_else(|| "bad @condfmt number".to_owned())?;
            let max = parse_condfmt_number_model(&tokens[3])
                .ok_or_else(|| "bad @condfmt number".to_owned())?;
            if min > max {
                return Err("bad @condfmt between range".to_owned());
            }
            CondFormatOp::Between { min, max }
        }
        "eq" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt eq".to_owned());
            }
            CondFormatOp::Eq(tokens[2].clone())
        }
        "neq" | "not_eq" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt not_eq".to_owned());
            }
            CondFormatOp::NotEq(tokens[2].clone())
        }
        "contains" => {
            if tokens.len() != 4 {
                return Err("bad @condfmt contains".to_owned());
            }
            CondFormatOp::Contains(tokens[2].clone())
        }
        "not_empty" => {
            if tokens.len() != 3 {
                return Err("bad @condfmt not_empty".to_owned());
            }
            CondFormatOp::NotEmpty
        }
        _ => return Err(format!("bad @condfmt op '{op_name}'")),
    };
    let tone_token = tokens
        .last()
        .ok_or_else(|| "missing @condfmt tone".to_owned())?;
    let tone = CondFormatTone::parse(tone_token).ok_or_else(|| "bad @condfmt tone".to_owned())?;
    Ok(ConditionalFormatRule { range, op, tone })
}

fn take_token_model(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some((&rest[..end], rest[end..].trim_start()))
}

fn parse_chart_line_model(rest: &str) -> Result<SheetChart, String> {
    let (id, rest) = take_token_model(rest).ok_or_else(|| "missing chart id".to_owned())?;
    let (kind_raw, rest) = take_token_model(rest).ok_or_else(|| "missing chart kind".to_owned())?;
    let (range_raw, rest) =
        take_token_model(rest).ok_or_else(|| "missing chart range".to_owned())?;
    let kind = ChartKind::parse(kind_raw).ok_or_else(|| "bad chart kind".to_owned())?;
    let range = CellRange::parse_a1(range_raw)?;
    let raw_title = rest.trim();
    let title = if raw_title.is_empty() {
        String::new()
    } else if let Some(after) = raw_title.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after.chars();
        let mut closed = false;
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    if chars.as_str().chars().any(|tail| !tail.is_whitespace()) {
                        return Err("trailing chart title text".to_owned());
                    }
                    closed = true;
                    break;
                }
                '\\' => match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    _ => return Err("bad chart title escape".to_owned()),
                },
                other => out.push(other),
            }
        }
        if !closed {
            return Err("unterminated chart title".to_owned());
        }
        out
    } else {
        if raw_title.contains('"') {
            return Err("bad chart title".to_owned());
        }
        raw_title.to_owned()
    };
    let chart = SheetChart {
        id: id.to_owned(),
        kind,
        range,
        title,
    };
    chart.validate()?;
    Ok(chart)
}

/// Independent minimal parser for the subset of the .sheet format used by this model.
fn parse_book_text(raw: &str) -> Result<BookModel, String> {
    let mut lines = raw.split('\n');
    let header = lines.next().unwrap_or("");
    if header.trim_end_matches('\r') != "# rain-spreadsheet 1" {
        return Err(format!("unexpected header: {header:?}"));
    }
    let mut sheets: Vec<MSheet> = Vec::new();
    let mut current: Option<MSheet> = None;
    let mut run: Option<(u32, u32, u32)> = None; // next_row, start_col, pending_empty
    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with('#') {
            run = None;
            continue;
        }
        if let Some(rest) = directive_rest_model(line, "@sheet") {
            run = None;
            if let Some(sheet) = current.take() {
                sheets.push(sheet);
            }
            current = Some(MSheet::new(rest.trim()));
            continue;
        }
        if line.starts_with('@') {
            run = None;
            let sheet = current
                .as_mut()
                .ok_or_else(|| "directive outside sheet".to_owned())?;
            if let Some(rest) = directive_rest_model(line, "@columns") {
                if rest.is_empty() {
                    return Err("@columns needs entries".to_owned());
                }
                for token in rest.split_whitespace() {
                    let (col_raw, width_raw) = token
                        .split_once('=')
                        .ok_or_else(|| format!("bad @columns token '{token}'"))?;
                    let col = parse_col_letters(col_raw)
                        .filter(|col| *col > 0 && *col <= MAX_COLUMNS)
                        .ok_or_else(|| format!("bad @columns column '{col_raw}'"))?;
                    let width: u32 = width_raw
                        .parse()
                        .map_err(|_| format!("bad @columns width '{width_raw}'"))?;
                    sheet.column_widths.insert(col, width);
                }
            } else if let Some(rest) = directive_rest_model(line, "@format") {
                sheet.formats.push(parse_format_line_model(rest)?);
            } else if let Some(rest) = directive_rest_model(line, "@condfmt") {
                sheet
                    .conditional_formats
                    .push(parse_condfmt_line_model(rest)?);
            } else if let Some(rest) = directive_rest_model(line, "@chart") {
                sheet.charts.push(parse_chart_line_model(rest)?);
            } else if let Some(rest) = directive_rest_model(line, "@rows") {
                let tokens: Vec<&str> = rest.split_whitespace().collect();
                let row: u32 = tokens
                    .first()
                    .ok_or("missing @rows row")?
                    .parse()
                    .map_err(|_| "bad @rows row".to_owned())?;
                let col: u32 = match tokens.get(1) {
                    Some(tok) => parse_col_letters(tok).ok_or("bad @rows column")?,
                    None => 1,
                };
                run = Some((row, col, 0));
            }
            continue;
        }
        if line.is_empty() {
            if let Some((_, _, pending)) = run.as_mut() {
                *pending += 1;
            }
            continue;
        }
        let Some((next_row, start_col, pending)) = run.as_mut() else {
            return Err(format!("row line outside @rows run: {line:?}"));
        };
        let row = *next_row + *pending;
        *pending = 0;
        let sheet = current.as_mut().ok_or("row outside sheet")?;
        for (idx, field) in line.split('\t').enumerate() {
            if field.is_empty() {
                continue;
            }
            let col = *start_col + idx as u32;
            let value = parse_cell_field(field)?;
            sheet.cells.insert((row, col), value);
        }
        *next_row = row + 1;
    }
    if let Some(sheet) = current.take() {
        sheets.push(sheet);
    }
    if sheets.is_empty() {
        return Err("no sheets".to_owned());
    }
    Ok(BookModel { sheets })
}
fn unescape_field(raw: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(next) = chars.next() else {
            return Err("trailing backslash".to_owned());
        };
        match next {
            't' => out.push('\t'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            '\\' => out.push('\\'),
            other => return Err(format!("unknown escape \\{other}")),
        }
    }
    Ok(out)
}

fn parse_cell_field(raw: &str) -> Result<MCell, String> {
    if let Some(rest) = raw.strip_prefix('\'') {
        return Ok(MCell::Text(unescape_field(rest)?));
    }
    let decoded = unescape_field(raw)?;
    if decoded.starts_with('=') {
        return Ok(MCell::Formula(decoded));
    }
    if let Ok(n) = decoded.parse::<i64>() {
        return Ok(MCell::Number(n));
    }
    Ok(MCell::Text(decoded))
}

fn escape_field(raw: &str) -> String {
    let mut out = String::new();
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

fn format_condfmt_text_model(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn format_number_model(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

fn format_format_rule_model(rule: &FormatRule) -> String {
    let mut parts = vec![rule.target.to_string()];
    for (name, value) in [
        ("bold", rule.format.bold),
        ("italic", rule.format.italic),
        ("underline", rule.format.underline),
        ("strike", rule.format.strike),
    ] {
        match value {
            Some(true) => parts.push(name.to_owned()),
            Some(false) => parts.push(format!("{name}=off")),
            None => {}
        }
    }
    if let Some(align) = rule.format.align {
        parts.push(format!("align={}", align.as_str()));
    }
    if let Some(choice) = rule.format.text {
        match choice {
            ColorChoice::Auto => parts.push("text=auto".to_owned()),
            ColorChoice::Named(color) => parts.push(format!("text={}", color.as_str())),
        }
    }
    if let Some(choice) = rule.format.fill {
        match choice {
            ColorChoice::Auto => parts.push("fill=none".to_owned()),
            ColorChoice::Named(color) => parts.push(format!("fill={}", color.as_str())),
        }
    }
    if let Some(number_format) = &rule.format.number_format {
        let mut quoted = String::from("\"");
        for c in number_format.chars() {
            match c {
                '\\' => quoted.push_str("\\\\"),
                '"' => quoted.push_str("\\\""),
                c => quoted.push(c),
            }
        }
        quoted.push('"');
        parts.push(quoted);
    }
    parts.join(" ")
}

fn format_condfmt_rule_model(rule: &ConditionalFormatRule) -> String {
    let mut parts = vec![rule.range.to_string()];
    match &rule.op {
        CondFormatOp::Gt(value) => {
            parts.push("gt".to_owned());
            parts.push(format_number_model(*value));
        }
        CondFormatOp::Lt(value) => {
            parts.push("lt".to_owned());
            parts.push(format_number_model(*value));
        }
        CondFormatOp::Gte(value) => {
            parts.push("gte".to_owned());
            parts.push(format_number_model(*value));
        }
        CondFormatOp::Lte(value) => {
            parts.push("lte".to_owned());
            parts.push(format_number_model(*value));
        }
        CondFormatOp::Eq(value) => {
            parts.push("eq".to_owned());
            parts.push(format_condfmt_text_model(value));
        }
        CondFormatOp::NotEq(value) => {
            parts.push("not_eq".to_owned());
            parts.push(format_condfmt_text_model(value));
        }
        CondFormatOp::Between { min, max } => {
            parts.push("between".to_owned());
            parts.push(format_number_model(*min));
            parts.push(format_number_model(*max));
        }
        CondFormatOp::Contains(value) => {
            parts.push("contains".to_owned());
            parts.push(format_condfmt_text_model(value));
        }
        CondFormatOp::NotEmpty => {
            parts.push("not_empty".to_owned());
        }
    }
    parts.push(rule.tone.as_str().to_owned());
    parts.join(" ")
}

fn format_chart_model(chart: &SheetChart) -> String {
    let mut title = String::from("\"");
    for c in chart.title.chars() {
        match c {
            '\\' => title.push_str("\\\\"),
            '"' => title.push_str("\\\""),
            c => title.push(c),
        }
    }
    title.push('"');
    format!(
        "@chart {} {} {} {title}",
        chart.id,
        chart.kind.as_str(),
        chart.range
    )
}

/// Writes a simple valid .sheet file for outside edits (not Rain's canonical layout).
fn write_book_text(book: &BookModel) -> String {
    let mut out = String::from("# rain-spreadsheet 1\n");
    for sheet in &book.sheets {
        out.push('\n');
        out.push_str(&format!("@sheet {}\n", sheet.name));
        if !sheet.column_widths.is_empty() {
            let parts: Vec<String> = sheet
                .column_widths
                .iter()
                .map(|(col, width)| format!("{}={width}", col_letters(*col)))
                .collect();
            out.push_str(&format!("@columns {}\n", parts.join(" ")));
        }
        for rule in &sheet.formats {
            out.push_str(&format!("@format {}\n", format_format_rule_model(rule)));
        }
        for rule in &sheet.conditional_formats {
            out.push_str(&format!("@condfmt {}\n", format_condfmt_rule_model(rule)));
        }
        for chart in &sheet.charts {
            out.push_str(&format!("{}\n", format_chart_model(chart)));
        }
        if sheet.cells.is_empty() {
            continue;
        }
        let max_row = sheet.cells.keys().map(|c| c.0).max().unwrap_or(1);
        let mut max_col = 1u32;
        out.push_str("@rows 1\n");
        for row in 1..=max_row {
            let row_max = sheet
                .cells
                .keys()
                .filter(|c| c.0 == row)
                .map(|c| c.1)
                .max()
                .unwrap_or(0);
            if row_max == 0 {
                out.push('\n');
                continue;
            }
            max_col = max_col.max(row_max);
            let mut fields = Vec::new();
            for col in 1..=row_max {
                match sheet.cells.get(&(row, col)) {
                    None => fields.push(String::new()),
                    Some(MCell::Text(text)) => {
                        let needs_quote = text.starts_with('\'')
                            || text.starts_with('@')
                            || text.starts_with('#');
                        let body = escape_field(text);
                        if needs_quote {
                            fields.push(format!("'{body}"));
                        } else {
                            fields.push(body);
                        }
                    }
                    Some(MCell::Number(n)) => fields.push(n.to_string()),
                    Some(MCell::Formula(f)) => fields.push(escape_field(f)),
                }
            }
            out.push_str(&fields.join("\t"));
            out.push('\n');
        }
        let _ = max_col;
    }
    out
}
type CellKey = (String, u32, u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BaseChoice {
    Current,
    Earlier { back: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OptBaseChoice {
    None,
    Current,
    Earlier { back: u8 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncAction {
    Edit {
        client: u8,
        slot: u8,
        base: BaseChoice,
        ops: Vec<SpecOp>,
    },
    InvalidAtomic {
        client: u8,
        slot: u8,
        base: BaseChoice,
    },
    Create {
        client: u8,
        slot: u8,
    },
    RenameFile {
        client: u8,
        from: u8,
        to: u8,
        base: OptBaseChoice,
    },
    DeleteFile {
        client: u8,
        slot: u8,
    },
    OutsideEdit {
        slot: u8,
        rename_mode: bool,
    },
    Restart,
    Reverse {
        client: u8,
        batch_id: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ActualOutcome {
    EditOk { rev: u64 },
    CreateOk { rev: u64 },
    RenameOk { rev: u64 },
    DeleteOk,
    Conflict { current_rev: u64 },
    NotFound,
    AlreadyExists,
    BadRequest,
    ResultChangeRefused,
    Lost { detail: String },
    Skipped,
    OutsideDone,
    Restarted,
    Error { detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReply {
    outcome: ActualOutcome,
    sent_base_rev: Option<u64>,
    token: Option<String>,
}

#[derive(Clone, Debug)]
struct StoredBatch {
    id: u64,
    path: String,
    batch: EditBatch,
    batch_base_rev: u64,
    undo_plan: Vec<Step>,
    touched_cells: BTreeSet<CellKey>,
    before_book: BookModel,
    before_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
enum PreparedKind {
    Edit {
        client: usize,
        path: String,
        base_rev: u64,
        ops: Vec<SpecOp>,
        token: String,
    },
    Reverse {
        client: usize,
        path: String,
        batch_id: u64,
        batch: EditBatch,
        base_rev: u64,
        undo_plan: Vec<Step>,
        touched_cells: BTreeSet<CellKey>,
        source_before_book: BookModel,
        source_before_bytes: Option<Vec<u8>>,
    },
    Create {
        client: usize,
        path: String,
        sheet_name: String,
    },
    Rename {
        client: usize,
        path: String,
        to: String,
        base_rev: Option<u64>,
    },
    Delete {
        client: usize,
        path: String,
    },
    Outside {
        path: String,
        rename_mode: bool,
        book: BookModel,
        bytes: Vec<u8>,
        token: String,
    },
    Restart,
    Skipped,
}

#[derive(Clone, Debug)]
struct PreparedAction {
    action: SyncAction,
    kind: PreparedKind,
    sole_path: bool,
    target_path: Option<String>,
}

struct ExecResult {
    outcome: ActualOutcome,
    reverse: Option<EditBatch>,
    restarted: Option<RestartedServer>,
}

struct RestartedServer {
    server: ServerHandle,
    clients: Vec<RainClient>,
    subs: Vec<EventSubscription>,
    raw_events: tokio::sync::broadcast::Receiver<VaultEvent>,
}

#[derive(Clone, Debug)]
struct TraceMutation {
    action_index: usize,
    path_before: Option<String>,
    path_after: String,
    kind: TraceKind,
    before_book: Option<BookModel>,
    reply_undo_plan: Vec<Step>,
    reply_touched_cells: BTreeSet<CellKey>,
    history_touched_cells: BTreeSet<CellKey>,
    structural: bool,
    style_only: bool,
    outside_was_create: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TraceKind {
    Create,
    Edit,
    Rename,
    Delete,
    Outside,
    Restart,
}

#[derive(Clone, Debug)]
struct PreparedRound {
    prepared: Vec<PreparedAction>,
    outcomes: Vec<ActualOutcome>,
    reverses: Vec<Option<EditBatch>>,
    start_model: ModelState,
    pre_disk_bytes: BTreeMap<String, Option<Vec<u8>>>,
    had_restart: bool,
    had_outside: bool,
    undo_errors: Vec<String>,
    refused_errors: Vec<String>,
    reply_errors: Vec<String>,
    reconcile_errors: Vec<String>,
    force_restart_baseline: bool,
    before_bytes: Vec<Option<Vec<u8>>>,
}

#[derive(Clone, Debug)]
struct SimState {
    books: BTreeMap<String, BookModel>,
    histories: BTreeMap<String, VecDeque<(u64, TouchedModel)>>,
    revs: BTreeMap<String, u64>,
    trash: Vec<BookModel>,
    trace: Vec<TraceMutation>,
    restarted: bool,
    next_synth: u64,
}

impl SimState {
    fn from_model(model: &ModelState) -> Self {
        let mut histories = BTreeMap::new();
        let mut revs = BTreeMap::new();
        for (path, rev_model) in &model.revs {
            histories.insert(path.clone(), rev_model.history.clone());
            revs.insert(path.clone(), rev_model.rev);
        }
        Self {
            books: model.books.clone(),
            histories,
            revs,
            trash: model.trash.clone(),
            trace: Vec::new(),
            restarted: false,
            next_synth: 900_000_000_000_000_000,
        }
    }

    fn synth_rev(&mut self) -> u64 {
        self.next_synth += 1;
        self.next_synth
    }
}

enum SimRegion {
    Rows { sheet: String, at: u32, count: u32 },
    Columns { sheet: String, at: u32, count: u32 },
    Rect { sheet: String, range: CellRange },
    Sheet { sheet: String },
}

impl SimRegion {
    fn matches(&self, sheet: &str, row: u32, column: u32) -> bool {
        match self {
            Self::Rows {
                sheet: target,
                at,
                count,
            } => sheet == target && row >= *at && row < *at + *count,
            Self::Columns {
                sheet: target,
                at,
                count,
            } => sheet == target && column >= *at && column < *at + *count,
            Self::Rect {
                sheet: target,
                range,
            } => sheet == target && range.contains(CellRef::new(row, column)),
            Self::Sheet { sheet: target } => sheet == target,
        }
    }
}

fn spec_conflict_regions(ops: &[SpecOp]) -> Vec<SimRegion> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            SpecOp::DeleteRows { sheet, at, count } => out.push(SimRegion::Rows {
                sheet: sheet.clone(),
                at: *at,
                count: *count,
            }),
            SpecOp::DeleteCols { sheet, at, count } => out.push(SimRegion::Columns {
                sheet: sheet.clone(),
                at: *at,
                count: *count,
            }),
            SpecOp::DeleteSheet { sheet } => out.push(SimRegion::Sheet {
                sheet: sheet.clone(),
            }),
            SpecOp::Sort { sheet, range, .. } => out.push(SimRegion::Rect {
                sheet: sheet.clone(),
                range: *range,
            }),
            _ => {}
        }
    }
    out
}

fn history_conflicts(
    history: &VecDeque<(u64, TouchedModel)>,
    base_rev: u64,
    touched: &BTreeSet<CellKey>,
    regions: &[SimRegion],
) -> bool {
    let Some(index) = history.iter().position(|(rev, _)| *rev == base_rev) else {
        return true;
    };
    for (_, touched_entry) in history.iter().skip(index + 1) {
        match touched_entry {
            TouchedModel::All | TouchedModel::Structure => return true,
            TouchedModel::Formatting => continue,
            TouchedModel::Cells { cells } => {
                if cells.iter().any(|cell| {
                    touched.contains(cell)
                        || regions
                            .iter()
                            .any(|region| region.matches(&cell.0, cell.1, cell.2))
                }) {
                    return true;
                }
            }
        }
    }
    false
}

fn later_touched_cells(
    history: &VecDeque<(u64, TouchedModel)>,
    base_rev: u64,
) -> BTreeSet<CellKey> {
    let mut out = BTreeSet::new();
    let Some(index) = history.iter().position(|(rev, _)| *rev == base_rev) else {
        return out;
    };
    for (_, entry) in history.iter().skip(index + 1) {
        if let TouchedModel::Cells { cells } = entry {
            for cell in cells {
                out.insert(cell.clone());
            }
        }
    }
    out
}

fn reverse_semantic_conflict(plan: &[Step], later_cells: &BTreeSet<CellKey>) -> bool {
    for step in plan {
        match step {
            Step::DeleteRows {
                sheet, at, count, ..
            } => {
                if later_cells
                    .iter()
                    .any(|(s, r, _)| s == sheet && *r >= *at && *r < *at + *count)
                {
                    return true;
                }
            }
            Step::InsertRows {
                sheet,
                at,
                count,
                restore,
                restore_formulas,
                ..
            } => {
                if later_cells
                    .iter()
                    .any(|(s, r, _)| s == sheet && *r >= *at && *r < *at + *count)
                {
                    return true;
                }
                if restore.as_ref().is_some_and(|cells| {
                    cells
                        .keys()
                        .any(|(r, c)| later_cells.contains(&(sheet.clone(), *r, *c)))
                }) || restore_formulas
                    .keys()
                    .any(|(r, c)| later_cells.contains(&(sheet.clone(), *r, *c)))
                {
                    return true;
                }
            }
            Step::DeleteCols {
                sheet, at, count, ..
            } => {
                if later_cells
                    .iter()
                    .any(|(s, _, c)| s == sheet && *c >= *at && *c < *at + *count)
                {
                    return true;
                }
            }
            Step::InsertCols {
                sheet,
                at,
                count,
                restore,
                restore_formulas,
                ..
            } => {
                if later_cells
                    .iter()
                    .any(|(s, _, c)| s == sheet && *c >= *at && *c < *at + *count)
                {
                    return true;
                }
                if restore.as_ref().is_some_and(|cells| {
                    cells
                        .keys()
                        .any(|(r, c)| later_cells.contains(&(sheet.clone(), *r, *c)))
                }) || restore_formulas
                    .keys()
                    .any(|(r, c)| later_cells.contains(&(sheet.clone(), *r, *c)))
                {
                    return true;
                }
            }
            Step::DeleteSheet { sheet } if later_cells.iter().any(|(s, _, _)| s == sheet) => {
                return true;
            }
            Step::Sort { sheet, range, .. }
                if later_cells
                    .iter()
                    .any(|(s, r, c)| s == sheet && range.contains(CellRef::new(*r, *c))) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PredStatus {
    EditOk,
    CreateOk,
    RenameOk,
    DeleteOk,
    Conflict,
    NotFound,
    AlreadyExists,
    BadRequest,
    Lost,
    Skipped,
    OutsideDone,
    Restarted,
}

impl PredStatus {
    fn label(&self) -> String {
        format!("{self:?}")
    }
}

fn actual_matches(pred: &PredStatus, actual: &ActualOutcome) -> bool {
    matches!(
        (pred, actual),
        (PredStatus::EditOk, ActualOutcome::EditOk { .. })
            | (PredStatus::CreateOk, ActualOutcome::CreateOk { .. })
            | (PredStatus::RenameOk, ActualOutcome::RenameOk { .. })
            | (PredStatus::DeleteOk, ActualOutcome::DeleteOk)
            | (PredStatus::Conflict, ActualOutcome::Conflict { .. })
            | (PredStatus::NotFound, ActualOutcome::NotFound)
            | (PredStatus::AlreadyExists, ActualOutcome::AlreadyExists)
            | (PredStatus::BadRequest, ActualOutcome::BadRequest)
            | (PredStatus::Lost, ActualOutcome::Lost { .. })
            | (PredStatus::Skipped, ActualOutcome::Skipped)
            | (PredStatus::OutsideDone, ActualOutcome::OutsideDone)
            | (PredStatus::Restarted, ActualOutcome::Restarted)
    )
}

fn spec_op_structural(op: &SpecOp) -> bool {
    matches!(
        op,
        SpecOp::InsertRows { .. }
            | SpecOp::DeleteRows { .. }
            | SpecOp::InsertCols { .. }
            | SpecOp::DeleteCols { .. }
            | SpecOp::AddSheet { .. }
            | SpecOp::RenameSheet { .. }
            | SpecOp::MoveSheet { .. }
            | SpecOp::DeleteSheet { .. }
    )
}

fn spec_op_style_only(op: &SpecOp) -> bool {
    matches!(
        op,
        SpecOp::Format { .. }
            | SpecOp::SetColumnWidths { .. }
            | SpecOp::SetConditionalFormats { .. }
            | SpecOp::SetCharts { .. }
    )
}

fn sheet_range_cell_keys(book: &BookModel, sheet: &str, range: CellRange) -> Vec<CellKey> {
    let Some(idx) = book.sheet_idx(sheet) else {
        return Vec::new();
    };
    book.sheets[idx]
        .cells
        .keys()
        .filter(|(row, col)| range.contains(CellRef::new(*row, *col)))
        .map(|&(row, col)| (sheet.to_owned(), row, col))
        .collect()
}

fn ops_touched(ops: &[SpecOp]) -> BTreeSet<CellKey> {
    let mut touched = BTreeSet::new();
    for op in ops {
        match op {
            SpecOp::SetCells { sheet, cells } => {
                for cell in cells {
                    touched.insert((sheet.clone(), cell.row, cell.col));
                }
            }
            SpecOp::ClearCells { sheet, cells } => {
                for &(row, col) in cells {
                    touched.insert((sheet.clone(), row, col));
                }
            }
            _ => {}
        }
    }
    touched
}

fn simulate_action(
    sim: &mut SimState,
    action_index: usize,
    prepared: &PreparedAction,
) -> (PredStatus, Option<TraceMutation>) {
    if sim.restarted
        && !matches!(
            prepared.kind,
            PreparedKind::Outside { .. } | PreparedKind::Restart
        )
    {
        return (PredStatus::Lost, None);
    }
    match &prepared.kind {
        PreparedKind::Skipped => (PredStatus::Skipped, None),
        PreparedKind::Restart => {
            sim.restarted = true;
            let trace = TraceMutation {
                action_index,
                path_before: None,
                path_after: String::new(),
                kind: TraceKind::Restart,
                before_book: None,
                reply_undo_plan: Vec::new(),
                reply_touched_cells: BTreeSet::new(),
                history_touched_cells: BTreeSet::new(),
                structural: false,
                style_only: false,
                outside_was_create: false,
            };
            sim.trace.push(trace.clone());
            (PredStatus::Restarted, Some(trace))
        }
        PreparedKind::Edit {
            path,
            base_rev,
            ops,
            token,
            ..
        } => {
            let Some(before) = sim.books.get(path).cloned() else {
                return (PredStatus::NotFound, None);
            };
            let touched = ops_touched(ops);
            let regions = spec_conflict_regions(ops);
            let conflict = sim
                .histories
                .get(path)
                .is_none_or(|history| history_conflicts(history, *base_rev, &touched, &regions));
            if conflict {
                return (PredStatus::Conflict, None);
            }
            let mut working = before.clone();
            let mut inverse_steps = Vec::new();
            let mut structural = false;
            let style_only = ops.iter().all(spec_op_style_only);
            let mut history_cells: BTreeSet<CellKey> = touched.iter().cloned().collect();
            for op in ops {
                let sort_span = match op {
                    SpecOp::Sort { sheet, range, .. } => {
                        let before_keys = sheet_range_cell_keys(&working, sheet, *range);
                        Some((sheet.clone(), *range, before_keys))
                    }
                    _ => None,
                };
                match apply_spec_op(&mut working, op, token) {
                    Ok((inverse, _)) => {
                        structural |= spec_op_structural(op);
                        if let Some((sheet, range, before_keys)) = sort_span {
                            history_cells.extend(before_keys);
                            history_cells.extend(sheet_range_cell_keys(&working, &sheet, range));
                        }
                        inverse_steps.extend(inverse);
                    }
                    Err(_) => return (PredStatus::BadRequest, None),
                }
            }
            let reply_undo_plan: Vec<Step> = inverse_steps.into_iter().rev().collect();
            let rev = sim.synth_rev();
            let history_touched = if structural || style_only {
                BTreeSet::new()
            } else {
                history_cells.clone()
            };
            sim.books.insert(path.clone(), working.clone());
            sim.histories.entry(path.clone()).or_default().push_back((
                rev,
                if structural {
                    TouchedModel::Structure
                } else if style_only {
                    TouchedModel::Formatting
                } else {
                    TouchedModel::Cells {
                        cells: history_cells.into_iter().collect(),
                    }
                },
            ));
            sim.revs.insert(path.clone(), rev);
            let trace = TraceMutation {
                action_index,
                path_before: Some(path.clone()),
                path_after: path.clone(),
                kind: TraceKind::Edit,
                before_book: Some(before),
                reply_undo_plan,
                reply_touched_cells: touched,
                history_touched_cells: history_touched,
                structural,
                style_only,
                outside_was_create: false,
            };
            sim.trace.push(trace.clone());
            (PredStatus::EditOk, Some(trace))
        }
        PreparedKind::Reverse {
            path,
            batch_id,
            base_rev,
            undo_plan,
            touched_cells,
            ..
        } => {
            let Some(before) = sim.books.get(path).cloned() else {
                return (PredStatus::NotFound, None);
            };
            let history = sim.histories.get(path).cloned().unwrap_or_default();
            if history_conflicts(&history, *base_rev, touched_cells, &[]) {
                return (PredStatus::Conflict, None);
            }
            let later = later_touched_cells(&history, *base_rev);
            if reverse_semantic_conflict(undo_plan, &later) {
                return (PredStatus::Conflict, None);
            }
            let mut working = before.clone();
            let mut inverse_steps = Vec::new();
            let mut structural = false;
            let mut style_only = true;
            let mut applied_touched = BTreeSet::new();
            for step in undo_plan {
                style_only &= step.is_style_only();
                structural |= step.is_structural();
                let sort_span = match step {
                    Step::Sort { sheet, range, .. } => {
                        let before_keys = sheet_range_cell_keys(&working, sheet, *range);
                        Some((sheet.clone(), *range, before_keys))
                    }
                    _ => None,
                };
                for cell in step.touched_cells() {
                    applied_touched.insert(cell);
                }
                match step.apply(&mut working) {
                    Ok(inverse) => {
                        if let Some((sheet, range, before_keys)) = sort_span {
                            applied_touched.extend(before_keys);
                            applied_touched.extend(sheet_range_cell_keys(&working, &sheet, range));
                        }
                        inverse_steps.push(inverse);
                    }
                    Err(_) => return (PredStatus::BadRequest, None),
                }
            }
            let new_plan: Vec<Step> = inverse_steps.into_iter().rev().collect();
            let mut reply_touched = BTreeSet::new();
            for step in &new_plan {
                for cell in step.touched_cells() {
                    reply_touched.insert(cell);
                }
            }
            let rev = sim.synth_rev();
            let history_touched = if structural || style_only {
                BTreeSet::new()
            } else {
                applied_touched.clone()
            };
            sim.books.insert(path.clone(), working.clone());
            sim.histories.entry(path.clone()).or_default().push_back((
                rev,
                if structural {
                    TouchedModel::Structure
                } else if style_only {
                    TouchedModel::Formatting
                } else {
                    TouchedModel::Cells {
                        cells: applied_touched.into_iter().collect(),
                    }
                },
            ));
            sim.revs.insert(path.clone(), rev);
            let trace = TraceMutation {
                action_index,
                path_before: Some(path.clone()),
                path_after: path.clone(),
                kind: TraceKind::Edit,
                before_book: Some(before),
                reply_undo_plan: new_plan,
                reply_touched_cells: reply_touched,
                history_touched_cells: history_touched,
                structural,
                style_only,
                outside_was_create: false,
            };
            let _ = batch_id;
            sim.trace.push(trace.clone());
            (PredStatus::EditOk, Some(trace))
        }
        PreparedKind::Create {
            path, sheet_name, ..
        } => {
            if sim.books.contains_key(path) {
                return (PredStatus::AlreadyExists, None);
            }
            let book = BookModel::new(sheet_name);
            let rev = sim.synth_rev();
            sim.books.insert(path.clone(), book.clone());
            sim.histories
                .insert(path.clone(), VecDeque::from([(rev, TouchedModel::All)]));
            sim.revs.insert(path.clone(), rev);
            let trace = TraceMutation {
                action_index,
                path_before: None,
                path_after: path.clone(),
                kind: TraceKind::Create,
                before_book: None,
                reply_undo_plan: Vec::new(),
                reply_touched_cells: BTreeSet::new(),
                history_touched_cells: BTreeSet::new(),
                structural: false,
                style_only: false,
                outside_was_create: true,
            };
            sim.trace.push(trace.clone());
            (PredStatus::CreateOk, Some(trace))
        }
        PreparedKind::Rename {
            path, to, base_rev, ..
        } => {
            if !sim.books.contains_key(path) {
                return (PredStatus::NotFound, None);
            }
            if path == to {
                return (PredStatus::Skipped, None);
            }
            if sim.books.contains_key(to) {
                return (PredStatus::AlreadyExists, None);
            }
            let current = sim.revs.get(path).copied().unwrap_or(0);
            if let Some(expected) = base_rev
                && *expected != current
            {
                return (PredStatus::Conflict, None);
            }
            let book = sim.books.remove(path).unwrap();
            sim.books.insert(to.clone(), book);
            if let Some(history) = sim.histories.remove(path) {
                sim.histories.insert(to.clone(), history);
            }
            if let Some(rev) = sim.revs.remove(path) {
                sim.revs.insert(to.clone(), rev);
            }
            let trace = TraceMutation {
                action_index,
                path_before: Some(path.clone()),
                path_after: to.clone(),
                kind: TraceKind::Rename,
                before_book: None,
                reply_undo_plan: Vec::new(),
                reply_touched_cells: BTreeSet::new(),
                history_touched_cells: BTreeSet::new(),
                structural: false,
                style_only: false,
                outside_was_create: false,
            };
            sim.trace.push(trace.clone());
            (PredStatus::RenameOk, Some(trace))
        }
        PreparedKind::Delete { path, .. } => {
            let Some(book) = sim.books.remove(path) else {
                return (PredStatus::NotFound, None);
            };
            sim.histories.remove(path);
            sim.revs.remove(path);
            sim.trash.push(book.clone());
            let trace = TraceMutation {
                action_index,
                path_before: Some(path.clone()),
                path_after: String::new(),
                kind: TraceKind::Delete,
                before_book: None,
                reply_undo_plan: Vec::new(),
                reply_touched_cells: BTreeSet::new(),
                history_touched_cells: BTreeSet::new(),
                structural: false,
                style_only: false,
                outside_was_create: false,
            };
            sim.trace.push(trace.clone());
            (PredStatus::DeleteOk, Some(trace))
        }
        PreparedKind::Outside { path, book, .. } => {
            let existed = sim.books.contains_key(path);
            sim.books.insert(path.clone(), book.clone());
            let rev = sim.synth_rev();
            if existed {
                if let Some(history) = sim.histories.get_mut(path) {
                    history.push_back((rev, TouchedModel::All));
                    while history.len() > 64 {
                        history.pop_front();
                    }
                } else {
                    sim.histories
                        .insert(path.clone(), VecDeque::from([(rev, TouchedModel::All)]));
                }
            } else {
                sim.histories
                    .insert(path.clone(), VecDeque::from([(rev, TouchedModel::All)]));
            }
            sim.revs.insert(path.clone(), rev);
            let trace = TraceMutation {
                action_index,
                path_before: existed.then(|| path.clone()),
                path_after: path.clone(),
                kind: TraceKind::Outside,
                before_book: None,
                reply_undo_plan: Vec::new(),
                reply_touched_cells: BTreeSet::new(),
                history_touched_cells: BTreeSet::new(),
                structural: false,
                style_only: false,
                outside_was_create: !existed,
            };
            sim.trace.push(trace.clone());
            (PredStatus::OutsideDone, Some(trace))
        }
    }
}

fn is_canonical_sheet_bytes(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    rain_core::Spreadsheet::parse(text)
        .map(|parsed| parsed.to_text().as_bytes() == bytes)
        .unwrap_or(false)
}

fn make_config(root: &Path, bug: Option<&str>) -> ServerConfig {
    let mut cfg = ServerConfig::new(root.to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.enable_watcher = true;
    cfg.enable_calendar = false;
    cfg.seed_if_empty = false;
    cfg.fault_injection = fault_for_bug(bug);
    cfg
}

fn fault_for_bug(bug: Option<&str>) -> FaultInjection {
    let mut fault = FaultInjection::default();
    match bug {
        Some("skip-spreadsheet-conflict") => fault.skip_spreadsheet_conflict = true,
        Some("skip-spreadsheet-outside-resync") => fault.skip_spreadsheet_outside_resync = true,
        Some("drop-spreadsheet-condfmt-on-structure") => {
            fault.drop_spreadsheet_condfmt_on_structure = true;
        }
        _ => {}
    }
    fault
}

fn map_edit_error(err: ClientError) -> ActualOutcome {
    match err {
        ClientError::SpreadsheetConflict { current_rev, .. } => ActualOutcome::Conflict {
            current_rev: current_rev.value(),
        },
        ClientError::NotFound(_) => ActualOutcome::NotFound,
        ClientError::BadRequest(_) => ActualOutcome::BadRequest,
        ClientError::ResultChangeRefused { .. } => ActualOutcome::ResultChangeRefused,
        ClientError::Server { status: 409, .. } => ActualOutcome::Conflict { current_rev: 0 },
        ClientError::Http(_) | ClientError::Json(_) => ActualOutcome::Lost {
            detail: err.to_string(),
        },
        other => ActualOutcome::Error {
            detail: other.to_string(),
        },
    }
}

fn map_create_error(err: ClientError) -> ActualOutcome {
    match err {
        ClientError::Server { status: 409, .. } => ActualOutcome::AlreadyExists,
        ClientError::NotFound(_) => ActualOutcome::NotFound,
        ClientError::BadRequest(_) => ActualOutcome::BadRequest,
        ClientError::Http(_) | ClientError::Json(_) => ActualOutcome::Lost {
            detail: err.to_string(),
        },
        other => ActualOutcome::Error {
            detail: other.to_string(),
        },
    }
}

fn map_rename_error(err: ClientError) -> ActualOutcome {
    match err {
        ClientError::SpreadsheetConflict { current_rev, .. } => ActualOutcome::Conflict {
            current_rev: current_rev.value(),
        },
        ClientError::NotFound(_) => ActualOutcome::NotFound,
        ClientError::Server { status: 409, .. } => ActualOutcome::AlreadyExists,
        ClientError::BadRequest(_) => ActualOutcome::BadRequest,
        ClientError::Http(_) | ClientError::Json(_) => ActualOutcome::Lost {
            detail: err.to_string(),
        },
        other => ActualOutcome::Error {
            detail: other.to_string(),
        },
    }
}

fn map_delete_error(err: ClientError) -> ActualOutcome {
    match err {
        ClientError::NotFound(_) => ActualOutcome::NotFound,
        ClientError::Http(_) | ClientError::Json(_) => ActualOutcome::Lost {
            detail: err.to_string(),
        },
        other => ActualOutcome::Error {
            detail: other.to_string(),
        },
    }
}

fn build_edit_batch(kind: &PreparedKind) -> Option<EditBatch> {
    match kind {
        PreparedKind::Edit {
            base_rev,
            ops,
            token,
            ..
        } => Some(EditBatch {
            base_rev: SpreadsheetRevision::new(*base_rev),
            ops: ops.iter().map(|op| spec_op_to_editop(op, token)).collect(),
            allow_changed_results: false,
            origin: None,
        }),
        PreparedKind::Reverse { batch, .. } => Some(batch.clone()),
        _ => None,
    }
}

async fn run_prepared_action(
    index: usize,
    prepared: PreparedAction,
    clients: Vec<RainClient>,
    root: PathBuf,
    server_slot: Arc<Mutex<Option<ServerHandle>>>,
    bug: Option<String>,
) -> (usize, ExecResult) {
    let result = match prepared.kind.clone() {
        PreparedKind::Skipped => ExecResult {
            outcome: ActualOutcome::Skipped,
            reverse: None,
            restarted: None,
        },
        PreparedKind::Restart => {
            let old = server_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let Some(old) = old else {
                return (
                    index,
                    ExecResult {
                        outcome: ActualOutcome::Skipped,
                        reverse: None,
                        restarted: None,
                    },
                );
            };
            old.shutdown().await;
            let cfg = make_config(&root, bug.as_deref());
            let new_server = match RainServer::start(cfg).await {
                Ok(server) => server,
                Err(e) => {
                    return (
                        index,
                        ExecResult {
                            outcome: ActualOutcome::Error {
                                detail: format!("restart start failed: {e}"),
                            },
                            reverse: None,
                            restarted: None,
                        },
                    );
                }
            };
            let token = new_server.local_token().to_owned();
            let base = new_server.base_url().to_owned();
            let mut new_clients = Vec::new();
            let mut subs = Vec::new();
            for _ in 0..CLIENT_COUNT {
                let client = RainClient::new(&base, &token);
                let mut sub = match client.subscribe_events() {
                    Ok(sub) => sub,
                    Err(e) => {
                        return (
                            index,
                            ExecResult {
                                outcome: ActualOutcome::Error {
                                    detail: format!("restart subscribe failed: {e}"),
                                },
                                reverse: None,
                                restarted: None,
                            },
                        );
                    }
                };
                if !sub.wait_connected(Duration::from_secs(3)).await {
                    return (
                        index,
                        ExecResult {
                            outcome: ActualOutcome::Error {
                                detail: "restart subscription did not connect".to_owned(),
                            },
                            reverse: None,
                            restarted: None,
                        },
                    );
                }
                subs.push(sub);
                new_clients.push(client);
            }
            let raw_events = new_server.subscribe_events();
            ExecResult {
                outcome: ActualOutcome::Restarted,
                reverse: None,
                restarted: Some(RestartedServer {
                    server: new_server,
                    clients: new_clients,
                    subs,
                    raw_events,
                }),
            }
        }
        PreparedKind::Edit {
            client,
            path,
            base_rev: _,
            ops: _,
            token: _,
        } => {
            let batch = build_edit_batch(&prepared.kind).expect("edit batch");
            let Ok(path_obj) = SpreadsheetPath::new(&path) else {
                return (
                    index,
                    ExecResult {
                        outcome: ActualOutcome::BadRequest,
                        reverse: None,
                        restarted: None,
                    },
                );
            };
            let client = clients[client % clients.len()].clone();
            match client.edit_spreadsheet(&path_obj, &batch).await {
                Ok(resp) => ExecResult {
                    outcome: ActualOutcome::EditOk {
                        rev: resp.rev.value(),
                    },
                    reverse: Some(resp.reverse),
                    restarted: None,
                },
                Err(e) => ExecResult {
                    outcome: map_edit_error(e),
                    reverse: None,
                    restarted: None,
                },
            }
        }
        PreparedKind::Reverse {
            client,
            path,
            batch_id: _,
            batch,
            ..
        } => {
            let Ok(path_obj) = SpreadsheetPath::new(&path) else {
                return (
                    index,
                    ExecResult {
                        outcome: ActualOutcome::BadRequest,
                        reverse: None,
                        restarted: None,
                    },
                );
            };
            let client = clients[client % clients.len()].clone();
            match client.edit_spreadsheet(&path_obj, &batch).await {
                Ok(resp) => ExecResult {
                    outcome: ActualOutcome::EditOk {
                        rev: resp.rev.value(),
                    },
                    reverse: Some(resp.reverse),
                    restarted: None,
                },
                Err(e) => ExecResult {
                    outcome: map_edit_error(e),
                    reverse: None,
                    restarted: None,
                },
            }
        }
        PreparedKind::Create {
            client,
            path,
            sheet_name,
        } => {
            let Ok(path_obj) = SpreadsheetPath::new(&path) else {
                return (
                    index,
                    ExecResult {
                        outcome: ActualOutcome::BadRequest,
                        reverse: None,
                        restarted: None,
                    },
                );
            };
            let client = clients[client % clients.len()].clone();
            match client
                .create_spreadsheet(&path_obj, Some(sheet_name.as_str()))
                .await
            {
                Ok(resp) => ExecResult {
                    outcome: ActualOutcome::CreateOk {
                        rev: resp.rev.value(),
                    },
                    reverse: None,
                    restarted: None,
                },
                Err(e) => ExecResult {
                    outcome: map_create_error(e),
                    reverse: None,
                    restarted: None,
                },
            }
        }
        PreparedKind::Rename {
            client,
            path,
            to,
            base_rev,
        } => {
            let (Ok(from_obj), Ok(to_obj)) =
                (SpreadsheetPath::new(&path), SpreadsheetPath::new(&to))
            else {
                return (
                    index,
                    ExecResult {
                        outcome: ActualOutcome::BadRequest,
                        reverse: None,
                        restarted: None,
                    },
                );
            };
            let client = clients[client % clients.len()].clone();
            match client
                .rename_spreadsheet(&from_obj, &to_obj, base_rev.map(SpreadsheetRevision::new))
                .await
            {
                Ok(summary) => ExecResult {
                    outcome: ActualOutcome::RenameOk {
                        rev: summary.rev.value(),
                    },
                    reverse: None,
                    restarted: None,
                },
                Err(e) => ExecResult {
                    outcome: map_rename_error(e),
                    reverse: None,
                    restarted: None,
                },
            }
        }
        PreparedKind::Delete { client, path } => {
            let Ok(path_obj) = SpreadsheetPath::new(&path) else {
                return (
                    index,
                    ExecResult {
                        outcome: ActualOutcome::BadRequest,
                        reverse: None,
                        restarted: None,
                    },
                );
            };
            let client = clients[client % clients.len()].clone();
            match client.delete_spreadsheet(&path_obj, false).await {
                Ok(()) => ExecResult {
                    outcome: ActualOutcome::DeleteOk,
                    reverse: None,
                    restarted: None,
                },
                Err(e) => ExecResult {
                    outcome: map_delete_error(e),
                    reverse: None,
                    restarted: None,
                },
            }
        }
        PreparedKind::Outside {
            path,
            rename_mode,
            bytes,
            token,
            ..
        } => {
            let abs = root.join(&path);
            let res = if rename_mode {
                let temp = root.join(".rain").join(format!(
                    "outside-tmp-{}-{}",
                    std::process::id(),
                    token
                ));
                fs::write(&temp, &bytes).and_then(|_| fs::rename(&temp, &abs))
            } else {
                fs::write(&abs, &bytes)
            };
            match res {
                Ok(()) => ExecResult {
                    outcome: ActualOutcome::OutsideDone,
                    reverse: None,
                    restarted: None,
                },
                Err(e) => ExecResult {
                    outcome: ActualOutcome::Error {
                        detail: format!("outside write failed: {e}"),
                    },
                    reverse: None,
                    restarted: None,
                },
            }
        }
    };
    (index, result)
}

pub struct SyncApp {
    rt: Runtime,
    _tmp: TempDir,
    root: PathBuf,
    server_slot: Arc<Mutex<Option<ServerHandle>>>,
    clients: Vec<RainClient>,
    subs: Vec<EventSubscription>,
    raw_events: Option<tokio::sync::broadcast::Receiver<VaultEvent>>,
    event_led: Vec<BTreeMap<String, u64>>,
    model: ModelState,
    stored_batches: Vec<StoredBatch>,
    next_batch_id: u64,
    seq: u64,
    all_tokens: BTreeSet<String>,
    pending: Option<PreparedRound>,
    last_snapshot: Option<SyncSnapshot>,
    bug: Option<String>,
}

impl SyncApp {
    fn next_token(&mut self, prefix: &str) -> String {
        self.seq += 1;
        let token = format!("{prefix}{:04}", self.seq);
        self.all_tokens.insert(token.clone());
        token
    }

    fn resolve_base(&self, path: &str, choice: &BaseChoice) -> Option<u64> {
        let current = self.model.revs.get(path).map(|r| r.rev)?;
        match choice {
            BaseChoice::Current => Some(current),
            BaseChoice::Earlier { back } => {
                let rev_model = self.model.revs.get(path)?;
                let back = *back as usize;
                if back == 0 || rev_model.history.len() <= back {
                    Some(current)
                } else {
                    rev_model
                        .history
                        .iter()
                        .rev()
                        .nth(back)
                        .map(|(rev, _)| *rev)
                        .or(Some(current))
                }
            }
        }
    }

    fn resolve_opt_base(&self, path: &str, choice: &OptBaseChoice) -> Option<u64> {
        match choice {
            OptBaseChoice::None => None,
            OptBaseChoice::Current => self.model.revs.get(path).map(|r| r.rev),
            OptBaseChoice::Earlier { back } => {
                self.resolve_base(path, &BaseChoice::Earlier { back: *back })
            }
        }
    }

    fn prepare_actions(&mut self, actions: Vec<SyncAction>) -> Vec<PreparedAction> {
        let mut prepared = Vec::with_capacity(actions.len());
        let mut seen_restart = false;
        for action in &actions {
            let kind = match action {
                SyncAction::Restart => {
                    if seen_restart {
                        PreparedKind::Skipped
                    } else {
                        seen_restart = true;
                        PreparedKind::Restart
                    }
                }
                SyncAction::Edit {
                    client,
                    slot,
                    base,
                    ops,
                } => {
                    let path = path_name(*slot).to_owned();
                    if !self.model.books.contains_key(&path) {
                        PreparedKind::Skipped
                    } else {
                        let base_rev = self.resolve_base(&path, base).unwrap_or(0);
                        let token = self.next_token(TOKEN_PREFIX_TEXT);
                        let ops = ops.clone();
                        PreparedKind::Edit {
                            client: *client as usize,
                            path,
                            base_rev,
                            ops,
                            token,
                        }
                    }
                }
                SyncAction::InvalidAtomic { client, slot, base } => {
                    let path = path_name(*slot).to_owned();
                    if !self.model.books.contains_key(&path) {
                        PreparedKind::Skipped
                    } else {
                        let base_rev = self.resolve_base(&path, base).unwrap_or(0);
                        let token = self.next_token(TOKEN_PREFIX_TEXT);
                        let sheet = self
                            .model
                            .books
                            .get(&path)
                            .and_then(|b| b.sheets.first())
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| "S1".to_owned());
                        let ops = vec![
                            SpecOp::SetCells {
                                sheet,
                                cells: vec![SpecCell {
                                    row: 1,
                                    col: 1,
                                    value: SpecValue::Text,
                                }],
                            },
                            SpecOp::SetCells {
                                sheet: "NoSuchSheet".to_owned(),
                                cells: vec![SpecCell {
                                    row: 1,
                                    col: 1,
                                    value: SpecValue::Number { n: 1 },
                                }],
                            },
                        ];
                        PreparedKind::Edit {
                            client: *client as usize,
                            path,
                            base_rev,
                            ops,
                            token,
                        }
                    }
                }
                SyncAction::Create { client, slot } => {
                    let path = path_name(*slot).to_owned();
                    PreparedKind::Create {
                        client: *client as usize,
                        path,
                        sheet_name: "S1".to_owned(),
                    }
                }
                SyncAction::RenameFile {
                    client,
                    from,
                    to,
                    base,
                } => {
                    let path = path_name(*from).to_owned();
                    let to_path = path_name(*to).to_owned();
                    let base_rev = self.resolve_opt_base(&path, base);
                    PreparedKind::Rename {
                        client: *client as usize,
                        path,
                        to: to_path,
                        base_rev,
                    }
                }
                SyncAction::DeleteFile { client, slot } => PreparedKind::Delete {
                    client: *client as usize,
                    path: path_name(*slot).to_owned(),
                },
                SyncAction::OutsideEdit { slot, rename_mode } => {
                    let path = path_name(*slot).to_owned();
                    if !self.model.books.contains_key(&path) {
                        PreparedKind::Skipped
                    } else {
                        let token = self.next_token(TOKEN_PREFIX_OUTSIDE);
                        let mut book = self.model.books[&path].clone();
                        if let Some(sheet) = book.sheets.first_mut() {
                            let row = ((self.seq % 4) as u32) + 1;
                            let col = ((self.seq % 3) as u32) + 1;
                            sheet.cells.insert((row, col), MCell::Text(token.clone()));
                        }
                        let bytes = write_book_text(&book).into_bytes();
                        PreparedKind::Outside {
                            path,
                            rename_mode: *rename_mode,
                            book,
                            bytes,
                            token,
                        }
                    }
                }
                SyncAction::Reverse { client, batch_id } => {
                    if let Some(stored) = self
                        .stored_batches
                        .iter()
                        .find(|b| b.id == *batch_id)
                        .cloned()
                        && self.model.books.contains_key(&stored.path)
                    {
                        PreparedKind::Reverse {
                            client: *client as usize,
                            path: stored.path.clone(),
                            batch_id: stored.id,
                            batch: stored.batch.clone(),
                            base_rev: stored.batch_base_rev,
                            undo_plan: stored.undo_plan.clone(),
                            touched_cells: stored.touched_cells.clone(),
                            source_before_book: stored.before_book.clone(),
                            source_before_bytes: stored.before_bytes.clone(),
                        }
                    } else {
                        PreparedKind::Skipped
                    }
                }
            };
            let target_path = match &kind {
                PreparedKind::Edit { path, .. }
                | PreparedKind::Reverse { path, .. }
                | PreparedKind::Create { path, .. }
                | PreparedKind::Delete { path, .. }
                | PreparedKind::Outside { path, .. } => Some(path.clone()),
                PreparedKind::Rename { path, .. } => Some(path.clone()),
                PreparedKind::Restart | PreparedKind::Skipped => None,
            };
            prepared.push(PreparedAction {
                action: action.clone(),
                kind,
                sole_path: false,
                target_path,
            });
        }
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for p in &prepared {
            if let Some(path) = &p.target_path {
                *counts.entry(path.clone()).or_default() += 1;
            }
        }
        for p in &mut prepared {
            p.sole_path = p
                .target_path
                .as_ref()
                .is_some_and(|path| counts.get(path).copied() == Some(1));
        }
        prepared
    }

    fn drain_subs(&mut self) {
        for (idx, sub) in self.subs.iter_mut().enumerate() {
            while let Some(event) = sub.try_recv() {
                apply_event_to_map(&mut self.event_led[idx], &event);
            }
        }
    }

    fn install_restarts(&mut self, execs: &mut [ExecResult]) {
        let restarted = execs.iter_mut().find_map(|r| r.restarted.take());
        if let Some(rest) = restarted {
            let old_subs = std::mem::replace(&mut self.subs, rest.subs);
            self.clients = rest.clients;
            self.raw_events = Some(rest.raw_events);
            *self
                .server_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rest.server);
            self.rt.block_on(async {
                for sub in old_subs {
                    sub.close().await;
                }
            });
        }
    }

    fn run_round(&mut self, actions: Vec<SyncAction>) -> Vec<SyncReply> {
        let start_model = self.model.clone();
        let prepared = self.prepare_actions(actions);
        let pre_disk_bytes: BTreeMap<String, Option<Vec<u8>>> = start_model
            .books
            .keys()
            .map(|path| (path.clone(), fs::read(self.root.join(path)).ok()))
            .collect();
        let before_bytes: Vec<Option<Vec<u8>>> = prepared
            .iter()
            .map(|p| {
                if p.sole_path {
                    p.target_path
                        .as_ref()
                        .and_then(|path| pre_disk_bytes.get(path).cloned().flatten())
                        .filter(|bytes| is_canonical_sheet_bytes(bytes))
                } else {
                    None
                }
            })
            .collect();
        let clients = self.clients.clone();
        let root = self.root.clone();
        let server_slot = Arc::clone(&self.server_slot);
        let bug = self.bug.clone();
        let actions = prepared.clone();
        // Replay tokens record actions, not real scheduling order. Running a
        // round's actions one at a time in deterministic order keeps server
        // outcomes reproducible on replay while actions prepared from the same
        // model revision still exercise overlapping-base conflicts. Restart
        // last so the replacement server opens post-round files itself rather
        // than waiting on the watcher for a same-round outside write.
        let mut execs: Vec<ExecResult> = self.rt.block_on(async move {
            let mut order: Vec<usize> = (0..actions.len()).collect();
            order.sort_by_key(|&idx| (matches!(actions[idx].kind, PreparedKind::Restart), idx));
            let mut out: Vec<Option<ExecResult>> = (0..actions.len()).map(|_| None).collect();
            for idx in order {
                let (_, result) = run_prepared_action(
                    idx,
                    actions[idx].clone(),
                    clients.clone(),
                    root.clone(),
                    Arc::clone(&server_slot),
                    bug.clone(),
                )
                .await;
                out[idx] = Some(result);
            }
            out.into_iter().map(|r| r.expect("action result")).collect()
        });
        self.install_restarts(&mut execs);
        let outcomes: Vec<ActualOutcome> = execs.iter().map(|r| r.outcome.clone()).collect();
        let reverses: Vec<Option<EditBatch>> = execs.iter().map(|r| r.reverse.clone()).collect();
        let mut before_bytes_filled = before_bytes.clone();
        for (i, p) in prepared.iter().enumerate() {
            if p.sole_path
                && !matches!(
                    p.kind,
                    PreparedKind::Edit { .. } | PreparedKind::Reverse { .. }
                )
            {
                before_bytes_filled[i] = None;
            }
        }
        let had_restart = outcomes
            .iter()
            .any(|o| matches!(o, ActualOutcome::Restarted));
        let had_outside = prepared
            .iter()
            .any(|p| matches!(p.kind, PreparedKind::Outside { .. }));
        let pending = PreparedRound {
            prepared: prepared.clone(),
            outcomes: outcomes.clone(),
            reverses,
            start_model: start_model.clone(),
            pre_disk_bytes: pre_disk_bytes.clone(),
            had_restart,
            had_outside,
            undo_errors: Vec::new(),
            refused_errors: Vec::new(),
            reply_errors: Vec::new(),
            reconcile_errors: Vec::new(),
            force_restart_baseline: had_restart,
            before_bytes: before_bytes_filled,
        };
        self.pending = Some(pending);
        prepared
            .iter()
            .enumerate()
            .map(|(i, p)| SyncReply {
                outcome: outcomes[i].clone(),
                sent_base_rev: match &p.kind {
                    PreparedKind::Edit { base_rev, .. }
                    | PreparedKind::Reverse { base_rev, .. } => Some(*base_rev),
                    PreparedKind::Rename { base_rev, .. } => *base_rev,
                    _ => None,
                },
                token: match &p.kind {
                    PreparedKind::Edit { token, .. } | PreparedKind::Outside { token, .. } => {
                        Some(token.clone())
                    }
                    _ => None,
                },
            })
            .collect()
    }
}

fn apply_event_to_map(map: &mut BTreeMap<String, u64>, event: &VaultEvent) {
    match event {
        VaultEvent::SpreadsheetCreated { path, rev }
        | VaultEvent::SpreadsheetUpdated { path, rev, .. } => {
            map.insert(path.to_string(), rev.value());
        }
        VaultEvent::SpreadsheetRenamed { from, to, rev } => {
            map.remove(from.as_str());
            map.insert(to.to_string(), rev.value());
        }
        VaultEvent::SpreadsheetDeleted { path } => {
            map.remove(path.as_str());
        }
        _ => {}
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DisplayCellObs {
    path: String,
    sheet: String,
    coord: (u32, u32),
    displayed: String,
    error: Option<String>,
}

#[derive(Clone, Debug)]
struct FetchedClient {
    revs: BTreeMap<String, u64>,
    books: BTreeMap<String, BookModel>,
    displays: Vec<DisplayCellObs>,
}

async fn fetch_client_state(client: &RainClient) -> Result<FetchedClient, String> {
    let summaries = client
        .list_spreadsheets()
        .await
        .map_err(|e| format!("list: {e}"))?;
    let mut revs = BTreeMap::new();
    let mut books = BTreeMap::new();
    let mut displays = Vec::new();
    for summary in summaries {
        if let Some(problem) = &summary.problem {
            return Err(format!("{} damaged: {problem}", summary.path));
        }
        let path = summary.path.to_string();
        let overview = client
            .read_spreadsheet(&summary.path)
            .await
            .map_err(|e| format!("overview {path}: {e}"))?;
        if let Some(problem) = &overview.problem {
            return Err(format!("{path} overview damaged: {problem}"));
        }
        if overview.rev != summary.rev {
            return Err(format!(
                "{path} overview rev {} differs from list rev {}",
                overview.rev.value(),
                summary.rev.value()
            ));
        }
        let summary_names: Vec<&str> = summary.sheets.iter().map(String::as_str).collect();
        let overview_names: Vec<&str> = overview
            .sheets
            .iter()
            .map(|sheet| sheet.name.as_str())
            .collect();
        if summary_names != overview_names {
            return Err(format!(
                "{path} overview sheets {overview_names:?} differ from list sheets {summary_names:?}"
            ));
        }
        revs.insert(path.clone(), overview.rev.value());
        let range = rain_core::CellRange::parse_a1("A1:AZ100").map_err(|e| e.to_string())?;
        let mut sheets = Vec::new();
        for overview_sheet in &overview.sheets {
            let sheet_name = &overview_sheet.name;
            let cells = client
                .read_spreadsheet_cells(
                    &summary.path,
                    Some(sheet_name),
                    Some(range),
                    None,
                    Some(2000),
                )
                .await
                .map_err(|e| format!("read {path} {sheet_name}: {e}"))?;
            if let Some(problem) = cells.problem {
                return Err(format!("{path} read problem: {problem}"));
            }
            if let Some(problem) = cells.calculation_problem {
                return Err(format!("{path} calculation problem: {problem}"));
            }
            let mut map = BTreeMap::new();
            for cell in cells.cells {
                if cell.value_type == rain_core::CellValueType::Empty {
                    continue;
                }
                let coord = (cell.cell.row, cell.cell.column);
                let value = match &cell.contents {
                    CellValue::Text(t) => MCell::Text(t.clone()),
                    CellValue::Number(n) => {
                        if (*n - n.trunc()).abs() > 0.0 {
                            return Err(format!(
                                "non-integer number at {path} {} {coord:?}",
                                sheet_name
                            ));
                        }
                        MCell::Number(*n as i64)
                    }
                    CellValue::Formula(f) => MCell::Formula(f.clone()),
                    other => {
                        return Err(format!("unexpected cell value {other:?} at {path}"));
                    }
                };
                map.insert(coord, value);
                displays.push(DisplayCellObs {
                    path: path.clone(),
                    sheet: sheet_name.clone(),
                    coord,
                    displayed: cell.displayed,
                    error: cell.error,
                });
            }
            sheets.push(MSheet {
                name: sheet_name.clone(),
                cells: map,
                column_widths: overview_sheet.column_widths.clone(),
                formats: overview_sheet.format_rules.clone(),
                conditional_formats: overview_sheet.conditional_formats.clone(),
                charts: overview_sheet.charts.clone(),
            });
        }
        books.insert(path, BookModel { sheets });
    }
    Ok(FetchedClient {
        revs,
        books,
        displays,
    })
}
#[derive(Clone, Debug)]
struct SearchObs {
    token: String,
    hits: Vec<(String, String, String)>,
    indexing: bool,
    error: Option<String>,
}

async fn fetch_search(client: &RainClient, token: &str) -> SearchObs {
    match client.search_results(token, 5).await {
        Ok(results) => SearchObs {
            token: token.to_owned(),
            hits: results
                .hits
                .into_iter()
                .filter_map(|hit| match hit {
                    rain_core::SearchHit::Spreadsheet(h) => {
                        Some((h.path.to_string(), h.sheet, h.cell))
                    }
                    _ => None,
                })
                .collect(),
            indexing: results.indexing,
            error: None,
        },
        Err(e) => SearchObs {
            token: token.to_owned(),
            hits: Vec::new(),
            indexing: false,
            error: Some(e.to_string()),
        },
    }
}

fn permutations_list(items: &[usize]) -> Vec<Vec<usize>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for (i, &item) in items.iter().enumerate() {
        let mut rest = items.to_vec();
        rest.remove(i);
        for mut perm in permutations_list(&rest) {
            let mut one = vec![item];
            one.append(&mut perm);
            out.push(one);
        }
    }
    out
}

fn is_client_mutating(kind: &PreparedKind) -> bool {
    matches!(
        kind,
        PreparedKind::Edit { .. }
            | PreparedKind::Reverse { .. }
            | PreparedKind::Create { .. }
            | PreparedKind::Rename { .. }
            | PreparedKind::Delete { .. }
    )
}

fn simulate_order(
    start: &SimState,
    prepared: &[PreparedAction],
    outcomes: &[ActualOutcome],
    order: &[usize],
) -> (Vec<SimState>, Vec<String>) {
    let mut states = vec![start.clone()];
    let mut mismatches = Vec::new();
    for &idx in order {
        let mut next = Vec::new();
        let outcome = &outcomes[idx];
        let client_mut = is_client_mutating(&prepared[idx].kind);
        for state in states {
            if client_mut && matches!(outcome, ActualOutcome::Lost { .. }) {
                next.push(state.clone());
                let mut applied = state.clone();
                let _ = simulate_action(&mut applied, idx, &prepared[idx]);
                next.push(applied);
            } else {
                let mut s2 = state.clone();
                let (pred, _trace) = simulate_action(&mut s2, idx, &prepared[idx]);
                if actual_matches(&pred, outcome) {
                    next.push(s2);
                } else if mismatches.len() < 8 {
                    mismatches.push(format!(
                        "action {} ({:?}): model predicted {} but Rain returned {:?}",
                        idx,
                        prepared[idx].action,
                        pred.label(),
                        outcome
                    ));
                }
            }
        }
        states = next;
        if states.is_empty() {
            break;
        }
    }
    (states, mismatches)
}

fn trace_consistent_with_replies(trace: &[TraceMutation], outcomes: &[ActualOutcome]) -> bool {
    let mut last_rev: BTreeMap<String, u64> = BTreeMap::new();
    for m in trace {
        if matches!(m.kind, TraceKind::Edit)
            && let ActualOutcome::EditOk { rev } = &outcomes[m.action_index]
        {
            if let Some(prev) = last_rev.get(&m.path_after)
                && *prev > *rev
            {
                return false;
            }
            last_rev.insert(m.path_after.clone(), *rev);
        }
    }
    true
}

fn trace_touches_path(trace: &[TraceMutation], path: &str) -> bool {
    trace
        .iter()
        .any(|m| m.path_after == path || m.path_before.as_deref() == Some(path))
}

fn pop_front(map: &mut BTreeMap<String, VecDeque<u64>>, key: &str) -> Option<u64> {
    map.get_mut(key).and_then(VecDeque::pop_front)
}

fn collect_selected_trace(selected: &SimState) -> &[TraceMutation] {
    &selected.trace
}

fn apply_selected_state(
    app: &mut SyncApp,
    pending: &mut PreparedRound,
    selected: SimState,
    raw_events: &[VaultEvent],
    observed_revs: &BTreeMap<String, u64>,
) {
    let mut raw_updated: BTreeMap<String, VecDeque<u64>> = BTreeMap::new();
    let mut raw_created: BTreeMap<String, VecDeque<u64>> = BTreeMap::new();
    let mut raw_renamed: BTreeMap<(String, String), VecDeque<u64>> = BTreeMap::new();
    let mut seen_updated: BTreeSet<(String, u64)> = BTreeSet::new();
    for ev in raw_events {
        match ev {
            VaultEvent::SpreadsheetUpdated { path, rev, .. } => {
                let key = (path.to_string(), rev.value());
                if seen_updated.insert(key) {
                    raw_updated
                        .entry(path.to_string())
                        .or_default()
                        .push_back(rev.value());
                }
            }
            VaultEvent::SpreadsheetCreated { path, rev } => {
                raw_created
                    .entry(path.to_string())
                    .or_default()
                    .push_back(rev.value());
            }
            VaultEvent::SpreadsheetRenamed { from, to, rev } => {
                raw_renamed
                    .entry((from.to_string(), to.to_string()))
                    .or_default()
                    .push_back(rev.value());
            }
            _ => {}
        }
    }
    let mut revs: BTreeMap<String, RevModel> = pending.start_model.revs.clone();
    let mut all_stored = app.stored_batches.clone();
    let mut new_batches: Vec<StoredBatch> = Vec::new();
    for m in collect_selected_trace(&selected) {
        match m.kind {
            TraceKind::Restart => {}
            TraceKind::Create => {
                let rev = match &pending.outcomes[m.action_index] {
                    ActualOutcome::CreateOk { rev } => *rev,
                    _ => pop_front(&mut raw_created, &m.path_after)
                        .unwrap_or_else(|| observed_revs.get(&m.path_after).copied().unwrap_or(1)),
                };
                revs.insert(
                    m.path_after.clone(),
                    RevModel {
                        rev,
                        history: VecDeque::from([(rev, TouchedModel::All)]),
                    },
                );
            }
            TraceKind::Edit => {
                let rev = match &pending.outcomes[m.action_index] {
                    ActualOutcome::EditOk { rev } => *rev,
                    _ => pop_front(&mut raw_updated, &m.path_after)
                        .unwrap_or_else(|| observed_revs.get(&m.path_after).copied().unwrap_or(1)),
                };
                let entry = if m.structural {
                    TouchedModel::Structure
                } else if m.style_only {
                    TouchedModel::Formatting
                } else {
                    TouchedModel::Cells {
                        cells: m.history_touched_cells.iter().cloned().collect(),
                    }
                };
                if let Some(rm) = revs.get_mut(&m.path_after) {
                    rm.history.push_back((rev, entry));
                    while rm.history.len() > 64 {
                        rm.history.pop_front();
                    }
                    rm.rev = rev;
                } else {
                    let mut history = VecDeque::new();
                    history.push_back((rev, entry));
                    revs.insert(m.path_after.clone(), RevModel { rev, history });
                }
                if let ActualOutcome::EditOk { .. } = &pending.outcomes[m.action_index]
                    && let Some(reverse) = pending.reverses[m.action_index].clone()
                {
                    let id = app.next_batch_id;
                    app.next_batch_id += 1;
                    let before_book = m
                        .before_book
                        .clone()
                        .unwrap_or_else(|| BookModel::new("S1"));
                    let batch = StoredBatch {
                        id,
                        path: m.path_after.clone(),
                        batch: reverse.clone(),
                        batch_base_rev: reverse.base_rev.value(),
                        undo_plan: m.reply_undo_plan.clone(),
                        touched_cells: m.reply_touched_cells.clone(),
                        before_book,
                        before_bytes: pending.before_bytes[m.action_index].clone(),
                    };
                    new_batches.push(batch);
                }
            }
            TraceKind::Rename => {
                let from = m.path_before.clone().unwrap_or_default();
                let to = m.path_after.clone();
                if let Some(mut rm) = revs.remove(&from) {
                    let rev = match &pending.outcomes[m.action_index] {
                        ActualOutcome::RenameOk { rev } => *rev,
                        _ => raw_renamed
                            .get_mut(&(from.clone(), to.clone()))
                            .and_then(VecDeque::pop_front)
                            .unwrap_or(rm.rev),
                    };
                    if !rm.history.iter().any(|(r, _)| *r == rev) {
                        rm.history.push_back((rev, TouchedModel::All));
                        while rm.history.len() > 64 {
                            rm.history.pop_front();
                        }
                    }
                    rm.rev = rev;
                    revs.insert(to.clone(), rm);
                }
                for batch in all_stored.iter_mut().chain(new_batches.iter_mut()) {
                    if batch.path == from {
                        batch.path = to.clone();
                    }
                }
            }
            TraceKind::Delete => {
                if let Some(from) = &m.path_before {
                    revs.remove(from);
                }
            }
            TraceKind::Outside => {
                let path = m.path_after.clone();
                let rev = pop_front(&mut raw_updated, &path)
                    .or_else(|| pop_front(&mut raw_created, &path))
                    .or_else(|| observed_revs.get(&path).copied())
                    .unwrap_or(1);
                if m.outside_was_create {
                    revs.insert(
                        path.clone(),
                        RevModel {
                            rev,
                            history: VecDeque::from([(rev, TouchedModel::All)]),
                        },
                    );
                } else if let Some(rm) = revs.get_mut(&path) {
                    if rm.history.back().map(|(r, _)| *r) != Some(rev) {
                        rm.history.push_back((rev, TouchedModel::All));
                        while rm.history.len() > 64 {
                            rm.history.pop_front();
                        }
                    }
                    rm.rev = rev;
                } else {
                    revs.insert(
                        path.clone(),
                        RevModel {
                            rev,
                            history: VecDeque::from([(rev, TouchedModel::All)]),
                        },
                    );
                }
            }
        }
    }
    for batch in new_batches {
        all_stored.push(batch);
    }
    for path in selected.books.keys() {
        if let Some(obs_rev) = observed_revs.get(path) {
            if pending.had_restart || pending.force_restart_baseline {
                revs.insert(
                    path.clone(),
                    RevModel {
                        rev: *obs_rev,
                        history: VecDeque::from([(*obs_rev, TouchedModel::All)]),
                    },
                );
            } else if let Some(rm) = revs.get_mut(path) {
                rm.rev = *obs_rev;
                if !rm.history.iter().any(|(r, _)| *r == *obs_rev) {
                    rm.history.push_back((*obs_rev, TouchedModel::All));
                    while rm.history.len() > 64 {
                        rm.history.pop_front();
                    }
                }
            } else {
                revs.insert(
                    path.clone(),
                    RevModel {
                        rev: *obs_rev,
                        history: VecDeque::from([(*obs_rev, TouchedModel::All)]),
                    },
                );
            }
        }
    }
    revs.retain(|path, _| selected.books.contains_key(path));
    app.model = ModelState {
        books: selected.books,
        revs,
        trash: selected.trash,
    };
    app.stored_batches = all_stored;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncSnapshot {
    model_books: BTreeMap<String, BookModel>,
    disk_books: BTreeMap<String, BookModel>,
    disk_parse_error: Option<String>,
    disk_roundtrip_errors: Vec<String>,
    client_books: Vec<Option<BTreeMap<String, BookModel>>>,
    client_errors: Vec<Option<String>>,
    client_revs: Vec<Result<BTreeMap<String, u64>, String>>,
    display_errors: Vec<String>,
    event_errors: Vec<String>,
    search_errors: Vec<String>,
    trash_errors: Vec<String>,
    reconcile_errors: Vec<String>,
    reply_errors: Vec<String>,
    refused_errors: Vec<String>,
    undo_errors: Vec<String>,
}

fn book_key(book: &BookModel) -> String {
    serde_json::to_string(book).unwrap_or_default()
}

fn compute_display_errors(
    model_books: &BTreeMap<String, BookModel>,
    displays: &[DisplayCellObs],
) -> Vec<String> {
    let mut map: BTreeMap<(String, String, Coord), (String, Option<String>)> = BTreeMap::new();
    for d in displays {
        map.insert(
            (d.path.clone(), d.sheet.clone(), d.coord),
            (d.displayed.clone(), d.error.clone()),
        );
    }
    let mut errors = Vec::new();
    for (path, book) in model_books {
        for (sheet_idx, sheet) in book.sheets.iter().enumerate() {
            for (&coord, cell) in &sheet.cells {
                let (expected_display, expected_error) =
                    expected_display(book, sheet_idx, coord, cell);
                let key = (path.clone(), sheet.name.clone(), coord);
                match map.get(&key) {
                    None => errors.push(format!(
                        "{path} {} {} missing from reads",
                        sheet.name,
                        a1(coord)
                    )),
                    Some((displayed, error)) => {
                        if *displayed != expected_display {
                            errors.push(format!(
                                "{path} {} {}: displayed {displayed:?}, expected {expected_display:?}",
                                sheet.name,
                                a1(coord)
                            ));
                        }
                        if let Some(expected_err) = &expected_error {
                            if error.as_deref() != Some(expected_err.as_str()) {
                                errors.push(format!(
                                    "{path} {} {}: error {error:?}, expected {expected_err:?}",
                                    sheet.name,
                                    a1(coord)
                                ));
                            }
                        } else if error.is_some() {
                            errors.push(format!(
                                "{path} {} {}: unexpected error {error:?}",
                                sheet.name,
                                a1(coord)
                            ));
                        }
                    }
                }
            }
        }
    }
    errors
}

fn book_from_rain(spreadsheet: &rain_core::Spreadsheet) -> Result<BookModel, String> {
    let mut sheets = Vec::new();
    for sheet in &spreadsheet.sheets {
        let mut cells = BTreeMap::new();
        for (cell, value) in &sheet.cells {
            let coord = (cell.row, cell.column);
            let mapped = match value {
                CellValue::Text(t) => MCell::Text(t.clone()),
                CellValue::Number(n) => {
                    if (*n - n.trunc()).abs() > 0.0 {
                        return Err(format!("non-integer number at {coord:?}"));
                    }
                    MCell::Number(*n as i64)
                }
                CellValue::Formula(f) => MCell::Formula(f.clone()),
                other => return Err(format!("unsupported cell value {other:?}")),
            };
            cells.insert(coord, mapped);
        }
        sheets.push(MSheet {
            name: sheet.name.clone(),
            cells,
            column_widths: sheet.column_widths.clone(),
            formats: sheet.formats.clone(),
            conditional_formats: sheet.conditional_formats.clone(),
            charts: sheet.charts.clone(),
        });
    }
    Ok(BookModel { sheets })
}

fn compute_search_errors(
    model_books: &BTreeMap<String, BookModel>,
    all_tokens: &BTreeSet<String>,
    search_obs: &[SearchObs],
) -> Vec<String> {
    let expected_map = collect_text_tokens(model_books);
    let mut errors = Vec::new();
    let obs_map: BTreeMap<&str, &SearchObs> =
        search_obs.iter().map(|o| (o.token.as_str(), o)).collect();
    for token in all_tokens {
        let Some(obs) = obs_map.get(token.as_str()) else {
            errors.push(format!("no search observation for token {token}"));
            continue;
        };
        if let Some(err) = &obs.error {
            errors.push(format!("search {token} failed: {err}"));
            continue;
        }
        if obs.indexing {
            errors.push(format!("search {token} still indexing"));
        }
        match expected_map.get(token) {
            Some((path, sheet, coord)) => {
                let expected_hit = (path.clone(), sheet.clone(), a1(*coord));
                if !obs.hits.iter().any(|h| h == &expected_hit) {
                    errors.push(format!(
                        "search {token}: expected hit {expected_hit:?}, got {:?}",
                        obs.hits
                    ));
                }
            }
            None => {
                if !obs.hits.is_empty() {
                    errors.push(format!(
                        "search {token}: gone token still found at {:?}",
                        obs.hits
                    ));
                }
            }
        }
    }
    errors
}

fn compute_undo_and_refused_errors(
    pending: &PreparedRound,
    selected_trace: &[TraceMutation],
    model_books: &BTreeMap<String, BookModel>,
    post_disk_bytes: &BTreeMap<String, Option<Vec<u8>>>,
    observed_revs: &BTreeMap<String, u64>,
) -> (Vec<String>, Vec<String>) {
    let mut undo_errors = Vec::new();
    let mut refused_errors = Vec::new();
    for (i, prep) in pending.prepared.iter().enumerate() {
        let outcome = &pending.outcomes[i];
        if let PreparedKind::Reverse {
            path,
            source_before_book,
            source_before_bytes,
            ..
        } = &prep.kind
            && matches!(outcome, ActualOutcome::EditOk { .. })
            && let Some(expected) = source_before_bytes
            && model_books.get(path) == Some(source_before_book)
        {
            let actual = post_disk_bytes.get(path).cloned().flatten();
            if actual.as_deref() != Some(expected.as_slice()) {
                undo_errors.push(format!(
                    "reverse on {path} restored model but bytes differ from before edit"
                ));
            }
        }
        if matches!(
            outcome,
            ActualOutcome::Conflict { .. }
                | ActualOutcome::BadRequest
                | ActualOutcome::ResultChangeRefused
        ) && let Some(path) = &prep.target_path
        {
            let touched = trace_touches_path(selected_trace, path);
            if !touched {
                let before = pending.pre_disk_bytes.get(path).cloned().flatten();
                let after = post_disk_bytes.get(path).cloned().flatten();
                if before != after {
                    refused_errors.push(format!("refused batch on {path} changed file bytes"));
                }
                if !pending.had_restart {
                    let before_rev = pending.start_model.revs.get(path).map(|r| r.rev);
                    let after_rev = observed_revs.get(path).copied();
                    if before_rev != after_rev {
                        refused_errors.push(format!(
                            "refused batch on {path} changed revision {before_rev:?} -> {after_rev:?}"
                        ));
                    }
                }
            }
        }
    }
    (undo_errors, refused_errors)
}

fn settle_app(app: &mut SyncApp) -> Result<(), String> {
    if app.pending.is_none() && app.last_snapshot.is_some() {
        return Ok(());
    }
    let start = Instant::now();
    let (had_outside, had_restart) = app
        .pending
        .as_ref()
        .map(|p| (p.had_outside, p.had_restart))
        .unwrap_or((false, false));
    let boot = app.last_snapshot.is_none();
    let min_wait = start
        + if had_outside {
            Duration::from_millis(350)
        } else if had_restart {
            Duration::from_millis(250)
        } else if boot {
            Duration::from_millis(150)
        } else {
            Duration::ZERO
        };
    let deadline = start + Duration::from_secs(30);
    let mut raw_events: Vec<VaultEvent> = Vec::new();
    let drain_raw = |app: &mut SyncApp, out: &mut Vec<VaultEvent>| {
        if let Some(rx) = app.raw_events.as_mut() {
            loop {
                match rx.try_recv() {
                    Ok(ev) => out.push(ev),
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                        out.push(VaultEvent::VaultRescanned);
                    }
                    Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
                }
            }
        }
    };
    let mut timed_out = false;
    let (fetched_list, search_obs) = 'observe: loop {
        let mut last_fingerprint: Option<String> = None;
        let mut stable_since: Option<Instant> = None;
        loop {
            app.drain_subs();
            drain_raw(app, &mut raw_events);
            if Instant::now() < min_wait {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let clients = app.clients.clone();
            let basic = app.rt.block_on(async move {
                let mut lists = Vec::new();
                for client in &clients {
                    let res = client
                        .list_spreadsheets()
                        .await
                        .map(|summaries| {
                            summaries
                                .into_iter()
                                .map(|s| (s.path.to_string(), s.rev.value()))
                                .collect::<BTreeMap<String, u64>>()
                        })
                        .map_err(|e| e.to_string());
                    lists.push(res);
                }
                let indexing = clients[0]
                    .search_results("zzunlikelyzz", 1)
                    .await
                    .map(|r| r.indexing)
                    .unwrap_or(false);
                (lists, indexing)
            });
            let (lists, indexing) = basic;
            let now = Instant::now();
            let lists_agree = lists.iter().skip(1).all(|l| l == &lists[0]);
            let fingerprint = format!(
                "{:?}|{:?}",
                lists.iter().map(|l| l.as_ref().ok()).collect::<Vec<_>>(),
                indexing
            );
            let same = last_fingerprint.as_deref() == Some(fingerprint.as_str());
            if !same {
                last_fingerprint = Some(fingerprint);
                stable_since = Some(now);
            }
            let events_ok = if had_restart {
                true
            } else if let Ok(list0) = &lists[0] {
                app.event_led.iter().all(|m| m == list0)
            } else {
                false
            };
            let stable =
                stable_since.is_some_and(|s| now.duration_since(s) >= Duration::from_millis(35));
            let events_grace_passed = now.duration_since(start) >= Duration::from_millis(900);
            if now >= min_wait
                && !indexing
                && lists_agree
                && stable
                && (events_ok || events_grace_passed)
            {
                break;
            }
            if now >= deadline {
                timed_out = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        app.drain_subs();
        drain_raw(app, &mut raw_events);
        let raw_before = raw_events.len();
        let events_before = app.event_led.clone();

        let clients = app.clients.clone();
        let tokens: Vec<String> = app.all_tokens.iter().cloned().collect();
        let (fetched_list, search_obs) = app.rt.block_on(async move {
            let fetches = join_all(clients.iter().map(fetch_client_state)).await;
            let searches = join_all(tokens.iter().map(|t| fetch_search(&clients[0], t))).await;
            (fetches, searches)
        });
        std::thread::sleep(Duration::from_millis(15));
        app.drain_subs();
        drain_raw(app, &mut raw_events);
        let changed_during_observe = raw_events.len() != raw_before
            || app.event_led != events_before
            || search_obs.iter().any(|search| search.indexing);
        if changed_during_observe && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            continue 'observe;
        }
        break 'observe (fetched_list, search_obs);
    };

    let mut client_books: Vec<Option<BTreeMap<String, BookModel>>> = Vec::new();
    let mut client_errors: Vec<Option<String>> = Vec::new();
    let mut client_revs: Vec<Result<BTreeMap<String, u64>, String>> = Vec::new();
    let mut displays0: Vec<DisplayCellObs> = Vec::new();
    for (idx, fetched) in fetched_list.into_iter().enumerate() {
        match fetched {
            Ok(f) => {
                if idx == 0 {
                    displays0 = f.displays.clone();
                }
                client_books.push(Some(f.books));
                client_revs.push(Ok(f.revs));
                client_errors.push(None);
            }
            Err(e) => {
                client_books.push(None);
                client_revs.push(Err(e.clone()));
                client_errors.push(Some(e));
            }
        }
    }

    let mut disk_books: BTreeMap<String, BookModel> = BTreeMap::new();
    let mut disk_parse_error: Option<String> = None;
    let mut disk_roundtrip_errors: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&app.root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".sheet") || name.starts_with(".rain-tmp-") {
                continue;
            }
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    match parse_book_text(&raw) {
                        Ok(book) => {
                            disk_books.insert(name.clone(), book);
                        }
                        Err(e) => {
                            disk_parse_error = Some(format!("{name}: {e}"));
                        }
                    }
                    match rain_core::Spreadsheet::parse(&raw) {
                        Ok(parsed) => match book_from_rain(&parsed) {
                            Ok(rain_book) => {
                                if disk_books.get(&name) != Some(&rain_book) {
                                    disk_roundtrip_errors.push(format!(
                                        "{name}: Rain parser and independent parser disagree"
                                    ));
                                }
                            }
                            Err(e) => disk_roundtrip_errors
                                .push(format!("{name}: Rain parsed unexpected value: {e}")),
                        },
                        Err(e) => {
                            disk_roundtrip_errors.push(format!("{name}: Rain parse failed: {e}"));
                        }
                    }
                }
                Err(e) => {
                    disk_parse_error = Some(format!("{name}: read failed: {e}"));
                }
            }
        }
    }

    let mut post_disk_bytes: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    let mut paths_for_bytes: BTreeSet<String> = BTreeSet::new();
    paths_for_bytes.extend(disk_books.keys().cloned());
    paths_for_bytes.extend(app.model.books.keys().cloned());
    if let Some(p) = &app.pending {
        paths_for_bytes.extend(p.start_model.books.keys().cloned());
        for prep in &p.prepared {
            if let Some(t) = &prep.target_path {
                paths_for_bytes.insert(t.clone());
            }
        }
    }
    for path in paths_for_bytes {
        post_disk_bytes.insert(path.clone(), fs::read(app.root.join(&path)).ok());
    }

    let mut trash_errors: Vec<String> = Vec::new();
    let mut parsed_trash: Vec<BookModel> = Vec::new();
    let trash_dir = app.root.join(".rain").join("trash");
    if let Ok(entries) = fs::read_dir(&trash_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".sheet") {
                continue;
            }
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(raw) => match parse_book_text(&raw) {
                    Ok(book) => parsed_trash.push(book),
                    Err(e) => {
                        trash_errors.push(format!("trash {name}: parse failed: {e}"));
                    }
                },
                Err(e) => trash_errors.push(format!("trash {name}: read failed: {e}")),
            }
        }
    }
    let actual_trash_books: Vec<BookModel> = parsed_trash.clone();

    let mut reconcile_errors: Vec<String> = Vec::new();
    let mut reply_errors: Vec<String> = Vec::new();
    let mut refused_errors: Vec<String> = Vec::new();
    let mut undo_errors: Vec<String> = Vec::new();
    let actual_books = client_books.first().and_then(|b| b.clone());
    let observed_revs = client_revs
        .first()
        .and_then(|r| r.as_ref().ok())
        .cloned()
        .unwrap_or_default();

    if let Some(mut pending) = app.pending.take() {
        let start_sim = SimState::from_model(&pending.start_model);
        let n = pending.prepared.len();
        let indices: Vec<usize> = (0..n).collect();
        let perms = permutations_list(&indices);
        let mut all_candidates: Vec<SimState> = Vec::new();
        let mut all_mismatches: Vec<String> = Vec::new();
        for order in perms {
            let (states, mismatches) =
                simulate_order(&start_sim, &pending.prepared, &pending.outcomes, &order);
            all_candidates.extend(states);
            if all_mismatches.is_empty() && !mismatches.is_empty() {
                all_mismatches.extend(mismatches);
            }
        }
        // An outside write can land between a server commit's digest check and
        // its atomic rename; the server's rename then wins even though the
        // client edit used the pre-write revision. Model that overlap as the
        // accepted edit taking effect with the racing outside write absent.
        {
            let mut edit_ok_paths: BTreeSet<String> = BTreeSet::new();
            for (i, prep) in pending.prepared.iter().enumerate() {
                if matches!(pending.outcomes[i], ActualOutcome::EditOk { .. }) {
                    match &prep.kind {
                        PreparedKind::Edit { path, .. } | PreparedKind::Reverse { path, .. } => {
                            edit_ok_paths.insert(path.clone());
                        }
                        _ => {}
                    }
                }
            }
            let mut racing_outside: Vec<usize> = Vec::new();
            for (i, prep) in pending.prepared.iter().enumerate() {
                if let PreparedKind::Outside { path, .. } = &prep.kind
                    && edit_ok_paths.contains(path)
                {
                    racing_outside.push(i);
                }
            }
            if !racing_outside.is_empty() {
                let remaining: Vec<usize> = (0..pending.prepared.len())
                    .filter(|i| !racing_outside.contains(i))
                    .collect();
                for order in permutations_list(&remaining) {
                    let (states, _mismatches) =
                        simulate_order(&start_sim, &pending.prepared, &pending.outcomes, &order);
                    all_candidates.extend(states);
                }
            }
        }
        // An external write can land between a server rename's read and its
        // filesystem rename, so the rename moves the externally written bytes
        // to the destination while still reporting the old revision.
        {
            let mut outside_by_path: BTreeMap<String, usize> = BTreeMap::new();
            for (i, prep) in pending.prepared.iter().enumerate() {
                if matches!(pending.outcomes[i], ActualOutcome::OutsideDone)
                    && let PreparedKind::Outside { path, .. } = &prep.kind
                {
                    outside_by_path.insert(path.clone(), i);
                }
            }
            for (rename_idx, prep) in pending.prepared.iter().enumerate() {
                if !matches!(pending.outcomes[rename_idx], ActualOutcome::RenameOk { .. }) {
                    continue;
                }
                let PreparedKind::Rename { path: from, to, .. } = &prep.kind else {
                    continue;
                };
                let Some(&outside_idx) = outside_by_path.get(from) else {
                    continue;
                };
                let mut sim = start_sim.clone();
                let (pred, _) =
                    simulate_action(&mut sim, outside_idx, &pending.prepared[outside_idx]);
                if !matches!(pred, PredStatus::OutsideDone) {
                    continue;
                }
                let Some(book) = sim.books.remove(from) else {
                    continue;
                };
                sim.books.insert(to.clone(), book);
                if let Some(history) = sim.histories.remove(from) {
                    sim.histories.insert(to.clone(), history);
                }
                if let Some(rev) = sim.revs.remove(from) {
                    sim.revs.insert(to.clone(), rev);
                }
                sim.trace.push(TraceMutation {
                    action_index: rename_idx,
                    path_before: Some(from.clone()),
                    path_after: to.clone(),
                    kind: TraceKind::Rename,
                    before_book: None,
                    reply_undo_plan: Vec::new(),
                    reply_touched_cells: BTreeSet::new(),
                    history_touched_cells: BTreeSet::new(),
                    structural: false,
                    style_only: false,
                    outside_was_create: false,
                });
                all_candidates.push(sim);
            }
        }
        if all_candidates.is_empty() {
            reply_errors = all_mismatches;
            if reply_errors.is_empty() {
                reply_errors.push("no model ordering matched the replies".to_owned());
            }
            reconcile_errors.push("no simulated ordering matched the observed outcomes".to_owned());
        } else {
            let candidate_match = |c: &SimState| -> bool {
                match &actual_books {
                    Some(actual) => &c.books == actual,
                    None => true,
                }
            };
            let mut matching: Vec<&SimState> = all_candidates
                .iter()
                .filter(|c| candidate_match(c))
                .collect();
            if matching.is_empty() {
                reconcile_errors.push(format!(
                    "actual contents do not match any of {} simulated outcomes; actual paths {:?}",
                    all_candidates.len(),
                    actual_books
                        .as_ref()
                        .map(|b| b.keys().cloned().collect::<Vec<_>>())
                ));
                if let Some(first) = all_candidates.first() {
                    reconcile_errors.push(format!(
                        "first simulated books: {}",
                        serde_json::to_string(&first.books).unwrap_or_default()
                    ));
                }
                if let Some(actual) = &actual_books {
                    reconcile_errors.push(format!(
                        "actual books: {}",
                        serde_json::to_string(actual).unwrap_or_default()
                    ));
                }
            } else {
                if matching.len() > 1 {
                    let consistent: Vec<&SimState> = matching
                        .iter()
                        .copied()
                        .filter(|c| trace_consistent_with_replies(&c.trace, &pending.outcomes))
                        .collect();
                    if !consistent.is_empty() {
                        matching = consistent;
                    }
                    if matching.len() > 1
                        && let Some(by_trash) = matching
                            .iter()
                            .copied()
                            .find(|c| c.trash == actual_trash_books)
                    {
                        matching = vec![by_trash];
                    }
                }
                let selected = matching[0].clone();
                let selected_trace = selected.trace.clone();
                let selected_books = selected.books.clone();
                apply_selected_state(app, &mut pending, selected, &raw_events, &observed_revs);
                let (u_errs, r_errs) = compute_undo_and_refused_errors(
                    &pending,
                    &selected_trace,
                    &selected_books,
                    &post_disk_bytes,
                    &observed_revs,
                );
                undo_errors.extend(u_errs);
                refused_errors.extend(r_errs);
            }
        }
        reply_errors.extend(pending.reply_errors.clone());
        reconcile_errors.extend(pending.reconcile_errors.clone());
        refused_errors.extend(pending.refused_errors.clone());
        undo_errors.extend(pending.undo_errors.clone());
    } else if let Some(actual) = &actual_books
        && &app.model.books != actual
    {
        reconcile_errors.push("initial model does not match server reads".to_owned());
    }

    if had_restart {
        for idx in 0..app.event_led.len() {
            let revmap = client_revs
                .get(idx)
                .and_then(|r| r.as_ref().ok())
                .cloned()
                .unwrap_or_default();
            app.event_led[idx] = revmap;
        }
    }

    let mut display_errors = if let Some(books) = &actual_books {
        compute_display_errors(books, &displays0)
    } else {
        Vec::new()
    };
    if let Some(books) = &actual_books {
        // Expected display must come from the model, not the actual book.
        display_errors = compute_display_errors(&app.model.books, &displays0);
        let _ = books;
    }
    let search_errors = compute_search_errors(&app.model.books, &app.all_tokens, &search_obs);

    let mut event_errors = Vec::new();
    for (idx, revs) in client_revs.iter().enumerate() {
        match revs {
            Err(e) => event_errors.push(format!("client {idx}: {e}")),
            Ok(map) => {
                let led = &app.event_led[idx];
                for (path, rev_model) in &app.model.revs {
                    if map.get(path) != Some(&rev_model.rev) {
                        event_errors.push(format!(
                            "client {idx} saw {path} at rev {:?}, final rev {}",
                            map.get(path),
                            rev_model.rev
                        ));
                    }
                    if led.get(path) != Some(&rev_model.rev) {
                        event_errors.push(format!(
                            "client {idx} events for {path} led to {:?}, final rev {}",
                            led.get(path),
                            rev_model.rev
                        ));
                    }
                }
                for path in led.keys() {
                    if !app.model.revs.contains_key(path) {
                        event_errors.push(format!(
                            "client {idx} still has event path {path} after deletion"
                        ));
                    }
                }
            }
        }
    }

    let mut expected_trash_keys: Vec<String> = app.model.trash.iter().map(book_key).collect();
    expected_trash_keys.sort();
    let mut actual_trash_keys: Vec<String> = actual_trash_books.iter().map(book_key).collect();
    actual_trash_keys.sort();
    if expected_trash_keys != actual_trash_keys {
        trash_errors.push(format!(
            "trash contents {:?} do not match expected deletions {:?}",
            actual_trash_keys, expected_trash_keys
        ));
    }

    if timed_out {
        event_errors.push("server did not settle before timeout".to_owned());
    }

    let snapshot = SyncSnapshot {
        model_books: app.model.books.clone(),
        disk_books,
        disk_parse_error,
        disk_roundtrip_errors,
        client_books,
        client_errors,
        client_revs,
        display_errors,
        event_errors,
        search_errors,
        trash_errors,
        reconcile_errors,
        reply_errors,
        refused_errors,
        undo_errors,
    };
    app.last_snapshot = Some(snapshot);
    Ok(())
}

fn initial_model() -> (ModelState, BTreeSet<String>) {
    let mut one = BookModel::new("S1");
    one.sheets[0]
        .cells
        .insert((1, 1), MCell::Text("mk0000".to_owned()));
    one.sheets[0].cells.insert((1, 2), MCell::Number(2));
    one.sheets[0].cells.insert((2, 1), MCell::Number(5));
    one.sheets[0].cells.insert((2, 2), MCell::Number(7));
    one.sheets[0]
        .cells
        .insert((1, 4), MCell::Formula("=SUM(A1:B2)".to_owned()));
    {
        let sheet = &mut one.sheets[0];
        sheet.column_widths.insert(1, 90);
        sheet.column_widths.insert(2, 110);
        sheet.formats.push(FormatRule {
            target: FormatRange::Cells(
                CellRange::new(CellRef::new(1, 1), CellRef::new(1, 2)).expect("fixed range"),
            ),
            format: CellFormat {
                bold: Some(true),
                fill: Some(ColorChoice::Named(NamedColor::Blue)),
                ..CellFormat::default()
            },
        });
        sheet.conditional_formats.push(ConditionalFormatRule {
            range: CellRange::new(CellRef::new(1, 1), CellRef::new(3, 3)).expect("fixed range"),
            op: CondFormatOp::Gt(0.0),
            tone: CondFormatTone::Green,
        });
        sheet.charts.push(SheetChart {
            id: "c1".to_owned(),
            kind: ChartKind::Bar,
            range: CellRange::new(CellRef::new(1, 1), CellRef::new(3, 3)).expect("fixed range"),
            title: "Init Chart".to_owned(),
        });
    }
    let mut two = BookModel::new("S1");
    two.sheets[0]
        .cells
        .insert((1, 1), MCell::Text("mk0001".to_owned()));
    two.sheets[0].cells.insert((1, 2), MCell::Number(3));
    two.sheets[0].cells.insert((2, 1), MCell::Number(4));
    two.sheets[0].cells.insert((2, 2), MCell::Number(6));
    two.sheets[0]
        .cells
        .insert((1, 4), MCell::Formula("=SUM(A1:B2)".to_owned()));
    {
        let sheet = &mut two.sheets[0];
        sheet.column_widths.insert(2, 120);
        sheet.formats.push(FormatRule {
            target: FormatRange::Cells(
                CellRange::new(CellRef::new(2, 1), CellRef::new(2, 2)).expect("fixed range"),
            ),
            format: CellFormat {
                italic: Some(true),
                text: Some(ColorChoice::Named(NamedColor::Rose)),
                ..CellFormat::default()
            },
        });
        sheet.conditional_formats.push(ConditionalFormatRule {
            range: CellRange::new(CellRef::new(1, 1), CellRef::new(2, 2)).expect("fixed range"),
            op: CondFormatOp::NotEmpty,
            tone: CondFormatTone::Amber,
        });
        sheet.charts.push(SheetChart {
            id: "c2".to_owned(),
            kind: ChartKind::Line,
            range: CellRange::new(CellRef::new(1, 1), CellRef::new(2, 2)).expect("fixed range"),
            title: "Second".to_owned(),
        });
    }
    let mut books = BTreeMap::new();
    books.insert("One.sheet".to_owned(), one);
    books.insert("Two.sheet".to_owned(), two);
    let mut tokens = BTreeSet::new();
    tokens.insert("mk0000".to_owned());
    tokens.insert("mk0001".to_owned());
    (
        ModelState {
            books,
            revs: BTreeMap::new(),
            trash: Vec::new(),
        },
        tokens,
    )
}

pub struct SpreadsheetSyncHost;

impl Host for SpreadsheetSyncHost {
    type App = SyncApp;
    type Action = SyncAction;
    type Reply = SyncReply;
    type Snap = SyncSnapshot;

    fn open(&self, ctx: &HostCtx) -> Result<Self::App, Failure> {
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let root = tmp.path().to_path_buf();
        let (mut model, tokens) = initial_model();
        fs::write(
            root.join("One.sheet"),
            write_book_text(&model.books["One.sheet"]),
        )
        .map_err(|e| Failure::assert("seed-one", e.to_string()))?;
        fs::write(
            root.join("Two.sheet"),
            write_book_text(&model.books["Two.sheet"]),
        )
        .map_err(|e| Failure::assert("seed-two", e.to_string()))?;
        let rt = Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;

        let server = rt
            .block_on(async {
                let server = RainServer::start(make_config(&root, ctx.bug.as_deref()))
                    .await
                    .map_err(|e| e.to_string())?;
                let token = server.local_token().to_owned();
                let base = server.base_url().to_owned();
                let mut clients = Vec::new();
                let mut subs = Vec::new();
                for _ in 0..CLIENT_COUNT {
                    let client = RainClient::new(&base, &token);
                    let mut sub = client.subscribe_events().map_err(|e| e.to_string())?;
                    if !sub.wait_connected(Duration::from_secs(3)).await {
                        return Err("subscription did not connect".to_owned());
                    }
                    subs.push(sub);
                    clients.push(client);
                }
                let raw_events = server.subscribe_events();
                Ok::<_, String>((server, clients, subs, raw_events))
            })
            .map_err(|e| Failure::assert("open-server", e))?;
        let (server, clients, subs, raw_events) = server;
        let listed = rt
            .block_on(async {
                let mut out = Vec::new();
                for client in &clients {
                    out.push(
                        client
                            .list_spreadsheets()
                            .await
                            .map_err(|e| e.to_string())?,
                    );
                }
                Ok::<_, String>(out)
            })
            .map_err(|e| Failure::assert("initial-list", e))?;
        let mut event_led = Vec::new();
        for summaries in &listed {
            let mut map = BTreeMap::new();
            for s in summaries {
                map.insert(s.path.to_string(), s.rev.value());
                model.revs.insert(
                    s.path.to_string(),
                    RevModel {
                        rev: s.rev.value(),
                        history: VecDeque::from([(s.rev.value(), TouchedModel::All)]),
                    },
                );
            }
            event_led.push(map);
        }
        let server_slot = Arc::new(Mutex::new(Some(server)));
        Ok(SyncApp {
            rt,
            _tmp: tmp,
            root,
            server_slot,
            clients,
            subs,
            raw_events: Some(raw_events),
            event_led,
            model,
            stored_batches: Vec::new(),
            next_batch_id: 1,
            seq: 1,
            all_tokens: tokens,
            pending: None,
            last_snapshot: None,
            bug: ctx.bug.clone(),
        })
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: Self::Action,
        _ctx: &HostCtx,
    ) -> Result<Self::Reply, Failure> {
        let mut replies = app.run_round(vec![action]);
        Ok(replies.pop().expect("one reply"))
    }

    fn round(
        &self,
        app: &mut Self::App,
        actions: Vec<Self::Action>,
        _ctx: &HostCtx,
    ) -> Result<Vec<Self::Reply>, Failure> {
        Ok(app.run_round(actions))
    }

    fn settle(&self, app: &mut Self::App, _ctx: &HostCtx) -> Result<(), String> {
        settle_app(app)
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<Self::Snap> {
        app.last_snapshot.clone()
    }

    fn close(&self, mut app: Self::App, _ctx: &HostCtx) {
        let server = app
            .server_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let subs = std::mem::take(&mut app.subs);
        app.rt.block_on(async move {
            for sub in subs {
                sub.close().await;
            }
            if let Some(server) = server {
                server.shutdown().await;
            }
        });
    }
}

const BUG: &str = "skip-spreadsheet-conflict";

pub struct SpreadsheetConcurrentEditTest;

impl Test for SpreadsheetConcurrentEditTest {
    type State = ();
    type Action = SyncAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "spreadsheet-concurrent-edit".to_owned(),
            description: Some(
                "Concurrent Spreadsheet edits, structure changes, outside edits and restarts against an independent model".to_owned(),
            ),
            max_steps: Some(14),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["sync".to_owned()],
            concurrency: Some(2),
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("sync", SpreadsheetSyncHost)
    }

    fn state(&self) -> Self::State {}

    fn choices(&self, w: &World<'_, Self::State>) -> Vec<Choice<SyncAction>> {
        let app = w.app::<SyncApp>("sync");
        let step = w.step;
        let mut out = Vec::new();
        let mut weight = |action: SyncAction, n: u32| {
            out.push(Choice::exact(action).weight(n));
        };

        weight(SyncAction::Restart, 4);

        for slot in 0..PATH_COUNT as u8 {
            let path = path_name(slot).to_owned();
            if !app.model.books.contains_key(&path) {
                weight(
                    SyncAction::Create {
                        client: ((step + slot as usize) % CLIENT_COUNT) as u8,
                        slot,
                    },
                    3,
                );
                continue;
            }
            let book = &app.model.books[&path];
            let client_text = ((step + slot as usize) % CLIENT_COUNT) as u8;
            let client_num = ((step + slot as usize + 1) % CLIENT_COUNT) as u8;
            let client_clear = ((step + slot as usize + 2) % CLIENT_COUNT) as u8;
            let sheet_idx = (step + slot as usize) % book.sheets.len();
            let sheet_state = &book.sheets[sheet_idx];
            let sheet = &sheet_state.name;
            let row = ((step + slot as usize) % 4) as u32 + 1;
            let col = ((step * 2 + slot as usize) % 3) as u32 + 1;
            let col2 = ((step + slot as usize + 1) % 3) as u32 + 1;
            let history_len = app
                .model
                .revs
                .get(&path)
                .map(|r| r.history.len())
                .unwrap_or(1);

            weight(
                SyncAction::Edit {
                    client: client_text,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::SetCells {
                        sheet: sheet.clone(),
                        cells: vec![SpecCell {
                            row,
                            col,
                            value: SpecValue::Text,
                        }],
                    }],
                },
                3,
            );
            weight(
                SyncAction::Edit {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::SetCells {
                        sheet: sheet.clone(),
                        cells: vec![SpecCell {
                            row: ((step % 4) as u32) + 1,
                            col: col2,
                            value: SpecValue::Number {
                                n: ((step + slot as usize) % 9) as i64 + 1,
                            },
                        }],
                    }],
                },
                2,
            );
            weight(
                SyncAction::Edit {
                    client: client_clear,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::ClearCells {
                        sheet: sheet.clone(),
                        cells: vec![(row, col2)],
                    }],
                },
                2,
            );
            weight(
                SyncAction::Edit {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::SetCells {
                        sheet: sheet.clone(),
                        cells: vec![SpecCell {
                            row: 4,
                            col: 4,
                            value: SpecValue::FormulaSum {
                                start_row: 1,
                                start_col: 1,
                                end_row: 2,
                                end_col: 2,
                            },
                        }],
                    }],
                },
                1,
            );
            if history_len > 1 {
                weight(
                    SyncAction::Edit {
                        client: client_text,
                        slot,
                        base: BaseChoice::Earlier { back: 1 },
                        ops: vec![SpecOp::SetCells {
                            sheet: sheet.clone(),
                            cells: vec![SpecCell {
                                row: ((step + 1) % 4) as u32 + 1,
                                col: ((step + 1) % 3) as u32 + 1,
                                value: SpecValue::Text,
                            }],
                        }],
                    },
                    2,
                );
            }
            let at_row = ((step + slot as usize) % 4) as u32 + 1;
            let at_col = ((step + slot as usize) % 3) as u32 + 1;
            weight(
                SyncAction::Edit {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::InsertRows {
                        sheet: sheet.clone(),
                        at: at_row,
                        count: 1,
                    }],
                },
                2,
            );
            weight(
                SyncAction::Edit {
                    client: client_text,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::DeleteRows {
                        sheet: sheet.clone(),
                        at: at_row,
                        count: 1,
                    }],
                },
                2,
            );
            weight(
                SyncAction::Edit {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::InsertCols {
                        sheet: sheet.clone(),
                        at: at_col,
                        count: 1,
                    }],
                },
                2,
            );
            weight(
                SyncAction::Edit {
                    client: client_text,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::DeleteCols {
                        sheet: sheet.clone(),
                        at: at_col,
                        count: 1,
                    }],
                },
                2,
            );
            let color = [
                NamedColor::Rose,
                NamedColor::Amber,
                NamedColor::Green,
                NamedColor::Blue,
                NamedColor::Violet,
                NamedColor::Grey,
            ][(step + slot as usize) % 6];
            let format = match (step + slot as usize) % 5 {
                0 => CellFormat {
                    bold: Some((step % 2) == 0),
                    ..CellFormat::default()
                },
                1 => CellFormat {
                    italic: Some(true),
                    fill: Some(ColorChoice::Named(color)),
                    ..CellFormat::default()
                },
                2 => CellFormat {
                    underline: Some(true),
                    align: Some(Alignment::Center),
                    text: Some(ColorChoice::Named(color)),
                    ..CellFormat::default()
                },
                3 => CellFormat {
                    strike: Some(true),
                    fill: Some(ColorChoice::Auto),
                    ..CellFormat::default()
                },
                _ => CellFormat {
                    bold: Some(false),
                    number_format: Some(if (step + slot as usize) % 2 == 0 {
                        "0.00".to_owned()
                    } else {
                        "$#,##0".to_owned()
                    }),
                    ..CellFormat::default()
                },
            };
            let format_range = match (step + slot as usize) % 4 {
                0 => FormatRange::Cells(CellRange::single(CellRef::new(row, col))),
                1 => FormatRange::Cells(
                    CellRange::new(
                        CellRef::new(1, 1),
                        CellRef::new(((step % 3) as u32) + 1, ((slot as usize % 3) as u32) + 2),
                    )
                    .expect("fixed format range"),
                ),
                2 => FormatRange::Rows {
                    from: ((step + slot as usize) % 3) as u32 + 1,
                    to: ((step + slot as usize) % 3) as u32 + 2,
                },
                _ => FormatRange::Columns {
                    from: ((step + slot as usize) % 3) as u32 + 1,
                    to: ((step + slot as usize) % 3) as u32 + 2,
                },
            };
            weight(
                SyncAction::Edit {
                    client: client_text,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::Format {
                        sheet: sheet.clone(),
                        range: format_range,
                        format,
                    }],
                },
                3,
            );
            let width_col = ((step + slot as usize) % 4) as u32 + 1;
            let width_entry = ColumnWidth {
                column: width_col,
                width: if (step + slot as usize) % 3 == 0 {
                    None
                } else {
                    Some(60 + ((step * 7 + slot as usize * 13) % 180) as u32)
                },
            };
            weight(
                SyncAction::Edit {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::SetColumnWidths {
                        sheet: sheet.clone(),
                        widths: vec![width_entry],
                    }],
                },
                2,
            );
            let cond_range = CellRange::new(
                CellRef::new(1, 1),
                CellRef::new(((slot as usize % 2) as u32) + 2, ((step % 2) as u32) + 2),
            )
            .expect("fixed condfmt range");
            let cond_op = match (step + slot as usize) % 6 {
                0 => CondFormatOp::Gt(2.0),
                1 => CondFormatOp::Lt(4.0),
                2 => CondFormatOp::Between { min: 1.0, max: 5.0 },
                3 => CondFormatOp::Eq("2".to_owned()),
                4 => CondFormatOp::Contains("mk".to_owned()),
                _ => CondFormatOp::NotEmpty,
            };
            let cond_tone = [
                CondFormatTone::Green,
                CondFormatTone::Amber,
                CondFormatTone::Red,
                CondFormatTone::Blue,
                CondFormatTone::Violet,
                CondFormatTone::Accent,
            ][(step * 3 + slot as usize) % 6];
            let new_cond_rule = ConditionalFormatRule {
                range: cond_range,
                op: cond_op,
                tone: cond_tone,
            };
            let mut cond_rules = sheet_state.conditional_formats.clone();
            match (step + slot as usize) % 4 {
                0 => {
                    if cond_rules.len() < 3 {
                        cond_rules.push(new_cond_rule);
                    } else {
                        let idx = (step + slot as usize) % cond_rules.len();
                        cond_rules[idx] = new_cond_rule;
                    }
                }
                1 => {
                    if cond_rules.is_empty() {
                        cond_rules.push(new_cond_rule);
                    } else {
                        let idx = (step + slot as usize) % cond_rules.len();
                        cond_rules[idx] = new_cond_rule;
                    }
                }
                2 => cond_rules = vec![new_cond_rule],
                _ => cond_rules.clear(),
            }
            weight(
                SyncAction::Edit {
                    client: client_clear,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::SetConditionalFormats {
                        sheet: sheet.clone(),
                        rules: cond_rules,
                    }],
                },
                2,
            );
            let chart_kind = ChartKind::ALL[(step + slot as usize) % ChartKind::ALL.len()];
            let chart_range = CellRange::new(
                CellRef::new(1, 1),
                CellRef::new(((step % 3) as u32) + 2, ((slot as usize % 3) as u32) + 2),
            )
            .expect("fixed chart range");
            let mut next_chart_id = 1usize;
            while sheet_state
                .charts
                .iter()
                .any(|chart| chart.id == format!("c{next_chart_id}"))
            {
                next_chart_id += 1;
            }
            let fresh_chart = SheetChart {
                id: format!("c{next_chart_id}"),
                kind: chart_kind,
                range: chart_range,
                title: format!("Chart {}", step + slot as usize),
            };
            let mut charts = sheet_state.charts.clone();
            match (step + slot as usize) % 5 {
                0 => {
                    if charts.len() < 3 {
                        charts.push(fresh_chart);
                    }
                }
                1 => {
                    if let Some(first) = charts.first_mut() {
                        first.kind = chart_kind;
                        first.range = chart_range;
                        first.title = format!("Chart {}", step + slot as usize);
                    } else {
                        charts.push(fresh_chart);
                    }
                }
                2 => {
                    if !charts.is_empty() {
                        charts.remove(0);
                    }
                }
                3 => charts.clear(),
                _ => {
                    if let Some(last) = charts.last_mut() {
                        last.kind = chart_kind;
                        last.range = chart_range;
                    } else {
                        charts.push(fresh_chart);
                    }
                }
            }
            weight(
                SyncAction::Edit {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::SetCharts {
                        sheet: sheet.clone(),
                        charts,
                    }],
                },
                2,
            );
            let sort_start_row = ((step + slot as usize) % 2) as u32 + 1;
            let sort_range = CellRange::new(
                CellRef::new(sort_start_row, 1),
                CellRef::new(
                    sort_start_row + 2,
                    if (step + slot as usize) % 3 == 0 {
                        4
                    } else {
                        3
                    },
                ),
            )
            .expect("fixed sort range");
            let sort_column =
                1 + ((step + slot as usize) % (sort_range.end.column as usize)) as u32;
            let sort_direction = if (step + slot as usize) % 2 == 0 {
                SortDirection::Asc
            } else {
                SortDirection::Desc
            };
            weight(
                SyncAction::Edit {
                    client: client_text,
                    slot,
                    base: BaseChoice::Current,
                    ops: vec![SpecOp::Sort {
                        sheet: sheet.clone(),
                        range: sort_range,
                        columns: vec![SortColumn {
                            column: sort_column,
                            direction: sort_direction,
                        }],
                        heading_row: (step + slot as usize) % 4 == 0,
                    }],
                },
                2,
            );
            let free_sheet = SHEET_POOL
                .iter()
                .find(|candidate| !book.has_sheet_ci(candidate))
                .map(|s| (*s).to_owned());
            if let Some(free) = &free_sheet {
                let index = ((step + slot as usize) % (book.sheets.len() + 1)) as u32;
                weight(
                    SyncAction::Edit {
                        client: client_num,
                        slot,
                        base: BaseChoice::Current,
                        ops: vec![SpecOp::AddSheet {
                            name: free.clone(),
                            index: Some(index),
                        }],
                    },
                    2,
                );
                weight(
                    SyncAction::Edit {
                        client: client_text,
                        slot,
                        base: BaseChoice::Current,
                        ops: vec![SpecOp::RenameSheet {
                            sheet: sheet.clone(),
                            to: free.clone(),
                        }],
                    },
                    2,
                );
            }
            if book.sheets.len() >= 2 {
                let from_idx = (step + slot as usize) % book.sheets.len();
                let target = (step + slot as usize + 1) % book.sheets.len();
                weight(
                    SyncAction::Edit {
                        client: client_num,
                        slot,
                        base: BaseChoice::Current,
                        ops: vec![SpecOp::MoveSheet {
                            sheet: book.sheets[from_idx].name.clone(),
                            index: target as u32,
                        }],
                    },
                    1,
                );
                weight(
                    SyncAction::Edit {
                        client: client_text,
                        slot,
                        base: BaseChoice::Current,
                        ops: vec![SpecOp::DeleteSheet {
                            sheet: book.sheets[from_idx].name.clone(),
                        }],
                    },
                    1,
                );
            }
            weight(
                SyncAction::InvalidAtomic {
                    client: client_num,
                    slot,
                    base: BaseChoice::Current,
                },
                2,
            );
            weight(
                SyncAction::Create {
                    client: client_clear,
                    slot,
                },
                1,
            );
            for to in 0..PATH_COUNT as u8 {
                if to == slot {
                    continue;
                }
                weight(
                    SyncAction::RenameFile {
                        client: client_text,
                        from: slot,
                        to,
                        base: OptBaseChoice::None,
                    },
                    1,
                );
                weight(
                    SyncAction::RenameFile {
                        client: client_num,
                        from: slot,
                        to,
                        base: OptBaseChoice::Current,
                    },
                    1,
                );
                if history_len > 1 {
                    weight(
                        SyncAction::RenameFile {
                            client: client_clear,
                            from: slot,
                            to,
                            base: OptBaseChoice::Earlier { back: 1 },
                        },
                        1,
                    );
                }
            }
            weight(
                SyncAction::DeleteFile {
                    client: client_clear,
                    slot,
                },
                1,
            );
            weight(
                SyncAction::OutsideEdit {
                    slot,
                    rename_mode: false,
                },
                2,
            );
            weight(
                SyncAction::OutsideEdit {
                    slot,
                    rename_mode: true,
                },
                2,
            );
        }
        let open_paths: Vec<&String> = app.model.books.keys().collect();
        for stored in app
            .stored_batches
            .iter()
            .rev()
            .filter(|b| open_paths.contains(&&b.path))
            .take(4)
        {
            weight(
                SyncAction::Reverse {
                    client: ((step as u64 + stored.id) % CLIENT_COUNT as u64) as u8,
                    batch_id: stored.id,
                },
                2,
            );
        }
        out
    }

    fn act(&self, w: &mut World<'_, Self::State>, action: Self::Action) -> Result<(), Failure> {
        let _ = w.send("sync", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Self::State>) -> Result<(), Failure> {
        let snap_val = w
            .snapshot("sync")
            .ok_or_else(|| Failure::assert("missing-snapshot", "missing sync snapshot"))?;
        let snap: SyncSnapshot = serde_json::from_value(snap_val.clone())
            .map_err(|e| Failure::assert("decode-snapshot", e.to_string()))?;

        if !snap.reply_errors.is_empty() {
            return Err(Failure::assert(
                "replies-match-model",
                snap.reply_errors.join("; "),
            ));
        }
        if !snap.reconcile_errors.is_empty() {
            return Err(Failure::assert(
                "model-matches-actual",
                snap.reconcile_errors.join("; "),
            ));
        }
        if snap.disk_parse_error.is_some() {
            return Err(Failure::assert(
                "disk-parses",
                snap.disk_parse_error.unwrap_or_default(),
            ));
        }
        if !snap.disk_roundtrip_errors.is_empty() {
            return Err(Failure::assert(
                "disk-roundtrips",
                snap.disk_roundtrip_errors.join("; "),
            ));
        }
        if let Some(first) = snap.client_books.first().and_then(|b| b.clone()) {
            for (idx, client_books) in snap.client_books.iter().enumerate() {
                match client_books {
                    None => {
                        return Err(Failure::assert(
                            "clients-agree-server",
                            format!(
                                "client {idx} error: {:?}",
                                snap.client_errors.get(idx).cloned().flatten()
                            ),
                        ));
                    }
                    Some(books) => {
                        if books != &first {
                            return Err(Failure::assert(
                                "clients-agree-server",
                                format!("client {idx} books differ from client 0"),
                            ));
                        }
                    }
                }
            }
            if first != snap.disk_books {
                return Err(Failure::assert(
                    "disk-matches-clients",
                    format!(
                        "disk books {} differ from clients {}",
                        serde_json::to_string(&snap.disk_books).unwrap_or_default(),
                        serde_json::to_string(&first).unwrap_or_default()
                    ),
                ));
            }
            if snap.model_books != first {
                return Err(Failure::assert(
                    "model-matches-actual",
                    "model books differ from client reads",
                ));
            }
        } else {
            return Err(Failure::assert(
                "clients-agree-server",
                "client 0 had no books",
            ));
        }
        let first_revs = snap.client_revs.first().and_then(|r| r.as_ref().ok());
        if let Some(first_revs) = first_revs {
            for (idx, revs) in snap.client_revs.iter().enumerate() {
                match revs {
                    Ok(map) if map == first_revs => {}
                    _ => {
                        return Err(Failure::assert(
                            "clients-agree-server",
                            format!("client {idx} revisions differ from client 0"),
                        ));
                    }
                }
            }
        }
        if !snap.display_errors.is_empty() {
            return Err(Failure::assert(
                "cells-display-match",
                snap.display_errors.join("; "),
            ));
        }
        if !snap.event_errors.is_empty() {
            return Err(Failure::assert(
                "events-led-to-final-revision",
                snap.event_errors.join("; "),
            ));
        }
        if !snap.search_errors.is_empty() {
            return Err(Failure::assert(
                "search-matches-model",
                snap.search_errors.join("; "),
            ));
        }
        if !snap.trash_errors.is_empty() {
            return Err(Failure::assert(
                "trash-matches-deletions",
                snap.trash_errors.join("; "),
            ));
        }
        if !snap.refused_errors.is_empty() {
            return Err(Failure::assert(
                "refused-batch-changes-nothing",
                snap.refused_errors.join("; "),
            ));
        }
        if !snap.undo_errors.is_empty() {
            return Err(Failure::assert(
                "undo-redo-bytes",
                snap.undo_errors.join("; "),
            ));
        }
        Ok(())
    }
}
