use std::collections::BTreeMap;

use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ColorChoice, FormatRange, FormatRule,
    FrozenPanes, NamedColor, Sheet, Spreadsheet,
};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn text_piece_gen() -> Gen<String> {
    let constants = [
        "",
        "plain",
        "\t",
        "\n",
        "\r",
        "trailing\r",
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
        ColorChoice::Auto,
        ColorChoice::Named(NamedColor::Rose),
        ColorChoice::Named(NamedColor::Amber),
        ColorChoice::Named(NamedColor::Green),
        ColorChoice::Named(NamedColor::Blue),
        ColorChoice::Named(NamedColor::Violet),
        ColorChoice::Named(NamedColor::Grey),
    ]);
    let align = pbt_gen::constant_from([
        Alignment::Auto,
        Alignment::Left,
        Alignment::Center,
        Alignment::Right,
    ]);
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
        pbt_gen::option(pbt_gen::bool()),
        pbt_gen::option(pbt_gen::bool()),
        pbt_gen::option(pbt_gen::bool()),
        pbt_gen::option(pbt_gen::bool()),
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
                format.bold = Some(true);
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

            // Insert unknown @ lines and comments after each sheet header and before its first rows run.
            let mut modified = String::new();
            let lines: Vec<&str> = text_once
                .strip_suffix('\n')
                .unwrap_or(&text_once)
                .split('\n')
                .collect();
            let mut seen_rows = false;
            for line in lines {
                if line.starts_with("@sheet ") {
                    seen_rows = false;
                    modified.push_str(line);
                    modified.push('\n');
                    for extra in &extras {
                        modified.push_str(extra);
                        modified.push('\n');
                    }
                } else if line.starts_with("@rows ") && !seen_rows {
                    seen_rows = true;
                    for extra in &extras {
                        modified.push_str(extra);
                        modified.push('\n');
                    }
                    modified.push_str(line);
                    modified.push('\n');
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

fn test_column_letters(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        out.push((b'A' + rem as u8) as char);
        column = (column - 1) / 26;
    }
    out.iter().rev().collect()
}

fn token_catalog() -> Vec<(String, CellValue)> {
    let date = |s: &str| CellValue::Date(rain_core::SpreadsheetDate::parse(s).expect("date"));
    [
        ("plain", CellValue::Text("plain".into())),
        ("two words", CellValue::Text("two words".into())),
        ("02139", CellValue::Text("02139".into())),
        ("00.5", CellValue::Text("00.5".into())),
        ("01.5", CellValue::Text("01.5".into())),
        ("-00.5", CellValue::Text("-00.5".into())),
        ("-0", CellValue::Text("-0".into())),
        (
            "12345678901234567890",
            CellValue::Text("12345678901234567890".into()),
        ),
        (
            "99999999999999999999999999999999999999999999999999999999999",
            CellValue::Text("99999999999999999999999999999999999999999999999999999999999".into()),
        ),
        (
            "12345678901234567890.50",
            CellValue::Text("12345678901234567890.50".into()),
        ),
        ("1200.50", CellValue::Number(1200.5)),
        ("0.0", CellValue::Number(0.0)),
        ("0", CellValue::Number(0.0)),
        ("1450", CellValue::Number(1450.0)),
        ("-42", CellValue::Number(-42.0)),
        ("1e3", CellValue::Text("1e3".into())),
        ("TRUE", CellValue::Bool(true)),
        ("FALSE", CellValue::Bool(false)),
        ("2026-12-24", date("2026-12-24")),
        ("2026-12-24T23:59:59.5", date("2026-12-24T23:59:59.5")),
        (
            "2026-12-24T23:59:60",
            CellValue::Text("2026-12-24T23:59:60".into()),
        ),
        ("2026-02-30", CellValue::Text("2026-02-30".into())),
        ("23:59:60", CellValue::Text("23:59:60".into())),
        ("=SUM(A1:B2)", CellValue::Formula("=SUM(A1:B2)".into())),
        ("=\"a\\tb\"", CellValue::Formula("=\"a\tb\"".into())),
        ("ends\\r", CellValue::Text("ends\r".into())),
        ("ends\\r\\r", CellValue::Text("ends\r\r".into())),
        ("line1\\nline2", CellValue::Text("line1\nline2".into())),
        ("tab\\there", CellValue::Text("tab\there".into())),
        ("back\\\\slash", CellValue::Text("back\\slash".into())),
        ("'apostrophe", CellValue::Text("apostrophe".into())),
        ("''already", CellValue::Text("'already".into())),
        ("'@first", CellValue::Text("@first".into())),
        ("'#hash", CellValue::Text("#hash".into())),
        ("middle@text", CellValue::Text("middle@text".into())),
        ("hash#text", CellValue::Text("hash#text".into())),
        ("'=not formula", CellValue::Text("=not formula".into())),
        ("''=not formula", CellValue::Text("'=not formula".into())),
    ]
    .into_iter()
    .map(|(raw, expected)| (raw.to_owned(), expected))
    .collect()
}

type GeneratedRun = (u32, u32, Vec<Vec<Option<usize>>>);
type GeneratedSheet = Vec<GeneratedRun>;
type GeneratedFile = (String, Vec<BTreeMap<CellRef, CellValue>>);

fn generated_run_gen() -> Gen<GeneratedRun> {
    let catalog_len = token_catalog().len();
    let start_row = pbt_gen::constant_from([1u32, 2, 3, 4]);
    let start_col = pbt_gen::constant_from([1u32, 2, 3, 5, 16384]);
    let token = pbt_gen::option(pbt_gen::usize_range(0..=catalog_len - 1));
    let row = pbt_gen::vec(token, 1..=4);
    let rows = pbt_gen::vec(row, 1..=3);
    pbt_gen::tuple((start_row, start_col, rows)).map(|(r, c, rows)| {
        if c == 16384 {
            let rows = rows
                .into_iter()
                .map(|mut row| {
                    row.truncate(1);
                    row
                })
                .collect();
            (r, c, rows)
        } else {
            (r, c, rows)
        }
    })
}

fn generated_sheets_gen() -> Gen<Vec<GeneratedSheet>> {
    pbt_gen::vec(pbt_gen::vec(generated_run_gen(), 1..=4), 1..=2)
}

fn generated_file_gen() -> Gen<GeneratedFile> {
    let catalog = token_catalog();
    pbt_gen::tuple((
        generated_sheets_gen(),
        pbt_gen::constant_from(["\n", "\r\n"]),
    ))
    .map(move |(sheets, eol)| {
        let mut text = format!("# rain-spreadsheet 1{eol}");
        let mut expected: Vec<BTreeMap<CellRef, CellValue>> = Vec::new();
        for (sheet_idx, runs) in sheets.into_iter().enumerate() {
            text.push_str(eol);
            text.push_str(&format!("@sheet Sheet {}{eol}", sheet_idx + 1));
            let mut sheet_cells = BTreeMap::new();
            for (start_row, start_col, rows) in runs {
                if start_col > 1 {
                    text.push_str(&format!(
                        "@rows {start_row} {}{eol}",
                        test_column_letters(start_col)
                    ));
                } else {
                    text.push_str(&format!("@rows {start_row}{eol}"));
                }
                for (row_idx, tokens) in rows.into_iter().enumerate() {
                    let row_number = start_row + row_idx as u32;
                    let mut fields = Vec::with_capacity(tokens.len());
                    for (col_idx, token) in tokens.into_iter().enumerate() {
                        let column = start_col + col_idx as u32;
                        match token {
                            Some(idx) => {
                                let (raw, value) = &catalog[idx];
                                fields.push(raw.clone());
                                sheet_cells.insert(CellRef::new(row_number, column), value.clone());
                            }
                            None => fields.push(String::new()),
                        }
                    }
                    text.push_str(&fields.join("\t"));
                    text.push_str(eol);
                }
            }
            expected.push(sheet_cells);
        }
        (text, expected)
    })
}

#[tear_pbt::test(runs = 150)]
fn generated_file_text_round_trips_without_losing_cell_digits_or_characters() {
    property(generated_file_gen(), |cx, (file_text, expected_cells)| {
        let parsed = match Spreadsheet::parse(&file_text) {
            Ok(parsed) => {
                cx.collect("accepted");
                parsed
            }
            Err(_) => {
                cx.collect("rejected");
                return;
            }
        };
        prop_assert_eq!(parsed.sheets.len(), expected_cells.len());
        for (sheet_idx, expected) in expected_cells.iter().enumerate() {
            prop_assert_eq!(&parsed.sheets[sheet_idx].cells, expected);
        }

        let written = parsed.to_text();
        let reparsed = match Spreadsheet::parse(&written) {
            Ok(reparsed) => reparsed,
            Err(err) => {
                prop_assert!(
                    false,
                    "written output did not parse at {}: {err}\ninput:\n{file_text}\noutput:\n{written}",
                    err.line
                );
                return;
            }
        };
        prop_assert_eq!(&reparsed, &parsed);
        for (sheet_idx, expected) in expected_cells.iter().enumerate() {
            prop_assert_eq!(&reparsed.sheets[sheet_idx].cells, expected);
        }
        prop_assert_eq!(&reparsed.to_text(), &written);
    })
    .check();
}

fn random_formula_gen() -> Gen<String> {
    let refs = ["A1", "B2", "C3", "D1", "Data!A1", "Calc!B2", "Extra!C3"];
    let ranges = ["A1:B2", "Data!A1:B2", "Calc!B1:C2", "Extra!A2:B3"];
    pbt_gen::tuple((
        pbt_gen::usize_range(0..=9),
        pbt_gen::usize_range(0..=refs.len() - 1),
        pbt_gen::usize_range(0..=refs.len() - 1),
        pbt_gen::usize_range(0..=ranges.len() - 1),
        pbt_gen::u32_range(1..=97),
    ))
    .map(move |(kind, first, second, range, value)| {
        let left = refs[first % refs.len()];
        let right = refs[second % refs.len()];
        match kind {
            0 => format!("={left}+{value}"),
            1 => format!("={left}*{value}+{right}"),
            2 => format!("=SUM({})", ranges[range % ranges.len()]),
            3 => format!("=IF({left}>0,\"pos\",\"neg\")"),
            4 => format!("=CONCAT({left},\"!\")"),
            5 => format!("=DATE(2026,1,1)+{value}"),
            6 => format!("=FOOBAR({left})"),
            7 => format!("=1/{value}"),
            8 => "=SEQUENCE(2,2)".to_owned(),
            _ => format!("=Invalid{value}({left})"),
        }
    })
}

fn formula_spreadsheet_gen() -> Gen<Spreadsheet> {
    pbt_gen::tuple((
        pbt_gen::vec(
            pbt_gen::tuple((
                pbt_gen::usize_range(0..=2),
                pbt_gen::u32_range(1..=6),
                pbt_gen::u32_range(1..=6),
                random_formula_gen(),
            )),
            0..=30,
        ),
        pbt_gen::vec(format_rule_gen(), 0..=3),
        pbt_gen::bool(),
    ))
    .map(|(formulas, formats, use_kept)| {
        let names = ["Data", "Calc", "Extra"];
        let date = rain_core::SpreadsheetDate::parse("2026-01-02").expect("fixed date");
        let mut sheets: Vec<Sheet> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mut sheet = Sheet::new(*name);
                sheet
                    .cells
                    .insert(CellRef::new(1, 1), CellValue::Number(index as f64 + 1.0));
                sheet
                    .cells
                    .insert(CellRef::new(2, 1), CellValue::Text(format!("text {index}")));
                sheet
                    .cells
                    .insert(CellRef::new(1, 2), CellValue::Number(2.5));
                sheet
                    .cells
                    .insert(CellRef::new(2, 2), CellValue::Bool(index == 0));
                sheet
                    .cells
                    .insert(CellRef::new(5, 1), CellValue::Date(date));
                sheet
            })
            .collect();
        for (sheet_index, row, column, formula) in formulas {
            let sheet = &mut sheets[sheet_index];
            let cell = CellRef::new(row, column);
            if use_kept && row == 6 && column == 6 {
                sheet.cells.insert(cell, CellValue::Number(7.0));
                sheet.kept_values.insert(cell, formula);
            } else {
                sheet.cells.insert(cell, CellValue::Formula(formula));
            }
        }
        sheets[0].formats = formats;
        Spreadsheet::new(sheets)
    })
}

