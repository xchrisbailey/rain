//! Tidy formatting rules: canonical per-attribute regions without expanding cells.
//!
//! Each format attribute resolves independently (last rule mentioning it wins), so
//! simplification computes the resolved value over the coordinate boundaries of rules
//! for that attribute and emits non-overlapping rectangles of non-default values.
//! Attributes with identical rectangles are combined back into one rule.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    Alignment, CellFormat, CellRange, CellRef, ColorChoice, FormatRange, FormatRule, MAX_COLUMNS,
    MAX_ROWS, NamedColor,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    r1: u32,
    r2: u32,
    c1: u32,
    c2: u32,
}

fn target_rect(target: &FormatRange) -> Rect {
    match target {
        FormatRange::Cells(range) => Rect {
            r1: range.start.row,
            r2: range.end.row,
            c1: range.start.column,
            c2: range.end.column,
        },
        FormatRange::Columns { from, to } => Rect {
            r1: 1,
            r2: MAX_ROWS,
            c1: *from,
            c2: *to,
        },
        FormatRange::Rows { from, to } => Rect {
            r1: *from,
            r2: *to,
            c1: 1,
            c2: MAX_COLUMNS,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TargetKey {
    kind: u8,
    r1: u32,
    c1: u32,
    r2: u32,
    c2: u32,
}

fn target_from_rect(rect: Rect) -> (TargetKey, FormatRange) {
    if rect.c1 == 1 && rect.c2 == MAX_COLUMNS {
        if rect.r1 == 1 && rect.r2 == MAX_ROWS {
            let target = FormatRange::Cells(CellRange {
                start: CellRef::new(1, 1),
                end: CellRef::new(MAX_ROWS, MAX_COLUMNS),
            });
            return (
                TargetKey {
                    kind: 2,
                    r1: rect.r1,
                    c1: rect.c1,
                    r2: rect.r2,
                    c2: rect.c2,
                },
                target,
            );
        }
        let target = FormatRange::Rows {
            from: rect.r1,
            to: rect.r2,
        };
        return (
            TargetKey {
                kind: 0,
                r1: rect.r1,
                c1: rect.c1,
                r2: rect.r2,
                c2: rect.c2,
            },
            target,
        );
    }
    if rect.r1 == 1 && rect.r2 == MAX_ROWS {
        let target = FormatRange::Columns {
            from: rect.c1,
            to: rect.c2,
        };
        return (
            TargetKey {
                kind: 1,
                r1: rect.r1,
                c1: rect.c1,
                r2: rect.r2,
                c2: rect.c2,
            },
            target,
        );
    }
    let target = FormatRange::Cells(CellRange {
        start: CellRef::new(rect.r1, rect.c1),
        end: CellRef::new(rect.r2, rect.c2),
    });
    (
        TargetKey {
            kind: 2,
            r1: rect.r1,
            c1: rect.c1,
            r2: rect.r2,
            c2: rect.c2,
        },
        target,
    )
}

struct Boundaries {
    rows: Vec<u32>,
    cols: Vec<u32>,
}

impl Boundaries {
    fn for_rects(rects: &[Rect]) -> Self {
        let mut rows = vec![1, MAX_ROWS + 1];
        let mut cols = vec![1, MAX_COLUMNS + 1];
        for rect in rects {
            rows.push(rect.r1);
            rows.push(rect.r2 + 1);
            cols.push(rect.c1);
            cols.push(rect.c2 + 1);
        }
        rows.sort_unstable();
        rows.dedup();
        cols.sort_unstable();
        cols.dedup();
        Self { rows, cols }
    }

    fn row_span(&self, r1: u32, r2: u32) -> (usize, usize) {
        let first = self.rows.binary_search(&r1).unwrap_or(0);
        let last = self.rows.partition_point(|&edge| edge <= r2);
        (first, last)
    }

    fn col_span(&self, c1: u32, c2: u32) -> (usize, usize) {
        let first = self.cols.binary_search(&c1).unwrap_or(0);
        let last = self.cols.partition_point(|&edge| edge <= c2);
        (first, last)
    }
}

fn regions<T: Clone + PartialEq>(
    rules: &[FormatRule],
    extract: impl Fn(&CellFormat) -> Option<T>,
    default: T,
) -> Vec<(Rect, T)> {
    let mut mentioned: Vec<(Rect, T)> = Vec::new();
    for rule in rules {
        if let Some(value) = extract(&rule.format) {
            mentioned.push((target_rect(&rule.target), value));
        }
    }
    if mentioned.is_empty() {
        return Vec::new();
    }
    let rects: Vec<Rect> = mentioned.iter().map(|(rect, _)| *rect).collect();
    let bounds = Boundaries::for_rects(&rects);
    let row_segments = bounds.rows.len() - 1;
    let col_segments = bounds.cols.len() - 1;
    let mut tiles: Vec<Option<T>> = vec![None; row_segments * col_segments];
    for (rect, value) in &mentioned {
        let (r0, r1) = bounds.row_span(rect.r1, rect.r2);
        let (c0, c1) = bounds.col_span(rect.c1, rect.c2);
        for r in r0..r1 {
            let base = r * col_segments;
            for c in c0..c1 {
                tiles[base + c] = Some(value.clone());
            }
        }
    }
    let mut used = vec![false; row_segments * col_segments];
    let mut out = Vec::new();
    for r in 0..row_segments {
        for c in 0..col_segments {
            let index = r * col_segments + c;
            if used[index] {
                continue;
            }
            let Some(value) = tiles[index].clone() else {
                continue;
            };
            if value == default {
                used[index] = true;
                continue;
            }
            let mut width = 1;
            while c + width < col_segments {
                let next = r * col_segments + c + width;
                if used[next] || tiles[next] != Some(value.clone()) {
                    break;
                }
                width += 1;
            }
            let mut height = 1;
            while r + height < row_segments {
                let base = (r + height) * col_segments + c;
                let matches = (0..width).all(|offset| {
                    let idx = base + offset;
                    !used[idx] && tiles[idx] == Some(value.clone())
                });
                if !matches {
                    break;
                }
                height += 1;
            }
            for dr in 0..height {
                let base = (r + dr) * col_segments + c;
                for dc in 0..width {
                    used[base + dc] = true;
                }
            }
            out.push((
                Rect {
                    r1: bounds.rows[r],
                    r2: bounds.rows[r + height] - 1,
                    c1: bounds.cols[c],
                    c2: bounds.cols[c + width] - 1,
                },
                value,
            ));
        }
    }
    out
}

/// Comparison performed by a plain-text `@condfmt` conditional formatting rule.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CondFormatOp {
    /// Numeric value strictly greater than the operand.
    Gt(f64),
    /// Numeric value strictly less than the operand.
    Lt(f64),
    /// Numeric value greater than or equal to the operand.
    Gte(f64),
    /// Numeric value less than or equal to the operand.
    Lte(f64),
    /// Displayed text equals the operand, trimmed and case-insensitive.
    Eq(String),
    /// Displayed text differs from the operand, trimmed and case-insensitive.
    NotEq(String),
    /// Numeric value is between `min` and `max` inclusive.
    Between {
        /// Lower bound.
        min: f64,
        /// Upper bound.
        max: f64,
    },
    /// Displayed text contains the operand, case-insensitive.
    Contains(String),
    /// Displayed text is not empty after trimming.
    NotEmpty,
}

/// Semantic tone used to tint cells matched by a conditional formatting rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CondFormatTone {
    /// Positive / good.
    Green,
    /// Warning / attention.
    Amber,
    /// Negative / bad.
    Red,
    /// Informational.
    Blue,
    /// Secondary emphasis.
    Violet,
    /// UI accent.
    Accent,
}

impl CondFormatTone {
    /// All tones in canonical order.
    pub const ALL: [Self; 6] = [
        Self::Green,
        Self::Amber,
        Self::Red,
        Self::Blue,
        Self::Violet,
        Self::Accent,
    ];

    /// Returns the plain-text spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Amber => "amber",
            Self::Red => "red",
            Self::Blue => "blue",
            Self::Violet => "violet",
            Self::Accent => "accent",
        }
    }

    /// Parses a plain-text spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "green" => Some(Self::Green),
            "amber" => Some(Self::Amber),
            "red" => Some(Self::Red),
            "blue" => Some(Self::Blue),
            "violet" => Some(Self::Violet),
            "accent" => Some(Self::Accent),
            _ => None,
        }
    }
}

