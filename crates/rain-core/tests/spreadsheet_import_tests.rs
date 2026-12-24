use std::io::{Cursor, Write as _};

use chrono::{NaiveDate, NaiveTime};
use rain_core::spreadsheet::import::{
    ImportFormat, NoticeKind, plan_import_bytes, plan_import_file,
};
use rain_core::spreadsheet::{CellRef, CellValue, SpreadsheetDate};

fn zip_files(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn minimal_xlsx(
    sheet_name: &str,
    sheet_xml: &str,
    styles_xml: Option<&str>,
    shared_xml: Option<&str>,
    extra: &[(&str, &[u8])],
    workbook_xml_extra: &str,
    sheet_rels: Option<&str>,
) -> Vec<u8> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    files.push((
        "[Content_Types].xml".to_owned(),
        br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#.to_vec(),
    ));
    files.push((
        "_rels/.rels".to_owned(),
        br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_vec(),
    ));
    files.push((
        "xl/workbook.xml".to_owned(),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="{sheet_name}" sheetId="1" r:id="rId1"/></sheets>{workbook_xml_extra}</workbook>"#
        )
        .into_bytes(),
    ));
    files.push((
        "xl/_rels/workbook.xml.rels".to_owned(),
        br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#.to_vec(),
    ));
    let styles = styles_xml.unwrap_or(
        r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>"#,
    );
    files.push(("xl/styles.xml".to_owned(), styles.as_bytes().to_vec()));
    let shared = shared_xml.unwrap_or(
        r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="0" uniqueCount="0"/>"#,
    );
    files.push((
        "xl/sharedStrings.xml".to_owned(),
        shared.as_bytes().to_vec(),
    ));
    files.push((
        "xl/worksheets/sheet1.xml".to_owned(),
        sheet_xml.as_bytes().to_vec(),
    ));
    if let Some(rels) = sheet_rels {
        files.push((
            "xl/worksheets/_rels/sheet1.xml.rels".to_owned(),
            rels.as_bytes().to_vec(),
        ));
    }
    for (name, data) in extra {
        files.push(((*name).to_owned(), data.to_vec()));
    }
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    zip_files(&refs)
}

const SIMPLE_SHEET: &str = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Hello</t></is></c><c r="B1"><v>42</v></c></row></sheetData></worksheet>"#;

#[test]
fn csv_preserves_text_and_converts_typed_values() {
    let csv = "\"=SUM(1,2)\",007,+1-555-0100,1234567890123456,TRUE,FALSE,2024-01-02,2024-01-02 10:00, 42 ,\"a,b\",\"line\nbreak\",012345678901234\n";
    let plan = plan_import_bytes("data.csv", csv.as_bytes()).unwrap();
    assert_eq!(plan.report.format, ImportFormat::Csv);
    assert_eq!(plan.spreadsheet.sheets.len(), 1);
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(sheet.name, "data");
    let cell = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(cell("A1"), Some(CellValue::Text("=SUM(1,2)".into())));
    assert_eq!(cell("B1"), Some(CellValue::Text("007".into())));
    assert_eq!(cell("C1"), Some(CellValue::Text("+1-555-0100".into())));
    assert_eq!(cell("D1"), Some(CellValue::Text("1234567890123456".into())));
    assert_eq!(cell("E1"), Some(CellValue::Bool(true)));
    assert_eq!(cell("F1"), Some(CellValue::Bool(false)));
    assert_eq!(
        cell("G1"),
        Some(CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2024, 1, 2).unwrap(),
            time: None
        }))
    );
    assert_eq!(cell("H1"), Some(CellValue::Text("2024-01-02 10:00".into())));
    assert_eq!(cell("I1"), Some(CellValue::Text(" 42 ".into())));
    assert_eq!(cell("J1"), Some(CellValue::Text("a,b".into())));
    assert_eq!(cell("K1"), Some(CellValue::Text("line\nbreak".into())));
    // 15 digits and a leading zero: stays text because of the leading zero.
    assert_eq!(cell("L1"), Some(CellValue::Text("012345678901234".into())));
    assert!(cell("M1").is_none());
    // Round trips through the .sheet format.
    let text = plan.to_text();
    let reparsed = rain_core::spreadsheet::Spreadsheet::parse(&text).unwrap();
    assert_eq!(reparsed, plan.spreadsheet);
}

#[test]
fn csv_handles_utf8_bom_utf16_semicolon_tabs_and_refuses_other_encodings() {
    let bom = b"\xEF\xBB\xBFa;b\r\n1;2\r\n";
    let plan = plan_import_bytes("semi.csv", bom).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(
        sheet.cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Text("a".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::new(2, 2)),
        Some(&CellValue::Number(2.0))
    );
    assert!(
        plan.report
            .notes
            .iter()
            .any(|n| n.contains("UTF-8 with byte order mark"))
    );
    assert!(plan.report.notes.iter().any(|n| n.contains("semicolon")));

    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "a\tb\n1\t2\n".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let plan = plan_import_bytes("tab.csv", &utf16).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(
        sheet.cells.get(&CellRef::new(1, 2)),
        Some(&CellValue::Text("b".into()))
    );
    assert!(plan.report.notes.iter().any(|n| n.contains("UTF-16LE")));
    assert!(plan.report.notes.iter().any(|n| n.contains("tab")));

    let latin1 = b"caf\xE9,1\n";
    let err = plan_import_bytes("latin.csv", latin1).unwrap_err();
    assert!(err.message.contains("UTF-8") || err.message.contains("UTF-16"));
}

#[test]
fn xlsx_minimal_values_styles_and_formats() {
    let bytes = minimal_xlsx("Data", SIMPLE_SHEET, None, None, &[], "", None);
    let plan = plan_import_bytes("book.xlsx", &bytes).unwrap();
    assert_eq!(plan.report.format, ImportFormat::Xlsx);
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(sheet.name, "Data");
    assert_eq!(
        sheet.cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Text("Hello".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::new(1, 2)),
        Some(&CellValue::Number(42.0))
    );
    assert!(plan.report.result_differences.is_empty());
}
fn pack(entries: &[(&str, &str)]) -> Vec<u8> {
    let owned: Vec<(String, Vec<u8>)> = entries
        .iter()
        .map(|(name, data)| ((*name).to_owned(), data.as_bytes().to_vec()))
        .collect();
    let refs: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    zip_files(&refs)
}

fn base_styles() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>"#
}

