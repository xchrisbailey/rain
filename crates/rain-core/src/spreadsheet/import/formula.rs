//! Formula rewriting for xlsx import: shared formula expansion, sheet
//! renames, `_xlfn.` prefixes, named ranges and table structured references.

use std::collections::{BTreeSet, HashMap};

use super::super::{CellRef, MAX_COLUMNS, MAX_ROWS};
use super::xml::decode_xlsx_escapes;

#[derive(Clone, Debug)]
pub(crate) struct DefinedNameEntry {
    /// Replacement text: a plain range or a formula expression.
    pub(crate) text: String,
    /// True when `text` is a plain range that needs no parentheses.
    pub(crate) range: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DefinedNames {
    /// Lower-case name -> replacement.
    pub(crate) global: HashMap<String, DefinedNameEntry>,
    /// (lower-case sheet name, lower-case name) -> replacement.
    pub(crate) local: HashMap<(String, String), DefinedNameEntry>,
}

impl DefinedNames {
    fn lookup(&self, sheet: &str, name: &str) -> Option<(DefinedNameEntry, String)> {
        let lower_name = name.to_ascii_lowercase();
        if let Some(found) = self
            .local
            .get(&(sheet.to_ascii_lowercase(), lower_name.clone()))
        {
            return Some((
                found.clone(),
                format!("local|{}|{lower_name}", sheet.to_ascii_lowercase()),
            ));
        }
        self.global
            .get(&lower_name)
            .map(|found| (found.clone(), format!("global|{lower_name}")))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TableDef {
    pub(crate) name: String,
    pub(crate) aliases: Vec<String>,
    pub(crate) sheet: String,
    pub(crate) first_row: u32,
    pub(crate) first_column: u32,
    pub(crate) last_row: u32,
    pub(crate) last_column: u32,
    pub(crate) header_rows: u32,
    pub(crate) totals_rows: u32,
    pub(crate) columns: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FormulaUsage {
    pub(crate) named_ranges: BTreeSet<(String, String)>,
    pub(crate) tables: BTreeSet<String>,
    pub(crate) unknown_tables: BTreeSet<String>,
    pub(crate) unknown_names: BTreeSet<String>,
}

pub(crate) fn shift_shared_formula(raw: &str, anchor: CellRef, target: CellRef) -> String {
    let delta_row = i64::from(target.row) - i64::from(anchor.row);
    let delta_col = i64::from(target.column) - i64::from(anchor.column);
    if delta_row == 0 && delta_col == 0 {
        return raw.to_owned();
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            copy_double_quoted(&chars, &mut index, &mut out);
            continue;
        }
        if ch == '\'' {
            copy_single_quoted(&chars, &mut index, &mut out);
            if index < chars.len() && chars[index] == '!' {
                out.push('!');
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            copy_brackets(&chars, &mut index, &mut out);
            continue;
        }
        if ch == '#' {
            out.push(ch);
            index += 1;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric()
                    || matches!(chars[index], '/' | '!' | '_' | '?'))
            {
                out.push(chars[index]);
                index += 1;
            }
            continue;
        }
        if let Some((next, replacement)) =
            match_shifted_reference(&chars, index, delta_row, delta_col)
        {
            out.push_str(&replacement);
            index = next;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

fn copy_double_quoted(chars: &[char], index: &mut usize, out: &mut String) {
    out.push('"');
    *index += 1;
    while *index < chars.len() {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '"' {
            if *index < chars.len() && chars[*index] == '"' {
                out.push('"');
                *index += 1;
            } else {
                break;
            }
        }
    }
}

fn copy_single_quoted(chars: &[char], index: &mut usize, out: &mut String) {
    out.push('\'');
    *index += 1;
    while *index < chars.len() {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '\'' {
            if *index < chars.len() && chars[*index] == '\'' {
                out.push('\'');
                *index += 1;
            } else {
                break;
            }
        }
    }
}

fn copy_brackets(chars: &[char], index: &mut usize, out: &mut String) {
    let mut depth = 0usize;
    while *index < chars.len() {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        // Inside structured references an apostrophe escapes the next character,
        // including escape sequences for brackets.
        if ch == '\'' && *index < chars.len() {
            out.push(chars[*index]);
            *index += 1;
            continue;
        }
        if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        }
    }
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '.' | '\\' | '$')
}

fn boundary_before(chars: &[char], start: usize) -> bool {
    start == 0 || !is_identifier_char(chars[start - 1])
}

fn boundary_after(chars: &[char], end: usize) -> bool {
    if end >= chars.len() {
        return true;
    }
    let ch = chars[end];
    if is_identifier_char(ch) || ch == '!' || ch == '(' {
        return false;
    }
    // A function call may have whitespace before the opening parenthesis.
    if ch.is_whitespace() {
        let mut peek = end;
        while peek < chars.len() && chars[peek].is_whitespace() {
            peek += 1;
        }
        if peek < chars.len() && chars[peek] == '(' {
            return false;
        }
    }
    true
}

fn parse_column(chars: &[char], start: usize) -> Option<(usize, u32)> {
    let mut index = start;
    let mut value = 0u32;
    let mut count = 0usize;
    while index < chars.len() && chars[index].is_ascii_alphabetic() {
        count += 1;
        if count > 3 {
            return None;
        }
        let digit = u32::from(chars[index].to_ascii_uppercase() as u8 - b'A') + 1;
        value = value.checked_mul(26)?.checked_add(digit)?;
        index += 1;
    }
    if count == 0 || value == 0 || value > MAX_COLUMNS {
        return None;
    }
    Some((index, value))
}

fn parse_row(chars: &[char], start: usize) -> Option<(usize, u32)> {
    let mut index = start;
    let mut value = 0u32;
    let mut count = 0usize;
    while index < chars.len() && chars[index].is_ascii_digit() {
        count += 1;
        if count > 7 {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(chars[index].to_digit(10)?)?;
        index += 1;
    }
    if count == 0 || value == 0 || value > MAX_ROWS {
        return None;
    }
    Some((index, value))
}

fn column_letters(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        letters.push((b'A' + rem as u8) as char);
        column = (column - 1) / 26;
    }
    letters.iter().rev().collect()
}

fn shift_coordinate(value: u32, delta: i64, max: u32) -> Option<u32> {
    let shifted = i64::from(value) + delta;
    if shifted < 1 || shifted > i64::from(max) {
        None
    } else {
        u32::try_from(shifted).ok()
    }
}

fn match_shifted_reference(
    chars: &[char],
    start: usize,
    delta_row: i64,
    delta_col: i64,
) -> Option<(usize, String)> {
    if !boundary_before(chars, start) {
        return None;
    }
    let first = chars[start];
    if !(first == '$' || first.is_ascii_alphabetic() || first.is_ascii_digit()) {
        return None;
    }
    // Cell reference: [$]COL[$]ROW
    if first == '$' || first.is_ascii_alphabetic() {
        let mut index = start;
        let abs_col = chars[index] == '$';
        if abs_col {
            index += 1;
        }
        if let Some((after_col, column)) = parse_column(chars, index) {
            index = after_col;
            let abs_row = index < chars.len() && chars[index] == '$';
            if abs_row {
                index += 1;
            }
            if let Some((end, row)) = parse_row(chars, index)
                && boundary_after(chars, end)
            {
                let new_col = if abs_col {
                    Some(column)
                } else {
                    shift_coordinate(column, delta_col, MAX_COLUMNS)
                };
                let new_row = if abs_row {
                    Some(row)
                } else {
                    shift_coordinate(row, delta_row, MAX_ROWS)
                };
                return match (new_col, new_row) {
                    (Some(c), Some(r)) => {
                        let mut text = String::new();
                        if abs_col {
                            text.push('$');
                        }
                        text.push_str(&column_letters(c));
                        if abs_row {
                            text.push('$');
                        }
                        text.push_str(&r.to_string());
                        Some((end, text))
                    }
                    _ => Some((end, "#REF!".to_owned())),
                };
            }
        }
    }
    // Whole column range: [$]A:[$]B
    if first == '$' || first.is_ascii_alphabetic() {
        let mut index = start;
        let abs_left = chars[index] == '$';
        if abs_left {
            index += 1;
        }
        if let Some((after_left, left)) = parse_column(chars, index)
            && after_left < chars.len()
            && chars[after_left] == ':'
        {
            let mut right_start = after_left + 1;
            let abs_right = right_start < chars.len() && chars[right_start] == '$';
            if abs_right {
                right_start += 1;
            }
            if let Some((end, right)) = parse_column(chars, right_start)
                && boundary_after(chars, end)
            {
                let new_left = if abs_left {
                    Some(left)
                } else {
                    shift_coordinate(left, delta_col, MAX_COLUMNS)
                };
                let new_right = if abs_right {
                    Some(right)
                } else {
                    shift_coordinate(right, delta_col, MAX_COLUMNS)
                };
                return match (new_left, new_right) {
                    (Some(l), Some(r)) => {
                        let mut text = String::new();
                        if abs_left {
                            text.push('$');
                        }
                        text.push_str(&column_letters(l));
                        text.push(':');
                        if abs_right {
                            text.push('$');
                        }
                        text.push_str(&column_letters(r));
                        Some((end, text))
                    }
                    _ => Some((end, "#REF!".to_owned())),
                };
            }
        }
    }
    // Whole row range: [$]1:[$]2
    if first == '$' || first.is_ascii_digit() {
        let mut index = start;
        let abs_top = chars[index] == '$';
        if abs_top {
            index += 1;
        }
        if let Some((after_top, top)) = parse_row(chars, index)
            && after_top < chars.len()
            && chars[after_top] == ':'
        {
            let mut bottom_start = after_top + 1;
            let abs_bottom = bottom_start < chars.len() && chars[bottom_start] == '$';
            if abs_bottom {
                bottom_start += 1;
            }
            if let Some((end, bottom)) = parse_row(chars, bottom_start)
                && boundary_after(chars, end)
            {
                let new_top = if abs_top {
                    Some(top)
                } else {
                    shift_coordinate(top, delta_row, MAX_ROWS)
                };
                let new_bottom = if abs_bottom {
                    Some(bottom)
                } else {
                    shift_coordinate(bottom, delta_row, MAX_ROWS)
                };
                return match (new_top, new_bottom) {
                    (Some(t), Some(b)) => {
                        let mut text = String::new();
                        if abs_top {
                            text.push('$');
                        }
                        text.push_str(&t.to_string());
                        text.push(':');
                        if abs_bottom {
                            text.push('$');
                        }
                        text.push_str(&b.to_string());
                        Some((end, text))
                    }
                    _ => Some((end, "#REF!".to_owned())),
                };
            }
        }
    }
    None
}

pub(crate) fn encode_sheet_name(name: &str) -> String {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if plain {
        name.to_owned()
    } else {
        format!("'{}'", name.replace('\'', "''"))
    }
}

fn decode_quoted_sheet(chars: &[char], start: usize) -> Option<(usize, String)> {
    let mut index = start + 1;
    let mut name = String::new();
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\'' {
            if index + 1 < chars.len() && chars[index + 1] == '\'' {
                name.push('\'');
                index += 2;
                continue;
            }
            return Some((index + 1, name));
        }
        name.push(ch);
        index += 1;
    }
    None
}

fn read_identifier(chars: &[char], start: usize) -> Option<usize> {
    let first = chars[start];
    if !(first.is_alphabetic() || first == '_' || first == '\\') {
        return None;
    }
    let mut index = start + 1;
    while index < chars.len() && is_identifier_char(chars[index]) {
        index += 1;
    }
    Some(index)
}

pub(crate) fn rename_sheets_in_formula(formula: &str, renames: &[(String, String)]) -> String {
    if renames.is_empty() {
        return formula.to_owned();
    }
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len());
    let mut index = 0usize;
    let mut after_external = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            copy_double_quoted(&chars, &mut index, &mut out);
            after_external = false;
            continue;
        }
        if ch == '[' {
            copy_brackets(&chars, &mut index, &mut out);
            after_external = true;
            continue;
        }
        if ch == '\'' {
            let start = index;
            if let Some((after, original)) = decode_quoted_sheet(&chars, index) {
                if after < chars.len() && chars[after] == '!' && !after_external {
                    let replacement = renames
                        .iter()
                        .find(|(from, _)| from.eq_ignore_ascii_case(&original))
                        .map(|(_, to)| encode_sheet_name(to));
                    if let Some(replacement) = replacement {
                        out.push_str(&replacement);
                    } else {
                        for &c in &chars[start..after] {
                            out.push(c);
                        }
                    }
                    out.push('!');
                    index = after + 1;
                    after_external = false;
                    continue;
                }
                if after >= chars.len() || chars[after] != '!' {
                    for &c in &chars[start..after] {
                        out.push(c);
                    }
                    index = after;
                    after_external = false;
                    continue;
                }
            }
            out.push(ch);
            index += 1;
            after_external = false;
            continue;
        }
        if let Some(end) = read_identifier(&chars, index) {
            let token: String = chars[index..end].iter().collect();
            if end < chars.len() && chars[end] == '!' && !after_external {
                let replacement = renames
                    .iter()
                    .find(|(from, _)| from.eq_ignore_ascii_case(&token))
                    .map(|(_, to)| encode_sheet_name(to));
                if let Some(replacement) = replacement {
                    out.push_str(&replacement);
                } else {
                    out.push_str(&token);
                }
                out.push('!');
                index = end + 1;
                after_external = false;
                continue;
            }
            out.push_str(&token);
            index = end;
            after_external = false;
            continue;
        }
        out.push(ch);
        index += 1;
        if !ch.is_whitespace() {
            after_external = false;
        }
    }
    out
}

