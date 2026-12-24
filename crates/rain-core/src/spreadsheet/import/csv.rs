use std::path::Path;

use chrono::NaiveDate;

use super::super::{
    CellFormat, CellRange, CellRef, CellValue, FormatRange, FormatRule, MAX_COLUMNS, MAX_ROWS,
    Sheet, Spreadsheet, SpreadsheetDate, parse_number,
};
use super::{
    CsvColumnOutcome, ImportError, ImportFormat, ImportOptions, ImportPlan, ImportReport,
    MAX_IMPORT_CELLS, MAX_IMPORT_TEXT_BYTES, SheetRename, sheet_name_from_stem,
};

const MAX_CSV_FIELDS: usize = 5_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AmountConvention {
    DotDecimal,
    CommaDecimal,
}

#[derive(Clone, Debug)]
struct AmountStyle {
    convention: AmountConvention,
    currency: Option<(char, bool)>,
    parentheses_negative: bool,
    decimals: usize,
}

#[derive(Clone, Debug)]
struct ParsedAmount {
    value: f64,
    currency: Option<(char, bool)>,
    parentheses: bool,
    decimals: usize,
    grouping: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DateOrder {
    DayMonthYear,
    MonthDayYear,
    YearMonthDay,
}

#[derive(Clone, Debug)]
enum ColumnPlan {
    Amount(AmountStyle),
    Date { order: DateOrder, format: String },
    Text,
}

pub(crate) fn plan(
    source: &str,
    bytes: &[u8],
    options: &ImportOptions,
) -> Result<ImportPlan, ImportError> {
    let (text, encoding) = decode_text(bytes)?;
    if text.contains('\0') {
        return Err(ImportError::new("CSV contains a NUL byte"));
    }
    let delimiter = detect_delimiter(&text);
    let delimiter_name = match delimiter {
        ',' => "comma",
        ';' => "semicolon",
        '\t' => "tab",
        _ => "comma",
    };
    let mut report = ImportReport::new(source, ImportFormat::Csv);
    report.csv_all_text = options.csv_all_text;
    report.note(format!("CSV encoding: {encoding}"));
    report.note(format!("CSV delimiter: {delimiter_name}"));
    report.note(
        "CSV numbers follow Rain's typed-cell rules; text with leading zeros, phone numbers and integer IDs over 15 digits stay text",
    );
    report.note(
        "CSV text becomes a date only in Rain's ISO form YYYY-MM-DD or YYYY-MM-DDTHH:MM[:SS]; other date-like text stays text",
    );
    report.note("CSV text starting with = stays text");
    if options.csv_all_text {
        report.note("CSV cells were kept as text (--all-text)");
    }

    let source_stem = Path::new(source)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let sheet_name = sheet_name_from_stem(&source_stem);
    if !source_stem.is_empty() && source_stem != sheet_name {
        report.sheet_renames.push(SheetRename {
            from: source_stem,
            to: sheet_name.clone(),
            reason: "file name is not a valid Sheet name".to_owned(),
        });
    }
    let mut sheet = Sheet::new(sheet_name);

    let rows = parse_rows(&text, delimiter)?;
    if rows.len() > MAX_ROWS as usize {
        return Err(ImportError::new(format!(
            "CSV has more than {MAX_ROWS} rows"
        )));
    }
    let max_columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if max_columns > MAX_COLUMNS as usize {
        return Err(ImportError::new(format!(
            "CSV has more than {MAX_COLUMNS} columns"
        )));
    }

    let mut column_plans: Vec<Option<ColumnPlan>> = vec![None; max_columns];
    if !options.csv_all_text && rows.len() > 1 {
        for (column_index, column_plan) in column_plans.iter_mut().enumerate() {
            let header = rows[0].get(column_index).cloned().unwrap_or_default();
            let column_letter = column_letter((column_index + 1) as u32);
            let data: Vec<&str> = rows
                .iter()
                .skip(1)
                .filter_map(|row| row.get(column_index))
                .map(String::as_str)
                .filter(|value| !value.is_empty())
                .collect();
            if data.is_empty() {
                continue;
            }
            if header_looks_like_identifier(&header) {
                *column_plan = Some(ColumnPlan::Text);
                report.note(format!(
                    "CSV column {column_letter} ({header:?}) was kept as text because its header looks like an identifier column"
                ));
                report.csv_column(
                    column_letter,
                    header,
                    CsvColumnOutcome::KeptText {
                        reason: "its heading looks like an ID, so numbers with leading zeros stay as written"
                            .to_owned(),
                    },
                );
                continue;
            }
            let mut ambiguous_amount_note: Option<String> = None;
            if let Some((plan, note)) = plan_amount_column(&data, &header, &column_letter) {
                match plan {
                    Some(plan) => {
                        report.note(note);
                        let outcome = match &plan {
                            ColumnPlan::Amount(style) => CsvColumnOutcome::Numbers {
                                decimal_comma: style.convention == AmountConvention::CommaDecimal,
                            },
                            _ => CsvColumnOutcome::KeptText {
                                reason: "Rain couldn't read this column as numbers".to_owned(),
                            },
                        };
                        report.csv_column(column_letter, header, outcome);
                        *column_plan = Some(plan);
                        continue;
                    }
                    None => ambiguous_amount_note = Some(note),
                }
            }
            if let Some((plan, note)) = plan_date_column(&data, &header, &column_letter) {
                match plan {
                    Some(plan) => {
                        report.note(note);
                        report.csv_column(column_letter, header, CsvColumnOutcome::Dates);
                        *column_plan = Some(plan);
                    }
                    None => {
                        report.csv_column(
                            column_letter,
                            header,
                            CsvColumnOutcome::KeptText {
                                reason: csv_kept_text_reason(&note),
                            },
                        );
                        report.note(note);
                    }
                }
                continue;
            }
            if let Some(note) = ambiguous_amount_note {
                report.csv_column(
                    column_letter,
                    header,
                    CsvColumnOutcome::KeptText {
                        reason: csv_kept_text_reason(&note),
                    },
                );
                report.note(note);
            }
        }
    }

    let mut cells = 0usize;
    let mut text_bytes = 0usize;
    for (row_index, fields) in rows.iter().enumerate() {
        let row_number = u32::try_from(row_index + 1)
            .map_err(|_| ImportError::new("CSV row number is out of range"))?;
        for (column_index, raw) in fields.iter().enumerate() {
            if raw.is_empty() {
                continue;
            }
            let column_number = u32::try_from(column_index + 1)
                .map_err(|_| ImportError::new("CSV column index is out of range"))?;
            let value = if options.csv_all_text {
                CellValue::Text(raw.clone())
            } else if row_number >= 2 {
                match column_plans.get(column_index).and_then(Option::as_ref) {
                    Some(ColumnPlan::Amount(style)) => parse_amount(raw, style.convention)
                        .map(|parsed| CellValue::Number(parsed.value))
                        .unwrap_or_else(|| csv_value(raw)),
                    Some(ColumnPlan::Date { order, .. }) => parse_date_for_order(raw, *order)
                        .map(CellValue::Date)
                        .unwrap_or_else(|| csv_value(raw)),
                    Some(ColumnPlan::Text) => CellValue::Text(raw.clone()),
                    None => csv_value(raw),
                }
            } else {
                csv_value(raw)
            };
            let value_len = match &value {
                CellValue::Text(text) => text.chars().count(),
                CellValue::Formula(text) => text.chars().count(),
                _ => raw.chars().count(),
            };
            if value_len > super::super::CELL_TEXT_LIMIT {
                return Err(ImportError::new(format!(
                    "cell at row {row_number} column {column_number} exceeds {} characters",
                    super::super::CELL_TEXT_LIMIT
                )));
            }
            if let CellValue::Text(text) = &value {
                text_bytes = text_bytes.saturating_add(text.len());
                if text_bytes > MAX_IMPORT_TEXT_BYTES {
                    return Err(ImportError::new(
                        "CSV cell text exceeds the import memory limit",
                    ));
                }
            }
            cells += 1;
            if cells > MAX_IMPORT_CELLS {
                return Err(ImportError::new(format!(
                    "CSV has more than {MAX_IMPORT_CELLS} cells"
                )));
            }
            sheet
                .cells
                .insert(CellRef::new(row_number, column_number), value);
        }
    }

    for (column_index, plan) in column_plans.iter().enumerate() {
        let Some(plan) = plan else {
            continue;
        };
        let format = match plan {
            ColumnPlan::Amount(style) => amount_format(style),
            ColumnPlan::Date { format, .. } => format.clone(),
            ColumnPlan::Text => continue,
        };
        if rows.len() < 2 {
            continue;
        }
        let range = CellRange::new(
            CellRef::new(2, (column_index + 1) as u32),
            CellRef::new(rows.len() as u32, (column_index + 1) as u32),
        )
        .map_err(ImportError::new)?;
        let cell_format = CellFormat {
            number_format: Some(format),
            ..Default::default()
        };
        sheet.formats.push(FormatRule {
            target: FormatRange::Cells(range),
            format: cell_format,
        });
    }

    Ok(ImportPlan {
        report,
        spreadsheet: Spreadsheet::new(vec![sheet]),
    })
}

fn csv_kept_text_reason(note: &str) -> String {
    if note.contains("amount formats are ambiguous or inconsistent") {
        "its amounts are written in different ways, so Rain couldn't read them all as numbers"
            .to_owned()
    } else if note.contains("amount format is ambiguous") {
        "its amounts could be read as either a decimal point or a decimal comma".to_owned()
    } else if note.contains("mixed currency symbols") {
        "it has more than one currency symbol".to_owned()
    } else if note.contains("date order is ambiguous") {
        "its dates could be read as day-first or month-first".to_owned()
    } else if note.contains("date order is inconsistent") {
        "its dates are not all written in the same order".to_owned()
    } else {
        "Rain couldn't tell whether its values are numbers or text".to_owned()
    }
}

fn decode_text(bytes: &[u8]) -> Result<(String, &'static str), ImportError> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let text = std::str::from_utf8(&bytes[3..])
            .map_err(|_| ImportError::new("CSV is not valid UTF-8"))?;
        return Ok((text.to_owned(), "UTF-8 with byte order mark"));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let text = decode_utf16(&bytes[2..], true)?;
        return Ok((text, "UTF-16LE with byte order mark"));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let text = decode_utf16(&bytes[2..], false)?;
        return Ok((text, "UTF-16BE with byte order mark"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ImportError::new("CSV is not valid UTF-8 or UTF-16 with a byte order mark"))?;
    Ok((text.to_owned(), "UTF-8"))
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String, ImportError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(ImportError::new("UTF-16 CSV has an odd number of bytes"));
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| {
            if little_endian {
                u16::from_le_bytes(*chunk)
            } else {
                u16::from_be_bytes(*chunk)
            }
        })
        .collect();
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .map_err(|_| ImportError::new("UTF-16 CSV contains invalid surrogate pairs"))
}

fn detect_delimiter(text: &str) -> char {
    let chars: Vec<char> = text.chars().collect();
    let mut comma = 0usize;
    let mut semicolon = 0usize;
    let mut tab = 0usize;
    let mut in_quotes = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            if in_quotes && index + 1 < chars.len() && chars[index + 1] == '"' {
                index += 2;
                continue;
            }
            in_quotes = !in_quotes;
        } else if !in_quotes {
            match ch {
                ',' => comma += 1,
                ';' => semicolon += 1,
                '\t' => tab += 1,
                _ => {}
            }
        }
        index += 1;
    }
    if comma >= semicolon && comma >= tab {
        ','
    } else if semicolon >= tab {
        ';'
    } else {
        '\t'
    }
}

