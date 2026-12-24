use std::io::{Cursor, Write as _};
use std::time::Instant;

fn bench_xlsx() -> Vec<u8> {
    let mut sheet = String::with_capacity(8 * 1024 * 1024);
    sheet.push_str(r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#);
    for row in 1..=10_000u32 {
        sheet.push_str("<row r=\"");
        sheet.push_str(&row.to_string());
        sheet.push_str("\">");
        for col in ['A', 'B', 'C', 'D', 'E', 'F', 'G', 'H'] {
            sheet.push_str("<c r=\"");
            sheet.push(col);
            sheet.push_str(&row.to_string());
            sheet.push_str("\"><v>1</v></c>");
        }
        sheet.push_str("<c r=\"I");
        sheet.push_str(&row.to_string());
        sheet.push_str("\"><f>A");
        sheet.push_str(&row.to_string());
        sheet.push_str("+B");
        sheet.push_str(&row.to_string());
        sheet.push_str("</f><v>2</v></c><c r=\"J");
        sheet.push_str(&row.to_string());
        sheet.push_str("\"><f>SUM(A");
        sheet.push_str(&row.to_string());
        sheet.push_str(":B");
        sheet.push_str(&row.to_string());
        sheet.push_str(")</f><v>2</v></c>");
        sheet.push_str("</row>");
    }
    sheet.push_str("</sheetData></worksheet>");

    let styles = r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>"#;
    let files: [(&str, &[u8]); 7] = [
        ("[Content_Types].xml", b"<Types/>"),
        (
            "_rels/.rels",
            br#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Bench" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
        ),
        ("xl/styles.xml", styles.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
        ("xl/sharedStrings.xml", b"<sst/>"),
    ];
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        writer.start_file(name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
#[ignore = "release benchmark: run explicitly with --ignored --nocapture"]
fn import_100k_cells_20k_formulas() {
    let bytes = bench_xlsx();
    if let Ok(path) = std::env::var("RAIN_BENCH_XLSX") {
        std::fs::write(path, &bytes).unwrap();
        return;
    }
    let started = Instant::now();
    let plan = rain_core::spreadsheet::import::plan_import_bytes("bench.xlsx", &bytes).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(plan.spreadsheet.sheets[0].cells.len(), 100_000);
    assert!(plan.report.result_differences.is_empty());
    assert!(plan.report.kept_values.is_empty());
    println!(
        "import_100k_cells_20k_formulas: {:.1} ms ({} cells, {} formulas, {} result differences)",
        elapsed.as_secs_f64() * 1000.0,
        plan.spreadsheet.sheets[0].cells.len(),
        20_000,
        plan.report.result_differences.len()
    );
}