/// One plain-text `@condfmt` rule applied to a cell range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionalFormatRule {
    /// Cell range the rule applies to.
    pub range: CellRange,
    /// Comparison that selects matching cells.
    pub op: CondFormatOp,
    /// Semantic tone used to tint matching cells.
    pub tone: CondFormatTone,
}

impl ConditionalFormatRule {
    /// Returns true when this rule matches a cell with the given evaluated numeric value and displayed text.
    ///
    /// Numeric comparisons require a numeric value; text comparisons trim and ignore
    /// case on the displayed text.
    #[must_use]
    pub fn matches(&self, numeric: Option<f64>, displayed: &str) -> bool {
        let text = displayed.trim();
        match &self.op {
            CondFormatOp::Gt(value) => numeric.is_some_and(|n| n > *value),
            CondFormatOp::Lt(value) => numeric.is_some_and(|n| n < *value),
            CondFormatOp::Gte(value) => numeric.is_some_and(|n| n >= *value),
            CondFormatOp::Lte(value) => numeric.is_some_and(|n| n <= *value),
            CondFormatOp::Between { min, max } => numeric.is_some_and(|n| n >= *min && n <= *max),
            CondFormatOp::Eq(expected) => text.eq_ignore_ascii_case(expected.trim()),
            CondFormatOp::NotEq(expected) => !text.eq_ignore_ascii_case(expected.trim()),
            CondFormatOp::Contains(needle) => {
                text.to_lowercase().contains(&needle.trim().to_lowercase())
            }
            CondFormatOp::NotEmpty => !text.is_empty(),
        }
    }
}