fn parse_rows(text: &str, delimiter: char) -> Result<Vec<Vec<String>>, ImportError> {
    let chars: Vec<char> = text.chars().collect();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut index = 0usize;
    let mut line = 1u32;
    let mut total_fields = 0usize;
    while index < chars.len() {
        let mut fields: Vec<String> = Vec::new();
        let mut field = String::new();
        let mut in_quotes = false;
        let mut quote_line = line;
        let mut field_quoted = false;
        let mut record_started = false;
        loop {
            if index >= chars.len() {
                if in_quotes {
                    return Err(ImportError::new(format!(
                        "CSV line {quote_line}: unclosed quote"
                    )));
                }
                if record_started || !field.is_empty() || !fields.is_empty() {
                    fields.push(field);
                    record_started = true;
                }
                break;
            }
            let ch = chars[index];
            if in_quotes {
                if ch == '"' {
                    if index + 1 < chars.len() && chars[index + 1] == '"' {
                        field.push('"');
                        index += 2;
                    } else {
                        in_quotes = false;
                        index += 1;
                    }
                } else {
                    if ch == '\n' || ch == '\r' {
                        line += 1;
                    }
                    field.push(ch);
                    index += 1;
                }
                record_started = true;
                continue;
            }
            if ch == '"' && field.is_empty() && !field_quoted {
                in_quotes = true;
                field_quoted = true;
                quote_line = line;
                record_started = true;
                index += 1;
                continue;
            }
            if ch == delimiter {
                fields.push(std::mem::take(&mut field));
                field_quoted = false;
                record_started = true;
                index += 1;
                continue;
            }
            if ch == '\r' || ch == '\n' {
                if ch == '\r' && index + 1 < chars.len() && chars[index + 1] == '\n' {
                    index += 1;
                }
                index += 1;
                line += 1;
                fields.push(std::mem::take(&mut field));
                record_started = true;
                break;
            }
            field.push(ch);
            record_started = true;
            index += 1;
        }
        if !record_started {
            break;
        }
        if fields.len() > MAX_COLUMNS as usize {
            return Err(ImportError::new(format!(
                "CSV row {} has more than {MAX_COLUMNS} columns",
                rows.len() + 1
            )));
        }
        total_fields += fields.len();
        if total_fields > MAX_CSV_FIELDS {
            return Err(ImportError::new("CSV has too many fields"));
        }
        rows.push(fields);
        if rows.len() > MAX_ROWS as usize {
            return Err(ImportError::new(format!(
                "CSV has more than {MAX_ROWS} rows"
            )));
        }
        if index >= chars.len() {
            break;
        }
    }
    Ok(rows)
}

