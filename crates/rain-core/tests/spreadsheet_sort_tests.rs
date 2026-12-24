use rain_core::{
    CellRange, CellRef, CellValue, EditOp, Sheet, SortColumn, SortDirection, Spreadsheet,
};

fn put(sheet: &mut Sheet, a1: &str, value: CellValue) {
    sheet.cells.insert(CellRef::parse_a1(a1).unwrap(), value);
}

fn text(value: &str) -> CellValue {
    CellValue::Text(value.to_owned())
}

fn num(value: f64) -> CellValue {
    CellValue::Number(value)
}

fn sort_op(range: &str, columns: Vec<(u32, SortDirection)>, heading_row: bool) -> EditOp {
    EditOp::Sort {
        sheet: "Data".to_owned(),
        range: CellRange::parse_a1(range).unwrap(),
        columns: columns
            .into_iter()
            .map(|(column, direction)| SortColumn { column, direction })
            .collect(),
        heading_row,
        restore: None,
    }
}

#[test]
fn sort_orders_rows_keeps_heading_and_is_stable() {
    let mut sheet = Sheet::new("Data");
    for (cell, value) in [
        ("A1", text("Item")),
        ("B1", text("Amount")),
        ("A2", text("Bob")),
        ("B2", num(20.0)),
        ("A3", text("alice")),
        ("B3", num(5.0)),
        ("A4", text("Item 2")),
        ("B4", num(10.0)),
        ("A5", text("Item 10")),
        ("B5", num(3.0)),
    ] {
        put(&mut sheet, cell, value);
    }
    let mut book = Spreadsheet::new(vec![sheet]);

    book.apply_edit(&[sort_op("A1:B5", vec![(2, SortDirection::Asc)], true)])
        .unwrap();
    let (first_col, first_amount) = {
        let sheet = book.sheet("Data").unwrap();
        let column = |col: u32| -> Vec<String> {
            (1..=5)
                .map(|row| match sheet.cells.get(&CellRef::new(row, col)) {
                    Some(CellValue::Text(t)) => t.clone(),
                    Some(CellValue::Number(n)) => format!("{n}"),
                    other => panic!("unexpected {other:?}"),
                })
                .collect()
        };
        (column(1), column(2))
    };
    assert_eq!(first_col, ["Item", "Item 10", "alice", "Item 2", "Bob"]);
    assert_eq!(first_amount, ["Amount", "3", "5", "10", "20"]);

    // Sorting the same range again by the same column changes nothing.
    book.apply_edit(&[sort_op("A1:B5", vec![(2, SortDirection::Asc)], true)])
        .unwrap();
    let sheet = book.sheet("Data").unwrap();
    let column_again = |col: u32| -> Vec<String> {
        (1..=5)
            .map(|row| match sheet.cells.get(&CellRef::new(row, col)) {
                Some(CellValue::Text(t)) => t.clone(),
                Some(CellValue::Number(n)) => format!("{n}"),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    };
    assert_eq!(first_col, column_again(1));
    assert_eq!(first_amount, column_again(2));
}

#[test]
fn sort_orders_types_dates_accents_naturals_and_blanks_last_both_ways() {
    let mut sheet = Sheet::new("Data");
    let date = rain_core::SpreadsheetDate::parse("2020-01-02").unwrap();
    for (cell, value) in [
        ("A1", text("Item")),
        ("A2", num(5.0)),
        ("A3", text("beta 10")),
        ("A4", CellValue::Bool(false)),
        ("A5", CellValue::Bool(true)),
        ("A6", text("Beta 2")),
        ("A7", text("éclair")),
        ("A8", CellValue::Date(date)),
        ("A9", CellValue::Formula("=1/0".into())),
        // A10 blank
        ("A11", num(-2.0)),
        ("A12", text("eclair")),
    ] {
        put(&mut sheet, cell, value);
    }
    let mut book = Spreadsheet::new(vec![sheet]);
    book.apply_edit(&[sort_op("A1:A12", vec![(1, SortDirection::Asc)], true)])
        .unwrap();
    let sheet = book.sheet("Data").unwrap();
    let shown: Vec<String> = (1..=12)
        .map(|row| match sheet.cells.get(&CellRef::new(row, 1)) {
            Some(value) => value.to_string(),
            None => "<blank>".to_owned(),
        })
        .collect();
    assert_eq!(
        shown,
        [
            "Item",
            "-2",
            "5",
            "2020-01-02",
            "Beta 2",
            "beta 10",
            "éclair",
            "eclair",
            "FALSE",
            "TRUE",
            "=1/0",
            "<blank>"
        ]
    );

    book.apply_edit(&[sort_op("A1:A12", vec![(1, SortDirection::Desc)], true)])
        .unwrap();
    let sheet = book.sheet("Data").unwrap();
    let shown: Vec<String> = (1..=12)
        .map(|row| match sheet.cells.get(&CellRef::new(row, 1)) {
            Some(value) => value.to_string(),
            None => "<blank>".to_owned(),
        })
        .collect();
    assert_eq!(shown[0], "Item");
    assert_eq!(shown[11], "<blank>");
    assert_eq!(shown[1], "=1/0");
    assert!(shown.contains(&"2020-01-02".to_owned()));
    // Equal folded text kept its original order.
    let eclair = shown.iter().position(|v| v == "eclair").unwrap();
    let accented = shown.iter().position(|v| v == "éclair").unwrap();
    assert!(accented < eclair);
}

#[test]
fn sort_moves_formats_kept_values_rows_and_leaves_whole_columns_tidy() {
    let mut sheet = Sheet::new("Data");
    for (cell, value) in [
        ("A1", text("Name")),
        ("B1", text("Value")),
        ("A2", text("one")),
        ("B2", num(2.0)),
        ("A3", text("two")),
        ("B3", num(1.0)),
        ("A4", text("three")),
        ("B4", num(3.0)),
    ] {
        put(&mut sheet, cell, value);
    }
    sheet.kept_values.insert(
        CellRef::parse_a1("A3").unwrap(),
        "=WEBSERVICE(\"x\")".into(),
    );
    sheet.formats = vec![
        rain_core::FormatRule {
            target: rain_core::FormatRange::Columns { from: 2, to: 2 },
            format: rain_core::CellFormat {
                fill: Some(rain_core::ColorChoice::Named(rain_core::NamedColor::Blue)),
                ..Default::default()
            },
        },
        rain_core::FormatRule {
            target: rain_core::FormatRange::Rows { from: 3, to: 3 },
            format: rain_core::CellFormat {
                bold: Some(true),
                ..Default::default()
            },
        },
        rain_core::FormatRule {
            target: rain_core::FormatRange::Cells(CellRange::parse_a1("A3").unwrap()),
            format: rain_core::CellFormat {
                italic: Some(true),
                ..Default::default()
            },
        },
    ];
    let before = book_text(&sheet);
    let mut book = Spreadsheet::new(vec![sheet]);
    let applied = book
        .apply_edit(&[sort_op("A1:B4", vec![(2, SortDirection::Asc)], true)])
        .unwrap();
    let sheet = book.sheet("Data").unwrap();
    // Row with value 1 ("two", old row 3) moved to row 2; its kept value and row format followed.
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&text("two"))
    );
    assert!(
        sheet
            .kept_values
            .contains_key(&CellRef::parse_a1("A2").unwrap())
    );
    assert!(sheet.cell_format(CellRef::parse_a1("A2").unwrap()).bold);
    assert!(!sheet.cell_format(CellRef::parse_a1("A3").unwrap()).bold);
    // The partial cell rule on A3 followed old row 3 (value 1) to row 2.
    assert!(sheet.cell_format(CellRef::parse_a1("A2").unwrap()).italic);
    assert!(!sheet.cell_format(CellRef::parse_a1("A3").unwrap()).italic);
    assert!(!sheet.cell_format(CellRef::parse_a1("A4").unwrap()).italic);
    // Whole-column rule stays one column rule.
    let column_rules = sheet
        .formats
        .iter()
        .filter(|rule| {
            matches!(
                rule.target,
                rain_core::FormatRange::Columns { from: 2, to: 2 }
            )
        })
        .count();
    assert_eq!(column_rules, 1);
    // Every cell in column B still has the blue fill.
    for row in 1..=4 {
        let fill = sheet.cell_format(CellRef::new(row, 2)).fill;
        assert_eq!(fill, Some(rain_core::NamedColor::Blue));
    }

    // Undo restores exact bytes.
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    let mut undo = book.clone();
    undo.apply_edit(&reverse.ops).unwrap();
    assert_eq!(book_text(undo.sheet("Data").unwrap()), before);
}