#[tear_pbt::test(runs = 100)]
fn random_formulas_give_the_same_results_after_save_and_reopen() {
    property(formula_spreadsheet_gen(), |cx, spreadsheet| {
        let range = CellRange::parse_a1("A1:H8").unwrap();
        let read_all = |spreadsheet: &Spreadsheet| {
            let mut sheets = Vec::new();
            for sheet in &spreadsheet.sheets {
                let page = match spreadsheet.calculate_cells(&sheet.name, range, None, 2000) {
                    Ok(Some(page)) => page,
                    Ok(None) => {
                        prop_assert!(false, "missing sheet {}", sheet.name);
                        return Vec::new();
                    }
                    Err(err) => {
                        prop_assert!(false, "calculation failed for {}: {err}", sheet.name);
                        return Vec::new();
                    }
                };
                sheets.push((sheet.name.clone(), page));
            }
            sheets
        };
        let before = read_all(&spreadsheet);
        let text = spreadsheet.to_text();
        let parsed = match Spreadsheet::parse(&text) {
            Ok(parsed) => parsed,
            Err(err) => {
                prop_assert!(
                    false,
                    "failed to parse own output at {}: {err}\n{text}",
                    err.line
                );
                return;
            }
        };
        cx.collect(
            if before
                .iter()
                .any(|(_, page)| page.cells.iter().any(|c| !c.live))
            {
                "has-kept"
            } else {
                "no-kept"
            },
        );
        prop_assert_eq!(&parsed, &spreadsheet);
        let after = read_all(&parsed);
        prop_assert_eq!(&before, &after);
        for (sheet_name, page) in &after {
            let sheet = parsed.sheet(sheet_name).expect("sheet exists");
            for cell in &page.cells {
                if let Some(stored) = sheet.cells.get(&cell.cell)
                    && let CellValue::Formula(formula) = stored
                    && !sheet.kept_values.contains_key(&cell.cell)
                {
                    prop_assert_eq!(&cell.contents, &CellValue::Formula(formula.clone()));
                }
            }
        }
    })
    .check();
}

