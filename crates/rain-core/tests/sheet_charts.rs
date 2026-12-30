use rain_core::{
    CellRange, CellRef, ChartKind, EditOp, SheetChart, Spreadsheet, SpreadsheetPath,
    SpreadsheetRevision,
};

fn chart(id: &str, kind: ChartKind, range: &str, title: &str) -> SheetChart {
    SheetChart {
        id: id.to_owned(),
        kind,
        range: CellRange::parse_a1(range).unwrap(),
        title: title.to_owned(),
    }
}

#[test]
fn chart_directives_round_trip_and_preserve_unknown_lines() {
    let text = r#"# rain-spreadsheet 1

@sheet Data
@chart c1 bar A1:B6 "Monthly Spend"
@chart c2 line A1:C8 "Revenue vs Cost"
@chart c3 pie A1:B5 "Budget Split"
@chart c4 bar A1:B4 Plain
@chart c5 line A1:B4 ""
@chart c6 radar A1:B4 "Future Kind"
@chart broken bar
@rows 1
Month	Spent
Jan	10
"#;
    let parsed = Spreadsheet::parse(text).unwrap();
    let sheet = parsed.sheet("Data").unwrap();
    assert_eq!(
        sheet.charts,
        vec![
            chart("c1", ChartKind::Bar, "A1:B6", "Monthly Spend"),
            chart("c2", ChartKind::Line, "A1:C8", "Revenue vs Cost"),
            chart("c3", ChartKind::Pie, "A1:B5", "Budget Split"),
            chart("c4", ChartKind::Bar, "A1:B4", "Plain"),
            chart("c5", ChartKind::Line, "A1:B4", ""),
        ]
    );
    let outline = parsed.to_text();
    assert!(outline.contains("@chart c1 bar A1:B6 \"Monthly Spend\""));
    assert!(outline.contains("@chart c2 line A1:C8 \"Revenue vs Cost\""));
    assert!(outline.contains("@chart c3 pie A1:B5 \"Budget Split\""));
    assert!(outline.contains("@chart c4 bar A1:B4 \"Plain\""));
    assert!(outline.contains("@chart c5 line A1:B4 \"\""));
    assert!(outline.contains("@chart c6 radar A1:B4 \"Future Kind\""));
    assert!(outline.contains("@chart broken bar"));

    let reparsed = Spreadsheet::parse(&outline).unwrap();
    assert_eq!(reparsed, parsed);

    // Escaped quotes and backslashes in titles round-trip.
    let escaped = chart("q", ChartKind::Bar, "A1:B2", "Say \"hi\" \\ bye");
    let mut file = Spreadsheet::parse("# rain-spreadsheet 1\n\n@sheet Data\n").unwrap();
    file.sheets[0].charts.push(escaped.clone());
    let written = file.to_text();
    assert!(written.contains("@chart q bar A1:B2 \"Say \\\"hi\\\" \\\\ bye\""));
    let back = Spreadsheet::parse(&written).unwrap();
    assert_eq!(back.sheets[0].charts, vec![escaped]);

    // SpreadsheetOverview exposes every chart on the Sheet.
    let overview = back.overview(
        SpreadsheetPath::new("Charts.sheet").unwrap(),
        SpreadsheetRevision::new(1),
    );
    assert_eq!(overview.sheets[0].charts.len(), 1);
    assert_eq!(overview.sheets[0].charts[0].id, "q");
}

