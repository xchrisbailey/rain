use std::collections::BTreeMap;

use super::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ChartKind, ColorChoice, CondFormatOp,
    CondFormatTone, ConditionalFormatRule, ExtraAnchor, FILE_VERSION, FormatRange, FormatRule,
    FrozenPanes, MAX_COLUMNS, MAX_ROWS, MAX_SHEET_CHARTS, NamedColor, PreservedLine, Sheet,
    SheetChart, Spreadsheet, SpreadsheetDate, SpreadsheetParseError, column_letters,
    escape_cell_text, format_number, parse_column_letters, parse_number,
};

struct SheetBuild {
    sheet: Sheet,
    anchor: ExtraAnchor,
}

struct RowRun {
    next_row: u32,
    start_col: u32,
    pending_empty: u32,
    had_rows: bool,
}

struct SerializeRun {
    start_row: u32,
    start_col: u32,
    last_row: u32,
    rows: Vec<String>,
}

pub(super) fn parse(input: &str) -> Result<Spreadsheet, SpreadsheetParseError> {
    let mut lines: Vec<&str> = input
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if lines.is_empty() {
        lines.push("");
    }

    let first = lines[0].strip_prefix('\u{feff}').unwrap_or(lines[0]);
    let version_raw = first
        .strip_prefix("# rain-spreadsheet ")
        .ok_or_else(|| SpreadsheetParseError::new(1, "expected '# rain-spreadsheet 1'"))?;
    let version: u32 = version_raw.trim().parse().map_err(|_| {
        SpreadsheetParseError::new(1, format!("invalid spreadsheet version '{version_raw}'"))
    })?;
    if version > FILE_VERSION {
        return Err(SpreadsheetParseError::new(
            1,
            format!("unsupported spreadsheet version {version} (newer than {FILE_VERSION})"),
        ));
    }
    if version != FILE_VERSION {
        return Err(SpreadsheetParseError::new(
            1,
            format!("unsupported spreadsheet version {version}"),
        ));
    }

    let mut preamble = Vec::new();
    let mut sheets: Vec<Sheet> = Vec::new();
    let mut build: Option<SheetBuild> = None;
    let mut run: Option<RowRun> = None;

    for (idx, &line) in lines.iter().enumerate().skip(1) {
        let line_no = idx + 1;
        if line.starts_with('#') {
            finish_run(&mut run, &mut build);
            if let Some(b) = build.as_mut() {
                push_preserved(b, line.to_owned());
            } else {
                preamble.push(line.to_owned());
            }
            continue;
        }

        if line.starts_with('@') {
            if let Some(rest) = directive_rest(line, "@sheet") {
                finish_run(&mut run, &mut build);
                let name = parse_sheet_name(rest, line_no)?;
                if sheets
                    .iter()
                    .any(|s| s.name.to_lowercase() == name.to_lowercase())
                    || build
                        .as_ref()
                        .is_some_and(|b| b.sheet.name.to_lowercase() == name.to_lowercase())
                {
                    return Err(SpreadsheetParseError::new(
                        line_no,
                        format!("duplicate sheet name '{name}'"),
                    ));
                }
                if let Some(b) = build.take() {
                    sheets.push(b.sheet);
                }
                build = Some(SheetBuild {
                    sheet: Sheet::new(name),
                    anchor: ExtraAnchor::AfterSheet,
                });
                continue;
            }
            if build.is_none() {
                return Err(SpreadsheetParseError::new(
                    line_no,
                    "directive outside a sheet",
                ));
            }

            if let Some(rest) = directive_rest(line, "@columns") {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                parse_columns(rest, line_no, &mut b.sheet)?;
                b.anchor = ExtraAnchor::AfterColumns;
            } else if let Some(rest) = directive_rest(line, "@frozen") {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                b.sheet.frozen = parse_frozen(rest, line_no)?;
                b.anchor = ExtraAnchor::AfterFrozen;
            } else if let Some(rest) = directive_rest(line, "@format") {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                let rule = parse_format(rest, line_no)?;
                let rule_idx = b.sheet.formats.len();
                b.sheet.formats.push(rule);
                b.anchor = ExtraAnchor::AfterFormat(rule_idx);
            } else if let Some(rest) = directive_rest(line, "@condfmt") {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                if let Some(rule) = parse_condfmt(rest) {
                    let rule_idx = b.sheet.conditional_formats.len();
                    b.sheet.conditional_formats.push(rule);
                    b.anchor = ExtraAnchor::AfterCondFmt(rule_idx);
                } else {
                    // Malformed or future-operator rules stay verbatim in the sheet.
                    push_preserved(b, line.to_owned());
                }
            } else if let Some(rest) = directive_rest(line, "@chart") {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                let parsed = parse_chart_line(rest)
                    .filter(|_| b.sheet.charts.len() < MAX_SHEET_CHARTS)
                    .filter(|chart| {
                        !b.sheet
                            .charts
                            .iter()
                            .any(|existing| existing.id == chart.id)
                    });
                if let Some(chart) = parsed {
                    let chart_idx = b.sheet.charts.len();
                    b.sheet.charts.push(chart);
                    b.anchor = ExtraAnchor::AfterChart(chart_idx);
                } else {
                    push_preserved(b, line.to_owned());
                }
            } else if let Some(rest) = directive_rest(line, "@kept") {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                let (cell, formula) = parse_kept(rest, line_no)?;
                b.sheet.kept_values.insert(cell, formula);
                b.anchor = ExtraAnchor::AfterKept(cell);
            } else if let Some(rest) = directive_rest(line, "@rows") {
                finish_run(&mut run, &mut build);
                let (row, col) = parse_rows(rest, line_no)?;
                run = Some(RowRun {
                    next_row: row,
                    start_col: col,
                    pending_empty: 0,
                    had_rows: false,
                });
            } else {
                finish_run(&mut run, &mut build);
                let b = build.as_mut().expect("sheet present");
                push_preserved(b, line.to_owned());
            }
            continue;
        }

        if line.is_empty() {
            if let Some(r) = run.as_mut() {
                r.pending_empty = r.pending_empty.saturating_add(1);
            }
            continue;
        }

        let Some(r) = run.as_mut() else {
            return Err(SpreadsheetParseError::new(
                line_no,
                "row line outside an @rows run: a line starting with '#' or '@' ends the rows, and a leading apostrophe (') makes that cell text",
            ));
        };
        let b = build.as_mut().expect("sheet present");
        let row = r
            .next_row
            .checked_add(r.pending_empty)
            .ok_or_else(|| SpreadsheetParseError::new(line_no, "row number out of range"))?;
        r.pending_empty = 0;
        if row == 0 || row > MAX_ROWS {
            return Err(SpreadsheetParseError::new(
                line_no,
                format!("row number out of range: {row}"),
            ));
        }
        parse_row(line, row, r.start_col, line_no, &mut b.sheet)?;
        r.next_row = row
            .checked_add(1)
            .ok_or_else(|| SpreadsheetParseError::new(line_no, "row number out of range"))?;
        r.had_rows = true;
    }

    finish_run(&mut run, &mut build);
    if let Some(b) = build.take() {
        sheets.push(b.sheet);
    }
    if sheets.is_empty() {
        return Err(SpreadsheetParseError::new(1, "spreadsheet has no sheets"));
    }

    Ok(Spreadsheet { sheets, preamble })
}

