use rain_core::{
    CellFormat, CellRange, CellRef, CellValue, EditOp, FormatRange, FormatRule, Sheet, Spreadsheet,
    adjust_formula, copy_block,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn range_gen() -> Gen<CellRange> {
    pbt_gen::tuple((
        pbt_gen::u32_range(1..=4),
        pbt_gen::u32_range(1..=4),
        pbt_gen::u32_range(1..=4),
        pbt_gen::u32_range(1..=4),
    ))
    .map(|(r1, c1, r2, c2)| {
        CellRange::new(
            CellRef::new(r1.min(r2), c1.min(c2)),
            CellRef::new(r1.max(r2), c1.max(c2)),
        )
        .unwrap()
    })
}

fn small_spreadsheet_gen() -> Gen<Spreadsheet> {
    pbt_gen::vec(
        pbt_gen::tuple((
            pbt_gen::u32_range(1..=5),
            pbt_gen::u32_range(1..=4),
            pbt_gen::one_of([
                pbt_gen::u32_range(0..=50).map(|n| CellValue::Number(f64::from(n))),
                pbt_gen::constant_from(vec![
                    CellValue::Formula("=A1+1".into()),
                    CellValue::Formula("=SUM(A1:B2)".into()),
                    CellValue::Formula("=B1*2".into()),
                    CellValue::Formula("=$A$1+A2".into()),
                ]),
                pbt_gen::constant_from(vec![CellValue::Text("x".into()), CellValue::Bool(true)]),
            ]),
        )),
        0..=8,
    )
    .map(|items| {
        let mut sheet = Sheet::new("S");
        for (r, c, value) in items {
            sheet.cells.insert(CellRef::new(r, c), value);
        }
        sheet.formats.push(FormatRule {
            target: FormatRange::Cells(CellRange::parse_a1("A1:B1").unwrap()),
            format: CellFormat {
                bold: Some(true),
                ..CellFormat::default()
            },
        });
        Spreadsheet::new(vec![sheet])
    })
}

#[test]
fn adjusting_by_a_move_then_its_inverse_gives_the_same_formula() {
    let formulas = [
        "=A1+1",
        "=SUM(A1:B2)*C3",
        "=$A1+B$2+$C$3",
        "=SUM(A:A)+SUM(2:3)",
        "=Other!A1+'A1'!B2",
        "=A1#+B2",
        "=IF(A1>0,\"A1\",B2)",
        "=SUM($A:$B)",
    ];
    for formula in formulas {
        for rows in [-2i64, -1, 0, 1, 2] {
            for cols in [-2i64, -1, 0, 1, 2] {
                let moved = adjust_formula(formula, rows, cols);
                if moved.contains("#REF!") {
                    continue;
                }
                let back = adjust_formula(&moved, -rows, -cols);
                assert_eq!(back, formula, "{formula} moved by {rows},{cols}");
            }
        }
    }
}

#[tear_pbt::test(runs = 40)]
fn pasted_formula_results_match_typing_the_adjusted_formula_there() {
    property(
        pbt_gen::tuple((
            pbt_gen::u32_range(1..=3),
            pbt_gen::u32_range(1..=3),
            pbt_gen::u32_range(1..=4),
            pbt_gen::u32_range(1..=4),
            pbt_gen::u32_range(0..=50),
        )),
        |_cx, (r, c, dr, dc, v)| {
            let formula = format!("=A1+$B$2+{v}");
            let mut source = Spreadsheet::new(vec![Sheet::new("S")]);
            source.sheets[0]
                .cells
                .insert(CellRef::new(1, 1), CellValue::Number(2.0));
            source.sheets[0]
                .cells
                .insert(CellRef::new(2, 2), CellValue::Number(3.0));
            let src = CellRef::new(r, c);
            let dest = CellRef::new(r + dr, c + dc);
            source.sheets[0]
                .cells
                .insert(src, CellValue::Formula(formula.clone()));
            let mut pasted = source.clone();
            let block = copy_block(&pasted, "S", CellRange::single(src)).unwrap();
            pasted
                .apply_edit(&[EditOp::Paste {
                    sheet: "S".into(),
                    at: dest,
                    block,
                    tiles_rows: 1,
                    tiles_cols: 1,
                }])
                .unwrap();
            let typed_formula = adjust_formula(&formula, i64::from(dr), i64::from(dc));
            let mut typed = source.clone();
            typed.sheets[0]
                .cells
                .insert(dest, CellValue::Formula(typed_formula));
            let result_at = |spreadsheet: &Spreadsheet| {
                spreadsheet
                    .calculate_cells("S", CellRange::single(dest), None, 1)
                    .unwrap()
                    .unwrap()
                    .cells
                    .into_iter()
                    .next()
                    .map(|cell| (cell.displayed, cell.contents))
            };
            prop_assert_eq!(result_at(&pasted), result_at(&typed));
        },
    )
    .total_generation_timeout_ms(None)
    .slow_case_ms(None);
}

#[tear_pbt::test(runs = 80)]
fn undoing_a_random_paste_cut_or_fill_restores_bytes() {
    property(
        pbt_gen::tuple((
            small_spreadsheet_gen(),
            range_gen(),
            pbt_gen::u32_range(1..=8),
            pbt_gen::u32_range(1..=8),
            pbt_gen::u32_range(0..=2),
            pbt_gen::u32_range(1..=2),
        )),
        |cx, (spreadsheet, source, dest_r, dest_c, kind, tiles)| {
            let before = spreadsheet.to_text();
            let mut work = spreadsheet.clone();
            let op = match kind {
                0 => {
                    let mut block = copy_block(&spreadsheet, "S", source).unwrap();
                    block.source = None;
                    let max_r = 8u32.saturating_sub(block.rows - 1);
                    let max_c = 8u32.saturating_sub(block.columns - 1);
                    if max_r == 0 || max_c == 0 {
                        cx.collect("skip");
                        return;
                    }
                    EditOp::Paste {
                        sheet: "S".into(),
                        at: CellRef::new(dest_r.min(max_r), dest_c.min(max_c)),
                        block,
                        tiles_rows: tiles,
                        tiles_cols: 1,
                    }
                }
                1 => {
                    let mut block = copy_block(&spreadsheet, "S", source).unwrap();
                    block.mark_cut();
                    let max_r = 8u32.saturating_sub(block.rows - 1);
                    let max_c = 8u32.saturating_sub(block.columns - 1);
                    if max_r == 0 || max_c == 0 {
                        cx.collect("skip");
                        return;
                    }
                    EditOp::Paste {
                        sheet: "S".into(),
                        at: CellRef::new(dest_r.min(max_r), dest_c.min(max_c)),
                        block,
                        tiles_rows: 1,
                        tiles_cols: 1,
                    }
                }
                _ => {
                    let src = CellRange::new(
                        CellRef::new(1, 1),
                        CellRef::new(source.start.row.min(2), 1),
                    )
                    .unwrap();
                    let target = if source.end.row >= 3 {
                        CellRange::new(CellRef::new(3, 1), CellRef::new(3, 1)).unwrap()
                    } else {
                        CellRange::new(CellRef::new(2, 1), CellRef::new(3, 1)).unwrap()
                    };
                    EditOp::Fill {
                        sheet: "S".into(),
                        source: src,
                        target,
                        skip_rows: Vec::new(),
                    }
                }
            };
            let applied = match work.apply_edit(&[op]) {
                Ok(applied) => applied,
                Err(_) => {
                    cx.collect("refused");
                    return;
                }
            };
            work.apply_edit(&applied.reverse_ops).unwrap();
            prop_assert_eq!(work.to_text(), before, "op {kind}");
        },
    )
    .total_generation_timeout_ms(None)
    .slow_case_ms(None);
}
