//! Pure rules for picking formula references, bracket repair and reference outlines.

use std::collections::HashMap;
use std::ops::Range;

use rain_core::{
    CellRange, CellRef, FormulaReference, NamedColor, ReferenceCell, ReferenceKind,
    formula_references, quote_sheet_name,
};

use crate::spreadsheet_edit::{DecimalMark, SheetRegion};

/// A reference text edit: the new formula text and the caret position after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEditOutcome {
    pub text: String,
    pub caret: usize,
}

/// Result of adding missing closing brackets to a formula.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BracketCompletion {
    Complete,
    Repaired { text: String, added: usize },
    Unrepairable,
}

/// One outlined reference target with all its occurrences in the formula text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormulaOutline {
    /// First-seen index among all references in the formula.
    pub ordinal: usize,
    /// Palette slot (ordinal modulo the six named reference colours).
    pub color_index: usize,
    /// Target Sheet name as written in the reference or the edit Sheet when omitted.
    pub sheet: String,
    /// Bounding cells on the target Sheet.
    pub range: CellRange,
    /// Byte ranges of every occurrence of this target in the formula text.
    pub occurrences: Vec<Range<usize>>,
}

const REFERENCE_COLOURS: [NamedColor; 6] = [
    NamedColor::Blue,
    NamedColor::Rose,
    NamedColor::Green,
    NamedColor::Amber,
    NamedColor::Violet,
    NamedColor::Grey,
];

/// Named colour for an outline colour slot, readable in every theme.
#[must_use]
pub const fn reference_named_color(color_index: usize) -> NamedColor {
    REFERENCE_COLOURS[color_index % REFERENCE_COLOURS.len()]
}

fn clamp_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Returns the caret position when a new reference may be inserted there.
///
/// A formula reference starts after =, an operator, a comma or semicolon, an opening
/// bracket, or a range colon. Text inside double-quoted strings or single-quoted Sheet
/// names never accepts an insertion.
#[must_use]
pub fn may_insert_reference(text: &str, caret: usize) -> Option<usize> {
    if !text.starts_with('=') {
        return None;
    }
    let caret = clamp_boundary(text, caret);
    if caret == 0 {
        return None;
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_sheet = false;
    let mut last: Option<char> = None;
    while i < chars.len() && chars[i].0 < caret {
        let (_, ch) = chars[i];
        if in_string {
            if ch == '"' {
                if chars.get(i + 1).is_some_and(|(_, next)| *next == '"') {
                    i += 2;
                    continue;
                }
                in_string = false;
                last = Some('"');
            }
            i += 1;
            continue;
        }
        if in_sheet {
            if ch == '\'' {
                if chars.get(i + 1).is_some_and(|(_, next)| *next == '\'') {
                    i += 2;
                    continue;
                }
                in_sheet = false;
                last = Some('\'');
            }
            i += 1;
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                last = Some('"');
            }
            '\'' => {
                in_sheet = true;
                last = Some('\'');
            }
            c if c.is_whitespace() => {}
            c => last = Some(c),
        }
        i += 1;
    }
    if in_string || in_sheet {
        return None;
    }
    let last = last?;
    if matches!(
        last,
        '=' | '+' | '-' | '*' | '/' | '^' | '&' | '<' | '>' | ',' | ';' | '(' | '{' | '[' | ':'
    ) {
        Some(caret)
    } else {
        None
    }
}

/// The reference that a caret immediately after it would replace on the next pick.
#[must_use]
pub fn last_picked_reference(text: &str, caret: usize) -> Option<FormulaReference> {
    if !text.starts_with('=') {
        return None;
    }
    let caret = clamp_boundary(text, caret);
    formula_references(text)
        .into_iter()
        .rfind(|reference| reference.end == caret)
}

/// Inserts a reference at the caret without replacing anything.
#[must_use]
pub fn insert_reference(text: &str, caret: usize, reference: &str) -> TextEditOutcome {
    replace_range(text, caret, caret, reference)
}

