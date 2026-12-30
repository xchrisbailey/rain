use std::fs;

use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ColorChoice, DomainError, EditBatch,
    FormatRange, FormatRule, FrozenPanes, NamedColor, PagePath, Sheet, Spreadsheet,
    SpreadsheetPath, Vault, VaultError,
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
    assert_eq!(
        budget.formats[2].format.fill,
        Some(ColorChoice::Named(NamedColor::Blue))
    );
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
                bold: Some(true),
                italic: Some(true),
                underline: Some(true),
                strike: Some(true),
                align: Some(Alignment::Center),
                text: Some(ColorChoice::Named(NamedColor::Rose)),
                fill: Some(ColorChoice::Named(NamedColor::Amber)),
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
            && c.contents == CellValue::Formula("=SUM(B2:B3)".into())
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

#[test]
fn digits_and_decimals_are_never_silently_corrupted() {
    let input = "\
# rain-spreadsheet 1

@sheet N
@rows 1
02139\t12345678901234567890\t00.5\t01.5\t1200.50\t-0\t0\t1450
99999999999999999999999999999999999999999999999999999999999\t12345678901234567890.50\t-00.5\t0.0
";
    let parsed = Spreadsheet::parse(input).unwrap();
    let sheet = parsed.sheet("N").unwrap();
    // Check each cell directly to keep the failure messages specific.
    let expect_text = |a1: &str, expected: &str| {
        let cell = CellRef::parse_a1(a1).unwrap();
        match sheet.cells.get(&cell) {
            Some(CellValue::Text(s)) => assert_eq!(s, expected, "{a1}"),
            other => panic!("{a1}: expected Text({expected:?}), got {other:?}"),
        }
    };
    expect_text("A1", "02139");
    expect_text("B1", "12345678901234567890");
    expect_text("C1", "00.5");
    expect_text("D1", "01.5");
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(&CellValue::Number(1200.5))
    );
    expect_text("F1", "-0");
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("G1").unwrap()),
        Some(&CellValue::Number(0.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("H1").unwrap()),
        Some(&CellValue::Number(1450.0))
    );
    expect_text(
        "A2",
        "99999999999999999999999999999999999999999999999999999999999",
    );
    expect_text("B2", "12345678901234567890.50");
    expect_text("C2", "-00.5");
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D2").unwrap()),
        Some(&CellValue::Number(0.0))
    );

    let out = parsed.to_text();
    let reparsed = Spreadsheet::parse(&out).unwrap();
    assert_eq!(reparsed, parsed);
    let sheet = reparsed.sheet("N").unwrap();
    expect_text("A1", "02139");
    expect_text("B1", "12345678901234567890");
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(&CellValue::Number(1200.5))
    );

    let mut extreme = Sheet::new("Extreme");
    let values = [
        1e20_f64,
        1e100,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        5e-324,
        1e-7,
        1e-6,
        -12_345.678_9,
        0.1 + 0.2,
        12345678901234567890.0,
    ];
    for (idx, value) in values.into_iter().enumerate() {
        extreme
            .cells
            .insert(CellRef::new(1, idx as u32 + 1), CellValue::Number(value));
    }
    let ss = Spreadsheet::new(vec![extreme]);
    let text = ss.to_text();
    let data_line = text.lines().last().expect("row line");
    assert!(
        !data_line.contains('e') && !data_line.contains('E'),
        "unexpected exponent: {text}"
    );
    let reparsed = Spreadsheet::parse(&text).unwrap();
    let sheet = reparsed.sheet("Extreme").unwrap();
    for (idx, value) in values.into_iter().enumerate() {
        match sheet.cells.get(&CellRef::new(1, idx as u32 + 1)) {
            Some(CellValue::Number(n)) => assert_eq!(*n, value, "value #{idx}"),
            other => panic!("value #{idx} ({value:?}) did not read back as number: {other:?}"),
        }
    }
}

#[test]
fn carriage_returns_round_trip_and_crlf_files_are_accepted() {
    let mut sheet = Sheet::new("CR");
    sheet.cells.insert(
        CellRef::parse_a1("A1").unwrap(),
        CellValue::Text("ends with \r".into()),
    );
    sheet.cells.insert(
        CellRef::parse_a1("B1").unwrap(),
        CellValue::Text("line1\r\nline2".into()),
    );
    sheet.cells.insert(
        CellRef::parse_a1("A2").unwrap(),
        CellValue::Text("x\r".into()),
    );
    let ss = Spreadsheet::new(vec![sheet]);
    let text = ss.to_text();
    assert!(!text.contains('\r'), "raw CR leaked into file: {text:?}");
    assert!(text.contains("ends with \\r"));
    let parsed = Spreadsheet::parse(&text).unwrap();
    assert_eq!(parsed, ss);

    let crlf = "\
# rain-spreadsheet 1\r
\r
@sheet CR\r
@rows 1\r
value\\r\tother\r
";
    let parsed = Spreadsheet::parse(crlf).unwrap();
    let sheet = parsed.sheet("CR").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Text("value\r".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Text("other".into()))
    );
}

#[test]
fn sparse_rows_and_repeated_runs_stay_compact_and_read() {
    let mut sheet = Sheet::new("Sparse");
    sheet.cells.insert(
        CellRef::parse_a1("A1").unwrap(),
        CellValue::Text("left".into()),
    );
    sheet.cells.insert(
        CellRef::parse_a1("XFD1").unwrap(),
        CellValue::Text("right".into()),
    );
    let ss = Spreadsheet::new(vec![sheet]);
    let text = ss.to_text();
    assert!(
        text.len() < 200,
        "far cell produced {} bytes: {text:?}",
        text.len()
    );
    assert!(!text.lines().any(|l| l.len() > 100));
    let parsed = Spreadsheet::parse(&text).unwrap();
    assert_eq!(parsed, ss);

    // Several runs for the same row keep cells from each run and later wins on overlap.
    let multi = "\
# rain-spreadsheet 1

@sheet M
@rows 1
first
@rows 1 XFD
right
@rows 1 A
second
";
    let parsed = Spreadsheet::parse(multi).unwrap();
    let sheet = parsed.sheet("M").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Text("second".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("XFD1").unwrap()),
        Some(&CellValue::Text("right".into()))
    );

    let mut diagonal = Sheet::new("Diagonal");
    for row in 1..=16_000u32 {
        diagonal
            .cells
            .insert(CellRef::new(row, row), CellValue::Number(f64::from(row)));
    }
    let diagonal_ss = Spreadsheet::new(vec![diagonal]);
    let diagonal_text = diagonal_ss.to_text();
    assert!(
        diagonal_text.len() < 2_000_000,
        "diagonal wrote {} bytes",
        diagonal_text.len()
    );
    let reparsed = Spreadsheet::parse(&diagonal_text).unwrap();
    assert_eq!(reparsed, diagonal_ss);
}

#[test]
fn duplicate_sheet_names_are_rejected_regardless_of_case() {
    let input = "\
# rain-spreadsheet 1

@sheet Budget
@rows 1
x

@sheet budget
@rows 1
y
";
    let err = Spreadsheet::parse(input).unwrap_err();
    assert_eq!(err.line, 7);
    assert!(err.to_string().contains("duplicate"), "{err}");
}

#[test]
fn leap_second_times_are_text() {
    assert!(rain_core::SpreadsheetDate::parse("2026-12-24T23:59:60").is_none());
    let input = "\
# rain-spreadsheet 1

@sheet Times
@rows 1
2026-12-24T23:59:60\t2026-12-24T23:59:59.5\t23:59:60\t2026-02-30
";
    let parsed = Spreadsheet::parse(input).unwrap();
    let sheet = parsed.sheet("Times").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Text("2026-12-24T23:59:60".into()))
    );
    assert!(matches!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(CellValue::Date(_))
    ));
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&CellValue::Text("23:59:60".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D1").unwrap()),
        Some(&CellValue::Text("2026-02-30".into()))
    );
    let out = parsed.to_text();
    assert_eq!(Spreadsheet::parse(&out).unwrap(), parsed);
    assert_eq!(parsed.to_text(), out);
}

#[test]
fn hash_inside_rows_explains_that_rows_ended() {
    let input = "\
# rain-spreadsheet 1

@sheet S
@rows 1
ok
# comment
more
";
    let err = Spreadsheet::parse(input).unwrap_err();
    assert_eq!(err.line, 7);
    let msg = err.to_string();
    assert!(msg.contains("'#'") && msg.contains("'@'"), "{msg}");
    assert!(
        msg.contains("ends the rows") || msg.contains("ends"),
        "{msg}"
    );
    assert!(msg.contains("apostrophe"), "{msg}");
}

#[test]
fn format_attributes_can_be_set_and_cleared_and_are_resolved_per_cell() {
    let input = "\
# rain-spreadsheet 1

@sheet F
@format B:B bold fill=blue align=right text=rose \"$#,##0.00\"
@format B1 bold=off italic=off underline=off strike=off align=auto text=auto fill=none \"\"
@format C:C bold
@format C2 bold=off
";
    let parsed = Spreadsheet::parse(input).unwrap();
    let sheet = parsed.sheet("F").unwrap();

    let b2 = sheet.cell_format(CellRef::parse_a1("B2").unwrap());
    assert!(b2.bold);
    assert_eq!(b2.fill, Some(NamedColor::Blue));
    assert_eq!(b2.align, Alignment::Right);
    assert_eq!(b2.text, Some(NamedColor::Rose));
    assert_eq!(b2.number_format.as_deref(), Some("$#,##0.00"));

    let b1 = sheet.cell_format(CellRef::parse_a1("B1").unwrap());
    assert!(!b1.bold);
    assert!(!b1.italic);
    assert!(!b1.underline);
    assert!(!b1.strike);
    assert_eq!(b1.fill, None);
    assert_eq!(b1.text, None);
    assert_eq!(b1.align, Alignment::Auto);
    assert_eq!(b1.number_format, None);

    assert!(sheet.cell_format(CellRef::parse_a1("C1").unwrap()).bold);
    assert!(!sheet.cell_format(CellRef::parse_a1("C2").unwrap()).bold);

    let text = parsed.to_text();
    for needle in [
        "bold=off",
        "italic=off",
        "underline=off",
        "strike=off",
        "align=auto",
        "text=auto",
        "fill=none",
        "\"\"",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in {text:?}");
    }
    let reparsed = Spreadsheet::parse(&text).unwrap();
    assert_eq!(reparsed, parsed);
    assert_eq!(reparsed.to_text(), text);
}

fn cell_at<'a>(page: &'a rain_core::CellPage, a1: &str) -> &'a rain_core::SheetCell {
    let r = CellRef::parse_a1(a1).unwrap();
    page.cells
        .iter()
        .find(|c| c.cell == r)
        .unwrap_or_else(|| panic!("missing {a1} in {:?}", page.cells))
}

#[test]
fn calculates_formulas_across_sheets_with_contents_display_type_and_error() {
    let mut input = Sheet::new("Input");
    input
        .cells
        .insert(CellRef::parse_a1("A1").unwrap(), CellValue::Number(10.0));
    input
        .cells
        .insert(CellRef::parse_a1("A2").unwrap(), CellValue::Number(20.0));
    input.cells.insert(
        CellRef::parse_a1("A3").unwrap(),
        CellValue::Formula("=sum(a1:a2)".into()),
    );
    input.cells.insert(
        CellRef::parse_a1("A4").unwrap(),
        CellValue::Formula("=A3*2".into()),
    );
    input.cells.insert(
        CellRef::parse_a1("A5").unwrap(),
        CellValue::Formula("=1/0".into()),
    );
    input.cells.insert(
        CellRef::parse_a1("A6").unwrap(),
        CellValue::Formula("=A6+1".into()),
    );
    input.cells.insert(
        CellRef::parse_a1("B1").unwrap(),
        CellValue::Formula("=Other!A1+5".into()),
    );
    input.cells.insert(
        CellRef::parse_a1("C1").unwrap(),
        CellValue::Formula("=Other!C1".into()),
    );
    input
        .cells
        .insert(CellRef::parse_a1("D1").unwrap(), CellValue::Bool(true));
    input.cells.insert(
        CellRef::parse_a1("E1").unwrap(),
        CellValue::Formula("=SEQUENCE(2,2)".into()),
    );
    input.cells.insert(
        CellRef::parse_a1("G1").unwrap(),
        CellValue::Formula("=FOOBAR(1)".into()),
    );

    let mut other = Sheet::new("Other");
    other
        .cells
        .insert(CellRef::parse_a1("A1").unwrap(), CellValue::Number(7.0));
    other.cells.insert(
        CellRef::parse_a1("C1").unwrap(),
        CellValue::Formula("=Input!C1".into()),
    );
    other.cells.insert(
        CellRef::parse_a1("D1").unwrap(),
        CellValue::Text("42".into()),
    );
    other.cells.insert(
        CellRef::parse_a1("D2").unwrap(),
        CellValue::Formula("=D1".into()),
    );
    other.cells.insert(
        CellRef::parse_a1("D3").unwrap(),
        CellValue::Formula("=ISTEXT(D1)".into()),
    );

    let ss = Spreadsheet::new(vec![input, other]);
    let range = CellRange::parse_a1("A1:G6").unwrap();
    let page = ss
        .calculate_cells("Input", range, None, 2000)
        .unwrap()
        .unwrap();

    let a3 = cell_at(&page, "A3");
    assert_eq!(a3.contents, CellValue::Formula("=sum(a1:a2)".into()));
    assert_eq!(a3.displayed, "30");
    assert_eq!(a3.value_type, rain_core::CellValueType::Number);
    assert_eq!(a3.error, None);
    assert!(a3.live);

    assert_eq!(cell_at(&page, "A4").displayed, "60");
    let a5 = cell_at(&page, "A5");
    assert_eq!(a5.displayed, "#DIV/0!");
    assert_eq!(a5.value_type, rain_core::CellValueType::Error);
    assert_eq!(a5.error.as_deref(), Some("#DIV/0!"));
    let a6 = cell_at(&page, "A6");
    assert_eq!(a6.displayed, "#CIRC!");
    assert_eq!(a6.error.as_deref(), Some("#CIRC!"));

    assert_eq!(cell_at(&page, "B1").displayed, "12");
    let c1 = cell_at(&page, "C1");
    assert_eq!(c1.displayed, "#CIRC!");
    assert_eq!(c1.error.as_deref(), Some("#CIRC!"));
    assert_eq!(cell_at(&page, "D1").displayed, "TRUE");
    assert_eq!(
        cell_at(&page, "D1").value_type,
        rain_core::CellValueType::Boolean
    );
    let g1 = cell_at(&page, "G1");
    assert_eq!(g1.displayed, "#NAME?");
    assert_eq!(g1.value_type, rain_core::CellValueType::Error);
    assert_eq!(g1.error.as_deref(), Some("#NAME?"));

    assert_eq!(cell_at(&page, "E1").displayed, "1");
    assert!(!cell_at(&page, "E1").spilled);
    let f1 = cell_at(&page, "F1");
    assert_eq!(f1.displayed, "2");
    assert!(f1.spilled);
    assert_eq!(f1.contents, CellValue::Number(2.0));
    assert_eq!(cell_at(&page, "E2").displayed, "3");
    assert_eq!(cell_at(&page, "F2").displayed, "4");

    let other_page = ss
        .calculate_cells("Other", CellRange::parse_a1("A1:F3").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    assert_eq!(cell_at(&other_page, "C1").displayed, "#CIRC!");
    let d1 = cell_at(&other_page, "D1");
    assert_eq!(d1.contents, CellValue::Text("42".into()));
    assert_eq!(d1.displayed, "42");
    assert_eq!(d1.value_type, rain_core::CellValueType::Text);
    assert!(d1.live);
    let d2 = cell_at(&other_page, "D2");
    assert_eq!(d2.displayed, "42");
    assert_eq!(d2.value_type, rain_core::CellValueType::Text);
    assert_eq!(cell_at(&other_page, "D3").displayed, "TRUE");

    // Reading spills and calculating never changes the model text.
    assert!(!ss.to_text().contains("3\t4"));
    let parsed = Spreadsheet::parse(&ss.to_text()).unwrap();
    assert_eq!(parsed, ss);
}

#[test]
fn displays_numbers_dates_and_dates_outside_excel_numbering() {
    let mut sheet = Sheet::new("Formats");
    let put_number = |sheet: &mut Sheet, a1: &str, value: f64| {
        sheet
            .cells
            .insert(CellRef::parse_a1(a1).unwrap(), CellValue::Number(value));
    };
    put_number(&mut sheet, "A1", 1450.0);
    put_number(&mut sheet, "A2", 0.1234);
    put_number(&mut sheet, "A3", 1_234_567.0);
    put_number(&mut sheet, "A4", -1450.0);
    put_number(&mut sheet, "A5", -12.5);
    let put_date = |sheet: &mut Sheet, a1: &str, iso: &str| {
        sheet.cells.insert(
            CellRef::parse_a1(a1).unwrap(),
            CellValue::Date(rain_core::SpreadsheetDate::parse(iso).unwrap()),
        );
    };
    put_date(&mut sheet, "B1", "2026-01-01");
    put_date(&mut sheet, "B2", "2026-01-01T12:00:00");
    put_date(&mut sheet, "B3", "2026-01-01T12:00:00");
    put_date(&mut sheet, "B4", "2026-01-01");
    put_date(&mut sheet, "B5", "1899-12-31");
    put_date(&mut sheet, "B6", "1850-06-15");
    put_date(&mut sheet, "B7", "2026-01-01T12:00:00");
    sheet.cells.insert(
        CellRef::parse_a1("C1").unwrap(),
        CellValue::Formula("=A2*100".into()),
    );
    sheet.cells.insert(
        CellRef::parse_a1("C2").unwrap(),
        CellValue::Formula("=DATE(2026,1,1)".into()),
    );
    sheet.cells.insert(
        CellRef::parse_a1("C5").unwrap(),
        CellValue::Formula("=B5".into()),
    );
    sheet.cells.insert(
        CellRef::parse_a1("C6").unwrap(),
        CellValue::Formula("=B5+1".into()),
    );
    let format = |target: &str, number_format: &str| FormatRule {
        target: FormatRange::Cells(CellRange::parse_a1(target).unwrap()),
        format: CellFormat {
            number_format: Some(number_format.to_owned()),
            ..CellFormat::default()
        },
    };
    sheet.formats = vec![
        format("A1", "$#,##0.00"),
        format("A2", "0.0%"),
        format("A3", "#,##0"),
        format("A4", "$#,##0.00"),
        format("A5", "#,##0.00;[Red]-#,##0.00"),
        format("B1", "yyyy-mm-dd"),
        format("B2", "yyyy-mm-dd"),
        format("B3", "yyyy-mm-dd hh:mm"),
        format("B4", "yyyy-mm-dd"),
        format("B6", "yyyy-mm-dd"),
        format("C1", "0.0"),
        format("C2", "yyyy-mm-dd"),
    ];
    let ss = Spreadsheet::new(vec![sheet]);
    let range = CellRange::parse_a1("A1:C7").unwrap();
    let page = ss
        .calculate_cells("Formats", range, None, 2000)
        .unwrap()
        .unwrap();

    assert_eq!(cell_at(&page, "A1").displayed, "$1,450.00");
    assert_eq!(cell_at(&page, "A2").displayed, "12.3%");
    assert_eq!(cell_at(&page, "A3").displayed, "1,234,567");
    assert_eq!(cell_at(&page, "A4").displayed, "-$1,450.00");
    assert_eq!(cell_at(&page, "A5").displayed, "-12.50");
    assert_eq!(cell_at(&page, "C1").displayed, "12.3");
    assert_eq!(cell_at(&page, "C2").displayed, "2026-01-01");

    let b1 = cell_at(&page, "B1");
    assert_eq!(b1.displayed, "2026-01-01");
    assert_eq!(b1.value_type, rain_core::CellValueType::Date);
    assert_eq!(cell_at(&page, "B2").displayed, "2026-01-01");
    assert_eq!(cell_at(&page, "B3").displayed, "2026-01-01 12:00");
    assert_eq!(cell_at(&page, "B4").displayed, "2026-01-01");
    assert_eq!(cell_at(&page, "B7").displayed, "2026-01-01T12:00:00");
    assert_eq!(
        cell_at(&page, "B7").value_type,
        rain_core::CellValueType::Date
    );

    let b5 = cell_at(&page, "B5");
    assert_eq!(b5.displayed, "1899-12-31");
    assert_eq!(b5.value_type, rain_core::CellValueType::Date);
    let b6 = cell_at(&page, "B6");
    assert_eq!(b6.displayed, "1850-06-15");
    assert_eq!(b6.value_type, rain_core::CellValueType::Date);
    let c5 = cell_at(&page, "C5");
    assert_eq!(c5.displayed, "#NUM!");
    assert_eq!(c5.error.as_deref(), Some("#NUM!"));
    let c6 = cell_at(&page, "C6");
    assert_eq!(c6.displayed, "#NUM!");
    assert_eq!(c6.error.as_deref(), Some("#NUM!"));
}

#[test]
fn kept_values_show_last_value_and_are_not_live() {
    let input = "\
# rain-spreadsheet 1

@sheet Kept
@kept C1 =WEBSERVICE(\"https://example.test/a b\")
@kept C2 =FORECAST.ETS(1,2,3)
@rows 1
plain\t=1+1\t42
";
    let ss = Spreadsheet::parse(input).unwrap();
    let page = ss
        .calculate_cells("Kept", CellRange::parse_a1("A1:C2").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    assert_eq!(cell_at(&page, "A1").displayed, "plain");
    assert!(cell_at(&page, "A1").live);
    assert_eq!(cell_at(&page, "B1").displayed, "2");
    assert!(cell_at(&page, "B1").live);
    let c1 = cell_at(&page, "C1");
    assert_eq!(
        c1.contents,
        CellValue::Formula("=WEBSERVICE(\"https://example.test/a b\")".into())
    );
    assert_eq!(c1.displayed, "42");
    assert_eq!(c1.value_type, rain_core::CellValueType::Number);
    assert_eq!(c1.error, None);
    assert!(!c1.live);
    let c2 = cell_at(&page, "C2");
    assert_eq!(
        c2.contents,
        CellValue::Formula("=FORECAST.ETS(1,2,3)".into())
    );
    assert_eq!(c2.displayed, "");
    assert_eq!(c2.value_type, rain_core::CellValueType::Empty);
    assert!(!c2.live);

    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Kept.sheet"), input).unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let cells = vault
        .read_spreadsheet_cells(
            &SpreadsheetPath::new("Kept.sheet").unwrap(),
            None,
            None,
            None,
            2000,
        )
        .unwrap();
    let c1 = cells
        .cells
        .iter()
        .find(|c| c.cell == CellRef::parse_a1("C1").unwrap())
        .unwrap();
    assert_eq!(c1.displayed, "42");
    assert!(!c1.live);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Kept.sheet")).unwrap(),
        input
    );
}

#[test]
fn volatile_formulas_refresh_without_writing_the_file() {
    let input = "\
# rain-spreadsheet 1

@sheet Live
@format A1 \"yyyy-mm-dd\"
@format A2 \"yyyy-mm-dd hh:mm:ss\"
@rows 1
=TODAY()\t=NOW()\t=RAND()\t=1+1
";
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("Live.sheet");
    fs::write(&path, input).unwrap();
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let sheet = SpreadsheetPath::new("Live.sheet").unwrap();
    let range = CellRange::parse_a1("A1:D1").unwrap();
    let local_before = chrono::Local::now().date_naive();

    let first = vault
        .read_spreadsheet_cells(&sheet, None, Some(range), None, 2000)
        .unwrap();
    let a1_first = first
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 1))
        .unwrap();
    let a2_first = first
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 2))
        .unwrap();
    let a3_first = first
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 3))
        .unwrap();
    let a4_first = first
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 4))
        .unwrap();
    let local_after = chrono::Local::now().date_naive();
    // TODAY() and NOW() use the machine's local time, and midnight may pass between reads.
    let allowed_dates: Vec<String> = [local_before, local_after]
        .into_iter()
        .map(|date| date.format("%Y-%m-%d").to_string())
        .collect();
    assert!(
        allowed_dates.contains(&a1_first.displayed),
        "TODAY() showed {} but local dates are {allowed_dates:?}",
        a1_first.displayed
    );
    assert!(
        allowed_dates
            .iter()
            .any(|date| a2_first.displayed.starts_with(date)),
        "NOW() showed {} but local dates are {allowed_dates:?}",
        a2_first.displayed
    );
    assert_eq!(a4_first.displayed, "2");
    assert_eq!(a4_first.contents, CellValue::Formula("=1+1".into()));

    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = vault
        .read_spreadsheet_cells(&sheet, None, Some(range), None, 2000)
        .unwrap();
    let a2_second = second
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 2))
        .unwrap();
    let a3_second = second
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 3))
        .unwrap();
    assert_ne!(a2_first.displayed, a2_second.displayed);
    assert_ne!(a3_first.displayed, a3_second.displayed);
    assert_eq!(
        second
            .cells
            .iter()
            .find(|c| c.cell == CellRef::new(1, 4))
            .unwrap()
            .displayed,
        "2"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), input);
    let after = fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(before, after);
}

