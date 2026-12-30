//! GFM pipe-table codec and editable table model.

use rune::TextEdit;

/// Column alignment marker for a GFM table column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

impl TableAlign {
    /// Cycles `None -> Left -> Center -> Right -> None`.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::Left,
            Self::Left => Self::Center,
            Self::Center => Self::Right,
            Self::Right => Self::None,
        }
    }

    const fn separator(self) -> &'static str {
        match self {
            Self::None => "---",
            Self::Left => ":---",
            Self::Center => ":---:",
            Self::Right => "---:",
        }
    }
}

/// Maximum number of columns accepted from pasted TSV/CSV grid data.
pub const MAX_TABLE_COLS: usize = 24;
/// Maximum number of rows accepted from pasted TSV/CSV grid data.
pub const MAX_TABLE_ROWS: usize = 500;

/// Parses clipboard text as a TSV or RFC 4180 CSV grid suitable for a GFM table.
///
/// TSV is detected when any line contains a tab (ragged rows are padded with empty
/// cells). CSV only matches when at least two non-empty rows share the same column
/// count of at least two, so ordinary prose containing commas is never misread.
#[must_use]
pub fn parse_tabular_paste(raw: &str) -> Option<Vec<Vec<String>>> {
    if raw.trim().is_empty() {
        return None;
    }
    let has_tab = raw.lines().any(|line| line.contains('\t'));
    let grid = if has_tab {
        parse_tsv_grid(raw)
    } else {
        parse_csv_grid(raw)?
    };
    if grid.is_empty() {
        return None;
    }
    let cols = grid.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 || cols > MAX_TABLE_COLS || grid.len() > MAX_TABLE_ROWS {
        return None;
    }
    if grid.len() < 2 && cols < 2 {
        return None;
    }
    Some(grid)
}

fn parse_tsv_grid(raw: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = raw
        .lines()
        .map(|line| {
            line.split('\t')
                .map(|cell| cell.trim().to_owned())
                .collect()
        })
        .collect();
    while rows
        .last()
        .is_some_and(|row| row.iter().all(String::is_empty))
    {
        rows.pop();
    }
    if rows.is_empty() {
        return rows;
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    for row in &mut rows {
        while row.len() < width {
            row.push(String::new());
        }
    }
    rows
}

fn parse_csv_grid(raw: &str) -> Option<Vec<Vec<String>>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut saw_any = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            saw_any = true;
            continue;
        }
        match ch {
            '"' if field.trim().is_empty() => {
                field.clear();
                in_quotes = true;
                saw_any = true;
            }
            ',' => {
                row.push(field.trim().to_owned());
                field.clear();
                saw_any = true;
            }
            '\r' => {}
            '\n' => {
                if saw_any || !field.is_empty() || !row.is_empty() {
                    row.push(field.trim().to_owned());
                    rows.push(std::mem::take(&mut row));
                }
                field.clear();
                saw_any = false;
            }
            _ => {
                field.push(ch);
                saw_any = true;
            }
        }
    }
    if in_quotes {
        return None;
    }
    if saw_any || !field.is_empty() || !row.is_empty() {
        row.push(field.trim().to_owned());
        rows.push(row);
    }
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .filter(|row| row.iter().any(|cell| !cell.is_empty()))
        .collect();
    if rows.len() < 2 {
        return None;
    }
    let cols = rows[0].len();
    if !(2..=MAX_TABLE_COLS).contains(&cols) || rows.len() > MAX_TABLE_ROWS {
        return None;
    }
    if rows.iter().any(|row| row.len() != cols) {
        return None;
    }
    Some(rows)
}

/// Editable in-memory representation of a GFM pipe table.
#[derive(Clone, Debug, PartialEq)]
pub struct EditableTable {
    pub headers: Vec<TextEdit>,
    pub alignments: Vec<TableAlign>,
    pub rows: Vec<Vec<TextEdit>>,
}

impl EditableTable {
    /// Parses a GFM pipe table, returning `None` for malformed or unusual markdown so
    /// callers can fall back to raw editing instead of corrupting user data.
    #[must_use]
    pub fn parse_gfm(raw: &str) -> Option<Self> {
        let lines: Vec<&str> = raw.lines().collect();
        if lines.len() < 2 {
            return None;
        }
        let header_cells = split_row(lines[0])?;
        if header_cells.is_empty() {
            return None;
        }
        let sep_cells = split_row(lines[1])?;
        if sep_cells.len() != header_cells.len() {
            return None;
        }
        let mut alignments = Vec::with_capacity(sep_cells.len());
        for cell in &sep_cells {
            alignments.push(parse_alignment(cell)?);
        }
        let cols = header_cells.len();
        let headers = header_cells.into_iter().map(TextEdit::new).collect();
        let mut rows = Vec::new();
        for line in &lines[2..] {
            if line.trim().is_empty() {
                return None;
            }
            let cells = split_row(line)?;
            if cells.len() > cols {
                return None;
            }
            let mut row: Vec<TextEdit> = cells.into_iter().map(TextEdit::new).collect();
            while row.len() < cols {
                row.push(TextEdit::new(""));
            }
            rows.push(row);
        }
        Some(Self {
            headers,
            alignments,
            rows,
        })
    }

