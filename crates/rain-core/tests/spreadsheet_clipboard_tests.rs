use rain_core::{
    CellRange, CellRef, CellValue, ClipboardBlock, EditOp, Spreadsheet, adjust_formula,
    block_from_tsv, copy_block, decode_tsv, encode_tsv,
};

fn cell(a1: &str) -> CellRef {
    CellRef::parse_a1(a1).unwrap()
}
fn range(a1: &str) -> CellRange {
    CellRange::parse_a1(a1).unwrap()
}
fn sheet(text: &str) -> Spreadsheet {
    Spreadsheet::parse(text).unwrap()
}

#[test]
fn adjusts_relative_references_and_keeps_fixed_parts() {
    assert_eq!(adjust_formula("=A1+$B$2+c3", 1, 0), "=A2+$B$2+c4");
    assert_eq!(adjust_formula("=SUM(A1:B2)", 2, 3), "=SUM(D3:E4)");
    assert_eq!(
        adjust_formula("=SUM(A:A)+SUM(1:1)", 1, 2),
        "=SUM(C:C)+SUM(2:2)"
    );
    assert_eq!(
        adjust_formula("=SUM($A:$B)+SUM($1:$2)", 5, 5),
        "=SUM($A:$B)+SUM($1:$2)"
    );
    assert_eq!(
        adjust_formula("=Other!A1+'A1'!B2", 1, 1),
        "=Other!B2+'A1'!C3"
    );
    assert_eq!(
        adjust_formula(r#"=A1&\"A1\"&\"'A1'!B2\""#, 1, 1),
        r#"=B2&\"A1\"&\"'A1'!B2\""#
    );
    assert_eq!(adjust_formula("=A1#+SUM(B1#)", 1, 0), "=A2#+SUM(B2#)");
    assert_eq!(adjust_formula("=A1", -1, 0), "=#REF!");
    assert_eq!(adjust_formula("=A1:B2", 0, -1), "=#REF!");
    assert_eq!(adjust_formula("=$A$1", -1, 0), "=$A$1");
    assert_eq!(adjust_formula("=LOG10(A1)", 1, 0), "=LOG10(A2)");
}

#[test]
fn copy_keeps_contents_formulas_kept_values_and_resolved_formatting() {
    let mut s = sheet(
        "# rain-spreadsheet 1\n\n@sheet S\n@format A:A bold\n@format 2:2 fill=blue\n@kept C1 =WEBSERVICE(A1)\n@rows 1\n1\t=A1+1\t9\n2\t=B1*2\t\n",
    );
    // Kept cell's stored last value.
    s.sheets[0].cells.insert(cell("C1"), CellValue::Number(9.0));
    s.sheets[0]
        .kept_values
        .insert(cell("C1"), "=WEBSERVICE(A1)".into());
    let block = copy_block(&s, "S", range("A1:C2")).unwrap();
    assert_eq!(block.rows, 2);
    assert_eq!(block.columns, 3);
    assert!(block.carries_formats);
    // Kept holds last value and kept formula.
    let kept = block
        .cells
        .iter()
        .find(|c| c.row == 0 && c.column == 2)
        .unwrap();
    assert_eq!(kept.value, Some(CellValue::Number(9.0)));
    assert_eq!(kept.kept.as_deref(), Some("=WEBSERVICE(A1)"));
    // Formatting clipped: column rule covers A1:A2, row rule covers A2:C2.
    assert!(block.formats.len() >= 2);
    // Paste to D4, formulas adjust by (+3,+3).
    let mut target = s.clone();
    let op = EditOp::Paste {
        sheet: "S".into(),
        at: cell("D4"),
        block,
        tiles_rows: 1,
        tiles_cols: 1,
    };
    let before = target.to_text();
    let applied = target.apply_edit(&[op]).unwrap();
    let out = target.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("D4")), Some(&CellValue::Number(1.0)));
    assert_eq!(
        out.cells.get(&cell("E4")),
        Some(&CellValue::Formula("=D4+1".into()))
    );
    assert_eq!(out.cells.get(&cell("F4")), Some(&CellValue::Number(9.0)));
    assert_eq!(
        out.kept_values.get(&cell("F4")).map(String::as_str),
        Some("=WEBSERVICE(D4)")
    );
    assert_eq!(
        out.cells.get(&cell("E5")),
        Some(&CellValue::Formula("=E4*2".into()))
    );
    // Resolved formatting on pasted cells follows source: bold from column rule, fill from row rule.
    assert!(out.cell_format(cell("D5")).bold);
    assert!(out.cell_format(cell("E5")).fill.is_some());
    // Undo restores bytes.
    let reverse = &applied.reverse_ops;
    target.apply_edit(reverse).unwrap();
    assert_eq!(target.to_text(), before);
}

