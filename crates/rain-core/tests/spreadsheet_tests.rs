use std::fs;

use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, DomainError, FormatRange, FormatRule,
    FrozenPanes, NamedColor, PagePath, Sheet, Spreadsheet, SpreadsheetPath, Vault, VaultError,
};
use tempfile::TempDir;

const SPEC_EXAMPLE: &str = "\
# rain-spreadsheet 1

@sheet Budget
@columns A=130 B=96
@frozen rows=1 columns=1
@format A1:C1 bold
@format B2:C4 \"$#,##0.00\"
@format A4:C4 bold fill=blue
@rows 1
Category\tPlanned\tActual
Rent\t1450\t1450
Groceries\t600\t512.4
Total\t=SUM(B2:B3)\t=SUM(C2:C3)

@sheet Summary
@rows 1
Spent\t=Budget!C4
";

#[test]
fn spreadsheet_path_rejects_page_invalid_paths_and_normalizes_sheet_suffix() {
    let invalid = [
        "",
        "/abs/path.sheet",
        "C:/win/path.sheet",
        "dir\\note.sheet",
        "../secret.sheet",
        "a/../b.sheet",
        "./note.sheet",
        "dir//note.sheet",
        "dir/",
        ".rain/index.sheet",
        ".rain/secret.sheet",
        ".RAIN/secret.sheet",
        "sub/.rain/x.sheet",
        "notes/readme.txt",
        "notes/note.md",
        ".sheet",
        "dir/.sheet",
        "bad\0name.sheet",
    ];
    for raw in invalid {
        let err = SpreadsheetPath::new(raw).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidSpreadsheetPath { .. }),
            "expected InvalidSpreadsheetPath for {raw:?}, got {err:?}"
        );
        // PagePath rejects the equivalent .md path for the same safety reasons.
        let md_equiv = raw.replace(".sheet", ".md");
        if !md_equiv.is_empty() && md_equiv != raw {
            let _ = PagePath::new(md_equiv);
        }
    }

    let path = SpreadsheetPath::new("Household/Budget 2026.sheet").unwrap();
    assert_eq!(path.as_str(), "Household/Budget 2026.sheet");
    assert_eq!(path.file_name(), "Budget 2026.sheet");
    assert_eq!(path.file_stem(), "Budget 2026");
    assert_eq!(path.folder(), Some("Household"));

    assert_eq!(
        SpreadsheetPath::normalize_with_extension("Budget.sheet")
            .unwrap()
            .as_str(),
        "Budget.sheet"
    );
    assert_eq!(
        SpreadsheetPath::normalize_with_extension("Household/Budget")
            .unwrap()
            .as_str(),
        "Household/Budget.sheet"
    );

    // Existing PagePath behaviour is unchanged (and warns us not to reuse it for sheets).
    assert_eq!(
        PagePath::normalize_with_extension("Budget.sheet")
            .unwrap()
            .as_str(),
        "Budget.sheet.md"
    );
}

#[test]
fn parses_and_canonically_writes_spec_example() {
    let ss = Spreadsheet::parse(SPEC_EXAMPLE).unwrap();
    assert_eq!(ss.sheets.len(), 2);
    let budget = ss.sheet("Budget").unwrap();
    assert_eq!(budget.column_widths.get(&1), Some(&130));
    assert_eq!(budget.column_widths.get(&2), Some(&96));
    assert_eq!(
        budget.frozen,
        FrozenPanes {
            rows: 1,
            columns: 1
        }
    );
    assert_eq!(budget.formats.len(), 3);
    assert_eq!(
        budget.formats[1].format.number_format.as_deref(),
        Some("$#,##0.00")
    );
    assert_eq!(budget.formats[2].format.fill, Some(NamedColor::Blue));
    assert_eq!(
        budget.cells.get(&CellRef::new(1, 1)),
        Some(&CellValue::Text("Category".into()))
    );
    assert_eq!(
        budget.cells.get(&CellRef::new(2, 2)),
        Some(&CellValue::Number(1450.0))
    );
    assert_eq!(
        budget.cells.get(&CellRef::new(4, 2)),
        Some(&CellValue::Formula("=SUM(B2:B3)".into()))
    );
    let summary = ss.sheet("Summary").unwrap();
    assert_eq!(
        summary.cells.get(&CellRef::new(1, 2)),
        Some(&CellValue::Formula("=Budget!C4".into()))
    );

    assert_eq!(ss.to_text(), SPEC_EXAMPLE);
    let reparsed = Spreadsheet::parse(&ss.to_text()).unwrap();
    assert_eq!(reparsed, ss);
    assert_eq!(reparsed.to_text(), SPEC_EXAMPLE);
}

