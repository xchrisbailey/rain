//! Indexed format-rule lookup prepared when a Spreadsheet overview arrives.

use std::collections::{BinaryHeap, HashMap};

use rain_core::{
    CellFormat, CellRange, CellRef, FormatRange, FormatRule, MAX_COLUMNS, MAX_ROWS,
    ResolvedCellFormat, resolve_format,
};

const ATTR_COUNT: usize = 8;
const ROWS_POWER: u32 = 1 << 20;
const MAX_ROWS_U32: u32 = MAX_ROWS;

#[derive(Clone, Copy)]
struct Entry {
    c1: u32,
    c2: u32,
    rule: u32,
    attrs: u8,
}

struct NodeData {
    endpoints: Vec<u32>,
    max_rules: Vec<[u32; ATTR_COUNT]>,
}

impl NodeData {
    fn build(mut entries: Vec<Entry>, max_columns: u32) -> Self {
        if entries.is_empty() {
            return Self {
                endpoints: Vec::new(),
                max_rules: Vec::new(),
            };
        }
        entries.sort_unstable_by_key(|entry| entry.c1);
        let mut endpoints = Vec::with_capacity(entries.len() * 2);
        for entry in &entries {
            endpoints.push(entry.c1);
            endpoints.push(entry.c2.saturating_add(1).min(max_columns + 1));
        }
        endpoints.sort_unstable();
        endpoints.dedup();
        let segments = endpoints.len().saturating_sub(1);
        let mut max_rules = vec![[0u32; ATTR_COUNT]; segments];
        let mut heaps: [BinaryHeap<(u32, u32)>; ATTR_COUNT] = Default::default();
        let mut next_entry = 0usize;
        for segment in 0..segments {
            let start = endpoints[segment];
            while next_entry < entries.len() && entries[next_entry].c1 <= start {
                let entry = entries[next_entry];
                for (attr, heap) in heaps.iter_mut().enumerate() {
                    if entry.attrs & (1 << attr) != 0 {
                        heap.push((entry.rule, entry.c2));
                    }
                }
                next_entry += 1;
            }
            for (attr, heap) in heaps.iter_mut().enumerate() {
                while heap.peek().is_some_and(|&(_, end)| end < start) {
                    heap.pop();
                }
                if let Some(&(rule, _)) = heap.peek() {
                    max_rules[segment][attr] = rule;
                }
            }
        }
        Self {
            endpoints,
            max_rules,
        }
    }

    fn query(&self, col: u32) -> [u32; ATTR_COUNT] {
        if self.endpoints.is_empty() {
            return [0; ATTR_COUNT];
        }
        let pos = self.endpoints.partition_point(|&edge| edge <= col);
        if pos == 0 || pos >= self.endpoints.len() {
            return [0; ATTR_COUNT];
        }
        self.max_rules
            .get(pos - 1)
            .copied()
            .unwrap_or([0; ATTR_COUNT])
    }
}

/// Pre-indexed format rules with the same last-rule-wins result as [`resolve_format`].
#[derive(Default)]
pub struct PreparedFormats {
    rules: Vec<FormatRule>,
    nodes: HashMap<u32, NodeData>,
}

fn attr_mask(format: &CellFormat) -> u8 {
    let mut mask = 0u8;
    if format.bold.is_some() {
        mask |= 1 << 0;
    }
    if format.italic.is_some() {
        mask |= 1 << 1;
    }
    if format.underline.is_some() {
        mask |= 1 << 2;
    }
    if format.strike.is_some() {
        mask |= 1 << 3;
    }
    if format.align.is_some() {
        mask |= 1 << 4;
    }
    if format.text.is_some() {
        mask |= 1 << 5;
    }
    if format.fill.is_some() {
        mask |= 1 << 6;
    }
    if format.number_format.is_some() {
        mask |= 1 << 7;
    }
    mask
}

fn target_rect(target: &FormatRange) -> (u32, u32, u32, u32) {
    match target {
        FormatRange::Cells(CellRange { start, end }) => {
            (start.row, end.row, start.column, end.column)
        }
        FormatRange::Columns { from, to } => (1, MAX_ROWS_U32, *from, *to),
        FormatRange::Rows { from, to } => (*from, *to, 1, MAX_COLUMNS),
    }
}

