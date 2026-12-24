use std::path::Path;

use super::super::{
    CellRef, CellValue, MAX_COLUMNS, MAX_ROWS, Sheet, Spreadsheet, SpreadsheetDate, parse_number,
};
use super::{
    ImportError, ImportFormat, ImportPlan, ImportReport, MAX_IMPORT_CELLS, MAX_IMPORT_TEXT_BYTES,
    NoticeKind, sheet_name_from_stem,
};

pub(crate) fn plan(source: &str, bytes: &[u8]) -> Result<ImportPlan, ImportError> {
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
    report.note(format!("CSV encoding: {encoding}"));
    report.note(format!("CSV delimiter: {delimiter_name}"));
    report.note(
        "CSV numbers follow Rain's typed-cell rules; text with leading zeros, phone numbers and integer IDs over 15 digits stay text",
    );
    report.note(
        "CSV text becomes a date only in Rain's ISO form YYYY-MM-DD or YYYY-MM-DDTHH:MM[:SS]; other date-like text stays text",
    );
    report.note("CSV text starting with = stays text");

    let source_stem = Path::new(source)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let sheet_name = sheet_name_from_stem(&source_stem);
    if !source_stem.is_empty() && source_stem != sheet_name {
        report.sheet_renames.push(super::SheetRename {
            from: source_stem,
            to: sheet_name.clone(),
            reason: "file name is not a valid Sheet name".to_owned(),
        });
    }
    let mut sheet = Sheet::new(sheet_name);

    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    let mut row = 1u32;
    let mut cells = 0usize;
    let mut text_bytes = 0usize;

    while index < chars.len() {
        let mut fields: Vec<String> = Vec::new();
        let mut field = String::new();
        let mut in_quotes = false;
        let mut record_started = false;
        loop {
            if index >= chars.len() {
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
                    field.push(ch);
                    index += 1;
                }
                record_started = true;
                continue;
            }
            if ch == '"' && field.is_empty() {
                in_quotes = true;
                record_started = true;
                index += 1;
                continue;
            }
            if ch == delimiter {
                fields.push(std::mem::take(&mut field));
                record_started = true;
                index += 1;
                continue;
            }
            if ch == '\r' || ch == '\n' {
                if ch == '\r' && index + 1 < chars.len() && chars[index + 1] == '\n' {
                    index += 1;
                }
                index += 1;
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
        if row > MAX_ROWS {
            return Err(ImportError::new(format!(
                "CSV has more than {MAX_ROWS} rows"
            )));
        }
        if fields.len() > MAX_COLUMNS as usize {
            return Err(ImportError::new(format!(
                "CSV row {row} has more than {MAX_COLUMNS} columns"
            )));
        }
        for (col_index, raw) in fields.into_iter().enumerate() {
            if raw.is_empty() {
                continue;
            }
            let column = u32::try_from(col_index + 1)
                .map_err(|_| ImportError::new("CSV column index is out of range"))?;
            let value = csv_value(&raw);
            let value_len = match &value {
                CellValue::Text(text) => text.chars().count(),
                CellValue::Formula(text) => text.chars().count(),
                _ => raw.chars().count(),
            };
            if value_len > super::super::CELL_TEXT_LIMIT {
                return Err(ImportError::new(format!(
                    "cell at row {row} column {column} exceeds {} characters",
                    super::super::CELL_TEXT_LIMIT
                )));
            }
            if matches!(value, CellValue::Text(_)) {
                text_bytes = text_bytes.saturating_add(value_len);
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
            sheet.cells.insert(CellRef::new(row, column), value);
        }
        row = row.saturating_add(1);
        if index >= chars.len() {
            break;
        }
    }

    Ok(ImportPlan {
        report,
        spreadsheet: Spreadsheet::new(vec![sheet]),
    })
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
    // Long integer IDs must stay text even when an f64 can hold their digits.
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

#[allow(dead_code)]
fn _keep_notice_kind_used(_: NoticeKind) {}