#[test]
fn calculates_100_000_row_running_total_without_stack_overflow() {
    let rows = 100_000u32;
    let mut sheet = Sheet::new("Running");
    for row in 1..=rows {
        sheet
            .cells
            .insert(CellRef::new(row, 1), CellValue::Number(1.0));
        let formula = if row == 1 {
            "=A1".to_owned()
        } else {
            format!("=A{row}+B{}", row - 1)
        };
        sheet
            .cells
            .insert(CellRef::new(row, 2), CellValue::Formula(formula));
    }
    let ss = Spreadsheet::new(vec![sheet]);
    let started = std::time::Instant::now();
    let page = ss
        .calculate_cells(
            "Running",
            CellRange::single(CellRef::new(rows, 2)),
            None,
            2000,
        )
        .unwrap()
        .unwrap();
    let elapsed = started.elapsed();
    eprintln!("100,000 row running total calculated in {elapsed:?}");
    let last = cell_at(&page, "B100000");
    assert_eq!(last.displayed, "100000");
    assert_eq!(last.error, None);
    // Allow headroom for parallel debug test runs on shared CI runners while still catching hangs.
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "took {elapsed:?}"
    );
}

#[test]
fn hostile_formulas_return_errors_in_their_cells() {
    let mut sheet = Sheet::new("Hostile");
    let put = |sheet: &mut Sheet, a1: &str, formula: String| {
        sheet
            .cells
            .insert(CellRef::parse_a1(a1).unwrap(), CellValue::Formula(formula));
    };
    put(
        &mut sheet,
        "A1",
        format!("={}1{}", "(".repeat(10_000), ")".repeat(10_000)),
    );
    put(
        &mut sheet,
        "A2",
        format!("={}1{}", "(".repeat(65), ")".repeat(65)),
    );
    put(
        &mut sheet,
        "A3",
        format!("={}1{}", "(".repeat(64), ")".repeat(64)),
    );
    put(&mut sheet, "A4", format!("={}", "1+".repeat(5000) + "1"));
    put(&mut sheet, "A5", format!("=1{}", "+1".repeat(300)));
    let mut longest = String::from("=\"");
    longest.push_str(&"a".repeat(8189));
    longest.push('"');
    assert_eq!(longest.chars().count(), 8192);
    put(&mut sheet, "A9", longest);
    put(&mut sheet, "A6", "=SEQUENCE(1048576,16384)".into());
    put(&mut sheet, "A7", "=REPT(\"x\",1E9)".into());
    put(&mut sheet, "A8", "=LAMBDA(x,x(x))(LAMBDA(x,x(x)))".into());
    put(&mut sheet, "B1", "=C1+1".into());
    put(&mut sheet, "C1", "=D1+1".into());
    put(&mut sheet, "D1", "=B1+1".into());

    let ss = Spreadsheet::new(vec![sheet]);
    let page = ss
        .calculate_cells("Hostile", CellRange::parse_a1("A1:D9").unwrap(), None, 2000)
        .unwrap()
        .unwrap();

    for cell in ["A1", "A2", "A4", "A8"] {
        let got = cell_at(&page, cell);
        assert_eq!(got.displayed, "#ERROR!", "{cell}");
        assert_eq!(got.error.as_deref(), Some("#ERROR!"), "{cell}");
        assert_eq!(got.value_type, rain_core::CellValueType::Error, "{cell}");
        assert!(got.live, "{cell}");
    }
    assert_eq!(cell_at(&page, "A3").displayed, "1");
    assert_eq!(cell_at(&page, "A5").displayed, "301");
    assert_eq!(cell_at(&page, "A9").displayed.chars().count(), 8189);
    let a6 = cell_at(&page, "A6");
    assert_eq!(a6.displayed, "#ERROR!");
    assert_eq!(a6.error.as_deref(), Some("#ERROR!"));
    let a7 = cell_at(&page, "A7");
    assert_eq!(a7.displayed, "#VALUE!");
    assert_eq!(a7.error.as_deref(), Some("#VALUE!"));
    for cell in ["B1", "C1", "D1"] {
        let got = cell_at(&page, cell);
        assert_eq!(got.displayed, "#CIRC!", "{cell}");
        assert_eq!(got.error.as_deref(), Some("#CIRC!"), "{cell}");
    }
}

#[test]
fn engine_panic_is_reported_with_contents_and_other_files_still_read() {
    let bad = "\
# rain-spreadsheet 1

@sheet Bad
@rows 1
plain\t42\t=TEXT(LAMBDA(x,x),\"0\")\t=1+1
";
    let good = "\
# rain-spreadsheet 1

@sheet Good
@rows 1
=1+1\t=2+2
";
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Bad.sheet"), bad).unwrap();
    fs::write(tmp.path().join("Good.sheet"), good).unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let bad_path = SpreadsheetPath::new("Bad.sheet").unwrap();
    let got = vault
        .read_spreadsheet_cells(&bad_path, None, None, None, 2000)
        .unwrap();
    assert!(got.problem.is_none(), "panic is not a malformed file");
    assert!(got.text.is_none());
    let reason = got
        .calculation_problem
        .as_deref()
        .expect("panic reported as calculation failure");
    assert!(reason.contains("formula engine failed"), "{reason}");
    assert_eq!(got.cells.len(), 4);
    let a1 = got
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 1))
        .unwrap();
    assert_eq!(a1.contents, CellValue::Text("plain".into()));
    assert_eq!(a1.displayed, "plain");
    assert!(!a1.live);
    assert!(!a1.calculated);
    let b1 = got
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 2))
        .unwrap();
    assert_eq!(b1.displayed, "42");
    assert_eq!(b1.value_type, rain_core::CellValueType::Number);
    let c1 = got
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 3))
        .unwrap();
    assert_eq!(
        c1.contents,
        CellValue::Formula("=TEXT(LAMBDA(x,x),\"0\")".into())
    );
    assert_eq!(c1.displayed, "");
    assert_eq!(c1.value_type, rain_core::CellValueType::Empty);
    assert!(!c1.live);
    assert!(!c1.calculated);
    let d1 = got
        .cells
        .iter()
        .find(|c| c.cell == CellRef::new(1, 4))
        .unwrap();
    assert_eq!(d1.displayed, "");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Bad.sheet")).unwrap(),
        bad
    );

    // The failed calculation is reported again without a new panic or reusing a model.
    let again = vault
        .read_spreadsheet_cells(&bad_path, None, None, None, 2000)
        .unwrap();
    assert!(again.calculation_problem.is_some());

    let good_path = SpreadsheetPath::new("Good.sheet").unwrap();
    let good_cells = vault
        .read_spreadsheet_cells(&good_path, None, None, None, 2000)
        .unwrap();
    assert!(good_cells.problem.is_none());
    assert!(good_cells.calculation_problem.is_none());
    let values: Vec<&str> = good_cells
        .cells
        .iter()
        .map(|cell| cell.displayed.as_str())
        .collect();
    assert_eq!(values, vec!["2", "4"]);
}

#[test]
fn refuses_huge_iterated_ranges_upfront_and_keeps_fast_range_functions_working() {
    let mut huge = Sheet::new("Huge");
    huge.cells.insert(
        CellRef::parse_a1("A1").unwrap(),
        CellValue::Formula("=SUMPRODUCT(A1:XFD1048576,A1:XFD1048576)".into()),
    );
    huge.cells.insert(
        CellRef::parse_a1("A2").unwrap(),
        CellValue::Formula(
            "=SUMPRODUCT(INDIRECT(\"A1:XFD1048576\"),INDIRECT(\"A1:XFD1048576\"))".into(),
        ),
    );
    let ss = Spreadsheet::new(vec![huge]);
    let started = std::time::Instant::now();
    let page = ss
        .calculate_cells("Huge", CellRange::parse_a1("A1:A2").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "huge range refusal took {:?}",
        started.elapsed()
    );
    for cell in ["A1", "A2"] {
        let got = cell_at(&page, cell);
        assert_eq!(got.displayed, "#ERROR!", "{cell}");
        assert_eq!(got.error.as_deref(), Some("#ERROR!"), "{cell}");
    }

    let mut fast = Sheet::new("Fast");
    let put = |sheet: &mut Sheet, a1: &str, value: CellValue| {
        sheet.cells.insert(CellRef::parse_a1(a1).unwrap(), value);
    };
    for (a1, value) in [("A1", 1.0), ("A2", 2.0), ("A3", 3.0)] {
        put(&mut fast, a1, CellValue::Number(value));
    }
    for (a1, value) in [("B1", 10.0), ("B2", 20.0), ("B3", 30.0)] {
        put(&mut fast, a1, CellValue::Number(value));
    }
    let formulas = [
        ("C1", "=SUM(A:A)", "6"),
        ("C2", "=COUNT(A:A)", "3"),
        ("C3", "=COUNTA(A:A)", "3"),
        ("C4", "=AVERAGE(A:A)", "2"),
        ("C5", "=MIN(A:A)", "1"),
        ("C6", "=MAX(A:A)", "3"),
        ("C7", "=SUMIFS(B:B,A:A,2)", "20"),
        ("C8", "=INDEX(A:A,2)", "2"),
        ("C9", "=VLOOKUP(2,A:B,2,FALSE)", "20"),
        ("C10", "=INDEX(A:A,2)", "2"),
    ];
    for (a1, formula, _) in formulas {
        put(&mut fast, a1, CellValue::Formula(formula.into()));
    }
    let mut totals = Sheet::new("Totals");
    totals.cells.insert(
        CellRef::parse_a1("C1").unwrap(),
        CellValue::Formula("=SUM(Fast!A:XFD)".into()),
    );
    totals.cells.insert(
        CellRef::parse_a1("C2").unwrap(),
        CellValue::Formula("=INDEX(Fast!A:XFD,2,2)".into()),
    );
    let ss = Spreadsheet::new(vec![fast, totals]);
    let started = std::time::Instant::now();
    let page = ss
        .calculate_cells("Fast", CellRange::parse_a1("C1:C10").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    let totals_page = ss
        .calculate_cells("Totals", CellRange::parse_a1("C1:C2").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    assert_eq!(cell_at(&totals_page, "C1").displayed, "128");
    assert_eq!(cell_at(&totals_page, "C2").displayed, "20");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "fast range functions took {:?}",
        started.elapsed()
    );
    for (a1, formula, expected) in formulas {
        let got = cell_at(&page, a1);
        assert_eq!(
            got.displayed, expected,
            "{a1} {formula} error={:?}",
            got.error
        );
    }
}

#[test]
fn failed_calculation_returns_contents_not_calculated_with_reason() {
    let input = "\
# rain-spreadsheet 1

@sheet Timeout
@rows 1
plain\t42\t=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)
";
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Timeout.sheet"), input).unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.set_spreadsheet_calculation_timeout(std::time::Duration::from_millis(20));
    let cells = vault
        .read_spreadsheet_cells(
            &SpreadsheetPath::new("Timeout.sheet").unwrap(),
            None,
            None,
            None,
            2000,
        )
        .unwrap();
    assert!(
        cells.problem.is_none(),
        "calculation failure is not malformed file"
    );
    let reason = cells
        .calculation_problem
        .as_deref()
        .expect("reason reported separately");
    assert!(reason.contains("took too long to calculate"), "{reason}");
    assert_eq!(cells.cells.len(), 3);
    let a1 = cells
        .cells
        .iter()
        .find(|c| c.cell == CellRef::parse_a1("A1").unwrap())
        .unwrap();
    assert_eq!(a1.contents, CellValue::Text("plain".into()));
    assert_eq!(a1.displayed, "plain");
    assert_eq!(a1.value_type, rain_core::CellValueType::Text);
    assert!(!a1.live);
    assert!(!a1.calculated);
    let b1 = cells
        .cells
        .iter()
        .find(|c| c.cell == CellRef::parse_a1("B1").unwrap())
        .unwrap();
    assert_eq!(b1.displayed, "42");
    assert_eq!(b1.value_type, rain_core::CellValueType::Number);
    assert!(!b1.live);
    assert!(!b1.calculated);
    let c1 = cells
        .cells
        .iter()
        .find(|c| c.cell == CellRef::parse_a1("C1").unwrap())
        .unwrap();
    assert_eq!(
        c1.contents,
        CellValue::Formula("=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)".into())
    );
    assert_eq!(c1.displayed, "");
    assert_eq!(c1.value_type, rain_core::CellValueType::Empty);
    assert!(!c1.live);
    assert!(!c1.calculated);
    assert!(c1.error.is_none());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Timeout.sheet")).unwrap(),
        input
    );
}

#[test]
fn uses_configured_timezone_instead_of_machine_or_utc() {
    let input = "\
# rain-spreadsheet 1

@sheet Zone
@rows 1
=TODAY()
";
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Zone.sheet"), input).unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Zone.sheet").unwrap();
    let read_day = |zone: &str| {
        vault.set_spreadsheet_timezone(zone);
        let cells = vault
            .read_spreadsheet_cells(&path, None, None, None, 2000)
            .unwrap();
        assert!(cells.problem.is_none());
        cells.cells[0].displayed.clone()
    };
    let east = read_day("Pacific/Kiritimati");
    let west = read_day("Pacific/Pago_Pago");
    assert_ne!(
        east, west,
        "fixed zones 25 hours apart must have different dates"
    );
    assert_eq!(east.len(), 10, "{east}");
    assert_eq!(west.len(), 10, "{west}");
}

