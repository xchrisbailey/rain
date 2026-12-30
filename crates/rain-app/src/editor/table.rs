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
