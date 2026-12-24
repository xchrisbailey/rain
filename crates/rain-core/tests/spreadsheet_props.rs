use std::collections::BTreeMap;

use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, FormatRange, FormatRule, FrozenPanes,
    NamedColor, Sheet, Spreadsheet,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn text_piece_gen() -> Gen<String> {
    let constants = [
        "",
        "plain",
        "\t",
        "\n",
        "\\",
        "'",
        "'leading",
        "@first",
        "#first",
        "=",
        "=SUM(A1:A2)",
        "TRUE",
        "FALSE",
        "123.5",
        "-4",
        "2026-12-24",
        "2026-12-24T10:11:12.5",
        "  spaced  ",
        "NaN",
        "1.",
        ".5",
    ]
    .map(str::to_owned);
    pbt_gen::one_of([
        pbt_gen::constant_from(constants),
        pbt_gen::alphanumeric().min_len(0).max_len(6),
    ])
}

fn text_gen() -> Gen<String> {
    pbt_gen::vec(text_piece_gen(), 0..=3).map(|parts| parts.concat())
}

fn column_gen() -> Gen<u32> {
    pbt_gen::constant_from([1u32, 2, 3, 4, 10, 26, 100, 16_384])
}

fn row_gen() -> Gen<u32> {
    pbt_gen::constant_from([1u32, 2, 3, 4, 10, 50, 1000, 1_048_576])
}

fn formula_gen() -> Gen<String> {
    pbt_gen::one_of([
        pbt_gen::constant_from(
            [
                "=SUM(A1:B2)",
                "=\"a\\tb\"",
                "=IF(A1>0,\"y\",\"n\")",
                "=WEBSERVICE(\"https://example.test/a b\")",
                "=1+1",
            ]
            .map(str::to_owned),
        ),
        text_gen().map(|s| format!("={s}")),
    ])
}

fn date_gen() -> Gen<rain_core::SpreadsheetDate> {
    pbt_gen::constant_from([
        "2026-12-24",
        "1999-01-01T00:00:00",
        "2026-02-28T23:59:59.25",
        "2000-02-29",
    ])
    .map(|s| rain_core::SpreadsheetDate::parse(s).expect("fixed date"))
}

fn number_gen() -> Gen<f64> {
    pbt_gen::tuple((
        pbt_gen::bool(),
        pbt_gen::u32_range(0..=10_000_000),
        pbt_gen::u32_range(0..=99),
    ))
    .map(|(neg, whole, frac)| {
        let value = f64::from(whole) + f64::from(frac) / 100.0;
        if neg { -value } else { value }
    })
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
        0..=18,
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
        NamedColor::Rose,
        NamedColor::Amber,
        NamedColor::Green,
        NamedColor::Blue,
        NamedColor::Violet,
        NamedColor::Grey,
    ]);
    let align = pbt_gen::constant_from([Alignment::Left, Alignment::Center, Alignment::Right]);
    let number_format = pbt_gen::constant_from(
        [
            "$#,##0.00",
            "0.0%",
            "yyyy-mm-dd",
            "0.0% \"quoted\" \\ x",
            "",
        ]
        .map(str::to_owned),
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
                bold,
                italic,
                underline,
                strike,
                align,
                text,
                fill,
                number_format,
            };
            if format.is_empty() {
                format.bold = true;
            }
            format
        },
    )
}

fn format_rule_gen() -> Gen<FormatRule> {
    let target = pbt_gen::one_of([
        pbt_gen::tuple((row_gen(), column_gen(), row_gen(), column_gen())).map(
            |(r1, c1, r2, c2)| {
                let start = CellRef::new(r1.min(r2), c1.min(c2));
                let end = CellRef::new(r1.max(r2), c1.max(c2));
                FormatRange::Cells(CellRange::new(start, end).expect("valid range"))
            },
        ),
        pbt_gen::tuple((column_gen(), column_gen())).map(|(a, b)| FormatRange::Columns {
            from: a.min(b),
            to: a.max(b),
        }),
        pbt_gen::tuple((row_gen(), row_gen())).map(|(a, b)| FormatRange::Rows {
            from: a.min(b),
            to: a.max(b),
        }),
    ]);
    pbt_gen::tuple((target, cell_format_gen()))
        .map(|(target, format)| FormatRule { target, format })
}

