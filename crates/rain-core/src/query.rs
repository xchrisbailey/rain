//! Live embedded block specs and Page query types for ```rain-sheet and ```rain-query blocks.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::{FolderPath, SpreadsheetPath};
use crate::markdown::normalize_tag;
use crate::spreadsheet::CellRange;

/// Default maximum number of rows returned by a Page query.
pub const DEFAULT_QUERY_LIMIT: usize = 50;
/// Largest number of rows a Page query may request.
pub const MAX_QUERY_LIMIT: usize = 200;

/// Comparison operator for a frontmatter property filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    /// Exact (trimmed, case-insensitive) equality.
    Eq,
    /// Exact (trimmed, case-insensitive) inequality.
    NotEq,
    /// Case-insensitive substring match.
    Contains,
}

/// Summary aggregation applied to a property column in a Database View or query embed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollupOp {
    /// Counts rows with a non-empty value.
    Count,
    /// Sums numeric values.
    Sum,
    /// Averages numeric values.
    Avg,
    /// Minimum numeric value.
    Min,
    /// Maximum numeric value.
    Max,
}

impl RollupOp {
    /// Parses a case-insensitive rollup operation name.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "count" => Some(Self::Count),
            "sum" => Some(Self::Sum),
            "avg" => Some(Self::Avg),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    /// Snake-case serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Avg => "avg",
            Self::Min => "min",
            Self::Max => "max",
        }
    }

    /// Compact uppercase label for summary chips.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Count => "COUNT",
            Self::Sum => "SUM",
            Self::Avg => "AVG",
            Self::Min => "MIN",
            Self::Max => "MAX",
        }
    }

    /// Cycles `None -> Count -> Sum -> Avg -> Min -> Max -> None`.
    #[must_use]
    pub const fn next(current: Option<Self>) -> Option<Self> {
        match current {
            None => Some(Self::Count),
            Some(Self::Count) => Some(Self::Sum),
            Some(Self::Sum) => Some(Self::Avg),
            Some(Self::Avg) => Some(Self::Min),
            Some(Self::Min) => Some(Self::Max),
            Some(Self::Max) => None,
        }
    }
}

/// One `where` clause matching a frontmatter property (or built-in field).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyFilter {
    /// Property key (matched case-insensitively).
    pub key: String,
    /// Comparison operator.
    pub op: FilterOp,
    /// Value to compare against.
    pub value: String,
}

/// Structured query over Vault Pages, used by `POST /v1/query` and ```rain-query blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageQuery {
    /// Optional folder prefix filter (for example `Work` or `Work/Projects`).
    pub folder: Option<String>,
    /// Optional normalized lowercase tag filter.
    pub tag: Option<String>,
    /// Property filters combined with logical AND.
    pub filters: Vec<PropertyFilter>,
    /// Additional frontmatter property columns to project in each row.
    pub columns: Vec<String>,
    /// Sort key: `title`, `updated`, `created`, or any frontmatter property key.
    pub sort_by: Option<String>,
    /// Sort descending when `true` (default ascending).
    pub sort_desc: bool,
    /// Maximum number of rows to return (clamped to `1..=200`, default `50`).
    pub limit: Option<usize>,
    /// Optional summary rollups keyed by frontmatter property column.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rollups: BTreeMap<String, RollupOp>,
}

impl PageQuery {
    /// Returns the effective row limit, applying the default and bounds clamp.
    #[must_use]
    pub fn effective_limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_QUERY_LIMIT)
            .clamp(1, MAX_QUERY_LIMIT)
    }
}

/// One matching Page projected by a Page query.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageQueryRow {
    /// Vault-relative page path.
    pub path: crate::domain::PagePath,
    /// Derived page title.
    pub title: String,
    /// Parent folder relative to the vault root, if any.
    pub folder: Option<String>,
    /// Sorted page tags.
    pub tags: Vec<String>,
    /// Last updated timestamp from frontmatter, or empty when absent.
    pub updated_at: String,
    /// Requested `columns` values plus scalar frontmatter `extra` values.
    pub properties: BTreeMap<String, String>,
}

/// Presentation layout for a saved database view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedViewLayout {
    /// Tabular rows with frontmatter property columns.
    #[default]
    Table,
    /// Kanban columns grouped by a frontmatter property.
    Board,
}