#[test]
fn paste_tiles_an_exact_multiple_and_fills_with_one_value() {
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t2\n");
    let block = copy_block(&s, "S", range("A1:B1")).unwrap();
    let op = EditOp::Paste {
        sheet: "S".into(),
        at: cell("A3"),
        block: block.clone(),
        tiles_rows: 2,
        tiles_cols: 2,
    };
    s.apply_edit(&[op]).unwrap();
    let out = s.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("B4")), Some(&CellValue::Number(2.0)));
    let one = copy_block(&s, "S", range("A1")).unwrap();
    s.apply_edit(&[EditOp::Paste {
        sheet: "S".into(),
        at: cell("D1"),
        block: one,
        tiles_rows: 3,
        tiles_cols: 1,
    }])
    .unwrap();
    let out = s.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("D3")), Some(&CellValue::Number(1.0)));
}

#[test]
fn cut_moves_cells_and_following_formulas_but_keeps_moved_formulas() {
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t=A1\t=SUM(A1:A2)\n2\t\t\n");
    s.sheets[0].cells.insert(cell("B2"), CellValue::Number(5.0));
    let mut block = copy_block(&s, "S", range("A1:A2")).unwrap();
    block.mark_cut();
    let before = s.to_text();
    let op = EditOp::Paste {
        sheet: "S".into(),
        at: cell("C3"),
        block,
        tiles_rows: 1,
        tiles_cols: 1,
    };
    let applied = s.apply_edit(&[op]).unwrap();
    let out = s.sheet("S").unwrap();
    assert!(!out.cells.contains_key(&cell("A1")));
    assert!(!out.cells.contains_key(&cell("A2")));
    assert_eq!(out.cells.get(&cell("C3")), Some(&CellValue::Number(1.0)));
    // Formula in moved cell keeps its reference.
    assert_eq!(
        out.cells.get(&cell("B1")),
        Some(&CellValue::Formula("=C3".into()))
    );
    // Formula elsewhere pointing at moved cells follows them.
    assert_eq!(
        out.cells.get(&cell("C1")),
        Some(&CellValue::Formula("=SUM(C3:C4)".into()))
    );
    s.apply_edit(&applied.reverse_ops).unwrap();
    assert_eq!(s.to_text(), before);
}

#[test]
fn cut_refuses_when_source_changed() {
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n");
    let mut block = copy_block(&s, "S", range("A1")).unwrap();
    block.mark_cut();
    s.sheets[0].cells.insert(cell("A1"), CellValue::Number(2.0));
    let op = EditOp::Paste {
        sheet: "S".into(),
        at: cell("B1"),
        block,
        tiles_rows: 1,
        tiles_cols: 1,
    };
    let err = s.apply_edit(&[op]).unwrap_err();
    assert!(err.to_string().contains("changed since"), "{err}");
}

#[test]
fn paste_refuses_bounds_and_spilled_cells() {
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n");
    let block = copy_block(&s, "S", range("A1")).unwrap();
    let before = s.to_text();
    let err = s
        .apply_edit(&[EditOp::Paste {
            sheet: "S".into(),
            at: cell("XFD1"),
            block: block.clone(),
            tiles_rows: 1,
            tiles_cols: 2,
        }])
        .unwrap_err();
    assert!(err.to_string().contains("XFD"), "{err}");
    assert_eq!(s.to_text(), before);

    let mut spilled = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=SEQUENCE(2,2)\n");
    let before = spilled.to_text();
    let block = copy_block(&spilled, "S", range("A1")).unwrap();
    let err = spilled
        .apply_edit(&[EditOp::Paste {
            sheet: "S".into(),
            at: cell("B2"),
            block,
            tiles_rows: 1,
            tiles_cols: 1,
        }])
        .unwrap_err();
    assert!(err.to_string().contains("spill"), "{err}");
    assert_eq!(spilled.to_text(), before);
}