fn finish_run(run: &mut Option<RowRun>, build: &mut Option<SheetBuild>) {
    if let Some(r) = run.take()
        && r.had_rows
        && let Some(b) = build.as_mut()
    {
        b.anchor = ExtraAnchor::BeforeRow(r.next_row);
    }
}

fn directive_rest<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(keyword)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn push_preserved(build: &mut SheetBuild, text: String) {
    let anchor = build.anchor.clone();
    build.sheet.preserved.push(PreservedLine { text, anchor });
}

fn parse_sheet_name(rest: &str, line_no: usize) -> Result<String, SpreadsheetParseError> {
    let name = rest.trim();
    if name.is_empty() {
        return Err(SpreadsheetParseError::new(
            line_no,
            "sheet name cannot be empty",
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(SpreadsheetParseError::new(
            line_no,
            "sheet name cannot contain control characters",
        ));
    }
    Ok(name.to_owned())
}

fn parse_columns(
    rest: &str,
    line_no: usize,
    sheet: &mut Sheet,
) -> Result<(), SpreadsheetParseError> {
    let mut any = false;
    for token in rest.split_whitespace() {
        any = true;
        let Some((col_raw, width_raw)) = token.split_once('=') else {
            return Err(SpreadsheetParseError::new(
                line_no,
                format!("expected COLUMN=WIDTH in @columns, got '{token}'"),
            ));
        };
        let column = parse_column_letters(col_raw).ok_or_else(|| {
            SpreadsheetParseError::new(line_no, format!("invalid column '{col_raw}'"))
        })?;
        let width: u32 = width_raw.parse().map_err(|_| {
            SpreadsheetParseError::new(line_no, format!("invalid column width '{width_raw}'"))
        })?;
        sheet.column_widths.insert(column, width);
    }
    if !any {
        return Err(SpreadsheetParseError::new(
            line_no,
            "@columns needs at least one COLUMN=WIDTH",
        ));
    }
    Ok(())
}

fn parse_frozen(rest: &str, line_no: usize) -> Result<FrozenPanes, SpreadsheetParseError> {
    let mut frozen = FrozenPanes::default();
    let mut any = false;
    for token in rest.split_whitespace() {
        any = true;
        let Some((key, value)) = token.split_once('=') else {
            return Err(SpreadsheetParseError::new(
                line_no,
                format!("expected rows=N or columns=N in @frozen, got '{token}'"),
            ));
        };
        let value: u32 = value.parse().map_err(|_| {
            SpreadsheetParseError::new(line_no, format!("invalid frozen count '{value}'"))
        })?;
        match key {
            "rows" => {
                if value > MAX_ROWS {
                    return Err(SpreadsheetParseError::new(
                        line_no,
                        "frozen rows out of range",
                    ));
                }
                frozen.rows = value;
            }
            "columns" => {
                if value > MAX_COLUMNS {
                    return Err(SpreadsheetParseError::new(
                        line_no,
                        "frozen columns out of range",
                    ));
                }
                frozen.columns = value;
            }
            _ => {
                return Err(SpreadsheetParseError::new(
                    line_no,
                    format!("unknown frozen pane key '{key}'"),
                ));
            }
        }
    }
    if !any {
        return Err(SpreadsheetParseError::new(
            line_no,
            "@frozen needs rows=N and/or columns=N",
        ));
    }
    Ok(frozen)
}

fn parse_format(rest: &str, line_no: usize) -> Result<FormatRule, SpreadsheetParseError> {
    let rest = rest.trim();
    let Some(split) = rest.find(char::is_whitespace) else {
        return Err(SpreadsheetParseError::new(
            line_no,
            "@format needs a target and at least one style",
        ));
    };
    let target_raw = &rest[..split];
    let styles_raw = rest[split..].trim();
    if styles_raw.is_empty() {
        return Err(SpreadsheetParseError::new(
            line_no,
            "@format needs at least one style",
        ));
    }
    let target = parse_format_target(target_raw, line_no)?;
    let format = parse_format_styles(styles_raw, line_no)?;
    Ok(FormatRule { target, format })
}

fn parse_format_target(raw: &str, line_no: usize) -> Result<FormatRange, SpreadsheetParseError> {
    let err = |msg: String| SpreadsheetParseError::new(line_no, msg);
    if let Some((a, b)) = raw.split_once(':') {
        if a.is_empty() || b.is_empty() {
            return Err(err(format!("invalid format target '{raw}'")));
        }
        if a.chars().all(|c| c.is_ascii_digit()) && b.chars().all(|c| c.is_ascii_digit()) {
            let from: u32 = a.parse().map_err(|_| err(format!("invalid row '{a}'")))?;
            let to: u32 = b.parse().map_err(|_| err(format!("invalid row '{b}'")))?;
            if from == 0 || to == 0 || from > to || to > MAX_ROWS {
                return Err(err(format!("invalid row range '{raw}'")));
            }
            return Ok(FormatRange::Rows { from, to });
        }
        if a.chars().all(|c| c.is_ascii_alphabetic()) && b.chars().all(|c| c.is_ascii_alphabetic())
        {
            let from =
                parse_column_letters(a).ok_or_else(|| err(format!("invalid column '{a}'")))?;
            let to = parse_column_letters(b).ok_or_else(|| err(format!("invalid column '{b}'")))?;
            if from > to {
                return Err(err(format!("invalid column range '{raw}'")));
            }
            return Ok(FormatRange::Columns { from, to });
        }
        let start = CellRef::parse_a1(a).map_err(err)?;
        let end = CellRef::parse_a1(b).map_err(err)?;
        let range = CellRange::new(start, end).map_err(err)?;
        Ok(FormatRange::Cells(range))
    } else {
        let cell = CellRef::parse_a1(raw).map_err(err)?;
        Ok(FormatRange::Cells(CellRange::single(cell)))
    }
}

fn parse_format_styles(raw: &str, line_no: usize) -> Result<CellFormat, SpreadsheetParseError> {
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    let mut format = CellFormat::default();
    let mut any = false;
    let err = |msg: String| SpreadsheetParseError::new(line_no, msg);

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let mut value = String::new();
            let mut closed = false;
            while i < chars.len() {
                match chars[i] {
                    '"' => {
                        i += 1;
                        closed = true;
                        break;
                    }
                    '\\' => {
                        i += 1;
                        if i >= chars.len() {
                            return Err(err("unterminated escape in number format".to_owned()));
                        }
                        match chars[i] {
                            '"' | '\\' => value.push(chars[i]),
                            other => {
                                return Err(err(format!(
                                    "unknown escape '\\{other}' in number format"
                                )));
                            }
                        }
                    }
                    c => value.push(c),
                }
                i += 1;
            }
            if !closed {
                return Err(err("unterminated quoted number format".to_owned()));
            }
            if i < chars.len() && !chars[i].is_whitespace() {
                return Err(err(
                    "expected whitespace after quoted number format".to_owned()
                ));
            }
            format.number_format = Some(value);
            any = true;
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            let token: String = chars[start..i].iter().collect();
            match token.as_str() {
                "bold" => format.bold = Some(true),
                "bold=off" => format.bold = Some(false),
                "italic" => format.italic = Some(true),
                "italic=off" => format.italic = Some(false),
                "underline" => format.underline = Some(true),
                "underline=off" => format.underline = Some(false),
                "strike" => format.strike = Some(true),
                "strike=off" => format.strike = Some(false),
                other => {
                    if let Some(value) = other.strip_prefix("align=") {
                        format.align = Some(
                            Alignment::parse(value)
                                .ok_or_else(|| err(format!("invalid alignment '{value}'")))?,
                        );
                    } else if let Some(value) = other.strip_prefix("text=") {
                        let choice = if value == "auto" {
                            ColorChoice::Auto
                        } else {
                            ColorChoice::Named(
                                NamedColor::parse(value)
                                    .ok_or_else(|| err(format!("invalid text color '{value}'")))?,
                            )
                        };
                        format.text = Some(choice);
                    } else if let Some(value) = other.strip_prefix("fill=") {
                        let choice = if value == "none" {
                            ColorChoice::Auto
                        } else {
                            ColorChoice::Named(
                                NamedColor::parse(value)
                                    .ok_or_else(|| err(format!("invalid fill color '{value}'")))?,
                            )
                        };
                        format.fill = Some(choice);
                    } else {
                        return Err(err(format!("unknown format option '{other}'")));
                    }
                }
            }
            any = true;
        }
    }

    if !any {
        return Err(err("@format needs at least one style".to_owned()));
    }
    Ok(format)
}