/// Persisted workspace database view over Page frontmatter, stored in `.rain/views.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedView {
    /// Stable slug or UUID identifying the view.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Table or Kanban Board presentation.
    pub layout: SavedViewLayout,
    /// Optional folder prefix filter.
    pub folder: Option<String>,
    /// Optional normalized lowercase tag filter.
    pub tag: Option<String>,
    /// Frontmatter property keys displayed as columns in Table view.
    pub columns: Vec<String>,
    /// Frontmatter property key used for Kanban columns in Board view.
    pub group_by: String,
    /// Sort key: `title`, `updated`, `created`, or any frontmatter property key.
    pub sort_by: Option<String>,
    /// Sort descending when `true` (default ascending).
    pub sort_desc: bool,
    /// Optional summary rollups keyed by frontmatter property column.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rollups: BTreeMap<String, RollupOp>,
}

impl Default for SavedView {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            layout: SavedViewLayout::Table,
            folder: None,
            tag: None,
            columns: Vec::new(),
            group_by: "status".to_owned(),
            sort_by: None,
            sort_desc: false,
            rollups: BTreeMap::new(),
        }
    }
}

impl SavedView {
    /// Builds the underlying [`PageQuery`], projecting `columns` and `group_by`.
    #[must_use]
    pub fn to_page_query(&self) -> PageQuery {
        let mut columns: Vec<String> = Vec::new();
        for column in &self.columns {
            let name = column.trim();
            if !name.is_empty()
                && !columns
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                columns.push(name.to_owned());
            }
        }
        let group = self.group_by.trim();
        if !group.is_empty()
            && !columns
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(group))
        {
            columns.push(group.to_owned());
        }
        let folder = self
            .folder
            .as_deref()
            .map(str::trim)
            .filter(|folder| !folder.is_empty())
            .map(str::to_owned);
        let tag = self
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned);
        let sort_by = self
            .sort_by
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned);
        PageQuery {
            folder,
            tag,
            filters: Vec::new(),
            columns,
            sort_by,
            sort_desc: self.sort_desc,
            limit: Some(MAX_QUERY_LIMIT),
            rollups: self.rollups.clone(),
        }
    }
}

/// Parsed ```rain-sheet embedded block specification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RainSheetEmbedSpec {
    /// Validated vault-relative Spreadsheet path.
    pub path: SpreadsheetPath,
    /// Optional Sheet name (defaults to the first Sheet).
    pub sheet: Option<String>,
    /// Optional A1 range (defaults to `A1:F12`).
    pub range: Option<String>,
}

/// Parses a ```rain-sheet block body into a validated embed spec.
pub fn parse_rain_sheet_spec(raw: &str) -> Result<RainSheetEmbedSpec, String> {
    let mut path: Option<SpreadsheetPath> = None;
    let mut sheet: Option<String> = None;
    let mut range: Option<String> = None;

    for (key, value) in parse_key_value_lines(raw)? {
        match key.to_ascii_lowercase().as_str() {
            "path" => {
                let cleaned = unquote(value);
                if cleaned.is_empty() {
                    return Err("rain-sheet 'path' cannot be empty".to_owned());
                }
                let parsed = SpreadsheetPath::normalize_with_extension(cleaned)
                    .map_err(|e| format!("invalid rain-sheet path: {e}"))?;
                path = Some(parsed);
            }
            "sheet" => {
                let cleaned = unquote(value);
                sheet = (!cleaned.is_empty()).then(|| cleaned.to_owned());
            }
            "range" => {
                let cleaned = unquote(value);
                if cleaned.is_empty() {
                    range = None;
                } else {
                    CellRange::parse_a1(cleaned)
                        .map_err(|e| format!("invalid rain-sheet range '{cleaned}': {e}"))?;
                    range = Some(cleaned.to_owned());
                }
            }
            other => {
                return Err(format!("unknown rain-sheet key '{other}'"));
            }
        }
    }

    let path = path.ok_or_else(|| "rain-sheet block requires a 'path'".to_owned())?;
    Ok(RainSheetEmbedSpec { path, sheet, range })
}

