use rain_core::ImportFormat;
use rain_core::spreadsheet::CellRef;
use rain_core::spreadsheet::import::report_text::import_report_text;
use rain_core::spreadsheet::import::{
    ImportNotice, ImportOptions, ImportReport, KeptValueInfo, NoticeKind, ResultDifference,
    SheetRename, plan_import_bytes_with_options,
};

fn empty_report() -> ImportReport {
    ImportReport {
        source: "book.xlsx".to_owned(),
        format: ImportFormat::Xlsx,
        changed: Vec::new(),
        dropped: Vec::new(),
        unknown: Vec::new(),
        sheet_renames: Vec::new(),
        kept_values: Vec::new(),
        result_differences: Vec::new(),
        notes: Vec::new(),
        truncated: false,
        csv_columns: Vec::new(),
        csv_all_text: false,
    }
}

fn cell(a1: &str) -> CellRef {
    CellRef::parse_a1(a1).unwrap()
}

#[test]
fn results_and_kept_values_come_first_and_read_in_plain_words() {
    let mut report = empty_report();
    report.changed.push(ImportNotice {
        kind: NoticeKind::MergedCells,
        location: "Data!A1:B1".to_owned(),
        detail: "merged cells A1:B1 were split apart".to_owned(),
    });
    report.kept_values.push(KeptValueInfo {
        sheet: "Data".to_owned(),
        cell: cell("C1"),
        formula: "=FOOBAR(1)".to_owned(),
        saved: Some("7".to_owned()),
        reason: "unsupported function FOOBAR".to_owned(),
    });
    report.result_differences.push(ResultDifference {
        sheet: "Data".to_owned(),
        cell: cell("D1"),
        formula: "=1+1".to_owned(),
        saved: "13".to_owned(),
        calculated: "12".to_owned(),
        reason: None,
    });
    let text = import_report_text(&report);
    let titles: Vec<&str> = text.groups.iter().map(|g| g.title).collect();
    assert_eq!(
        titles,
        vec!["Results that differ", "Formulas kept as results", "Changed"]
    );
    assert_eq!(
        text.groups[0].lines[0].sentence,
        "1 result differs from Excel's. Rain calculates it as 12, Excel had 13 (Data!D1)."
    );
    assert_eq!(
        text.groups[1].lines[0].sentence,
        "1 formula uses FOOBAR, which Rain can't calculate. Its last result from Excel is kept (Data!C1)."
    );
    assert_eq!(
        text.groups[2].lines[0].sentence,
        "Merged cells were split: Data!A1:B1."
    );
    assert!(!text.groups[0].lines[0].sentence.contains("engine"));
}

