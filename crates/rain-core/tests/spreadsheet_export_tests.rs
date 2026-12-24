use std::io::Read as _;

use rain_core::spreadsheet::export::{
    ExportFormat, ExportNoticeKind, ExportOptions, ExportResults, export_csv,
    export_csv_with_options, export_xlsx,
};
use rain_core::spreadsheet::import::{
    ImportOptions, plan_import_bytes, plan_import_bytes_with_options,
};
use rain_core::spreadsheet::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ColorChoice, FormatRange, FormatRule,
    FrozenPanes, MAX_ROWS, NamedColor, Sheet, Spreadsheet, SpreadsheetDate, apply_format_rule,
    simplify_format_rules, whole_sheet_target,
};

fn cell(a1: &str) -> CellRef {
    CellRef::parse_a1(a1).unwrap()
}

fn zip_text(bytes: &[u8], name: &str) -> String {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut file = archive.by_name(name).unwrap();
    let mut out = String::new();
    file.read_to_string(&mut out).unwrap();
    out
}

fn zip_names(bytes: &[u8]) -> Vec<String> {
    let archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    archive
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .collect()
}

fn sample_spreadsheet() -> Spreadsheet {
    let mut data = Sheet::new("Data");
    data.cells
        .insert(cell("A1"), CellValue::Text("Item".into()));
    data.cells
        .insert(cell("B1"), CellValue::Text("Amount".into()));
    data.cells
        .insert(cell("A2"), CellValue::Text("=not a formula".into()));
    data.cells.insert(cell("B2"), CellValue::Number(12.5));
    data.cells
        .insert(cell("A3"), CellValue::Text(" spaced \t\n ".into()));
    data.cells.insert(cell("B3"), CellValue::Number(-5.0));
    data.cells
        .insert(cell("C1"), CellValue::Formula("=SUM(B2:B3)".into()));
    data.cells
        .insert(cell("C2"), CellValue::Formula("=B2*2".into()));
    data.cells.insert(cell("D1"), CellValue::Bool(true));
    data.cells.insert(
        cell("D2"),
        CellValue::Date(SpreadsheetDate::parse("2024-02-29").unwrap()),
    );
    data.cells
        .insert(cell("E1"), CellValue::Formula("=1/0".into()));
    data.column_widths.insert(1, 130);
    data.column_widths.insert(2, 96);
    data.frozen = FrozenPanes {
        rows: 1,
        columns: 1,
    };
    data.formats.push(FormatRule {
        target: FormatRange::Cells(CellRange::parse_a1("A1:B1").unwrap()),
        format: CellFormat {
            bold: Some(true),
            fill: Some(ColorChoice::Named(NamedColor::Blue)),
            align: Some(Alignment::Center),
            ..Default::default()
        },
    });
    data.formats.push(FormatRule {
        target: FormatRange::Columns { from: 2, to: 2 },
        format: CellFormat {
            number_format: Some("$#,##0.00".into()),
            text: Some(ColorChoice::Named(NamedColor::Rose)),
            ..Default::default()
        },
    });
    data.formats.push(FormatRule {
        target: FormatRange::Rows { from: 1, to: 1 },
        format: CellFormat {
            italic: Some(true),
            ..Default::default()
        },
    });
    let mut other = Sheet::new("Summary");
    other
        .cells
        .insert(cell("A1"), CellValue::Formula("=Data!C1".into()));
    other
        .kept_values
        .insert(cell("A2"), "=WEBSERVICE(\"https://example.test\")".into());
    other
        .cells
        .insert(cell("A2"), CellValue::Text("kept".into()));
    Spreadsheet::new(vec![data, other])
}