/// Parses a ```rain-query block body into a structured PageQuery.
pub fn parse_rain_query_spec(raw: &str) -> Result<PageQuery, String> {
    let mut query = PageQuery::default();

    for (key, value) in parse_key_value_lines(raw)? {
        match key.to_ascii_lowercase().as_str() {
            "folder" => {
                let cleaned = unquote(value).trim().trim_matches('/');
                if cleaned.is_empty() {
                    return Err("rain-query 'folder' cannot be empty".to_owned());
                }
                let folder = FolderPath::new(cleaned)
                    .map_err(|e| format!("invalid rain-query folder: {e}"))?;
                query.folder = Some(folder.as_str().to_owned());
            }
            "tag" => {
                let cleaned = unquote(value);
                let normalized = normalize_tag(cleaned)
                    .ok_or_else(|| format!("invalid rain-query tag '{cleaned}'"))?;
                query.tag = Some(normalized);
            }
            "where" => {
                query.filters.push(parse_where_clause(value)?);
            }
            "columns" => {
                let cleaned = unquote(value);
                let parts: Vec<&str> = if cleaned.contains(',') {
                    cleaned.split(',').collect()
                } else {
                    cleaned.split_whitespace().collect()
                };
                for part in parts {
                    let name = part.trim();
                    if !name.is_empty() && !query.columns.iter().any(|c| c == name) {
                        query.columns.push(name.to_owned());
                    }
                }
            }
            "sort" => {
                let cleaned = unquote(value);
                let mut parts = cleaned.split_whitespace();
                let Some(field) = parts.next() else {
                    return Err("rain-query 'sort' cannot be empty".to_owned());
                };
                let direction = parts.next();
                if parts.next().is_some() {
                    return Err(format!("invalid rain-query sort '{cleaned}'"));
                }
                let sort_by = match field.to_ascii_lowercase().as_str() {
                    "title" => "title".to_owned(),
                    "updated" => "updated".to_owned(),
                    "created" => "created".to_owned(),
                    _ => field.trim().to_owned(),
                };
                if sort_by.is_empty() {
                    return Err("rain-query sort field cannot be empty".to_owned());
                }
                query.sort_desc = match direction.map(str::to_ascii_lowercase).as_deref() {
                    None | Some("asc" | "ascending") => false,
                    Some("desc" | "descending") => true,
                    Some(other) => {
                        return Err(format!(
                            "invalid rain-query sort direction '{other}'; expected asc or desc"
                        ));
                    }
                };
                query.sort_by = Some(sort_by);
            }
            "limit" => {
                let parsed: usize = unquote(value)
                    .parse()
                    .map_err(|_| format!("invalid rain-query limit '{value}'"))?;
                query.limit = Some(parsed.clamp(1, MAX_QUERY_LIMIT));
            }
            "rollup" => {
                let cleaned = unquote(value);
                for part in cleaned.split(',') {
                    let entry = part.trim();
                    if entry.is_empty() {
                        continue;
                    }
                    let Some((column, op_raw)) = entry.split_once('=') else {
                        return Err(format!(
                            "invalid rain-query rollup '{entry}'; expected 'column=op'"
                        ));
                    };
                    let column = column.trim();
                    let op_raw = op_raw.trim();
                    if column.is_empty() || op_raw.is_empty() {
                        continue;
                    }
                    let Some(op) = RollupOp::parse(op_raw) else {
                        return Err(format!(
                            "invalid rain-query rollup op '{op_raw}'; expected count, sum, avg, min, or max"
                        ));
                    };
                    if let Some(existing) = query
                        .rollups
                        .keys()
                        .find(|key| key.eq_ignore_ascii_case(column))
                        .cloned()
                    {
                        query.rollups.remove(&existing);
                    }
                    query.rollups.insert(column.to_owned(), op);
                }
            }
            other => {
                return Err(format!("unknown rain-query key '{other}'"));
            }
        }
    }

    // Canonicalize rollup keys to the matching projected column casing when possible.
    if !query.rollups.is_empty() && !query.columns.is_empty() {
        let mut canonical = BTreeMap::new();
        for (column, op) in std::mem::take(&mut query.rollups) {
            let key = query
                .columns
                .iter()
                .find(|existing| existing.eq_ignore_ascii_case(&column))
                .cloned()
                .unwrap_or(column);
            canonical.insert(key, op);
        }
        query.rollups = canonical;
    }

    Ok(query)
}