const XLFN_PREFIXES: [&str; 4] = ["_xlfn._xlws.", "_xlfn.", "_xlws.", "_xlpm."];

pub(crate) fn strip_xlfn_prefixes(formula: &str) -> String {
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            copy_double_quoted(&chars, &mut index, &mut out);
            continue;
        }
        if ch == '\'' {
            copy_single_quoted(&chars, &mut index, &mut out);
            if index < chars.len() && chars[index] == '!' {
                out.push('!');
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            copy_brackets(&chars, &mut index, &mut out);
            continue;
        }
        if let Some(end) = read_identifier(&chars, index) {
            let mut token: String = chars[index..end].iter().collect();
            let lower = token.to_ascii_lowercase();
            if lower != "_xlfn.single" && lower != "_xlfn.anchorarray" {
                loop {
                    let lower = token.to_ascii_lowercase();
                    let Some(prefix) = XLFN_PREFIXES
                        .iter()
                        .find(|prefix| lower.starts_with(**prefix))
                    else {
                        break;
                    };
                    token = token[prefix.len()..].to_owned();
                }
            }
            out.push_str(&token);
            index = end;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

fn find_structured_close(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = open;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\'' {
            index += 2;
            continue;
        }
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn decode_structured_escapes(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '\'' && index + 1 < chars.len() {
            out.push(chars[index + 1]);
            index += 2;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn split_top_level_structured(value: &str, separator: char) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\'' && index + 1 < chars.len() {
            current.push(ch);
            current.push(chars[index + 1]);
            index += 2;
            continue;
        }
        match ch {
            '[' => {
                depth += 1;
                current.push(ch);
            }
            ']' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            c if c == separator && depth == 0 => {
                parts.push(current.trim().to_owned());
                current.clear();
            }
            other => current.push(other),
        }
        index += 1;
    }
    if !current.trim().is_empty() || !parts.is_empty() {
        parts.push(current.trim().to_owned());
    }
    parts
}

fn unwrap_bracket_item(segment: &str) -> Option<&str> {
    let trimmed = segment.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.first() != Some(&'[') {
        return None;
    }
    let close = find_structured_close(&chars, 0)?;
    if close != chars.len() - 1 {
        return None;
    }
    Some(&trimmed[1..trimmed.len() - 1])
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TableRowMode {
    All,
    Headers,
    Data,
    Totals,
    ThisRow,
}

enum TableItem {
    Row(TableRowMode),
    Column(String),
    ThisRowColumn(String),
}

fn parse_table_item_content(content: &str) -> Option<TableItem> {
    if let Some(rest) = content.trim().strip_prefix('@') {
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(TableItem::Row(TableRowMode::ThisRow));
        }
        let column = if let Some(inner) = unwrap_bracket_item(rest) {
            decode_structured_escapes(inner)
        } else {
            decode_structured_escapes(rest)
        };
        return Some(TableItem::ThisRowColumn(column));
    }
    let trimmed = content.trim();
    if !trimmed.starts_with('\'') {
        match trimmed.to_ascii_lowercase().as_str() {
            "#all" => return Some(TableItem::Row(TableRowMode::All)),
            "#headers" => return Some(TableItem::Row(TableRowMode::Headers)),
            "#data" => return Some(TableItem::Row(TableRowMode::Data)),
            "#totals" => return Some(TableItem::Row(TableRowMode::Totals)),
            "#this row" => return Some(TableItem::Row(TableRowMode::ThisRow)),
            _ => {}
        }
    }
    Some(TableItem::Column(decode_structured_escapes(content)))
}

fn parse_table_column_item(segment: &str) -> Option<String> {
    let trimmed = segment.trim();
    if let Some(inner) = unwrap_bracket_item(trimmed) {
        Some(decode_structured_escapes(inner))
    } else if !trimmed.is_empty() {
        Some(decode_structured_escapes(trimmed))
    } else {
        None
    }
}

fn merge_row_intervals(mut intervals: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    intervals.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (start, end) in intervals {
        if let Some(last) = merged.last_mut()
            && start <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    merged
}

fn parse_table_reference(
    inner: &str,
    table: &TableDef,
    cell: CellRef,
    current_sheet: &str,
) -> Option<String> {
    let content = inner;
    let trimmed = content.trim();
    let mut row_modes: Vec<TableRowMode> = Vec::new();
    let mut column_spec: Option<(String, Option<String>)> = None;

    if trimmed.is_empty() {
        // Table[] refers to the data body of every column.
    } else if trimmed.starts_with('@') {
        match parse_table_item_content(trimmed)? {
            TableItem::Row(mode) => row_modes.push(mode),
            TableItem::Column(column) => column_spec = Some((column, None)),
            TableItem::ThisRowColumn(column) => {
                row_modes.push(TableRowMode::ThisRow);
                column_spec = Some((column, None));
            }
        }
    } else if trimmed.starts_with('[') {
        let segments = split_top_level_structured(trimmed, ',');
        for segment in segments {
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            let colon_parts = split_top_level_structured(segment, ':');
            if colon_parts.len() == 2 {
                let left = parse_table_column_item(&colon_parts[0])?;
                let right = parse_table_column_item(&colon_parts[1])?;
                column_spec = Some((left, Some(right)));
                continue;
            }
            let item_content = unwrap_bracket_item(segment)?;
            match parse_table_item_content(item_content)? {
                TableItem::Row(mode) => row_modes.push(mode),
                TableItem::Column(column) => column_spec = Some((column, None)),
                TableItem::ThisRowColumn(column) => {
                    row_modes.push(TableRowMode::ThisRow);
                    column_spec = Some((column, None));
                }
            }
        }
    } else {
        match parse_table_item_content(content)? {
            TableItem::Row(mode) => row_modes.push(mode),
            TableItem::Column(column) => column_spec = Some((column, None)),
            TableItem::ThisRowColumn(column) => {
                row_modes.push(TableRowMode::ThisRow);
                column_spec = Some((column, None));
            }
        }
    }

    let first_row = table.first_row;
    let last_row = table.last_row;
    let row_count = last_row - first_row + 1;
    let header_rows = table.header_rows.min(row_count);
    let totals_rows = table.totals_rows.min(row_count);
    let header_end = if header_rows > 0 {
        first_row + header_rows - 1
    } else {
        0
    };
    let data_start = first_row + header_rows;
    let data_end = last_row.saturating_sub(totals_rows);
    let totals_start = if totals_rows > 0 {
        last_row - totals_rows + 1
    } else {
        0
    };

    let mut intervals: Vec<(u32, u32)> = Vec::new();
    if row_modes.contains(&TableRowMode::All) {
        intervals.push((first_row, last_row));
    } else if row_modes.contains(&TableRowMode::ThisRow) {
        if cell.row < first_row || cell.row > last_row {
            return Some("#REF!".to_owned());
        }
        intervals.push((cell.row, cell.row));
    } else {
        if row_modes.is_empty() {
            row_modes.push(TableRowMode::Data);
        }
        if row_modes.contains(&TableRowMode::Headers) && header_rows > 0 {
            intervals.push((first_row, header_end));
        }
        if row_modes.contains(&TableRowMode::Data) && data_start <= data_end {
            intervals.push((data_start, data_end));
        }
        if row_modes.contains(&TableRowMode::Totals) && totals_rows > 0 {
            intervals.push((totals_start, last_row));
        }
    }
    let intervals = merge_row_intervals(intervals);
    if intervals.is_empty() {
        return Some("#REF!".to_owned());
    }

    let (first_column, last_column) = match &column_spec {
        None => (table.first_column, table.last_column),
        Some((left, right)) => {
            let find = |name: &str| {
                table
                    .columns
                    .iter()
                    .position(|column| column.eq_ignore_ascii_case(name))
                    .map(|index| table.first_column + index as u32)
            };
            let left_col = find(left)?;
            let right_col = match right {
                Some(right) => find(right)?,
                None => left_col,
            };
            if left_col > table.last_column || right_col > table.last_column {
                return None;
            }
            (left_col.min(right_col), left_col.max(right_col))
        }
    };

    let sheet_prefix = if table.sheet == current_sheet {
        String::new()
    } else {
        format!("{}!", encode_sheet_name(&table.sheet))
    };
    let mut ranges = Vec::new();
    for (row_start, row_end) in intervals {
        let start = CellRef::new(row_start, first_column);
        let end = CellRef::new(row_end, last_column);
        let range = if start == end {
            format!("${}${}", column_letters(start.column), start.row)
        } else {
            format!(
                "${}${}:${}${}",
                column_letters(start.column),
                start.row,
                column_letters(end.column),
                end.row
            )
        };
        ranges.push(format!("{sheet_prefix}{range}"));
    }
    if ranges.len() == 1 {
        Some(ranges.remove(0))
    } else {
        Some(format!("({})", ranges.join(",")))
    }
}
pub(crate) fn expand_names_and_tables(
    formula: &str,
    sheet: &str,
    cell: CellRef,
    sheet_names: &[String],
    names: &DefinedNames,
    tables: &[TableDef],
    usage: &mut FormulaUsage,
) -> String {
    let mut stack: Vec<String> = Vec::new();
    expand_names_and_tables_inner(
        formula,
        sheet,
        cell,
        sheet_names,
        names,
        tables,
        usage,
        &mut stack,
    )
}

#[allow(clippy::too_many_arguments)]
fn expand_names_and_tables_inner(
    formula: &str,
    sheet: &str,
    cell: CellRef,
    sheet_names: &[String],
    names: &DefinedNames,
    tables: &[TableDef],
    usage: &mut FormulaUsage,
    stack: &mut Vec<String>,
) -> String {
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len());
    let mut index = 0usize;
    let mut context_sheet: Option<String> = None;
    let mut pending_prefix: Option<String> = None;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            flush_prefix(&mut out, &mut pending_prefix);
            copy_double_quoted(&chars, &mut index, &mut out);
            context_sheet = None;
            continue;
        }
        if ch == '\'' {
            let start = index;
            if let Some((after, original)) = decode_quoted_sheet(&chars, index) {
                if after < chars.len() && chars[after] == '!' {
                    flush_prefix(&mut out, &mut pending_prefix);
                    pending_prefix = Some(chars[start..=after].iter().collect());
                    context_sheet = sheet_names
                        .iter()
                        .find(|name| name.eq_ignore_ascii_case(&original))
                        .cloned();
                    index = after + 1;
                    continue;
                }
                if after >= chars.len() || chars[after] != '!' {
                    flush_prefix(&mut out, &mut pending_prefix);
                    for &c in &chars[start..after] {
                        out.push(c);
                    }
                    index = after;
                    context_sheet = None;
                    continue;
                }
            }
            flush_prefix(&mut out, &mut pending_prefix);
            copy_single_quoted(&chars, &mut index, &mut out);
            context_sheet = None;
            continue;
        }
        if ch == '[' {
            flush_prefix(&mut out, &mut pending_prefix);
            copy_brackets(&chars, &mut index, &mut out);
            context_sheet = None;
            continue;
        }
        if ch == '#' {
            flush_prefix(&mut out, &mut pending_prefix);
            out.push(ch);
            index += 1;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric()
                    || matches!(chars[index], '/' | '!' | '_' | '?'))
            {
                out.push(chars[index]);
                index += 1;
            }
            context_sheet = None;
            continue;
        }
        if let Some(end) = read_identifier(&chars, index) {
            let token: String = chars[index..end].iter().collect();
            if end < chars.len() && chars[end] == '!' {
                flush_prefix(&mut out, &mut pending_prefix);
                pending_prefix = Some(format!("{token}!"));
                context_sheet = sheet_names
                    .iter()
                    .find(|name| name.eq_ignore_ascii_case(&token))
                    .cloned();
                index = end + 1;
                continue;
            }
            if end < chars.len() && chars[end] == '[' {
                if let Some(table) = tables.iter().find(|table| {
                    table.name.eq_ignore_ascii_case(&token)
                        || table
                            .aliases
                            .iter()
                            .any(|alias| alias.eq_ignore_ascii_case(&token))
                }) && let Some(close) = find_structured_close(&chars, end)
                {
                    flush_prefix(&mut out, &mut pending_prefix);
                    let inner: String = chars[end + 1..close].iter().collect();
                    if let Some(replacement) = parse_table_reference(&inner, table, cell, sheet) {
                        usage.tables.insert(table.name.clone());
                        out.push_str(&replacement);
                        index = close + 1;
                        context_sheet = None;
                        continue;
                    }
                    usage.unknown_tables.insert(table.name.clone());
                    for &c in &chars[index..=close] {
                        out.push(c);
                    }
                    index = close + 1;
                    context_sheet = None;
                    continue;
                }
            }
            let scope = context_sheet.as_deref().unwrap_or(sheet);
            if let Some((entry, key)) = names.lookup(scope, &token) {
                if !stack.contains(&key) {
                    // A sheet-qualified defined name resolves to a replacement
                    // that already names its sheet; drop the written prefix.
                    pending_prefix = None;
                    let replacement = if entry.range {
                        entry.text.clone()
                    } else {
                        stack.push(key.clone());
                        let expanded = expand_names_and_tables_inner(
                            &entry.text,
                            scope,
                            cell,
                            sheet_names,
                            names,
                            tables,
                            usage,
                            stack,
                        );
                        stack.pop();
                        if end < chars.len() && chars[end] == '(' {
                            expanded
                        } else {
                            format!("({expanded})")
                        }
                    };
                    usage
                        .named_ranges
                        .insert((scope.to_ascii_lowercase(), token.to_ascii_lowercase()));
                    out.push_str(&replacement);
                    index = end;
                    context_sheet = None;
                    continue;
                }
            }
            flush_prefix(&mut out, &mut pending_prefix);
            if end < chars.len() && chars[end] == '(' {
                out.push_str(&token);
                index = end;
                context_sheet = None;
                continue;
            }
            if token.eq_ignore_ascii_case("TRUE") || token.eq_ignore_ascii_case("FALSE") {
                out.push_str(&token);
                index = end;
                context_sheet = None;
                continue;
            }
            out.push_str(&token);
            index = end;
            context_sheet = None;
            continue;
        }
        flush_prefix(&mut out, &mut pending_prefix);
        out.push(ch);
        index += 1;
        if !ch.is_whitespace() {
            context_sheet = None;
        }
    }
    flush_prefix(&mut out, &mut pending_prefix);
    out
}