/// Replaces the last picked reference at the caret, or inserts at a pick slot.
#[must_use]
pub fn replace_picked(text: &str, caret: usize, reference: &str) -> Option<TextEditOutcome> {
    if let Some(picked) = last_picked_reference(text, caret) {
        return Some(replace_range(text, picked.start, picked.end, reference));
    }
    may_insert_reference(text, caret).map(|at| insert_reference(text, at, reference))
}

fn replace_range(text: &str, start: usize, end: usize, replacement: &str) -> TextEditOutcome {
    let start = clamp_boundary(text, start);
    let end = clamp_boundary(text, end).max(start);
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    TextEditOutcome {
        text: out,
        caret: start + replacement.len(),
    }
}

/// Adds missing closing brackets at the end of a formula.
///
/// Brackets inside double-quoted strings and single-quoted Sheet names are ignored. A
/// mismatched closer, extra closer, or unterminated quote cannot be repaired.
#[must_use]
pub fn complete_formula_brackets(text: &str) -> BracketCompletion {
    if !text.starts_with('=') {
        return BracketCompletion::Complete;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut in_sheet = false;
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            if ch == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    i += 2;
                    continue;
                }
                in_string = false;
            }
            i += 1;
            continue;
        }
        if in_sheet {
            if ch == '\'' {
                if chars.get(i + 1) == Some(&'\'') {
                    i += 2;
                    continue;
                }
                in_sheet = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '"' => in_string = true,
            '\'' => in_sheet = true,
            '(' => stack.push(')'),
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            ')' | '}' | ']' => {
                if stack.last() != Some(&ch) {
                    return BracketCompletion::Unrepairable;
                }
                stack.pop();
            }
            _ => {}
        }
        i += 1;
    }
    if in_string || in_sheet {
        return BracketCompletion::Unrepairable;
    }
    if stack.is_empty() {
        return BracketCompletion::Complete;
    }
    let added = stack.len();
    let mut repaired = text.to_owned();
    for closer in stack.iter().rev() {
        repaired.push(*closer);
    }
    BracketCompletion::Repaired {
        text: repaired,
        added,
    }
}

/// Column letters for a one-based column number.
#[must_use]
pub fn column_letters(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let remainder = (column - 1) % 26;
        out.push((b'A' + remainder as u8) as char);
        column = (column - 1) / 26;
    }
    out.iter().rev().collect()
}

/// Cycles the absolute markers of the reference at the caret (F4).
#[must_use]
pub fn cycle_reference_absolute(text: &str, caret: usize) -> Option<TextEditOutcome> {
    if !text.starts_with('=') {
        return None;
    }
    let caret = clamp_boundary(text, caret);
    let reference = formula_references(text)
        .into_iter()
        .find(|reference| caret >= reference.start && caret <= reference.end)?;
    let prefix = reference
        .sheet
        .as_deref()
        .map_or_else(String::new, |name| format!("{}!", quote_sheet_name(name)));
    let mut replacement = prefix;
    match &reference.kind {
        ReferenceKind::Cells { start, end } => {
            let (abs_column, abs_row) = next_absolute(start.abs_column, start.abs_row);
            replacement.push_str(&render_cell(*start, abs_column, abs_row));
            if let Some(end) = end {
                replacement.push(':');
                replacement.push_str(&render_cell(*end, abs_column, abs_row));
            }
        }
        ReferenceKind::Columns {
            start,
            end,
            start_abs,
            ..
        } => {
            let abs = !*start_abs;
            if abs {
                replacement.push('$');
            }
            replacement.push_str(&column_letters(*start));
            replacement.push(':');
            if abs {
                replacement.push('$');
            }
            replacement.push_str(&column_letters(*end));
        }
        ReferenceKind::Rows {
            start,
            end,
            start_abs,
            ..
        } => {
            let abs = !*start_abs;
            if abs {
                replacement.push('$');
            }
            replacement.push_str(&start.to_string());
            replacement.push(':');
            if abs {
                replacement.push('$');
            }
            replacement.push_str(&end.to_string());
        }
    }
    if reference.spill {
        replacement.push('#');
    }
    let old_start = reference.start;
    let old_end = reference.end;
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(&text[..old_start]);
    out.push_str(&replacement);
    out.push_str(&text[old_end..]);
    let new_end = old_start + replacement.len();
    let new_caret = if caret >= old_end {
        new_end
    } else {
        let offset = caret.saturating_sub(old_start);
        old_start + offset.min(replacement.len())
    };
    Some(TextEditOutcome {
        text: out,
        caret: new_caret,
    })
}