/// Computes summary rollup values for the requested columns over a set of query rows.
///
/// Numeric rollups strip leading currency symbols, thousands separators, and trailing
/// percent signs, ignore non-numeric or empty cells, and render `—` when no numeric
/// values exist.
#[must_use]
pub fn compute_rollups(
    rows: &[PageQueryRow],
    rollups: &BTreeMap<String, RollupOp>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (column, op) in rollups {
        let value = match op {
            RollupOp::Count => {
                let count = if column.eq_ignore_ascii_case("title") {
                    rows.len()
                } else {
                    rows.iter()
                        .filter(|row| {
                            row_property_value(row, column)
                                .is_some_and(|value| !value.trim().is_empty())
                        })
                        .count()
                };
                count.to_string()
            }
            RollupOp::Sum | RollupOp::Avg | RollupOp::Min | RollupOp::Max => {
                let mut count = 0usize;
                let mut sum = 0.0_f64;
                let mut min = f64::INFINITY;
                let mut max = f64::NEG_INFINITY;
                for row in rows {
                    let Some(raw) = row_property_value(row, column) else {
                        continue;
                    };
                    let Some(number) = parse_rollup_number(raw) else {
                        continue;
                    };
                    count += 1;
                    sum += number;
                    if number < min {
                        min = number;
                    }
                    if number > max {
                        max = number;
                    }
                }
                if count == 0 {
                    "—".to_owned()
                } else {
                    let computed = match op {
                        RollupOp::Sum => sum,
                        RollupOp::Avg => sum / count as f64,
                        RollupOp::Min => min,
                        RollupOp::Max => max,
                        RollupOp::Count => unreachable!(),
                    };
                    format_rollup_number(computed)
                }
            }
        };
        out.insert(column.clone(), value);
    }
    out
}

/// Formats a rollup number without trailing decimal zeros, at most two decimals.
#[must_use]
pub fn format_rollup_number(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    if rounded == 0.0 {
        return "0".to_owned();
    }
    if (rounded - rounded.round()).abs() < 1e-9 {
        return format!("{:.0}", rounded);
    }
    let mut out = format!("{:.2}", rounded);
    while out.ends_with('0') {
        out.pop();
    }
    if out.ends_with('.') {
        out.pop();
    }
    out
}

fn row_property_value<'a>(row: &'a PageQueryRow, key: &str) -> Option<&'a str> {
    if key.eq_ignore_ascii_case("title") {
        return Some(row.title.as_str());
    }
    if let Some(value) = row.properties.get(key) {
        return Some(value.as_str());
    }
    row.properties
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

fn parse_rollup_number(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let trimmed = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    };
    if trimmed.is_empty() {
        return None;
    }
    let without_currency =
        trimmed.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '$' | '€' | '£'));
    let without_percent = without_currency.trim_end_matches('%').trim();
    let cleaned: String = without_percent.chars().filter(|&ch| ch != ',').collect();
    if cleaned.is_empty() {
        return None;
    }
    let parsed: f64 = cleaned.parse().ok()?;
    parsed.is_finite().then_some(parsed)
}

fn parse_where_clause(raw: &str) -> Result<PropertyFilter, String> {
    let expr = raw.trim();
    if let Some((key, value)) = expr.split_once("!=") {
        return make_filter(key, FilterOp::NotEq, value);
    }
    if let Some((key, value)) = expr.split_once('=') {
        return make_filter(key, FilterOp::Eq, value);
    }
    if let Some((key, value)) = split_contains_clause(expr) {
        return make_filter(key, FilterOp::Contains, value);
    }
    Err(format!(
        "invalid rain-query 'where' clause '{expr}'; expected 'key = value', 'key != value', or 'key contains value'"
    ))
}

fn split_contains_clause(expr: &str) -> Option<(&str, &str)> {
    let lower = expr.to_ascii_lowercase();
    for (idx, _) in lower.match_indices("contains") {
        let before = &expr[..idx];
        let after = &expr[idx + "contains".len()..];
        if before.ends_with(char::is_whitespace) && after.starts_with(char::is_whitespace) {
            let key = before.trim();
            let value = after.trim();
            if !key.is_empty() && !value.is_empty() {
                return Some((key, value));
            }
        }
    }
    None
}

fn make_filter(key: &str, op: FilterOp, value: &str) -> Result<PropertyFilter, String> {
    let key = key.trim();
    let value = unquote(value).trim();
    if key.is_empty() {
        return Err("rain-query 'where' property key cannot be empty".to_owned());
    }
    if value.is_empty() {
        return Err(format!(
            "rain-query 'where' value for '{key}' cannot be empty"
        ));
    }
    Ok(PropertyFilter {
        key: key.to_owned(),
        op,
        value: value.to_owned(),
    })
}