type EditSpecCell = (u32, u32, String);
type EditSpecOp = (bool, usize, Vec<EditSpecCell>);

fn edit_spec_gen() -> Gen<Vec<EditSpecOp>> {
    let mut raw_tokens: Vec<String> = token_catalog().into_iter().map(|(raw, _)| raw).collect();
    raw_tokens.extend(
        [
            "C:\\Users",
            "C:\\new",
            "tab\there",
            "line1\nline2",
            "carriage\rreturn",
            "'apostrophe",
            "''already",
            "#hash",
            "@first",
            "",
            "1e3",
            "=SUM(A1:A2)",
        ]
        .map(str::to_owned),
    );
    let cell = pbt_gen::tuple((row_gen(), column_gen(), pbt_gen::constant_from(raw_tokens)));
    pbt_gen::vec(
        pbt_gen::tuple((
            pbt_gen::bool(),
            pbt_gen::usize_range(0..=2),
            pbt_gen::vec(cell, 1..=4),
        )),
        1..=3,
    )
}

fn insert_extras(text: &str, extras: &[String]) -> String {
    let mut modified = String::new();
    let lines: Vec<&str> = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect();
    let mut seen_rows = false;
    for line in lines {
        if line.starts_with("@sheet ") {
            seen_rows = false;
            modified.push_str(line);
            modified.push('\n');
            for extra in extras {
                modified.push_str(extra);
                modified.push('\n');
            }
        } else if line.starts_with("@rows ") && !seen_rows {
            seen_rows = true;
            for extra in extras {
                modified.push_str(extra);
                modified.push('\n');
            }
            modified.push_str(line);
            modified.push('\n');
        } else {
            modified.push_str(line);
            modified.push('\n');
        }
    }
    modified
}