fn flush_prefix(out: &mut String, pending_prefix: &mut Option<String>) {
    if let Some(prefix) = pending_prefix.take() {
        out.push_str(&prefix);
    }
}

fn parse_absolute_ref(text: &str) -> Option<(bool, u32, u32)> {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    if chars.first() == Some(&'$') {
        index += 1;
    }
    let (after_col, column) = parse_column(&chars, index)?;
    index = after_col;
    if chars.get(index) == Some(&'$') {
        index += 1;
    }
    let (end, row) = parse_row(&chars, index)?;
    if end != chars.len() {
        return None;
    }
    Some((true, row, column))
}

fn parse_absolute_columns(text: &str) -> Option<(u32, u32)> {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    if chars.first() == Some(&'$') {
        index += 1;
    }
    let (after_left, left) = parse_column(&chars, index)?;
    if chars.get(after_left) != Some(&':') {
        return None;
    }
    index = after_left + 1;
    if chars.get(index) == Some(&'$') {
        index += 1;
    }
    let (end, right) = parse_column(&chars, index)?;
    if end != chars.len() {
        return None;
    }
    Some((left, right))
}

fn parse_absolute_rows(text: &str) -> Option<(u32, u32)> {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    if chars.first() == Some(&'$') {
        index += 1;
    }
    let (after_top, top) = parse_row(&chars, index)?;
    if chars.get(after_top) != Some(&':') {
        return None;
    }
    index = after_top + 1;
    if chars.get(index) == Some(&'$') {
        index += 1;
    }
    let (end, bottom) = parse_row(&chars, index)?;
    if end != chars.len() {
        return None;
    }
    Some((top, bottom))
}