fn parse_key_value_lines(raw: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut lines: Vec<&str> = raw.lines().collect();
    if let Some(first) = lines.iter().position(|line| !line.trim().is_empty()) {
        let first_trimmed = lines[first].trim();
        let is_fence = first_trimmed.starts_with("```") || first_trimmed.starts_with("~~~");
        if is_fence
            && let Some(last) = lines.iter().rposition(|line| !line.trim().is_empty())
            && last > first
        {
            let last_trimmed = lines[last].trim();
            if last_trimmed.starts_with("```") || last_trimmed.starts_with("~~~") {
                lines = lines[first + 1..last].to_vec();
            }
        }
    }

    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(format!("line {}: expected 'key: value'", index + 1));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("line {}: key cannot be empty", index + 1));
        }
        out.push((key, value.trim()));
    }
    Ok(out)
}

fn unquote(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sheet_embed_spec_with_defaults_and_comments() {
        let spec = parse_rain_sheet_spec(
            "# budget embed\npath: Household/Budget\nsheet: Summary\nrange: A1:D8\n",
        )
        .unwrap();
        assert_eq!(spec.path.as_str(), "Household/Budget.sheet");
        assert_eq!(spec.sheet.as_deref(), Some("Summary"));
        assert_eq!(spec.range.as_deref(), Some("A1:D8"));

        let minimal = parse_rain_sheet_spec("path: Budget.sheet\n").unwrap();
        assert_eq!(minimal.path.as_str(), "Budget.sheet");
        assert_eq!(minimal.sheet, None);
        assert_eq!(minimal.range, None);

        assert!(parse_rain_sheet_spec("path: ../Escape.sheet").is_err());
        assert!(parse_rain_sheet_spec("sheet: Summary").is_err());
        assert!(parse_rain_sheet_spec("path: Budget.sheet\nrange: nope").is_err());
        assert!(parse_rain_sheet_spec("path: Budget.sheet\nbogus: 1").is_err());
    }

    #[test]
    fn parses_query_embed_spec() {
        let query = parse_rain_query_spec(
            "tag: Project\nfolder: Work/Active\nwhere: status = active\nwhere: notes != archived\nwhere: title contains rain\ncolumns: status, due\nsort: updated desc\nlimit: 999\n",
        )
        .unwrap();
        assert_eq!(query.tag.as_deref(), Some("project"));
        assert_eq!(query.folder.as_deref(), Some("Work/Active"));
        assert_eq!(
            query.filters,
            vec![
                PropertyFilter {
                    key: "status".into(),
                    op: FilterOp::Eq,
                    value: "active".into(),
                },
                PropertyFilter {
                    key: "notes".into(),
                    op: FilterOp::NotEq,
                    value: "archived".into(),
                },
                PropertyFilter {
                    key: "title".into(),
                    op: FilterOp::Contains,
                    value: "rain".into(),
                },
            ]
        );
        assert_eq!(query.columns, vec!["status", "due"]);
        assert_eq!(query.sort_by.as_deref(), Some("updated"));
        assert!(query.sort_desc);
        assert_eq!(query.limit, Some(200));

        let defaults = parse_rain_query_spec("sort: title asc\nlimit: 0\n").unwrap();
        assert_eq!(defaults.sort_by.as_deref(), Some("title"));
        assert!(!defaults.sort_desc);
        assert_eq!(defaults.limit, Some(1));

        assert!(parse_rain_query_spec("tag: '#bad tag'").is_err());
        assert!(parse_rain_query_spec("folder: ../escape").is_err());
        assert!(parse_rain_query_spec("where: status").is_err());
        assert!(parse_rain_query_spec("sort: title sideways").is_err());
        assert!(parse_rain_query_spec("unknown: 1").is_err());
        assert!(parse_rain_query_spec("limit: many").is_err());
    }

    #[test]
    fn parses_rollup_clauses_case_insensitively() {
        let query = parse_rain_query_spec(
            "columns: Amount, Score, status\nrollup: amount=SUM, score=avg, status=Count\n",
        )
        .unwrap();
        assert_eq!(query.columns, vec!["Amount", "Score", "status"]);
        assert_eq!(query.rollups.get("Amount"), Some(&RollupOp::Sum));
        assert_eq!(query.rollups.get("Score"), Some(&RollupOp::Avg));
        assert_eq!(query.rollups.get("status"), Some(&RollupOp::Count));

        let multi = parse_rain_query_spec("rollup: budget=sum, hours=avg, status=count").unwrap();
        assert_eq!(multi.rollups.len(), 3);
        assert_eq!(multi.rollups.get("budget"), Some(&RollupOp::Sum));
        assert_eq!(multi.rollups.get("hours"), Some(&RollupOp::Avg));
        assert_eq!(multi.rollups.get("status"), Some(&RollupOp::Count));

        // Empty entries are ignored cleanly; invalid ops and missing '=' are errors.
        let sparse = parse_rain_query_spec("rollup: , amount=sum, ").unwrap();
        assert_eq!(sparse.rollups.len(), 1);
        assert!(parse_rain_query_spec("rollup: amount=median").is_err());
        assert!(parse_rain_query_spec("rollup: amount").is_err());
    }

    #[test]
    fn rollup_ops_cycle_and_round_trip_names() {
        let mut current = None;
        let mut seen = Vec::new();
        for _ in 0..6 {
            current = RollupOp::next(current);
            if let Some(op) = current {
                seen.push(op.as_str());
                assert_eq!(RollupOp::parse(op.as_str()), Some(op));
                assert!(!op.label().is_empty());
            }
        }
        assert_eq!(seen, vec!["count", "sum", "avg", "min", "max"]);
        assert_eq!(current, None);
    }

    fn rollup_row(title: &str, properties: &[(&str, &str)]) -> PageQueryRow {
        PageQueryRow {
            path: crate::domain::PagePath::new(format!("{title}.md")).unwrap(),
            title: title.to_owned(),
            folder: None,
            tags: Vec::new(),
            updated_at: String::new(),
            properties: properties
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn computes_numeric_and_count_rollups() {
        let rows = vec![
            rollup_row(
                "Alpha",
                &[
                    ("amount", "$1,200.50"),
                    ("score", "45%"),
                    ("status", "active"),
                    ("note", "n/a"),
                ],
            ),
            rollup_row(
                "Beta",
                &[
                    ("amount", "300"),
                    ("score", "55"),
                    ("status", ""),
                    ("note", "12"),
                ],
            ),
            rollup_row("Gamma", &[("amount", "not a number")]),
        ];
        let ops = BTreeMap::from([
            ("amount".to_owned(), RollupOp::Sum),
            ("status".to_owned(), RollupOp::Count),
            ("title".to_owned(), RollupOp::Count),
            ("score".to_owned(), RollupOp::Avg),
            ("note".to_owned(), RollupOp::Max),
        ]);
        let out = compute_rollups(&rows, &ops);
        assert_eq!(out.get("amount").map(String::as_str), Some("1500.5"));
        assert_eq!(out.get("status").map(String::as_str), Some("1"));
        assert_eq!(out.get("title").map(String::as_str), Some("3"));
        assert_eq!(out.get("score").map(String::as_str), Some("50"));
        assert_eq!(out.get("note").map(String::as_str), Some("12"));

        let avg = compute_rollups(
            &rows,
            &BTreeMap::from([("amount".to_owned(), RollupOp::Avg)]),
        );
        assert_eq!(avg.get("amount").map(String::as_str), Some("750.25"));

        let min = compute_rollups(
            &rows,
            &BTreeMap::from([("amount".to_owned(), RollupOp::Min)]),
        );
        assert_eq!(min.get("amount").map(String::as_str), Some("300"));

        let max = compute_rollups(
            &rows,
            &BTreeMap::from([("amount".to_owned(), RollupOp::Max)]),
        );
        assert_eq!(max.get("amount").map(String::as_str), Some("1200.5"));

        // Empty or fully non-numeric columns render an em dash for numeric rollups.
        let empty_rows: Vec<PageQueryRow> = Vec::new();
        let empty = compute_rollups(
            &empty_rows,
            &BTreeMap::from([("amount".to_owned(), RollupOp::Sum)]),
        );
        assert_eq!(empty.get("amount").map(String::as_str), Some("—"));
        let non_numeric = compute_rollups(
            &[rollup_row("Only", &[("amount", "n/a")])],
            &BTreeMap::from([
                ("amount".to_owned(), RollupOp::Min),
                ("status".to_owned(), RollupOp::Count),
            ]),
        );
        assert_eq!(non_numeric.get("amount").map(String::as_str), Some("—"));
        assert_eq!(non_numeric.get("status").map(String::as_str), Some("0"));
    }
}
