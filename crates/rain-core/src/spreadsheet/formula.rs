//! Formula rewriting and the two structural-edit checks.
//!
//! Rain stores formulas as typed. A structural edit rewrites only the
//! reference tokens whose targets moved. Spacing, letter case, `$` markers,
//! quoted Sheet spellings and string literals are left as written.
//! `INDIRECT("A5")` never follows a structural edit, matching Excel. The
//! scanner handles left-hand cells before non-cell range operators such as
//! `A2:INDEX(...)` and `A2:OFFSET(...)`, both ends of
//! `Data!A1:Data!A4`, never looks inside quoted Sheet names, and treats
//! non-ASCII letters directly around a cell as part of a name.
//!
//! **Reference check (a).** Every formula in the Spreadsheet, including ones
//! the rewriter left alone, is parsed on both sides with IronCalc's parser and
//! its two trees are walked together. Each reference in the new tree must be
//! exactly where the edit moves the old reference (or `#REF!` when deleted,
//! or the independently shrunk or grown range; a range ending at the last row
//! or column stays at that edge while a single cell pushed off becomes
//! `#REF!`). Everything else in the tree must be equal. A formula the parser
//! cannot read must keep its exact text. This check catches any missed or
//! wrong reference rewrite and names the cell.
//!
//! **Result check (b).** Old and new results are compared for surviving live
//! formulas after a structural edit. A changed result is accepted only with a
//! legitimate cause: the formula uses a volatile or position/metadata function
//! (`NOW`, `TODAY`, `RAND`, `RANDBETWEEN`, `RANDARRAY`, `ROW`,
//! `COLUMN`, `ROWS`, `COLUMNS`, `CELL`, `SHEET`, `SHEETS`, `INFO`,
//! `INDIRECT`, `FORMULATEXT`); a reference in it was deleted or its range
//! was shrunk or grown; or it refers, directly or through a range, to a cell
//! whose result also changed or was deleted. A change with no cause refuses
//! the batch and names the cell. Check (b) runs in the calculation worker with
//! its time limit and large stack; if it cannot finish, check (a) still saves
//! the edit and the reply says results were not compared.

use std::collections::BTreeMap;

use super::{CellRange, CellRef, MAX_COLUMNS, MAX_ROWS};

/// One structural reference edit applied to formulas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReferenceEdit {
    /// Shift every relative reference by a row and column delta (copy and paste/fill).
    Shift {
        rows: i64,
        cols: i64,
    },
    /// Follow cells moved by cut and paste to their new location.
    MoveCells {
        source_sheet: String,
        source_range: CellRange,
        dest_sheet: String,
        dest_anchor: CellRef,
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
    InsertColumns {
        sheet: String,
        at: u32,
        count: u32,
    },
    DeleteColumns {
        sheet: String,
        at: u32,
        count: u32,
    },
    RenameSheet {
        old_name: String,
        new_name: String,
    },
    DeleteSheet {
        name: String,
    },
}

/// Outcome of rewriting one formula.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RewriteOutcome {
    pub(crate) text: String,
    pub(crate) changed: bool,
    pub(crate) introduced_ref_error: bool,
    pub(crate) range_extent_changed: bool,
    pub(crate) out_of_bounds: bool,
    /// True when a changed reference used unusual letter case or leading zero digits.
    pub(crate) noncanonical: bool,
}

/// One cell endpoint of a formula reference, with its absolute markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReferenceCell {
    pub row: u32,
    pub column: u32,
    pub abs_column: bool,
    pub abs_row: bool,
}

/// Kind and parsed address of a formula reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReferenceKind {
    Cells {
        start: ReferenceCell,
        end: Option<ReferenceCell>,
    },
    Columns {
        start: u32,
        end: u32,
        start_abs: bool,
        end_abs: bool,
    },
    Rows {
        start: u32,
        end: u32,
        start_abs: bool,
        end_abs: bool,
    },
}

/// One reference token in a formula, with byte positions in the formula text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormulaReference {
    /// Byte offset of the first character of the reference (including any Sheet prefix).
    pub start: usize,
    /// Byte offset one past the last character (including a trailing spill marker).
    pub end: usize,
    /// Sheet name prefix without quotes or doubled apostrophes.
    pub sheet: Option<String>,
    /// Parsed address.
    pub kind: ReferenceKind,
    /// True for a spill reference such as A1#.
    pub spill: bool,
}

impl FormulaReference {
    /// Bounding cell range on its target Sheet (whole columns and rows span the full Sheet).
    #[must_use]
    pub fn cell_range(&self) -> CellRange {
        match &self.kind {
            ReferenceKind::Cells { start, end } => {
                let end = end.unwrap_or(*start);
                CellRange {
                    start: CellRef::new(start.row.min(end.row), start.column.min(end.column)),
                    end: CellRef::new(start.row.max(end.row), start.column.max(end.column)),
                }
            }
            ReferenceKind::Columns { start, end, .. } => CellRange {
                start: CellRef::new(1, (*start).min(*end)),
                end: CellRef::new(MAX_ROWS, (*start).max(*end)),
            },
            ReferenceKind::Rows { start, end, .. } => CellRange {
                start: CellRef::new((*start).min(*end), 1),
                end: CellRef::new((*start).max(*end), MAX_COLUMNS),
            },
        }
    }
}

/// Scans a formula string for cell, range, whole-column and whole-row references.
///
/// Quoted strings and quoted Sheet names are not mistaken for references; array braces and
/// semicolon separators are ignored as syntax. Byte positions cover the whole token including
/// a Sheet prefix and trailing spill marker.
#[must_use]
pub fn formula_references(text: &str) -> Vec<FormulaReference> {
    let chars: Vec<char> = text.chars().collect();
    let mut byte_offsets = Vec::with_capacity(chars.len() + 1);
    let mut byte = 0usize;
    for ch in &chars {
        byte_offsets.push(byte);
        byte += ch.len_utf8();
    }
    byte_offsets.push(byte);
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            index = skip_double_quoted(&chars, index);
            continue;
        }
        if ch == '\'' {
            let quoted_end = skip_quoted_end(&chars, index);
            if !is_boundary_before(&chars, index) {
                index = quoted_end;
                continue;
            }
            match parse_token_with_quoted_prefix(&chars, index) {
                Some(token) => {
                    let (end, spill) = reference_end_and_spill(&chars, &token);
                    out.push(convert_reference(&token, end, spill, &byte_offsets));
                    index = end.max(quoted_end);
                }
                None => index = quoted_end,
            }
            continue;
        }
        if !is_boundary_before(&chars, index) {
            index += 1;
            continue;
        }
        if let Some(token) = parse_token_with_unquoted_prefix(&chars, index) {
            let (end, spill) = reference_end_and_spill(&chars, &token);
            out.push(convert_reference(&token, end, spill, &byte_offsets));
            index = end;
        } else {
            index += 1;
        }
    }
    out
}

fn reference_end_and_spill(chars: &[char], token: &RefToken) -> (usize, bool) {
    if token.span_end > token.span_start && chars.get(token.span_end - 1) == Some(&'#') {
        (token.span_end, true)
    } else {
        spill_end(chars, token.span_end)
    }
}

fn spill_end(chars: &[char], end: usize) -> (usize, bool) {
    if chars.get(end) == Some(&'#') && is_ref_boundary_after(chars, end + 1) {
        (end + 1, true)
    } else {
        (end, false)
    }
}

fn convert_reference(
    token: &RefToken,
    end_char: usize,
    spill: bool,
    byte_offsets: &[usize],
) -> FormulaReference {
    let sheet = token.prefixes.first().map(|prefix| prefix.name.clone());
    let kind = match &token.kind {
        RefKind::Cell(ep) => ReferenceKind::Cells {
            start: convert_endpoint(ep),
            end: None,
        },
        RefKind::CellRange(first, second) => ReferenceKind::Cells {
            start: convert_endpoint(first),
            end: Some(convert_endpoint(second)),
        },
        RefKind::WholeColumns(first, second) => ReferenceKind::Columns {
            start: first.col,
            end: second.col,
            start_abs: first.abs,
            end_abs: second.abs,
        },
        RefKind::WholeRows(first, second) => ReferenceKind::Rows {
            start: first.row,
            end: second.row,
            start_abs: first.abs,
            end_abs: second.abs,
        },
    };
    let last = byte_offsets.len().saturating_sub(1);
    FormulaReference {
        start: byte_offsets[token.span_start.min(last)],
        end: byte_offsets[end_char.min(last)],
        sheet,
        kind,
        spill,
    }
}

fn convert_endpoint(ep: &CellEndpoint) -> ReferenceCell {
    ReferenceCell {
        row: ep.row,
        column: ep.col,
        abs_column: ep.abs_col,
        abs_row: ep.abs_row,
    }
}

#[derive(Clone, Debug)]
struct Replacement {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Clone, Debug)]
struct Prefix {
    start: usize,
    name_end: usize,
    name: String,
    bang_end: usize,
}

