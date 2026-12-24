use std::collections::BTreeMap;

use super::super::{CellRef, CellValue, CellValueType, Spreadsheet, format_number};
use super::{
    ExportCellResult, ExportError, ExportFormat, ExportNoticeKind, ExportReport, ExportResults,
    ExportedSpreadsheet, SheetExportResults,
};

pub(crate) fn write(
    spreadsheet: &Spreadsheet,
    results: &ExportResults,
    sheet_name: Option<&str>,
) -> Result<ExportedSpreadsheet, ExportError> {
    let index = choose_sheet(spreadsheet, sheet_name)?;
    let sheet = &spreadsheet.sheets[index];
    let mut report = ExportReport::new(ExportFormat::Csv);
    report.sheet = Some(sheet.name.clone());
    if let Some(problem) = &results.calculation_problem {
        report.notice(
            ExportNoticeKind::CalculationFailed,
            sheet.name.clone(),
            problem.clone(),
        );
    }
    report.note(
        "CSV is UTF-8 without a byte order mark, with CRLF line endings (RFC 4180) so Excel and Numbers read rows correctly",
    );
    let sheet_results = results.sheet(index, &sheet.name);
    let cells = collect_cells(sheet, sheet_results);

    let mut max_row = 0u32;
    let mut max_col = 0u32;
    for (&cell, value) in &cells {
        if !value.displayed.is_empty() {
            max_row = max_row.max(cell.row);
            max_col = max_col.max(cell.column);
        }
    }

    let mut out = String::new();
    let mut prefixed = 0usize;
    for row in 1..=max_row {
        let mut fields: Vec<String> = Vec::new();
        for column in 1..=max_col {
            let cell = CellRef::new(row, column);
            let (displayed, value_type) = cells
                .get(&cell)
                .map(|result| (result.displayed.as_str(), result.value_type))
                .unwrap_or(("", CellValueType::Empty));
            let mut field = displayed.to_owned();
            if value_type == CellValueType::Text
                && field
                    .chars()
                    .next()
                    .is_some_and(|ch| matches!(ch, '=' | '+' | '-' | '@'))
            {
                field.insert(0, '\'');
                prefixed += 1;
            }
            fields.push(csv_field(&field));
        }
        let mut last = fields.len();
        while last > 0 && fields[last - 1].is_empty() {
            last -= 1;
        }
        out.push_str(&fields[..last].join(","));
        out.push_str("\r\n");
    }
    if prefixed > 0 {
        let detail = format!(
            "{prefixed} text cells starting with =, +, - or @ were prefixed with ' so spreadsheet apps do not run them as formulas"
        );
        report.note(detail.clone());
        report.notice(
            ExportNoticeKind::CsvFormulaPrefix,
            sheet.name.clone(),
            detail,
        );
    }
    Ok(ExportedSpreadsheet {
        bytes: out.into_bytes(),
        report,
        rev: None,
    })
}

fn choose_sheet(spreadsheet: &Spreadsheet, sheet_name: Option<&str>) -> Result<usize, ExportError> {
    if let Some(name) = sheet_name {
        return spreadsheet
            .sheets
            .iter()
            .position(|sheet| sheet.name == name)
            .ok_or_else(|| {
                let names = spreadsheet.sheet_names().join(", ");
                ExportError::new(format!("sheet '{name}' not found; Sheets: {names}"))
            });
    }
    match spreadsheet.sheets.len() {
        0 => Err(ExportError::new("spreadsheet has no Sheets")),
        1 => Ok(0),
        count => {
            let names = spreadsheet.sheet_names().join(", ");
            Err(ExportError::new(format!(
                "spreadsheet has {count} Sheets; choose one with --sheet ({names})"
            )))
        }
    }
}

fn collect_cells(
    sheet: &super::super::Sheet,
    sheet_results: Option<&SheetExportResults>,
) -> BTreeMap<CellRef, ExportCellResult> {
    let mut cells: BTreeMap<CellRef, ExportCellResult> = BTreeMap::new();
    if let Some(results) = sheet_results {
        cells.extend(results.cells.clone());
    }
    for (cell, value) in &sheet.cells {
        cells.entry(*cell).or_insert_with(|| {
            let displayed = match value {
                CellValue::Text(text) => text.clone(),
                CellValue::Number(number) => format_number(*number),
                CellValue::Bool(true) => "TRUE".to_owned(),
                CellValue::Bool(false) => "FALSE".to_owned(),
                CellValue::Date(date) => date.to_iso(),
                CellValue::Formula(_) => String::new(),
            };
            let value_type = match value {
                CellValue::Text(_) => CellValueType::Text,
                CellValue::Number(_) => CellValueType::Number,
                CellValue::Bool(_) => CellValueType::Boolean,
                CellValue::Date(_) => CellValueType::Date,
                CellValue::Formula(_) => CellValueType::Empty,
            };
            ExportCellResult {
                value: value.clone(),
                value_type,
                displayed,
                error: None,
                spilled: false,
            }
        });
    }
    for cell in sheet.kept_values.keys() {
        cells.entry(*cell).or_insert_with(|| ExportCellResult {
            value: CellValue::Text(String::new()),
            value_type: CellValueType::Empty,
            displayed: String::new(),
            error: None,
            spilled: false,
        });
    }
    cells
}

fn csv_field(field: &str) -> String {
    let needs_quotes = field.contains(',')
        || field.contains('"')
        || field.contains('\r')
        || field.contains('\n')
        || field.starts_with([' ', '\t'])
        || field.ends_with([' ', '\t']);
    if needs_quotes {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}