fn csv_value(raw: &str) -> CellValue {
    if raw.starts_with('=') {
        return CellValue::Text(raw.to_owned());
    }
    if raw == "TRUE" {
        return CellValue::Bool(true);
    }
    if raw == "FALSE" {
        return CellValue::Bool(false);
    }
    if let Some(number) = csv_number(raw) {
        return CellValue::Number(number);
    }
    if let Some(date) = SpreadsheetDate::parse(raw) {
        return CellValue::Date(date);
    }
    CellValue::Text(raw.to_owned())
}

fn csv_number(raw: &str) -> Option<f64> {
    let integer_part = raw
        .strip_prefix('-')
        .unwrap_or(raw)
        .split('.')
        .next()
        .unwrap_or("");
    if integer_part.chars().filter(|c| c.is_ascii_digit()).count() > 15 {
        return None;
    }
    parse_number(raw)
}

fn column_letter(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        letters.push((b'A' + rem as u8) as char);
        column = (column - 1) / 26;
    }
    letters.iter().rev().collect()
}

fn header_looks_like_identifier(header: &str) -> bool {
    let lower = header.to_lowercase();
    for word in lower.split(|c: char| !c.is_alphanumeric()) {
        if matches!(
            word,
            "id" | "ids"
                | "code"
                | "codes"
                | "sku"
                | "isbn"
                | "phone"
                | "phones"
                | "tel"
                | "telephone"
                | "mobile"
                | "zip"
                | "postal"
                | "postcode"
                | "ssn"
                | "ein"
                | "iban"
                | "bic"
                | "account"
                | "card"
                | "rrn"
        ) {
            return true;
        }
    }
    false
}

