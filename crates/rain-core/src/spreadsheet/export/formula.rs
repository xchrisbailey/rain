//! Converts Rain formula text to the form Excel expects in an .xlsx file.
//!
//! Rain stores English function names without the Excel prefixes. Excel needs
//! _xlfn. on newer functions, _xlfn._xlws. on FILTER/SORT and _xlpm. on
//! LET/LAMBDA variables. The function table is IronCalc's, the same one the
//! importer strips prefixes with.

use std::collections::HashMap;

use ironcalc_base::expressions::parser::static_analysis::add_implicit_intersection;
use ironcalc_base::expressions::parser::{
    Node, new_parser_english, stringify::to_excel_array_formula_string,
};
use ironcalc_base::expressions::types::CellReferenceRC;
use ironcalc_base::language::get_default_language;

use super::super::CellRef;
use super::super::import::formula::{rename_sheets_in_formula, strip_xlfn_prefixes};
use super::super::import::xlsx::has_automatic_intersection;

/// Formula text ready for the worksheet XML.
pub(crate) enum PreparedFormula {
    /// Ordinary scalar formula.
    Normal(String),
    /// Single-cell legacy array formula (no dynamic metadata).
    Array(String),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_formula(
    original: &str,
    renames: &[(String, String)],
    exported_sheet_names: &[String],
    exported_sheet_name: &str,
    cell: CellRef,
    dynamic: bool,
) -> PreparedFormula {
    let body = original.strip_prefix('=').unwrap_or(original);
    let renamed = rename_sheets_in_formula(body, renames);
    let candidate = prefix_body(&renamed);
    if dynamic {
        return PreparedFormula::Normal(candidate);
    }
    if simulate_normal(&candidate, exported_sheet_names, exported_sheet_name, cell) == renamed {
        return PreparedFormula::Normal(candidate);
    }
    let unwrapped = strip_single_wrappers(&renamed);
    let candidate2 = prefix_body(&unwrapped);
    if simulate_normal(&candidate2, exported_sheet_names, exported_sheet_name, cell) == renamed {
        return PreparedFormula::Normal(candidate2);
    }
    if strip_xlfn_prefixes(&candidate) == renamed {
        return PreparedFormula::Array(candidate);
    }
    PreparedFormula::Normal(candidate)
}

fn simulate_normal(
    body_with_prefixes: &str,
    sheet_names: &[String],
    sheet_name: &str,
    cell: CellRef,
) -> String {
    let stripped = strip_xlfn_prefixes(body_with_prefixes);
    let mut parser = new_parser_english(sheet_names.to_vec(), Vec::new(), HashMap::new());
    let context = CellReferenceRC {
        sheet: sheet_name.to_owned(),
        row: cell.row as i32,
        column: cell.column as i32,
    };
    let mut node = parser.parse(&stripped, &context);
    if !matches!(node, Node::ParseErrorKind(_)) {
        add_implicit_intersection(&mut node, true);
        if has_automatic_intersection(&node) {
            return to_excel_array_formula_string(&node, &context);
        }
    }
    stripped
}

fn prefix_body(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let mut out = String::with_capacity(body.len() + 16);
    let mut scope: Vec<String> = Vec::new();
    write_range(&chars, 0, chars.len(), &mut scope, &mut out, 0);
    out
}

fn strip_single_wrappers(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let mut out = String::with_capacity(body.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            copy_double_quoted(&chars, &mut index, chars.len(), &mut out);
            continue;
        }
        if ch == '\'' {
            copy_single_quoted(&chars, &mut index, chars.len(), &mut out);
            if index < chars.len() && chars[index] == '!' {
                out.push('!');
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            copy_brackets(&chars, &mut index, chars.len(), &mut out);
            continue;
        }
        if let Some(end) = read_identifier(&chars, index, chars.len()) {
            let token: String = chars[index..end].iter().collect();
            let mut look = end;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if token.eq_ignore_ascii_case("_xlfn.single")
                && look < chars.len()
                && chars[look] == '('
                && let Some((args, close)) = parse_call(&chars, look, chars.len())
                && args.len() == 1
            {
                let (start, finish) = args[0];
                let inner: String = chars[start..finish].iter().collect();
                out.push_str(&strip_single_wrappers(&inner));
                index = close + 1;
                continue;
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

fn write_range(
    chars: &[char],
    start: usize,
    end: usize,
    scope: &mut Vec<String>,
    out: &mut String,
    depth: usize,
) {
    if depth > 256 {
        for &ch in &chars[start..end] {
            out.push(ch);
        }
        return;
    }
    let mut index = start;
    while index < end {
        let ch = chars[index];
        if ch == '"' {
            copy_double_quoted(chars, &mut index, end, out);
            continue;
        }
        if ch == '\'' {
            copy_single_quoted(chars, &mut index, end, out);
            if index < end && chars[index] == '!' {
                out.push('!');
                index += 1;
            }
            continue;
        }
        if ch == '[' {
            copy_brackets(chars, &mut index, end, out);
            continue;
        }
        if let Some(token_end) = read_identifier(chars, index, end) {
            let token: String = chars[index..token_end].iter().collect();
            let mut look = token_end;
            while look < end && chars[look].is_whitespace() {
                look += 1;
            }
            let followed_by_call = look < end && chars[look] == '(';
            if !followed_by_call {
                if token_end < end && chars[token_end] == '!' {
                    out.push_str(&token);
                } else if is_bound(&token, scope) {
                    push_prefixed(out, &token, "_xlpm.");
                } else {
                    out.push_str(&token);
                }
                index = token_end;
                continue;
            }
            let lower = token.to_ascii_lowercase();
            let is_let = lower == "let" || lower == "_xlfn.let";
            let is_lambda = lower == "lambda" || lower == "_xlfn.lambda";
            if is_let || is_lambda {
                let open = look;
                let Some((args, close)) = parse_call(chars, open, end) else {
                    out.push_str(if is_let { "_xlfn.LET" } else { "_xlfn.LAMBDA" });
                    index = token_end;
                    continue;
                };
                out.push_str(if is_let { "_xlfn.LET" } else { "_xlfn.LAMBDA" });
                out.push('(');
                if is_let {
                    if args.len() >= 3 && args.len() % 2 == 1 {
                        let mut local = scope.clone();
                        for (arg_index, &(a, b)) in args.iter().enumerate() {
                            if arg_index > 0 {
                                out.push(',');
                            }
                            let is_name = arg_index % 2 == 0 && arg_index + 1 < args.len();
                            if is_name {
                                if let Some(name) = write_declaration(chars, a, b, out) {
                                    local.push(name);
                                } else {
                                    write_range(chars, a, b, scope, out, depth + 1);
                                }
                            } else {
                                write_range(chars, a, b, &mut local, out, depth + 1);
                            }
                        }
                    } else {
                        for (arg_index, &(a, b)) in args.iter().enumerate() {
                            if arg_index > 0 {
                                out.push(',');
                            }
                            write_range(chars, a, b, scope, out, depth + 1);
                        }
                    }
                } else if args.len() >= 2 {
                    let mut local = scope.clone();
                    for (arg_index, &(a, b)) in args.iter().enumerate() {
                        if arg_index > 0 {
                            out.push(',');
                        }
                        if arg_index + 1 == args.len() {
                            write_range(chars, a, b, &mut local, out, depth + 1);
                        } else if let Some(name) = write_declaration(chars, a, b, out) {
                            local.push(name);
                        } else {
                            write_range(chars, a, b, scope, out, depth + 1);
                        }
                    }
                } else {
                    for (arg_index, &(a, b)) in args.iter().enumerate() {
                        if arg_index > 0 {
                            out.push(',');
                        }
                        write_range(chars, a, b, scope, out, depth + 1);
                    }
                }
                out.push(')');
                index = close + 1;
                continue;
            }
            if !token.to_ascii_lowercase().starts_with("_xlfn.")
                && !token.to_ascii_lowercase().starts_with("_xlws.")
                && !token.to_ascii_lowercase().starts_with("_xlpm.")
            {
                if let Some(excel_name) = future_function_name(&token) {
                    out.push_str(&excel_name);
                } else {
                    out.push_str(&token);
                }
            } else {
                out.push_str(&token);
            }
            index = token_end;
            continue;
        }
        if ch == '#' && wrap_spill(out) {
            index += 1;
            continue;
        }
        out.push(ch);
        index += 1;
    }
}

fn wrap_spill(out: &mut String) -> bool {
    let Some(last) = out.chars().last() else {
        return false;
    };
    if !(last.is_alphanumeric() || matches!(last, ')' | '$' | '\'')) {
        return false;
    }
    let chars: Vec<(usize, char)> = out.char_indices().collect();
    let mut i = chars.len();
    if last == ')' {
        let mut depth = 0usize;
        loop {
            if i == 0 {
                return false;
            }
            i -= 1;
            match chars[i].1 {
                ')' => depth += 1,
                '(' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        while i > 0 && is_identifier_char(chars[i - 1].1) {
            i -= 1;
        }
    } else {
        loop {
            if i == 0 {
                break;
            }
            let c = chars[i - 1].1;
            if c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '!' | ':' | '\\') {
                i -= 1;
                continue;
            }
            if c == '\'' {
                let closing = i - 1;
                let mut j = closing;
                let mut found = None;
                while j > 0 {
                    j -= 1;
                    if chars[j].1 == '\'' && (j == 0 || chars[j - 1].1 != '\'') {
                        found = Some(j);
                        break;
                    }
                }
                if let Some(open) = found {
                    i = open;
                    continue;
                }
            }
            break;
        }
    }
    if i == chars.len() {
        return false;
    }
    let start = chars[i].0;
    let operand = out.split_off(start);
    out.push_str("_xlfn.ANCHORARRAY(");
    out.push_str(&operand);
    out.push(')');
    true
}

fn is_bound(token: &str, scope: &[String]) -> bool {
    let bare = strip_prefix_ci(token, "_xlpm.").unwrap_or(token);
    let lower = bare.to_ascii_lowercase();
    scope.contains(&lower)
}

fn push_prefixed(out: &mut String, token: &str, prefix: &str) {
    if strip_prefix_ci(token, prefix).is_some() {
        out.push_str(token);
    } else {
        out.push_str(prefix);
        out.push_str(token);
    }
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() < prefix.len() {
        return None;
    }
    let (head, tail) = value.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

fn future_function_name(token: &str) -> Option<String> {
    let language = get_default_language();
    let function = language.functions.lookup(token)?;
    let excel = function.to_xlsx_string();
    let plain = function.to_localized_name(language);
    (excel != plain).then_some(excel)
}

fn write_declaration(chars: &[char], start: usize, end: usize, out: &mut String) -> Option<String> {
    let mut first = start;
    while first < end && chars[first].is_whitespace() {
        first += 1;
    }
    let mut last = end;
    while last > first && chars[last - 1].is_whitespace() {
        last -= 1;
    }
    if first >= last {
        return None;
    }
    let raw: String = chars[first..last].iter().collect();
    let (optional, inner) = if raw.starts_with('[') && raw.ends_with(']') && raw.len() >= 2 {
        (true, &raw[1..raw.len() - 1])
    } else {
        (false, raw.as_str())
    };
    let (declaration_prefix, bare) = if let Some(rest) = strip_prefix_ci(inner, "_xlop.") {
        ("_xlop.", rest)
    } else if let Some(rest) = strip_prefix_ci(inner, "_xlpm.") {
        ("_xlpm.", rest)
    } else {
        ("_xlpm.", inner)
    };
    let valid = bare
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '\\')
        && bare.chars().all(is_identifier_char);
    if !valid {
        return None;
    }
    for &ch in &chars[start..first] {
        out.push(ch);
    }
    if optional {
        out.push('[');
    }
    out.push_str(declaration_prefix);
    out.push_str(bare);
    if optional {
        out.push(']');
    }
    for &ch in &chars[last..end] {
        out.push(ch);
    }
    Some(bare.to_ascii_lowercase())
}

fn parse_call(chars: &[char], open: usize, end: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    if open >= end || chars[open] != '(' {
        return None;
    }
    let mut depth = 1usize;
    let mut braces = 0usize;
    let mut index = open + 1;
    let mut arg_start = index;
    let mut args = Vec::new();
    while index < end {
        let ch = chars[index];
        match ch {
            '"' => {
                let mut sink = String::new();
                copy_double_quoted(chars, &mut index, end, &mut sink);
                continue;
            }
            '\'' => {
                let mut sink = String::new();
                copy_single_quoted(chars, &mut index, end, &mut sink);
                continue;
            }
            '[' => {
                let mut sink = String::new();
                copy_brackets(chars, &mut index, end, &mut sink);
                continue;
            }
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    args.push((arg_start, index));
                    return Some((args, index));
                }
            }
            '{' => braces += 1,
            '}' => braces = braces.saturating_sub(1),
            ',' if depth == 1 && braces == 0 => {
                args.push((arg_start, index));
                arg_start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn read_identifier(chars: &[char], start: usize, end: usize) -> Option<usize> {
    if start >= end {
        return None;
    }
    let first = chars[start];
    if !(first.is_alphabetic() || first == '_' || first == '\\') {
        return None;
    }
    let mut index = start + 1;
    while index < end && is_identifier_char(chars[index]) {
        index += 1;
    }
    Some(index)
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '.' | '\\' | '$')
}

fn copy_double_quoted(chars: &[char], index: &mut usize, end: usize, out: &mut String) {
    out.push('"');
    *index += 1;
    while *index < end {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '"' {
            if *index < end && chars[*index] == '"' {
                out.push('"');
                *index += 1;
            } else {
                break;
            }
        }
    }
}

fn copy_single_quoted(chars: &[char], index: &mut usize, end: usize, out: &mut String) {
    out.push('\'');
    *index += 1;
    while *index < end {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '\'' {
            if *index < end && chars[*index] == '\'' {
                out.push('\'');
                *index += 1;
            } else {
                break;
            }
        }
    }
}

fn copy_brackets(chars: &[char], index: &mut usize, end: usize, out: &mut String) {
    let mut depth = 0usize;
    while *index < end {
        let ch = chars[*index];
        out.push(ch);
        *index += 1;
        if ch == '\'' && *index < end {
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