#[test]
fn xlsx_styles_dates_text_escapes_and_inventory() {
    let styles = r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<numFmts count="3"><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/><numFmt numFmtId="165" formatCode="0.00"/><numFmt numFmtId="166" formatCode="[h]:mm:ss"/></numFmts>
<fonts count="3"><font><sz val="11"/><name val="Calibri"/></font><font><b/><i/><u/><strike/><color rgb="FFFF0000"/></font><font><sz val="14"/><name val="Comic Sans MS"/></font></fonts>
<fills count="4"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF0000FF"/></patternFill></fill><fill><patternFill patternType="lightGrid"/></fill></fills>
<borders count="2"><border><left/><right/><top/><bottom/><diagonal/></border><border><left style="thin"><color rgb="FF000000"/></left><right/><top/><bottom/><diagonal/></border></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="6"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/><xf numFmtId="0" fontId="0" fillId="2" borderId="0" xfId="0" applyFill="1"><alignment horizontal="center"/></xf><xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="0" fontId="2" fillId="3" borderId="1" xfId="0"><alignment wrapText="1" vertical="top"/></xf><xf numFmtId="166" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>
</styleSheet>"#;
    let shared = r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="8" uniqueCount="8">
<si><t xml:space="preserve">  spaced  </t></si>
<si><t>tab&#9;here&#10;line</t></si>
<si><t>cr_x000D_here</t></si>
<si><t>=SUM(1,2)</t></si>
<si><t>'quoted</t></si>
<si><t>[[link]]</t></si>
<si><r><rPr><b/></rPr><t>Rich</t></r><r><t xml:space="preserve"> Text</t></r></si>
<si><t>plain</t></si>
</sst>"#;
    let sheet = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheetViews><sheetView showGridLines="1" workbookViewId="0"><pane xSplit="2" ySplit="1" topLeftCell="C2" state="frozen"/></sheetView></sheetViews>
<sheetFormatPr defaultRowHeight="15"/>
<cols><col min="2" max="2" width="20" customWidth="1"/><col min="4" max="4" hidden="1"/><col min="5" max="5" style="4" width="12" customWidth="1"/></cols>
<sheetData>
<row r="1"><c r="A1"><v>0.12345678901234568</v></c><c r="B1" s="2"><v>1</v></c><c r="C1" s="3"/><c r="D1" s="5"><v>7</v></c><c r="E1" s="4"><v>1.5</v></c></row>
<row r="2"><c r="A2" s="1"><v>45292</v></c><c r="B2" s="1"><v>45292.5</v></c><c r="C2" s="1"><v>60</v></c><c r="D2" s="7"><v>0.5</v></c><c r="E2" s="6"><v>1.5</v></c></row>
<row r="3"><c r="A3" t="s"><v>0</v></c><c r="E3"><f>SUBTOTAL(109,$B$8:$B$8)</f><v>0</v></c><c r="A4" t="s"><v>1</v></c><c r="A5" t="s"><v>2</v></c><c r="A6" t="s"><v>3</v></c><c r="A7" t="s"><v>4</v></c><c r="A8" t="s"><v>5</v></c><c r="A9" t="s"><v>6</v></c><c r="A10" t="inlineStr"><is><t>inline</t></is></c><c r="A11" t="b"><v>1</v></c><c r="A12" t="e"><v>#DIV/0!</v></c></row>
<row r="8" hidden="1"><c r="B8"><v>8</v></c></row>
</sheetData>
<mergeCells count="1"><mergeCell ref="F1:G2"/></mergeCells>
<sheetProtection sheet="1" objects="1"/>
<autoFilter ref="A1:E2"><customFilters and="1"><customFilter operator="equal" val="x"/></customFilters></autoFilter>
<conditionalFormatting sqref="A1:A2"><cfRule type="cellIs" dxfId="0" priority="1" operator="equal"><formula>1</formula></cfRule></conditionalFormatting>
<sortState ref="A1:A2"><sortCondition ref="A1:A2" sortBy="ascending"/></sortState>
<dataValidations count="1"><dataValidation type="list" sqref="A1"><formula1>"a,b"</formula1></dataValidation></dataValidations>
<hyperlinks><hyperlink ref="A1" r:id="rId1"/></hyperlinks>
<pageSetup orientation="landscape"/>
<drawing r:id="rId2"/>
<rainBogus rainBogusAttr="1"/>
</worksheet>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.test" TargetMode="External"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#;
    let bytes = minimal_xlsx(
        "Data",
        sheet,
        Some(styles),
        Some(shared),
        &[("xl/drawings/drawing1.xml", b"<x/>")],
        "",
        Some(rels),
    );
    let plan = plan_import_bytes("book.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let cell = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(cell("A1"), Some(CellValue::Number(0.12345678901234568)));
    assert_eq!(
        cell("A2"),
        Some(CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            time: None
        }))
    );
    assert_eq!(
        cell("B2"),
        Some(CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            time: Some(NaiveTime::from_hms_opt(12, 0, 0).unwrap())
        }))
    );
    assert_eq!(cell("C2"), Some(CellValue::Number(60.0)));
    assert_eq!(cell("D2"), Some(CellValue::Number(0.5)));
    assert_eq!(cell("E2"), Some(CellValue::Number(1.5)));
    assert_eq!(cell("A3"), Some(CellValue::Text("  spaced  ".into())));
    assert_eq!(cell("A4"), Some(CellValue::Text("tab\there\nline".into())));
    assert_eq!(cell("A5"), Some(CellValue::Text("cr\rhere".into())));
    assert_eq!(cell("A6"), Some(CellValue::Text("=SUM(1,2)".into())));
    assert_eq!(cell("A7"), Some(CellValue::Text("'quoted".into())));
    assert_eq!(cell("A8"), Some(CellValue::Text("[[link]]".into())));
    assert_eq!(cell("A9"), Some(CellValue::Text("Rich Text".into())));
    assert_eq!(cell("A10"), Some(CellValue::Text("inline".into())));
    assert_eq!(cell("A11"), Some(CellValue::Bool(true)));
    assert_eq!(cell("A12"), Some(CellValue::Formula("=#DIV/0!".into())));
    assert_eq!(sheet.column_widths.get(&2), Some(&180));
    assert_eq!(sheet.column_widths.get(&5), Some(&108));
    assert_eq!(sheet.frozen.rows, 1);
    assert_eq!(sheet.frozen.columns, 2);
    let fmt_b1 = sheet.cell_format(CellRef::parse_a1("B1").unwrap());
    assert!(fmt_b1.bold && fmt_b1.italic && fmt_b1.underline && fmt_b1.strike);
    assert_eq!(fmt_b1.text, Some(rain_core::NamedColor::Rose));
    let fmt_c1 = sheet.cell_format(CellRef::parse_a1("C1").unwrap());
    assert_eq!(fmt_c1.fill, Some(rain_core::NamedColor::Blue));
    assert_eq!(fmt_c1.align, rain_core::Alignment::Center);
    let fmt_e1 = sheet.cell_format(CellRef::parse_a1("E1").unwrap());
    assert_eq!(fmt_e1.number_format.as_deref(), Some("0.00"));
    let _ = sheet.cell_format(CellRef::parse_a1("D1").unwrap());
    let changed: Vec<NoticeKind> = plan.report.changed.iter().map(|n| n.kind).collect();
    let dropped: Vec<NoticeKind> = plan.report.dropped.iter().map(|n| n.kind).collect();
    let unknown: Vec<NoticeKind> = plan.report.unknown.iter().map(|n| n.kind).collect();
    assert!(changed.contains(&NoticeKind::MergedCells));
    assert!(changed.contains(&NoticeKind::HiddenRows));
    assert!(changed.contains(&NoticeKind::HiddenColumns));
    assert!(changed.contains(&NoticeKind::RichText));
    assert!(changed.contains(&NoticeKind::TimeOrDuration));
    assert!(changed.contains(&NoticeKind::Color));
    assert!(dropped.contains(&NoticeKind::Protection));
    assert!(dropped.contains(&NoticeKind::Filter));
    assert!(dropped.contains(&NoticeKind::ConditionalFormatting));
    assert!(dropped.contains(&NoticeKind::DataValidation));
    assert!(dropped.contains(&NoticeKind::Hyperlink));
    assert!(dropped.contains(&NoticeKind::Image));
    assert!(dropped.contains(&NoticeKind::Style));
    assert!(unknown.contains(&NoticeKind::UnknownElement));
    assert!(unknown.contains(&NoticeKind::UnknownAttribute));
    assert!(
        plan.report
            .unknown
            .iter()
            .all(|u| !u.detail.contains("customFilters") && !u.detail.contains("sortCondition")),
        "{:?}",
        plan.report.unknown
    );
    assert!(
        plan.report
            .result_differences
            .iter()
            .any(|d| d.reason.as_deref() == Some("hidden rows are visible now")),
        "{:?}",
        plan.report.result_differences
    );
    let reparsed = rain_core::spreadsheet::Spreadsheet::parse(&plan.to_text()).unwrap();
    assert_eq!(reparsed, plan.spreadsheet);
}