fn is_currency_symbol(ch: char) -> bool {
    matches!(ch, '$' | '€' | '£' | '¥')
}

struct AmountParts {
    negative: bool,
    currency: Option<(char, bool)>,
    body: String,
    parentheses: bool,
}

fn amount_parts(raw: &str) -> Option<AmountParts> {
    let mut text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let mut negative = false;
    let mut parentheses = false;
    if text.starts_with('(') {
        if !text.ends_with(')') {
            return None;
        }
        negative = true;
        parentheses = true;
        text = text[1..text.len() - 1].trim();
    }
    let mut currency = None;
    let mut saw_sign = false;
    loop {
        let mut changed = false;
        if let Some(rest) = text.strip_prefix('-') {
            if saw_sign {
                return None;
            }
            negative = !negative;
            saw_sign = true;
            text = rest.trim();
            changed = true;
        } else if text.starts_with('+') {
            return None;
        }
        if let Some(first) = text.chars().next()
            && is_currency_symbol(first)
        {
            if currency.is_some() {
                return None;
            }
            currency = Some((first, true));
            text = text[first.len_utf8()..].trim();
            changed = true;
        }
        if !changed {
            break;
        }
    }
    if let Some(last) = text.chars().last()
        && is_currency_symbol(last)
    {
        if currency.is_some() {
            return None;
        }
        currency = Some((last, false));
        text = text[..text.len() - last.len_utf8()].trim();
    }
    if text.is_empty() || text.starts_with('+') || text.starts_with('-') {
        return None;
    }
    if text
        .chars()
        .any(|c| !c.is_ascii_digit() && c != '.' && c != ',')
    {
        return None;
    }
    Some(AmountParts {
        negative,
        currency,
        body: text.to_owned(),
        parentheses,
    })
}