fn next_absolute(abs_column: bool, abs_row: bool) -> (bool, bool) {
    match (abs_column, abs_row) {
        (false, false) => (true, true),
        (true, true) => (false, true),
        (false, true) => (true, false),
        (true, false) => (false, false),
    }
}

fn render_cell(cell: ReferenceCell, abs_column: bool, abs_row: bool) -> String {
    let mut out = String::new();
    if abs_column {
        out.push('$');
    }
    out.push_str(&column_letters(cell.column));
    if abs_row {
        out.push('$');
    }
    out.push_str(&cell.row.to_string());
    out
}

/// Separator that Cmd+click inserts before another reference, when adding one is simple.
#[must_use]
pub fn addition_separator(text: &str, caret: usize, region: SheetRegion) -> Option<&'static str> {
    let caret = clamp_boundary(text, caret);
    last_picked_reference(text, caret)?;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut in_sheet = false;
    while i < chars.len() && chars[i].0 < caret {
        let (_, ch) = chars[i];
        if in_string {
            if ch == '"' {
                if chars.get(i + 1).is_some_and(|(_, next)| *next == '"') {
                    i += 2;
                    continue;
                }
                in_string = false;
            }
            i += 1;
            continue;
        }
        if in_sheet {
            if ch == '\'' {
                if chars.get(i + 1).is_some_and(|(_, next)| *next == '\'') {
                    i += 2;
                    continue;
                }
                in_sheet = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '"' => in_string = true,
            '\'' => in_sheet = true,
            '(' | '{' | '[' => stack.push(ch),
            ')' | '}' | ']' => {
                stack.pop();
            }
            _ => {}
        }
        i += 1;
    }
    match stack.last() {
        Some('(') | Some('{') => Some(if region.decimal == DecimalMark::Comma {
            ";"
        } else {
            ","
        }),
        _ => Some("+"),
    }
}