fn parse_condfmt(rest: &str) -> Option<ConditionalFormatRule> {
    let tokens = condfmt_tokens(rest)?;
    if tokens.len() < 3 {
        return None;
    }
    let range = CellRange::parse_a1(&tokens[0]).ok()?;
    let op_name = tokens[1].to_ascii_lowercase();
    let op = match op_name.as_str() {
        "gt" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::Gt(parse_condfmt_number(&tokens[2])?)
        }
        "lt" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::Lt(parse_condfmt_number(&tokens[2])?)
        }
        "gte" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::Gte(parse_condfmt_number(&tokens[2])?)
        }
        "lte" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::Lte(parse_condfmt_number(&tokens[2])?)
        }
        "between" => {
            if tokens.len() != 5 {
                return None;
            }
            let min = parse_condfmt_number(&tokens[2])?;
            let max = parse_condfmt_number(&tokens[3])?;
            if min > max {
                return None;
            }
            CondFormatOp::Between { min, max }
        }
        "eq" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::Eq(tokens[2].clone())
        }
        "neq" | "not_eq" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::NotEq(tokens[2].clone())
        }
        "contains" => {
            if tokens.len() != 4 {
                return None;
            }
            CondFormatOp::Contains(tokens[2].clone())
        }
        "not_empty" => {
            if tokens.len() != 3 {
                return None;
            }
            CondFormatOp::NotEmpty
        }
        _ => return None,
    };
    let tone_token = tokens.last()?;
    let tone = CondFormatTone::parse(tone_token)?;
    Some(ConditionalFormatRule { range, op, tone })
}