#[derive(Clone, Debug)]
struct CellEndpoint {
    start: usize,
    end: usize,
    abs_col: bool,
    col: u32,
    col_start: usize,
    col_end: usize,
    abs_row: bool,
    row: u32,
    row_start: usize,
    row_end: usize,
    canonical: bool,
}

#[derive(Clone, Debug)]
struct ColEndpoint {
    start: usize,
    end: usize,
    abs: bool,
    col: u32,
    col_start: usize,
    col_end: usize,
    canonical: bool,
}

#[derive(Clone, Debug)]
struct RowEndpoint {
    start: usize,
    end: usize,
    abs: bool,
    row: u32,
    row_start: usize,
    row_end: usize,
    canonical: bool,
}

#[derive(Clone, Debug)]
enum RefKind {
    Cell(CellEndpoint),
    CellRange(CellEndpoint, CellEndpoint),
    WholeColumns(ColEndpoint, ColEndpoint),
    WholeRows(RowEndpoint, RowEndpoint),
}

#[derive(Clone, Debug)]
struct RefToken {
    prefixes: Vec<Prefix>,
    kind: RefKind,
    span_start: usize,
    span_end: usize,
}

impl RefToken {
    fn is_canonical(&self) -> bool {
        match &self.kind {
            RefKind::Cell(ep) => ep.canonical,
            RefKind::CellRange(first, second) => first.canonical && second.canonical,
            RefKind::WholeColumns(first, second) => first.canonical && second.canonical,
            RefKind::WholeRows(first, second) => first.canonical && second.canonical,
        }
    }
}

/// True when a formula uses a function whose result may legitimately change
/// when a cell or Sheet moves even though its references were rewritten.
pub(crate) fn formula_result_may_change(text: &str) -> bool {
    const SPECIAL: &[&str] = &[
        "NOW",
        "TODAY",
        "RAND",
        "RANDBETWEEN",
        "RANDARRAY",
        "ROW",
        "COLUMN",
        "ROWS",
        "COLUMNS",
        "CELL",
        "SHEET",
        "SHEETS",
        "INFO",
        "INDIRECT",
        "FORMULATEXT",
    ];
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            index = skip_double_quoted(&chars, index);
            continue;
        }
        if ch == '\'' {
            if let Some(prefix) = parse_quoted_prefix(&chars, index) {
                index = prefix.bang_end;
            } else {
                index = skip_quoted_end(&chars, index);
            }
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = index;
            index += 1;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric()
                    || chars[index] == '_'
                    || chars[index] == '.')
            {
                index += 1;
            }
            let name: String = chars[start..index].iter().collect();
            let mut look = index;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len()
                && chars[look] == '('
                && SPECIAL.iter().any(|item| name.eq_ignore_ascii_case(item))
            {
                return true;
            }
        } else {
            index += 1;
        }
    }
    false
}

/// Adjusts relative references in a formula by a row and column offset, as
/// copy and paste do. `$` parts stay fixed; references leaving the Sheet
/// become `#REF!`. Text in quotes and Sheet names are never touched.
#[must_use]
pub fn adjust_formula(formula: &str, row_delta: i64, col_delta: i64) -> String {
    if row_delta == 0 && col_delta == 0 {
        return formula.to_owned();
    }
    rewrite_formula(
        formula,
        "",
        &ReferenceEdit::Shift {
            rows: row_delta,
            cols: col_delta,
        },
    )
    .text
}