#[test]
fn plurals_reasons_and_multiple_locations_are_grammatical() {
    let mut report = empty_report();
    for (a1, saved, calculated) in [("D1", "13", "12"), ("E2", "5", "4")] {
        report.result_differences.push(ResultDifference {
            sheet: "Data".to_owned(),
            cell: cell(a1),
            formula: "=1+1".to_owned(),
            saved: saved.to_owned(),
            calculated: calculated.to_owned(),
            reason: Some("hidden rows are visible now".to_owned()),
        });
    }
    for a1 in ["C1", "C2"] {
        report.kept_values.push(KeptValueInfo {
            sheet: "Data".to_owned(),
            cell: cell(a1),
            formula: "=FOOBAR(1)".to_owned(),
            saved: Some("7".to_owned()),
            reason: "unsupported function FOOBAR".to_owned(),
        });
    }
    report.changed.push(ImportNotice {
        kind: NoticeKind::HiddenRows,
        location: "Data".to_owned(),
        detail: "hidden rows 2-2 were made visible".to_owned(),
    });
    report.changed.push(ImportNotice {
        kind: NoticeKind::HiddenRows,
        location: "Data".to_owned(),
        detail: "hidden rows 3-4 were made visible".to_owned(),
    });
    report.changed.push(ImportNotice {
        kind: NoticeKind::HiddenColumns,
        location: "Data".to_owned(),
        detail: "hidden columns 2-2 were made visible".to_owned(),
    });
    report.dropped.push(ImportNotice {
        kind: NoticeKind::Chart,
        location: "xl/charts/chart1.xml".to_owned(),
        detail: "chart relationship chart1 (xl/charts/chart1.xml) was dropped".to_owned(),
    });
    report.dropped.push(ImportNotice {
        kind: NoticeKind::Chart,
        location: "xl/charts/chart2.xml".to_owned(),
        detail: "chart relationship chart2 was dropped".to_owned(),
    });
    report.dropped.push(ImportNotice {
        kind: NoticeKind::Comment,
        location: "xl/comments1.xml".to_owned(),
        detail: "comments part xl/comments1.xml was dropped".to_owned(),
    });
    report.unknown.push(ImportNotice {
        kind: NoticeKind::UnknownPart,
        location: "xl/rain-unknown.bin".to_owned(),
        detail: "unknown package part was ignored".to_owned(),
    });
    let text = import_report_text(&report);
    assert_eq!(
        text.groups[0].lines[0].sentence,
        "2 results differ from Excel's because hidden rows are now visible. Rain calculates Data!D1 as 12 (Excel had 13) and Data!E2 as 4 (Excel had 5)."
    );
    assert_eq!(
        text.groups[1].lines[0].sentence,
        "2 formulas use FOOBAR, which Rain can't calculate. Their last results from Excel are kept (Data!C1, Data!C2)."
    );
    let changed: Vec<&str> = text.groups[2]
        .lines
        .iter()
        .map(|line| line.sentence.as_str())
        .collect();
    assert_eq!(changed[0], "3 hidden rows are now visible in Data.");
    assert_eq!(changed[1], "1 hidden column is now visible in Data.");
    assert_eq!(text.groups[3].lines[0].sentence, "2 charts were left out.");
    assert_eq!(text.groups[3].lines[1].sentence, "1 comment was left out.");
    assert_eq!(
        text.groups[4].lines[0].sentence,
        "1 part of the file was not recognised."
    );
    // File paths and XML names stay only in opened details.
    for group in &text.groups {
        for line in &group.lines {
            assert!(!line.sentence.contains("xl/"), "{}", line.sentence);
            assert!(!line.sentence.contains('<'), "{}", line.sentence);
            assert!(!line.sentence.contains("chart1"), "{}", line.sentence);
        }
    }
    assert!(
        text.groups[3].lines[0]
            .details
            .iter()
            .any(|detail| detail.contains("xl/charts/chart1.xml"))
    );
}

#[test]
fn renamed_sheets_quotes_are_visible_and_nothing_changed_is_one_line() {
    let mut report = empty_report();
    report.sheet_renames.push(SheetRename {
        from: " Good ".to_owned(),
        to: "Good".to_owned(),
        reason: "Sheet name has leading or trailing whitespace".to_owned(),
    });
    let text = import_report_text(&report);
    assert_eq!(text.groups.len(), 1);
    assert_eq!(text.groups[0].title, "Changed");
    assert_eq!(
        text.groups[0].lines[0].sentence,
        "Sheet \" Good \" is now named \"Good\" because Sheet names can't start or end with a space."
    );

    let empty = import_report_text(&empty_report());
    assert!(empty.nothing_changed);
    assert!(empty.groups.is_empty());
    assert!(empty.csv_lines.is_empty());
}

#[test]
fn csv_conversions_come_first_then_ambiguous_columns_without_technical_notes() {
    let csv = "Date;Description;Amount;Balance;Code\n2024-01-05;Rent;\"-1.450,00\";\"2.540,00\";00412\n2024-02-05;Groceries;\"-512,40\";\"2.027,60\";00413\n";
    let plan =
        plan_import_bytes_with_options("expenses.csv", csv.as_bytes(), &ImportOptions::default())
            .unwrap();
    let text = import_report_text(&plan.report);
    assert_eq!(
        text.csv_lines,
        vec![
            "Column A, Date, was read as dates.",
            "Column C, Amount, was read as numbers with a decimal comma.",
            "Column D, Balance, was read as numbers with a decimal comma.",
            "Column E, Code, was kept as text: its heading looks like an ID, so numbers with leading zeros stay as written.",
        ]
    );
    for line in &text.csv_lines {
        for banned in ["encoding", "delimiter", "boolean", "UTF", "CSV "] {
            assert!(!line.contains(banned), "{banned} in {line}");
        }
    }
    assert!(text.groups.is_empty());
    assert!(!text.nothing_changed);

    let all_text = plan_import_bytes_with_options(
        "expenses.csv",
        csv.as_bytes(),
        &ImportOptions { csv_all_text: true },
    )
    .unwrap();
    let text = import_report_text(&all_text.report);
    assert_eq!(text.csv_lines, vec!["All cells were kept as text."]);
}
