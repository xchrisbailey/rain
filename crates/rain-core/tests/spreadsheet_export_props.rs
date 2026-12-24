use std::collections::BTreeMap;

use rain_core::spreadsheet::export::{ExportResults, export_xlsx};
use rain_core::spreadsheet::import::plan_import_bytes;
use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ColorChoice, FormatRange, FrozenPanes,
    MAX_COLUMNS, MAX_ROWS, NamedColor, Sheet, Spreadsheet, SpreadsheetDate, apply_format_rule,
    simplify_format_rules, whole_sheet_target,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn text_piece_gen() -> Gen<String> {
    let constants = [
        "",
        "plain",
        "  spaced  ",
        "a,b",
        "\t",
        "\n",
        "\r",
        "line1\nline2",
        "\\",
        "'",
        "'leading",
        "@first",
        "#first",
        "=",
        "=not formula",
        "123.5",
        "-5",
        "TRUE",
        "2026-12-24",
        "_x0041_",
        "_x005F_",
        "control \u{1} char",
        "emoji 😀",
    ]
    .map(str::to_owned);
    pbt_gen::one_of([
        pbt_gen::constant_from(constants),
        pbt_gen::alphanumeric().min_len(0).max_len(5),
    ])
}

fn text_gen() -> Gen<String> {
    pbt_gen::vec(text_piece_gen(), 0..=3).map(|parts| parts.concat())
}

fn column_gen() -> Gen<u32> {
    pbt_gen::constant_from([1u32, 2, 3, 4, 5, 6, 10])
}

fn row_gen() -> Gen<u32> {
    pbt_gen::constant_from([1u32, 2, 3, 4, 5, 6, 7, 10])
}

fn formula_gen() -> Gen<String> {
    pbt_gen::constant_from(
        [
            "=SUM(A1:B2)",
            "=IF(A1>0,\"y\",\"n\")",
            "=LET(x,1,x+2)",
            "=LAMBDA(x,x*2)(3)",
            "=1+1",
            "=A1&\"x\"",
            "=FILTER(A1:A3,A1:A3>1)",
            "=ROUND(1.5,0)",
            "=\"a\tb\"",
        ]
        .map(str::to_owned),
    )
}

fn date_gen() -> Gen<SpreadsheetDate> {
    pbt_gen::constant_from([
        "2026-12-24",
        "2026-02-28T12:00:00",
        "2000-02-29",
        "1900-02-28",
        "1900-03-01",
    ])
    .map(|s| SpreadsheetDate::parse(s).expect("fixed date"))
}

fn number_gen() -> Gen<f64> {
    pbt_gen::constant_from([
        0.0,
        1.0,
        -5.0,
        1450.0,
        0.1,
        1.0 / 3.0,
        0.12345678901234568,
        1.0e15,
        9007199254740991.0,
        1.0e-7,
        45292.5,
    ])
}

fn cell_value_gen() -> Gen<CellValue> {
    pbt_gen::one_of([
        text_gen().map(CellValue::Text),
        number_gen().map(CellValue::Number),
        pbt_gen::bool().map(CellValue::Bool),
        date_gen().map(CellValue::Date),
        formula_gen().map(CellValue::Formula),
    ])
}

fn cells_gen() -> Gen<BTreeMap<CellRef, CellValue>> {
    pbt_gen::vec(
        pbt_gen::tuple((row_gen(), column_gen(), cell_value_gen())),
        0..=14,
    )
    .map(|items| {
        let mut map = BTreeMap::new();
        for (row, column, value) in items {
            map.insert(CellRef::new(row, column), value);
        }
        map
    })
}

fn cell_format_gen() -> Gen<CellFormat> {
    let color = pbt_gen::constant_from([
        ColorChoice::Named(NamedColor::Rose),
        ColorChoice::Named(NamedColor::Amber),
        ColorChoice::Named(NamedColor::Green),
        ColorChoice::Named(NamedColor::Blue),
        ColorChoice::Named(NamedColor::Violet),
        ColorChoice::Named(NamedColor::Grey),
    ]);
    let align = pbt_gen::constant_from([Alignment::Left, Alignment::Center, Alignment::Right]);
    let number_format = pbt_gen::constant_from(
        ["$#,##0.00", "0%", "0.0%", "0.00%", "0.00", "@", "#,##0"].map(str::to_owned),
    );
    pbt_gen::tuple((
        pbt_gen::bool(),
        pbt_gen::bool(),
        pbt_gen::bool(),
        pbt_gen::bool(),
        pbt_gen::option(align),
        pbt_gen::option(color.clone()),
        pbt_gen::option(color),
        pbt_gen::option(number_format),
    ))
    .map(
        |(bold, italic, underline, strike, align, text, fill, number_format)| {
            let mut format = CellFormat {
                bold: bold.then_some(true),
                italic: italic.then_some(true),
                underline: underline.then_some(true),
                strike: strike.then_some(true),
                align,
                text,
                fill,
                number_format,
            };
            if format.is_empty() {
                format.bold = Some(true);
            }
            format
        },
    )
}