/// Rewrites reference tokens in `text` according to `edit`.
pub(crate) fn rewrite_formula(
    text: &str,
    context_sheet: &str,
    edit: &ReferenceEdit,
) -> RewriteOutcome {
    let chars: Vec<char> = text.chars().collect();
    let mut replacements: Vec<Replacement> = Vec::new();
    let mut introduced_ref_error = false;
    let mut range_extent_changed = false;
    let mut out_of_bounds = false;
    let mut noncanonical = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            index = skip_double_quoted(&chars, index);
            continue;
        }
        if ch == '\'' {
            let quoted_end = skip_quoted_end(&chars, index);
            if !is_boundary_before(&chars, index) {
                index = quoted_end;
                continue;
            }
            match parse_token_with_quoted_prefix(&chars, index) {
                Some(token) => {
                    let token_end = token.span_end.max(quoted_end);
                    handle_token(
                        &chars,
                        &token,
                        context_sheet,
                        edit,
                        &mut replacements,
                        &mut introduced_ref_error,
                        &mut range_extent_changed,
                        &mut out_of_bounds,
                        &mut noncanonical,
                    );
                    index = token_end;
                }
                None => index = quoted_end,
            }
            continue;
        }
        if !is_boundary_before(&chars, index) {
            index += 1;
            continue;
        }
        let token = parse_token_with_unquoted_prefix(&chars, index);
        let Some(token) = token else {
            index += 1;
            continue;
        };
        handle_token(
            &chars,
            &token,
            context_sheet,
            edit,
            &mut replacements,
            &mut introduced_ref_error,
            &mut range_extent_changed,
            &mut out_of_bounds,
            &mut noncanonical,
        );
        index = token.span_end;
    }
    if out_of_bounds {
        return RewriteOutcome {
            text: text.to_owned(),
            changed: false,
            introduced_ref_error,
            range_extent_changed,
            out_of_bounds: true,
            noncanonical,
        };
    }
    replacements.sort_by_key(|replacement| std::cmp::Reverse(replacement.start));
    let mut changed_replacements = Vec::new();
    let mut last_start = usize::MAX;
    for replacement in replacements {
        if replacement.end > last_start {
            // Overlapping replacements should not happen; keep the first.
            continue;
        }
        let original: String = chars[replacement.start..replacement.end].iter().collect();
        if original != replacement.text {
            last_start = replacement.start;
            changed_replacements.push(replacement);
        }
    }
    let changed = !changed_replacements.is_empty();
    if !changed {
        return RewriteOutcome {
            text: text.to_owned(),
            changed: false,
            introduced_ref_error,
            range_extent_changed,
            out_of_bounds,
            noncanonical,
        };
    }
    let mut output: Vec<char> = Vec::with_capacity(chars.len());
    let mut cursor = 0;
    for replacement in changed_replacements.iter().rev() {
        output.extend(chars[cursor..replacement.start].iter().copied());
        output.extend(replacement.text.chars());
        cursor = replacement.end;
    }
    output.extend(chars[cursor..].iter().copied());
    RewriteOutcome {
        text: output.into_iter().collect(),
        changed: true,
        introduced_ref_error,
        range_extent_changed,
        out_of_bounds,
        noncanonical,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_token(
    chars: &[char],
    token: &RefToken,
    context_sheet: &str,
    edit: &ReferenceEdit,
    replacements: &mut Vec<Replacement>,
    introduced_ref_error: &mut bool,
    range_extent_changed: &mut bool,
    out_of_bounds: &mut bool,
    noncanonical: &mut bool,
) {
    let target = token
        .prefixes
        .first()
        .map_or(context_sheet, |prefix| prefix.name.as_str());
    match edit {
        ReferenceEdit::Shift { rows, cols } => {
            shift_token(
                chars,
                token,
                *rows,
                *cols,
                replacements,
                introduced_ref_error,
            );
        }
        ReferenceEdit::MoveCells {
            source_sheet,
            source_range,
            dest_sheet,
            dest_anchor,
        } => {
            move_cell_token(
                chars,
                token,
                context_sheet,
                source_sheet,
                *source_range,
                dest_sheet,
                *dest_anchor,
                replacements,
            );
        }
        ReferenceEdit::InsertRows { sheet, at, count } => {
            if sheet_names_equal(target, sheet) {
                if !token.is_canonical() {
                    *noncanonical = true;
                }
                transform_token(
                    chars,
                    token,
                    AxisEdit::Insert {
                        axis: Axis::Rows,
                        at: *at,
                        count: *count,
                    },
                    replacements,
                    introduced_ref_error,
                    range_extent_changed,
                    out_of_bounds,
                );
            }
        }
        ReferenceEdit::DeleteRows { sheet, at, count } => {
            if sheet_names_equal(target, sheet) {
                if !token.is_canonical() {
                    *noncanonical = true;
                }
                transform_token(
                    chars,
                    token,
                    AxisEdit::Delete {
                        axis: Axis::Rows,
                        at: *at,
                        count: *count,
                    },
                    replacements,
                    introduced_ref_error,
                    range_extent_changed,
                    out_of_bounds,
                );
            }
        }
        ReferenceEdit::InsertColumns { sheet, at, count } => {
            if sheet_names_equal(target, sheet) {
                if !token.is_canonical() {
                    *noncanonical = true;
                }
                transform_token(
                    chars,
                    token,
                    AxisEdit::Insert {
                        axis: Axis::Columns,
                        at: *at,
                        count: *count,
                    },
                    replacements,
                    introduced_ref_error,
                    range_extent_changed,
                    out_of_bounds,
                );
            }
        }
        ReferenceEdit::DeleteColumns { sheet, at, count } => {
            if sheet_names_equal(target, sheet) {
                if !token.is_canonical() {
                    *noncanonical = true;
                }
                transform_token(
                    chars,
                    token,
                    AxisEdit::Delete {
                        axis: Axis::Columns,
                        at: *at,
                        count: *count,
                    },
                    replacements,
                    introduced_ref_error,
                    range_extent_changed,
                    out_of_bounds,
                );
            }
        }
        ReferenceEdit::RenameSheet { old_name, new_name } => {
            for prefix in &token.prefixes {
                if sheet_names_equal(&prefix.name, old_name) {
                    let rendered = quote_sheet_name(new_name);
                    if chars[prefix.start..prefix.name_end]
                        .iter()
                        .collect::<String>()
                        != rendered
                    {
                        replacements.push(Replacement {
                            start: prefix.start,
                            end: prefix.name_end,
                            text: rendered,
                        });
                    }
                }
            }
        }
        ReferenceEdit::DeleteSheet { name } => {
            if token
                .prefixes
                .iter()
                .any(|prefix| sheet_names_equal(&prefix.name, name))
            {
                replacements.push(Replacement {
                    start: token.span_start,
                    end: token.span_end,
                    text: "#REF!".to_owned(),
                });
                *introduced_ref_error = true;
            }
        }
    }
}

fn shift_cell_endpoint(ep: &CellEndpoint, rows: i64, cols: i64) -> Option<(u32, u32)> {
    let row = if ep.abs_row {
        i64::from(ep.row)
    } else {
        i64::from(ep.row).checked_add(rows)?
    };
    let col = if ep.abs_col {
        i64::from(ep.col)
    } else {
        i64::from(ep.col).checked_add(cols)?
    };
    if row < 1 || col < 1 || row > i64::from(MAX_ROWS) || col > i64::from(MAX_COLUMNS) {
        return None;
    }
    Some((row as u32, col as u32))
}

fn shift_col_endpoint(ep: &ColEndpoint, cols: i64) -> Option<u32> {
    let col = if ep.abs {
        i64::from(ep.col)
    } else {
        i64::from(ep.col).checked_add(cols)?
    };
    (1..=i64::from(MAX_COLUMNS))
        .contains(&col)
        .then_some(col as u32)
}

fn shift_row_endpoint(ep: &RowEndpoint, rows: i64) -> Option<u32> {
    let row = if ep.abs {
        i64::from(ep.row)
    } else {
        i64::from(ep.row).checked_add(rows)?
    };
    (1..=i64::from(MAX_ROWS))
        .contains(&row)
        .then_some(row as u32)
}

fn shift_token(
    chars: &[char],
    token: &RefToken,
    rows: i64,
    cols: i64,
    replacements: &mut Vec<Replacement>,
    introduced_ref_error: &mut bool,
) {
    let ref_whole = |replacements: &mut Vec<Replacement>, introduced_ref_error: &mut bool| {
        replacements.push(Replacement {
            start: token.span_start,
            end: token.span_end,
            text: "#REF!".to_owned(),
        });
        *introduced_ref_error = true;
    };
    match &token.kind {
        RefKind::Cell(ep) => match shift_cell_endpoint(ep, rows, cols) {
            Some((new_row, new_col)) => {
                if new_row != ep.row || new_col != ep.col {
                    replacements.push(Replacement {
                        start: ep.start,
                        end: ep.end,
                        text: render_cell_endpoint(chars, ep, new_row, new_col),
                    });
                }
            }
            None => ref_whole(replacements, introduced_ref_error),
        },
        RefKind::CellRange(first, second) => {
            let a = shift_cell_endpoint(first, rows, cols);
            let b = shift_cell_endpoint(second, rows, cols);
            match (a, b) {
                (Some((r1, c1)), Some((r2, c2))) => {
                    if r1 != first.row || c1 != first.col {
                        replacements.push(Replacement {
                            start: first.start,
                            end: first.end,
                            text: render_cell_endpoint(chars, first, r1, c1),
                        });
                    }
                    if r2 != second.row || c2 != second.col {
                        replacements.push(Replacement {
                            start: second.start,
                            end: second.end,
                            text: render_cell_endpoint(chars, second, r2, c2),
                        });
                    }
                }
                _ => ref_whole(replacements, introduced_ref_error),
            }
        }
        RefKind::WholeColumns(first, second) => {
            let a = shift_col_endpoint(first, cols);
            let b = shift_col_endpoint(second, cols);
            match (a, b) {
                (Some(c1), Some(c2)) => {
                    if c1 != first.col {
                        replacements.push(Replacement {
                            start: first.start,
                            end: first.end,
                            text: render_col_endpoint(chars, first, c1),
                        });
                    }
                    if c2 != second.col {
                        replacements.push(Replacement {
                            start: second.start,
                            end: second.end,
                            text: render_col_endpoint(chars, second, c2),
                        });
                    }
                }
                _ => ref_whole(replacements, introduced_ref_error),
            }
        }
        RefKind::WholeRows(first, second) => {
            let a = shift_row_endpoint(first, rows);
            let b = shift_row_endpoint(second, rows);
            match (a, b) {
                (Some(r1), Some(r2)) => {
                    if r1 != first.row {
                        replacements.push(Replacement {
                            start: first.start,
                            end: first.end,
                            text: render_row_endpoint(chars, first, r1),
                        });
                    }
                    if r2 != second.row {
                        replacements.push(Replacement {
                            start: second.start,
                            end: second.end,
                            text: render_row_endpoint(chars, second, r2),
                        });
                    }
                }
                _ => ref_whole(replacements, introduced_ref_error),
            }
        }
    }
}

fn mapped_cell(source_range: CellRange, dest_anchor: CellRef, cell: CellRef) -> Option<CellRef> {
    if !source_range.contains(cell) {
        return None;
    }
    let row = dest_anchor.row + (cell.row - source_range.start.row);
    let column = dest_anchor.column + (cell.column - source_range.start.column);
    (row <= MAX_ROWS && column <= MAX_COLUMNS).then_some(CellRef::new(row, column))
}

#[allow(clippy::too_many_arguments)]
fn move_cell_token(
    chars: &[char],
    token: &RefToken,
    context_sheet: &str,
    source_sheet: &str,
    source_range: CellRange,
    dest_sheet: &str,
    dest_anchor: CellRef,
    replacements: &mut Vec<Replacement>,
) {
    let referenced_sheet = token
        .prefixes
        .first()
        .map_or(context_sheet, |prefix| prefix.name.as_str());
    if !sheet_names_equal(referenced_sheet, source_sheet) {
        return;
    }
    let prefix_changed = !sheet_names_equal(dest_sheet, referenced_sheet);
    let needs_prefix = token.prefixes.is_empty() && !sheet_names_equal(dest_sheet, context_sheet);
    match &token.kind {
        RefKind::Cell(ep) => {
            let Some(new_cell) =
                mapped_cell(source_range, dest_anchor, CellRef::new(ep.row, ep.col))
            else {
                return;
            };
            if !prefix_changed && !needs_prefix {
                if new_cell.row != ep.row || new_cell.column != ep.col {
                    replacements.push(Replacement {
                        start: ep.start,
                        end: ep.end,
                        text: render_cell_endpoint(chars, ep, new_cell.row, new_cell.column),
                    });
                }
                return;
            }
            let prefix = if token.prefixes.is_empty() {
                format!("{}!", quote_sheet_name(dest_sheet))
            } else {
                let prefix = &token.prefixes[0];
                let mut rendered = chars[prefix.start..prefix.name_end]
                    .iter()
                    .collect::<String>();
                if prefix_changed {
                    rendered = quote_sheet_name(dest_sheet);
                }
                let bang: String = chars[prefix.name_end..prefix.bang_end].iter().collect();
                format!("{rendered}{bang}")
            };
            let mut text = prefix;
            text.extend(
                chars[token.prefixes.first().map_or(ep.start, |p| p.bang_end)..ep.start].iter(),
            );
            text.push_str(&render_cell_endpoint(
                chars,
                ep,
                new_cell.row,
                new_cell.column,
            ));
            replacements.push(Replacement {
                start: token.span_start,
                end: ep.end,
                text,
            });
        }
        RefKind::CellRange(first, second) => {
            let map1 = mapped_cell(
                source_range,
                dest_anchor,
                CellRef::new(first.row, first.col),
            );
            let map2 = mapped_cell(
                source_range,
                dest_anchor,
                CellRef::new(second.row, second.col),
            );
            if map1.is_none() && map2.is_none() {
                return;
            }
            let (r1, c1) = map1.map_or((first.row, first.col), |c| (c.row, c.column));
            let (r2, c2) = map2.map_or((second.row, second.col), |c| (c.row, c.column));
            let alt1 = render_cell_endpoint(chars, first, r1, c1);
            let alt2 = render_cell_endpoint(chars, second, r2, c2);
            if !prefix_changed && !needs_prefix {
                if r1 != first.row || c1 != first.col {
                    replacements.push(Replacement {
                        start: first.start,
                        end: first.end,
                        text: alt1,
                    });
                }
                if r2 != second.row || c2 != second.col {
                    replacements.push(Replacement {
                        start: second.start,
                        end: second.end,
                        text: alt2,
                    });
                }
                return;
            }
            // Rewrite the whole token when the Sheet qualifier changes.
            let mut whole = String::new();
            let prefix_end = token.prefixes.first().map_or(first.start, |p| p.bang_end);
            if needs_prefix {
                whole.push_str(&quote_sheet_name(dest_sheet));
                whole.push('!');
            } else if prefix_changed {
                whole.push_str(&quote_sheet_name(dest_sheet));
                let prefix = &token.prefixes[0];
                whole.extend(chars[prefix.name_end..prefix.bang_end].iter());
            } else {
                whole.extend(chars[token.span_start..prefix_end].iter());
            }
            whole.extend(chars[prefix_end..first.start].iter());
            whole.push_str(&alt1);
            whole.extend(chars[first.end..second.start].iter());
            if let Some(second_prefix) = token.prefixes.get(1) {
                if sheet_names_equal(&second_prefix.name, dest_sheet) {
                    whole.extend(chars[second_prefix.start..second_prefix.name_end].iter());
                } else {
                    whole.push_str(&quote_sheet_name(dest_sheet));
                }
                whole.extend(chars[second_prefix.name_end..second_prefix.bang_end].iter());
            }
            whole.push_str(&alt2);
            replacements.push(Replacement {
                start: token.span_start,
                end: token.span_end,
                text: whole,
            });
        }
        RefKind::WholeColumns(_, _) | RefKind::WholeRows(_, _) => {}
    }
}

fn skip_double_quoted(chars: &[char], start: usize) -> usize {
    let mut index = start + 1;
    while index < chars.len() {
        if chars[index] == '"' {
            if index + 1 < chars.len() && chars[index + 1] == '"' {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    chars.len()
}

fn skip_quoted_end(chars: &[char], start: usize) -> usize {
    let mut index = start + 1;
    while index < chars.len() {
        if chars[index] == '\'' {
            if index + 1 < chars.len() && chars[index + 1] == '\'' {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    chars.len()
}

fn sheets_match(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn sheet_names_equal(a: &str, b: &str) -> bool {
    sheets_match(a, b)
}

fn is_boundary_before(chars: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let previous = chars[index - 1];
    !(previous.is_alphanumeric() || previous == '_' || previous == '.' || previous == '$')
}

fn is_ref_boundary_after(chars: &[char], index: usize) -> bool {
    let Some(&next) = chars.get(index) else {
        return true;
    };
    !(next.is_alphanumeric() || next == '_' || next == '.' || next == '$' || next == '(')
}

fn is_sheet_name_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '.'
}

fn parse_quoted_prefix(chars: &[char], start: usize) -> Option<Prefix> {
    if chars.get(start) != Some(&'\'') {
        return None;
    }
    let mut index = start + 1;
    let mut name = String::new();
    let mut closed = false;
    while index < chars.len() {
        if chars[index] == '\'' {
            if index + 1 < chars.len() && chars[index + 1] == '\'' {
                name.push('\'');
                index += 2;
            } else {
                index += 1;
                closed = true;
                break;
            }
        } else {
            name.push(chars[index]);
            index += 1;
        }
    }
    if !closed {
        return None;
    }
    let name_end = index;
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    if chars.get(index) != Some(&'!') {
        return None;
    }
    let bang_end = index + 1;
    Some(Prefix {
        start,
        name_end,
        name,
        bang_end,
    })
}

fn parse_unquoted_prefix(chars: &[char], start: usize) -> Option<Prefix> {
    let first = *chars.get(start)?;
    if !(first.is_alphabetic() || first == '_') {
        return None;
    }
    let mut index = start + 1;
    while index < chars.len() && is_sheet_name_char(chars[index]) {
        index += 1;
    }
    let name_end = index;
    let name: String = chars[start..name_end].iter().collect();
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    if chars.get(index) != Some(&'!') {
        return None;
    }
    Some(Prefix {
        start,
        name_end,
        name,
        bang_end: index + 1,
    })
}

fn parse_token_with_quoted_prefix(chars: &[char], start: usize) -> Option<RefToken> {
    let prefix = parse_quoted_prefix(chars, start)?;
    parse_token_after_prefix(chars, start, prefix)
}

fn parse_token_with_unquoted_prefix(chars: &[char], start: usize) -> Option<RefToken> {
    if let Some(prefix) = parse_unquoted_prefix(chars, start) {
        return parse_token_after_prefix(chars, start, prefix);
    }
    parse_bare_token(chars, start, None)
}

fn parse_token_after_prefix(chars: &[char], start: usize, prefix: Prefix) -> Option<RefToken> {
    let mut index = prefix.bang_end;
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    parse_bare_token(chars, index, Some(prefix)).map(|mut token| {
        token.span_start = start;
        token
    })
}

fn parse_bare_token(chars: &[char], start: usize, prefix: Option<Prefix>) -> Option<RefToken> {
    let mut prefixes = Vec::new();
    if let Some(prefix) = prefix {
        prefixes.push(prefix);
    }
    if let Some((kind, extra, end)) = parse_cell_or_range(chars, start) {
        prefixes.extend(extra);
        return Some(RefToken {
            prefixes,
            kind,
            span_start: start,
            span_end: end,
        });
    }
    if let Some((kind, end)) = parse_whole_columns(chars, start) {
        return Some(RefToken {
            prefixes,
            kind,
            span_start: start,
            span_end: end,
        });
    }
    if let Some((kind, end)) = parse_whole_rows(chars, start) {
        return Some(RefToken {
            prefixes,
            kind,
            span_start: start,
            span_end: end,
        });
    }
    None
}

fn skip_spaces(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    index
}

fn parse_column_letters(chars: &[char], start: usize, end: usize) -> Option<u32> {
    if start == end {
        return None;
    }
    let mut value: u32 = 0;
    for &ch in &chars[start..end] {
        if !ch.is_ascii_alphabetic() {
            return None;
        }
        let digit = u32::from(ch.to_ascii_uppercase() as u8 - b'A' + 1);
        value = value.checked_mul(26)?.checked_add(digit)?;
        if value > MAX_COLUMNS {
            return None;
        }
    }
    Some(value)
}

fn parse_row_digits(chars: &[char], start: usize, end: usize) -> Option<u32> {
    if start == end {
        return None;
    }
    let mut value: u32 = 0;
    for &ch in &chars[start..end] {
        if !ch.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(ch.to_digit(10)?)?;
        if value > MAX_ROWS {
            return None;
        }
    }
    if value == 0 {
        return None;
    }
    Some(value)
}

fn parse_cell_endpoint(chars: &[char], start: usize) -> Option<CellEndpoint> {
    let mut index = start;
    let mut abs_col = false;
    if chars.get(index) == Some(&'$') {
        abs_col = true;
        index += 1;
    }
    let col_start = index;
    while index < chars.len() && chars[index].is_ascii_alphabetic() {
        index += 1;
    }
    let col_end = index;
    let col = parse_column_letters(chars, col_start, col_end)?;
    let mut abs_row = false;
    if chars.get(index) == Some(&'$') {
        abs_row = true;
        index += 1;
    }
    let row_start = index;
    while index < chars.len() && chars[index].is_ascii_digit() {
        index += 1;
    }
    let row_end = index;
    let row = parse_row_digits(chars, row_start, row_end)?;
    let canonical = chars[col_start..col_end]
        .iter()
        .all(|ch| ch.is_ascii_lowercase())
        || chars[col_start..col_end]
            .iter()
            .all(|ch| ch.is_ascii_uppercase());
    let canonical =
        canonical && chars[row_start..row_end].iter().collect::<String>() == row.to_string();
    Some(CellEndpoint {
        start,
        end: index,
        abs_col,
        col,
        col_start,
        col_end,
        abs_row,
        row,
        row_start,
        row_end,
        canonical,
    })
}

fn parse_prefixed_cell_endpoint(
    chars: &[char],
    start: usize,
) -> Option<(Option<Prefix>, CellEndpoint)> {
    let mut index = start;
    let mut prefix = None;
    if chars.get(index) == Some(&'\'') {
        let quoted = parse_quoted_prefix(chars, index)?;
        index = quoted.bang_end;
        prefix = Some(quoted);
    } else if let Some(unquoted) = parse_unquoted_prefix(chars, index) {
        index = unquoted.bang_end;
        prefix = Some(unquoted);
    }
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    parse_cell_endpoint(chars, index).map(|endpoint| (prefix, endpoint))
}

fn parse_cell_or_range(chars: &[char], start: usize) -> Option<(RefKind, Vec<Prefix>, usize)> {
    let first = parse_cell_endpoint(chars, start)?;
    if chars.get(first.end) == Some(&'#') && is_ref_boundary_after(chars, first.end + 1) {
        let end = first.end + 1;
        return Some((RefKind::Cell(first), Vec::new(), end));
    }
    let after_first = skip_spaces(chars, first.end);
    if chars.get(after_first) == Some(&':') {
        let second_start = skip_spaces(chars, after_first + 1);
        if let Some((second_prefix, second)) = parse_prefixed_cell_endpoint(chars, second_start)
            && is_ref_boundary_after(chars, second.end)
        {
            let mut extra = Vec::new();
            if let Some(prefix) = second_prefix {
                extra.push(prefix);
            }
            let end = second.end;
            return Some((RefKind::CellRange(first, second), extra, end));
        }
        return Some((RefKind::Cell(first.clone()), Vec::new(), first.end));
    }
    if !is_ref_boundary_after(chars, first.end) {
        return None;
    }
    let end = first.end;
    Some((RefKind::Cell(first), Vec::new(), end))
}

fn parse_col_endpoint(chars: &[char], start: usize) -> Option<ColEndpoint> {
    let mut index = start;
    let mut abs = false;
    if chars.get(index) == Some(&'$') {
        abs = true;
        index += 1;
    }
    let col_start = index;
    while index < chars.len() && chars[index].is_ascii_alphabetic() {
        index += 1;
    }
    let col_end = index;
    let col = parse_column_letters(chars, col_start, col_end)?;
    let canonical = chars[col_start..col_end]
        .iter()
        .all(|ch| ch.is_ascii_lowercase())
        || chars[col_start..col_end]
            .iter()
            .all(|ch| ch.is_ascii_uppercase());
    Some(ColEndpoint {
        start,
        end: index,
        abs,
        col,
        col_start,
        col_end,
        canonical,
    })
}

fn parse_whole_columns(chars: &[char], start: usize) -> Option<(RefKind, usize)> {
    let first = parse_col_endpoint(chars, start)?;
    let cursor = skip_spaces(chars, first.end);
    if chars.get(cursor) != Some(&':') {
        return None;
    }
    let second_start = skip_spaces(chars, cursor + 1);
    let second = parse_col_endpoint(chars, second_start)?;
    if !is_ref_boundary_after(chars, second.end) {
        return None;
    }
    let end = second.end;
    Some((RefKind::WholeColumns(first, second), end))
}

fn parse_row_endpoint(chars: &[char], start: usize) -> Option<RowEndpoint> {
    let mut index = start;
    let mut abs = false;
    if chars.get(index) == Some(&'$') {
        abs = true;
        index += 1;
    }
    let row_start = index;
    while index < chars.len() && chars[index].is_ascii_digit() {
        index += 1;
    }
    let row_end = index;
    let row = parse_row_digits(chars, row_start, row_end)?;
    let canonical = chars[row_start..row_end].iter().collect::<String>() == row.to_string();
    Some(RowEndpoint {
        start,
        end: index,
        abs,
        row,
        row_start,
        row_end,
        canonical,
    })
}

fn parse_whole_rows(chars: &[char], start: usize) -> Option<(RefKind, usize)> {
    let first = parse_row_endpoint(chars, start)?;
    let cursor = skip_spaces(chars, first.end);
    if chars.get(cursor) != Some(&':') {
        return None;
    }
    let second_start = skip_spaces(chars, cursor + 1);
    let second = parse_row_endpoint(chars, second_start)?;
    if !is_ref_boundary_after(chars, second.end) {
        return None;
    }
    let end = second.end;
    Some((RefKind::WholeRows(first, second), end))
}

#[derive(Clone, Copy)]
enum Axis {
    Rows,
    Columns,
}

#[derive(Clone, Copy)]
enum AxisEdit {
    Insert { axis: Axis, at: u32, count: u32 },
    Delete { axis: Axis, at: u32, count: u32 },
}

impl AxisEdit {
    fn axis(&self) -> Axis {
        match self {
            Self::Insert { axis, .. } | Self::Delete { axis, .. } => *axis,
        }
    }
}

fn move_single_axis(value: u32, edit: AxisEdit) -> SingleMove {
    let limit = match edit.axis() {
        Axis::Rows => MAX_ROWS,
        Axis::Columns => MAX_COLUMNS,
    };
    match edit {
        AxisEdit::Insert { at, count, .. } => {
            if value >= at {
                match value.checked_add(count) {
                    Some(new) if new <= limit => SingleMove::At(new),
                    _ => SingleMove::OutOfBounds,
                }
            } else {
                SingleMove::At(value)
            }
        }
        AxisEdit::Delete { at, count, .. } => {
            let end = at + count - 1;
            if value >= at && value <= end {
                SingleMove::Gone
            } else if value > end {
                SingleMove::At(value - count)
            } else {
                SingleMove::At(value)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SingleMove {
    At(u32),
    Gone,
    OutOfBounds,
}

fn move_range(low: u32, high: u32, edit: AxisEdit) -> RangeMove {
    let limit = match edit.axis() {
        Axis::Rows => MAX_ROWS,
        Axis::Columns => MAX_COLUMNS,
    };
    match edit {
        AxisEdit::Insert { at, count, .. } => {
            let shift = |value: u32| -> u32 {
                if value >= at {
                    value.checked_add(count).unwrap_or(limit).min(limit)
                } else {
                    value
                }
            };
            let new_low = shift(low);
            let new_high = shift(high);
            RangeMove::At(new_low.min(new_high), new_low.max(new_high))
        }
        AxisEdit::Delete { at, count, .. } => {
            let end = at + count - 1;
            if low >= at && high <= end {
                return RangeMove::Gone;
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
            RangeMove::At(new_low, new_high)
        }
    }
}

#[derive(Clone, Copy)]
enum RangeMove {
    At(u32, u32),
    Gone,
}

#[allow(clippy::too_many_arguments)]
fn transform_token(
    chars: &[char],
    token: &RefToken,
    edit: AxisEdit,
    replacements: &mut Vec<Replacement>,
    introduced_ref_error: &mut bool,
    range_extent_changed: &mut bool,
    _out_of_bounds: &mut bool,
) {
    match &token.kind {
        RefKind::Cell(ep) => match edit.axis() {
            Axis::Rows => match move_single_axis(ep.row, edit) {
                SingleMove::At(new_row) => {
                    if new_row != ep.row {
                        replacements.push(Replacement {
                            start: ep.start,
                            end: ep.end,
                            text: render_cell_endpoint(chars, ep, new_row, ep.col),
                        });
                    }
                }
                SingleMove::Gone => {
                    replacements.push(Replacement {
                        start: token.span_start,
                        end: token.span_end,
                        text: "#REF!".to_owned(),
                    });
                    *introduced_ref_error = true;
                }
                SingleMove::OutOfBounds => {
                    replacements.push(Replacement {
                        start: token.span_start,
                        end: token.span_end,
                        text: "#REF!".to_owned(),
                    });
                    *introduced_ref_error = true;
                }
            },
            Axis::Columns => match move_single_axis(ep.col, edit) {
                SingleMove::At(new_col) => {
                    if new_col != ep.col {
                        replacements.push(Replacement {
                            start: ep.start,
                            end: ep.end,
                            text: render_cell_endpoint(chars, ep, ep.row, new_col),
                        });
                    }
                }
                SingleMove::Gone => {
                    replacements.push(Replacement {
                        start: token.span_start,
                        end: token.span_end,
                        text: "#REF!".to_owned(),
                    });
                    *introduced_ref_error = true;
                }
                SingleMove::OutOfBounds => {
                    replacements.push(Replacement {
                        start: token.span_start,
                        end: token.span_end,
                        text: "#REF!".to_owned(),
                    });
                    *introduced_ref_error = true;
                }
            },
        },
        RefKind::CellRange(first, second) => match edit.axis() {
            Axis::Rows => {
                let moved = move_range(first.row.min(second.row), first.row.max(second.row), edit);
                match moved {
                    RangeMove::Gone => {
                        replacements.push(Replacement {
                            start: token.span_start,
                            end: token.span_end,
                            text: "#REF!".to_owned(),
                        });
                        *introduced_ref_error = true;
                    }
                    RangeMove::At(new_low, new_high) => {
                        let old_low = first.row.min(second.row);
                        let old_high = first.row.max(second.row);
                        if new_high - new_low != old_high - old_low {
                            *range_extent_changed = true;
                        }
                        let (new_first, new_second) = if first.row <= second.row {
                            (new_low, new_high)
                        } else {
                            (new_high, new_low)
                        };
                        if new_first != first.row {
                            replacements.push(Replacement {
                                start: first.start,
                                end: first.end,
                                text: render_cell_endpoint(chars, first, new_first, first.col),
                            });
                        }
                        if new_second != second.row {
                            replacements.push(Replacement {
                                start: second.start,
                                end: second.end,
                                text: render_cell_endpoint(chars, second, new_second, second.col),
                            });
                        }
                    }
                }
            }
            Axis::Columns => {
                let moved = move_range(first.col.min(second.col), first.col.max(second.col), edit);
                match moved {
                    RangeMove::Gone => {
                        replacements.push(Replacement {
                            start: token.span_start,
                            end: token.span_end,
                            text: "#REF!".to_owned(),
                        });
                        *introduced_ref_error = true;
                    }
                    RangeMove::At(new_low, new_high) => {
                        let old_low = first.col.min(second.col);
                        let old_high = first.col.max(second.col);
                        if new_high - new_low != old_high - old_low {
                            *range_extent_changed = true;
                        }
                        let (new_first, new_second) = if first.col <= second.col {
                            (new_low, new_high)
                        } else {
                            (new_high, new_low)
                        };
                        if new_first != first.col {
                            replacements.push(Replacement {
                                start: first.start,
                                end: first.end,
                                text: render_cell_endpoint(chars, first, first.row, new_first),
                            });
                        }
                        if new_second != second.col {
                            replacements.push(Replacement {
                                start: second.start,
                                end: second.end,
                                text: render_cell_endpoint(chars, second, second.row, new_second),
                            });
                        }
                    }
                }
            }
        },
        RefKind::WholeColumns(first, second) => {
            if !matches!(edit.axis(), Axis::Columns) {
                return;
            }
            let moved = move_range(first.col.min(second.col), first.col.max(second.col), edit);
            match moved {
                RangeMove::Gone => {
                    replacements.push(Replacement {
                        start: token.span_start,
                        end: token.span_end,
                        text: "#REF!".to_owned(),
                    });
                    *introduced_ref_error = true;
                }
                RangeMove::At(new_low, new_high) => {
                    let old_low = first.col.min(second.col);
                    let old_high = first.col.max(second.col);
                    if new_high - new_low != old_high - old_low {
                        *range_extent_changed = true;
                    }
                    let (new_first, new_second) = if first.col <= second.col {
                        (new_low, new_high)
                    } else {
                        (new_high, new_low)
                    };
                    if new_first != first.col {
                        replacements.push(Replacement {
                            start: first.start,
                            end: first.end,
                            text: render_col_endpoint(chars, first, new_first),
                        });
                    }
                    if new_second != second.col {
                        replacements.push(Replacement {
                            start: second.start,
                            end: second.end,
                            text: render_col_endpoint(chars, second, new_second),
                        });
                    }
                }
            }
        }
        RefKind::WholeRows(first, second) => {
            if !matches!(edit.axis(), Axis::Rows) {
                return;
            }
            let moved = move_range(first.row.min(second.row), first.row.max(second.row), edit);
            match moved {
                RangeMove::Gone => {
                    replacements.push(Replacement {
                        start: token.span_start,
                        end: token.span_end,
                        text: "#REF!".to_owned(),
                    });
                    *introduced_ref_error = true;
                }
                RangeMove::At(new_low, new_high) => {
                    let old_low = first.row.min(second.row);
                    let old_high = first.row.max(second.row);
                    if new_high - new_low != old_high - old_low {
                        *range_extent_changed = true;
                    }
                    let (new_first, new_second) = if first.row <= second.row {
                        (new_low, new_high)
                    } else {
                        (new_high, new_low)
                    };
                    if new_first != first.row {
                        replacements.push(Replacement {
                            start: first.start,
                            end: first.end,
                            text: render_row_endpoint(chars, first, new_first),
                        });
                    }
                    if new_second != second.row {
                        replacements.push(Replacement {
                            start: second.start,
                            end: second.end,
                            text: render_row_endpoint(chars, second, new_second),
                        });
                    }
                }
            }
        }
    }
}

fn column_case_lower(chars: &[char], start: usize, end: usize) -> bool {
    let mut any = false;
    for &ch in &chars[start..end] {
        if ch.is_ascii_alphabetic() {
            any = true;
            if ch.is_ascii_uppercase() {
                return false;
            }
        }
    }
    any
}

fn column_letters(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        let remainder = (column - 1) % 26;
        letters.push((b'A' + remainder as u8) as char);
        column = (column - 1) / 26;
    }
    letters.iter().rev().collect()
}

fn render_cell_endpoint(chars: &[char], ep: &CellEndpoint, new_row: u32, new_col: u32) -> String {
    let mut out = String::new();
    if ep.abs_col {
        out.push('$');
    }
    if new_col == ep.col {
        out.extend(chars[ep.col_start..ep.col_end].iter());
    } else {
        let letters = column_letters(new_col);
        if column_case_lower(chars, ep.col_start, ep.col_end) {
            out.push_str(&letters.to_ascii_lowercase());
        } else {
            out.push_str(&letters);
        }
    }
    if ep.abs_row {
        out.push('$');
    }
    if new_row == ep.row {
        out.extend(chars[ep.row_start..ep.row_end].iter());
    } else {
        out.push_str(&new_row.to_string());
    }
    out
}

fn render_col_endpoint(chars: &[char], ep: &ColEndpoint, new_col: u32) -> String {
    let mut out = String::new();
    if ep.abs {
        out.push('$');
    }
    if new_col == ep.col {
        out.extend(chars[ep.col_start..ep.col_end].iter());
    } else {
        let letters = column_letters(new_col);
        if column_case_lower(chars, ep.col_start, ep.col_end) {
            out.push_str(&letters.to_ascii_lowercase());
        } else {
            out.push_str(&letters);
        }
    }
    out
}

fn render_row_endpoint(chars: &[char], ep: &RowEndpoint, new_row: u32) -> String {
    let mut out = String::new();
    if ep.abs {
        out.push('$');
    }
    if new_row == ep.row {
        out.extend(chars[ep.row_start..ep.row_end].iter());
    } else {
        out.push_str(&new_row.to_string());
    }
    out
}

fn sheet_name_needs_quotes(name: &str) -> bool {
    if name.is_empty() {
        return true;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    if !(first.is_alphabetic() || first == '_') {
        return true;
    }
    if name
        .chars()
        .any(|ch| !(ch.is_alphanumeric() || ch == '_' || ch == '.'))
    {
        return true;
    }
    let letters_end = name
        .find(|ch: char| !ch.is_ascii_alphabetic())
        .unwrap_or(name.len());
    letters_end > 0
        && letters_end < name.len()
        && name[letters_end..].chars().all(|ch| ch.is_ascii_digit())
}

/// Quotes a Sheet name for a formula reference when needed, doubling apostrophes.
#[must_use]
pub fn quote_sheet_name(name: &str) -> String {
    if sheet_name_needs_quotes(name) {
        format!("'{}'", name.replace('\'', "''"))
    } else {
        name.to_owned()
    }
}

/// Row movement for one sort operation.
pub(crate) struct SortReferenceMap<'a> {
    pub(crate) sheet: &'a str,
    pub(crate) range: CellRange,
    pub(crate) heading_row: bool,
    pub(crate) row_map: &'a BTreeMap<u32, u32>,
}

impl SortReferenceMap<'_> {
    fn first_data_row(&self) -> u32 {
        if self.heading_row {
            self.range.start.row.saturating_add(1)
        } else {
            self.range.start.row
        }
    }

    fn last_data_row(&self) -> u32 {
        self.range.end.row
    }

    fn data_rows(&self) -> u32 {
        self.last_data_row()
            .saturating_sub(self.first_data_row())
            .saturating_add(1)
    }

    fn row_is_moved(&self, row: u32) -> bool {
        row >= self.first_data_row() && row <= self.last_data_row()
    }

    fn cell_is_moved(&self, row: u32, column: u32) -> bool {
        self.row_is_moved(row)
            && column >= self.range.start.column
            && column <= self.range.end.column
    }
}

/// Rewrites a formula in a moved row so references to its own row inside the
/// sorted range follow it. References to other rows of the range refuse the sort.
pub(crate) fn rewrite_formula_for_sort(
    text: &str,
    context_sheet: &str,
    formula_row: u32,
    sort: &SortReferenceMap<'_>,
) -> Result<RewriteOutcome, String> {
    let Some(&own_new_row) = sort.row_map.get(&formula_row) else {
        return Ok(RewriteOutcome {
            text: text.to_owned(),
            changed: false,
            introduced_ref_error: false,
            range_extent_changed: false,
            out_of_bounds: false,
            noncanonical: false,
        });
    };
    let chars: Vec<char> = text.chars().collect();
    let mut replacements: Vec<Replacement> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            index = skip_double_quoted(&chars, index);
            continue;
        }
        if ch == '\'' {
            let quoted_end = skip_quoted_end(&chars, index);
            if !is_boundary_before(&chars, index) {
                index = quoted_end;
                continue;
            }
            if let Some(token) = parse_token_with_quoted_prefix(&chars, index) {
                let token_end = token.span_end.max(quoted_end);
                handle_sort_token(
                    &chars,
                    &token,
                    context_sheet,
                    formula_row,
                    own_new_row,
                    sort,
                    &mut replacements,
                )?;
                index = token_end;
                continue;
            }
            index = quoted_end;
            continue;
        }
        if !is_boundary_before(&chars, index) {
            index += 1;
            continue;
        }
        if let Some(token) = parse_token_with_unquoted_prefix(&chars, index) {
            let end = token.span_end;
            handle_sort_token(
                &chars,
                &token,
                context_sheet,
                formula_row,
                own_new_row,
                sort,
                &mut replacements,
            )?;
            index = end;
            continue;
        }
        index += 1;
    }
    replacements.sort_by_key(|replacement| std::cmp::Reverse(replacement.start));
    let mut changed_replacements = Vec::new();
    let mut last_start = usize::MAX;
    for replacement in replacements {
        if replacement.end > last_start {
            continue;
        }
        let original: String = chars[replacement.start..replacement.end].iter().collect();
        if original != replacement.text {
            last_start = replacement.start;
            changed_replacements.push(replacement);
        }
    }
    let changed = !changed_replacements.is_empty();
    if !changed {
        return Ok(RewriteOutcome {
            text: text.to_owned(),
            changed: false,
            introduced_ref_error: false,
            range_extent_changed: false,
            out_of_bounds: false,
            noncanonical: false,
        });
    }
    let mut output: Vec<char> = Vec::with_capacity(chars.len());
    let mut cursor = 0;
    for replacement in changed_replacements.iter().rev() {
        output.extend(chars[cursor..replacement.start].iter().copied());
        output.extend(replacement.text.chars());
        cursor = replacement.end;
    }
    output.extend(chars[cursor..].iter().copied());
    Ok(RewriteOutcome {
        text: output.into_iter().collect(),
        changed: true,
        introduced_ref_error: false,
        range_extent_changed: false,
        out_of_bounds: false,
        noncanonical: false,
    })
}

fn sort_range_text(first: &CellEndpoint, second: &CellEndpoint) -> String {
    format!(
        "{}:{}",
        CellRef::new(first.row, first.col).to_a1(),
        CellRef::new(second.row, second.col).to_a1()
    )
}

fn sort_rows_text(first: &RowEndpoint, second: &RowEndpoint) -> String {
    format!("{}:{}", first.row, second.row)
}

fn sort_cols_text(first: &ColEndpoint, second: &ColEndpoint) -> String {
    format!(
        "{}:{}",
        column_letters(first.col),
        column_letters(second.col)
    )
}

#[allow(clippy::too_many_arguments)]
fn handle_sort_token(
    chars: &[char],
    token: &RefToken,
    context_sheet: &str,
    formula_row: u32,
    own_new_row: u32,
    sort: &SortReferenceMap<'_>,
    replacements: &mut Vec<Replacement>,
) -> Result<(), String> {
    let target = token
        .prefixes
        .first()
        .map_or(context_sheet, |prefix| prefix.name.as_str());
    if !sheet_names_equal(target, sort.sheet) {
        return Ok(());
    }
    match &token.kind {
        RefKind::Cell(ep) => {
            if !sort.cell_is_moved(ep.row, ep.col) {
                return Ok(());
            }
            if ep.row != formula_row {
                return Err(format!(
                    "refers to {} in another row of the sort range",
                    CellRef::new(ep.row, ep.col).to_a1()
                ));
            }
            if own_new_row != ep.row {
                replacements.push(Replacement {
                    start: ep.start,
                    end: ep.end,
                    text: render_cell_endpoint(chars, ep, own_new_row, ep.col),
                });
            }
        }
        RefKind::CellRange(first, second) => {
            let low_row = first.row.min(second.row);
            let high_row = first.row.max(second.row);
            let low_col = first.col.min(second.col);
            let high_col = first.col.max(second.col);
            let moved_rows_low = low_row.max(sort.first_data_row());
            let moved_rows_high = high_row.min(sort.last_data_row());
            let moved_cols_low = low_col.max(sort.range.start.column);
            let moved_cols_high = high_col.min(sort.range.end.column);
            if moved_rows_low > moved_rows_high || moved_cols_low > moved_cols_high {
                return Ok(());
            }
            let only_own_row = low_row == formula_row && high_row == formula_row;
            if !only_own_row {
                let hits_other_row = moved_rows_low <= formula_row.saturating_sub(1)
                    || moved_rows_high >= formula_row.saturating_add(1);
                if hits_other_row {
                    return Err(format!(
                        "refers to {} in another row of the sort range",
                        sort_range_text(first, second)
                    ));
                }
                return Err(format!(
                    "refers to {} which only partly overlaps the sort range",
                    sort_range_text(first, second)
                ));
            }
            if moved_cols_low != low_col || moved_cols_high != high_col {
                return Err(format!(
                    "refers to {} which only partly overlaps the sort range",
                    sort_range_text(first, second)
                ));
            }
            if own_new_row != first.row {
                replacements.push(Replacement {
                    start: first.start,
                    end: first.end,
                    text: render_cell_endpoint(chars, first, own_new_row, first.col),
                });
            }
            if own_new_row != second.row {
                replacements.push(Replacement {
                    start: second.start,
                    end: second.end,
                    text: render_cell_endpoint(chars, second, own_new_row, second.col),
                });
            }
        }
        RefKind::WholeColumns(first, second) => {
            let low = first.col.min(second.col);
            let high = first.col.max(second.col);
            let overlaps = low <= sort.range.end.column && high >= sort.range.start.column;
            if !overlaps {
                return Ok(());
            }
            if sort.data_rows() > 1 {
                return Err(format!(
                    "refers to columns {} which include another row of the sort range",
                    sort_cols_text(first, second)
                ));
            }
            return Err(format!(
                "refers to columns {} which only partly overlap the sort range",
                sort_cols_text(first, second)
            ));
        }
        RefKind::WholeRows(first, second) => {
            let low = first.row.min(second.row);
            let high = first.row.max(second.row);
            let moved_low = low.max(sort.first_data_row());
            let moved_high = high.min(sort.last_data_row());
            if moved_low > moved_high {
                return Ok(());
            }
            if low != high {
                let hits_other_row = moved_low < formula_row
                    || moved_high > formula_row
                    || low != moved_low
                    || high != moved_high;
                if hits_other_row {
                    return Err(format!(
                        "refers to rows {} which include another row of the sort range",
                        sort_rows_text(first, second)
                    ));
                }
                return Err(format!(
                    "refers to rows {} which only partly overlap the sort range",
                    sort_rows_text(first, second)
                ));
            }
            if low != formula_row {
                return Err(format!(
                    "refers to row {} in another row of the sort range",
                    low
                ));
            }
            if own_new_row != first.row {
                replacements.push(Replacement {
                    start: first.start,
                    end: first.end,
                    text: render_row_endpoint(chars, first, own_new_row),
                });
            }
            if own_new_row != second.row {
                replacements.push(Replacement {
                    start: second.start,
                    end: second.end,
                    text: render_row_endpoint(chars, second, own_new_row),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_rows(text: &str, sheet: &str, at: u32, count: u32) -> String {
        rewrite_formula(
            text,
            "Sheet1",
            &ReferenceEdit::InsertRows {
                sheet: sheet.to_owned(),
                at,
                count,
            },
        )
        .text
    }

    fn delete_rows(text: &str, sheet: &str, at: u32, count: u32) -> String {
        rewrite_formula(
            text,
            "Sheet1",
            &ReferenceEdit::DeleteRows {
                sheet: sheet.to_owned(),
                at,
                count,
            },
        )
        .text
    }

    fn insert_columns(text: &str, sheet: &str, at: u32, count: u32) -> String {
        rewrite_formula(
            text,
            "Sheet1",
            &ReferenceEdit::InsertColumns {
                sheet: sheet.to_owned(),
                at,
                count,
            },
        )
        .text
    }

    fn delete_columns(text: &str, sheet: &str, at: u32, count: u32) -> String {
        rewrite_formula(
            text,
            "Sheet1",
            &ReferenceEdit::DeleteColumns {
                sheet: sheet.to_owned(),
                at,
                count,
            },
        )
        .text
    }

    #[test]
    fn rewrites_only_moved_references_and_preserves_text_style() {
        assert_eq!(insert_rows("=A1+$B$2+c3", "Sheet1", 1, 1), "=A2+$B$3+c4");
        assert_eq!(
            insert_rows("= sum( a1 : a4 ) + 1", "Sheet1", 1, 1),
            "= sum( a2 : a5 ) + 1"
        );
        assert_eq!(
            insert_rows(r#"=A1&"A1"&'Other'!A1"#, "Sheet1", 1, 1),
            r#"=A2&"A1"&'Other'!A1"#
        );
        assert_eq!(
            insert_rows("=SUM(Other!A1:A4)", "Sheet1", 1, 1),
            "=SUM(Other!A1:A4)"
        );
        assert_eq!(
            insert_rows("='Other'!A1+Sheet1!A1", "Other", 1, 3),
            "='Other'!A4+Sheet1!A1"
        );
    }

    #[test]
    fn whole_columns_and_rows_follow_only_their_axis() {
        assert_eq!(
            insert_rows("=SUM(A:A)+SUM(1:1)", "Sheet1", 1, 2),
            "=SUM(A:A)+SUM(3:3)"
        );
        assert_eq!(
            insert_columns("=SUM(A:A)+SUM(1:1)", "Sheet1", 1, 2),
            "=SUM(C:C)+SUM(1:1)"
        );
        assert_eq!(delete_rows("=SUM(5:8)", "Sheet1", 5, 1), "=SUM(5:7)");
        assert_eq!(delete_rows("=SUM(5:8)", "Sheet1", 5, 4), "=SUM(#REF!)");
        assert_eq!(delete_columns("=SUM(B:E)", "Sheet1", 2, 4), "=SUM(#REF!)");
    }

    #[test]
    fn ranges_expand_and_shrink_correctly() {
        assert_eq!(insert_rows("=SUM(A1:A4)", "Sheet1", 2, 1), "=SUM(A1:A5)");
        assert_eq!(insert_rows("=SUM(A1:A4)", "Sheet1", 4, 1), "=SUM(A1:A5)");
        assert_eq!(insert_rows("=SUM(A1:A4)", "Sheet1", 1, 1), "=SUM(A2:A5)");
        assert_eq!(insert_rows("=SUM(A1:A4)", "Sheet1", 5, 1), "=SUM(A1:A4)");
        assert_eq!(delete_rows("=SUM(A5:A8)", "Sheet1", 5, 1), "=SUM(A5:A7)");
        assert_eq!(delete_rows("=SUM(A5:A8)", "Sheet1", 8, 1), "=SUM(A5:A7)");
        assert_eq!(delete_rows("=SUM(A5:A8)", "Sheet1", 6, 2), "=SUM(A5:A6)");
        assert_eq!(delete_rows("=SUM(A5:A8)", "Sheet1", 5, 4), "=SUM(#REF!)");
        assert_eq!(delete_rows("=SUM(A5:A8)", "Sheet1", 3, 4), "=SUM(A3:A4)");
        assert_eq!(delete_rows("=A5*2", "Sheet1", 5, 1), "=#REF!*2");
    }

    #[test]
    fn quoted_and_cell_like_sheet_names_rewrite_and_delete() {
        let rename = |text: &str, old: &str, new: &str| {
            rewrite_formula(
                text,
                "Sheet1",
                &ReferenceEdit::RenameSheet {
                    old_name: old.to_owned(),
                    new_name: new.to_owned(),
                },
            )
            .text
        };
        assert_eq!(
            rename("='My Sheet'!A1+Budget!B2", "Budget", "Plan"),
            "='My Sheet'!A1+Plan!B2"
        );
        assert_eq!(rename("='It''s'!A1", "It's", "New Name"), "='New Name'!A1");
        assert_eq!(rename("='a1'!B2", "A1", "B1"), "='B1'!B2");
        let delete = rewrite_formula(
            "='It''s'!A1+sum!B2",
            "Sheet1",
            &ReferenceEdit::DeleteSheet {
                name: "IT'S".to_owned(),
            },
        );
        assert_eq!(delete.text, "=#REF!+sum!B2");
        assert!(delete.introduced_ref_error);
    }

    #[test]
    fn strings_and_positions_rules() {
        assert_eq!(
            insert_rows(r#"=INDIRECT("A5")"#, "Sheet1", 1, 1),
            r#"=INDIRECT("A5")"#
        );
        let outcome = insert_rows("=A1+1", "Sheet1", 1, 1);
        assert!(outcome.contains("A2"));
        assert!(!formula_result_may_change("=A1+1"));
        assert!(formula_result_may_change("=ROW()"));
        assert!(formula_result_may_change(r#"=INDIRECT("A5")"#));
        assert!(formula_result_may_change("=NOW()"));
        assert!(!formula_result_may_change(r#"="ROW()""#));
    }

    #[test]
    fn rewrites_left_cells_before_non_cell_range_operators_and_never_inside_quotes() {
        let insert_rows = |text: &str, sheet: &str| {
            rewrite_formula(
                text,
                "Calc",
                &ReferenceEdit::InsertRows {
                    sheet: sheet.to_owned(),
                    at: 1,
                    count: 1,
                },
            )
            .text
        };
        assert_eq!(
            insert_rows("=SUM(A2:INDEX(A:A,5))", "Calc"),
            "=SUM(A3:INDEX(A:A,5))"
        );
        assert_eq!(
            insert_rows("=SUM(A2:OFFSET(A2,2,0))", "Calc"),
            "=SUM(A3:OFFSET(A3,2,0))"
        );
        assert_eq!(
            insert_rows("=SUM(Data!A1:Data!A4)", "Data"),
            "=SUM(Data!A2:Data!A5)"
        );
        assert_eq!(
            insert_rows("=SUM('Q1 2024'!A2:INDEX(A:A,5))", "Q1 2024"),
            "=SUM('Q1 2024'!A3:INDEX(A:A,5))"
        );
        assert_eq!(
            insert_rows("=SUM('Q1 2024'!A1:A2)", "Q1 2024"),
            "=SUM('Q1 2024'!A2:A3)"
        );
    }

    #[test]
    fn leaves_letters_outside_ascii_and_clamps_ranges_at_the_sheet_edge() {
        assert_eq!(insert_rows("=éA1+A1é+A1", "Sheet1", 1, 1), "=éA1+A1é+A2");
        assert_eq!(
            insert_rows("=COUNTA(A2:A1048576)", "Sheet1", 1, 1),
            "=COUNTA(A3:A1048576)"
        );
        let outcome = rewrite_formula(
            "=A1048576",
            "Sheet1",
            &ReferenceEdit::InsertRows {
                sheet: "Sheet1".to_owned(),
                at: 1,
                count: 1,
            },
        );
        assert_eq!(outcome.text, "=#REF!");
        assert!(outcome.introduced_ref_error);
        let cols = rewrite_formula(
            "=SUM(A1:XFD1)",
            "Sheet1",
            &ReferenceEdit::InsertColumns {
                sheet: "Sheet1".to_owned(),
                at: 1,
                count: 1,
            },
        );
        assert_eq!(cols.text, "=SUM(B1:XFD1)");
    }

    #[test]
    fn scans_formula_references_with_positions_across_syntax() {
        let text = r#"=SUM(A1:B2,'My Sheet'!$C$3,Data!A1#,"A1",{1,2;3,4},SUM('It''s'!D:D),2:4)"#;
        let refs = formula_references(text);
        assert_eq!(refs.len(), 5, "{refs:?}");
        assert_eq!(refs[0].sheet, None);
        assert_eq!(&text[refs[0].start..refs[0].end], "A1:B2");
        assert_eq!(
            refs[0].kind,
            ReferenceKind::Cells {
                start: ReferenceCell {
                    row: 1,
                    column: 1,
                    abs_column: false,
                    abs_row: false
                },
                end: Some(ReferenceCell {
                    row: 2,
                    column: 2,
                    abs_column: false,
                    abs_row: false
                }),
            }
        );
        assert_eq!(refs[1].sheet.as_deref(), Some("My Sheet"));
        assert_eq!(&text[refs[1].start..refs[1].end], "'My Sheet'!$C$3");
        assert_eq!(
            refs[1].kind,
            ReferenceKind::Cells {
                start: ReferenceCell {
                    row: 3,
                    column: 3,
                    abs_column: true,
                    abs_row: true
                },
                end: None,
            }
        );
        assert_eq!(refs[2].sheet.as_deref(), Some("Data"));
        assert_eq!(&text[refs[2].start..refs[2].end], "Data!A1#");
        assert!(refs[2].spill);
        assert_eq!(refs[3].sheet.as_deref(), Some("It's"));
        assert_eq!(&text[refs[3].start..refs[3].end], "'It''s'!D:D");
        assert_eq!(
            refs[3].kind,
            ReferenceKind::Columns {
                start: 4,
                end: 4,
                start_abs: false,
                end_abs: false
            }
        );
        assert_eq!(&text[refs[4].start..refs[4].end], "2:4");
        assert_eq!(
            refs[4].kind,
            ReferenceKind::Rows {
                start: 2,
                end: 4,
                start_abs: false,
                end_abs: false
            }
        );
        let semi = "=IF(A1>0;'A B'!B2,\"x A1\")";
        let spans: Vec<&str> = formula_references(semi)
            .iter()
            .map(|r| &semi[r.start..r.end])
            .collect();
        assert_eq!(spans, vec!["A1", "'A B'!B2"]);
    }
}