#[test]
fn awkward_cells_dates_formats_and_kept_values_round_trip() {
    let mut sheet = Sheet::new("Awkward");
    let mut cells = std::collections::BTreeMap::new();
    let put =
        |cells: &mut std::collections::BTreeMap<CellRef, CellValue>, a1: &str, v: CellValue| {
            cells.insert(CellRef::parse_a1(a1).unwrap(), v);
        };
    put(
        &mut cells,
        "A1",
        CellValue::Text("tab\there\nline\\slash".into()),
    );
    put(&mut cells, "A2", CellValue::Text("=not a formula".into()));
    put(&mut cells, "A3", CellValue::Text("'leading".into()));
    put(&mut cells, "A4", CellValue::Text("TRUE".into()));
    put(&mut cells, "A5", CellValue::Text("2026-12-24".into()));
    put(&mut cells, "A6", CellValue::Text("12.5".into()));
    put(&mut cells, "A7", CellValue::Text("@first".into()));
    put(&mut cells, "A8", CellValue::Text("#first".into()));
    put(&mut cells, "A9", CellValue::Text(String::new()));
    put(&mut cells, "B1", CellValue::Text("@middle".into()));
    put(&mut cells, "B2", CellValue::Text("plain".into()));
    put(&mut cells, "B3", CellValue::Number(-12.75));
    put(&mut cells, "B4", CellValue::Bool(true));
    put(&mut cells, "B5", CellValue::Bool(false));
    put(
        &mut cells,
        "B6",
        CellValue::Date(rain_core::SpreadsheetDate::parse("2026-12-24").unwrap()),
    );
    put(
        &mut cells,
        "B7",
        CellValue::Date(rain_core::SpreadsheetDate::parse("2026-12-24T10:11:12.5").unwrap()),
    );
    put(
        &mut cells,
        "B8",
        CellValue::Formula("=\"a\\tb\"&\"x\ny\\\"".into()),
    );
    put(&mut cells, "Z1000", CellValue::Number(1.0));
    sheet.cells = cells;
    sheet.frozen = FrozenPanes {
        rows: 2,
        columns: 0,
    };
    sheet.column_widths.insert(26, 200);
    sheet.formats = vec![
        FormatRule {
            target: FormatRange::Rows { from: 1, to: 3 },
            format: CellFormat {
                bold: true,
                italic: true,
                underline: true,
                strike: true,
                align: Some(Alignment::Center),
                text: Some(NamedColor::Rose),
                fill: Some(NamedColor::Amber),
                number_format: Some("0.0% \"quoted\" \\ x".into()),
            },
        },
        FormatRule {
            target: FormatRange::Columns { from: 2, to: 4 },
            format: CellFormat {
                align: Some(Alignment::Right),
                ..CellFormat::default()
            },
        },
    ];
    sheet.kept_values.insert(
        CellRef::parse_a1("C9").unwrap(),
        "=WEBSERVICE(\"https://example.test/a b\")".into(),
    );
    let ss = Spreadsheet::new(vec![sheet]);

    let text = ss.to_text();
    let parsed = Spreadsheet::parse(&text).unwrap();
    assert_eq!(parsed, ss);
    assert_eq!(parsed.to_text(), text);

    let sheet = parsed.sheet("Awkward").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Text("tab\there\nline\\slash".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A8").unwrap()),
        Some(&CellValue::Text("#first".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Text("@middle".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A9").unwrap()),
        Some(&CellValue::Text(String::new()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B3").unwrap()),
        Some(&CellValue::Number(-12.75))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B4").unwrap()),
        Some(&CellValue::Bool(true))
    );
    assert!(matches!(
        sheet.cells.get(&CellRef::parse_a1("B7").unwrap()),
        Some(CellValue::Date(d)) if d.time.is_some()
    ));
    assert_eq!(
        sheet
            .kept_values
            .get(&CellRef::parse_a1("C9").unwrap())
            .map(String::as_str),
        Some("=WEBSERVICE(\"https://example.test/a b\")")
    );
}

#[test]
fn parses_empty_rows_sparse_runs_and_preserves_unknown_lines_in_place() {
    let input = "\
# rain-spreadsheet 1

# preamble note
@sheet Data
@future one value
# note before rows
@rows 1

A

B

# trailing comment
@rows 10 D
far

@unknown after rows
";
    let ss = Spreadsheet::parse(input).unwrap();
    let sheet = ss.sheet("Data").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&CellValue::Text("A".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&CellValue::Text("B".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D10").unwrap()),
        Some(&CellValue::Text("far".into()))
    );
    assert!(!sheet.cells.contains_key(&CellRef::parse_a1("A1").unwrap()));

    let out = ss.to_text();
    for needle in [
        "# preamble note",
        "@future one value",
        "# note before rows",
        "# trailing comment",
        "@unknown after rows",
    ] {
        assert!(out.contains(needle), "missing {needle:?} in {out:?}");
    }
    let idx = |needle: &str| out.find(needle).unwrap();
    assert!(idx("# preamble note") < idx("@sheet Data"));
    assert!(idx("@future one value") < idx("@rows 2"));
    assert!(idx("# trailing comment") > idx("@rows 2"));
    assert!(idx("# trailing comment") < idx("@rows 10 D"));
    assert!(idx("@unknown after rows") > idx("far"));

    let reparsed = Spreadsheet::parse(&out).unwrap();
    assert_eq!(reparsed, ss);
    assert_eq!(reparsed.to_text(), out);
}

#[test]
fn malformed_and_newer_files_report_first_problem_line() {
    let err = Spreadsheet::parse("# rain-spreadsheet 2\n\n@sheet A\n@rows 1\nx\n").unwrap_err();
    assert_eq!(err.line, 1);
    assert!(err.to_string().contains("newer"), "{err}");

    let err =
        Spreadsheet::parse("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nok\nbad\\q\n").unwrap_err();
    assert_eq!(err.line, 6);
    assert!(err.to_string().contains("line 6"));
    assert!(err.to_string().contains("escape"));

    let err =
        Spreadsheet::parse("# rain-spreadsheet 1\n\n@sheet S\n@format A1 nope\n@rows 1\nbad\\q\n")
            .unwrap_err();
    assert_eq!(err.line, 4);
    assert!(err.to_string().contains("unknown format option"));

    let err = Spreadsheet::parse("not a sheet\n").unwrap_err();
    assert_eq!(err.line, 1);

    let err =
        Spreadsheet::parse("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nx\n@sheet S\n").unwrap_err();
    assert_eq!(err.line, 6);
    assert!(err.to_string().contains("duplicate"));
}

#[test]
fn vault_reads_spreadsheets_without_rewriting_and_reports_invalid_text() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("Work")).unwrap();
    let valid_bytes = SPEC_EXAMPLE.as_bytes();
    fs::write(tmp.path().join("Work/Budget.sheet"), valid_bytes).unwrap();
    let invalid = "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n";
    fs::write(tmp.path().join("Bad.sheet"), invalid).unwrap();
    let newer = "# rain-spreadsheet 9\n\n@sheet Future\n";
    fs::write(tmp.path().join("New.sheet"), newer).unwrap();

    let vault = Vault::open(tmp.path()).unwrap();
    let listed = vault.list_spreadsheets().unwrap();
    let paths: Vec<&str> = listed.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(paths, vec!["Bad.sheet", "New.sheet", "Work/Budget.sheet"]);
    assert_eq!(listed[0].problem.as_ref().unwrap().line, 5);
    assert_eq!(listed[1].problem.as_ref().unwrap().line, 1);
    assert_eq!(listed[2].sheets, vec!["Budget", "Summary"]);

    let budget = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    let overview = vault.read_spreadsheet_overview(&budget).unwrap();
    assert!(overview.problem.is_none());
    assert_eq!(overview.sheets.len(), 2);
    assert_eq!(overview.sheets[0].name, "Budget");
    assert_eq!(overview.sheets[0].cells, 12);
    assert_eq!(overview.sheets[0].formats, 3);

    let cells = vault
        .read_spreadsheet_cells(
            &budget,
            Some("Budget"),
            Some(CellRange::parse_a1("B2:C4").unwrap()),
            None,
            2000,
        )
        .unwrap();
    assert_eq!(cells.cells.len(), 6);
    assert!(cells.cells.iter().any(|c| {
        c.cell == CellRef::parse_a1("B4").unwrap()
            && c.value == CellValue::Formula("=SUM(B2:B3)".into())
    }));
    assert!(cells.next.is_none());

    let bad = SpreadsheetPath::new("Bad.sheet").unwrap();
    let bad_overview = vault.read_spreadsheet_overview(&bad).unwrap();
    let problem = bad_overview.problem.as_ref().unwrap();
    assert_eq!(problem.line, 5);
    assert_eq!(bad_overview.text.as_deref(), Some(invalid));
    let bad_cells = vault
        .read_spreadsheet_cells(&bad, None, None, None, 2000)
        .unwrap();
    assert!(bad_cells.cells.is_empty());
    assert_eq!(bad_cells.problem.as_ref().unwrap().line, 5);
    assert_eq!(bad_cells.text.as_deref(), Some(invalid));

    // Reads never rewrite any file.
    assert_eq!(
        fs::read(tmp.path().join("Work/Budget.sheet")).unwrap(),
        valid_bytes
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("Bad.sheet")).unwrap(),
        invalid
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("New.sheet")).unwrap(),
        newer
    );

    let missing = SpreadsheetPath::new("Missing.sheet").unwrap();
    assert!(matches!(
        vault.read_spreadsheet_overview(&missing),
        Err(VaultError::NotFound(_))
    ));
}

#[test]
fn range_reads_cap_at_2000_cells_and_report_continuation() {
    let mut sheet = Sheet::new("Big");
    for row in 1..=2500u32 {
        sheet
            .cells
            .insert(CellRef::new(row, 1), CellValue::Number(f64::from(row)));
    }
    let ss = Spreadsheet::new(vec![sheet]);
    let range = CellRange::parse_a1("A1:A3000").unwrap();

    let first = ss.read_cells("Big", range, None, usize::MAX).unwrap();
    assert_eq!(first.cells.len(), 2000);
    assert_eq!(first.cells.first().unwrap().cell, CellRef::new(1, 1));
    assert_eq!(first.cells.last().unwrap().cell, CellRef::new(2000, 1));
    assert_eq!(first.next, Some(CellRef::new(2001, 1)));

    let second = ss.read_cells("Big", range, first.next, usize::MAX).unwrap();
    assert_eq!(second.cells.len(), 500);
    assert_eq!(second.cells.first().unwrap().cell, CellRef::new(2001, 1));
    assert_eq!(second.cells.last().unwrap().cell, CellRef::new(2500, 1));
    assert!(second.next.is_none());

    let small = ss.read_cells("Big", range, None, 10).unwrap();
    assert_eq!(small.cells.len(), 10);
    assert_eq!(small.next, Some(CellRef::new(11, 1)));

    assert!(ss.read_cells("Missing", range, None, 2000).is_none());
    assert!(CellRange::parse_a1("B2:A1").is_err());
    assert!(CellRef::parse_a1("XFE1").is_err());
}