fn sheets_equal(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn sheet_prefix(target_sheet: &str, edit_sheet: &str) -> String {
    if sheets_equal(target_sheet, edit_sheet) {
        String::new()
    } else {
        format!("{}!", quote_sheet_name(target_sheet))
    }
}

fn ordered_bounds(range: CellRange) -> (u32, u32, u32, u32) {
    (
        range.start.row.min(range.end.row),
        range.start.row.max(range.end.row),
        range.start.column.min(range.end.column),
        range.start.column.max(range.end.column),
    )
}

/// Formats a cell or cell-range pick, normalising its corners and adding a Sheet prefix
/// only when the target Sheet differs from the edit Sheet.
#[must_use]
pub fn format_cell_selection(target_sheet: &str, edit_sheet: &str, range: CellRange) -> String {
    let (top, bottom, left, right) = ordered_bounds(range);
    let start = CellRef::new(top, left).to_a1();
    let end = CellRef::new(bottom, right).to_a1();
    let prefix = sheet_prefix(target_sheet, edit_sheet);
    if start == end {
        format!("{prefix}{start}")
    } else {
        format!("{prefix}{start}:{end}")
    }
}

/// Formats a whole-column pick.
#[must_use]
pub fn format_whole_columns(
    target_sheet: &str,
    edit_sheet: &str,
    first_column: u32,
    last_column: u32,
) -> String {
    let left = first_column.min(last_column);
    let right = first_column.max(last_column);
    format!(
        "{}{}:{}",
        sheet_prefix(target_sheet, edit_sheet),
        column_letters(left),
        column_letters(right)
    )
}

/// Formats a whole-row pick.
#[must_use]
pub fn format_whole_rows(
    target_sheet: &str,
    edit_sheet: &str,
    first_row: u32,
    last_row: u32,
) -> String {
    let top = first_row.min(last_row);
    let bottom = first_row.max(last_row);
    format!(
        "{}{}:{}",
        sheet_prefix(target_sheet, edit_sheet),
        top,
        bottom
    )
}

/// Groups formula references by target, keeps only references on the visible Sheet, and
/// assigns each distinct target its colour and all its text positions.
#[must_use]
pub fn outline_formula_references(
    text: &str,
    edit_sheet: &str,
    visible_sheet: &str,
) -> Vec<FormulaOutline> {
    if !text.starts_with('=') {
        return Vec::new();
    }
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut outlines: Vec<FormulaOutline> = Vec::new();
    for reference in formula_references(text) {
        let target_sheet = reference
            .sheet
            .clone()
            .unwrap_or_else(|| edit_sheet.to_owned());
        let key = format!(
            "{}\u{1f}{:?}\u{1f}{}",
            target_sheet.to_lowercase(),
            reference.kind,
            reference.spill
        );
        if let Some(existing) = index.get(&key).copied() {
            outlines[existing]
                .occurrences
                .push(reference.start..reference.end);
            continue;
        }
        let ordinal = index.len();
        index.insert(key, ordinal);
        let occurrences = std::iter::once(reference.start..reference.end).collect();
        let outline = FormulaOutline {
            ordinal,
            color_index: ordinal % REFERENCE_COLOURS.len(),
            sheet: target_sheet,
            range: reference.cell_range(),
            occurrences,
        };
        outlines.push(outline);
    }
    outlines.retain(|outline| sheets_equal(&outline.sheet, visible_sheet));
    outlines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};

    fn dot() -> SheetRegion {
        SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot)
    }
    fn comma() -> SheetRegion {
        SheetRegion::fixed(DateOrder::Dmy, DecimalMark::Comma)
    }

    #[test]
    fn reference_may_start_after_separators_and_operators_only_outside_quotes() {
        assert_eq!(may_insert_reference("=", 1), Some(1));
        assert_eq!(may_insert_reference("= ", 2), Some(2));
        assert_eq!(may_insert_reference("=A1+", 4), Some(4));
        assert_eq!(may_insert_reference("=SUM(", 5), Some(5));
        assert_eq!(may_insert_reference("=SUM(A1,", 8), Some(8));
        assert_eq!(may_insert_reference("=SUM(A1; ", 9), Some(9));
        assert_eq!(may_insert_reference("=SUM({1,2},", 11), Some(11));
        assert_eq!(may_insert_reference("=SUM(A1:", 8), Some(8));
        assert_eq!(may_insert_reference("=A1*", 4), Some(4));
        assert_eq!(may_insert_reference("=A1<>", 5), Some(5));
        assert_eq!(may_insert_reference("=A1&", 4), Some(4));
        assert_eq!(may_insert_reference("=SUM(A1)+B1", 5), Some(5));
        assert_eq!(may_insert_reference("='My (Sheet'!A1+", 16), Some(16));
        assert_eq!(may_insert_reference("=1+2", 4), None);
        assert_eq!(may_insert_reference("=A1", 3), None);
        assert_eq!(may_insert_reference("A1+", 3), None);
        assert_eq!(may_insert_reference("=\"a+\"", 4), None);
        assert_eq!(may_insert_reference("=\"a+", 4), None);
        assert_eq!(may_insert_reference("='My+Sheet", 10), None);
    }

    #[test]
    fn last_picked_reference_is_replaced_until_typed_and_typing_operator_fixes_it() {
        let picked = last_picked_reference("=B2", 3).unwrap();
        assert_eq!(&"=B2"[picked.start..picked.end], "B2");
        assert!(last_picked_reference("=SUM(B2", 7).is_some());
        assert!(last_picked_reference("=SUM(B2:C3", 10).is_some());
        let whole = "=SUM('My Sheet'!D:D";
        assert!(last_picked_reference(whole, whole.len()).is_some());
        assert!(last_picked_reference("=B2+", 4).is_none());
        assert!(last_picked_reference("=B2 ", 4).is_none());
        assert!(
            last_picked_reference("=B21", 4)
                .map(|r| r.end == 4)
                .unwrap()
        );
        assert!(last_picked_reference("='x'!A1#", 8).is_some());
        assert_eq!(insert_reference("=B2", 3, "C3").text, "=B2C3");
        let replaced = replace_picked("=B2+", 4, "C3").unwrap();
        assert_eq!(replaced.text, "=B2+C3");
        let replaced = replace_picked("=SUM(B2", 7, "B2:C3").unwrap();
        assert_eq!(replaced.text, "=SUM(B2:C3");
    }

    #[test]
    fn missing_closing_brackets_are_added_only_outside_quotes_and_bad_text_is_left_alone() {
        assert_eq!(
            complete_formula_brackets("=SUM(A1"),
            BracketCompletion::Repaired {
                text: "=SUM(A1)".into(),
                added: 1
            }
        );
        assert_eq!(
            complete_formula_brackets("=IF((A1>0,B1"),
            BracketCompletion::Repaired {
                text: "=IF((A1>0,B1))".into(),
                added: 2
            }
        );
        assert_eq!(
            complete_formula_brackets("={1,2"),
            BracketCompletion::Repaired {
                text: "={1,2}".into(),
                added: 1
            }
        );
        assert_eq!(
            complete_formula_brackets("=SUM(A1; {1,2"),
            BracketCompletion::Repaired {
                text: "=SUM(A1; {1,2})".into(),
                added: 2
            }
        );
        assert_eq!(
            complete_formula_brackets("=SUM('My (Sheet'!A1"),
            BracketCompletion::Repaired {
                text: "=SUM('My (Sheet'!A1)".into(),
                added: 1
            }
        );
        assert_eq!(
            complete_formula_brackets("=IF(A1>0,\"yes(\"&\"a)\"&\"(x"),
            BracketCompletion::Unrepairable
        );
        assert_eq!(
            complete_formula_brackets("=IF(A1>0,\"yes(\")"),
            BracketCompletion::Complete
        );
        assert_eq!(
            complete_formula_brackets("=IF(A1>0,\"yes(\""),
            BracketCompletion::Repaired {
                text: "=IF(A1>0,\"yes(\")".into(),
                added: 1
            }
        );
        assert_eq!(
            complete_formula_brackets("=SUM(A1)"),
            BracketCompletion::Complete
        );
        assert_eq!(
            complete_formula_brackets("=SUM(A1))"),
            BracketCompletion::Unrepairable
        );
        assert_eq!(
            complete_formula_brackets("=SUM(A1]"),
            BracketCompletion::Unrepairable
        );
        assert_eq!(
            complete_formula_brackets("=SUM({1,2)"),
            BracketCompletion::Unrepairable
        );
        assert_eq!(
            complete_formula_brackets("plain (text"),
            BracketCompletion::Complete
        );
    }

    #[test]
    fn f4_cycles_absolute_markers_for_the_reference_at_the_caret() {
        let texts: Vec<String> = ["=A1", "=$A$1", "=A$1", "=$A1", "=A1"]
            .iter()
            .map(|s| cycle_reference_absolute(s, 2).unwrap().text)
            .collect();
        assert_eq!(texts, ["=$A$1", "=A$1", "=$A1", "=A1", "=$A$1"]);
        let range = cycle_reference_absolute("=SUM(A1:B2)", 10).unwrap();
        assert_eq!(range.text, "=SUM($A$1:$B$2)");
        assert_eq!(range.caret, 14);
        let sheet = cycle_reference_absolute("='My Sheet'!C3+1", 14).unwrap();
        assert_eq!(sheet.text, "='My Sheet'!$C$3+1");
        let mid = cycle_reference_absolute("=A1+B2", 3).unwrap();
        assert_eq!(mid.text, "=$A$1+B2");
        assert_eq!(mid.caret, 5);
        assert!(cycle_reference_absolute("=1+2", 3).is_none());
        let col = cycle_reference_absolute("=SUM(A:A)", 7).unwrap();
        assert_eq!(col.text, "=SUM($A:$A)");
        let row = cycle_reference_absolute("=SUM(2:4)", 7).unwrap();
        assert_eq!(row.text, "=SUM($2:$4)");
    }

    #[test]
    fn cmd_click_separator_follows_the_enclosing_bracket_and_region() {
        assert_eq!(addition_separator("=A1", 3, dot()), Some("+"));
        assert_eq!(addition_separator("=SUM(A1", 7, dot()), Some(","));
        assert_eq!(addition_separator("=SUM(A1", 7, comma()), Some(";"));
        assert_eq!(addition_separator("=IF(A1>0,B1", 11, dot()), Some(","));
        assert_eq!(addition_separator("={A1", 4, dot()), Some(","));
        assert_eq!(addition_separator("=SUM(A1)+B1", 11, dot()), Some("+"));
        assert_eq!(addition_separator("=A1+", 4, dot()), None);
        assert_eq!(addition_separator("=SUM(A1", 3, dot()), None);
    }

    #[test]
    fn picked_references_format_sheet_names_and_whole_rows_and_columns() {
        assert_eq!(
            format_cell_selection("Data", "Data", CellRange::parse_a1("B2").unwrap()),
            "B2"
        );
        assert_eq!(
            format_cell_selection("Data", "Data", CellRange::parse_a1("B2:C4").unwrap()),
            "B2:C4"
        );
        assert_eq!(
            format_cell_selection(
                "Data",
                "Data",
                CellRange {
                    start: CellRef::new(4, 3),
                    end: CellRef::new(2, 2),
                }
            ),
            "B2:C4"
        );
        assert_eq!(
            format_cell_selection("My Sheet", "Data", CellRange::parse_a1("A1").unwrap()),
            "'My Sheet'!A1"
        );
        assert_eq!(
            format_cell_selection("It's", "Data", CellRange::parse_a1("A1").unwrap()),
            "'It''s'!A1"
        );
        assert_eq!(format_whole_columns("Data", "Data", 2, 4), "B:D");
        assert_eq!(format_whole_columns("Other", "Data", 2, 2), "Other!B:B");
        assert_eq!(format_whole_rows("Data", "Data", 2, 2), "2:2");
        assert_eq!(
            format_whole_rows("My Sheet", "Data", 2, 4),
            "'My Sheet'!2:4"
        );
    }

    #[test]
    fn outlines_only_visible_sheet_references_with_distinct_colours() {
        let formula = "=A1+'Other'!B2+SUM(C:C)+A1";
        let outlines = outline_formula_references(formula, "Data", "Data");
        assert_eq!(outlines.len(), 2);
        assert_eq!(outlines[0].range, CellRange::parse_a1("A1").unwrap());
        assert_eq!(outlines[0].occurrences.len(), 2);
        assert_eq!(&formula[outlines[0].occurrences[0].clone()], "A1");
        assert_eq!(outlines[0].color_index, 0);
        assert_eq!(
            outlines[1].range,
            CellRange::parse_a1("C1:C1048576").unwrap()
        );
        assert_eq!(outlines[1].color_index, 2);
        let other = outline_formula_references(formula, "Data", "Other");
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].range, CellRange::parse_a1("B2").unwrap());
        assert_eq!(other[0].color_index, 1);
        assert_eq!(reference_named_color(0), NamedColor::Blue);
        assert_ne!(reference_named_color(0), reference_named_color(1));
        let whole = outline_formula_references("=SUM(B:B)", "Data", "Data");
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].range.start, CellRef::new(1, 2));
        assert_eq!(whole[0].range.end.row, 1_048_576);
    }
}