/// Rewrites any rule list into a tidy, non-redundant and deterministic equivalent.
#[must_use]
pub fn simplify_format_rules(rules: &[FormatRule]) -> Vec<FormatRule> {
    if rules.is_empty() {
        return Vec::new();
    }
    let mut entries: BTreeMap<TargetKey, (Rect, CellFormat)> = BTreeMap::new();
    let mut merge = |rect: Rect, apply: &dyn Fn(&mut CellFormat)| {
        let (key, _) = target_from_rect(rect);
        let entry = entries
            .entry(key)
            .or_insert_with(|| (rect, CellFormat::default()));
        apply(&mut entry.1);
    };
    for (rect, value) in regions(rules, |format| format.bold, false) {
        merge(rect, &|format| format.bold = Some(value));
    }
    for (rect, value) in regions(rules, |format| format.italic, false) {
        merge(rect, &|format| format.italic = Some(value));
    }
    for (rect, value) in regions(rules, |format| format.underline, false) {
        merge(rect, &|format| format.underline = Some(value));
    }
    for (rect, value) in regions(rules, |format| format.strike, false) {
        merge(rect, &|format| format.strike = Some(value));
    }
    for (rect, value) in regions(rules, |format| format.align, Alignment::Auto) {
        merge(rect, &|format| format.align = Some(value));
    }
    for (rect, choice) in regions(
        rules,
        |format| {
            format.text.map(|choice| match choice {
                ColorChoice::Auto => None,
                ColorChoice::Named(color) => Some(color),
            })
        },
        None,
    ) {
        merge(rect, &|format| {
            format.text = Some(match choice {
                Some(color) => ColorChoice::Named(color),
                None => ColorChoice::Auto,
            });
        });
    }
    for (rect, choice) in regions(
        rules,
        |format| {
            format.fill.map(|choice| match choice {
                ColorChoice::Auto => None,
                ColorChoice::Named(color) => Some(color),
            })
        },
        None,
    ) {
        merge(rect, &|format| {
            format.fill = Some(match choice {
                Some(color) => ColorChoice::Named(color),
                None => ColorChoice::Auto,
            });
        });
    }
    for (rect, number_format) in regions(
        rules,
        |format| {
            format.number_format.as_ref().map(|raw| {
                if raw.is_empty() {
                    None
                } else {
                    Some(raw.clone())
                }
            })
        },
        None,
    ) {
        let Some(number_format) = number_format else {
            continue;
        };
        merge(rect, &|format| {
            format.number_format = Some(number_format.clone());
        });
    }
    let mut out = Vec::with_capacity(entries.len());
    for (_, (rect, format)) in entries {
        if format.is_empty() {
            continue;
        }
        let (_, target) = target_from_rect(rect);
        out.push(FormatRule { target, format });
    }
    out
}

fn rect_contains(rect: Rect, r: u32, c: u32) -> bool {
    r >= rect.r1 && r <= rect.r2 && c >= rect.c1 && c <= rect.c2
}

fn resolved_at<T: Clone>(regions: &[(Rect, T)], default: &T, r: u32, c: u32) -> T {
    for (rect, value) in regions {
        if rect_contains(*rect, r, c) {
            return value.clone();
        }
    }
    default.clone()
}

