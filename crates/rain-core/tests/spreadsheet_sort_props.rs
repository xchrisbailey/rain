use std::collections::BTreeMap;

use rain_core::{
    CellFormat, CellRange, CellRef, CellValue, ColorChoice, EditOp, FormatRange, FormatRule,
    NamedColor, Sheet, SortColumn, SortDirection, Spreadsheet, SpreadsheetDate,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn value_gen() -> Gen<Option<CellValue>> {
    let texts = [
        "apple", "Banana", "item 2", "Item 10", "éclair", "eclair", "", "10", "FALSE",
    ]
    .map(|s| Some(CellValue::Text(s.to_owned())));
    let numbers = [0.0, 1.0, -2.5, 10.0, 100.0].map(|n| Some(CellValue::Number(n)));
    let bools = [Some(CellValue::Bool(false)), Some(CellValue::Bool(true))];
    let dates = [Some(CellValue::Date(
        SpreadsheetDate::parse("2026-01-02").unwrap(),
    ))];
    pbt_gen::one_of([
        pbt_gen::constant_from(texts),
        pbt_gen::constant_from(numbers),
        pbt_gen::constant_from(bools),
        pbt_gen::constant_from(dates),
        pbt_gen::constant(Option::None),
    ])
}

fn direction_gen() -> Gen<SortDirection> {
    pbt_gen::constant_from([SortDirection::Asc, SortDirection::Desc])
}

type TableSpec = (Vec<Vec<Option<CellValue>>>, u32, SortDirection, bool);

fn table_gen() -> Gen<TableSpec> {
    let rows = pbt_gen::vec(pbt_gen::vec(value_gen(), 1..=3), 3..=6);
    pbt_gen::tuple((
        rows,
        pbt_gen::u32_range(1..=3),
        direction_gen(),
        pbt_gen::bool(),
    ))
}

fn build_sheet(rows: &[Vec<Option<CellValue>>], heading_row: bool) -> Sheet {
    let mut sheet = Sheet::new("Data");
    for (row_index, row) in rows.iter().enumerate() {
        let row_number = row_index as u32 + 1;
        for (col_index, value) in row.iter().enumerate() {
            if let Some(value) = value {
                sheet.cells.insert(
                    CellRef::new(row_number, col_index as u32 + 1),
                    value.clone(),
                );
            }
        }
        if heading_row && row_index == 0 {
            for col_index in 0..row.len() {
                sheet.cells.insert(
                    CellRef::new(1, col_index as u32 + 1),
                    CellValue::Text(format!("H{}", col_index + 1)),
                );
            }
        }
    }
    sheet
}

fn sort_op(rows: u32, cols: u32, column: u32, direction: SortDirection, heading: bool) -> EditOp {
    EditOp::Sort {
        sheet: "Data".into(),
        range: CellRange::parse_a1(&format!("A1:{}{}", (b'A' + (cols - 1) as u8) as char, rows))
            .unwrap(),
        columns: vec![SortColumn { column, direction }],
        heading_row: heading,
        restore: None,
    }
}

fn row_signature(sheet: &Sheet, row: u32, cols: u32) -> Vec<Option<CellValue>> {
    (1..=cols)
        .map(|col| sheet.cells.get(&CellRef::new(row, col)).cloned())
        .collect()
}

#[tear_pbt::test(runs = 120)]
fn sort_keeps_rows_is_idempotent_and_undo_is_exact() {
    property(table_gen(), |cx, (rows, column, direction, heading)| {
        let cols = rows.iter().map(Vec::len).max().unwrap_or(1) as u32;
        let row_count = rows.len() as u32;
        let column = column.min(cols);
        let mut sheet = build_sheet(&rows, heading);
        sheet.formats = vec![
            FormatRule {
                target: FormatRange::Columns { from: 1, to: 1 },
                format: CellFormat {
                    fill: Some(ColorChoice::Named(NamedColor::Blue)),
                    ..CellFormat::default()
                },
            },
            FormatRule {
                target: FormatRange::Rows { from: 2, to: 2 },
                format: CellFormat {
                    bold: Some(true),
                    ..CellFormat::default()
                },
            },
            FormatRule {
                target: FormatRange::Cells(CellRange::parse_a1("B2").unwrap()),
                format: CellFormat {
                    italic: Some(true),
                    ..CellFormat::default()
                },
            },
        ];
        let mut book = Spreadsheet::new(vec![sheet]);
        let before_text = book.to_text();
        let before_sheet = book.sheet("Data").unwrap().clone();
        let mut before_rows: BTreeMap<String, usize> = BTreeMap::new();
        for row in 1..=row_count {
            let sig = format!("{:?}", row_signature(&before_sheet, row, cols));
            *before_rows.entry(sig).or_insert(0) += 1;
        }
        let op = sort_op(row_count, cols, column, direction, heading);
        let applied = match book.apply_edit(std::slice::from_ref(&op)) {
            Ok(applied) => applied,
            Err(error) => {
                prop_assert!(false, "sort failed unexpectedly: {error}\n{rows:?}");
                return;
            }
        };
        let after_sheet = book.sheet("Data").unwrap();
        // Same multiset of rows, and heading row untouched.
        let mut after_rows: BTreeMap<String, usize> = BTreeMap::new();
        for row in 1..=row_count {
            let sig = format!("{:?}", row_signature(after_sheet, row, cols));
            *after_rows.entry(sig).or_insert(0) += 1;
        }
        prop_assert_eq!(&after_rows, &before_rows, "rows changed: {:?}", rows);
        if heading {
            prop_assert_eq!(
                row_signature(after_sheet, 1, cols),
                row_signature(&before_sheet, 1, cols),
                "heading row moved"
            );
        }
        // Sorting the same range again changes nothing.
        let once = book.to_text();
        book.apply_edit(std::slice::from_ref(&op))
            .expect("second sort");
        prop_assert_eq!(book.to_text(), once, "sorting twice changed bytes");
        // Undo restores exact bytes.
        let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
        book.apply_edit(&reverse.ops).expect("undo sort");
        prop_assert_eq!(book.to_text(), before_text, "undo was not exact");
        cx.collect(if direction == SortDirection::Asc {
            "asc"
        } else {
            "desc"
        });
    })
    .check();
}

fn own_row_formula_gen() -> Gen<(Vec<(f64, f64)>, bool)> {
    let numbers = pbt_gen::vec(
        pbt_gen::tuple((
            pbt_gen::bool(),
            pbt_gen::u32_range(0..=50),
            pbt_gen::u32_range(0..=9),
        )),
        2..=6,
    );
    let values = numbers.map(|list| {
        list.into_iter()
            .map(|(neg, whole, frac)| {
                let value = f64::from(whole) + f64::from(frac) / 10.0;
                (if neg { -value } else { value }, frac as f64)
            })
            .collect()
    });
    pbt_gen::tuple((values, pbt_gen::bool()))
}

#[tear_pbt::test(runs = 60)]
fn sort_keeps_formula_results_per_own_row() {
    property(own_row_formula_gen(), |cx, (rows, heading)| {
        let row_count = rows.len() as u32 + u32::from(heading);
        let mut sheet = Sheet::new("Data");
        let mut start = 0usize;
        if heading {
            sheet
                .cells
                .insert(CellRef::new(1, 1), CellValue::Text("A".into()));
            sheet
                .cells
                .insert(CellRef::new(1, 2), CellValue::Text("B".into()));
            sheet
                .cells
                .insert(CellRef::new(1, 3), CellValue::Formula("=A1+B1".into()));
            start = 1;
        }
        for (index, (a, b)) in rows.iter().enumerate() {
            let row = index as u32 + 1 + start as u32;
            sheet
                .cells
                .insert(CellRef::new(row, 1), CellValue::Number(*a));
            sheet
                .cells
                .insert(CellRef::new(row, 2), CellValue::Number(*b));
            sheet.cells.insert(
                CellRef::new(row, 3),
                CellValue::Formula(format!("=A{row}+B{row}")),
            );
        }
        let mut book = Spreadsheet::new(vec![sheet]);
        let result_map = |book: &Spreadsheet| -> BTreeMap<String, String> {
            let range = CellRange::parse_a1(&format!("A1:C{row_count}")).unwrap();
            let page = book
                .calculate_cells("Data", range, None, 200)
                .unwrap()
                .unwrap();
            let mut map = BTreeMap::new();
            let first = if heading { 2 } else { 1 };
            for row in first..=row_count {
                let a = page
                    .cells
                    .iter()
                    .find(|cell| cell.cell == CellRef::new(row, 1))
                    .map(|cell| cell.displayed.clone())
                    .unwrap_or_default();
                let b = page
                    .cells
                    .iter()
                    .find(|cell| cell.cell == CellRef::new(row, 2))
                    .map(|cell| cell.displayed.clone())
                    .unwrap_or_default();
                let c = page
                    .cells
                    .iter()
                    .find(|cell| cell.cell == CellRef::new(row, 3))
                    .map(|cell| cell.displayed.clone())
                    .unwrap_or_default();
                map.insert(format!("{a}|{b}"), c);
            }
            map
        };
        let before = result_map(&book);
        let op = sort_op(row_count, 3, 1, SortDirection::Asc, heading);
        book.apply_edit(&[op]).expect("sort own row formulas");
        let after = result_map(&book);
        prop_assert_eq!(&after, &before, "formula results changed per row");
        cx.collect("checked");
    })
    .check();
}