#[test]
fn xlsx_export_import_roundtrip() {
    let spreadsheet = sample_spreadsheet();
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    assert_eq!(exported.report.format, ExportFormat::Xlsx);
    let plan = plan_import_bytes("out.xlsx", &exported.bytes).unwrap();
    let imported = plan.spreadsheet;
    assert_eq!(imported.sheets.len(), 2);
    let data = &imported.sheets[0];
    assert_eq!(
        data.cells.get(&cell("A2")),
        Some(&CellValue::Text("=not a formula".into()))
    );
    assert_eq!(
        data.cells.get(&cell("A3")),
        Some(&CellValue::Text(" spaced \t\n ".into()))
    );
    assert_eq!(data.cells.get(&cell("B3")), Some(&CellValue::Number(-5.0)));
    assert_eq!(
        data.cells.get(&cell("C1")),
        Some(&CellValue::Formula("=SUM(B2:B3)".into()))
    );
    assert_eq!(
        data.cells.get(&cell("C2")),
        Some(&CellValue::Formula("=B2*2".into()))
    );
    assert_eq!(data.cells.get(&cell("D1")), Some(&CellValue::Bool(true)));
    assert_eq!(
        data.cells.get(&cell("D2")),
        Some(&CellValue::Date(
            SpreadsheetDate::parse("2024-02-29").unwrap()
        ))
    );
    assert_eq!(data.column_widths.get(&1), Some(&130));
    assert_eq!(data.column_widths.get(&2), Some(&96));
    assert_eq!(
        data.frozen,
        FrozenPanes {
            rows: 1,
            columns: 1
        }
    );
    let fmt = data.cell_format(cell("A1"));
    assert!(fmt.bold && fmt.italic);
    assert_eq!(fmt.fill, Some(NamedColor::Blue));
    assert_eq!(fmt.align, Alignment::Center);
    let b2 = data.cell_format(cell("B2"));
    assert_eq!(b2.number_format.as_deref(), Some("$#,##0.00"));
    assert_eq!(b2.text, Some(NamedColor::Rose));
    let other = &imported.sheets[1];
    assert_eq!(
        other.cells.get(&cell("A1")),
        Some(&CellValue::Formula("=Data!C1".into()))
    );
    assert_eq!(
        other.kept_values.get(&cell("A2")).map(String::as_str),
        Some("=WEBSERVICE(\"https://example.test\")")
    );
    assert_eq!(
        other.cells.get(&cell("A2")),
        Some(&CellValue::Text("kept".into()))
    );
}

#[test]
fn xlsx_formula_prefixes_dynamic_arrays_and_recalc() {
    let mut sheet = Sheet::new("S");
    sheet.cells.insert(cell("A1"), CellValue::Number(3.0));
    sheet.cells.insert(cell("A2"), CellValue::Number(1.0));
    sheet.cells.insert(cell("A3"), CellValue::Number(2.0));
    sheet.cells.insert(
        cell("C1"),
        CellValue::Formula("=FILTER(A1:A3,A1:A3>1)".into()),
    );
    sheet
        .cells
        .insert(cell("D1"), CellValue::Formula("=LET(x,2,x*3)".into()));
    sheet
        .cells
        .insert(cell("E1"), CellValue::Formula("=LAMBDA(x,x+1)(4)".into()));
    sheet
        .cells
        .insert(cell("F1"), CellValue::Formula("=SUM(A1:A3)".into()));
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let names = zip_names(&exported.bytes);
    assert!(names.contains(&"xl/metadata.xml".to_owned()));
    let sheet_xml = zip_text(&exported.bytes, "xl/worksheets/sheet1.xml");
    assert!(sheet_xml.contains("_xlfn._xlws.FILTER"), "{sheet_xml}");
    assert!(
        sheet_xml.contains("_xlfn.LET(_xlpm.x,2,_xlpm.x*3)"),
        "{sheet_xml}"
    );
    assert!(
        sheet_xml.contains("_xlfn.LAMBDA(_xlpm.x,_xlpm.x+1)(4)"),
        "{sheet_xml}"
    );
    assert!(
        sheet_xml.contains("<f t=\"array\" ref=\"C1:C2\">"),
        "{sheet_xml}"
    );
    assert!(sheet_xml.contains("cm=\"1\""), "{sheet_xml}");
    // Non-spilling formulas must not be array formulas or dynamic.
    let f1 = sheet_xml.find("r=\"F1\"").unwrap();
    let f1_end = sheet_xml[f1..].find("</c>").unwrap() + f1;
    assert!(!sheet_xml[f1..f1_end].contains("cm="), "{sheet_xml}");
    assert!(
        !sheet_xml[f1..f1_end].contains("t=\"array\""),
        "{sheet_xml}"
    );
    // Spilled saved results are written too.
    assert!(sheet_xml.contains("r=\"C2\""), "{sheet_xml}");
    assert!(!exported.report.recalculate_on_load);
    let plan = plan_import_bytes("out.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    assert_eq!(
        imported.cells.get(&cell("C1")),
        Some(&CellValue::Formula("=FILTER(A1:A3,A1:A3>1)".into()))
    );
    assert_eq!(
        imported.cells.get(&cell("D1")),
        Some(&CellValue::Formula("=LET(x,2,x*3)".into()))
    );
    assert_eq!(
        imported.cells.get(&cell("E1")),
        Some(&CellValue::Formula("=LAMBDA(x,x+1)(4)".into()))
    );
    assert!(!imported.cells.contains_key(&cell("C2")));
}