fn restore_attribute<T: Clone + PartialEq>(
    before: &[FormatRule],
    after: &[FormatRule],
    current: &[FormatRule],
    changes: &mut Vec<FormatRule>,
    extract: impl Fn(&CellFormat) -> Option<T>,
    default: T,
    apply: impl Fn(&mut CellFormat, T),
) {
    let before_regions = regions(before, &extract, default.clone());
    let after_regions = regions(after, &extract, default.clone());
    let current_regions = regions(current, &extract, default.clone());
    let mut rects: Vec<Rect> = Vec::new();
    for list in [&before_regions, &after_regions, &current_regions] {
        for (rect, _) in list.iter() {
            rects.push(*rect);
        }
    }
    if rects.is_empty() {
        return;
    }
    let bounds = Boundaries::for_rects(&rects);
    for r in 0..bounds.rows.len().saturating_sub(1) {
        for c in 0..bounds.cols.len().saturating_sub(1) {
            let sample_r = bounds.rows[r];
            let sample_c = bounds.cols[c];
            let before_value = resolved_at(&before_regions, &default, sample_r, sample_c);
            let after_value = resolved_at(&after_regions, &default, sample_r, sample_c);
            let current_value = resolved_at(&current_regions, &default, sample_r, sample_c);
            let desired = if current_value == after_value {
                before_value
            } else {
                current_value.clone()
            };
            if desired == current_value {
                continue;
            }
            let mut format = CellFormat::default();
            apply(&mut format, desired);
            changes.push(FormatRule {
                target: FormatRange::Cells(CellRange {
                    start: CellRef::new(bounds.rows[r], bounds.cols[c]),
                    end: CellRef::new(
                        bounds.rows[r + 1].saturating_sub(1),
                        bounds.cols[c + 1].saturating_sub(1),
                    ),
                }),
                format,
            });
        }
    }
}

/// Restores formatting changed by an edit while keeping formatting changed
/// later: on tiles where the current format still equals the format right
/// after the edit, the earlier format returns; elsewhere the current wins.
#[must_use]
pub fn restored_formats(
    before: &[FormatRule],
    after: &[FormatRule],
    current: &[FormatRule],
) -> Vec<FormatRule> {
    if current == after {
        return before.to_vec();
    }
    let mut changes = current.to_vec();
    restore_attribute(
        before,
        after,
        current,
        &mut changes,
        |format| format.bold,
        false,
        |target, value| target.bold = Some(value),
    );
    restore_attribute(
        before,
        after,
        current,
        &mut changes,
        |format| format.italic,
        false,
        |target, value| target.italic = Some(value),
    );
    restore_attribute(
        before,
        after,
        current,
        &mut changes,
        |format| format.underline,
        false,
        |target, value| target.underline = Some(value),
    );
    restore_attribute(
        before,
        after,
        current,
        &mut changes,
        |format| format.strike,
        false,
        |target, value| target.strike = Some(value),
    );
    restore_attribute(
        before,
        after,
        current,
        &mut changes,
        |format| format.align,
        Alignment::Auto,
        |target, value| target.align = Some(value),
    );
    restore_attribute::<Option<NamedColor>>(
        before,
        after,
        current,
        &mut changes,
        |format| {
            format.text.map(|choice| match choice {
                ColorChoice::Named(color) => Some(color),
                ColorChoice::Auto => None,
            })
        },
        None,
        |target, value| {
            target.text = Some(match value {
                Some(color) => ColorChoice::Named(color),
                None => ColorChoice::Auto,
            });
        },
    );
    restore_attribute::<Option<NamedColor>>(
        before,
        after,
        current,
        &mut changes,
        |format| {
            format.fill.map(|choice| match choice {
                ColorChoice::Named(color) => Some(color),
                ColorChoice::Auto => None,
            })
        },
        None,
        |target, value| {
            target.fill = Some(match value {
                Some(color) => ColorChoice::Named(color),
                None => ColorChoice::Auto,
            });
        },
    );
    restore_attribute::<String>(
        before,
        after,
        current,
        &mut changes,
        |format| format.number_format.clone(),
        String::new(),
        |target, value| {
            target.number_format = Some(value);
        },
    );
    simplify_format_rules(&changes)
}

/// Applies one format rule and simplifies the result.
#[must_use]
pub fn apply_format_rule(
    rules: &[FormatRule],
    target: &FormatRange,
    format: &CellFormat,
) -> Vec<FormatRule> {
    let mut next = Vec::with_capacity(rules.len() + 1);
    next.extend_from_slice(rules);
    next.push(FormatRule {
        target: target.clone(),
        format: format.clone(),
    });
    simplify_format_rules(&next)
}

/// Helper to make a whole-Sheet format target.
#[must_use]
pub fn whole_sheet_target() -> FormatRange {
    FormatRange::Cells(CellRange {
        start: CellRef::new(1, 1),
        end: CellRef::new(MAX_ROWS, MAX_COLUMNS),
    })
}