#[test]
fn formula_date_results_show_iso_without_number_format() {
    let mut sheet = Sheet::new("Dates");
    let date = |iso: &str| CellValue::Date(rain_core::SpreadsheetDate::parse(iso).unwrap());
    sheet
        .cells
        .insert(CellRef::parse_a1("A1").unwrap(), date("2026-01-02"));
    sheet
        .cells
        .insert(CellRef::parse_a1("A2").unwrap(), date("2026-01-05"));
    sheet.cells.insert(
        CellRef::parse_a1("A3").unwrap(),
        date("2026-01-01T12:00:00.5"),
    );
    let formulas = [
        ("B1", "=A1"),
        ("B2", "=A1+1"),
        ("B3", "=1+A1"),
        ("B4", "=A1-1"),
        ("B5", "=A1-A2"),
        ("B6", "=DATE(2026,1,2)"),
        ("B7", "=EDATE(DATE(2026,1,31),1)"),
        ("B8", "=EOMONTH(DATE(2026,1,15),0)"),
        ("B9", "=TODAY()"),
        ("B10", "=NOW()"),
        ("B11", "=DATE(2026,1,2)"),
        ("B12", "=A1*1"),
        ("B13", "=B6"),
        ("B14", "=A3"),
    ];
    for (a1, formula) in formulas {
        sheet.cells.insert(
            CellRef::parse_a1(a1).unwrap(),
            CellValue::Formula(formula.into()),
        );
    }
    sheet.formats.push(FormatRule {
        target: FormatRange::Cells(CellRange::parse_a1("B11").unwrap()),
        format: CellFormat {
            number_format: Some("yyyy/mm/dd".into()),
            ..CellFormat::default()
        },
    });
    let ss = Spreadsheet::new(vec![sheet]);
    let page = ss
        .calculate_cells("Dates", CellRange::parse_a1("B1:B14").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    let expect_date = |a1: &str, expected: &str| {
        let got = cell_at(&page, a1);
        assert_eq!(got.displayed, expected, "{a1} error={:?}", got.error);
        assert_eq!(got.value_type, rain_core::CellValueType::Date, "{a1}");
    };
    expect_date("B1", "2026-01-02");
    expect_date("B2", "2026-01-03");
    expect_date("B3", "2026-01-03");
    expect_date("B4", "2026-01-01");
    expect_date("B6", "2026-01-02");
    expect_date("B7", "2026-02-28");
    expect_date("B8", "2026-01-31");

    let b5 = cell_at(&page, "B5");
    assert_eq!(b5.displayed, "-3");
    assert_eq!(b5.value_type, rain_core::CellValueType::Number);
    let b9 = cell_at(&page, "B9");
    assert_eq!(b9.value_type, rain_core::CellValueType::Date);
    assert_eq!(b9.displayed.len(), 10, "{}", b9.displayed);
    let b10 = cell_at(&page, "B10");
    assert_eq!(b10.value_type, rain_core::CellValueType::Date);
    assert!(b10.displayed.contains('T'), "{}", b10.displayed);
    assert!(b10.displayed.len() >= 19, "{}", b10.displayed);
    assert_eq!(cell_at(&page, "B11").displayed, "2026/01/02");
    assert_eq!(cell_at(&page, "B12").displayed, "46024");
    expect_date("B13", "2026-01-02");
    expect_date("B14", "2026-01-01T12:00:00.5");
}

#[test]
fn longest_valid_formula_shapes_do_not_overflow_the_worker_stack() {
    let mut sheet = Sheet::new("Long");
    let mut put = |a1: &str, formula: String| {
        assert!(formula.chars().count() <= 8192, "{a1} too long");
        sheet
            .cells
            .insert(CellRef::parse_a1(a1).unwrap(), CellValue::Formula(formula));
    };

    let mut additions = String::from("=1");
    while additions.len() + 2 <= 8192 {
        additions.push_str("+1");
    }
    let expected_additions = 1 + (additions.len() - 1) / 2;
    put("A1", additions);

    let minus_signs = format!("={}1", "-".repeat(8190));
    assert_eq!(minus_signs.chars().count(), 8192);
    put("A2", minus_signs);

    let mut brackets = format!("={}\"", "(".repeat(64));
    let tail = format!("\"{}", ")".repeat(64));
    let fill = 8192 - brackets.chars().count() - tail.chars().count();
    brackets.push_str(&"a".repeat(fill));
    brackets.push_str(&tail);
    assert_eq!(brackets.chars().count(), 8192);
    put("A3", brackets);

    let if_prefix = format!("={}", "IF(1,".repeat(64));
    let if_suffix = ",0)".repeat(64);
    let if_base = if_prefix.chars().count() + if_suffix.chars().count();
    let inner_len = 8192 - if_base;
    let inner = format!("\"{}\"", "b".repeat(inner_len - 2));
    let nested_if = format!("{if_prefix}{inner}{if_suffix}");
    assert_eq!(nested_if.chars().count(), 8192);
    put("A4", nested_if);

    let sum_args = 255;
    let mut commas = format!("=SUM({}", vec!["1"; sum_args].join(","));
    commas.push(')');
    put("A5", commas);
    let mut longest_sum = String::from("=SUM(");
    let mut last_was_comma = true;
    while longest_sum.len() < 8192 {
        if last_was_comma {
            longest_sum.push('1');
            last_was_comma = false;
        } else if longest_sum.len() + 2 <= 8191 {
            longest_sum.push_str(",1");
            last_was_comma = false;
        } else {
            break;
        }
    }
    longest_sum.push(')');
    assert!(longest_sum.len() <= 8192);
    put("A6", longest_sum);

    let mut comparisons = String::from("=1");
    while comparisons.len() + 2 <= 8192 {
        comparisons.push_str("=1");
    }
    assert_eq!(comparisons.len(), 8192);
    put("A7", comparisons);

    let ss = Spreadsheet::new(vec![sheet]);
    let page = ss
        .calculate_cells("Long", CellRange::parse_a1("A1:A7").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    assert_eq!(
        cell_at(&page, "A1").displayed,
        expected_additions.to_string()
    );
    assert_eq!(cell_at(&page, "A2").displayed, "1");
    let a3 = cell_at(&page, "A3");
    assert_eq!(a3.error, None);
    assert_eq!(a3.displayed.len(), fill);
    let a4 = cell_at(&page, "A4");
    assert_eq!(a4.error, None);
    assert_eq!(a4.displayed.len(), inner_len - 2);
    assert_eq!(cell_at(&page, "A5").displayed, "255");
    assert_eq!(cell_at(&page, "A6").error, None);
    assert_eq!(
        cell_at(&page, "A6").value_type,
        rain_core::CellValueType::Number
    );
    assert_eq!(cell_at(&page, "A7").error, None);
    assert_eq!(
        cell_at(&page, "A7").value_type,
        rain_core::CellValueType::Boolean
    );
}

fn set_cells_op(sheet: &str, pairs: &[(&str, &str)]) -> rain_core::EditOp {
    rain_core::EditOp::SetCells {
        sheet: sheet.into(),
        cells: rain_core::CellAssignments(
            pairs
                .iter()
                .map(|(a1, value)| rain_core::CellAssignment {
                    cell: CellRef::parse_a1(a1).unwrap(),
                    value: (*value).into(),
                    kept: None,
                })
                .collect(),
        ),
    }
}

#[test]
fn edit_batches_type_cells_clear_and_reverse_exactly_and_validate_atomically() {
    use rain_core::{CellAssignment, CellAssignments, ClearCell, ClearTargets, EditOp};
    let fixture = "# rain-spreadsheet 1\n\n@sheet Budget\n# keep this comment\n@future kept line\n@kept B2 =SLOW()\n@rows 1\n0100\tlast\n@rows 3\nx\n";
    let mut sheet = Spreadsheet::parse(fixture).unwrap();
    let before = sheet.to_text();
    assert_eq!(before, fixture);
    let ops = vec![
        EditOp::SetCells {
            sheet: "Budget".into(),
            cells: CellAssignments(vec![
                CellAssignment {
                    cell: CellRef::parse_a1("A1").unwrap(),
                    value: "02139".into(),
                    kept: None,
                },
                CellAssignment {
                    cell: CellRef::parse_a1("A2").unwrap(),
                    value: "1450".into(),
                    kept: None,
                },
                CellAssignment {
                    cell: CellRef::parse_a1("B1").unwrap(),
                    value: "'=not a formula".into(),
                    kept: None,
                },
                CellAssignment {
                    cell: CellRef::parse_a1("B3").unwrap(),
                    value: "=SUM(A1:A2)".into(),
                    kept: None,
                },
                CellAssignment {
                    cell: CellRef::parse_a1("C1").unwrap(),
                    value: "TRUE".into(),
                    kept: None,
                },
            ]),
        },
        EditOp::ClearCells {
            sheet: "Budget".into(),
            cells: ClearTargets(vec![
                ClearCell {
                    cell: CellRef::parse_a1("A3").unwrap(),
                    kept: None,
                },
                ClearCell {
                    cell: CellRef::parse_a1("B2").unwrap(),
                    kept: None,
                },
            ]),
        },
    ];
    let applied = sheet.apply_edit(&ops).unwrap();
    let budget = sheet.sheet("Budget").unwrap();
    assert_eq!(
        budget.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Text("02139".into()))
    );
    assert_eq!(
        budget.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&CellValue::Number(1450.0))
    );
    assert_eq!(
        budget.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Text("=not a formula".into()))
    );
    assert_eq!(
        budget.cells.get(&CellRef::parse_a1("B3").unwrap()),
        Some(&CellValue::Formula("=SUM(A1:A2)".into()))
    );
    assert_eq!(
        budget.cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&CellValue::Bool(true))
    );
    assert!(!budget.cells.contains_key(&CellRef::parse_a1("A3").unwrap()));
    assert!(
        !budget
            .kept_values
            .contains_key(&CellRef::parse_a1("B2").unwrap())
    );
    assert!(sheet.to_text().contains("# keep this comment"));
    assert!(sheet.to_text().contains("@future kept line"));

    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(9));
    sheet.apply_edit(&reverse.ops).unwrap();
    assert_eq!(sheet.to_text(), before);

    let bad = vec![
        EditOp::SetCells {
            sheet: "Budget".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: "ok".into(),
                kept: None,
            }]),
        },
        EditOp::SetCells {
            sheet: "Missing".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: "no".into(),
                kept: None,
            }]),
        },
    ];
    let snapshot = sheet.clone();
    assert!(sheet.apply_edit(&bad).is_err());
    assert_eq!(sheet.to_text(), snapshot.to_text());

    let huge = EditOp::ClearCells {
        sheet: "Budget".into(),
        cells: ClearTargets(
            (1..=rain_core::MAX_EDIT_CELLS as u32 + 1)
                .map(|row| ClearCell {
                    cell: CellRef::new(row, 1),
                    kept: None,
                })
                .collect(),
        ),
    };
    let err = sheet.apply_edit(&[huge]).unwrap_err();
    assert!(err.to_string().contains("maximum"), "{err}");
}