/// Converts a defined name's value into an absolute plain range if it is one.
pub(crate) fn plain_range_replacement(
    value: &str,
    default_sheet: &str,
    sheet_names: &[String],
    renames: &[(String, String)],
) -> Option<String> {
    let mut text = value.trim();
    if let Some(rest) = text.strip_prefix('=') {
        text = rest.trim();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    let mut sheet = default_sheet.to_owned();
    if chars.first() == Some(&'\'') {
        if let Some((after, original)) = decode_quoted_sheet(&chars, 0)
            && chars.get(after) == Some(&'!')
        {
            sheet = renames
                .iter()
                .find(|(from, _)| from.eq_ignore_ascii_case(&original))
                .map_or(original, |(_, to)| to.clone());
            if !sheet_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&sheet))
            {
                return None;
            }
            index = after + 1;
        } else {
            return None;
        }
    } else if let Some(bang) = text.find('!') {
        let prefix = &text[..bang];
        if prefix.starts_with('[') || prefix.contains(']') {
            return None;
        }
        let original = decode_xlsx_escapes(prefix);
        let found = sheet_names
            .iter()
            .find(|name| name.eq_ignore_ascii_case(&original))
            .cloned();
        sheet = found.map(|name| {
            renames
                .iter()
                .find(|(from, _)| from.eq_ignore_ascii_case(&name))
                .map_or(name, |(_, to)| to.clone())
        })?;
        index = bang + 1;
    } else if let Some(renamed) = renames
        .iter()
        .find(|(from, _)| from.eq_ignore_ascii_case(&sheet))
        .map(|(_, to)| to.clone())
    {
        sheet = renamed;
    }
    let rest: String = chars[index..].iter().collect();
    let rest = rest.trim();
    let prefix = format!("{}!", encode_sheet_name(&sheet));
    if let Some((_abs, row, col)) = parse_absolute_ref(rest) {
        return Some(format!("{prefix}${}${}", column_letters(col), row));
    }
    if let Some((left, right)) = parse_absolute_columns(rest) {
        return Some(format!(
            "{prefix}${}:${}",
            column_letters(left),
            column_letters(right)
        ));
    }
    if let Some((top, bottom)) = parse_absolute_rows(rest) {
        return Some(format!("{prefix}${}:${}", top, bottom));
    }
    if let Some((a, b)) = rest.split_once(':')
        && let Some((_, r1, c1)) = parse_absolute_ref(a.trim())
        && let Some((_, r2, c2)) = parse_absolute_ref(b.trim())
    {
        let (r1, r2) = (r1.min(r2), r1.max(r2));
        let (c1, c2) = (c1.min(c2), c1.max(c2));
        return Some(format!(
            "{prefix}${}${}:${}${}",
            column_letters(c1),
            r1,
            column_letters(c2),
            r2
        ));
    }
    None
}