#[test]
fn xlsx_shared_formulas_prefixes_names_ranges_and_kept_values() {
    let sheet = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<sheetData>
<row r="1"><c r="A1"><v>2</v></c><c r="B1"><f t="shared" ref="B1:B2" si="0">A1*2</f><v>4</v></c><c r="C1"><f>SUM(Rates)</f><v>5</v></c></row>
<row r="2"><c r="A2"><v>3</v></c><c r="B2"><f t="shared" si="0"/><v>6</v></c><c r="C2"><f>_xlfn.SOMETHINGNEW(1)</f><v>3</v></c><c r="D2"><f>LocalRate</f><v>2</v></c></row>
<row r="3"><c r="C3"><f>FOOBAR(A1)</f><v>7</v></c><c r="D3"><f>C3+1</f><v>8</v></c><c r="H1"><f>Sheet1!LocalRate</f><v>2</v></c><c r="C5"><f>1+1</f><v>999</v></c><c r="C6"><f>TODAY()</f><v>45292</v></c></row>
<row r="4"><c r="C7"><f t="array" ref="C7:C8">A1+A2</f><v>5</v></c><c r="C8"><v>99</v></c></row>
<row r="2"><c r="E2" t="inlineStr"><is><t>Item</t></is></c><c r="F2" t="inlineStr"><is><t>Amount</t></is></c><c r="G2"><f>Sales[@Amount]</f><v>10</v></c></row>
<row r="3"><c r="E3" t="inlineStr"><is><t>a</t></is></c><c r="F3"><v>10</v></c></row>
<row r="4"><c r="E4" t="inlineStr"><is><t>b</t></is></c><c r="F4"><v>20</v></c></row>
<row r="6"><c r="D6"><f>SUM(Sales[Amount])</f><v>30</v></c></row>
</sheetData>
</worksheet>"#;
    let workbook_extra = r#"<definedNames><definedName name="Rates">Sheet1!$A$1:$A$2</definedName><definedName name="LocalRate" localSheetId="0">$A$1</definedName><definedName name="_xlnm.Print_Area" localSheetId="0">Sheet1!$A$1</definedName></definedNames>"#;
    let table = r#"<?xml version="1.0" encoding="UTF-8"?><table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Sales" displayName="Sales" ref="E2:F4" headerRowCount="1"><autoFilter ref="E2:F4"/><tableColumns count="2"><tableColumn id="1" name="Item"/><tableColumn id="2" name="Amount"/></tableColumns><tableStyleInfo name="TableStyleMedium2"/></table>"#;
    let sheet_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/table" Target="../tables/table1.xml"/></Relationships>"#;
    let bytes = minimal_xlsx(
        "Sheet1",
        sheet,
        Some(base_styles()),
        Some(
            r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"/>"#,
        ),
        &[("xl/tables/table1.xml", table.as_bytes())],
        workbook_extra,
        Some(sheet_rels),
    );
    let plan = plan_import_bytes("book.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let contents = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(contents("B1"), Some(CellValue::Formula("=A1*2".into())));
    assert_eq!(contents("B2"), Some(CellValue::Formula("=A2*2".into())));
    assert_eq!(
        contents("C1"),
        Some(CellValue::Formula("=SUM(Sheet1!$A$1:$A$2)".into()))
    );
    assert_eq!(contents("C2"), Some(CellValue::Number(3.0)));
    assert_eq!(
        sheet
            .kept_values
            .get(&CellRef::parse_a1("C2").unwrap())
            .map(String::as_str),
        Some("=SOMETHINGNEW(1)")
    );
    assert_eq!(
        contents("D2"),
        Some(CellValue::Formula("=Sheet1!$A$1".into()))
    );
    assert_eq!(contents("C3"), Some(CellValue::Number(7.0)));
    assert_eq!(contents("D3"), Some(CellValue::Formula("=C3+1".into())));
    assert_eq!(
        contents("H1"),
        Some(CellValue::Formula("=Sheet1!$A$1".into()))
    );
    assert!(
        plan.report
            .kept_values
            .iter()
            .all(|k| k.cell != CellRef::parse_a1("D3").unwrap())
    );
    assert_eq!(
        sheet
            .kept_values
            .get(&CellRef::parse_a1("C3").unwrap())
            .map(String::as_str),
        Some("=FOOBAR(A1)")
    );
    assert!(
        plan.report
            .kept_values
            .iter()
            .any(|k| k.cell == CellRef::parse_a1("C3").unwrap())
    );
    let diff = plan
        .report
        .result_differences
        .iter()
        .find(|d| d.cell == CellRef::parse_a1("C5").unwrap())
        .expect("C5 difference");
    assert_eq!(diff.saved, "999");
    assert_eq!(diff.calculated, "2");
    assert!(
        !plan
            .report
            .result_differences
            .iter()
            .any(|d| d.cell == CellRef::parse_a1("C6").unwrap())
    );
    assert_eq!(contents("C7"), Some(CellValue::Number(5.0)));
    assert_eq!(
        sheet
            .kept_values
            .get(&CellRef::parse_a1("C7").unwrap())
            .map(String::as_str),
        Some("=A1+A2")
    );
    assert_eq!(contents("C8"), Some(CellValue::Number(99.0)));
    assert!(
        plan.report
            .changed
            .iter()
            .any(|n| n.kind == NoticeKind::ArrayFormula)
    );
    assert_eq!(contents("G2"), Some(CellValue::Formula("=$F$2".into())));
    assert_eq!(
        contents("D6"),
        Some(CellValue::Formula("=SUM($F$3:$F$4)".into()))
    );
    assert!(
        plan.report
            .changed
            .iter()
            .any(|n| n.kind == NoticeKind::NamedRange)
    );
    assert!(
        plan.report
            .changed
            .iter()
            .any(|n| n.kind == NoticeKind::TableReference)
    );
    assert!(
        plan.report
            .dropped
            .iter()
            .any(|n| n.kind == NoticeKind::TableStyle)
    );
    assert!(
        plan.report
            .dropped
            .iter()
            .any(|n| n.kind == NoticeKind::Filter)
    );
    assert!(
        plan.report
            .dropped
            .iter()
            .any(|n| n.kind == NoticeKind::PrintSettings)
    );
    assert!(
        plan.report
            .result_differences
            .iter()
            .all(|d| d.cell != CellRef::parse_a1("C1").unwrap())
    );
    assert!(
        plan.report
            .result_differences
            .iter()
            .all(|d| d.cell != CellRef::parse_a1("D6").unwrap())
    );
}

#[test]
fn xlsx_1904_sheet_renames_missing_r_attributes_and_dropped_parts() {
    let styles = r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="1"><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/></numFmts><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs></styleSheet>"#;
    let workbook = r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><workbookPr date1904="1"/><sheets><sheet name=" Good " sheetId="1" r:id="rId1"/><sheet name="Good" sheetId="2" r:id="rId2"/><sheet name="Hidden" sheetId="3" state="hidden" r:id="rId3"/><sheet name="Chart1" sheetId="4" r:id="rId4"/></sheets></workbook>"#;
    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/xl/worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/xl/worksheets/sheet3.xml"/><Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet" Target="chartsheets/sheet1.xml"/><Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#;
    let sheet1 = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row><c s="1"><v>43830</v></c><c s="1"><f>A1+1</f><v>43831</v></c></row></sheetData></worksheet>"#;
    // Missing r attributes: the implicit cells are A1, B1 on row 1 and A2 on row 2.
    let sheet2 = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row><c t="inlineStr"><is><t>a</t></is></c><c><v>2</v></c></row><row><c><v>3</v></c></row></sheetData></worksheet>"#;
    let sheet3 = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row><c r="A1" s="1"><f>' Good '!A1</f><v>43830</v></c><c r="A2" s="1"><f>' Good '!A1</f><v>43830</v></c></row></sheetData></worksheet>"#;
    let bytes = pack(&[
        ("[Content_Types].xml", "<Types/>"),
        (
            "_rels/.rels",
            r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="/xl/workbook.xml"/></Relationships>"#,
        ),
        ("xl/workbook.xml", workbook),
        ("xl/_rels/workbook.xml.rels", wb_rels),
        ("xl/styles.xml", styles),
        (
            "xl/sharedStrings.xml",
            r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"/>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet1),
        ("xl/worksheets/sheet2.xml", sheet2),
        ("xl/worksheets/sheet3.xml", sheet3),
        ("xl/chartsheets/sheet1.xml", "<chartsheet/>"),
        ("xl/charts/chart1.xml", "<chart/>"),
        ("xl/media/image1.png", "png"),
        ("xl/vbaProject.bin", "vba"),
        ("xl/pivotTables/pivotTable1.xml", "<pivotTableDefinition/>"),
        ("xl/comments1.xml", "<comments/>"),
        ("xl/externalLinks/externalLink1.xml", "<externalLink/>"),
        ("xl/printerSettings/printerSettings1.bin", "printer"),
        ("xl/rain-unknown.bin", "unknown"),
    ]);
    let plan = plan_import_bytes("book.xlsx", &bytes).unwrap();
    assert_eq!(
        plan.spreadsheet.sheet_names(),
        vec!["Good", "Good (2)", "Hidden"]
    );
    assert!(
        plan.report
            .sheet_renames
            .iter()
            .any(|r| r.from == " Good " && r.to == "Good")
    );
    assert!(
        plan.report
            .sheet_renames
            .iter()
            .any(|r| r.from == "Good" && r.to == "Good (2)")
    );
    let sheet1 = &plan.spreadsheet.sheets[0];
    assert_eq!(
        sheet1.cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            time: None
        }))
    );
    assert_eq!(
        sheet1.cells.get(&CellRef::new(1, 2)),
        Some(&CellValue::Formula("=A1+1".into()))
    );
    let sheet2 = &plan.spreadsheet.sheets[1];
    assert_eq!(
        sheet2.cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Text("a".into()))
    );
    assert_eq!(
        sheet2.cells.get(&CellRef::new(1, 2)),
        Some(&CellValue::Number(2.0))
    );
    assert_eq!(
        sheet2.cells.get(&CellRef::new(2, 1)),
        Some(&CellValue::Number(3.0))
    );
    let sheet3 = &plan.spreadsheet.sheets[2];
    assert_eq!(
        sheet3.cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Formula("=Good!A1".into()))
    );
    assert_eq!(
        sheet3.cells.get(&CellRef::new(2, 1)),
        Some(&CellValue::Formula("=Good!A1".into()))
    );
    // The 1904 date results match once the serial offset is accounted for.
    assert!(
        plan.report.result_differences.is_empty(),
        "{:?}",
        plan.report.result_differences
    );
    assert!(
        plan.report
            .changed
            .iter()
            .any(|n| n.kind == NoticeKind::HiddenSheet)
    );
    let dropped: Vec<NoticeKind> = plan.report.dropped.iter().map(|n| n.kind).collect();
    assert!(dropped.contains(&NoticeKind::Chart));
    assert!(dropped.contains(&NoticeKind::Image));
    assert!(dropped.contains(&NoticeKind::Macro));
    assert!(dropped.contains(&NoticeKind::PivotTable));
    assert!(dropped.contains(&NoticeKind::Comment));
    assert!(dropped.contains(&NoticeKind::ExternalLink));
    assert!(
        plan.report
            .unknown
            .iter()
            .any(|n| n.kind == NoticeKind::UnknownPart)
    );
    assert!(plan.report.notes.iter().any(|n| n.contains("1904")));
    let reparsed = rain_core::spreadsheet::Spreadsheet::parse(&plan.to_text()).unwrap();
    assert_eq!(reparsed, plan.spreadsheet);
}