fn kept_values_gen() -> Gen<BTreeMap<CellRef, String>> {
    pbt_gen::vec(
        pbt_gen::tuple((row_gen(), column_gen(), formula_gen())),
        0..=3,
    )
    .map(|items| {
        let mut map = BTreeMap::new();
        for (row, column, formula) in items {
            map.insert(CellRef::new(row, column), formula);
        }
        map
    })
}

fn sheet_gen() -> Gen<Sheet> {
    pbt_gen::tuple((
        cells_gen(),
        pbt_gen::vec(
            pbt_gen::tuple((column_gen(), pbt_gen::u32_range(0..=500))),
            0..=4,
        ),
        pbt_gen::tuple((pbt_gen::u32_range(0..=5), pbt_gen::u32_range(0..=5))),
        pbt_gen::vec(format_rule_gen(), 0..=4),
        kept_values_gen(),
    ))
    .map(
        |(cells, widths, (frozen_rows, frozen_columns), formats, kept_values)| {
            let mut column_widths = BTreeMap::new();
            for (col, width) in widths {
                column_widths.insert(col, width);
            }
            let mut sheet = Sheet::new("placeholder");
            sheet.cells = cells;
            sheet.column_widths = column_widths;
            sheet.frozen = FrozenPanes {
                rows: frozen_rows,
                columns: frozen_columns,
            };
            sheet.formats = formats;
            sheet.kept_values = kept_values;
            sheet
        },
    )
}

fn spreadsheet_gen() -> Gen<Spreadsheet> {
    pbt_gen::vec(sheet_gen(), 1..=3).map(|mut sheets| {
        for (idx, sheet) in sheets.iter_mut().enumerate() {
            sheet.name = format!("Sheet {}", idx + 1);
        }
        Spreadsheet::new(sheets)
    })
}

fn extras_gen() -> Gen<Vec<String>> {
    pbt_gen::vec(
        pbt_gen::constant_from(
            [
                "@future one value",
                "@mystery  two  spaces",
                "# comment here",
                "#  another  note",
                "@unknown direct",
            ]
            .map(str::to_owned),
        ),
        0..=3,
    )
}

#[tear_pbt::test(runs = 150)]
fn spreadsheet_round_trips_and_serializes_deterministically() {
    property(
        pbt_gen::tuple((spreadsheet_gen(), extras_gen())),
        |cx, (spreadsheet, extras)| {
            let text_once = spreadsheet.to_text();
            cx.collect(if spreadsheet.sheets.iter().all(|s| s.cells.is_empty()) {
                "no-cells"
            } else {
                "with-cells"
            });
            cx.collect(if extras.is_empty() {
                "no-extras"
            } else {
                "with-extras"
            });

            let parsed = match Spreadsheet::parse(&text_once) {
                Ok(parsed) => parsed,
                Err(err) => {
                    prop_assert!(
                        false,
                        "failed to parse own output at {}: {err}\n{text_once}",
                        err.line
                    );
                    return;
                }
            };
            prop_assert_eq!(&parsed, &spreadsheet);
            let text_twice = parsed.to_text();
            prop_assert_eq!(&text_twice, &text_once);
            prop_assert_eq!(&spreadsheet.to_text(), &text_once);

            // Insert unknown @ lines and comments at safe spots; they must survive word for word in place.
            let mut modified = String::new();
            let lines: Vec<&str> = text_once
                .strip_suffix('\n')
                .unwrap_or(&text_once)
                .split('\n')
                .collect();
            for line in lines {
                if line.starts_with("@sheet ") || line.starts_with("@rows ") {
                    if line.starts_with("@rows ") {
                        for extra in &extras {
                            modified.push_str(extra);
                            modified.push('\n');
                        }
                    }
                    modified.push_str(line);
                    modified.push('\n');
                    if line.starts_with("@sheet ") {
                        for extra in &extras {
                            modified.push_str(extra);
                            modified.push('\n');
                        }
                    }
                } else {
                    modified.push_str(line);
                    modified.push('\n');
                }
            }

            let with_extras = match Spreadsheet::parse(&modified) {
                Ok(parsed) => parsed,
                Err(err) => {
                    prop_assert!(
                        false,
                        "failed to parse modified file at {}: {err}\n{modified}",
                        err.line
                    );
                    return;
                }
            };
            prop_assert_eq!(&with_extras.to_text(), &modified);
            let reparsed = Spreadsheet::parse(&with_extras.to_text()).expect("reparse modified");
            prop_assert_eq!(&reparsed, &with_extras);
        },
    )
    .check();
}