/// Finds called function names outside strings and quoted sheet names.
pub(crate) fn called_functions(formula: &str) -> Vec<String> {
    let chars: Vec<char> = formula.chars().collect();
    let mut names = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            let mut sink = String::new();
            copy_double_quoted(&chars, &mut index, &mut sink);
            continue;
        }
        if ch == '\'' {
            let mut sink = String::new();
            copy_single_quoted(&chars, &mut index, &mut sink);
            continue;
        }
        if ch == '[' {
            let mut sink = String::new();
            copy_brackets(&chars, &mut index, &mut sink);
            continue;
        }
        if let Some(end) = read_identifier(&chars, index) {
            let token: String = chars[index..end].iter().collect();
            let mut peek = end;
            while peek < chars.len() && chars[peek].is_whitespace() {
                peek += 1;
            }
            if peek < chars.len() && chars[peek] == '(' {
                names.push(token);
            }
            index = end;
            continue;
        }
        index += 1;
    }
    names
}

/// Returns true when a formula uses a range bracket outside a structured
/// reference or string, which marks an external workbook reference.
pub(crate) fn has_external_reference(formula: &str) -> bool {
    let chars: Vec<char> = formula.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            let mut sink = String::new();
            copy_double_quoted(&chars, &mut index, &mut sink);
            continue;
        }
        if ch == '\'' {
            let mut sink = String::new();
            copy_single_quoted(&chars, &mut index, &mut sink);
            continue;
        }
        if ch == '[' {
            let preceded_by_name = index > 0 && is_identifier_char(chars[index - 1]);
            if !preceded_by_name {
                return true;
            }
            let mut sink = String::new();
            copy_brackets(&chars, &mut index, &mut sink);
            continue;
        }
        index += 1;
    }
    false
}