#[test]
fn xlsx_limits_are_reported_not_cut_silently() {
    let mut sheet = Sheet::new("Data");
    sheet
        .cells
        .insert(cell("A1"), CellValue::Text("x".repeat(32_767 + 5)));
    sheet.cells.insert(
        cell("A2"),
        CellValue::Formula(format!("=SUM({})", "1+".repeat(5000) + "1")),
    );
    sheet.column_widths.insert(1, 5000);
    let bad_name = Sheet::new("A very long sheet name with / bad [chars]");
    let spreadsheet = Spreadsheet::new(vec![sheet, bad_name]);
    let results = ExportResults::default();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let kinds: Vec<ExportNoticeKind> = exported.report.notices.iter().map(|n| n.kind).collect();
    assert!(
        kinds.contains(&ExportNoticeKind::SheetRenamed),
        "{:?}",
        exported.report
    );
    assert!(kinds.contains(&ExportNoticeKind::CellTextTruncated));
    assert!(kinds.contains(&ExportNoticeKind::FormulaTooLong));
    assert!(kinds.contains(&ExportNoticeKind::ColumnWidthClamped));
    let plan = plan_import_bytes("out.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    assert_eq!(imported.name, "Data");
    match imported.cells.get(&cell("A1")) {
        Some(CellValue::Text(text)) => assert_eq!(text.chars().count(), 32_767),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(imported.column_widths.get(&1), Some(&2295));
}

#[test]
fn csv_displayed_values_quoting_and_formula_text_count() {
    let mut sheet = Sheet::new("Data");
    sheet
        .cells
        .insert(cell("A1"), CellValue::Text("Name".into()));
    sheet
        .cells
        .insert(cell("B1"), CellValue::Text("Value".into()));
    sheet
        .cells
        .insert(cell("A2"), CellValue::Text("a,b".into()));
    sheet.cells.insert(cell("B2"), CellValue::Number(-5.0));
    sheet
        .cells
        .insert(cell("A3"), CellValue::Text("=1+1".into()));
    sheet
        .cells
        .insert(cell("B3"), CellValue::Text("+1 555 0100".into()));
    sheet
        .cells
        .insert(cell("C3"), CellValue::Text("@cmd".into()));
    sheet.cells.insert(cell("D3"), CellValue::Text("-".into()));
    sheet
        .cells
        .insert(cell("E3"), CellValue::Text("-abc".into()));
    sheet
        .cells
        .insert(cell("F3"), CellValue::Text("+1-555-0100".into()));
    sheet
        .cells
        .insert(cell("A4"), CellValue::Text("line\nbreak".into()));
    sheet
        .cells
        .insert(cell("B4"), CellValue::Formula("=B2*2".into()));
    sheet.formats.push(FormatRule {
        target: FormatRange::Columns { from: 2, to: 2 },
        format: CellFormat {
            number_format: Some("$#,##0.00".into()),
            ..Default::default()
        },
    });
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();

    // By default the displayed values are written exactly.
    let exported = export_csv(&spreadsheet, &results, None).unwrap();
    let text = String::from_utf8(exported.bytes.clone()).unwrap();
    assert_eq!(
        text,
        "Name,Value\r\n\"a,b\",-$5.00\r\n=1+1,+1 555 0100,@cmd,-,-abc,+1-555-0100\r\n\"line\nbreak\",-$10.00\r\n"
    );
    assert_eq!(exported.report.formula_like_text_cells, Some(3));
    assert!(exported.report.notes.join("\n").contains("3 text cells"));
    assert!(
        exported
            .report
            .notices
            .iter()
            .any(|n| n.kind == ExportNoticeKind::CsvFormulaPrefix)
    );

    // The flag prefixes only the three cells that could run as formulas.
    let escaped = export_csv_with_options(
        &spreadsheet,
        &results,
        None,
        &ExportOptions {
            csv_escape_formulas: true,
        },
    )
    .unwrap();
    let text = String::from_utf8(escaped.bytes.clone()).unwrap();
    assert_eq!(
        text,
        "Name,Value\r\n\"a,b\",-$5.00\r\n'=1+1,+1 555 0100,'@cmd,-,'-abc,+1-555-0100\r\n\"line\nbreak\",-$10.00\r\n"
    );
    assert_eq!(escaped.report.formula_like_text_cells, Some(3));
    assert!(escaped.report.notes.join("\n").contains("prefixed with '"));
    assert!(exported.report.notes.join("\n").contains("CRLF"));
}

#[test]
fn csv_export_and_import_gives_the_same_text_back() {
    let mut sheet = Sheet::new("Data");
    let values = [
        "+1 555 0100",
        "-",
        "=1+1",
        "@cmd",
        "-abc",
        "+1-555-0100",
        "-5",
        "hello, world",
        "line\nbreak",
    ];
    for (index, value) in values.iter().enumerate() {
        sheet.cells.insert(
            CellRef::new(1, (index + 1) as u32),
            CellValue::Text((*value).into()),
        );
    }
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_csv(&spreadsheet, &results, None).unwrap();
    assert_eq!(exported.report.formula_like_text_cells, Some(3));
    let plan = plan_import_bytes_with_options(
        "out.csv",
        &exported.bytes,
        &ImportOptions { csv_all_text: true },
    )
    .unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    for (index, value) in values.iter().enumerate() {
        assert_eq!(
            imported.cells.get(&CellRef::new(1, (index + 1) as u32)),
            Some(&CellValue::Text((*value).into())),
            "{value:?}"
        );
    }
    // Default CSV import also keeps the phone number and lone sign as text.
    let plan = plan_import_bytes("out.csv", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    for (index, expected) in [
        (0usize, CellValue::Text("+1 555 0100".into())),
        (1, CellValue::Text("-".into())),
        (2, CellValue::Text("=1+1".into())),
        (3, CellValue::Text("@cmd".into())),
        (4, CellValue::Text("-abc".into())),
        (5, CellValue::Text("+1-555-0100".into())),
        (7, CellValue::Text("hello, world".into())),
    ] {
        assert_eq!(
            imported.cells.get(&CellRef::new(1, (index + 1) as u32)),
            Some(&expected)
        );
    }
}
#[test]
fn csv_requires_sheet_when_several() {
    let mut a = Sheet::new("One");
    a.cells.insert(cell("A1"), CellValue::Number(1.0));
    let b = Sheet::new("Two");
    let spreadsheet = Spreadsheet::new(vec![a, b]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let err = export_csv(&spreadsheet, &results, None).unwrap_err();
    assert!(err.message.contains("--sheet"), "{}", err.message);
    let exported = export_csv(&spreadsheet, &results, Some("One")).unwrap();
    assert_eq!(exported.bytes, b"1\r\n");
    assert_eq!(exported.report.sheet.as_deref(), Some("One"));
    assert!(export_csv(&spreadsheet, &results, Some("Nope")).is_err());
}

#[test]
fn xlsx_named_colours_map_back_to_the_same_names() {
    let colors = [
        NamedColor::Rose,
        NamedColor::Amber,
        NamedColor::Green,
        NamedColor::Blue,
        NamedColor::Violet,
        NamedColor::Grey,
    ];
    let mut sheet = Sheet::new("Colors");
    for (index, color) in colors.iter().enumerate() {
        let row = (index + 1) as u32;
        let cell = CellRef::new(row, 1);
        sheet
            .cells
            .insert(cell, CellValue::Text(color.as_str().into()));
        sheet.formats.push(FormatRule {
            target: FormatRange::Cells(CellRange::single(cell)),
            format: CellFormat {
                text: Some(ColorChoice::Named(*color)),
                fill: Some(ColorChoice::Named(*color)),
                ..Default::default()
            },
        });
    }
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let plan = plan_import_bytes("colors.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    for (index, color) in colors.iter().enumerate() {
        let format = imported.cell_format(CellRef::new((index + 1) as u32, 1));
        assert_eq!(format.text, Some(*color), "{color:?} text");
        assert_eq!(format.fill, Some(*color), "{color:?} fill");
    }
}

#[test]
fn xlsx_dates_use_1900_serials_without_the_false_leap_day() {
    let mut sheet = Sheet::new("Dates");
    sheet.cells.insert(
        cell("A1"),
        CellValue::Date(SpreadsheetDate::parse("1900-02-28").unwrap()),
    );
    sheet.cells.insert(
        cell("A2"),
        CellValue::Date(SpreadsheetDate::parse("1900-03-01").unwrap()),
    );
    sheet.cells.insert(
        cell("A3"),
        CellValue::Date(SpreadsheetDate::parse("2024-02-29").unwrap()),
    );
    sheet.cells.insert(
        cell("A4"),
        CellValue::Date(SpreadsheetDate::parse("2024-03-01").unwrap()),
    );
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let xml = zip_text(&exported.bytes, "xl/worksheets/sheet1.xml");
    assert!(xml.contains("r=\"A1\" s=\"1\"><v>59</v>"), "{xml}");
    assert!(xml.contains("r=\"A2\" s=\"1\"><v>61</v>"), "{xml}");
    assert!(xml.contains("r=\"A3\" s=\"1\"><v>45351</v>"), "{xml}");
    assert!(xml.contains("r=\"A4\" s=\"1\"><v>45352</v>"), "{xml}");
    assert!(!xml.contains("><v>60</v>"), "{xml}");
    let plan = plan_import_bytes("dates.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    for a1 in ["A1", "A2", "A3", "A4"] {
        assert_eq!(
            imported.cells.get(&cell(a1)),
            spreadsheet.sheets[0].cells.get(&cell(a1))
        );
    }
}

#[test]
fn xlsx_kept_value_from_another_workbook_is_written_as_its_value_with_a_notice() {
    let mut sheet = Sheet::new("Links");
    sheet
        .kept_values
        .insert(cell("A1"), "=[Book.xlsx]Sheet1!A1".into());
    sheet.cells.insert(cell("A1"), CellValue::Number(42.0));
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    assert!(
        exported.report.notices.iter().any(|notice| {
            notice.kind == ExportNoticeKind::KeptValueExternalWorkbook
                && notice.detail.contains("another workbook")
        }),
        "{:?}",
        exported.report
    );
    let xml = zip_text(&exported.bytes, "xl/worksheets/sheet1.xml");
    assert!(!xml.contains("<f>"), "{xml}");
    assert!(xml.contains("<v>42</v>"), "{xml}");
}

#[test]
fn xlsx_whole_sheet_formatting_does_not_write_a_million_cells() {
    let mut sheet = Sheet::new("Whole");
    sheet.formats.push(FormatRule {
        target: FormatRange::Cells(CellRange::parse_a1("A1:XFD1048576").unwrap()),
        format: CellFormat {
            fill: Some(ColorChoice::Named(NamedColor::Blue)),
            ..Default::default()
        },
    });
    sheet.formats.push(FormatRule {
        target: FormatRange::Rows {
            from: 1,
            to: 1_048_576,
        },
        format: CellFormat {
            bold: Some(true),
            ..Default::default()
        },
    });
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::default();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    assert!(
        exported.bytes.len() < 20_000,
        "{} bytes",
        exported.bytes.len()
    );
    let xml = zip_text(&exported.bytes, "xl/worksheets/sheet1.xml");
    assert_eq!(xml.matches("<c ").count(), 0, "{xml}");
    let plan = plan_import_bytes("whole.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    let format = imported.cell_format(cell("Z99"));
    assert!(format.bold);
    assert_eq!(format.fill, Some(NamedColor::Blue));
}

#[test]
fn xlsx_spill_range_operator_uses_anchorarray() {
    let mut sheet = Sheet::new("S");
    sheet
        .cells
        .insert(cell("A1"), CellValue::Formula("=A2#".into()));
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::default();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let xml = zip_text(&exported.bytes, "xl/worksheets/sheet1.xml");
    assert!(xml.contains("_xlfn.ANCHORARRAY(A2)"), "{xml}");
    assert!(!xml.contains("A2#"), "{xml}");
}

#[test]
fn xlsx_keeps_whole_sheet_row_column_and_percent_formats() {
    let mut formats = Vec::new();
    let sheet_target = whole_sheet_target();
    formats = apply_format_rule(
        &formats,
        &sheet_target,
        &CellFormat {
            fill: Some(ColorChoice::Named(NamedColor::Blue)),
            number_format: Some("0.0%".into()),
            ..Default::default()
        },
    );
    formats = apply_format_rule(
        &formats,
        &FormatRange::Rows { from: 1, to: 1 },
        &CellFormat {
            bold: Some(true),
            ..Default::default()
        },
    );
    formats = apply_format_rule(
        &formats,
        &FormatRange::Columns { from: 2, to: 2 },
        &CellFormat {
            number_format: Some("$#,##0.00".into()),
            ..Default::default()
        },
    );
    formats = apply_format_rule(
        &formats,
        &FormatRange::Cells(CellRange::parse_a1("A2:B2").unwrap()),
        &CellFormat {
            italic: Some(true),
            ..Default::default()
        },
    );
    formats = apply_format_rule(
        &formats,
        &FormatRange::Rows {
            from: 2,
            to: MAX_ROWS,
        },
        &CellFormat {
            fill: Some(ColorChoice::Named(NamedColor::Green)),
            ..Default::default()
        },
    );
    let mut sheet = Sheet::new("Tidy");
    sheet.cells.insert(cell("A1"), CellValue::Number(0.5));
    sheet.cells.insert(cell("B2"), CellValue::Number(12.0));
    sheet.cells.insert(cell("C2"), CellValue::Number(0.25));
    sheet.column_widths.insert(1, 130);
    sheet.column_widths.insert(2, 96);
    sheet.frozen = FrozenPanes {
        rows: 1,
        columns: 1,
    };
    sheet.formats = formats;
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let plan = plan_import_bytes("tidy.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    assert_eq!(
        simplify_format_rules(&imported.formats),
        simplify_format_rules(&spreadsheet.sheets[0].formats)
    );
    for a1 in ["A1", "B1", "A2", "B2", "C2", "Z9"] {
        assert_eq!(
            imported.cell_format(cell(a1)),
            spreadsheet.sheets[0].cell_format(cell(a1)),
            "{a1}"
        );
    }
    assert_eq!(
        imported.cell_format(cell("A1")).number_format.as_deref(),
        Some("0.0%")
    );
    assert_eq!(
        imported.cell_format(cell("B2")).number_format.as_deref(),
        Some("$#,##0.00")
    );
    assert!(imported.cell_format(cell("A2")).italic);
    assert_eq!(imported.column_widths.get(&1), Some(&130));
    assert_eq!(
        imported.frozen,
        FrozenPanes {
            rows: 1,
            columns: 1
        }
    );
}

#[test]
fn xlsx_spilled_cells_write_destination_or_anchor_number_format_styles() {
    let mut sheet = Sheet::new("S");
    sheet
        .cells
        .insert(cell("A1"), CellValue::Formula("=SEQUENCE(2,2)*1000".into()));
    let mut formats = Vec::new();
    formats = apply_format_rule(
        &formats,
        &FormatRange::Cells(CellRange::single(cell("A1"))),
        &CellFormat {
            number_format: Some("$#,##0.00".into()),
            ..CellFormat::default()
        },
    );
    formats = apply_format_rule(
        &formats,
        &FormatRange::Cells(CellRange::single(cell("A2"))),
        &CellFormat {
            number_format: Some("0.0%".into()),
            ..CellFormat::default()
        },
    );
    sheet.formats = formats;
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let plan = plan_import_bytes("spill.xlsx", &exported.bytes).unwrap();
    let imported = &plan.spreadsheet.sheets[0];
    assert_eq!(
        imported.cell_format(cell("A1")).number_format.as_deref(),
        Some("$#,##0.00")
    );
    assert_eq!(
        imported.cell_format(cell("B1")).number_format.as_deref(),
        Some("$#,##0.00")
    );
    assert_eq!(
        imported.cell_format(cell("A2")).number_format.as_deref(),
        Some("0.0%")
    );
    assert_eq!(
        imported.cell_format(cell("B2")).number_format.as_deref(),
        Some("$#,##0.00")
    );
}

#[test]
fn xlsx_writes_an_explicit_style_on_every_written_cell() {
    let mut sheet = Sheet::new("S");
    sheet.cells.insert(cell("A1"), CellValue::Number(1.0));
    sheet.cells.insert(cell("B1"), CellValue::Text("b".into()));
    sheet.cells.insert(cell("A2"), CellValue::Number(2.0));
    let mut formats = Vec::new();
    formats = apply_format_rule(
        &formats,
        &FormatRange::Columns { from: 1, to: 1 },
        &CellFormat {
            bold: Some(true),
            ..CellFormat::default()
        },
    );
    formats = apply_format_rule(
        &formats,
        &FormatRange::Rows { from: 1, to: 1 },
        &CellFormat {
            italic: Some(true),
            ..CellFormat::default()
        },
    );
    sheet.formats = formats;
    let spreadsheet = Spreadsheet::new(vec![sheet]);
    let results = ExportResults::calculate(&spreadsheet).unwrap();
    let exported = export_xlsx(&spreadsheet, &results).unwrap();
    let xml = zip_text(&exported.bytes, "xl/worksheets/sheet1.xml");
    let cells: Vec<&str> = xml.split("<c ").skip(1).collect();
    assert_eq!(cells.len(), 3, "{xml}");
    for cell in cells {
        let tag = cell.split('>').next().unwrap();
        assert!(tag.contains(" s=\""), "missing explicit style: {tag}");
    }
}