#[test]
fn fill_series_dates_text_names_formulas_and_formatting() {
    let mut s = sheet(
        "# rain-spreadsheet 1

@sheet S
@columns A=120
@format A1 bold
@rows 1
1	2026-01-31	Item 01	Jan	Mon	=B1	=A1+1
	2026-02-28
",
    );
    let ops = vec![
        EditOp::Fill {
            sheet: "S".into(),
            source: range("F1:F1"),
            target: range("F2:F4"),
            skip_rows: Vec::new(),
        },
        EditOp::Fill {
            sheet: "S".into(),
            source: range("G1:G1"),
            target: range("G2:G4"),
            skip_rows: Vec::new(),
        },
    ];
    let applied = s.apply_edit(&ops).unwrap();
    let out = s.sheet("S").unwrap();
    assert_eq!(
        out.cells.get(&cell("F2")),
        Some(&CellValue::Formula("=B2".into()))
    );
    assert_eq!(
        out.cells.get(&cell("F4")),
        Some(&CellValue::Formula("=B4".into()))
    );
    assert_eq!(
        out.cells.get(&cell("G2")),
        Some(&CellValue::Formula("=A2+1".into()))
    );
    let before = s.to_text();
    s.apply_edit(&applied.reverse_ops).unwrap();
    assert_ne!(s.to_text(), before);

    // Series columns B:E fill down.
    let mut ops: Vec<EditOp> = ["C", "D", "E"]
        .into_iter()
        .map(|col| EditOp::Fill {
            sheet: "S".into(),
            source: range(&format!("{col}1:{col}1")),
            target: range(&format!("{col}2:{col}4")),
            skip_rows: Vec::new(),
        })
        .collect();
    ops.push(EditOp::Fill {
        sheet: "S".into(),
        source: range("B1:B2"),
        target: range("B3:B4"),
        skip_rows: Vec::new(),
    });
    s.apply_edit(&ops).unwrap();
    let out = s.sheet("S").unwrap();
    let date = |a1: &str| match out.cells.get(&cell(a1)) {
        Some(CellValue::Date(date)) => date.to_iso(),
        other => panic!("{a1}: {other:?}"),
    };
    assert_eq!(date("B3"), "2026-03-31");
    assert_eq!(date("B4"), "2026-04-30");
    assert_eq!(
        out.cells.get(&cell("C2")),
        Some(&CellValue::Text("Item 02".into()))
    );
    assert_eq!(
        out.cells.get(&cell("D2")),
        Some(&CellValue::Text("Feb".into()))
    );
    assert_eq!(
        out.cells.get(&cell("E2")),
        Some(&CellValue::Text("Tue".into()))
    );
}

#[test]
fn tsv_round_trips_tabs_newlines_and_quotes() {
    let rows = vec![
        vec!["a\tb".to_owned(), "line\nbreak".to_owned()],
        vec!["say \"hi\"".to_owned(), "plain".to_owned()],
    ];
    let text = encode_tsv(&rows);
    assert_eq!(decode_tsv(&text), rows);
    let block: ClipboardBlock =
        block_from_tsv(&rows, |field| Some(CellValue::Text(field.to_owned())));
    assert_eq!(block.rows, 2);
    assert_eq!(block.columns, 2);
}