#[test]
fn xlsx_strict_namespaces_and_refusals() {
    let sheet = r#"<?xml version="1.0" encoding="UTF-8"?><x:worksheet xmlns:x="http://purl.oclc.org/ooxml/spreadsheetml/main" xmlns:rel="http://purl.oclc.org/ooxml/officeDocument/relationships"><x:sheetData><x:row><x:c t="inlineStr"><x:is><x:t>ok</x:t></x:is></x:c></x:row></x:sheetData></x:worksheet>"#;
    let bytes = pack(&[
        ("[Content_Types].xml", "<Types/>"),
        (
            "_rels/.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<workbook xmlns="http://purl.oclc.org/ooxml/spreadsheetml/main" xmlns:rel="http://purl.oclc.org/ooxml/officeDocument/relationships"><sheets><sheet name="S" sheetId="1" rel:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/styles.xml", base_styles()),
        ("xl/sharedStrings.xml", r#"<sst/>"#),
        ("xl/worksheets/sheet1.xml", sheet),
    ]);
    let plan = plan_import_bytes("strict.xlsx", &bytes).unwrap();
    assert_eq!(
        plan.spreadsheet.sheets[0].cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Text("ok".into()))
    );

    assert!(
        plan_import_bytes("old.xls", b"anything")
            .unwrap_err()
            .message
            .contains(".xls")
    );
    assert!(
        plan_import_bytes("book.xlsx", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1")
            .unwrap_err()
            .message
            .contains("password-protected")
    );
    assert!(plan_import_bytes("book.xlsx", b"not a zip").is_err());

    let doctype = r#"<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY x "boom">]><worksheet><sheetData/></worksheet>"#;
    let bytes = minimal_xlsx("S", doctype, None, None, &[], "", None);
    assert!(
        plan_import_bytes("doctype.xlsx", &bytes)
            .unwrap_err()
            .message
            .contains("DOCTYPE")
    );
    let bad_string = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" t="s"><v>99</v></c></row></sheetData></worksheet>"#;
    let bytes = minimal_xlsx("S", bad_string, None, None, &[], "", None);
    assert!(plan_import_bytes("badstring.xlsx", &bytes).is_err());
    let bad_number = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1"><v>NaN</v></c></row></sheetData></worksheet>"#;
    let bytes = minimal_xlsx("S", bad_number, None, None, &[], "", None);
    assert!(plan_import_bytes("badnumber.xlsx", &bytes).is_err());
}

#[test]
fn xlsx_limits_and_damaged_files_are_bounded() {
    use std::io::Write as _;

    // Entry count limit.
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for index in 0..4097 {
        writer.start_file(format!("f{index}.txt"), options).unwrap();
    }
    let many = writer.finish().unwrap().into_inner();
    let err = plan_import_bytes("many.xlsx", &many).unwrap_err();
    assert!(err.message.contains("entries"), "{}", err.message);

    // Unpacked size limit, counted while decompressing an unknown part.
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let base = minimal_xlsx("S", SIMPLE_SHEET, None, None, &[], "", None);
    let mut archive = zip::ZipArchive::new(Cursor::new(base)).unwrap();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).unwrap();
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut data).unwrap();
        writer
            .start_file(file.name().unwrap().into_owned(), options)
            .unwrap();
        writer.write_all(&data).unwrap();
    }
    writer.start_file("xl/rain-bomb.bin", options).unwrap();
    let zeros = vec![0u8; 64 * 1024];
    let mut written = 0usize;
    while written <= rain_core::spreadsheet::import::MAX_UNPACKED_BYTES {
        writer.write_all(&zeros).unwrap();
        written += zeros.len();
    }
    let bomb = writer.finish().unwrap().into_inner();
    let err = plan_import_bytes("bomb.xlsx", &bomb).unwrap_err();
    assert!(err.message.contains("unpacked size"), "{}", err.message);

    // File size limit before reading.
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("huge.xlsx");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(rain_core::spreadsheet::import::MAX_IMPORT_FILE_BYTES as u64 + 1)
        .unwrap();
    let err = plan_import_file(&path).unwrap_err();
    assert!(err.message.contains("limit"), "{}", err.message);

    // Deep XML nesting.
    let mut deep = String::from(r#"<?xml version="1.0"?><worksheet><sheetData>"#);
    for _ in 0..200 {
        deep.push_str("<x>");
    }
    for _ in 0..200 {
        deep.push_str("</x>");
    }
    deep.push_str("</sheetData></worksheet>");
    let bytes = minimal_xlsx("S", &deep, None, None, &[], "", None);
    let err = plan_import_bytes("deep.xlsx", &bytes).unwrap_err();
    assert!(err.message.contains("nesting"), "{}", err.message);

    // A huge dimension does not allocate a huge grid.
    let huge_dimension = r#"<?xml version="1.0"?><worksheet><dimension ref="A1:XFD1048576"/><sheetData><row r="1"><c r="A1" s="1"><v>1</v></c></row></sheetData></worksheet>"#;
    let bytes = minimal_xlsx("S", huge_dimension, None, None, &[], "", None);
    let plan = plan_import_bytes("huge-dimension.xlsx", &bytes).unwrap();
    assert_eq!(plan.spreadsheet.sheets[0].cells.len(), 1);

    // A shared string longer than a cell may hold is refused.
    let long = "a".repeat(32_768);
    let shared = format!(
        r#"<?xml version="1.0"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>{long}</t></si></sst>"#
    );
    let sheet = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>"#;
    let bytes = minimal_xlsx("S", sheet, None, Some(&shared), &[], "", None);
    let err = plan_import_bytes("long.xlsx", &bytes).unwrap_err();
    assert!(err.message.contains("characters"), "{}", err.message);

    // A source file is opened read-only and left byte for byte unchanged.
    let valid = minimal_xlsx("S", SIMPLE_SHEET, None, None, &[], "", None);
    let source = tmp.path().join("source.xlsx");
    std::fs::write(&source, &valid).unwrap();
    let plan = plan_import_file(&source).unwrap();
    assert_eq!(plan.spreadsheet.sheets[0].name, "S");
    assert_eq!(std::fs::read(&source).unwrap(), valid);
}