impl PreparedFormats {
    #[must_use]
    pub fn new(rules: &[FormatRule]) -> Self {
        let mut entries_by_node: HashMap<u32, Vec<Entry>> = HashMap::new();
        for (index, rule) in rules.iter().enumerate() {
            let attrs = attr_mask(&rule.format);
            if attrs == 0 {
                continue;
            }
            let (r1, r2, c1, c2) = target_rect(&rule.target);
            let rule_index = (index + 1) as u32;
            let mut left = (r1 - 1) + ROWS_POWER;
            let mut right = (r2 - 1) + ROWS_POWER;
            while left <= right {
                if left & 1 == 1 {
                    entries_by_node.entry(left).or_default().push(Entry {
                        c1,
                        c2,
                        rule: rule_index,
                        attrs,
                    });
                    left += 1;
                }
                if right & 1 == 0 {
                    entries_by_node.entry(right).or_default().push(Entry {
                        c1,
                        c2,
                        rule: rule_index,
                        attrs,
                    });
                    right -= 1;
                }
                left >>= 1;
                right >>= 1;
            }
        }
        let nodes = entries_by_node
            .into_iter()
            .map(|(node, entries)| (node, NodeData::build(entries, MAX_COLUMNS)))
            .collect();
        Self {
            rules: rules.to_vec(),
            nodes,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[must_use]
    pub fn resolve(&self, cell: CellRef) -> ResolvedCellFormat {
        if self.nodes.is_empty() {
            return ResolvedCellFormat::default();
        }
        let mut best = [0u32; ATTR_COUNT];
        let mut node = (cell.row - 1) + ROWS_POWER;
        while node >= 1 {
            if let Some(data) = self.nodes.get(&node) {
                let found = data.query(cell.column);
                for attr in 0..ATTR_COUNT {
                    best[attr] = best[attr].max(found[attr]);
                }
            }
            node >>= 1;
        }
        let mut resolved = ResolvedCellFormat::default();
        for (attr, &rule_index) in best.iter().enumerate() {
            if rule_index == 0 {
                continue;
            }
            let Some(rule) = self.rules.get((rule_index - 1) as usize) else {
                continue;
            };
            match attr {
                0 => {
                    if let Some(value) = rule.format.bold {
                        resolved.bold = value;
                    }
                }
                1 => {
                    if let Some(value) = rule.format.italic {
                        resolved.italic = value;
                    }
                }
                2 => {
                    if let Some(value) = rule.format.underline {
                        resolved.underline = value;
                    }
                }
                3 => {
                    if let Some(value) = rule.format.strike {
                        resolved.strike = value;
                    }
                }
                4 => {
                    if let Some(value) = rule.format.align {
                        resolved.align = value;
                    }
                }
                5 => {
                    if let Some(choice) = rule.format.text {
                        resolved.text = match choice {
                            rain_core::ColorChoice::Auto => None,
                            rain_core::ColorChoice::Named(color) => Some(color),
                        };
                    }
                }
                6 => {
                    if let Some(choice) = rule.format.fill {
                        resolved.fill = match choice {
                            rain_core::ColorChoice::Auto => None,
                            rain_core::ColorChoice::Named(color) => Some(color),
                        };
                    }
                }
                7 => {
                    if let Some(number_format) = &rule.format.number_format {
                        resolved.number_format = if number_format.is_empty() {
                            None
                        } else {
                            Some(number_format.clone())
                        };
                    }
                }
                _ => {}
            }
        }
        resolved
    }

    /// Convenience for tests and fallback checks.
    #[must_use]
    pub fn matches_reference(&self, rules: &[FormatRule], cell: CellRef) -> bool {
        self.resolve(cell) == resolve_format(rules, cell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rain_core::{Alignment, CellFormat, CellRange, ColorChoice, NamedColor};

    fn rule(target: FormatRange, format: CellFormat) -> FormatRule {
        FormatRule { target, format }
    }

    #[test]
    fn indexed_rules_match_reference_resolution_including_overrides() {
        let rules = vec![
            rule(
                FormatRange::Columns { from: 1, to: 4 },
                CellFormat {
                    bold: Some(true),
                    fill: Some(ColorChoice::Named(NamedColor::Blue)),
                    ..CellFormat::default()
                },
            ),
            rule(
                FormatRange::Rows { from: 2, to: 5 },
                CellFormat {
                    italic: Some(true),
                    fill: Some(ColorChoice::Auto),
                    align: Some(Alignment::Center),
                    ..CellFormat::default()
                },
            ),
            rule(
                FormatRange::Cells(CellRange::parse_a1("B2:C3").unwrap()),
                CellFormat {
                    number_format: Some("0.00".to_owned()),
                    ..CellFormat::default()
                },
            ),
            rule(
                FormatRange::Cells(CellRange::parse_a1("C3").unwrap()),
                CellFormat {
                    bold: Some(false),
                    underline: Some(true),
                    strike: Some(true),
                    text: Some(ColorChoice::Named(NamedColor::Rose)),
                    ..CellFormat::default()
                },
            ),
            rule(
                FormatRange::Cells(CellRange::parse_a1("A1:XFD1048576").unwrap()),
                CellFormat {
                    number_format: Some("general".to_owned()),
                    ..CellFormat::default()
                },
            ),
        ];
        let prepared = PreparedFormats::new(&rules);
        for row in [1u32, 2, 3, 4, 5, 6, 100] {
            for col in [1u32, 2, 3, 4, 5, 10] {
                let cell = CellRef::new(row, col);
                assert_eq!(
                    prepared.resolve(cell),
                    resolve_format(&rules, cell),
                    "cell {cell}"
                );
            }
        }
    }

    #[test]
    fn thousands_of_rules_prepare_and_resolve() {
        let rules: Vec<FormatRule> = (0..3000u32)
            .map(|index| {
                let row = index % 1000 + 1;
                let col = index % 50 + 1;
                rule(
                    FormatRange::Cells(CellRange::single(CellRef::new(row, col))),
                    CellFormat {
                        bold: Some(index % 2 == 0),
                        fill: Some(ColorChoice::Named(NamedColor::Grey)),
                        ..CellFormat::default()
                    },
                )
            })
            .collect();
        let prepared = PreparedFormats::new(&rules);
        for cell in [
            CellRef::new(1, 1),
            CellRef::new(500, 25),
            CellRef::new(999, 50),
            CellRef::new(1001, 2),
        ] {
            assert_eq!(prepared.resolve(cell), resolve_format(&rules, cell));
        }
    }
}