#[test]
fn fill_copies_formatting_and_fills_up_left_and_repeats_non_series() {
    let mut s =
        sheet("# rain-spreadsheet 1\n\n@sheet S\n@format A1 bold\n@rows 1\n\t\t10\t20\t\t\n5\n6\n");
    // Horizontal series right.
    s.apply_edit(&[EditOp::Fill {
        sheet: "S".into(),
        source: range("C1:D1"),
        target: range("E1:F1"),
        skip_rows: Vec::new(),
    }])
    .unwrap();
    assert_eq!(
        s.sheet("S").unwrap().cells.get(&cell("F1")),
        Some(&CellValue::Number(40.0))
    );
    // Vertical series up from rows 2..3 to row 1.
    s.apply_edit(&[EditOp::Fill {
        sheet: "S".into(),
        source: range("A2:A3"),
        target: range("A1:A1"),
        skip_rows: Vec::new(),
    }])
    .unwrap();
    assert_eq!(
        s.sheet("S").unwrap().cells.get(&cell("A1")),
        Some(&CellValue::Number(4.0))
    );
    // Bold formatting from A1 fills down to A2:A3.
    let mut t = sheet("# rain-spreadsheet 1\n\n@sheet S\n@format A1 bold\n@rows 1\n1\n1\n");
    t.apply_edit(&[EditOp::Fill {
        sheet: "S".into(),
        source: range("A1:A1"),
        target: range("A2:A3"),
        skip_rows: Vec::new(),
    }])
    .unwrap();
    assert!(t.sheet("S").unwrap().cell_format(cell("A3")).bold);
    // Non-constant numbers repeat the source pattern.
    let mut p = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n2\n4\n");
    p.apply_edit(&[EditOp::Fill {
        sheet: "S".into(),
        source: range("A1:A3"),
        target: range("A4:A6"),
        skip_rows: Vec::new(),
    }])
    .unwrap();
    assert_eq!(
        p.sheet("S").unwrap().cells.get(&cell("A4")),
        Some(&CellValue::Number(1.0))
    );
    assert_eq!(
        p.sheet("S").unwrap().cells.get(&cell("A6")),
        Some(&CellValue::Number(4.0))
    );
}

#[test]
fn number_fills_round_to_fifteen_significant_digits() {
    let fill = |s: &mut Spreadsheet, source: &str, target: &str| {
        s.apply_edit(&[EditOp::Fill {
            sheet: "S".into(),
            source: range(source),
            target: range(target),
            skip_rows: Vec::new(),
        }])
        .unwrap();
    };
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n0.1\n0.2\n");
    fill(&mut s, "A1:A2", "A3:A5");
    let out = s.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("A3")), Some(&CellValue::Number(0.3)));
    assert_eq!(out.cells.get(&cell("A4")), Some(&CellValue::Number(0.4)));
    assert_eq!(out.cells.get(&cell("A5")), Some(&CellValue::Number(0.5)));
    assert!(!s.to_text().contains("30000000000000004"));

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1.1\n1.2\n");
    fill(&mut s, "A1:A2", "A3:A4");
    let out = s.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("A3")), Some(&CellValue::Number(1.3)));
    assert_eq!(out.cells.get(&cell("A4")), Some(&CellValue::Number(1.4)));

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n0.0000001\n0.0000002\n");
    fill(&mut s, "A1:A2", "A3:A5");
    let out = s.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("A3")), Some(&CellValue::Number(3e-7)));
    assert_eq!(out.cells.get(&cell("A4")), Some(&CellValue::Number(4e-7)));

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1000000000.1\n1000000000.2\n");
    fill(&mut s, "A1:A2", "A3:A4");
    let out = s.sheet("S").unwrap();
    assert_eq!(
        out.cells.get(&cell("A3")),
        Some(&CellValue::Number(1000000000.3))
    );
    assert_eq!(
        out.cells.get(&cell("A4")),
        Some(&CellValue::Number(1000000000.4))
    );

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n3\n");
    fill(&mut s, "A1:A2", "A3:A4");
    let out = s.sheet("S").unwrap();
    assert_eq!(out.cells.get(&cell("A3")), Some(&CellValue::Number(1.0)));
    assert_eq!(out.cells.get(&cell("A4")), Some(&CellValue::Number(-1.0)));

    // Filling upwards.
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 2\n0.2\n0.3\n");
    fill(&mut s, "A2:A3", "A1:A1");
    assert_eq!(
        s.sheet("S").unwrap().cells.get(&cell("A1")),
        Some(&CellValue::Number(0.1))
    );

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n2\n3\n");
    fill(&mut s, "A1:A2", "A3:A6");
    let out = s.sheet("S").unwrap();
    for (a1, n) in [("A3", 4.0), ("A4", 5.0), ("A5", 6.0), ("A6", 7.0)] {
        assert_eq!(out.cells.get(&cell(a1)), Some(&CellValue::Number(n)));
    }
}