fn parse_condfmt_number(raw: &str) -> Option<f64> {
    let value: f64 = raw.trim().parse().ok()?;
    value.is_finite().then_some(value)
}

fn condfmt_tokens(raw: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = raw.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let mut value = String::new();
            let mut closed = false;
            while i < chars.len() {
                match chars[i] {
                    '"' => {
                        i += 1;
                        closed = true;
                        break;
                    }
                    '\\' => {
                        i += 1;
                        if i >= chars.len() {
                            return None;
                        }
                        match chars[i] {
                            '"' | '\\' => value.push(chars[i]),
                            'n' => value.push('\n'),
                            't' => value.push('\t'),
                            'r' => value.push('\r'),
                            _ => return None,
                        }
                    }
                    c => value.push(c),
                }
                i += 1;
            }
            if !closed || (i < chars.len() && !chars[i].is_whitespace()) {
                return None;
            }
            tokens.push(value);
        } else {
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        }
    }
    Some(tokens)
}

fn quote_condfmt_text(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn format_condfmt_rule(rule: &ConditionalFormatRule) -> String {
    let mut parts = vec![rule.range.to_string()];
    match &rule.op {
        CondFormatOp::Gt(value) => {
            parts.push("gt".to_owned());
            parts.push(format_number(*value));
        }
        CondFormatOp::Lt(value) => {
            parts.push("lt".to_owned());
            parts.push(format_number(*value));
        }
        CondFormatOp::Gte(value) => {
            parts.push("gte".to_owned());
            parts.push(format_number(*value));
        }
        CondFormatOp::Lte(value) => {
            parts.push("lte".to_owned());
            parts.push(format_number(*value));
        }
        CondFormatOp::Eq(value) => {
            parts.push("eq".to_owned());
            parts.push(quote_condfmt_text(value));
        }
        CondFormatOp::NotEq(value) => {
            parts.push("not_eq".to_owned());
            parts.push(quote_condfmt_text(value));
        }
        CondFormatOp::Between { min, max } => {
            parts.push("between".to_owned());
            parts.push(format_number(*min));
            parts.push(format_number(*max));
        }
        CondFormatOp::Contains(value) => {
            parts.push("contains".to_owned());
            parts.push(quote_condfmt_text(value));
        }
        CondFormatOp::NotEmpty => {
            parts.push("not_empty".to_owned());
        }
    }
    parts.push(rule.tone.as_str().to_owned());
    parts.join(" ")
}

fn take_token(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some((&rest[..end], rest[end..].trim_start()))
}

fn parse_chart_line(rest: &str) -> Option<SheetChart> {
    let (id, rest) = take_token(rest)?;
    let (kind_raw, rest) = take_token(rest)?;
    let (range_raw, rest) = take_token(rest)?;
    let kind = ChartKind::parse(kind_raw)?;
    let range = CellRange::parse_a1(range_raw).ok()?;
    let title = parse_chart_title(rest.trim())?;
    let chart = SheetChart {
        id: id.to_owned(),
        kind,
        range,
        title,
    };
    chart.validate().ok()?;
    Some(chart)
}

fn parse_chart_title(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return Some(String::new());
    }
    if let Some(after) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    if chars.as_str().chars().any(|tail| !tail.is_whitespace()) {
                        return None;
                    }
                    return Some(out);
                }
                '\\' => match chars.next()? {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    _ => return None,
                },
                other => out.push(other),
            }
        }
        return None;
    }
    if raw.contains('"') {
        return None;
    }
    Some(raw.to_owned())
}