#[test]
fn set_charts_applies_undoes_redoes_and_shifts_with_structure() {
    let mut sheet = Spreadsheet::parse(
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nA\t1\nB\t2\n\n@sheet Other\n@rows 1\nx\n",
    )
    .unwrap();
    let first = vec![chart("c1", ChartKind::Bar, "A1:B2", "Budget")];
    let applied = sheet
        .apply_edit(&[EditOp::SetCharts {
            sheet: "Data".to_owned(),
            charts: first.clone(),
        }])
        .unwrap();
    assert_eq!(sheet.sheet("Data").unwrap().charts, first);

    let second = vec![
        chart("c1", ChartKind::Bar, "A1:B2", "Budget"),
        chart("c2", ChartKind::Pie, "A1:B2", "Split"),
    ];
    let applied2 = sheet
        .apply_edit(&[EditOp::SetCharts {
            sheet: "Data".to_owned(),
            charts: second.clone(),
        }])
        .unwrap();
    assert_eq!(sheet.sheet("Data").unwrap().charts, second);

    // Undo restores the previous list; redo puts the later list back.
    let undo = applied2.reverse_batch(SpreadsheetRevision::new(3));
    let undoing = sheet.apply_edit(&undo.ops).unwrap();
    assert_eq!(sheet.sheet("Data").unwrap().charts, first);
    let redo = undoing.reverse_batch(SpreadsheetRevision::new(4));
    sheet.apply_edit(&redo.ops).unwrap();
    assert_eq!(sheet.sheet("Data").unwrap().charts, second);

    // Duplicate ids are refused.
    let bad = sheet.apply_edit(&[EditOp::SetCharts {
        sheet: "Data".to_owned(),
        charts: vec![
            chart("dup", ChartKind::Bar, "A1:B2", "One"),
            chart("dup", ChartKind::Line, "A1:B2", "Two"),
        ],
    }]);
    assert!(bad.is_err());

    // Delete a Sheet keeps charts in its snapshot and undo restores them.
    let deleted = sheet
        .apply_edit(&[EditOp::DeleteSheet {
            sheet: "Data".to_owned(),
            restore: None,
        }])
        .unwrap();
    let restored = sheet.apply_edit(&deleted.reverse_ops).unwrap();
    assert_eq!(sheet.sheet("Data").unwrap().charts, second);
    let _ = restored;
    let _ = applied.reverse_ops;

    // Insert rows above shifts chart ranges; delete rows inside shrinks them.
    let insert = sheet
        .apply_edit(&[EditOp::InsertRows {
            sheet: "Data".to_owned(),
            row: 1,
            count: 2,
            restore: None,
        }])
        .unwrap();
    assert_eq!(
        sheet.sheet("Data").unwrap().charts[0].range,
        CellRange::parse_a1("A3:B4").unwrap()
    );
    // Undo restores the original ranges.
    let insert_undo = insert.reverse_batch(SpreadsheetRevision::new(6));
    sheet.apply_edit(&insert_undo.ops).unwrap();
    assert_eq!(
        sheet.sheet("Data").unwrap().charts[0].range,
        CellRange::parse_a1("A1:B2").unwrap()
    );

    // Insert columns after B leaves A1:B2; insert at B moves B to C.
    let cols = sheet
        .apply_edit(&[EditOp::InsertColumns {
            sheet: "Data".to_owned(),
            column: 2,
            count: 1,
            restore: None,
        }])
        .unwrap();
    assert_eq!(
        sheet.sheet("Data").unwrap().charts[0].range,
        CellRange::parse_a1("A1:C2").unwrap()
    );
    let cols_undo = cols.reverse_batch(SpreadsheetRevision::new(7));
    sheet.apply_edit(&cols_undo.ops).unwrap();
    assert_eq!(
        sheet.sheet("Data").unwrap().charts[0].range,
        CellRange::parse_a1("A1:B2").unwrap()
    );

    // Deleting the entire chart range removes the chart; undo restores it exactly.
    let del = sheet
        .apply_edit(&[EditOp::DeleteColumns {
            sheet: "Data".to_owned(),
            column: 1,
            count: 2,
            restore: None,
        }])
        .unwrap();
    assert!(sheet.sheet("Data").unwrap().charts.is_empty());
    let del_undo = del.reverse_batch(SpreadsheetRevision::new(8));
    sheet.apply_edit(&del_undo.ops).unwrap();
    assert_eq!(sheet.sheet("Data").unwrap().charts, second);
    assert!(CellRef::new(1, 1) <= CellRef::new(2, 2));
}