#[test]
fn damaged_xlsx_and_csv_files_never_panic() {
    let valid = minimal_xlsx(
        "S",
        r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1"><f>1+1</f><v>2</v></c><c r="B1" t="inlineStr"><is><t>hi</t></is></c></row></sheetData></worksheet>"#,
        None,
        None,
        &[],
        "",
        None,
    );
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    let started = std::time::Instant::now();
    for iteration in 0..250 {
        let mut damaged = valid.clone();
        match iteration % 5 {
            0 => {
                let cut = next() % damaged.len();
                damaged.truncate(cut);
            }
            1 => {
                let index = next() % damaged.len();
                damaged[index] ^= (next() % 255 + 1) as u8;
            }
            2 => {
                let index = next() % damaged.len();
                damaged.insert(index, (next() % 256) as u8);
            }
            3 => {
                let index = next() % damaged.len();
                damaged.remove(index);
            }
            _ => {
                let index = next() % damaged.len();
                let len = (next() % 16).min(damaged.len() - index);
                for byte in &mut damaged[index..index + len] {
                    *byte = (next() % 256) as u8;
                }
            }
        }
        let result = std::panic::catch_unwind(|| plan_import_bytes("damaged.xlsx", &damaged));
        assert!(
            result.is_ok(),
            "panic on damaged xlsx iteration {iteration}"
        );
        let _ = result.unwrap();
    }
    let csv = b"a,b,c\n1,\"two\nthree\",=SUM(1,2)\n";
    for iteration in 0..150 {
        let mut damaged = csv.to_vec();
        let index = next() % damaged.len();
        match iteration % 3 {
            0 => damaged[index] ^= (next() % 255 + 1) as u8,
            1 => damaged.truncate(index),
            _ => damaged.insert(index, (next() % 256) as u8),
        }
        let result = std::panic::catch_unwind(|| plan_import_bytes("damaged.csv", &damaged));
        assert!(result.is_ok(), "panic on damaged csv iteration {iteration}");
        let _ = result.unwrap();
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn xlsx_shared_absolute_refs_tolerance_kept_types_and_vault_save() {
    let sheet = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="shared" ref="B1:C2" si="0">$A$1+A1</f><v>2</v></c><c r="C1"><f t="shared" si="0"/><v>2</v></c><c r="E1"><f>0.1+0.2</f><v>0.3000000000000001</v></c><c r="F1" t="str"><f>"a"</f><v>a</v></c><c r="G1" t="b"><f>1=1</f><v>1</v></c><c r="H1" t="str"><f>"a"</f><v>a</v></c><c r="I1" t="b"><f>1=1</f><v>1</v></c><c r="J1" t="e"><f>1/0</f><v>#DIV/0!</v></c><c r="K1"><f>FORECAST.ETS(1,2,3)</f><v>77</v></c></row>
<row r="2"><c r="A2"><v>3</v></c><c r="B2"><f t="shared" si="0"/><v>4</v></c><c r="C2"><f t="shared" si="0"/><v>4</v></c></row>
</sheetData></worksheet>"#;
    let bytes = minimal_xlsx(
        "Sheet1",
        sheet,
        Some(base_styles()),
        Some(r#"<sst/>"#),
        &[],
        "",
        None,
    );
    let plan = plan_import_bytes("book.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let contents = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(contents("B1"), Some(CellValue::Formula("=$A$1+A1".into())));
    assert_eq!(contents("C1"), Some(CellValue::Formula("=$A$1+B1".into())));
    assert_eq!(contents("B2"), Some(CellValue::Formula("=$A$1+A2".into())));
    assert_eq!(contents("C2"), Some(CellValue::Formula("=$A$1+B2".into())));
    // Small double noise is inside tolerance.
    assert!(
        plan.report
            .result_differences
            .iter()
            .all(|d| d.cell != CellRef::parse_a1("E1").unwrap())
    );
    // Matching string, boolean and error cached results are not differences.
    for cell in ["F1", "G1", "H1", "I1", "J1"] {
        assert!(
            plan.report
                .result_differences
                .iter()
                .all(|d| d.cell != CellRef::parse_a1(cell).unwrap()),
            "{cell}: {:?}",
            plan.report.result_differences
        );
    }
    // A known but unimplemented function becomes a Kept Value with its saved result.
    assert_eq!(contents("K1"), Some(CellValue::Number(77.0)));
    assert!(
        sheet
            .kept_values
            .contains_key(&CellRef::parse_a1("K1").unwrap())
    );
    assert!(
        plan.report
            .kept_values
            .iter()
            .any(|k| k.cell == CellRef::parse_a1("K1").unwrap())
    );

    // Saving through a Vault writes the file once and refuses to overwrite.
    let tmp = tempfile::TempDir::new().unwrap();
    let mut vault = rain_core::Vault::open(tmp.path()).unwrap();
    let path = rain_core::SpreadsheetPath::new("Book.sheet").unwrap();
    let created = vault.import_spreadsheet(&path, &plan.to_text()).unwrap();
    assert_eq!(created.path, path);
    assert!(matches!(
        vault.import_spreadsheet(&path, &plan.to_text()),
        Err(rain_core::VaultError::SpreadsheetAlreadyExists(_))
    ));
    let overview = vault.read_spreadsheet_overview(&path).unwrap();
    assert_eq!(overview.sheets[0].name, "Sheet1");
}

#[test]
fn csv_bank_amounts_dates_ambiguity_ids_and_unclosed_quote() {
    use rain_core::spreadsheet::import::{ImportOptions, plan_import_bytes_with_options};
    let csv = "Name,Amount,Date,ID,Code\nA,\"$5.00\",12/24/2026,123456,00123\nB,\"(45.00)\",01/02/2027,654321,00456\n";
    let plan = plan_import_bytes("bank.csv", csv.as_bytes()).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let cell = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(cell("B2"), Some(CellValue::Number(5.0)));
    assert_eq!(cell("B3"), Some(CellValue::Number(-45.0)));
    assert_eq!(
        cell("C2"),
        Some(CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(),
            time: None
        }))
    );
    assert_eq!(
        cell("C3"),
        Some(CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2027, 1, 2).unwrap(),
            time: None
        }))
    );
    assert_eq!(cell("D2"), Some(CellValue::Text("123456".into())));
    assert_eq!(cell("E2"), Some(CellValue::Text("00123".into())));
    let fmt = sheet.cell_format(CellRef::parse_a1("B2").unwrap());
    assert_eq!(fmt.number_format.as_deref(), Some("$#,##0.00;($#,##0.00)"));
    let date_fmt = sheet.cell_format(CellRef::parse_a1("C2").unwrap());
    assert_eq!(date_fmt.number_format.as_deref(), Some("yyyy-mm-dd"));
    let notes = plan.report.notes.join("\n");
    assert!(
        notes.contains("column B (\"Amount\") to amounts"),
        "{notes}"
    );
    assert!(notes.contains("month-first"), "{notes}");
    assert!(
        notes.contains("kept as text because its header looks like an identifier column"),
        "{notes}"
    );

    let text_plan = plan_import_bytes_with_options(
        "bank.csv",
        csv.as_bytes(),
        &ImportOptions { csv_all_text: true },
    )
    .unwrap();
    let text_sheet = &text_plan.spreadsheet.sheets[0];
    assert_eq!(
        text_sheet.cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Text("$5.00".into()))
    );
    assert_eq!(
        text_sheet.cells.get(&CellRef::parse_a1("C2").unwrap()),
        Some(&CellValue::Text("12/24/2026".into()))
    );

    let bank = "Item;Amount;Date\nA;-12,50;24.12.2026\nB;-1.234,56;01.01.2027\n";
    let plan = plan_import_bytes("bank2.csv", bank.as_bytes()).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Number(-12.5))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B3").unwrap()),
        Some(&CellValue::Number(-1234.56))
    );
    assert_eq!(
        sheet
            .cell_format(CellRef::parse_a1("B2").unwrap())
            .number_format
            .as_deref(),
        Some("#,##0.00")
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C3").unwrap()),
        Some(&CellValue::Date(SpreadsheetDate {
            date: NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
            time: None
        }))
    );
    assert!(plan.report.notes.join("\n").contains("day-first"));

    let ambiguous = "Name,Date,Amount\nA,01/02/2026,\"1,234\"\nB,02/03/2026,\"2,345\"\n";
    let plan = plan_import_bytes("amb.csv", ambiguous.as_bytes()).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Text("01/02/2026".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C2").unwrap()),
        Some(&CellValue::Text("1,234".into()))
    );
    let notes = plan.report.notes.join("\n");
    assert!(notes.contains("date order is ambiguous"), "{notes}");
    assert!(notes.contains("amount format is ambiguous"), "{notes}");

    let unclosed = "a,b\n1,\"oops\n2,3\n";
    let err = plan_import_bytes("bad.csv", unclosed.as_bytes()).unwrap_err();
    assert!(err.message.contains("line 2"), "{}", err.message);
    assert!(err.message.contains("unclosed quote"), "{}", err.message);
}