fn format_chart(chart: &SheetChart) -> String {
    let mut title = String::from("\"");
    for c in chart.title.chars() {
        match c {
            '\\' => title.push_str("\\\\"),
            '"' => title.push_str("\\\""),
            c => title.push(c),
        }
    }
    title.push('"');
    format!(
        "@chart {} {} {} {title}",
        chart.id,
        chart.kind.as_str(),
        chart.range
    )
}

fn parse_kept(rest: &str, line_no: usize) -> Result<(CellRef, String), SpreadsheetParseError> {
    let rest = rest.trim_start();
    let mut split = rest.splitn(2, char::is_whitespace);
    let cell_raw = split.next().unwrap_or("");
    let formula_raw = split.next().unwrap_or("").trim_start();
    if cell_raw.is_empty() || formula_raw.is_empty() {
        return Err(SpreadsheetParseError::new(
            line_no,
            "@kept needs CELL =FORMULA",
        ));
    }
    let cell = CellRef::parse_a1(cell_raw).map_err(|e| SpreadsheetParseError::new(line_no, e))?;
    let formula = unescape_cell(formula_raw, line_no)?;
    if !formula.starts_with('=') {
        return Err(SpreadsheetParseError::new(
            line_no,
            "kept formula must start with '='",
        ));
    }
    Ok((cell, formula))
}

