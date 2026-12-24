//! Tidy formatting rules: canonical per-attribute regions without expanding cells.
//!
//! Each format attribute resolves independently (last rule mentioning it wins), so
//! simplification computes the resolved value over the coordinate boundaries of rules
//! for that attribute and emits non-overlapping rectangles of non-default values.
//! Attributes with identical rectangles are combined back into one rule.

use std::collections::BTreeMap;

use super::{
    Alignment, CellFormat, CellRange, CellRef, ColorChoice, FormatRange, FormatRule, MAX_COLUMNS,
    MAX_ROWS,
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