#[test]
fn quarter_fills_continue_and_wrap_with_years() {
    let fill = |s: &mut Spreadsheet, source: &str, target: &str| {
        s.apply_edit(&[EditOp::Fill {
            sheet: "S".into(),
            source: range(source),
            target: range(target),
            skip_rows: Vec::new(),
        }])
        .unwrap();
    };
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nQ1\nQ2\n");
    fill(&mut s, "A1:A2", "A3:A4");
    let out = s.sheet("S").unwrap();
    assert_eq!(
        out.cells.get(&cell("A3")),
        Some(&CellValue::Text("Q3".into()))
    );
    assert_eq!(
        out.cells.get(&cell("A4")),
        Some(&CellValue::Text("Q4".into()))
    );
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nQ4\n");
    fill(&mut s, "A1:A1", "A2:A3");
    let out = s.sheet("S").unwrap();
    assert_eq!(
        out.cells.get(&cell("A2")),
        Some(&CellValue::Text("Q1".into()))
    );
    assert_eq!(
        out.cells.get(&cell("A3")),
        Some(&CellValue::Text("Q2".into()))
    );

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nQ4 2026\n");
    fill(&mut s, "A1:A1", "A2:A2");
    assert_eq!(
        s.sheet("S").unwrap().cells.get(&cell("A2")),
        Some(&CellValue::Text("Q1 2027".into()))
    );

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 2\nQ3 2026\nQ4 2026\n");
    fill(&mut s, "A2:A3", "A4:A5");
    let out = s.sheet("S").unwrap();
    assert_eq!(
        out.cells.get(&cell("A4")),
        Some(&CellValue::Text("Q1 2027".into()))
    );
    assert_eq!(
        out.cells.get(&cell("A5")),
        Some(&CellValue::Text("Q2 2027".into()))
    );

    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 2\nQ1 2027\nQ2 2027\n");
    fill(&mut s, "A2:A3", "A1:A1");
    assert_eq!(
        s.sheet("S").unwrap().cells.get(&cell("A1")),
        Some(&CellValue::Text("Q4 2026".into()))
    );
}

#[test]
fn combined_batch_clipboard_ops_share_the_100000_cell_limit() {
    let mut s = sheet("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t\t1\n");
    let ops = vec![
        EditOp::Fill {
            sheet: "S".into(),
            source: range("A1"),
            target: range("A2:A50002"),
            skip_rows: Vec::new(),
        },
        EditOp::Fill {
            sheet: "S".into(),
            source: range("C1"),
            target: range("C2:C50002"),
            skip_rows: Vec::new(),
        },
    ];
    let before = s.to_text();
    let err = s.apply_edit(&ops).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("100000") && text.contains("maximum"),
        "{text}"
    );
    assert_eq!(s.to_text(), before);
}

#[test]
fn copying_reports_when_spilled_results_were_not_calculated() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = rain_core::SpreadsheetPath::new("Slow.sheet").unwrap();
    let initial = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\n=SEQUENCE(3)\t=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)\n";
    std::fs::write(tmp.path().join("Slow.sheet"), initial).unwrap();
    let vault = rain_core::Vault::open(tmp.path()).unwrap();
    vault.set_spreadsheet_calculation_timeout(std::time::Duration::from_millis(25));
    let err = vault
        .read_spreadsheet_clipboard(&path, "Sheet1", range("A2:A3"))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("not calculated") && err.contains("took too long"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("Slow.sheet")).unwrap(),
        initial
    );
}

#[test]
fn clipboard_copies_spilled_dates_with_their_shown_format() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = rain_core::SpreadsheetPath::new("Spill.sheet").unwrap();
    std::fs::write(
        tmp.path().join("Spill.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S\n@format A1 \"yyyy-mm-dd\"\n@rows 1\n=DATE(2026,1,1)+SEQUENCE(3)\n",
    )
    .unwrap();
    let vault = rain_core::Vault::open(tmp.path()).unwrap();
    let block = vault
        .read_spreadsheet_clipboard(&path, "S", range("A2:A3"))
        .unwrap();
    assert!(block.cells.iter().all(|cell| cell.spilled));
    assert_eq!(
        block.cells[0].value,
        Some(CellValue::Date(
            rain_core::SpreadsheetDate::parse("2026-01-03").unwrap()
        ))
    );
    assert_eq!(
        block.cells[1].value,
        Some(CellValue::Date(
            rain_core::SpreadsheetDate::parse("2026-01-04").unwrap()
        ))
    );
    assert!(
        block
            .formats
            .iter()
            .any(|rule| rule.format.number_format.as_deref() == Some("yyyy-mm-dd")),
        "{:?}",
        block.formats
    );
}