    /// Serializes back to clean GFM pipe table markdown.
    #[must_use]
    pub fn to_gfm(&self) -> String {
        let cols = self.headers.len().max(1);
        let mut out = String::new();
        push_row(&mut out, 0..cols, |c| {
            self.headers.get(c).map_or_else(String::new, format_cell)
        });
        out.push('\n');
        out.push('|');
        for c in 0..cols {
            let marker = self
                .alignments
                .get(c)
                .copied()
                .unwrap_or(TableAlign::None)
                .separator();
            out.push(' ');
            out.push_str(marker);
            out.push_str(" |");
        }
        for row in &self.rows {
            out.push('\n');
            push_row(&mut out, 0..cols, |c| {
                row.get(c).map_or_else(String::new, format_cell)
            });
        }
        out
    }

    /// Builds the starter 2-column table inserted by `/table`.
    #[must_use]
    pub fn default_empty() -> Self {
        Self {
            headers: vec![TextEdit::new("Column 1"), TextEdit::new("Column 2")],
            alignments: vec![TableAlign::None, TableAlign::None],
            rows: vec![vec![TextEdit::new(""), TextEdit::new("")]],
        }
    }

    /// Number of columns.
    #[must_use]
    pub fn columns(&self) -> usize {
        self.headers.len()
    }

    /// Appends an empty body row.
    pub fn add_row(&mut self) {
        let cols = self.headers.len();
        let row = (0..cols).map(|_| TextEdit::new("")).collect();
        self.rows.push(row);
    }

    /// Removes body row `row` when present.
    pub fn remove_row(&mut self, row: usize) -> bool {
        if row < self.rows.len() {
            self.rows.remove(row);
            true
        } else {
            false
        }
    }

    /// Appends an empty column.
    pub fn add_column(&mut self) {
        self.headers.push(TextEdit::new(""));
        self.alignments.push(TableAlign::None);
        for row in &mut self.rows {
            row.push(TextEdit::new(""));
        }
    }

    /// Removes column `col`, always keeping at least one column.
    pub fn remove_column(&mut self, col: usize) -> bool {
        if self.headers.len() <= 1 || col >= self.headers.len() {
            return false;
        }
        self.headers.remove(col);
        if col < self.alignments.len() {
            self.alignments.remove(col);
        }
        for row in &mut self.rows {
            if col < row.len() {
                row.remove(col);
            }
        }
        true
    }

    /// Cycles alignment for column `col`.
    pub fn cycle_alignment(&mut self, col: usize) -> bool {
        let Some(align) = self.alignments.get_mut(col) else {
            return false;
        };
        *align = align.next();
        true
    }
}

fn push_row(out: &mut String, cols: std::ops::Range<usize>, mut cell: impl FnMut(usize) -> String) {
    out.push('|');
    for c in cols {
        out.push(' ');
        out.push_str(&cell(c));
        out.push_str(" |");
    }
}

fn format_cell(edit: &TextEdit) -> String {
    let mut out = String::with_capacity(edit.text.len());
    for ch in edit.text.trim().chars() {
        match ch {
            '\n' | '\r' => out.push(' '),
            '|' => out.push_str("\\|"),
            _ => out.push(ch),
        }
    }
    out
}

fn split_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let has_leading = chars.first() == Some(&'|');
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut saw_pipe = has_leading;
    let mut ended_with_pipe = false;
    let mut idx = usize::from(has_leading);
    while idx < chars.len() {
        let ch = chars[idx];
        if ch == '\\' && idx + 1 < chars.len() && chars[idx + 1] == '|' {
            cur.push('|');
            ended_with_pipe = false;
            idx += 2;
            continue;
        }
        if ch == '|' {
            cells.push(cur.trim().to_owned());
            cur.clear();
            saw_pipe = true;
            idx += 1;
            ended_with_pipe = idx == chars.len();
            continue;
        }
        cur.push(ch);
        ended_with_pipe = false;
        idx += 1;
    }
    if !ended_with_pipe {
        cells.push(cur.trim().to_owned());
    }
    if !saw_pipe || cells.is_empty() {
        return None;
    }
    Some(cells)
}

fn parse_alignment(cell: &str) -> Option<TableAlign> {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return None;
    }
    let left = trimmed.starts_with(':');
    let right = trimmed.ends_with(':');
    let inner = trimmed.trim_start_matches(':').trim_end_matches(':');
    if inner.is_empty() || !inner.chars().all(|ch| ch == '-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => TableAlign::Center,
        (true, false) => TableAlign::Left,
        (false, true) => TableAlign::Right,
        (false, false) => TableAlign::None,
    })
}