fn parse_rows(rest: &str, line_no: usize) -> Result<(u32, u32), SpreadsheetParseError> {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 2 {
        return Err(SpreadsheetParseError::new(
            line_no,
            "@rows needs a row number and optional column",
        ));
    }
    let row: u32 = tokens[0]
        .parse()
        .map_err(|_| SpreadsheetParseError::new(line_no, format!("invalid row '{}'", tokens[0])))?;
    if row == 0 || row > MAX_ROWS {
        return Err(SpreadsheetParseError::new(
            line_no,
            format!("row number out of range: {row}"),
        ));
    }
    let col = if tokens.len() == 2 {
        parse_column_letters(tokens[1]).ok_or_else(|| {
            SpreadsheetParseError::new(line_no, format!("invalid column '{}'", tokens[1]))
        })?
    } else {
        1
    };
    Ok((row, col))
}

fn parse_row(
    line: &str,
    row: u32,
    start_col: u32,
    line_no: usize,
    sheet: &mut Sheet,
) -> Result<(), SpreadsheetParseError> {
    for (idx, raw) in line.split('\t').enumerate() {
        let col = u64::from(start_col) + idx as u64;
        if col == 0 || col > u64::from(MAX_COLUMNS) {
            return Err(SpreadsheetParseError::new(
                line_no,
                format!("column number out of range: {col}"),
            ));
        }
        if raw.is_empty() {
            continue;
        }
        let value = parse_cell(raw, line_no)?;
        sheet.cells.insert(CellRef::new(row, col as u32), value);
    }
    Ok(())
}

fn parse_cell(raw: &str, line_no: usize) -> Result<CellValue, SpreadsheetParseError> {
    if let Some(rest) = raw.strip_prefix('\'') {
        return Ok(CellValue::Text(unescape_cell(rest, line_no)?));
    }
    let decoded = unescape_cell(raw, line_no)?;
    if decoded.starts_with('=') {
        return Ok(CellValue::Formula(decoded));
    }
    if decoded == "TRUE" {
        return Ok(CellValue::Bool(true));
    }
    if decoded == "FALSE" {
        return Ok(CellValue::Bool(false));
    }
    if let Some(n) = parse_number(&decoded) {
        return Ok(CellValue::Number(n));
    }
    if let Some(d) = SpreadsheetDate::parse(&decoded) {
        return Ok(CellValue::Date(d));
    }
    Ok(CellValue::Text(decoded))
}

fn unescape_cell(raw: &str, line_no: usize) -> Result<String, SpreadsheetParseError> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(next) = chars.next() else {
            return Err(SpreadsheetParseError::new(
                line_no,
                "trailing backslash escape in cell",
            ));
        };
        match next {
            't' => out.push('\t'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            '\\' => out.push('\\'),
            other => {
                return Err(SpreadsheetParseError::new(
                    line_no,
                    format!("unknown escape sequence '\\{other}' in cell"),
                ));
            }
        }
    }
    Ok(out)
}