fn parse_amount_body(body: &str, convention: AmountConvention) -> Option<(f64, usize, bool)> {
    let (decimal_sep, group_sep) = match convention {
        AmountConvention::DotDecimal => ('.', ','),
        AmountConvention::CommaDecimal => (',', '.'),
    };
    if body.matches(decimal_sep).count() > 1 {
        return None;
    }
    let (int_part, frac_part) = match body.split_once(decimal_sep) {
        Some((int_part, frac_part)) => {
            if frac_part.is_empty() || !frac_part.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            (int_part, Some(frac_part))
        }
        None => (body, None),
    };
    if int_part.is_empty() {
        return None;
    }
    let mut grouping = false;
    let int_digits = if int_part.contains(group_sep) {
        grouping = true;
        let groups: Vec<&str> = int_part.split(group_sep).collect();
        if groups.len() < 2 || groups[0].is_empty() || groups[0].len() > 3 {
            return None;
        }
        if groups[0].len() > 1 && groups[0].starts_with('0') {
            return None;
        }
        if groups
            .iter()
            .skip(1)
            .any(|group| group.len() != 3 || !group.chars().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        if !groups[0].chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        groups.concat()
    } else {
        if !int_part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if int_part.len() > 1 && int_part.starts_with('0') {
            return None;
        }
        int_part.to_owned()
    };
    if int_digits.chars().filter(|c| c.is_ascii_digit()).count() > 15 {
        return None;
    }
    let decimals = frac_part.map_or(0, str::len);
    let normalized = match frac_part {
        Some(frac) => format!("{int_digits}.{frac}"),
        None => int_digits,
    };
    let value = parse_number(&normalized)?;
    Some((value, decimals, grouping))
}

fn parse_amount(raw: &str, convention: AmountConvention) -> Option<ParsedAmount> {
    let parts = amount_parts(raw)?;
    let (value, decimals, grouping) = parse_amount_body(&parts.body, convention)?;
    Some(ParsedAmount {
        value: if parts.negative { -value } else { value },
        currency: parts.currency,
        parentheses: parts.parentheses,
        decimals,
        grouping,
    })
}

fn amount_format(style: &AmountStyle) -> String {
    let base = if style.decimals == 0 {
        "#,##0".to_owned()
    } else {
        format!("#,##0.{}", "0".repeat(style.decimals))
    };
    let positive = match style.currency {
        Some(('$', true)) => format!("${base}"),
        Some((symbol, true)) => format!("\"{symbol}\"{base}"),
        Some((symbol, false)) => format!("{base}\"{symbol}\""),
        None => base.clone(),
    };
    if style.parentheses_negative {
        let negative = match style.currency {
            Some(('$', true)) => format!("(${base})"),
            Some((symbol, true)) => format!("(\"{symbol}\"{base})"),
            Some((symbol, false)) => format!("({base}\"{symbol}\")"),
            None => format!("({base})"),
        };
        format!("{positive};{negative}")
    } else {
        positive
    }
}

fn plan_amount_column(
    data: &[&str],
    header: &str,
    column_letter: &str,
) -> Option<(Option<ColumnPlan>, String)> {
    let mut dot = Vec::with_capacity(data.len());
    let mut comma = Vec::with_capacity(data.len());
    for raw in data {
        dot.push(parse_amount(raw, AmountConvention::DotDecimal));
        comma.push(parse_amount(raw, AmountConvention::CommaDecimal));
    }
    let dot_all = dot.iter().all(Option::is_some);
    let comma_all = comma.iter().all(Option::is_some);
    if !dot_all && !comma_all {
        let has_bank_feature = data.iter().any(|raw| {
            let trimmed = raw.trim();
            trimmed.starts_with('(')
                || trimmed.chars().any(is_currency_symbol)
                || trimmed.contains(',')
                || trimmed.contains('.')
        });
        if has_bank_feature
            && data.iter().all(|raw| {
                let trimmed = raw.trim();
                trimmed.chars().all(|c| {
                    c.is_ascii_digit()
                        || matches!(
                            c,
                            '.' | ',' | '-' | '+' | '(' | ')' | '$' | '€' | '£' | '¥' | ' '
                        )
                })
            })
        {
            return Some((
                None,
                format!(
                    "CSV column {column_letter} ({header:?}) was kept as text: amount formats are ambiguous or inconsistent"
                ),
            ));
        }
        return None;
    }
    let convention = if dot_all && comma_all {
        let same = dot.iter().zip(comma.iter()).all(|(a, b)| match (a, b) {
            (Some(a), Some(b)) => (a.value - b.value).abs() == 0.0,
            _ => false,
        });
        if !same {
            return Some((
                None,
                format!(
                    "CSV column {column_letter} ({header:?}) was kept as text: amount format is ambiguous"
                ),
            ));
        }
        AmountConvention::DotDecimal
    } else if dot_all {
        AmountConvention::DotDecimal
    } else {
        AmountConvention::CommaDecimal
    };
    let parsed: Vec<ParsedAmount> = if convention == AmountConvention::DotDecimal {
        dot.into_iter().flatten().collect()
    } else {
        comma.into_iter().flatten().collect()
    };
    let mut currencies: Vec<(char, bool)> =
        parsed.iter().filter_map(|item| item.currency).collect();
    currencies.sort_unstable();
    currencies.dedup();
    if currencies.len() > 1 {
        return Some((
            None,
            format!(
                "CSV column {column_letter} ({header:?}) was kept as text: mixed currency symbols"
            ),
        ));
    }
    let currency = currencies.first().copied();
    let decimals = parsed.iter().map(|item| item.decimals).max().unwrap_or(0);
    let parentheses = parsed.iter().any(|item| item.parentheses);
    let grouping = parsed.iter().any(|item| item.grouping);
    let has_feature = currency.is_some()
        || parentheses
        || grouping
        || convention == AmountConvention::CommaDecimal
            && parsed.iter().any(|item| item.decimals > 0);
    if !has_feature {
        return None;
    }
    let style = AmountStyle {
        convention,
        currency,
        parentheses_negative: parentheses,
        decimals,
    };
    let format = amount_format(&style);
    let decimal_name = match convention {
        AmountConvention::DotDecimal => "decimal point",
        AmountConvention::CommaDecimal => "decimal comma",
    };
    let mut how = vec![decimal_name.to_owned()];
    if grouping {
        how.push(match convention {
            AmountConvention::DotDecimal => "comma thousands grouping".to_owned(),
            AmountConvention::CommaDecimal => "dot thousands grouping".to_owned(),
        });
    }
    if let Some((symbol, prefix)) = currency {
        how.push(format!(
            "currency {symbol} {}",
            if prefix { "prefix" } else { "suffix" }
        ));
    }
    if parentheses {
        how.push("parentheses for negatives".to_owned());
    }
    Some((
        Some(ColumnPlan::Amount(style)),
        format!(
            "Converted CSV column {column_letter} ({header:?}) to amounts ({}) with number format \"{format}\"",
            how.join(", ")
        ),
    ))
}

fn parse_date_candidates(raw: &str) -> Vec<(DateOrder, NaiveDate)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '/' | '-'))
    {
        return Vec::new();
    }
    let parts: Vec<&str> = trimmed.split(['.', '/', '-']).collect();
    if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
        return Vec::new();
    }
    if parts
        .iter()
        .any(|part| !part.chars().all(|c| c.is_ascii_digit()))
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    if parts[0].len() == 4 && parts[1].len() <= 2 && parts[2].len() <= 2 {
        if let (Ok(year), Ok(month), Ok(day)) = (
            parts[0].parse::<i32>(),
            parts[1].parse::<u32>(),
            parts[2].parse::<u32>(),
        ) && let Some(date) = NaiveDate::from_ymd_opt(year, month, day)
        {
            out.push((DateOrder::YearMonthDay, date));
        }
        return out;
    }
    if parts[0].len() <= 2 && parts[1].len() <= 2 && parts[2].len() == 4 {
        let (first, second, year) = match (
            parts[0].parse::<u32>(),
            parts[1].parse::<u32>(),
            parts[2].parse::<i32>(),
        ) {
            (Ok(first), Ok(second), Ok(year)) => (first, second, year),
            _ => return out,
        };
        if let Some(date) = NaiveDate::from_ymd_opt(year, second, first) {
            out.push((DateOrder::DayMonthYear, date));
        }
        if let Some(date) = NaiveDate::from_ymd_opt(year, first, second) {
            out.push((DateOrder::MonthDayYear, date));
        }
    }
    out
}

