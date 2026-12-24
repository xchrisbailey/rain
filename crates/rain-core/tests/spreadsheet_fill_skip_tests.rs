use rain_core::{CellRange, CellRef, CellValue, EditOp, Sheet, Spreadsheet};

fn range(a1: &str) -> CellRange { CellRange::parse_a1(a1).unwrap() }
fn cell(a1: &str) -> CellRef { CellRef::parse_a1(a1).unwrap() }

#[test]
fn fill_with_skipped_rows_leaves_hidden_rows_untouched_and_continues_visible_series() {
    let mut sheet = Sheet::new("S");
    sheet.cells.insert(cell("A1"), CellValue::Number(1.0));
    sheet.cells.insert(cell("A2"), CellValue::Number(2.0));
    sheet.cells.insert(cell("A3"), CellValue::Number(99.0));
    sheet.cells.insert(cell("A4"), CellValue::Number(98.0));
    sheet.cells.insert(cell("B1"), CellValue::Formula("=A1*10".into()));
    let mut book = Spreadsheet::new(vec![sheet]);
    let applied = book
        .apply_edit(&[
            EditOp::Fill {
                sheet: "S".into(),
                source: range("A1:A2"),
                target: range("A3:A5"),
                skip_rows: vec![4],
            },
            EditOp::Fill {
                sheet: "S".into(),
                source: range("B1"),
                target: range("B2:B4"),
                skip_rows: vec![3],
            },
        ])
        .unwrap();
    let sheet = book.sheet("S").unwrap();
    // Visible rows continue the series: row3 gets 3, hidden row4 keeps 98, row5 gets 4.
    assert_eq!(sheet.cells.get(&cell("A3")), Some(&CellValue::Number(3.0)));
    assert_eq!(sheet.cells.get(&cell("A4")), Some(&CellValue::Number(98.0)));
    assert_eq!(sheet.cells.get(&cell("A5")), Some(&CellValue::Number(4.0)));
    assert_eq!(
        sheet.cells.get(&cell("B2")),
        Some(&CellValue::Formula("=A2*10".into()))
    );
    assert!(sheet.cells.get(&cell("B3")).is_none());
    assert_eq!(
        sheet.cells.get(&cell("B4")),
        Some(&CellValue::Formula("=A4*10".into()))
    );
    let before = book.to_text();
    let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
    book.apply_edit(&reverse.ops).unwrap();
    let mut original = Sheet::new("S");
    original.cells.insert(cell("A1"), CellValue::Number(1.0));
    original.cells.insert(cell("A2"), CellValue::Number(2.0));
    original.cells.insert(cell("A3"), CellValue::Number(99.0));
    original.cells.insert(cell("A4"), CellValue::Number(98.0));
    original.cells.insert(cell("B1"), CellValue::Formula("=A1*10".into()));
    let original_text = Spreadsheet::new(vec![original]).to_text();
    assert_ne!(before, original_text);
    assert_eq!(book.to_text(), original_text);
}