#[test]
fn xlsx_whole_ranges_errors_let_lambda_and_implicit_intersection() {
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1"><v>10</v></c><c r="B1"><f>SUM(A:A)</f><v>60</v></c><c r="C1"><f>COUNTIF($A:$A,20)</f><v>1</v></c><c r="D1"><f>SUM(3:3)</f><v>36</v></c><c r="E1"><f>LET(x,5,SUM(x,1))</f><v>6</v></c><c r="F1" t="e"><f>#DIV/0!</f><v>#DIV/0!</v></c><c r="G1"><f>LAMBDA(x,x*2)(3)</f><v>6</v></c><c r="K1"><f>OFFSET(INDIRECT("A"&amp;1),1,0)</f><v>20</v></c></row>
<row r="2"><c r="A2"><v>20</v></c><c r="B2"><f>A1:A3</f><v>20</v></c><c r="H2" t="e"><v>#N/A</v></c><c r="I2" t="b"><f>ISERROR(H2)</f><v>1</v></c><c r="J2" t="b"><f>NOT({0,1})</f><v>1</v></c></row>
<row r="3"><c r="A3"><v>30</v></c><c r="C3"><v>1</v></c><c r="D3"><v>2</v></c><c r="E3"><v>3</v></c></row>
<row r="4"><c r="B4" t="e"><f>A1:A3</f><v>#VALUE!</v></c><c r="H4" t="str"><f>NA()</f><v>#N/A</v></c></row>
</sheetData></worksheet>"#;
    let bytes = minimal_xlsx(
        "S",
        sheet,
        Some(base_styles()),
        Some("<sst/>"),
        &[],
        "",
        None,
    );
    let plan = plan_import_bytes("ranges.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let contents = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(contents("B1"), Some(CellValue::Formula("=SUM(A:A)".into())));
    assert_eq!(
        contents("C1"),
        Some(CellValue::Formula("=COUNTIF($A:$A,20)".into()))
    );
    assert_eq!(contents("D1"), Some(CellValue::Formula("=SUM(3:3)".into())));
    assert!(matches!(contents("E1"), Some(CellValue::Formula(text)) if text.starts_with("=LET(")));
    assert_eq!(contents("F1"), Some(CellValue::Formula("=#DIV/0!".into())));
    assert!(matches!(contents("G1"), Some(CellValue::Formula(text)) if text.contains("LAMBDA")));
    assert_eq!(contents("H2"), Some(CellValue::Formula("=#N/A".into())));
    assert_eq!(
        contents("I2"),
        Some(CellValue::Formula("=ISERROR(H2)".into()))
    );
    assert!(matches!(contents("J2"), Some(CellValue::Formula(_))));
    assert!(
        matches!(contents("B2"), Some(CellValue::Formula(text)) if text.contains("SINGLE") || text.contains("A1:A3"))
    );
    assert!(matches!(contents("B4"), Some(CellValue::Formula(_))));
    assert!(matches!(contents("K1"), Some(CellValue::Formula(_))));
    assert!(
        sheet.kept_values.is_empty(),
        "{:?}",
        plan.report.kept_values
    );
    assert!(
        plan.report.result_differences.is_empty(),
        "{:?}",
        plan.report.result_differences
    );
    assert!(
        plan.report
            .result_differences
            .iter()
            .all(|d| d.cell != CellRef::parse_a1("H4").unwrap())
    );
    let reparsed = rain_core::spreadsheet::Spreadsheet::parse(&plan.to_text()).unwrap();
    assert_eq!(reparsed, plan.spreadsheet);
}

#[test]
fn xlsx_dynamic_arrays_and_cse_arrays() {
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1"><v>1</v></c><c r="D1" cm="1"><f t="array" ref="D1:D3">A1:A3*2</f><v>2</v></c><c r="E1"><f t="array" ref="E1:E3">A1:A3+1</f><v>2</v></c></row>
<row r="2"><c r="A2"><v>2</v></c><c r="D2"><v>4</v></c><c r="E2"><v>3</v></c></row>
<row r="3"><c r="A3"><v>3</v></c><c r="D3"><v>6</v></c><c r="E3"><v>4</v></c><c r="F1"><f t="array" ref="F1:F2">A1:A3*3</f><v>3</v></c></row>
<row r="4"><c r="F2"><v>6</v></c></row>
</sheetData></worksheet>"#;
    let bytes = minimal_xlsx(
        "S",
        sheet,
        Some(base_styles()),
        Some("<sst/>"),
        &[],
        "",
        None,
    );
    let plan = plan_import_bytes("arrays.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let contents = |a: &str| sheet.cells.get(&CellRef::parse_a1(a).unwrap()).cloned();
    assert_eq!(contents("D1"), Some(CellValue::Formula("=A1:A3*2".into())));
    assert!(contents("D2").is_none());
    assert!(contents("E1").is_some());
    assert!(
        !sheet
            .kept_values
            .contains_key(&CellRef::parse_a1("E1").unwrap())
    );
    let kept = plan
        .report
        .kept_values
        .iter()
        .find(|k| k.cell == CellRef::parse_a1("F1").unwrap())
        .expect("F1 kept");
    assert!(
        kept.reason.contains("array formula differs")
            || kept.reason.contains("array formula result differs"),
        "{}",
        kept.reason
    );
    assert_eq!(contents("F1"), Some(CellValue::Number(3.0)));
    assert_eq!(contents("F2"), Some(CellValue::Number(6.0)));
    assert!(
        plan.report.result_differences.is_empty(),
        "{:?}",
        plan.report.result_differences
    );
}

#[test]
fn xlsx_tables_combined_sections_totals_and_escaped_names() {
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Amount</t></is></c><c r="C1" t="inlineStr"><is><t>Double</t></is></c>
<c r="E1"><f>SUM(Table1[[#Headers],[#Data],[Amount]])</f><v>60</v></c>
<c r="E2"><f>SUM(Table1[[#Data],[#Totals],[Amount]])</f><v>120</v></c>
<c r="E3"><f>COUNTA(Table1[[#Headers],[#Data],[Item]:[Amount]])</f><v>8</v></c>
<c r="E4"><f>SUM(Table1[[#Totals],[Amount]])</f><v>60</v></c>
<c r="E5"><f>SUM(Table1[#All])</f><v>360</v></c>
<c r="E6"><f>SUM(Table1[#Data])</f><v>180</v></c>
<c r="E7"><f>SUM(Table1[#Headers])</f><v>0</v></c>
<c r="E8"><f>SUM(Table1[[#Data],[#Totals],[Amount]:[Double]])</f><v>360</v></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t>a</t></is></c><c r="B2"><v>10</v></c><c r="C2"><v>20</v></c></row>
<row r="3"><c r="A3" t="inlineStr"><is><t>b</t></is></c><c r="B3"><v>20</v></c><c r="C3"><v>40</v></c></row>
<row r="4"><c r="A4" t="inlineStr"><is><t>c</t></is></c><c r="B4"><v>30</v></c><c r="C4"><v>60</v></c></row>
<row r="5"><c r="A5" t="inlineStr"><is><t>Total</t></is></c><c r="B5"><f>SUBTOTAL(109,Table1[Amount])</f><v>60</v></c><c r="C5"><f>SUBTOTAL(109,Table1[Double])</f><v>120</v></c></row>
<row r="7"><c r="A7" t="inlineStr"><is><t>Hi, 'This</t></is></c><c r="B7" t="inlineStr"><is><t>[Not me]</t></is></c></row>
<row r="8"><c r="A8"><v>5</v></c><c r="B8"><v>7</v></c></row>
<row r="9"><c r="A9"><v>6</v></c><c r="B9"><v>8</v></c></row>
<row r="2"><c r="G2"><f>SUM(Table2[Hi, ''This])</f><v>11</v></c><c r="G3"><f>SUM(Table2['[Not me']])</f><v>15</v></c><c r="G4" t="e"><f>SUM(Table2[#Totals])</f><v>#REF!</v></c></row>
</sheetData></worksheet>"#;
    let table1 = r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Table1" displayName="Table1" ref="A1:C5" totalsRowCount="1"><tableColumns count="3"><tableColumn id="1" name="Item"/><tableColumn id="2" name="Amount"/><tableColumn id="3" name="Double"/></tableColumns></table>"#;
    let table2 = r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="2" name="Table2" displayName="Table2" ref="A7:B9"><tableColumns count="2"><tableColumn id="1" name="Hi, 'This"/><tableColumn id="2" name="[Not me]"/></tableColumns></table>"#;
    let rels = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/table" Target="../tables/table1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/table" Target="../tables/table2.xml"/></Relationships>"#;
    let bytes = minimal_xlsx(
        "S",
        sheet,
        Some(base_styles()),
        Some("<sst/>"),
        &[
            ("xl/tables/table1.xml", table1.as_bytes()),
            ("xl/tables/table2.xml", table2.as_bytes()),
        ],
        "",
        Some(rels),
    );
    let plan = plan_import_bytes("tables.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    assert!(
        sheet.kept_values.is_empty(),
        "{:?}",
        plan.report.kept_values
    );
    assert!(
        plan.report.result_differences.is_empty(),
        "{:?}",
        plan.report.result_differences
    );
    assert!(matches!(
        sheet.cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(CellValue::Formula(_))
    ));
    assert!(matches!(
        sheet.cells.get(&CellRef::parse_a1("G4").unwrap()),
        Some(CellValue::Formula(_))
    ));
}

#[test]
fn xlsx_colors_black_white_and_format_defaults_merge() {
    let styles = r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<fonts count="5"><font><sz val="11"/><name val="Calibri"/></font><font><color rgb="FF000000"/></font><font><color rgb="FF202020"/></font><font><color rgb="FF333333"/></font><font><color rgb="FF00B050"/></font></fonts>
<fills count="6"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFFFFFF"/></patternFill></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFAFAFA"/></patternFill></fill><fill><patternFill patternType="solid"><fgColor rgb="FF0000FF"/></patternFill></fill><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills>
<borders count="1"><border/></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="9"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0"/><xf numFmtId="0" fontId="2" fillId="0" borderId="0"/><xf numFmtId="0" fontId="3" fillId="0" borderId="0"/><xf numFmtId="0" fontId="0" fillId="2" borderId="0"/><xf numFmtId="0" fontId="0" fillId="3" borderId="0"/><xf numFmtId="0" fontId="0" fillId="4" borderId="0"/><xf numFmtId="0" fontId="4" fillId="0" borderId="0"/><xf numFmtId="0" fontId="1" fillId="2" borderId="0"/></cellXfs>
</styleSheet>"#;
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="B1" s="1"><v>1</v></c><c r="C1" s="4"><v>2</v></c><c r="D1" s="7"><v>3</v></c><c r="E1" s="8"><v>4</v></c></row>
<row r="2"><c r="B2" s="2"><v>1</v></c><c r="C2" s="5"><v>2</v></c></row>
<row r="3"><c r="B3" s="3"><v>1</v></c><c r="C3" s="6"><v>2</v></c><c r="D3" s="6"><v>3</v></c></row>
</sheetData></worksheet>"#;
    let bytes = minimal_xlsx("S", sheet, Some(styles), Some("<sst/>"), &[], "", None);
    let plan = plan_import_bytes("colors.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("B1").unwrap()).text,
        None
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("B2").unwrap()).text,
        None
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("C1").unwrap()).fill,
        None
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("C2").unwrap()).fill,
        None
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("E1").unwrap()).text,
        None
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("E1").unwrap()).fill,
        None
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("B3").unwrap()).text,
        Some(rain_core::NamedColor::Grey)
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("D1").unwrap()).text,
        Some(rain_core::NamedColor::Green)
    );
    assert_eq!(
        sheet.cell_format(CellRef::parse_a1("C3").unwrap()).fill,
        Some(rain_core::NamedColor::Blue)
    );
    let colors: Vec<_> = plan
        .report
        .changed
        .iter()
        .filter(|n| n.kind == NoticeKind::Color)
        .collect();
    assert_eq!(colors.len(), 3, "{colors:?}");
    let text = plan.to_text();
    assert!(!text.contains("bold=off"), "{text}");
    assert!(!text.contains("italic=off"), "{text}");
    assert!(!text.contains("align=auto"), "{text}");
    assert!(!text.contains("fill=none"), "{text}");
    let blue_rules: Vec<_> = sheet
        .formats
        .iter()
        .filter(|rule| {
            rule.format.fill == Some(rain_core::ColorChoice::Named(rain_core::NamedColor::Blue))
        })
        .collect();
    assert_eq!(blue_rules.len(), 1);
    assert_eq!(blue_rules[0].target.to_string(), "C3:D3");
}

#[test]
fn xlsx_present_cells_without_style_are_default_and_do_not_inherit_row_or_column_styles() {
    let styles = r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<numFmts count="1"><numFmt numFmtId="164" formatCode="$#,##0.00"/></numFmts>
<fonts count="3"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font><font><i/><sz val="11"/><name val="Calibri"/></font></fonts>
<fills count="3"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF0000FF"/></patternFill></fill></fills>
<borders count="1"><border/></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="3"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="2" borderId="0" xfId="0"/><xf numFmtId="164" fontId="2" fillId="0" borderId="0" xfId="0"/></cellXfs>
</styleSheet>"#;
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<cols><col min="2" max="2" style="1"/></cols>
<sheetData>
<row r="1"><c r="B1"><v>1</v></c></row>
<row r="2" s="2" customFormat="1"><c r="A2"><v>2</v></c><c r="B2"><v>3</v></c><c r="C2" s="1"><v>4</v></c></row>
<row r="3"><c r="B3" s="2"><v>5</v></c></row>
<row r="6"><c r="B6" s="0"><v>6</v></c></row>
</sheetData></worksheet>"#;
    let bytes = minimal_xlsx("S", sheet, Some(styles), Some("<sst/>"), &[], "", None);
    let plan = plan_import_bytes("present-default.xlsx", &bytes).unwrap();
    let sheet = &plan.spreadsheet.sheets[0];
    let format = |a1: &str| sheet.cell_format(CellRef::parse_a1(a1).unwrap());

    for a1 in ["A1", "B1", "A2", "B2", "B6"] {
        let format = format(a1);
        assert!(!format.bold, "{a1}");
        assert!(!format.italic, "{a1}");
        assert_eq!(format.fill, None, "{a1}");
        assert_eq!(format.number_format, None, "{a1}");
    }

    let c2 = format("C2");
    assert!(c2.bold);
    assert!(!c2.italic);
    assert_eq!(c2.fill, Some(rain_core::NamedColor::Blue));
    assert_eq!(c2.number_format, None);

    let b3 = format("B3");
    assert!(!b3.bold);
    assert!(b3.italic);
    assert_eq!(b3.fill, None);
    assert_eq!(b3.number_format.as_deref(), Some("$#,##0.00"));

    let b5 = format("B5");
    assert!(b5.bold);
    assert!(!b5.italic);
    assert_eq!(b5.fill, Some(rain_core::NamedColor::Blue));
    assert_eq!(b5.number_format, None);

    let d2 = format("D2");
    assert!(!d2.bold);
    assert!(d2.italic);
    assert_eq!(d2.fill, None);
    assert_eq!(d2.number_format.as_deref(), Some("$#,##0.00"));
}