fn parse_date_for_order(raw: &str, order: DateOrder) -> Option<SpreadsheetDate> {
    parse_date_candidates(raw)
        .into_iter()
        .find(|(candidate_order, _)| *candidate_order == order)
        .map(|(_, date)| SpreadsheetDate { date, time: None })
}

fn plan_date_column(
    data: &[&str],
    header: &str,
    column_letter: &str,
) -> Option<(Option<ColumnPlan>, String)> {
    let all_candidates: Vec<Vec<(DateOrder, NaiveDate)>> =
        data.iter().map(|raw| parse_date_candidates(raw)).collect();
    if all_candidates.iter().any(Vec::is_empty) {
        // Some cells look like ambiguous numeric dates but the column is mixed.
        let any_ambiguous = all_candidates.iter().any(|candidates| candidates.len() > 1);
        if any_ambiguous {
            return Some((
                None,
                format!(
                    "CSV column {column_letter} ({header:?}) was kept as text: date order is ambiguous"
                ),
            ));
        }
        return None;
    }
    let mut common: Vec<DateOrder> = all_candidates[0].iter().map(|(order, _)| *order).collect();
    for candidates in all_candidates.iter().skip(1) {
        common.retain(|order| candidates.iter().any(|(candidate, _)| candidate == order));
    }
    if common.len() != 1 {
        let message = if common.is_empty() {
            format!(
                "CSV column {column_letter} ({header:?}) was kept as text: date order is inconsistent"
            )
        } else {
            format!(
                "CSV column {column_letter} ({header:?}) was kept as text: date order is ambiguous (no day above 12 and year is not first)"
            )
        };
        return Some((None, message));
    }
    let order = common[0];
    let how = match order {
        DateOrder::DayMonthYear => "day-first",
        DateOrder::MonthDayYear => "month-first",
        DateOrder::YearMonthDay => "year-first",
    };
    let format = "yyyy-mm-dd".to_owned();
    Some((
        Some(ColumnPlan::Date {
            order,
            format: format.clone(),
        }),
        format!(
            "Converted CSV column {column_letter} ({header:?}) to dates ({how}) with number format \"{format}\""
        ),
    ))
}