#[tear_pbt::test(runs = 120)]
fn applying_an_edit_batch_then_its_reverse_restores_canonical_bytes() {
    property(
        pbt_gen::tuple((spreadsheet_gen(), extras_gen(), edit_spec_gen())),
        |cx, (spreadsheet, extras, spec)| {
            let base_text = spreadsheet.to_text();
            let with_extras = insert_extras(&base_text, &extras);
            let mut before = match Spreadsheet::parse(&with_extras) {
                Ok(parsed) => parsed,
                Err(err) => {
                    prop_assert!(
                        false,
                        "failed to parse fixture at {}: {err}\n{with_extras}",
                        err.line
                    );
                    return;
                }
            };
            let canonical_before = before.to_text();
            prop_assert_eq!(&canonical_before, &with_extras);
            let sheet_count = before.sheets.len();
            let mut ops = Vec::new();
            for (is_set, sheet_idx, cells) in &spec {
                let sheet = format!("Sheet {}", sheet_idx % sheet_count + 1);
                if *is_set {
                    ops.push(rain_core::EditOp::SetCells {
                        sheet,
                        cells: rain_core::CellAssignments(
                            cells
                                .iter()
                                .map(|(row, column, value)| rain_core::CellAssignment {
                                    cell: CellRef::new(*row, *column),
                                    value: value.clone().into(),
                                    kept: None,
                                })
                                .collect(),
                        ),
                    });
                } else {
                    ops.push(rain_core::EditOp::ClearCells {
                        sheet,
                        cells: rain_core::ClearTargets(
                            cells
                                .iter()
                                .map(|(row, column, _)| rain_core::ClearCell {
                                    cell: CellRef::new(*row, *column),
                                    kept: None,
                                })
                                .collect(),
                        ),
                    });
                }
            }
            let applied = match before.apply_edit(&ops) {
                Ok(applied) => applied,
                Err(err) => {
                    prop_assert!(false, "valid batch rejected: {err}");
                    return;
                }
            };
            let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(1));
            let restored = before.apply_edit(&reverse.ops);
            prop_assert!(restored.is_ok(), "reverse rejected: {:?}", restored.err());
            prop_assert_eq!(&before.to_text(), &canonical_before);
            cx.collect(if reverse.ops.is_empty() {
                "empty-reverse"
            } else {
                "reverse-ops"
            });
        },
    )
    .check();
}