fn book_text(sheet: &Sheet) -> String {
    Spreadsheet::new(vec![sheet.clone()]).to_text()
}

#[test]
fn sort_moves_own_row_reference_and_refuses_cross_row_formula() {
    let mut sheet = Sheet::new("Data");
    for (cell, value) in [
        ("A1", text("Name")),
        ("B1", text("Qty")),
        ("C1", text("Total")),
        ("A2", text("b")),
        ("B2", num(2.0)),
        ("C2", CellValue::Formula("=B2*10+$B$2+SUM(A2:B2)".into())),
        ("A3", text("a")),
        ("B3", num(1.0)),
        ("C3", CellValue::Formula("=B3*10".into())),
        ("D1", CellValue::Formula("=B2".into())),
    ] {
        put(&mut sheet, cell, value);
    }
    let mut book = Spreadsheet::new(vec![sheet]);
    book.apply_edit(&[sort_op("A1:C3", vec![(2, SortDirection::Asc)], true)])
        .unwrap();
    let sheet = book.sheet("Data").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&text("a"))
    );
    let moved_formula = match sheet.cells.get(&CellRef::parse_a1("C3").unwrap()) {
        Some(CellValue::Formula(text)) => text.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(moved_formula, "=B3*10+$B$3+SUM(A3:B3)");
    // Outside formula keeps its address.
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D1").unwrap()),
        Some(&CellValue::Formula("=B2".into()))
    );

    // Cross-row formula inside the range is refused and names the cell.
    let mut bad = Sheet::new("Data");
    for (cell, value) in [
        ("A1", num(2.0)),
        ("B1", CellValue::Formula("=A2".into())),
        ("A2", num(1.0)),
        ("B2", num(9.0)),
    ] {
        put(&mut bad, cell, value);
    }
    let mut book = Spreadsheet::new(vec![bad]);
    let err = book
        .apply_edit(&[sort_op("A1:B2", vec![(1, SortDirection::Asc)], false)])
        .unwrap_err();
    assert!(err.0.contains("B1"), "{}", err.0);
    assert!(err.0.contains("another row"), "{}", err.0);
}