fn format_target_gen() -> Gen<FormatRange> {
    pbt_gen::constant_from(vec![
        whole_sheet_target(),
        FormatRange::Rows { from: 1, to: 1 },
        FormatRange::Rows { from: 2, to: 4 },
        FormatRange::Rows {
            from: 1,
            to: MAX_ROWS,
        },
        FormatRange::Columns { from: 1, to: 1 },
        FormatRange::Columns { from: 2, to: 3 },
        FormatRange::Columns {
            from: 1,
            to: MAX_COLUMNS,
        },
        FormatRange::Cells(CellRange::parse_a1("A1:B2").unwrap()),
        FormatRange::Cells(CellRange::parse_a1("C3").unwrap()),
        FormatRange::Cells(CellRange::parse_a1("D4:E5").unwrap()),
        FormatRange::Cells(CellRange::parse_a1("A10").unwrap()),
    ])
}

fn sheet_gen() -> Gen<Sheet> {
    pbt_gen::tuple((
        cells_gen(),
        pbt_gen::vec(
            pbt_gen::tuple((column_gen(), pbt_gen::u32_range(1..=500))),
            0..=3,
        ),
        pbt_gen::tuple((pbt_gen::u32_range(0..=3), pbt_gen::u32_range(0..=3))),
        pbt_gen::vec(
            pbt_gen::tuple((format_target_gen(), cell_format_gen())),
            0..=6,
        ),
    ))
    .map(
        |(cells, widths, (frozen_rows, frozen_columns), format_ops)| {
            let mut column_widths = BTreeMap::new();
            for (column, width) in widths {
                column_widths.insert(column, width);
            }
            let mut sheet = Sheet::new("placeholder");
            sheet.cells = cells;
            sheet.column_widths = column_widths;
            sheet.frozen = FrozenPanes {
                rows: frozen_rows,
                columns: frozen_columns,
            };
            let mut formats = Vec::new();
            for (target, format) in format_ops {
                formats = apply_format_rule(&formats, &target, &format);
            }
            let mut date_cells: Vec<CellRef> = sheet
                .cells
                .iter()
                .filter_map(|(cell, value)| matches!(value, CellValue::Date(_)).then_some(*cell))
                .collect();
            date_cells.sort_by_key(|cell| (cell.column, cell.row));
            for cell in date_cells {
                formats = apply_format_rule(
                    &formats,
                    &FormatRange::Cells(CellRange::single(cell)),
                    &CellFormat {
                        number_format: Some("yyyy-mm-dd".into()),
                        ..Default::default()
                    },
                );
            }
            sheet.formats = formats;
            // A kept value with its last value.
            let kept_cell = CellRef::new(8, 8);
            sheet.kept_values.insert(
                kept_cell,
                "=WEBSERVICE(\"https://example.test/a b\")".into(),
            );
            sheet
                .cells
                .insert(kept_cell, CellValue::Text("kept value".into()));
            sheet
        },
    )
}

fn spreadsheet_gen() -> Gen<Spreadsheet> {
    pbt_gen::vec(sheet_gen(), 1..=2).map(|mut sheets| {
        for (idx, sheet) in sheets.iter_mut().enumerate() {
            sheet.name = format!("Sheet {}", idx + 1);
        }
        Spreadsheet::new(sheets)
    })
}

#[tear_pbt::test(runs = 120)]
fn xlsx_export_import_round_trips_random_spreadsheets() {
    property(spreadsheet_gen(), |cx, spreadsheet| {
        cx.collect(
            if spreadsheet.sheets.iter().any(|s| !s.formats.is_empty()) {
                "formatted"
            } else {
                "plain"
            },
        );
        let results = ExportResults::calculate_with_timezone(&spreadsheet, "UTC").expect("results");
        let exported = export_xlsx(&spreadsheet, &results).expect("export");
        let plan = match plan_import_bytes("exported.xlsx", &exported.bytes) {
            Ok(plan) => plan,
            Err(error) => {
                prop_assert!(false, "reimport failed: {error}\n{}", spreadsheet.to_text());
                return;
            }
        };
        prop_assert_eq!(plan.spreadsheet.sheets.len(), spreadsheet.sheets.len());
        for (expected, actual) in spreadsheet
            .sheets
            .iter()
            .zip(plan.spreadsheet.sheets.iter())
        {
            prop_assert_eq!(&actual.name, &expected.name);
            prop_assert_eq!(&actual.cells, &expected.cells);
            prop_assert_eq!(&actual.kept_values, &expected.kept_values);
            prop_assert_eq!(&actual.column_widths, &expected.column_widths);
            prop_assert_eq!(&actual.frozen, &expected.frozen);
            prop_assert_eq!(
                &simplify_format_rules(&actual.formats),
                &simplify_format_rules(&expected.formats),
                "formats for {}",
                expected.name
            );
        }
    })
    .check();
}