#[tear_pbt::test(runs = 200)]
fn typing_the_shown_typed_text_round_trips_every_value() {
    property(cell_value_gen(), |cx, value| {
        let shown = rain_core::typed_cell_text(&value);
        prop_assert_eq!(
            rain_core::parse_typed_cell(&shown),
            Some(value.clone()),
            "shown={:?}",
            shown
        );
        cx.collect(if shown.starts_with('\'') {
            "quoted"
        } else {
            "raw"
        });
    })
    .check();
}

#[test]
fn typed_text_is_shortest_and_does_not_over_quote() {
    use rain_core::{CellValue, typed_cell_text};
    assert_eq!(
        typed_cell_text(&CellValue::Text("infinity".into())),
        "infinity"
    );
    assert_eq!(typed_cell_text(&CellValue::Text("1e5".into())), "1e5");
    assert_eq!(typed_cell_text(&CellValue::Text("02139".into())), "02139");
    assert_eq!(typed_cell_text(&CellValue::Text("0123".into())), "0123");
    assert_eq!(typed_cell_text(&CellValue::Text("".into())), "'");
    assert_eq!(typed_cell_text(&CellValue::Text("'".into())), "''");
    assert_eq!(typed_cell_text(&CellValue::Text("TRUE".into())), "'TRUE");
    assert_eq!(typed_cell_text(&CellValue::Number(1450.0)), "1450");
    assert_eq!(typed_cell_text(&CellValue::Number(1e5)), "100000");
    for number in [
        1e300,
        1e-300,
        f64::MAX,
        f64::MIN_POSITIVE,
        0.30000000000000004,
        1234567890123456.0,
        -0.0,
    ] {
        let value = CellValue::Number(number);
        let shown = typed_cell_text(&value);
        assert_eq!(
            rain_core::parse_typed_cell(&shown),
            Some(value),
            "number {number} shown {shown}"
        );
    }
}