#[test]
fn sort_refuses_range_that_cuts_through_a_spill() {
    let mut sheet = Sheet::new("Data");
    put(&mut sheet, "A1", CellValue::Formula("=SEQUENCE(3)".into()));
    put(&mut sheet, "B1", num(1.0));
    put(&mut sheet, "B2", num(2.0));
    put(&mut sheet, "B3", num(3.0));
    let mut book = Spreadsheet::new(vec![sheet]);
    let err = book
        .apply_edit(&[sort_op("A1:B2", vec![(2, SortDirection::Asc)], false)])
        .unwrap_err();
    assert!(err.0.contains("spill"), "{}", err.0);
    assert!(err.0.contains("cuts through"), "{}", err.0);
}

#[test]
fn sort_moves_preserved_lines_with_their_rows_and_keeps_format_anchors() {
    let source = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:B1 bold\n@future after one format\n@rows 1\nName\tValue\nc\t3\n# about b\n@future about b\n@rows 3\nb\t1\n@rows 4\na\t2\n";
    let mut book = Spreadsheet::parse(source).unwrap();
    let applied = book
        .apply_edit(&[sort_op("A1:B4", vec![(2, SortDirection::Asc)], true)])
        .unwrap();
    let after = book.to_text();
    assert!(after.contains("@future after one format"), "{after}");
    assert!(after.contains("# about b\n@future about b"), "{after}");
    // Rows sorted: a/2, b/1, c/3; the preserved line that was before old row 3
    // follows that row to row 2.
    let parsed_after = Spreadsheet::parse(&after).unwrap();
    let sheet = parsed_after.sheet("Data").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&text("b"))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A3").unwrap()),
        Some(&text("a"))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&text("c"))
    );
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    book.apply_edit(&reverse.ops).unwrap();
    assert_eq!(
        book.to_text(),
        Spreadsheet::parse(source).unwrap().to_text()
    );
}

#[test]
fn sort_keeps_whole_row_references_and_rejects_partial_row_overlap_plainly() {
    let mut sheet = Sheet::new("Data");
    for (cell, value) in [
        ("A1", num(2.0)),
        ("B1", CellValue::Formula("=SUM($1:$1)".into())),
        ("A2", num(1.0)),
        ("B2", CellValue::Formula("=SUM($2:$2)".into())),
    ] {
        put(&mut sheet, cell, value);
    }
    let mut book = Spreadsheet::new(vec![sheet]);
    book.apply_edit(&[sort_op("A1:B2", vec![(1, SortDirection::Asc)], false)])
        .unwrap();
    let sheet = book.sheet("Data").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&CellValue::Formula("=SUM($1:$1)".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&CellValue::Formula("=SUM($2:$2)".into()))
    );
    let mut bad = Sheet::new("Data");
    put(&mut bad, "A1", num(2.0));
    put(&mut bad, "B1", CellValue::Formula("=SUM(B1:B2)".into()));
    put(&mut bad, "A2", num(1.0));
    let mut book = Spreadsheet::new(vec![bad]);
    let err = book
        .apply_edit(&[sort_op("A1:B2", vec![(1, SortDirection::Asc)], false)])
        .unwrap_err();
    assert!(err.0.contains("B1"), "{}", err.0);
    assert!(err.0.contains("another row"), "{}", err.0);
}