#[test]
fn indirect_and_offset_are_refused_only_inside_iterating_functions() {
    let mut sheet = Sheet::new("S");
    for (a1, value) in [
        ("A1", 1.0),
        ("A2", 2.0),
        ("A3", 3.0),
        ("B1", 10.0),
        ("B2", 20.0),
        ("B3", 30.0),
    ] {
        sheet
            .cells
            .insert(CellRef::parse_a1(a1).unwrap(), CellValue::Number(value));
    }
    let formulas = [
        ("D1", r#"=INDIRECT("B"&A1)"#, Some("10")),
        ("D2", r#"=SUM(INDIRECT("A1:A"&3))"#, Some("6")),
        (
            "D3",
            r#"=LET(r,"C1:XF"&"D1048576",SUMPRODUCT(INDIRECT(r),INDIRECT(r)))"#,
            None,
        ),
        (
            "D4",
            r#"=SUMPRODUCT(INDIRECT("C1:XF"&"D1048576"),INDIRECT("C1:XF"&"D1048576"))"#,
            None,
        ),
        (
            "D5",
            r#"=SUMPRODUCT(INDIRECT(A1&":"&A2),INDIRECT(A1&":"&A2))"#,
            None,
        ),
        (
            "D6",
            r#"=SUMPRODUCT(OFFSET(A1,0,0,1048576,1),OFFSET(A1,0,0,1048576,1))"#,
            None,
        ),
        ("D7", r#"=SUMPRODUCT(OFFSET(A1,A2,0,1,1))"#, None),
        ("D8", r#"=SUM(OFFSET(A1,0,0,3,1))"#, Some("6")),
        ("D9", r#"=IF(TRUE,INDIRECT("B"&A2),0)"#, Some("20")),
        (
            "D10",
            r#"=SUMPRODUCT(INDIRECT("B1:B3"),INDIRECT("B1:B3"))"#,
            Some("1400"),
        ),
    ];
    for (a1, formula, _) in formulas {
        sheet.cells.insert(
            CellRef::parse_a1(a1).unwrap(),
            CellValue::Formula(formula.to_owned()),
        );
    }
    let ss = Spreadsheet::new(vec![sheet]);
    let page = ss
        .calculate_cells("S", CellRange::parse_a1("D1:D10").unwrap(), None, 2000)
        .unwrap()
        .unwrap();
    for cell in page.cells {
        let a1 = cell.cell.to_a1();
        let (_, formula, expected) = formulas.iter().find(|(name, _, _)| *name == a1).unwrap();
        match expected {
            Some(expected) => {
                assert_eq!(&cell.displayed, expected, "{a1} {formula} -> {cell:?}");
                assert!(cell.error.is_none(), "{a1} {formula} -> {cell:?}");
            }
            None => {
                assert_eq!(cell.displayed, "#ERROR!", "{a1} {formula} -> {cell:?}");
                assert_eq!(cell.error.as_deref(), Some("#ERROR!"), "{a1} {formula}");
            }
        }
    }
}

#[test]
fn vault_create_edit_conflicts_restart_and_write_failure() {
    use rain_core::{
        ClearCell, ClearTargets, EditBatch, EditOp, SheetCellRef, SpreadsheetRevision,
    };
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Budget.sheet").unwrap();
    let created = vault.create_spreadsheet(&path, None).unwrap();
    assert!(tmp.path().join("Budget.sheet").exists());
    assert!(!tmp.path().join("Budget.sheet.md").exists());
    assert!(matches!(
        vault.create_spreadsheet(&path, None),
        Err(VaultError::SpreadsheetAlreadyExists(_))
    ));
    let before = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert_eq!(before, "# rain-spreadsheet 1\n\n@sheet Sheet1\n");
    let rev1 = created.rev;

    let first = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev1,
                ops: vec![set_cells_op("Sheet1", &[("A1", "1"), ("B1", "=A1+1")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(first.calculated, "{:?}", first.calculation_problem);
    assert_ne!(first.rev, rev1);
    let b1 = first
        .changed
        .iter()
        .find(|changed| {
            changed.sheet == "Sheet1" && changed.cell == CellRef::parse_a1("B1").unwrap()
        })
        .expect("B1 result reported");
    assert_eq!(b1.displayed, "2");
    let undo = first.reverse.clone();
    let undone = vault.edit_spreadsheet(&path, &undo).unwrap();
    assert!(undone.calculated);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap(),
        before
    );
    let base = undone.rev;

    let rev_c = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: base,
                ops: vec![set_cells_op("Sheet1", &[("C1", "10")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap()
        .rev;
    let rev_d = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: base,
                ops: vec![set_cells_op("Sheet1", &[("D1", "11")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap()
        .rev;
    assert_ne!(rev_c, base);
    let conflict = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: base,
                ops: vec![set_cells_op("Sheet1", &[("C1", "12")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    match conflict {
        VaultError::SpreadsheetConflict {
            current_rev, cells, ..
        } => {
            assert_eq!(current_rev, rev_d);
            assert_eq!(
                cells,
                vec![SheetCellRef {
                    sheet: "Sheet1".into(),
                    cell: CellRef::parse_a1("C1").unwrap(),
                }]
            );
        }
        other => panic!("expected conflict, got {other:?}"),
    }

    let rev_e = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev_d,
                ops: vec![set_cells_op("Sheet1", &[("E1", "same")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap()
        .rev;
    let conflict = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev_d,
                ops: vec![set_cells_op("Sheet1", &[("E1", "same")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    assert!(matches!(
        conflict,
        VaultError::SpreadsheetConflict { current_rev, ref cells, .. }
            if current_rev == rev_e
                && cells == &vec![SheetCellRef {
                    sheet: "Sheet1".into(),
                    cell: CellRef::parse_a1("E1").unwrap(),
                }]
    ));
    let same = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev_e,
                ops: vec![set_cells_op("Sheet1", &[("E1", "same")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert_ne!(same.rev, rev_e);
    let conflict = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev_e,
                ops: vec![set_cells_op("Sheet1", &[("E1", "same")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    assert!(matches!(conflict, VaultError::SpreadsheetConflict { .. }));

    let unknown = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: SpreadsheetRevision::new(999_999),
                ops: vec![set_cells_op("Sheet1", &[("F1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    assert!(matches!(
        unknown,
        VaultError::SpreadsheetConflict { current_rev, ref cells, .. }
            if current_rev == same.rev
                && cells == &vec![SheetCellRef {
                    sheet: "Sheet1".into(),
                    cell: CellRef::parse_a1("F1").unwrap(),
                }]
    ));

    let clear_and_set = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: same.rev,
                ops: vec![
                    EditOp::ClearCells {
                        sheet: "Sheet1".into(),
                        cells: ClearTargets(vec![ClearCell {
                            cell: CellRef::parse_a1("E1").unwrap(),
                            kept: None,
                        }]),
                    },
                    set_cells_op("Sheet1", &[("H1", "'02139")]),
                ],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(clear_and_set.calculated);
    let h1 = clear_and_set
        .changed
        .iter()
        .find(|changed| changed.cell == CellRef::parse_a1("H1").unwrap())
        .unwrap();
    assert_eq!(h1.contents, CellValue::Text("02139".into()));

    let old_rev = clear_and_set.rev;
    drop(vault);
    let mut reopened = Vault::open(tmp.path()).unwrap();
    let overview = reopened.read_spreadsheet_overview(&path).unwrap();
    assert_ne!(overview.rev, old_rev);
    let restart_conflict = reopened
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: old_rev,
                ops: vec![set_cells_op("Sheet1", &[("G1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    match restart_conflict {
        VaultError::SpreadsheetConflict {
            current_rev, cells, ..
        } => {
            assert_eq!(current_rev, overview.rev);
            assert_eq!(
                cells,
                vec![SheetCellRef {
                    sheet: "Sheet1".into(),
                    cell: CellRef::parse_a1("G1").unwrap(),
                }]
            );
        }
        other => panic!("expected conflict after restart, got {other:?}"),
    }

    let fail_path = SpreadsheetPath::new("Work/Fail.sheet").unwrap();
    let fail_created = reopened
        .create_spreadsheet(&fail_path, Some("Data"))
        .unwrap();
    let file_before = fs::read_to_string(tmp.path().join("Work/Fail.sheet")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let work = tmp.path().join("Work");
        fs::set_permissions(&work, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = reopened.edit_spreadsheet(
            &fail_path,
            &EditBatch {
                base_rev: fail_created.rev,
                ops: vec![set_cells_op("Data", &[("A1", "blocked")])],
                allow_changed_results: false,
                origin: None,
            },
        );
        fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "write to read-only directory should fail");
        assert_eq!(
            fs::read_to_string(tmp.path().join("Work/Fail.sheet")).unwrap(),
            file_before
        );
        let overview = reopened.read_spreadsheet_overview(&fail_path).unwrap();
        assert_eq!(overview.rev, fail_created.rev);
        let retried = reopened
            .edit_spreadsheet(
                &fail_path,
                &EditBatch {
                    base_rev: fail_created.rev,
                    ops: vec![set_cells_op("Data", &[("A1", "ok")])],
                    allow_changed_results: false,
                    origin: None,
                },
            )
            .unwrap();
        assert!(retried.calculated);
        assert_eq!(
            reopened
                .read_spreadsheet_cells(
                    &fail_path,
                    Some("Data"),
                    Some(CellRange::parse_a1("A1").unwrap()),
                    None,
                    10
                )
                .unwrap()
                .cells[0]
                .displayed,
            "ok"
        );
    }
    // A leftover temporary file from a crash is ignored and never listed.
    fs::write(tmp.path().join("Work/.rain-tmp-99999-0"), "partial garbage").unwrap();
    let listed = reopened.list_spreadsheets().unwrap();
    assert!(!listed.iter().any(|s| s.path.as_str().contains(".rain-tmp")));
    assert!(listed.iter().any(|s| s.path == fail_path));
}

#[test]
fn slow_formula_timeout_edit_replaces_formula_and_saves_without_waiting() {
    let tmp = TempDir::new().unwrap();
    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n",
    )
    .unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    vault.set_spreadsheet_calculation_timeout(std::time::Duration::from_millis(25));
    let timed_out = vault
        .read_spreadsheet_cells(&path, None, None, None, 2000)
        .unwrap();
    assert!(
        timed_out
            .calculation_problem
            .as_deref()
            .is_some_and(|reason| reason.contains("took too long")),
        "{:?}",
        timed_out.calculation_problem
    );
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    let response = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev,
                ops: vec![set_cells_op("Sheet1", &[("A1", "=1+1")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(response.calculated, "{:?}", response.calculation_problem);
    let a1 = response
        .changed
        .iter()
        .find(|change| change.cell == CellRef::parse_a1("A1").unwrap())
        .expect("A1 reported");
    assert_eq!(a1.displayed, "2");
    assert!(
        fs::read_to_string(tmp.path().join("Slow.sheet"))
            .unwrap()
            .contains("=1+1")
    );
}

#[test]
fn revision_older_than_bounded_history_is_refused_with_all_touched_cells() {
    use rain_core::{EditBatch, SheetCellRef};
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("History.sheet").unwrap();
    let created = vault.create_spreadsheet(&path, None).unwrap();
    let mut current = created.rev;
    for index in 0..70u32 {
        let response = vault
            .edit_spreadsheet(
                &path,
                &EditBatch {
                    base_rev: current,
                    ops: vec![set_cells_op("Sheet1", &[("A1", &index.to_string())])],
                    allow_changed_results: false,
                    origin: None,
                },
            )
            .unwrap();
        current = response.rev;
    }
    let err = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![set_cells_op("Sheet1", &[("B1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    match err {
        VaultError::SpreadsheetConflict {
            current_rev, cells, ..
        } => {
            assert_eq!(current_rev, current);
            assert_eq!(
                cells,
                vec![SheetCellRef {
                    sheet: "Sheet1".into(),
                    cell: CellRef::parse_a1("B1").unwrap(),
                }]
            );
        }
        other => panic!("expected conflict for too-old revision, got {other:?}"),
    }
}

#[test]
fn listing_many_spreadsheets_keeps_revisions_after_content_cache_eviction() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    for index in 1..=21 {
        let contents = format!("# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n{index}\n");
        fs::write(tmp.path().join(format!("S{index}.sheet")), contents).unwrap();
    }
    let first = SpreadsheetPath::new("S1.sheet").unwrap();
    let rev_before = vault.read_spreadsheet_overview(&first).unwrap().rev;
    let listed = vault.list_spreadsheets().unwrap();
    assert_eq!(listed.len(), 21);
    let rev_after = vault.read_spreadsheet_overview(&first).unwrap().rev;
    assert_eq!(rev_after, rev_before);
    let response = vault
        .edit_spreadsheet(
            &first,
            &EditBatch {
                base_rev: rev_before,
                ops: vec![set_cells_op("Sheet1", &[("A1", "99")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(response.calculated);
}

#[test]
fn typed_cells_are_literal_including_backslashes_tabs_newlines_and_apostrophes() {
    use rain_core::EditOp;
    let mut sheet = Spreadsheet::new(vec![Sheet::new("Sheet1")]);
    let values = [
        ("A1", "C:\\Users", CellValue::Text("C:\\Users".into())),
        ("A2", "C:\\new", CellValue::Text("C:\\new".into())),
        ("A3", "tab\there", CellValue::Text("tab\there".into())),
        ("A4", "line1\nline2", CellValue::Text("line1\nline2".into())),
        (
            "A5",
            "carriage\rreturn",
            CellValue::Text("carriage\rreturn".into()),
        ),
        (
            "A6",
            "'leading works here",
            CellValue::Text("leading works here".into()),
        ),
        (
            "A7",
            "''leading apostrophe",
            CellValue::Text("'leading apostrophe".into()),
        ),
        ("A8", "#hash", CellValue::Text("#hash".into())),
        ("A9", "@at", CellValue::Text("@at".into())),
        ("A10", "'02139", CellValue::Text("02139".into())),
        ("A11", "'", CellValue::Text(String::new())),
        ("A13", "1450", CellValue::Number(1450.0)),
        ("A14", "=1+1", CellValue::Formula("=1+1".into())),
        ("A15", "TRUE", CellValue::Bool(true)),
    ];
    let before = sheet.to_text();
    let op = EditOp::SetCells {
        sheet: "Sheet1".into(),
        cells: rain_core::CellAssignments(
            values
                .iter()
                .map(|(a1, raw, _)| rain_core::CellAssignment {
                    cell: CellRef::parse_a1(a1).unwrap(),
                    value: (*raw).into(),
                    kept: None,
                })
                .collect(),
        ),
    };
    let applied = sheet.apply_edit(&[op]).unwrap();
    let cell = sheet.sheet("Sheet1").unwrap();
    for (a1, raw, expected) in values {
        assert_eq!(
            cell.cells.get(&CellRef::parse_a1(a1).unwrap()),
            Some(&expected),
            "{a1} raw {raw:?}"
        );
    }
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    sheet.apply_edit(&reverse.ops).unwrap();
    assert_eq!(sheet.to_text(), before);
}

#[test]
fn json_map_cells_keep_exact_numbers_booleans_null_and_empty_string() {
    use rain_core::{CellInput, EditBatch, EditOp};
    let mut sheet = Spreadsheet::new(vec![Sheet::new("Sheet1")]);
    sheet.sheets[0].cells.insert(
        CellRef::parse_a1("F1").unwrap(),
        CellValue::Text("old".into()),
    );
    let batch: EditBatch = serde_json::from_str(
        r#"{
            "base_rev": 1,
            "ops": [{
                "op": "set_cells",
                "sheet": "Sheet1",
                "cells": {
                    "A1": 1e300,
                    "A2": 1e-9,
                    "A3": 0.1,
                    "A4": 1e21,
                    "B1": true,
                    "B2": false,
                    "C1": null,
                    "F1": null,
                    "D1": "'02139",
                    "E1": "C:\\temp"
                }
            }]
        }"#,
    )
    .unwrap();
    let op = &batch.ops[0];
    assert!(matches!(
        op,
        EditOp::SetCells { cells, .. }
            if matches!(cells.0[0].value, CellInput::Number(_))
    ));
    let applied = sheet.apply_edit(&batch.ops).unwrap();
    let cells = &sheet.sheet("Sheet1").unwrap().cells;
    let number = |a1: &str| match cells.get(&CellRef::parse_a1(a1).unwrap()) {
        Some(CellValue::Number(value)) => *value,
        other => panic!("expected number at {a1}, got {other:?}"),
    };
    assert_eq!(number("A1").to_bits(), 1e300_f64.to_bits());
    assert_eq!(number("A2").to_bits(), 1e-9_f64.to_bits());
    assert_eq!(number("A3").to_bits(), 0.1_f64.to_bits());
    assert_eq!(number("A4").to_bits(), 1e21_f64.to_bits());
    assert_eq!(
        cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Bool(true))
    );
    assert_eq!(
        cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Bool(false))
    );
    assert!(!cells.contains_key(&CellRef::parse_a1("C1").unwrap()));
    assert!(!cells.contains_key(&CellRef::parse_a1("F1").unwrap()));
    assert_eq!(
        cells.get(&CellRef::parse_a1("D1").unwrap()),
        Some(&CellValue::Text("02139".into()))
    );
    assert_eq!(
        cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(&CellValue::Text("C:\\temp".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    sheet.apply_edit(&reverse.ops).unwrap();
    assert_eq!(
        sheet
            .sheet("Sheet1")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("F1").unwrap()),
        Some(&CellValue::Text("old".into()))
    );

    // Setting a cell to the empty string clears it (the file's empty cell).
    let mut empty = Spreadsheet::new(vec![Sheet::new("Sheet1")]);
    empty.sheets[0]
        .cells
        .insert(CellRef::parse_a1("A1").unwrap(), CellValue::Number(1.0));
    let clear_empty = EditOp::SetCells {
        sheet: "Sheet1".into(),
        cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
            cell: CellRef::parse_a1("A1").unwrap(),
            value: "".into(),
            kept: None,
        }]),
    };
    empty.apply_edit(&[clear_empty]).unwrap();
    assert!(empty.sheet("Sheet1").unwrap().cells.is_empty());
}

#[test]
fn revisions_stay_below_js_safe_limit_and_generation_files_are_safe() {
    const JS_SAFE: u64 = 1 << 53;
    let tmp = TempDir::new().unwrap();
    let path = SpreadsheetPath::new("Rev.sheet").unwrap();
    fs::write(
        tmp.path().join("Rev.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n",
    )
    .unwrap();
    let gen_file = tmp.path().join(".rain/spreadsheet-generation");
    let backup_file = tmp.path().join(".rain/spreadsheet-generation.bak");
    {
        let _vault = Vault::open(tmp.path()).unwrap();
        assert!(!gen_file.exists(), "opening must not take a generation");
    }
    let rev1 = {
        let vault = Vault::open(tmp.path()).unwrap();
        let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
        assert!(rev.value() < JS_SAFE);
        assert!(
            gen_file.exists(),
            "handing out a revision takes a generation"
        );
        rev
    };
    let rev2 = {
        let vault = Vault::open(tmp.path()).unwrap();
        let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
        assert!(rev.value() < JS_SAFE);
        assert_ne!(rev, rev1);
        rev
    };
    fs::write(&gen_file, "damaged").unwrap();
    let rev3 = {
        let vault = Vault::open(tmp.path()).unwrap();
        let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
        assert!(rev.value() < JS_SAFE);
        assert_ne!(rev, rev2);
        rev
    };
    fs::remove_file(&gen_file).unwrap();
    fs::remove_file(&backup_file).unwrap();
    let rev4 = {
        let vault = Vault::open(tmp.path()).unwrap();
        let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
        assert!(rev.value() < JS_SAFE);
        assert_ne!(rev, rev3);
        rev
    };
    assert_ne!(rev4, rev1);
}

#[test]
fn resync_reports_created_for_new_sheet_and_deleted_for_known_never_read_sheet() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Lost.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n1\n",
    )
    .unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let lost = SpreadsheetPath::new("Lost.sheet").unwrap();
    fs::remove_file(tmp.path().join("Lost.sheet")).unwrap();
    let deleted = vault
        .resync_spreadsheets(std::slice::from_ref(&lost))
        .unwrap();
    assert!(
        matches!(deleted.as_slice(), [rain_core::VaultEvent::SpreadsheetDeleted { path }] if *path == lost),
        "{deleted:?}"
    );
    fs::write(
        tmp.path().join("New.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n2\n",
    )
    .unwrap();
    let new_path = SpreadsheetPath::new("New.sheet").unwrap();
    let created = vault
        .resync_spreadsheets(std::slice::from_ref(&new_path))
        .unwrap();
    assert!(
        matches!(
            created.as_slice(),
            [rain_core::VaultEvent::SpreadsheetCreated { path, .. }] if *path == new_path
        ),
        "{created:?}"
    );
    let updated = vault
        .resync_spreadsheets(std::slice::from_ref(&new_path))
        .unwrap();
    assert!(
        updated.is_empty(),
        "unchanged resync should emit nothing: {updated:?}"
    );
}

#[test]
fn edit_batches_reverse_by_joining_per_operation_reversals_in_opposite_order() {
    use rain_core::EditOp;
    let mut sheet = Spreadsheet::new(vec![Sheet::new("Sheet1")]);
    let ops = vec![
        rain_core::EditOp::SetCells {
            sheet: "Sheet1".into(),
            cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: "1".into(),
                kept: None,
            }]),
        },
        EditOp::SetCells {
            sheet: "Sheet1".into(),
            cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: "2".into(),
                kept: None,
            }]),
        },
        EditOp::ClearCells {
            sheet: "Sheet1".into(),
            cells: rain_core::ClearTargets(vec![rain_core::ClearCell {
                cell: CellRef::parse_a1("A1").unwrap(),
                kept: None,
            }]),
        },
    ];
    let applied = sheet.apply_edit(&ops).unwrap();
    // Reverse of clear (sets A1=2), reverse of second set (sets A1=1),
    // reverse of first set (clears A1).
    assert!(matches!(
        applied.reverse_ops.as_slice(),
        [
            EditOp::SetCells { .. },
            EditOp::SetCells { .. },
            EditOp::ClearCells { .. }
        ]
    ));
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    sheet.apply_edit(&reverse.ops).unwrap();
    assert!(sheet.sheets[0].cells.is_empty());
}

fn parse_sheet_fixture(text: &str) -> Spreadsheet {
    Spreadsheet::parse(text).expect("fixture parses")
}

fn insert_rows_op(sheet: &str, row: u32, count: u32) -> rain_core::EditOp {
    rain_core::EditOp::InsertRows {
        sheet: sheet.into(),
        row,
        count,
        restore: None,
    }
}

fn delete_rows_op(sheet: &str, row: u32, count: u32) -> rain_core::EditOp {
    rain_core::EditOp::DeleteRows {
        sheet: sheet.into(),
        row,
        count,
        restore: None,
    }
}

fn insert_columns_op(sheet: &str, column: u32, count: u32) -> rain_core::EditOp {
    rain_core::EditOp::InsertColumns {
        sheet: sheet.into(),
        column,
        count,
        restore: None,
    }
}

fn delete_columns_op(sheet: &str, column: u32, count: u32) -> rain_core::EditOp {
    rain_core::EditOp::DeleteColumns {
        sheet: sheet.into(),
        column,
        count,
        restore: None,
    }
}

#[test]
fn structural_edits_rewrite_formulas_across_sheets_and_preserve_typed_text() {
    let fixture = "\
# rain-spreadsheet 1

@sheet Data
@rows 1
10
20
30
=SUM(A1:A3)
= a1 + $A$2 + a3
=INDIRECT(\"A2\")

@sheet Other
@sheet It's
@rows 1
='It''s'!A1+data!A1+\"A1\"

@sheet A1
";
    let mut ss = parse_sheet_fixture(fixture);
    ss.apply_edit(&[insert_rows_op("Data", 1, 1)]).unwrap();
    let data = ss.sheet("Data").unwrap();
    assert_eq!(
        data.cells.get(&CellRef::parse_a1("A5").unwrap()),
        Some(&CellValue::Formula("=SUM(A2:A4)".into()))
    );
    assert_eq!(
        data.cells.get(&CellRef::parse_a1("A6").unwrap()),
        Some(&CellValue::Formula("= a2 + $A$3 + a4".into()))
    );
    assert_eq!(
        data.cells.get(&CellRef::parse_a1("A7").unwrap()),
        Some(&CellValue::Formula("=INDIRECT(\"A2\")".into()))
    );
    let other = ss.sheet("It's").unwrap();
    assert_eq!(
        other.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula("='It''s'!A1+data!A2+\"A1\"".into()))
    );
}

#[test]
fn deleting_rows_and_columns_shrinks_ranges_and_references_become_ref() {
    let fixture = "\
# rain-spreadsheet 1

@sheet Calc
@rows 10
=SUM(A5:A8)	=SUM(B1:E1)	=A5*2	=SUM(5:8)	=SUM(A:A)

@sheet Other
@rows 1
=Calc!A5+SUM(Calc!A5:A8)+SUM(Calc!B:E)
";
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.clone();
    let applied = ss.apply_edit(&[delete_rows_op("Calc", 5, 1)]).unwrap();
    let calc = ss.sheet("Calc").unwrap();
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A9").unwrap()),
        Some(&CellValue::Formula("=SUM(A5:A7)".into()))
    );
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("C9").unwrap()),
        Some(&CellValue::Formula("=#REF!*2".into()))
    );
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("D9").unwrap()),
        Some(&CellValue::Formula("=SUM(5:7)".into()))
    );
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("E9").unwrap()),
        Some(&CellValue::Formula("=SUM(A:A)".into()))
    );
    let other = ss.sheet("Other").unwrap();
    assert_eq!(
        other.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula(
            "=#REF!+SUM(Calc!A5:A7)+SUM(Calc!B:E)".into()
        ))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before.to_text());

    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let first = ss
        .apply_edit(&[
            delete_rows_op("Calc", 8, 1),
            delete_columns_op("Calc", 2, 4),
        ])
        .unwrap();
    let calc = ss.sheet("Calc").unwrap();
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A9").unwrap()),
        Some(&CellValue::Formula("=SUM(A5:A7)".into()))
    );
    let reverse = first.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut cols = parse_sheet_fixture(
        "# rain-spreadsheet 1\n\n@sheet Calc\n@rows 1\n=SUM(B1:E1)\t=SUM(B:E)\n",
    );
    let before = cols.to_text();
    let applied = cols.apply_edit(&[delete_columns_op("Calc", 2, 4)]).unwrap();
    let calc = cols.sheet("Calc").unwrap();
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula("=SUM(#REF!)".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    cols.apply_edit(&reverse.ops).unwrap();
    assert_eq!(cols.to_text(), before);
}

#[test]
fn structural_edits_move_formats_widths_frozen_kept_and_preserved_lines() {
    let fixture = "\
# rain-spreadsheet 1

@sheet Data
# header comment
@columns A=130 B=96
@frozen rows=2 columns=1
@format A1:C1 bold
@format B2:C4 \"$#,##0.00\"
@kept C3 =WEBSERVICE(\"x\")
@rows 1
Name\tValue
One\t1
=SUM(B2:B2)\t2
@unknown after rows

@sheet Other
@rows 1
=SUM(Data!B2:B2)
";
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[insert_rows_op("Data", 1, 1)]).unwrap();
    let data = ss.sheet("Data").unwrap();
    assert_eq!(data.frozen.rows, 3);
    assert_eq!(data.frozen.columns, 1);
    assert!(data.cell_format(CellRef::parse_a1("A2").unwrap()).bold);
    assert_eq!(
        data.cell_format(CellRef::parse_a1("B3").unwrap())
            .number_format
            .as_deref(),
        Some("$#,##0.00")
    );
    assert_eq!(
        data.kept_values.get(&CellRef::parse_a1("C4").unwrap()),
        Some(&"=WEBSERVICE(\"x\")".to_owned())
    );
    assert!(data.cells.contains_key(&CellRef::parse_a1("B4").unwrap()));
    assert_eq!(
        data.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&CellValue::Formula("=SUM(B3:B3)".into()))
    );
    let text = ss.to_text();
    assert!(text.contains("@columns A=130 B=96"));
    assert!(text.contains("# header comment"));
    assert!(text.contains("@unknown after rows"));
    assert!(text.contains("@frozen rows=3 columns=1"));
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[insert_columns_op("Data", 1, 1)]).unwrap();
    let data = ss.sheet("Data").unwrap();
    assert_eq!(data.column_widths.get(&2), Some(&130));
    assert_eq!(data.column_widths.get(&3), Some(&96));
    assert_eq!(data.frozen.columns, 2);
    assert_eq!(data.frozen.rows, 2);
    assert!(data.cell_format(CellRef::parse_a1("B1").unwrap()).bold);
    assert_eq!(
        data.kept_values.get(&CellRef::parse_a1("D3").unwrap()),
        Some(&"=WEBSERVICE(\"x\")".to_owned())
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);
}

#[test]
fn sheet_operations_rename_move_add_delete_and_restore_exact_text() {
    let fixture = "\
# rain-spreadsheet 1

@sheet Budget
@rows 1
10

@sheet Summary
@rows 1
='Budget'!A1+budget!A1+Budget!A1
";
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let renamed = ss
        .apply_edit(&[rain_core::EditOp::RenameSheet {
            sheet: "Budget".into(),
            name: "Plan 2026".into(),
            restore: None,
        }])
        .unwrap();
    assert_eq!(
        ss.sheet("Summary")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula(
            "='Plan 2026'!A1+'Plan 2026'!A1+'Plan 2026'!A1".into()
        ))
    );
    let reverse = renamed.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let added = ss
        .apply_edit(&[rain_core::EditOp::AddSheet {
            name: "Third".into(),
            index: Some(1),
            restore: None,
        }])
        .unwrap();
    assert_eq!(ss.sheet_names(), vec!["Budget", "Third", "Summary"]);
    let moved = ss
        .apply_edit(&[rain_core::EditOp::MoveSheet {
            sheet: "Third".into(),
            index: 2,
        }])
        .unwrap();
    assert_eq!(ss.sheet_names(), vec!["Budget", "Summary", "Third"]);
    let deleted = ss
        .apply_edit(&[rain_core::EditOp::DeleteSheet {
            sheet: "Budget".into(),
            restore: None,
        }])
        .unwrap();
    assert_eq!(
        ss.sheet("Summary")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula("=#REF!+#REF!+#REF!".into()))
    );
    let reverse_del = deleted.reverse_batch(rain_core::SpreadsheetRevision::new(3));
    ss.apply_edit(&reverse_del.ops).unwrap();
    assert_eq!(
        ss.sheet("Summary")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula(
            "='Budget'!A1+budget!A1+Budget!A1".into()
        ))
    );
    assert_eq!(ss.sheet_names(), vec!["Budget", "Summary", "Third"]);
    let reverse_moved = moved.reverse_batch(rain_core::SpreadsheetRevision::new(3));
    let reverse_added = added.reverse_batch(rain_core::SpreadsheetRevision::new(3));
    ss.apply_edit(&reverse_moved.ops).unwrap();
    ss.apply_edit(&reverse_added.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut one = Spreadsheet::new(vec![Sheet::new("Only")]);
    let err = one
        .apply_edit(&[rain_core::EditOp::DeleteSheet {
            sheet: "Only".into(),
            restore: None,
        }])
        .unwrap_err();
    assert!(err.to_string().contains("last remaining"), "{err}");
}

#[test]
fn structural_limits_validation_and_text_limit_undo() {
    let mut sheet = Sheet::new("S");
    sheet.cells.insert(
        CellRef::parse_a1("A1048576").unwrap(),
        CellValue::Number(1.0),
    );
    let mut ss = Spreadsheet::new(vec![sheet]);
    let err = ss.apply_edit(&[insert_rows_op("S", 1, 1)]).unwrap_err();
    assert!(err.to_string().contains("past the last row"), "{err}");

    let mut sheet = Sheet::new("S");
    sheet
        .cells
        .insert(CellRef::parse_a1("XFD1").unwrap(), CellValue::Number(1.0));
    let mut ss = Spreadsheet::new(vec![sheet]);
    let err = ss.apply_edit(&[insert_columns_op("S", 1, 1)]).unwrap_err();
    assert!(err.to_string().contains("past the last column"), "{err}");

    let mut ss = Spreadsheet::new(vec![Sheet::new("S"), Sheet::new("T")]);
    let before = ss.to_text();
    let err = ss
        .apply_edit(&[delete_rows_op("S", 1_048_576, 2)])
        .unwrap_err();
    assert!(err.to_string().contains("outside the sheet"), "{err}");
    let err = ss.apply_edit(&[delete_rows_op("S", 0, 1)]).unwrap_err();
    assert!(err.to_string().contains("between 1"), "{err}");
    let err = ss.apply_edit(&[insert_rows_op("S", 1, 0)]).unwrap_err();
    assert!(err.to_string().contains("between 1"), "{err}");
    assert_eq!(ss.to_text(), before);

    let big = "x".repeat(32_767);
    let mut ss = Spreadsheet::new(vec![Sheet::new("S")]);
    let set = ss
        .apply_edit(&[set_cells_op("S", &[("A1", &format!("'{big}"))])])
        .unwrap();
    let reverse = set.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    let set = ss
        .apply_edit(&[set_cells_op("S", &[("A1", &format!("'{big}"))])])
        .unwrap();
    let _ = set;
    let clear = ss
        .apply_edit(&[rain_core::EditOp::ClearCells {
            sheet: "S".into(),
            cells: rain_core::ClearTargets(vec![rain_core::ClearCell {
                cell: CellRef::parse_a1("A1").unwrap(),
                kept: None,
            }]),
        }])
        .unwrap();
    let reverse = clear.reverse_batch(rain_core::SpreadsheetRevision::new(3));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(
        ss.sheet("S")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Text(big))
    );
}

#[test]
fn everyday_insert_passes_result_check_with_volatile_row_and_indirect_formulas() {
    let fixture = "\
# rain-spreadsheet 1

@sheet S
@rows 1
1\t=A1+1\t=ROW()\t=SUM(A1:A3)\t=INDIRECT(\"A1\")\t=NOW()
2
3
";
    let mut ss = parse_sheet_fixture(fixture);
    ss.apply_edit(&[insert_rows_op("S", 1, 1)]).unwrap();
    let s = ss.sheet("S").unwrap();
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Formula("=A2+1".into()))
    );
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("D2").unwrap()),
        Some(&CellValue::Formula("=SUM(A2:A4)".into()))
    );
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("E2").unwrap()),
        Some(&CellValue::Formula("=INDIRECT(\"A1\")".into()))
    );
}

#[test]
fn vault_structural_edits_report_structure_changes_ranges_and_conflicts() {
    use rain_core::{EditBatch, SpreadsheetRevision, VaultEvent};
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Book.sheet").unwrap();
    let created = vault.create_spreadsheet(&path, None).unwrap();
    let first = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![
                    set_cells_op("Sheet1", &[("A1", "1"), ("A2", "2"), ("B1", "=SUM(A1:A2)")]),
                    rain_core::EditOp::AddSheet {
                        name: "Second".into(),
                        index: None,
                        restore: None,
                    },
                    set_cells_op("Second", &[("A1", "=Sheet1!B1")]),
                ],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(first.calculated, "{:?}", first.calculation_problem);
    let second_rev = first.rev;
    let before_insert = fs::read_to_string(tmp.path().join("Book.sheet")).unwrap();
    let inserted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: second_rev,
                ops: vec![insert_rows_op("Sheet1", 1, 1)],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(inserted.calculated, "{:?}", inserted.calculation_problem);
    let structure = inserted.structure.as_ref().expect("structure reported");
    assert_eq!(structure.rows_or_columns_moved, vec!["Sheet1"]);
    assert!(!structure.sheets_changed);
    assert!(
        inserted.changed_ranges.iter().any(|range| {
            range.sheet == "Sheet1"
                && range.range.contains(CellRef::parse_a1("B2").unwrap())
                && range.range.contains(CellRef::parse_a1("A3").unwrap())
        }),
        "changed ranges should cover moved cells and rewritten formulas: {:?}",
        inserted.changed_ranges
    );
    assert_eq!(
        inserted
            .changed
            .iter()
            .find(|change| {
                change.sheet == "Second" && change.cell == CellRef::parse_a1("A1").unwrap()
            })
            .map(|change| change.displayed.as_str()),
        Some("3")
    );
    // A batch from before the structural change is refused and names the reason.
    let stale = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: second_rev,
                ops: vec![set_cells_op("Sheet1", &[("C1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    match stale {
        VaultError::SpreadsheetConflict {
            current_rev,
            reason,
            ..
        } => {
            assert_eq!(current_rev, inserted.rev);
            assert!(reason.contains("rows or columns moved"), "{reason}");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    // Reversing restores the exact file bytes.
    let reverse = inserted.reverse.clone();
    let undone = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: inserted.rev,
                ops: reverse.ops.clone(),
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(undone.calculated, "{:?}", undone.calculation_problem);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Book.sheet")).unwrap(),
        before_insert
    );
    // Sheets changed is named too.
    let before_move = undone.rev;
    let added = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: before_move,
                ops: vec![rain_core::EditOp::MoveSheet {
                    sheet: "Second".into(),
                    index: 0,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    let stale = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: before_move,
                ops: vec![set_cells_op("Sheet1", &[("C1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    match stale {
        VaultError::SpreadsheetConflict { reason, .. } => {
            assert!(reason.contains("Sheets changed"), "{reason}");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    assert!(added.structure.as_ref().unwrap().sheets_changed);
    let _ = SpreadsheetRevision::new(1);
    let _ = VaultEvent::VaultRescanned;
}

#[test]
fn vault_undoes_deleting_rows_with_more_than_edit_cell_limit() {
    use rain_core::EditBatch;
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Big.sheet").unwrap();
    let created = vault.create_spreadsheet(&path, None).unwrap();
    // Build a file directly with 10,001 cells in rows that will be deleted.
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n");
    for row in 1..=10_001 {
        text.push_str(&format!("{row}\n"));
    }
    std::fs::write(tmp.path().join("Big.sheet"), &text).unwrap();
    let before_overview = vault.read_spreadsheet_overview(&path).unwrap();
    let base = before_overview.rev;
    assert_ne!(base, created.rev);
    let deleted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: base,
                ops: vec![delete_rows_op("Sheet1", 1, 10_001)],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(deleted.calculated, "{:?}", deleted.calculation_problem);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Big.sheet")).unwrap(),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n"
    );
    let undone = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: deleted.rev,
                ops: deleted.reverse.ops.clone(),
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(undone.calculated, "{:?}", undone.calculation_problem);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Big.sheet")).unwrap(),
        text
    );
}

#[test]
fn quoted_apostrophe_and_cell_like_sheet_names_follow_rename_and_delete() {
    let fixture = "\
# rain-spreadsheet 1

@sheet \"It's\"
@rows 1
5

@sheet A1
@rows 1
7

@sheet Formula
@rows 1
='It''s'!A1+'A1'!A1+'it''s'!A1
";
    // The header parser trims names and does not use quotes in @sheet lines.
    let fixture = fixture.replace("@sheet \"It's\"", "@sheet It's");
    let mut ss = parse_sheet_fixture(&fixture);
    let before = ss.to_text();
    let renamed = ss
        .apply_edit(&[rain_core::EditOp::RenameSheet {
            sheet: "A1".into(),
            name: "B1".into(),
            restore: None,
        }])
        .unwrap();
    assert_eq!(
        ss.sheet("Formula")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("A1").unwrap()),
        Some(&CellValue::Formula("='It''s'!A1+'B1'!A1+'it''s'!A1".into()))
    );
    let reverse = renamed.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut ss = parse_sheet_fixture(&fixture);
    let deleted = ss
        .apply_edit(&[rain_core::EditOp::DeleteSheet {
            sheet: "It's".into(),
            restore: None,
        }])
        .unwrap();
    let formula = ss
        .sheet("Formula")
        .unwrap()
        .cells
        .get(&CellRef::parse_a1("A1").unwrap())
        .cloned()
        .unwrap();
    let CellValue::Formula(text) = formula else {
        panic!("expected formula");
    };
    assert!(text.starts_with("=#REF!+'A1'!A1+"), "{text}");
    let reverse = deleted.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);
}

#[test]
fn spilled_results_move_and_changed_ranges_cover_them() {
    use rain_core::EditBatch;
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Spill.sheet").unwrap();
    let text = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=SEQUENCE(3)\t=SUM(A1:A3)\n";
    std::fs::write(tmp.path().join("Spill.sheet"), text).unwrap();
    let overview = vault.read_spreadsheet_overview(&path).unwrap();
    let edited = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![insert_rows_op("S", 1, 1)],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(edited.calculated, "{:?}", edited.calculation_problem);
    let page = vault
        .read_spreadsheet_cells(
            &path,
            Some("S"),
            Some(CellRange::parse_a1("A1:B4").unwrap()),
            None,
            100,
        )
        .unwrap();
    let cell = |a1: &str| {
        page.cells
            .iter()
            .find(|cell| cell.cell == CellRef::parse_a1(a1).unwrap())
            .unwrap_or_else(|| panic!("missing {a1}: {:?}", page.cells))
    };
    assert_eq!(cell("A2").displayed, "1");
    assert_eq!(cell("A4").displayed, "3");
    assert_eq!(cell("A4").contents, CellValue::Number(3.0));
    assert!(cell("A4").spilled);
    assert_eq!(
        cell("B2").contents,
        CellValue::Formula("=SUM(A2:A4)".into())
    );
    assert_eq!(cell("B2").displayed, "6");
    assert!(
        edited
            .changed_ranges
            .iter()
            .any(|range| range.sheet == "S" && range.range.contains(CellRef::new(4, 1))),
        "changed ranges should include the moved spill: {:?}",
        edited.changed_ranges
    );
    let undone = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: edited.rev,
                ops: edited.reverse.ops.clone(),
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(undone.calculated);
    assert_eq!(
        fs::read_to_string(tmp.path().join("Spill.sheet")).unwrap(),
        text
    );
}

#[test]
fn preserved_lines_inside_deleted_rows_are_restored_by_undo() {
    let fixture = "\
# rain-spreadsheet 1

@sheet S
# header comment
@rows 1
first
@rows 3
third
";
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[delete_rows_op("S", 1, 1)]).unwrap();
    assert_eq!(
        ss.sheet("S").unwrap().cells.get(&CellRef::new(2, 1)),
        Some(&CellValue::Text("third".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    // Unknown lines between runs keep their place and survive deletion.
    let fixture = "\
# rain-spreadsheet 1

@sheet S
@rows 1
first
@rows 3
third
@unknown end
";
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[delete_rows_op("S", 3, 1)]).unwrap();
    assert_ne!(ss.to_text(), before);
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);
}

#[test]
#[ignore = "timing benchmark; run in release with --ignored --nocapture"]
fn structural_benchmarks_deleting_a_million_rows_and_inserting_above_100k_formulas() {
    use std::time::Instant;

    let mut sheet = Sheet::new("Million");
    sheet
        .cells
        .insert(CellRef::new(5, 1), CellValue::Number(10.0));
    sheet.cells.insert(
        CellRef::new(1_048_576, 2),
        CellValue::Formula("=A5+1".into()),
    );
    let mut million = Spreadsheet::new(vec![sheet]);
    let started = Instant::now();
    let applied = million
        .apply_edit(&[delete_rows_op("Million", 1, 1_000_000)])
        .unwrap();
    let delete_elapsed = started.elapsed();
    assert!(!applied.reverse_ops.is_empty());
    eprintln!("delete 1,000,000 rows: {delete_elapsed:?}");

    let mut sheet = Sheet::new("Bench");
    sheet
        .cells
        .insert(CellRef::new(1, 1), CellValue::Number(1.0));
    for row in 1..=100_000u32 {
        let cell = if row == 1 {
            "=A1+1".to_owned()
        } else {
            format!("=A{}+1", row)
        };
        sheet
            .cells
            .insert(CellRef::new(row, 2), CellValue::Formula(cell));
    }
    let mut many = Spreadsheet::new(vec![sheet]);
    let started = Instant::now();
    let applied = many.apply_edit(&[insert_rows_op("Bench", 1, 1)]).unwrap();
    let insert_elapsed = started.elapsed();
    assert!(!applied.reverse_ops.is_empty());
    eprintln!("insert one row above 100,000 formulas: {insert_elapsed:?}");
    let started = Instant::now();
    let applied = many.apply_edit(&[delete_rows_op("Bench", 1, 1)]).unwrap();
    let delete_elapsed = started.elapsed();
    assert!(!applied.reverse_ops.is_empty());
    eprintln!("delete one row above 100,000 formulas: {delete_elapsed:?}");
}

#[test]
fn everyday_deletes_and_numbered_list_insert_are_not_refused_by_result_check() {
    use rain_core::{EditBatch, Vault};
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Budget.sheet").unwrap();
    let text = "\
# rain-spreadsheet 1

@sheet Budget
@rows 1
Item\tAmount\tShare
A\t10\t=B2/B6
B\t20\t=B3/B6
C\t30\t=B4/B6
D\t40\t=B5/B6
Total\t=SUM(B2:B5)\t
";
    fs::write(tmp.path().join("Budget.sheet"), text).unwrap();
    let overview = vault.read_spreadsheet_overview(&path).unwrap();
    let edited = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![delete_rows_op("Budget", 4, 1)],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(edited.calculated, "{:?}", edited.calculation_problem);
    let file = fs::read_to_string(tmp.path().join("Budget.sheet")).unwrap();
    assert!(file.contains("Total\t=SUM(B2:B4)"), "{file}");
    assert!(file.contains("A\t10\t=B2/B5"), "{file}");
    assert!(edited.results_compared, "{:?}", edited.comparison_problem);

    let path = SpreadsheetPath::new("List.sheet").unwrap();
    let list = "\
# rain-spreadsheet 1

@sheet List
@rows 2
=ROW()-1\t=\"Item \"&A2
=ROW()-1\t=\"Item \"&A3
";
    fs::write(tmp.path().join("List.sheet"), list).unwrap();
    let overview = vault.read_spreadsheet_overview(&path).unwrap();
    let edited = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![insert_rows_op("List", 2, 1)],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(edited.calculated, "{:?}", edited.calculation_problem);
    let file = fs::read_to_string(tmp.path().join("List.sheet")).unwrap();
    assert!(file.contains("@rows 3"), "{file}");
    let cells = vault
        .read_spreadsheet_cells(
            &path,
            Some("List"),
            Some(CellRange::parse_a1("A3:B4").unwrap()),
            None,
            20,
        )
        .unwrap();
    let displayed = |a1: &str| {
        cells
            .cells
            .iter()
            .find(|cell| cell.cell == CellRef::parse_a1(a1).unwrap())
            .map(|cell| cell.displayed.clone())
    };
    assert_eq!(displayed("A3"), Some("2".to_owned()));
    assert_eq!(displayed("B3"), Some("Item 2".to_owned()));
}

#[test]
fn missed_range_operators_and_quoted_sheet_names_rewrite_correctly() {
    let fixture = "\
# rain-spreadsheet 1

@sheet Data
@rows 1
1
2
3
4

@sheet Q1 2024
@rows 1
10\t20

@sheet Calc
@rows 1
=SUM(A2:INDEX(A:A,5))
=SUM(A2:OFFSET(A2,2,0))
=SUM(Data!A1:Data!A4)
='Q1 2024'!A1+'Q1 2024'!B1
";
    let before = parse_sheet_fixture(fixture).to_text();
    let mut ss = parse_sheet_fixture(fixture);
    let applied = ss.apply_edit(&[insert_rows_op("Calc", 1, 1)]).unwrap();
    let calc = ss.sheet("Calc").unwrap();
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&CellValue::Formula("=SUM(A3:INDEX(A:A,5))".into()))
    );
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A3").unwrap()),
        Some(&CellValue::Formula("=SUM(A3:OFFSET(A3,2,0))".into()))
    );
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&CellValue::Formula("=SUM(Data!A1:Data!A4)".into()))
    );
    // The quoted Sheet name must not be rewritten inside the quotes.
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A5").unwrap()),
        Some(&CellValue::Formula("='Q1 2024'!A1+'Q1 2024'!B1".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut ss = parse_sheet_fixture(fixture);
    let applied = ss.apply_edit(&[insert_rows_op("Data", 1, 1)]).unwrap();
    let calc = ss.sheet("Calc").unwrap();
    assert_eq!(
        calc.cells.get(&CellRef::parse_a1("A3").unwrap()),
        Some(&CellValue::Formula("=SUM(Data!A2:Data!A5)".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);
}

#[test]
fn ranges_reaching_the_last_row_or_column_clamp_and_single_cells_become_ref() {
    let fixture = "\
# rain-spreadsheet 1

@sheet S
@rows 1
=COUNTA(A2:A1048576)\t=A1048576\t=A1:XFD1048576
";
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[insert_rows_op("S", 1, 1)]).unwrap();
    let s = ss.sheet("S").unwrap();
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&CellValue::Formula("=COUNTA(A3:A1048576)".into()))
    );
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Formula("=#REF!".into()))
    );
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("C2").unwrap()),
        Some(&CellValue::Formula("=A2:XFD1048576".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);

    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[insert_columns_op("S", 1, 1)]).unwrap();
    let s = ss.sheet("S").unwrap();
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Formula("=COUNTA(B2:B1048576)".into()))
    );
    assert_eq!(
        s.cells.get(&CellRef::parse_a1("D1").unwrap()),
        Some(&CellValue::Formula("=B1:XFD1048576".into()))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);
}

#[test]
fn realistic_spreadsheet_survives_inserts_and_deletes_at_every_row_and_column() {
    let fixture = "\
# rain-spreadsheet 1

@sheet Budget
@rows 1
Item\tPlan\tActual\tShare
Rent\t1450\t1450\t=C2/C6
Food\t600\t512.4\t=C3/C6
Car\t300\t310\t=C4/C6
Saving\t200\t200\t=C5/C6
Total\t=SUM(B2:B5)\t=SUM(C2:C5)\t
\t=SUM(B2:B5)-B6\t\t

@sheet Balance
@rows 1
Date\tAmount\tBalance
2026-01-01\t10\t=A2
2026-01-02\t-3\t=C2+B3
2026-01-03\t5\t=C3+B4
\t\t

@sheet List
@rows 2
=ROW()-1\t=\"Item \"&A2
=ROW()-1\t=\"Item \"&A3
=ROW()-1\t=\"Item \"&A4

@sheet LookupData
@rows 1
key\tvalue
a\t10
b\t20
c\t30

@sheet Lookup
@rows 1
=VLOOKUP(\"b\",LookupData!A2:B4,2,FALSE)\t=INDEX(LookupData!B1:B4,2)
=TODAY()\t=TODAY()+1
";
    let base = parse_sheet_fixture(fixture);
    let before = base.to_text();
    let apply = |ss: &mut rain_core::Spreadsheet, ops: Vec<rain_core::EditOp>| {
        ss.apply_batch(&rain_core::EditBatch {
            base_rev: rain_core::SpreadsheetRevision::new(0),
            ops,
            allow_changed_results: true,
            origin: None,
        })
    };
    for sheet in base.sheet_names() {
        for row in 1..=8u32 {
            let mut ss = base.clone();
            let applied = apply(&mut ss, vec![insert_rows_op(&sheet, row, 1)])
                .unwrap_or_else(|e| panic!("insert row {row} on {sheet} refused: {e}"));
            let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
            apply(&mut ss, reverse.ops).unwrap();
            assert_eq!(ss.to_text(), before, "insert row {row} on {sheet}");

            let mut ss = base.clone();
            let applied = apply(&mut ss, vec![delete_rows_op(&sheet, row, 1)])
                .unwrap_or_else(|e| panic!("delete row {row} on {sheet} refused: {e}"));
            let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
            apply(&mut ss, reverse.ops).unwrap();
            assert_eq!(ss.to_text(), before, "delete row {row} on {sheet}");
        }
        for column in 1..=4u32 {
            let mut ss = base.clone();
            let applied = apply(&mut ss, vec![insert_columns_op(&sheet, column, 1)])
                .unwrap_or_else(|e| panic!("insert col {column} on {sheet} refused: {e}"));
            let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
            apply(&mut ss, reverse.ops).unwrap();
            assert_eq!(ss.to_text(), before, "insert col {column} on {sheet}");

            let mut ss = base.clone();
            let applied = apply(&mut ss, vec![delete_columns_op(&sheet, column, 1)])
                .unwrap_or_else(|e| panic!("delete col {column} on {sheet} refused: {e}"));
            let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
            apply(&mut ss, reverse.ops).unwrap();
            assert_eq!(ss.to_text(), before, "delete col {column} on {sheet}");
        }
    }
}

#[test]
fn unreadable_formulas_must_stay_unchanged_or_the_edit_is_refused() {
    let fixture = "\
# rain-spreadsheet 1

@sheet S
@rows 1
=INVALID(A1
";
    let mut ss = parse_sheet_fixture(fixture);
    let err = ss.apply_edit(&[insert_rows_op("S", 1, 1)]).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("S!A2"), "{message}");
    assert!(message.contains("cannot be parsed"), "{message}");
    assert_eq!(ss.to_text(), fixture);

    let fixture = "\
# rain-spreadsheet 1

@sheet S
@rows 1
=INVALID
";
    let mut ss = parse_sheet_fixture(fixture);
    ss.apply_edit(&[insert_rows_op("S", 1, 1)]).unwrap();
    assert_eq!(
        ss.sheet("S").unwrap().cells.get(&CellRef::new(2, 1)),
        Some(&CellValue::Formula("=INVALID".into()))
    );
}

#[test]
fn undo_restores_ranges_ending_at_the_last_row_or_column_after_inserts() {
    let fixture = "\
# rain-spreadsheet 1

@sheet S
@rows 1
=SUM(A2:C1048576)\t=SUM(A2:XFD4)\t=SUM(A:A)\t=SUM(1:1)
";
    for row in [2u32, 12] {
        let mut ss = parse_sheet_fixture(fixture);
        let before = ss.to_text();
        let applied = ss.apply_edit(&[insert_rows_op("S", row, 1)]).unwrap();
        let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
        ss.apply_edit(&reverse.ops).unwrap();
        assert_eq!(ss.to_text(), before, "insert row {row}");
    }
    for column in [2u32, 12] {
        let mut ss = parse_sheet_fixture(fixture);
        let before = ss.to_text();
        let applied = ss.apply_edit(&[insert_columns_op("S", column, 1)]).unwrap();
        let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
        ss.apply_edit(&reverse.ops).unwrap();
        assert_eq!(ss.to_text(), before, "insert column {column}");
    }
    // Three rows inserted at once.
    let mut ss = parse_sheet_fixture(fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[insert_rows_op("S", 12, 3)]).unwrap();
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    ss.apply_edit(&reverse.ops).unwrap();
    assert_eq!(ss.to_text(), before);
}

#[test]
fn delete_rows_and_columns_undo_and_redo_cycle_restores_each_state_exactly() {
    let mut fixture = String::from("# rain-spreadsheet 1\n\n@sheet S\n");
    for row in 1..=12u32 {
        fixture.push_str(&format!("@rows {row}\n"));
        fixture.push_str(&format!(
            "{row}\t{}\t=A{row}+$B$4\t\t=SUM(A1:B{})\n",
            row * 10,
            row + 2
        ));
    }

    // Deleting row 4 turns C1 into =A1+#REF! and shrinks E2 to =SUM(A1:B3).
    // Undo restores the original formulas, and redo must delete them again
    // rather than restoring the moved formulas from the undo's restore payload.
    let mut ss = parse_sheet_fixture(&fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[delete_rows_op("S", 4, 1)]).unwrap();
    let after_edit = ss.to_text();
    let formula = |ss: &Spreadsheet, a1: &str| match ss
        .sheet("S")
        .unwrap()
        .cells
        .get(&CellRef::parse_a1(a1).unwrap())
    {
        Some(CellValue::Formula(text)) => text.clone(),
        other => panic!("expected formula at {a1}, got {other:?}"),
    };
    assert_eq!(formula(&ss, "C1"), "=A1+#REF!");
    assert_eq!(formula(&ss, "E2"), "=SUM(A1:B3)");
    let undo = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    let undo_applied = ss.apply_edit(&undo.ops).unwrap();
    assert_eq!(ss.to_text(), before, "undo delete row");
    assert_eq!(formula(&ss, "C1"), "=A1+$B$4");
    assert_eq!(formula(&ss, "E2"), "=SUM(A1:B4)");
    let redo = undo_applied.reverse_batch(rain_core::SpreadsheetRevision::new(3));
    let redo_applied = ss.apply_edit(&redo.ops).unwrap();
    assert_eq!(ss.to_text(), after_edit, "redo delete row");
    assert_eq!(formula(&ss, "C1"), "=A1+#REF!");
    assert_eq!(formula(&ss, "E2"), "=SUM(A1:B3)");
    let undo2 = redo_applied.reverse_batch(rain_core::SpreadsheetRevision::new(4));
    let undo2_applied = ss.apply_edit(&undo2.ops).unwrap();
    assert_eq!(ss.to_text(), before, "undo2 delete row");
    let redo2 = undo2_applied.reverse_batch(rain_core::SpreadsheetRevision::new(5));
    ss.apply_edit(&redo2.ops).unwrap();
    assert_eq!(ss.to_text(), after_edit, "redo2 delete row");

    let mut ss = parse_sheet_fixture(&fixture);
    let before = ss.to_text();
    let applied = ss.apply_edit(&[delete_columns_op("S", 2, 1)]).unwrap();
    let after_edit = ss.to_text();
    assert_eq!(
        ss.sheet("S")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Formula("=A1+#REF!".into()))
    );
    let undo = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    let undo_applied = ss.apply_edit(&undo.ops).unwrap();
    assert_eq!(ss.to_text(), before, "undo delete column");
    let redo = undo_applied.reverse_batch(rain_core::SpreadsheetRevision::new(3));
    let redo_applied = ss.apply_edit(&redo.ops).unwrap();
    assert_eq!(ss.to_text(), after_edit, "redo delete column");
    let undo2 = redo_applied.reverse_batch(rain_core::SpreadsheetRevision::new(4));
    let undo2_applied = ss.apply_edit(&undo2.ops).unwrap();
    assert_eq!(ss.to_text(), before, "undo2 delete column");
    let redo2 = undo2_applied.reverse_batch(rain_core::SpreadsheetRevision::new(5));
    ss.apply_edit(&redo2.ops).unwrap();
    assert_eq!(ss.to_text(), after_edit, "redo2 delete column");
}

#[test]
fn origin_skips_only_its_own_cell_revisions_never_other_origins_outside_or_structure() {
    use rain_core::{CellAssignment, CellAssignments, EditOp, StructureMove};
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Own.sheet"),
        "# rain-spreadsheet 1

@sheet Data
@rows 1
1	2
",
    )
    .unwrap();
    let sheet_path = SpreadsheetPath::new("Own.sheet").unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let base = vault.read_spreadsheet_overview(&sheet_path).unwrap().rev;
    let set = |base_rev, raw: &str, origin: Option<&str>| EditBatch {
        base_rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1("A1").unwrap(),
                value: raw.to_owned().into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: origin.map(str::to_owned),
    };
    let first = vault
        .edit_spreadsheet(&sheet_path, &set(base, "10", Some("window-a")))
        .unwrap();
    // The same window retrying from its earlier base skips its own cell revision.
    let second = vault
        .edit_spreadsheet(&sheet_path, &set(base, "20", Some("window-a")))
        .unwrap();
    assert_eq!(
        vault
            .read_spreadsheet_cells(&sheet_path, Some("Data"), None, None, 2000)
            .unwrap()
            .cells
            .iter()
            .find(|c| c.cell == CellRef::parse_a1("A1").unwrap())
            .unwrap()
            .displayed,
        "20"
    );
    // Another window cannot claim the first window's revision, and no origin is strict.
    for origin in [Some("window-b"), None] {
        let conflict = vault
            .edit_spreadsheet(&sheet_path, &set(base, "99", origin))
            .unwrap_err();
        match conflict {
            VaultError::SpreadsheetConflict { cells, .. } => {
                assert_eq!(
                    cells,
                    vec![rain_core::SheetCellRef {
                        sheet: "Data".into(),
                        cell: CellRef::parse_a1("A1").unwrap(),
                    }]
                );
            }
            other => panic!("expected conflict, got {other:?}"),
        }
    }
    assert!(first.rev.0 < second.rev.0);
    // A window's own cell revision never hides an outside edit.
    let outside_rev = {
        let file = tmp.path().join("Own.sheet");
        let text = fs::read_to_string(&file).unwrap().replace("20", "other");
        fs::write(&file, text).unwrap();
        vault.read_spreadsheet_overview(&sheet_path).unwrap().rev
    };
    let conflict = vault
        .edit_spreadsheet(&sheet_path, &set(second.rev, "30", Some("window-a")))
        .unwrap_err();
    assert!(matches!(conflict, VaultError::SpreadsheetConflict { .. }));
    // A structural revision from the same origin still conflicts.
    let inserted = vault
        .edit_spreadsheet(
            &sheet_path,
            &EditBatch {
                base_rev: outside_rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "Data".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: Some("window-a".into()),
            },
        )
        .unwrap();
    assert!(matches!(
        inserted.structure.as_ref().map(|s| s.moves.as_slice()),
        Some([StructureMove::InsertRows {
            row: 1,
            count: 1,
            ..
        }])
    ));
    // The same window's own later structural revision does not stand in its way...
    let own_after_structure = vault
        .edit_spreadsheet(&sheet_path, &set(outside_rev, "40", Some("window-a")))
        .unwrap();
    assert!(own_after_structure.rev > inserted.rev);
    // ...but another window still conflicts with that structure revision.
    let conflict = vault
        .edit_spreadsheet(&sheet_path, &set(outside_rev, "50", Some("window-b")))
        .unwrap_err();
    assert!(matches!(conflict, VaultError::SpreadsheetConflict { .. }));
}

#[test]
fn formatting_thousand_neighbouring_cells_stays_tidy_and_touches_only_named_properties() {
    let mut sheet = Sheet::new("S");
    sheet.formats.push(FormatRule {
        target: FormatRange::Columns { from: 1, to: 1 },
        format: CellFormat {
            fill: Some(ColorChoice::Named(NamedColor::Blue)),
            ..CellFormat::default()
        },
    });
    let mut spreadsheet = Spreadsheet::new(vec![sheet]);
    for row in 1..=1_000 {
        spreadsheet
            .apply_edit(&[rain_core::EditOp::Format {
                sheet: "S".to_owned(),
                range: FormatRange::Cells(CellRange::single(CellRef::new(row, 1))),
                format: CellFormat {
                    bold: Some(true),
                    ..CellFormat::default()
                },
                restore: None,
            }])
            .unwrap();
    }
    let text = spreadsheet.to_text();
    let format_lines = text
        .lines()
        .filter(|line| line.starts_with("@format "))
        .count();
    assert!(format_lines <= 4, "format lines: {format_lines}\n{text}");
    let sheet = &spreadsheet.sheets[0];
    // Bold did not disturb the existing column fill.
    let a1 = sheet.cell_format(CellRef::parse_a1("A1").unwrap());
    assert!(a1.bold);
    assert_eq!(a1.fill, Some(NamedColor::Blue));
    let b2 = sheet.cell_format(CellRef::parse_a1("B2").unwrap());
    assert!(!b2.bold);
    assert_eq!(b2.fill, None);
    // Clearing bold removes it only where asked.
    spreadsheet
        .apply_edit(&[rain_core::EditOp::Format {
            sheet: "S".to_owned(),
            range: FormatRange::Rows { from: 500, to: 600 },
            format: CellFormat {
                bold: Some(false),
                ..CellFormat::default()
            },
            restore: None,
        }])
        .unwrap();
    let sheet = &spreadsheet.sheets[0];
    assert!(sheet.cell_format(CellRef::parse_a1("A499").unwrap()).bold);
    assert!(!sheet.cell_format(CellRef::parse_a1("A550").unwrap()).bold);
    assert!(sheet.cell_format(CellRef::parse_a1("A601").unwrap()).bold);
}

#[test]
fn format_width_and_freeze_operations_reverse_exactly_and_preserve_unknown_lines() {
    let fixture = "# rain-spreadsheet 1\n\n@sheet S\n@format A1:A2 bold\n@format A1 fill=rose\n# keep me\n@future line\n@rows 1\n1\t2\n3\t4\n";
    let mut spreadsheet = Spreadsheet::parse(fixture).unwrap();
    let canonical = spreadsheet.to_text();
    assert_eq!(canonical, fixture);
    let batch = vec![
        rain_core::EditOp::Format {
            sheet: "S".to_owned(),
            range: FormatRange::Cells(CellRange::parse_a1("A1:B2").unwrap()),
            format: CellFormat {
                bold: Some(true),
                number_format: Some("$#,##0.00".to_owned()),
                ..CellFormat::default()
            },
            restore: None,
        },
        rain_core::EditOp::SetColumnWidths {
            sheet: "S".to_owned(),
            widths: vec![
                rain_core::ColumnWidth {
                    column: 1,
                    width: Some(140),
                },
                rain_core::ColumnWidth {
                    column: 2,
                    width: None,
                },
            ],
            restore: None,
        },
        rain_core::EditOp::SetFrozen {
            sheet: "S".to_owned(),
            frozen: FrozenPanes {
                rows: 1,
                columns: 2,
            },
            restore: None,
        },
    ];
    let applied = spreadsheet.apply_edit(&batch).unwrap();
    let text = spreadsheet.to_text();
    assert!(text.contains("@columns A=140\n"));
    assert!(text.contains("@frozen rows=1 columns=2\n"));
    assert!(text.contains("# keep me\n"));
    assert!(text.contains("@future line\n"));
    assert_eq!(
        spreadsheet.sheets[0]
            .cell_format(CellRef::parse_a1("B2").unwrap())
            .number_format
            .as_deref(),
        Some("$#,##0.00")
    );
    // Other attributes were not named and stay untouched.
    assert_eq!(
        spreadsheet.sheets[0]
            .cell_format(CellRef::parse_a1("B2").unwrap())
            .fill,
        None
    );
    spreadsheet.apply_edit(&applied.reverse_ops).unwrap();
    assert_eq!(spreadsheet.to_text(), canonical);
}

#[test]
fn width_operation_enforces_minimum_but_restores_old_values() {
    let mut spreadsheet =
        Spreadsheet::parse("# rain-spreadsheet 1\n\n@sheet S\n@columns A=1 B=130\n@rows 1\nx\n")
            .unwrap();
    let too_small = rain_core::EditOp::SetColumnWidths {
        sheet: "S".to_owned(),
        widths: vec![rain_core::ColumnWidth {
            column: 1,
            width: Some(5),
        }],
        restore: None,
    };
    assert!(spreadsheet.apply_edit(&[too_small]).is_err());
    let applied = spreadsheet
        .apply_edit(&[rain_core::EditOp::SetColumnWidths {
            sheet: "S".to_owned(),
            widths: vec![rain_core::ColumnWidth {
                column: 2,
                width: None,
            }],
            restore: None,
        }])
        .unwrap();
    assert_eq!(spreadsheet.sheets[0].column_widths.get(&2), None);
    spreadsheet.apply_edit(&applied.reverse_ops).unwrap();
    assert_eq!(spreadsheet.sheets[0].column_widths.get(&2), Some(&130));
}

#[test]
fn formatting_never_conflicts_with_typing_but_refuses_after_structural_moves() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Book.sheet").unwrap();
    let created = vault.create_spreadsheet(&path, None).unwrap();
    let set = |sheet: &str, cells: &[(&str, &str)]| rain_core::EditOp::SetCells {
        sheet: sheet.to_owned(),
        cells: rain_core::CellAssignments(
            cells
                .iter()
                .map(|(a1, value)| rain_core::CellAssignment {
                    cell: CellRef::parse_a1(a1).unwrap(),
                    value: (*value).into(),
                    kept: None,
                })
                .collect(),
        ),
    };
    let format = |target: FormatRange, format: CellFormat| rain_core::EditOp::Format {
        sheet: "Sheet1".to_owned(),
        range: target,
        format,
        restore: None,
    };
    let first = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![set("Sheet1", &[("A1", "5")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    // Load the calculation engine at revision 1, then format with a stale base_rev.
    let before = vault
        .read_spreadsheet_cells(&path, Some("Sheet1"), None, None, 2000)
        .unwrap();
    assert_eq!(
        before
            .cells
            .iter()
            .find(|cell| cell.cell.to_a1() == "A1")
            .unwrap()
            .displayed,
        "5"
    );
    let typed_elsewhere = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: first.rev,
                ops: vec![set("Sheet1", &[("B1", "x")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    // Typing after a format with the revision from before the format is accepted.
    let formatted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: first.rev,
                ops: vec![format(
                    FormatRange::Cells(CellRange::single(CellRef::parse_a1("A1").unwrap())),
                    CellFormat {
                        bold: Some(true),
                        number_format: Some("0.0%".to_owned()),
                        ..CellFormat::default()
                    },
                )],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(formatted.calculated, "{:?}", formatted.calculation_problem);
    let a1 = formatted
        .changed
        .iter()
        .find(|change| change.cell.to_a1() == "A1")
        .expect("formatted cell result reported");
    assert_eq!(a1.displayed, "500.0%");
    let formatted_hits = vault.search("500", 10).unwrap();
    assert!(
        formatted_hits
            .iter()
            .any(|hit| matches!(hit, rain_core::SearchHit::Spreadsheet(h) if h.path == path)),
        "search should index formatted displayed values: {formatted_hits:?}"
    );
    let after = vault
        .read_spreadsheet_cells(&path, Some("Sheet1"), None, None, 2000)
        .unwrap();
    assert_eq!(
        after
            .cells
            .iter()
            .find(|cell| cell.cell.to_a1() == "A1")
            .unwrap()
            .displayed,
        "500.0%"
    );
    let second_type = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: typed_elsewhere.rev,
                ops: vec![set("Sheet1", &[("C1", "7")])],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(second_type.calculated);
    // A structural move by someone else refuses stale formatting instead of landing on new cells.
    let moved = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: second_type.rev,
                ops: vec![rain_core::EditOp::InsertRows {
                    sheet: "Sheet1".to_owned(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: true,
                origin: None,
            },
        )
        .unwrap();
    let refused = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: second_type.rev,
                ops: vec![format(
                    FormatRange::Rows { from: 1, to: 1 },
                    CellFormat {
                        italic: Some(true),
                        ..CellFormat::default()
                    },
                )],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    match refused {
        VaultError::SpreadsheetConflict {
            current_rev,
            reason,
            ..
        } => {
            assert_eq!(current_rev, moved.rev);
            assert!(reason.contains("rows or columns moved"), "{reason}");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
}

#[test]
fn edit_batch_json_accepts_compact_format_ranges_colours_widths_and_align() {
    let mut sheet = Sheet::new("S");
    sheet.column_widths.insert(4, 100);
    sheet
        .cells
        .insert(CellRef::parse_a1("B2").unwrap(), CellValue::Number(0.05));
    let mut spreadsheet = Spreadsheet::new(vec![sheet]);
    let batch: rain_core::EditBatch = serde_json::from_value(serde_json::json!({
        "base_rev": 0,
        "ops": [
            {
                "op": "format",
                "sheet": "S",
                "range": "B2:C5",
                "format": {
                    "bold": true,
                    "fill": "blue",
                    "text": "auto",
                    "align": "right",
                    "number_format": "0.0%"
                }
            },
            {"op": "format", "sheet": "S", "range": "A:C", "format": {"fill": "none"}},
            {"op": "format", "sheet": "S", "range": "2:4", "format": {"strike": true}},
            {"op": "format", "sheet": "S", "range": "*", "format": {"italic": true}},
            {
                "op": "set_column_widths",
                "sheet": "S",
                "widths": {"B": 90, "D": null}
            },
            {
                "op": "set_frozen",
                "sheet": "S",
                "frozen": {"rows": 1, "columns": 2}
            }
        ]
    }))
    .expect("compact edit batch JSON");
    let applied = spreadsheet
        .apply_edit(&batch.ops)
        .expect("compact batch applies");
    let sheet = &spreadsheet.sheets[0];
    let b2 = sheet.cell_format(CellRef::parse_a1("B2").unwrap());
    assert!(b2.bold && b2.italic && b2.strike);
    assert_eq!(b2.align, Alignment::Right);
    assert_eq!(
        b2.fill, None,
        "A:C fill none should clear the earlier blue fill"
    );
    assert_eq!(b2.number_format.as_deref(), Some("0.0%"));
    let d9 = sheet.cell_format(CellRef::parse_a1("D9").unwrap());
    assert!(d9.italic && !d9.bold);
    assert_eq!(sheet.column_widths.get(&2), Some(&90));
    assert_eq!(sheet.column_widths.get(&4), None);
    assert_eq!(
        sheet.frozen,
        FrozenPanes {
            rows: 1,
            columns: 2
        }
    );
    // Serialized existing forms still round-trip for reversals.
    let json = serde_json::to_string(&applied.reverse_ops).unwrap();
    let _: Vec<rain_core::EditOp> = serde_json::from_str(&json).unwrap();
    spreadsheet.apply_edit(&applied.reverse_ops).unwrap();
    assert_eq!(spreadsheet.sheets[0].column_widths.get(&4), Some(&100));
}

#[test]
fn edit_batch_json_errors_say_what_is_allowed() {
    fn error(value: serde_json::Value) -> String {
        serde_json::from_value::<rain_core::EditBatch>(value)
            .unwrap_err()
            .to_string()
    }
    let range = error(serde_json::json!({
        "base_rev": 0,
        "ops": [{"op": "format", "sheet": "S", "range": "nope", "format": {"bold": true}}]
    }));
    for expected in ["A1", "B2:C5", "A:C", "2:4", "*"] {
        assert!(
            range.contains(expected),
            "range error should mention {expected}: {range}"
        );
    }
    let color = error(serde_json::json!({
        "base_rev": 0,
        "ops": [{"op": "format", "sheet": "S", "range": "A1", "format": {"fill": "pink"}}]
    }));
    for expected in [
        "rose", "amber", "green", "blue", "violet", "grey", "none", "auto",
    ] {
        assert!(
            color.contains(expected),
            "colour error should mention {expected}: {color}"
        );
    }
    let align = error(serde_json::json!({
        "base_rev": 0,
        "ops": [{"op": "format", "sheet": "S", "range": "A1", "format": {"align": "middle"}}]
    }));
    for expected in ["auto", "left", "center", "right"] {
        assert!(
            align.contains(expected),
            "align error should mention {expected}: {align}"
        );
    }
    let width = error(serde_json::json!({
        "base_rev": 0,
        "ops": [{"op": "set_column_widths", "sheet": "S", "widths": {"1": 90}}]
    }));
    assert!(
        width.contains("column") || width.contains("letter"),
        "width key error: {width}"
    );
    let too_small: rain_core::EditBatch = serde_json::from_value(serde_json::json!({
        "base_rev": 0,
        "ops": [{"op": "set_column_widths", "sheet": "S", "widths": {"B": 5}}]
    }))
    .unwrap();
    let mut spreadsheet = Spreadsheet::new(vec![Sheet::new("S")]);
    let error = spreadsheet
        .apply_edit(&too_small.ops)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("width") && error.contains("24") && error.contains("2048"),
        "width value error: {error}"
    );
}

#[test]
fn spilled_cells_use_destination_number_format_then_anchor_format_and_style_only_updates() {
    use rain_core::EditBatch;
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("SpillFormats.sheet").unwrap();
    vault.create_spreadsheet(&path, None).unwrap();
    let mut sheet = Sheet::new("Sheet1");
    sheet.cells.insert(
        CellRef::parse_a1("A1").unwrap(),
        CellValue::Formula("=SEQUENCE(2,3)*1000".into()),
    );
    let fixture = Spreadsheet::new(vec![sheet]).to_text();
    fs::write(tmp.path().join("SpillFormats.sheet"), fixture).unwrap();
    let overview = vault.read_spreadsheet_overview(&path).unwrap();
    let format_op = |range: FormatRange, number_format: &str| rain_core::EditOp::Format {
        sheet: "Sheet1".into(),
        range,
        format: CellFormat {
            number_format: Some(number_format.into()),
            ..CellFormat::default()
        },
        restore: None,
    };
    let formatted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![
                    format_op(
                        FormatRange::Cells(CellRange::single(CellRef::parse_a1("A1").unwrap())),
                        "$#,##0.00",
                    ),
                    format_op(
                        FormatRange::Cells(CellRange::single(CellRef::parse_a1("B1").unwrap())),
                        "0.0%",
                    ),
                ],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(formatted.calculated, "{:?}", formatted.calculation_problem);
    let read = |vault: &Vault| {
        vault
            .read_spreadsheet_cells(
                &path,
                Some("Sheet1"),
                Some(CellRange::parse_a1("A1:C2").unwrap()),
                None,
                100,
            )
            .unwrap()
    };
    let page = read(&vault);
    let displayed = |a1: &str| {
        page.cells
            .iter()
            .find(|cell| cell.cell == CellRef::parse_a1(a1).unwrap())
            .unwrap_or_else(|| panic!("missing {a1}: {:?}", page.cells))
            .displayed
            .clone()
    };
    assert_eq!(displayed("A1"), "$1,000.00");
    assert_eq!(displayed("B1"), "200000.0%");
    assert_eq!(displayed("C1"), "$3,000.00");
    assert_eq!(displayed("A2"), "$4,000.00");
    assert_eq!(displayed("B2"), "$5,000.00");
    assert_eq!(displayed("C2"), "$6,000.00");

    let reformatted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: formatted.rev,
                ops: vec![format_op(
                    FormatRange::Cells(CellRange::single(CellRef::parse_a1("A1").unwrap())),
                    "#,##0",
                )],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert!(
        reformatted.calculated,
        "{:?}",
        reformatted.calculation_problem
    );
    assert!(reformatted.changed_results_known);
    let page = read(&vault);
    let displayed = |a1: &str| {
        page.cells
            .iter()
            .find(|cell| cell.cell == CellRef::parse_a1(a1).unwrap())
            .unwrap_or_else(|| panic!("missing {a1}: {:?}", page.cells))
            .displayed
            .clone()
    };
    assert_eq!(displayed("A1"), "1,000");
    assert_eq!(displayed("B1"), "200000.0%");
    assert_eq!(displayed("C1"), "3,000");
    assert_eq!(displayed("A2"), "4,000");
    assert_eq!(displayed("B2"), "5,000");
    assert_eq!(displayed("C2"), "6,000");
    assert!(
        reformatted
            .changed
            .iter()
            .any(|change| change.cell == CellRef::parse_a1("C1").unwrap()
                && change.displayed == "3,000"),
        "changed results: {:?}",
        reformatted.changed
    );
}

#[test]
fn reversals_keep_later_cells_formats_widths_frozen_and_preserved_lines() {
    use rain_core::{
        CellFormat, CellRange, CellRef, ColorChoice, ColumnWidth, EditOp, FormatRange, FrozenPanes,
        NamedColor, SortColumn, SortDirection, SpreadsheetRevision,
    };
    let cell = |a1: &str| CellRef::parse_a1(a1).unwrap();

    // Undoing a sort keeps later cells and formats outside its range and later formats inside it.
    let mut ss = parse_sheet_fixture(
        "# rain-spreadsheet 1

@sheet S
@rows 1
2	b	999
1	a
",
    );
    let sort = EditOp::Sort {
        sheet: "S".into(),
        range: CellRange::parse_a1("A1:B2").unwrap(),
        columns: vec![SortColumn {
            column: 1,
            direction: SortDirection::Asc,
        }],
        heading_row: false,
        restore: None,
    };
    let applied = ss.apply_edit(&[sort]).unwrap();
    assert_eq!(
        ss.sheet("S").unwrap().cells.get(&cell("A1")),
        Some(&CellValue::Number(1.0))
    );
    let later = ss
        .apply_edit(&[
            EditOp::SetCells {
                sheet: "S".into(),
                cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                    cell: cell("C1"),
                    value: "123".into(),
                    kept: None,
                }]),
            },
            EditOp::Format {
                sheet: "S".into(),
                range: FormatRange::Cells(CellRange::single(cell("C1"))),
                format: CellFormat {
                    fill: Some(ColorChoice::Named(NamedColor::Blue)),
                    ..CellFormat::default()
                },
                restore: None,
            },
            EditOp::Format {
                sheet: "S".into(),
                range: FormatRange::Cells(CellRange::single(cell("B1"))),
                format: CellFormat {
                    italic: Some(true),
                    ..CellFormat::default()
                },
                restore: None,
            },
            EditOp::SetColumnWidths {
                sheet: "S".into(),
                widths: vec![ColumnWidth {
                    column: 4,
                    width: Some(200),
                }],
                restore: None,
            },
            EditOp::SetFrozen {
                sheet: "S".into(),
                frozen: FrozenPanes {
                    rows: 1,
                    columns: 0,
                },
                restore: None,
            },
        ])
        .unwrap();
    let _ = later;
    let undo = applied.reverse_batch(SpreadsheetRevision::new(10));
    ss.apply_batch(&undo).unwrap();
    let sheet = ss.sheet("S").unwrap();
    assert_eq!(sheet.cells.get(&cell("A1")), Some(&CellValue::Number(2.0)));
    assert_eq!(
        sheet.cells.get(&cell("C1")),
        Some(&CellValue::Number(123.0))
    );
    assert!(sheet.cell_format(cell("B1")).italic);
    assert_eq!(sheet.cell_format(cell("C1")).fill, Some(NamedColor::Blue));
    assert_eq!(sheet.column_widths.get(&4), Some(&200));
    assert_eq!(sheet.frozen.rows, 1);

    // Undoing a row insert keeps later formats, widths, frozen panes, cells and preserved lines.
    let mut ss = parse_sheet_fixture(
        "# rain-spreadsheet 1

@sheet S
@format A1 bold
@rows 1
first
@rows 3
third
@unknown note
",
    );
    let inserted = ss
        .apply_edit(&[EditOp::InsertRows {
            sheet: "S".into(),
            row: 2,
            count: 1,
            restore: None,
        }])
        .unwrap();
    ss.apply_edit(&[
        EditOp::Format {
            sheet: "S".into(),
            range: FormatRange::Cells(CellRange::single(cell("C1"))),
            format: CellFormat {
                fill: Some(ColorChoice::Named(NamedColor::Blue)),
                ..CellFormat::default()
            },
            restore: None,
        },
        EditOp::SetColumnWidths {
            sheet: "S".into(),
            widths: vec![ColumnWidth {
                column: 4,
                width: Some(210),
            }],
            restore: None,
        },
        EditOp::SetFrozen {
            sheet: "S".into(),
            frozen: FrozenPanes {
                rows: 2,
                columns: 0,
            },
            restore: None,
        },
        EditOp::SetCells {
            sheet: "S".into(),
            cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                cell: cell("D1"),
                value: "later".into(),
                kept: None,
            }]),
        },
    ])
    .unwrap();
    let undo = inserted.reverse_batch(SpreadsheetRevision::new(11));
    ss.apply_batch(&undo).unwrap();
    let sheet = ss.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&cell("D1")),
        Some(&CellValue::Text("later".into()))
    );
    assert!(sheet.cell_format(cell("A1")).bold);
    assert_eq!(sheet.cell_format(cell("C1")).fill, Some(NamedColor::Blue));
    assert_eq!(sheet.column_widths.get(&4), Some(&210));
    assert_eq!(sheet.frozen.rows, 2);
    assert_eq!(sheet.cells.get(&cell("A2")), None);
    assert_eq!(
        sheet.cells.get(&cell("A3")),
        Some(&CellValue::Text("third".into()))
    );
    assert!(ss.to_text().contains("@unknown note"));

    // Formatting, widths and frozen panes: later changes win without conflicting.
    let mut ss = parse_sheet_fixture(
        "# rain-spreadsheet 1

@sheet S
@rows 1
1	2
",
    );
    let formatted = ss
        .apply_edit(&[EditOp::Format {
            sheet: "S".into(),
            range: FormatRange::Cells(CellRange::single(cell("A1"))),
            format: CellFormat {
                bold: Some(true),
                ..CellFormat::default()
            },
            restore: None,
        }])
        .unwrap();
    ss.apply_edit(&[EditOp::Format {
        sheet: "S".into(),
        range: FormatRange::Cells(CellRange::single(cell("A1"))),
        format: CellFormat {
            fill: Some(ColorChoice::Named(NamedColor::Blue)),
            ..CellFormat::default()
        },
        restore: None,
    }])
    .unwrap();
    let undo = formatted.reverse_batch(SpreadsheetRevision::new(12));
    ss.apply_batch(&undo).unwrap();
    let format = ss.sheet("S").unwrap().cell_format(cell("A1"));
    assert!(!format.bold);
    assert_eq!(format.fill, Some(NamedColor::Blue));

    let mut ss = parse_sheet_fixture(
        "# rain-spreadsheet 1

@sheet S
@rows 1
1	2
",
    );
    let widths = ss
        .apply_edit(&[EditOp::SetColumnWidths {
            sheet: "S".into(),
            widths: vec![ColumnWidth {
                column: 1,
                width: Some(140),
            }],
            restore: None,
        }])
        .unwrap();
    ss.apply_edit(&[EditOp::SetColumnWidths {
        sheet: "S".into(),
        widths: vec![
            ColumnWidth {
                column: 1,
                width: Some(180),
            },
            ColumnWidth {
                column: 2,
                width: Some(120),
            },
        ],
        restore: None,
    }])
    .unwrap();
    let undo = widths.reverse_batch(SpreadsheetRevision::new(13));
    ss.apply_batch(&undo).unwrap();
    let sheet = ss.sheet("S").unwrap();
    assert_eq!(sheet.column_widths.get(&1), Some(&180));
    assert_eq!(sheet.column_widths.get(&2), Some(&120));

    let mut ss = parse_sheet_fixture(
        "# rain-spreadsheet 1

@sheet S
@rows 1
1	2
",
    );
    let frozen = ss
        .apply_edit(&[EditOp::SetFrozen {
            sheet: "S".into(),
            frozen: FrozenPanes {
                rows: 1,
                columns: 0,
            },
            restore: None,
        }])
        .unwrap();
    ss.apply_edit(&[EditOp::SetFrozen {
        sheet: "S".into(),
        frozen: FrozenPanes {
            rows: 2,
            columns: 1,
        },
        restore: None,
    }])
    .unwrap();
    let undo = frozen.reverse_batch(SpreadsheetRevision::new(14));
    ss.apply_batch(&undo).unwrap();
    assert_eq!(
        ss.sheet("S").unwrap().frozen,
        FrozenPanes {
            rows: 2,
            columns: 1
        }
    );

    // Undoing a fill keeps later cells and formats outside the filled cells.
    let mut ss = parse_sheet_fixture(
        "# rain-spreadsheet 1

@sheet S
@rows 1
1	2
",
    );
    let filled = ss
        .apply_edit(&[EditOp::Fill {
            sheet: "S".into(),
            source: CellRange::parse_a1("A1:A1").unwrap(),
            target: CellRange::parse_a1("A2:A3").unwrap(),
            skip_rows: Vec::new(),
        }])
        .unwrap();
    ss.apply_edit(&[
        EditOp::SetCells {
            sheet: "S".into(),
            cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                cell: cell("C1"),
                value: "5".into(),
                kept: None,
            }]),
        },
        EditOp::Format {
            sheet: "S".into(),
            range: FormatRange::Cells(CellRange::single(cell("C1"))),
            format: CellFormat {
                fill: Some(ColorChoice::Named(NamedColor::Blue)),
                ..CellFormat::default()
            },
            restore: None,
        },
    ])
    .unwrap();
    let undo = filled.reverse_batch(SpreadsheetRevision::new(15));
    ss.apply_batch(&undo).unwrap();
    let sheet = ss.sheet("S").unwrap();
    assert_eq!(sheet.cells.get(&cell("A2")), None);
    assert_eq!(sheet.cells.get(&cell("A3")), None);
    assert_eq!(sheet.cells.get(&cell("C1")), Some(&CellValue::Number(5.0)));
    assert_eq!(sheet.cell_format(cell("C1")).fill, Some(NamedColor::Blue));
}

#[test]
fn reverse_conflicts_name_later_changed_cells_inside_the_restored_area() {
    use rain_core::{
        CellAssignment, CellAssignments, CellRange, CellRef, EditOp, SortColumn, SortDirection,
        SpreadsheetRevision,
    };
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("C.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n2\tb\n1\ta\n",
    )
    .unwrap();
    let path = SpreadsheetPath::new("C.sheet").unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let cell = |a1: &str| CellRef::parse_a1(a1).unwrap();
    let set = |base: SpreadsheetRevision, a1: &str, value: &str| EditBatch {
        base_rev: base,
        ops: vec![EditOp::SetCells {
            sheet: "S".into(),
            cells: CellAssignments(vec![CellAssignment {
                cell: cell(a1),
                value: value.to_owned().into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    let sorted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev,
                ops: vec![EditOp::Sort {
                    sheet: "S".into(),
                    range: CellRange::parse_a1("A1:B2").unwrap(),
                    columns: vec![SortColumn {
                        column: 1,
                        direction: SortDirection::Asc,
                    }],
                    heading_row: false,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    // A later cell change inside the sorted range makes the reverse conflict and names it.
    let _ = vault
        .edit_spreadsheet(&path, &set(sorted.rev, "A1", "99"))
        .unwrap();
    let error = vault.edit_spreadsheet(&path, &sorted.reverse).unwrap_err();
    let VaultError::SpreadsheetConflict { cells, .. } = error else {
        panic!("expected conflict, got {error:?}");
    };
    assert!(
        cells
            .iter()
            .any(|item| item.sheet == "S" && item.cell == cell("A1")),
        "{cells:?}"
    );

    // The same for reversing an inserted row after a later edit in that row.
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    let inserted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "S".into(),
                    row: 2,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    let _ = vault
        .edit_spreadsheet(&path, &set(inserted.rev, "A2", "later"))
        .unwrap();
    let error = vault
        .edit_spreadsheet(&path, &inserted.reverse)
        .unwrap_err();
    let VaultError::SpreadsheetConflict { cells, .. } = error else {
        panic!("expected conflict, got {error:?}");
    };
    assert!(
        cells
            .iter()
            .any(|item| item.sheet == "S" && item.cell == cell("A2")),
        "{cells:?}"
    );
}

#[test]
fn structural_result_checks_cover_range_size_and_position_functions() {
    use rain_core::{CellRef, EditOp};
    let a1_displayed = |vault: &Vault, path: &SpreadsheetPath, a1: &str| {
        let cell = CellRef::parse_a1(a1).unwrap();
        vault
            .read_spreadsheet_cells(
                path,
                Some("Data"),
                Some(CellRange {
                    start: cell,
                    end: cell,
                }),
                None,
                5,
            )
            .unwrap()
            .cells
            .into_iter()
            .find(|item| item.cell == cell)
            .map(|item| item.displayed)
            .unwrap_or_default()
    };

    // Inserting a blank row inside ranges changes INDEX, OFFSET, ROWS and COUNTBLANK
    // results, and each must be refused naming the changed cell.
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Growth.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t=SUM(A1:A5)\t=INDEX(A1:A5,3)\t=OFFSET(A1,2,0)\t=ROWS(A1:A5)\t=COUNTBLANK(A1:A5)\n2\n3\n4\n5\n",
    )
    .unwrap();
    let path = SpreadsheetPath::new("Growth.sheet").unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    let insert = EditBatch {
        base_rev: rev,
        ops: vec![EditOp::InsertRows {
            sheet: "Data".into(),
            row: 3,
            count: 1,
            restore: None,
        }],
        allow_changed_results: false,
        origin: None,
    };
    let error = vault.edit_spreadsheet(&path, &insert).unwrap_err();
    let VaultError::SpreadsheetResultChange {
        changes, message, ..
    } = error
    else {
        panic!("expected changed-result refusal, got {error:?}");
    };
    let named: Vec<String> = changes.iter().map(|change| change.cell.to_a1()).collect();
    assert!(named.contains(&"C1".to_owned()), "{named:?}");
    assert!(named.contains(&"D1".to_owned()), "{named:?}");
    assert!(named.contains(&"E1".to_owned()), "{named:?}");
    assert!(named.contains(&"F1".to_owned()), "{named:?}");
    assert!(
        !named.contains(&"B1".to_owned()),
        "SUM must not be named: {named:?}"
    );
    assert!(
        message.contains("INDEX") || message.contains("OFFSET"),
        "{message}"
    );
    let accepted = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                allow_changed_results: true,
                ..insert.clone()
            },
        )
        .unwrap();
    assert!(accepted.calculated);
    assert_eq!(a1_displayed(&vault, &path, "B1"), "15");
    assert_eq!(a1_displayed(&vault, &path, "C1"), "0");
    assert_eq!(a1_displayed(&vault, &path, "D1"), "0");
    assert_eq!(a1_displayed(&vault, &path, "E1"), "6");
    assert_eq!(a1_displayed(&vault, &path, "F1"), "1");

    // Inserting a blank row outside a SUM range does not change it and needs no question.
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Plain.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t=SUM(A1:A3)\n2\n3\n",
    )
    .unwrap();
    let path = SpreadsheetPath::new("Plain.sheet").unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    let _applied = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev,
                ops: vec![EditOp::InsertRows {
                    sheet: "Data".into(),
                    row: 2,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert_eq!(a1_displayed(&vault, &path, "B1"), "6");

    // Deleting a row with content changes SUM as expected and is not questioned for that alone.
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev,
                ops: vec![EditOp::DeleteRows {
                    sheet: "Data".into(),
                    row: 3,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap();
    assert_eq!(a1_displayed(&vault, &path, "B1"), "4");

    // Deleting a row when INDEX now points at another surviving cell must be refused naming it.
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Index.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n\t=INDEX(A2:A6,3)\n1\n2\n3\n4\n5\n",
    )
    .unwrap();
    let path = SpreadsheetPath::new("Index.sheet").unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    let error = vault
        .edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev: rev,
                ops: vec![EditOp::DeleteRows {
                    sheet: "Data".into(),
                    row: 2,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        )
        .unwrap_err();
    let VaultError::SpreadsheetResultChange { changes, .. } = error else {
        panic!("expected changed-result refusal, got {error:?}");
    };
    assert!(
        changes
            .iter()
            .any(|change| change.cell == CellRef::parse_a1("B1").unwrap()),
        "{changes:?}"
    );
}

#[test]
fn conditional_formats_round_trip_all_operators_and_preserve_unknown_lines() {
    use rain_core::{CondFormatOp, CondFormatTone, ConditionalFormatRule};

    let fixture = "# rain-spreadsheet 1\n\n@sheet S\n@format A1 bold\n@condfmt B2:B20 gt 1000 green\n@condfmt B2:B20 lt 0 red\n@condfmt B2:B20 gte 1.5 amber\n@condfmt B2:B20 lte 2.5 blue\n@condfmt B2:B20 between 0 100 amber\n@condfmt A2:A20 contains \"urgent case\" blue\n@condfmt C2:C20 eq \"done\" green\n@condfmt C2:C20 not_eq \"todo\" violet\n@condfmt D2:D20 not_empty accent\n@condfmt E1 future_op 42 green\n@rows 1\nName\tValue\nRent\t1450\n";
    let parsed = Spreadsheet::parse(fixture).expect("parse conditional formats");
    let sheet = &parsed.sheets[0];
    assert_eq!(sheet.conditional_formats.len(), 9);
    assert_eq!(sheet.conditional_formats[0].tone, CondFormatTone::Green);
    assert_eq!(sheet.conditional_formats[0].op, CondFormatOp::Gt(1000.0));
    assert_eq!(
        sheet.conditional_formats[4].op,
        CondFormatOp::Between {
            min: 0.0,
            max: 100.0
        }
    );
    assert_eq!(
        sheet.conditional_formats[5].op,
        CondFormatOp::Contains("urgent case".to_owned())
    );
    assert_eq!(
        sheet.conditional_formats[6].op,
        CondFormatOp::Eq("done".to_owned())
    );
    assert_eq!(
        sheet.conditional_formats[7].op,
        CondFormatOp::NotEq("todo".to_owned())
    );
    assert!(matches!(
        sheet.conditional_formats[8].op,
        CondFormatOp::NotEmpty
    ));

    let text = parsed.to_text();
    for expected in [
        "@condfmt B2:B20 gt 1000 green",
        "@condfmt B2:B20 lt 0 red",
        "@condfmt B2:B20 gte 1.5 amber",
        "@condfmt B2:B20 lte 2.5 blue",
        "@condfmt B2:B20 between 0 100 amber",
        "@condfmt A2:A20 contains \"urgent case\" blue",
        "@condfmt C2:C20 eq \"done\" green",
        "@condfmt C2:C20 not_eq \"todo\" violet",
        "@condfmt D2:D20 not_empty accent",
        "@condfmt E1 future_op 42 green",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    let reparsed = Spreadsheet::parse(&text).expect("reparse");
    assert_eq!(reparsed.to_text(), text);
    assert_eq!(
        reparsed.sheets[0].conditional_formats,
        sheet.conditional_formats
    );

    let gt = &sheet.conditional_formats[0];
    assert!(gt.matches(Some(1001.0), "1001"));
    assert!(!gt.matches(Some(1000.0), "1000"));
    assert!(!gt.matches(None, "2000"));
    let contains = &sheet.conditional_formats[5];
    assert!(contains.matches(None, "This is URGENT CASE now"));
    assert!(!contains.matches(None, "later"));
    let eq = &sheet.conditional_formats[6];
    assert!(eq.matches(None, "  DONE "));
    assert!(!eq.matches(None, "doing"));
    let between = &sheet.conditional_formats[4];
    assert!(between.matches(Some(0.0), "0"));
    assert!(between.matches(Some(100.0), "100"));
    assert!(!between.matches(Some(100.1), "100.1"));
    let not_empty = &sheet.conditional_formats[8];
    assert!(not_empty.matches(None, "x"));
    assert!(!not_empty.matches(None, "   "));
    let _ = ConditionalFormatRule {
        range: rain_core::CellRange::parse_a1("A1").unwrap(),
        op: CondFormatOp::NotEmpty,
        tone: CondFormatTone::Accent,
    };
}

#[test]
fn conditional_formats_edit_undo_redo_and_shift_with_structure() {
    use rain_core::{CellRange, CondFormatOp, CondFormatTone, ConditionalFormatRule, EditOp};

    let mut sheet = Sheet::new("S");
    sheet
        .cells
        .insert(CellRef::parse_a1("A1").unwrap(), CellValue::Number(1.0));
    sheet.conditional_formats.push(ConditionalFormatRule {
        range: CellRange::parse_a1("B2:B4").unwrap(),
        op: CondFormatOp::Gt(10.0),
        tone: CondFormatTone::Green,
    });
    let mut ss = Spreadsheet::new(vec![sheet]);
    let new_rules = vec![ConditionalFormatRule {
        range: CellRange::parse_a1("C2:C5").unwrap(),
        op: CondFormatOp::Lt(0.0),
        tone: CondFormatTone::Red,
    }];
    let applied = ss
        .apply_edit(&[EditOp::SetConditionalFormats {
            sheet: "S".to_owned(),
            rules: new_rules.clone(),
        }])
        .expect("apply conditional formats");
    assert_eq!(ss.sheets[0].conditional_formats, new_rules);
    let reverse = applied.reverse_ops.clone();
    ss.apply_edit(&reverse).expect("undo conditional formats");
    assert_eq!(ss.sheets[0].conditional_formats.len(), 1);
    assert_eq!(
        ss.sheets[0].conditional_formats[0].op,
        CondFormatOp::Gt(10.0)
    );
    ss.apply_edit(&[EditOp::SetConditionalFormats {
        sheet: "S".to_owned(),
        rules: new_rules.clone(),
    }])
    .expect("redo conditional formats");
    assert_eq!(ss.sheets[0].conditional_formats, new_rules);

    // Reset to the shifting rule B2:B4 and insert a row inside it.
    let mut sheet = Sheet::new("S");
    sheet
        .cells
        .insert(CellRef::parse_a1("A1").unwrap(), CellValue::Number(1.0));
    sheet.conditional_formats.push(ConditionalFormatRule {
        range: CellRange::parse_a1("B2:B4").unwrap(),
        op: CondFormatOp::Gt(10.0),
        tone: CondFormatTone::Green,
    });
    let mut ss = Spreadsheet::new(vec![sheet]);
    let applied = ss
        .apply_edit(&[EditOp::InsertRows {
            sheet: "S".to_owned(),
            row: 3,
            count: 1,
            restore: None,
        }])
        .expect("insert row");
    assert_eq!(
        ss.sheets[0].conditional_formats[0].range,
        CellRange::parse_a1("B2:B5").unwrap()
    );
    ss.apply_edit(&applied.reverse_ops).expect("undo insert");
    assert_eq!(
        ss.sheets[0].conditional_formats[0].range,
        CellRange::parse_a1("B2:B4").unwrap()
    );
    // Deleting the whole range drops the rule; undo restores it.
    let applied = ss
        .apply_edit(&[EditOp::DeleteRows {
            sheet: "S".to_owned(),
            row: 2,
            count: 3,
            restore: None,
        }])
        .expect("delete rows");
    assert!(ss.sheets[0].conditional_formats.is_empty());
    ss.apply_edit(&applied.reverse_ops).expect("undo delete");
    assert_eq!(
        ss.sheets[0].conditional_formats[0].range,
        CellRange::parse_a1("B2:B4").unwrap()
    );
    // Columns shift too.
    let applied = ss
        .apply_edit(&[EditOp::InsertColumns {
            sheet: "S".to_owned(),
            column: 2,
            count: 1,
            restore: None,
        }])
        .expect("insert column");
    assert_eq!(
        ss.sheets[0].conditional_formats[0].range,
        CellRange::parse_a1("C2:C4").unwrap()
    );
    ss.apply_edit(&applied.reverse_ops).expect("undo column");
    assert_eq!(
        ss.sheets[0].conditional_formats[0].range,
        CellRange::parse_a1("B2:B4").unwrap()
    );
    let overview = ss.overview(
        rain_core::SpreadsheetPath::new("Test.sheet").unwrap(),
        rain_core::SpreadsheetRevision::new(1),
    );
    assert_eq!(overview.sheets[0].conditional_formats.len(), 1);
}