pub(super) fn serialize(spreadsheet: &Spreadsheet) -> String {
    let mut lines = Vec::new();
    lines.push(format!("# rain-spreadsheet {FILE_VERSION}"));
    lines.push(String::new());
    for line in &spreadsheet.preamble {
        lines.push(line.clone());
    }
    if !spreadsheet.preamble.is_empty() {
        lines.push(String::new());
    }
    for (idx, sheet) in spreadsheet.sheets.iter().enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        serialize_sheet(sheet, &mut lines);
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn serialize_sheet(sheet: &Sheet, lines: &mut Vec<String>) {
    lines.push(format!("@sheet {}", sheet.name));
    emit_anchor(lines, sheet, &|a| matches!(a, ExtraAnchor::AfterSheet));

    if !sheet.column_widths.is_empty() {
        let parts: Vec<String> = sheet
            .column_widths
            .iter()
            .map(|(col, width)| format!("{}={width}", column_letters(*col)))
            .collect();
        lines.push(format!("@columns {}", parts.join(" ")));
    }
    emit_anchor(lines, sheet, &|a| matches!(a, ExtraAnchor::AfterColumns));

    if !sheet.frozen.is_empty() {
        let mut parts = Vec::new();
        if sheet.frozen.rows > 0 {
            parts.push(format!("rows={}", sheet.frozen.rows));
        }
        if sheet.frozen.columns > 0 {
            parts.push(format!("columns={}", sheet.frozen.columns));
        }
        lines.push(format!("@frozen {}", parts.join(" ")));
    }
    emit_anchor(lines, sheet, &|a| matches!(a, ExtraAnchor::AfterFrozen));

    for (idx, rule) in sheet.formats.iter().enumerate() {
        lines.push(format!("@format {}", format_format_rule(rule)));
        emit_anchor(
            lines,
            sheet,
            &|a| matches!(a, ExtraAnchor::AfterFormat(i) if *i == idx),
        );
    }
    let format_count = sheet.formats.len();
    if let Some(max_idx) = sheet
        .preserved
        .iter()
        .filter_map(|p| match p.anchor {
            ExtraAnchor::AfterFormat(i) if i >= format_count => Some(i),
            _ => None,
        })
        .max()
    {
        for idx in format_count..=max_idx {
            emit_anchor(
                lines,
                sheet,
                &|a| matches!(a, ExtraAnchor::AfterFormat(i) if *i == idx),
            );
        }
    }

    for (idx, rule) in sheet.conditional_formats.iter().enumerate() {
        lines.push(format!("@condfmt {}", format_condfmt_rule(rule)));
        emit_anchor(
            lines,
            sheet,
            &|a| matches!(a, ExtraAnchor::AfterCondFmt(i) if *i == idx),
        );
    }
    let condfmt_count = sheet.conditional_formats.len();
    if let Some(max_idx) = sheet
        .preserved
        .iter()
        .filter_map(|p| match p.anchor {
            ExtraAnchor::AfterCondFmt(i) if i >= condfmt_count => Some(i),
            _ => None,
        })
        .max()
    {
        for idx in condfmt_count..=max_idx {
            emit_anchor(
                lines,
                sheet,
                &|a| matches!(a, ExtraAnchor::AfterCondFmt(i) if *i == idx),
            );
        }
    }

    for (idx, chart) in sheet.charts.iter().enumerate() {
        lines.push(format_chart(chart));
        emit_anchor(
            lines,
            sheet,
            &|a| matches!(a, ExtraAnchor::AfterChart(i) if *i == idx),
        );
    }
    let chart_count = sheet.charts.len();
    if let Some(max_idx) = sheet
        .preserved
        .iter()
        .filter_map(|p| match p.anchor {
            ExtraAnchor::AfterChart(i) if i >= chart_count => Some(i),
            _ => None,
        })
        .max()
    {
        for idx in chart_count..=max_idx {
            emit_anchor(
                lines,
                sheet,
                &|a| matches!(a, ExtraAnchor::AfterChart(i) if *i == idx),
            );
        }
    }

    for (cell, formula) in &sheet.kept_values {
        lines.push(format!("@kept {} {}", cell, escape_cell_text(formula)));
        emit_anchor(
            lines,
            sheet,
            &|a| matches!(a, ExtraAnchor::AfterKept(c) if c == cell),
        );
    }
    emit_anchor(
        lines,
        sheet,
        &|a| matches!(a, ExtraAnchor::AfterKept(c) if !sheet.kept_values.contains_key(c)),
    );

    serialize_rows(sheet, lines);
}

fn emit_anchor(lines: &mut Vec<String>, sheet: &Sheet, predicate: &dyn Fn(&ExtraAnchor) -> bool) {
    for preserved in &sheet.preserved {
        if predicate(&preserved.anchor) {
            lines.push(preserved.text.clone());
        }
    }
}

fn serialize_rows(sheet: &Sheet, lines: &mut Vec<String>) {
    let mut rows: BTreeMap<u32, BTreeMap<u32, &CellValue>> = BTreeMap::new();
    for (cell, value) in &sheet.cells {
        rows.entry(cell.row).or_default().insert(cell.column, value);
    }

    let mut before_rows: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for preserved in &sheet.preserved {
        if let ExtraAnchor::BeforeRow(row) = preserved.anchor {
            before_rows
                .entry(row)
                .or_default()
                .push(preserved.text.clone());
        }
    }

    let mut run: Option<SerializeRun> = None;
    for (row, cols) in &rows {
        while let Some((&anchor_row, _)) = before_rows.first_key_value() {
            if anchor_row > *row {
                break;
            }
            if let Some(done) = run.take() {
                finish_serialize_run(done, lines);
            }
            let extras = before_rows.remove(&anchor_row).unwrap_or_default();
            lines.extend(extras);
        }

        let cells: Vec<(u32, &CellValue)> = cols
            .iter()
            .map(|(&column, &value)| (column, value))
            .collect();
        let first_col = cells[0].0;
        let cont = run.as_ref().is_some_and(|current| {
            current.last_row.checked_add(1) == Some(*row)
                && first_col >= current.start_col
                && first_col - current.start_col <= run_header_len(*row, first_col)
        });
        if !cont {
            if let Some(done) = run.take() {
                finish_serialize_run(done, lines);
            }
            run = Some(SerializeRun {
                start_row: *row,
                start_col: first_col,
                last_row: *row,
                rows: Vec::new(),
            });
        }

        let mut segment: Vec<(u32, &CellValue)> = vec![cells[0]];
        for &cell in &cells[1..] {
            let previous_col = segment.last().expect("segment non-empty").0;
            let gap = cell.0 - previous_col;
            if gap > run_header_len(*row, cell.0) {
                let line = encode_segment(&segment, run.as_ref().expect("run active").start_col);
                if let Some(current) = run.as_mut() {
                    current.rows.push(line);
                    current.last_row = *row;
                }
                if let Some(done) = run.take() {
                    finish_serialize_run(done, lines);
                }
                run = Some(SerializeRun {
                    start_row: *row,
                    start_col: cell.0,
                    last_row: *row,
                    rows: Vec::new(),
                });
                segment = vec![cell];
            } else {
                segment.push(cell);
            }
        }
        let line = encode_segment(&segment, run.as_ref().expect("run active").start_col);
        if let Some(current) = run.as_mut() {
            current.rows.push(line);
            current.last_row = *row;
        }
    }
    if let Some(done) = run.take() {
        finish_serialize_run(done, lines);
    }
    for extras in before_rows.into_values() {
        lines.extend(extras);
    }
}

fn run_header_len(row: u32, start_col: u32) -> u32 {
    let mut len = format!("@rows {row}").len() as u32 + 1;
    if start_col > 1 {
        len += 1 + column_letters(start_col).len() as u32;
    }
    len
}

fn finish_serialize_run(run: SerializeRun, lines: &mut Vec<String>) {
    if run.start_col > 1 {
        lines.push(format!(
            "@rows {} {}",
            run.start_row,
            column_letters(run.start_col)
        ));
    } else {
        lines.push(format!("@rows {}", run.start_row));
    }
    lines.extend(run.rows);
}

fn encode_segment(cells: &[(u32, &CellValue)], start_col: u32) -> String {
    let mut fields = Vec::new();
    let mut next_col = start_col;
    for &(column, value) in cells {
        while next_col < column {
            fields.push(String::new());
            next_col += 1;
        }
        fields.push(encode_cell(value, column == start_col));
        next_col = column + 1;
    }
    fields.join("\t")
}

fn encode_cell(value: &CellValue, first_in_row: bool) -> String {
    match value {
        CellValue::Text(text) => {
            let force = text.is_empty()
                || text.starts_with('\'')
                || text.starts_with('=')
                || text == "TRUE"
                || text == "FALSE"
                || parse_number(text).is_some()
                || SpreadsheetDate::parse(text).is_some()
                || (first_in_row && (text.starts_with('@') || text.starts_with('#')));
            let escaped = escape_cell_text(text);
            if force {
                format!("'{escaped}")
            } else {
                escaped
            }
        }
        CellValue::Number(n) => format_number(*n),
        CellValue::Bool(true) => "TRUE".to_owned(),
        CellValue::Bool(false) => "FALSE".to_owned(),
        CellValue::Date(date) => date.to_iso(),
        CellValue::Formula(formula) => escape_cell_text(formula),
    }
}

fn format_format_rule(rule: &FormatRule) -> String {
    let mut parts = vec![rule.target.to_string()];
    for (name, value) in [
        ("bold", rule.format.bold),
        ("italic", rule.format.italic),
        ("underline", rule.format.underline),
        ("strike", rule.format.strike),
    ] {
        match value {
            Some(true) => parts.push(name.to_owned()),
            Some(false) => parts.push(format!("{name}=off")),
            None => {}
        }
    }
    if let Some(align) = rule.format.align {
        parts.push(format!("align={}", align.as_str()));
    }
    if let Some(choice) = rule.format.text {
        match choice {
            ColorChoice::Auto => parts.push("text=auto".to_owned()),
            ColorChoice::Named(color) => parts.push(format!("text={}", color.as_str())),
        }
    }
    if let Some(choice) = rule.format.fill {
        match choice {
            ColorChoice::Auto => parts.push("fill=none".to_owned()),
            ColorChoice::Named(color) => parts.push(format!("fill={}", color.as_str())),
        }
    }
    if let Some(number_format) = &rule.format.number_format {
        let mut quoted = String::from("\"");
        for c in number_format.chars() {
            match c {
                '\\' => quoted.push_str("\\\\"),
                '"' => quoted.push_str("\\\""),
                c => quoted.push(c),
            }
        }
        quoted.push('"');
        parts.push(quoted);
    }
    parts.join(" ")
}
