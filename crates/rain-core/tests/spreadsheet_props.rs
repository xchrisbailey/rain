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
                "=SUM(A2:C1048576)",
                "=SUM(A2:XFD4)",
                "=SUM(A:A)",
                "=SUM(1:1)",
                "=SUM(A2:INDEX(A:A,5))",
                "=SUM(A2:OFFSET(A2,2,0))",
                "=SUM('Sheet 1'!A1:A4)",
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
type EditSpecOp = (usize, usize, usize, u32, u32, Vec<EditSpecCell>);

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
    let other_op = pbt_gen::tuple((
        pbt_gen::usize_range(0..=12),
        pbt_gen::usize_range(0..=99),
        pbt_gen::usize_range(0..=99),
        pbt_gen::u32_range(1..=20),
        pbt_gen::u32_range(1..=3),
        pbt_gen::vec(cell.clone(), 1..=4),
    ));
    pbt_gen::tuple((
        pbt_gen::usize_range(0..=99),
        pbt_gen::usize_range(0..=99),
        pbt_gen::u32_range(1..=20),
        pbt_gen::u32_range(1..=3),
        pbt_gen::vec(cell, 1..=4),
        pbt_gen::vec(other_op, 2..=4),
    ))
    .map(|(sheet_idx, aux, row, count, cells, other)| {
        let mut ops = vec![(0, sheet_idx, aux, row, count, cells)];
        ops.extend(other);
        ops
    })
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

fn apply_batch_allowing_result_changes(
    spreadsheet: &mut Spreadsheet,
    batch: &rain_core::EditBatch,
) -> Result<rain_core::AppliedEdit, rain_core::EditError> {
    match spreadsheet.apply_batch(batch) {
        Ok(applied) => Ok(applied),
        Err(error) if error.to_string().contains("would show") => {
            let mut accepted = batch.clone();
            accepted.allow_changed_results = true;
            spreadsheet.apply_batch(&accepted)
        }
        Err(error) => Err(error),
    }
}

#[tear_pbt::test(runs = 2000)]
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
            let mut shadow = before.sheet_names();
            let mut ops = Vec::new();
            for (op_index, (kind, sheet_idx, aux, row_or_col, count, cells)) in
                spec.iter().enumerate()
            {
                let sheet_index = if shadow.is_empty() {
                    0
                } else {
                    sheet_idx % shadow.len()
                };
                match kind {
                    0 | 1 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let sheet = shadow[sheet_index].clone();
                        if *kind == 0 {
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
                    2 | 3 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let sheet = shadow[sheet_index].clone();
                        if *kind == 2 {
                            ops.push(rain_core::EditOp::InsertRows {
                                sheet,
                                row: *row_or_col,
                                count: *count,
                                restore: None,
                            });
                        } else {
                            ops.push(rain_core::EditOp::DeleteRows {
                                sheet,
                                row: *row_or_col,
                                count: *count,
                                restore: None,
                            });
                        }
                    }
                    4 | 5 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let sheet = shadow[sheet_index].clone();
                        if *kind == 4 {
                            ops.push(rain_core::EditOp::InsertColumns {
                                sheet,
                                column: *row_or_col,
                                count: *count,
                                restore: None,
                            });
                        } else {
                            ops.push(rain_core::EditOp::DeleteColumns {
                                sheet,
                                column: *row_or_col,
                                count: *count,
                                restore: None,
                            });
                        }
                    }
                    6 => {
                        let name = format!("Added {op_index}");
                        let position = aux % (shadow.len() + 1);
                        shadow.insert(position, name.clone());
                        ops.push(rain_core::EditOp::AddSheet {
                            name,
                            index: Some(position as u32),
                            restore: None,
                        });
                    }
                    7 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let old = shadow[sheet_index].clone();
                        let new = format!("Renamed {op_index}");
                        if old.to_lowercase() == new.to_lowercase() {
                            continue;
                        }
                        shadow[sheet_index] = new.clone();
                        ops.push(rain_core::EditOp::RenameSheet {
                            sheet: old,
                            name: new,
                            restore: None,
                        });
                    }
                    8 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let from = sheet_index;
                        let to = aux % shadow.len();
                        let name = shadow.remove(from);
                        shadow.insert(to, name.clone());
                        ops.push(rain_core::EditOp::MoveSheet {
                            sheet: name,
                            index: to as u32,
                        });
                    }
                    9 => {
                        if shadow.len() <= 1 {
                            continue;
                        }
                        let name = shadow.remove(sheet_index);
                        ops.push(rain_core::EditOp::DeleteSheet {
                            sheet: name,
                            restore: None,
                        });
                    }
                    10 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let sheet = shadow[sheet_index].clone();
                        let range = match aux % 4 {
                            0 => rain_core::whole_sheet_target(),
                            1 => {
                                let r1 = *row_or_col;
                                let r2 = (r1 + (*count % 3)).min(50);
                                let c1 = (aux % 5) as u32 + 1;
                                let c2 = c1 + (*count % 3);
                                FormatRange::Cells(
                                    CellRange::new(CellRef::new(r1, c1), CellRef::new(r2, c2))
                                        .expect("format range"),
                                )
                            }
                            2 => FormatRange::Columns {
                                from: (aux % 6) as u32 + 1,
                                to: (aux % 6) as u32 + 1 + (*count % 2),
                            },
                            _ => FormatRange::Rows {
                                from: *row_or_col,
                                to: *row_or_col + (*count % 2),
                            },
                        };
                        let mut format = rain_core::CellFormat::default();
                        match aux % 8 {
                            0 => format.bold = Some(true),
                            1 => format.bold = Some(false),
                            2 => {
                                format.fill = Some(rain_core::ColorChoice::Named(
                                    rain_core::NamedColor::Blue,
                                ));
                            }
                            3 => format.fill = Some(rain_core::ColorChoice::Auto),
                            4 => format.align = Some(rain_core::Alignment::Center),
                            5 => format.number_format = Some("$#,##0.00".to_owned()),
                            6 => format.number_format = Some(String::new()),
                            _ => {
                                format.italic = Some(true);
                                format.text = Some(rain_core::ColorChoice::Named(
                                    rain_core::NamedColor::Rose,
                                ));
                            }
                        }
                        ops.push(rain_core::EditOp::Format {
                            sheet,
                            range,
                            format,
                            restore: None,
                        });
                    }
                    11 => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let sheet = shadow[sheet_index].clone();
                        let column = *row_or_col;
                        ops.push(rain_core::EditOp::SetColumnWidths {
                            sheet,
                            widths: vec![
                                rain_core::ColumnWidth {
                                    column,
                                    width: Some(24 + *count * 20),
                                },
                                rain_core::ColumnWidth {
                                    column: column + 1,
                                    width: (*count % 2 == 0).then_some(90),
                                },
                            ],
                            restore: None,
                        });
                    }
                    _ => {
                        if shadow.is_empty() {
                            continue;
                        }
                        let sheet = shadow[sheet_index].clone();
                        ops.push(rain_core::EditOp::SetFrozen {
                            sheet,
                            frozen: rain_core::FrozenPanes {
                                rows: *count % 4,
                                columns: (aux % 3) as u32,
                            },
                            restore: None,
                        });
                    }
                }
            }
            if ops.is_empty() {
                return;
            }
            let initial_batch = rain_core::EditBatch {
                base_rev: rain_core::SpreadsheetRevision::new(0),
                ops,
                allow_changed_results: false,
                origin: None,
            };
            let applied = match apply_batch_allowing_result_changes(&mut before, &initial_batch) {
                Ok(applied) => applied,
                Err(err) => {
                    let text = err.to_string();
                    if text.contains("past the last") || text.contains("cannot be parsed") {
                        // Invalid formulas must stay unchanged or the edit is refused.
                        prop_assert_eq!(&before.to_text(), &canonical_before);
                        cx.collect("refused");
                        return;
                    }
                    prop_assert!(false, "valid batch rejected: {text}");
                    return;
                }
            };
            let after_text = before.to_text();
            let undo = applied.reverse_batch(rain_core::SpreadsheetRevision::new(1));
            let serialized = serde_json::to_string(&undo).expect("reverse serializes");
            let parsed: rain_core::EditBatch =
                serde_json::from_str(&serialized).expect("reverse deserializes");
            prop_assert!(
                parsed.allow_changed_results,
                "server reversal must accept changed results"
            );
            let undo_applied = apply_batch_allowing_result_changes(&mut before, &parsed);
            prop_assert!(
                undo_applied.is_ok(),
                "undo rejected: {:?}",
                undo_applied.err()
            );
            prop_assert_eq!(&before.to_text(), &canonical_before);
            let undo_applied = undo_applied.unwrap_or_else(|_| unreachable!());

            let redo = undo_applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
            let serialized = serde_json::to_string(&redo).expect("redo serializes");
            let redo_batch: rain_core::EditBatch =
                serde_json::from_str(&serialized).expect("redo deserializes");
            prop_assert!(
                redo_batch.allow_changed_results,
                "reversal of a reversal must accept changed results"
            );
            let redo_applied = apply_batch_allowing_result_changes(&mut before, &redo_batch);
            prop_assert!(
                redo_applied.is_ok(),
                "redo rejected: {:?}",
                redo_applied.err()
            );
            prop_assert_eq!(&before.to_text(), &after_text);
            let redo_applied = redo_applied.unwrap_or_else(|_| unreachable!());

            let undo2 = redo_applied.reverse_batch(rain_core::SpreadsheetRevision::new(3));
            let undo2_batch: rain_core::EditBatch =
                serde_json::from_str(&serde_json::to_string(&undo2).expect("undo2 serializes"))
                    .expect("undo2 deserializes");
            prop_assert!(
                undo2_batch.allow_changed_results,
                "second undo must accept changed results"
            );
            let undo2_applied = apply_batch_allowing_result_changes(&mut before, &undo2_batch);
            prop_assert!(
                undo2_applied.is_ok(),
                "undo2 rejected: {:?}",
                undo2_applied.err()
            );
            prop_assert_eq!(&before.to_text(), &canonical_before);
            let undo2_applied = undo2_applied.unwrap_or_else(|_| unreachable!());

            let redo2 = undo2_applied.reverse_batch(rain_core::SpreadsheetRevision::new(4));
            let redo2_batch: rain_core::EditBatch =
                serde_json::from_str(&serde_json::to_string(&redo2).expect("redo2 serializes"))
                    .expect("redo2 deserializes");
            prop_assert!(
                redo2_batch.allow_changed_results,
                "second redo must accept changed results"
            );
            let redo2_applied = apply_batch_allowing_result_changes(&mut before, &redo2_batch);
            prop_assert!(
                redo2_applied.is_ok(),
                "redo2 rejected: {:?}",
                redo2_applied.err()
            );
            prop_assert_eq!(&before.to_text(), &after_text);
            cx.collect(if parsed.ops.is_empty() {
                "empty-reverse"
            } else {
                "reverse-ops"
            });
            if applied.structure.is_some() {
                cx.collect("structural");
            }
        },
    )
    .total_generation_timeout_ms(None)
    .slow_case_ms(None)
    .check();
}

fn structural_edit_spec_gen() -> Gen<(usize, usize, u32, u32)> {
    pbt_gen::tuple((
        pbt_gen::usize_range(0..=4),
        pbt_gen::usize_range(0..=99),
        pbt_gen::u32_range(1..=8),
        pbt_gen::u32_range(1..=2),
    ))
}

fn realistic_text_gen() -> Gen<String> {
    pbt_gen::tuple((
        pbt_gen::u32_range(1..=50),
        pbt_gen::u32_range(1..=50),
        pbt_gen::u32_range(1..=50),
        pbt_gen::u32_range(1..=50),
    ))
    .map(|(a, b, c, d)| {
        let d2 = d + 20;
        format!(
            "# rain-spreadsheet 1\n\n\
@sheet Data\n@rows 1\n{a}\n{b}\n{c}\n{d}\n\n\
@sheet Q1 2024\n@rows 1\n10\t20\n30\t40\n\n\
@sheet Budget\n@rows 1\nItem\tPlanned\tActual\tShare\n\
Rent\t{a}\t{a}\t=C2/C6\n\
Food\t{b}\t{b}\t=C3/C6\n\
Car\t{c}\t{c}\t=C4/C6\n\
Save\t{d}\t{d}\t=C5/C6\n\
Total\t=SUM(B2:B5)\t=SUM(C2:C5)\t=B6/C6\n\n\
@sheet Balance\n@rows 1\nDate\tAmount\tBalance\n\
2026-01-01\t10\t=A2\n\
2026-01-02\t-3\t=C2+B3\n\
2026-01-03\t5\t=C3+B4\n\n\
@sheet List\n@rows 2\n\
=ROW()-1\t=\"Item \"&A2\n\
=ROW()-1\t=\"Item \"&A3\n\
=ROW()-1\t=\"Item \"&A4\n\
=ROW()-1\t=\"Item \"&A5\n\n\
@sheet LookupData\n@rows 1\nkey\tvalue\na\t10\nb\t20\nc\t30\n\n\
@sheet Lookup\n@rows 1\n\
=VLOOKUP(\"b\",LookupData!A2:B4,2,FALSE)\t=INDEX(LookupData!B1:B4,2)\t=SUM(LookupData!A1:B4)\n\
=TODAY()\t=TODAY()+1\t='Q1 2024'!A1+'Q1 2024'!B1\n\n\
@sheet Shapes\n@rows 2\n\
x\ty\tz\t=A1048576\t=SUM(A2:INDEX(A:A,5))\t=SUM(Data!A1:Data!A4)\n\
u\tv\tw\t=SUM(A2:OFFSET(A2,2,0))\t=SUM(Data!A1:Data!{d2})\t=SUM(Data!A1:Data!A4)\n"
        )
    })
}

fn page_results(
    spreadsheet: &Spreadsheet,
    range: CellRange,
) -> BTreeMap<(String, CellRef), (String, rain_core::CellValueType, Option<String>)> {
    let mut results = BTreeMap::new();
    for sheet in &spreadsheet.sheets {
        let page = spreadsheet
            .calculate_cells(&sheet.name, range, None, 2000)
            .expect("calculation works")
            .expect("sheet exists");
        for cell in page.cells {
            results.insert(
                (sheet.name.clone(), cell.cell),
                (cell.displayed, cell.value_type, cell.error),
            );
        }
    }
    results
}

fn special_formula(text: &str) -> bool {
    const NAMES: &[&str] = &[
        "NOW",
        "TODAY",
        "RAND",
        "RANDBETWEEN",
        "RANDARRAY",
        "ROW",
        "COLUMN",
        "ROWS",
        "COLUMNS",
        "CELL",
        "SHEET",
        "SHEETS",
        "INFO",
        "INDIRECT",
        "FORMULATEXT",
    ];
    let upper = text.to_uppercase();
    NAMES.iter().any(|name| upper.contains(&format!("{name}(")))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ParsedRef {
    Single {
        sheet: String,
        cell: CellRef,
    },
    Range {
        sheet: String,
        start: CellRef,
        end: CellRef,
    },
}

impl ParsedRef {
    fn shape(&self) -> (String, u32, u32) {
        match self {
            Self::Single { sheet, .. } => (sheet.to_lowercase(), 0, 0),
            Self::Range { sheet, start, end } => (
                sheet.to_lowercase(),
                end.row - start.row,
                end.column - start.column,
            ),
        }
    }
}

fn collect_refs_node(
    node: &ironcalc_base::expressions::parser::Node,
    context_sheet: &str,
    ctx_row: i32,
    ctx_col: i32,
    sheet_names: &[String],
    out: &mut Vec<ParsedRef>,
) {
    use ironcalc_base::expressions::parser::Node;
    let abs =
        |absolute: bool, value: i32, origin: i32| if absolute { value } else { value + origin };
    let sheet_name = |name: &Option<String>, index: u32| -> String {
        if name.is_some() {
            sheet_names
                .get(index as usize)
                .cloned()
                .unwrap_or_else(|| name.clone().unwrap_or_default())
        } else {
            context_sheet.to_owned()
        }
    };
    match node {
        Node::ReferenceKind {
            sheet_name: sn,
            sheet_index,
            absolute_row,
            absolute_column,
            row,
            column,
        } => {
            let r = abs(*absolute_row, *row, ctx_row);
            let c = abs(*absolute_column, *column, ctx_col);
            if r >= 1 && c >= 1 {
                out.push(ParsedRef::Single {
                    sheet: sheet_name(sn, *sheet_index),
                    cell: CellRef::new(r as u32, c as u32),
                });
            }
        }
        Node::RangeKind {
            sheet_name: sn,
            sheet_index,
            absolute_row1,
            absolute_column1,
            row1,
            column1,
            absolute_row2,
            absolute_column2,
            row2,
            column2,
        } => {
            let r1 = abs(*absolute_row1, *row1, ctx_row);
            let c1 = abs(*absolute_column1, *column1, ctx_col);
            let r2 = abs(*absolute_row2, *row2, ctx_row);
            let c2 = abs(*absolute_column2, *column2, ctx_col);
            if r1 >= 1 && c1 >= 1 && r2 >= 1 && c2 >= 1 {
                out.push(ParsedRef::Range {
                    sheet: sheet_name(sn, *sheet_index),
                    start: CellRef::new(r1.min(r2) as u32, c1.min(c2) as u32),
                    end: CellRef::new(r1.max(r2) as u32, c1.max(c2) as u32),
                });
            }
        }
        Node::OpRangeKind { left, right } => {
            // Repeated Sheet prefixes (Data!A1:Data!A4) parse as a range
            // operator over two references rather than a RangeKind.
            let mut left_refs = Vec::new();
            let mut right_refs = Vec::new();
            collect_refs_node(
                left,
                context_sheet,
                ctx_row,
                ctx_col,
                sheet_names,
                &mut left_refs,
            );
            collect_refs_node(
                right,
                context_sheet,
                ctx_row,
                ctx_col,
                sheet_names,
                &mut right_refs,
            );
            match (left_refs.as_slice(), right_refs.as_slice()) {
                (
                    [
                        ParsedRef::Single {
                            sheet: left_sheet,
                            cell: left_cell,
                        },
                    ],
                    [
                        ParsedRef::Single {
                            sheet: right_sheet,
                            cell: right_cell,
                        },
                    ],
                ) if left_sheet.eq_ignore_ascii_case(right_sheet) => {
                    out.push(ParsedRef::Range {
                        sheet: left_sheet.clone(),
                        start: CellRef::new(
                            left_cell.row.min(right_cell.row),
                            left_cell.column.min(right_cell.column),
                        ),
                        end: CellRef::new(
                            left_cell.row.max(right_cell.row),
                            left_cell.column.max(right_cell.column),
                        ),
                    });
                }
                _ => {
                    out.extend(left_refs);
                    out.extend(right_refs);
                }
            }
        }
        Node::OpIntersectKind { left, right }
        | Node::OpConcatenateKind { left, right }
        | Node::OpSumKind { left, right, .. }
        | Node::OpProductKind { left, right, .. }
        | Node::OpPowerKind { left, right }
        | Node::CompareKind { left, right, .. } => {
            collect_refs_node(left, context_sheet, ctx_row, ctx_col, sheet_names, out);
            collect_refs_node(right, context_sheet, ctx_row, ctx_col, sheet_names, out);
        }
        Node::OpUnionKind(areas) => {
            for area in areas {
                collect_refs_node(area, context_sheet, ctx_row, ctx_col, sheet_names, out);
            }
        }
        Node::FunctionKind { args, .. } | Node::NamedFunctionKind { args, .. } => {
            for arg in args {
                collect_refs_node(arg, context_sheet, ctx_row, ctx_col, sheet_names, out);
            }
        }
        Node::LambdaDefKind { body, .. } => {
            collect_refs_node(body, context_sheet, ctx_row, ctx_col, sheet_names, out);
        }
        Node::LambdaCallKind { lambda, args } => {
            collect_refs_node(lambda, context_sheet, ctx_row, ctx_col, sheet_names, out);
            for arg in args {
                collect_refs_node(arg, context_sheet, ctx_row, ctx_col, sheet_names, out);
            }
        }
        Node::ImplicitIntersection { child, .. } | Node::SpillRangeOperator { child } => {
            collect_refs_node(child, context_sheet, ctx_row, ctx_col, sheet_names, out);
        }
        Node::UnaryKind { right, .. } => {
            collect_refs_node(right, context_sheet, ctx_row, ctx_col, sheet_names, out);
        }
        _ => {}
    }
}

fn parsed_refs(
    text: &str,
    context_sheet: &str,
    cell: CellRef,
    sheet_names: &[String],
) -> Vec<ParsedRef> {
    let mut parser = ironcalc_base::expressions::parser::new_parser_english(
        sheet_names.to_vec(),
        Vec::new(),
        std::collections::HashMap::new(),
    );
    let context = ironcalc_base::expressions::types::CellReferenceRC {
        sheet: context_sheet.to_owned(),
        row: cell.row as i32,
        column: cell.column as i32,
    };
    let body = text.strip_prefix('=').unwrap_or(text);
    let node = parser.parse(body, &context);
    let mut refs = Vec::new();
    collect_refs_node(
        &node,
        context_sheet,
        context.row,
        context.column,
        sheet_names,
        &mut refs,
    );
    refs
}

fn map_cell_for_spec(
    kind: usize,
    target_sheet: &str,
    at: u32,
    count: u32,
    sheet: &str,
    cell: CellRef,
) -> Option<(String, CellRef)> {
    match kind {
        0 | 1 if sheet == target_sheet => {
            let end = at + count - 1;
            let mut new_cell = cell;
            if kind == 0 {
                if cell.row >= at {
                    new_cell.row += count;
                }
                Some((sheet.to_owned(), new_cell))
            } else if cell.row >= at && cell.row <= end {
                None
            } else {
                if cell.row > end {
                    new_cell.row -= count;
                }
                Some((sheet.to_owned(), new_cell))
            }
        }
        2 | 3 if sheet == target_sheet => {
            let end = at + count - 1;
            let mut new_cell = cell;
            if kind == 2 {
                if cell.column >= at {
                    new_cell.column += count;
                }
                Some((sheet.to_owned(), new_cell))
            } else if cell.column >= at && cell.column <= end {
                None
            } else {
                if cell.column > end {
                    new_cell.column -= count;
                }
                Some((sheet.to_owned(), new_cell))
            }
        }
        4 if sheet == target_sheet => Some(("Renamed".to_owned(), cell)),
        _ => Some((sheet.to_owned(), cell)),
    }
}

#[tear_pbt::test(runs = 40)]
fn random_formulas_and_structural_edits_never_silently_change_results() {
    property(
        pbt_gen::tuple((realistic_text_gen(), structural_edit_spec_gen())),
        |cx, (text, (kind, sheet_idx, at, count))| {
            let old = match Spreadsheet::parse(&text) {
                Ok(old) => old,
                Err(err) => {
                    prop_assert!(false, "fixture parse failed at {}: {err}\n{text}", err.line);
                    return;
                }
            };
            let range = CellRange::parse_a1("A1:Z35").unwrap();
            let old_results = page_results(&old, range);
            let names = old.sheet_names();
            let target_name = names[sheet_idx % names.len()].clone();
            let op = match kind {
                0 => rain_core::EditOp::InsertRows {
                    sheet: target_name.clone(),
                    row: at,
                    count,
                    restore: None,
                },
                1 => rain_core::EditOp::DeleteRows {
                    sheet: target_name.clone(),
                    row: at,
                    count,
                    restore: None,
                },
                2 => rain_core::EditOp::InsertColumns {
                    sheet: target_name.clone(),
                    column: at,
                    count,
                    restore: None,
                },
                3 => rain_core::EditOp::DeleteColumns {
                    sheet: target_name.clone(),
                    column: at,
                    count,
                    restore: None,
                },
                _ => rain_core::EditOp::RenameSheet {
                    sheet: target_name.clone(),
                    name: "Renamed".to_owned(),
                    restore: None,
                },
            };
            let mut after = old.clone();
            let applied = match after.apply_edit(&[op]) {
                Ok(applied) => applied,
                Err(err) => {
                    let message = err.to_string();
                    prop_assert!(
                        message.contains("past the last")
                            || message.contains("change its result")
                            || message.contains("would change")
                            || message.contains("reference check"),
                        "unexpected refusal: {message}"
                    );
                    prop_assert_eq!(after.to_text(), old.to_text());
                    cx.collect("refused");
                    return;
                }
            };
            // Reversing must restore the exact text as well.
            let reverse = applied.reverse_batch(rain_core::SpreadsheetRevision::new(2));
            let mut restored = after.clone();
            prop_assert!(restored.apply_edit(&reverse.ops).is_ok());
            prop_assert_eq!(restored.to_text(), old.to_text());

            let new_results = page_results(&after, range);
            let new_names = after.sheet_names();
            // Old cells whose results changed or that were deleted, keyed by old Sheet.
            let mut changed_old: std::collections::BTreeMap<String, Vec<CellRef>> =
                std::collections::BTreeMap::new();
            for ((sheet, cell), result) in &old_results {
                let changed = match map_cell_for_spec(kind, &target_name, at, count, sheet, *cell) {
                    None => true,
                    Some((new_sheet, new_cell)) => {
                        new_results.get(&(new_sheet, new_cell)) != Some(result)
                    }
                };
                if changed {
                    changed_old.entry(sheet.clone()).or_default().push(*cell);
                }
            }
            for sheet in &old.sheets {
                for (cell, contents) in &sheet.cells {
                    let CellValue::Formula(old_text) = contents else {
                        continue;
                    };
                    if sheet.kept_values.contains_key(cell) {
                        continue;
                    }
                    let Some((new_sheet_name, new_cell)) =
                        map_cell_for_spec(kind, &target_name, at, count, &sheet.name, *cell)
                    else {
                        continue;
                    };
                    let Some(new_sheet) = after.sheet(&new_sheet_name) else {
                        continue;
                    };
                    let Some(CellValue::Formula(new_text)) = new_sheet.cells.get(&new_cell) else {
                        continue;
                    };
                    let old_result = old_results.get(&(sheet.name.clone(), *cell));
                    let new_result = new_results.get(&(new_sheet_name.clone(), new_cell));
                    if old_result == new_result {
                        continue;
                    }
                    if special_formula(old_text) || special_formula(new_text) {
                        continue;
                    }
                    let old_refs =
                        parsed_refs(old_text, &sheet.name, *cell, &names);
                    let new_refs =
                        parsed_refs(new_text, &new_sheet_name, new_cell, &new_names);
                    let old_shapes: Vec<_> = old_refs.iter().map(ParsedRef::shape).collect();
                    let new_shapes: Vec<_> = new_refs.iter().map(ParsedRef::shape).collect();
                    let mut explained = old_shapes != new_shapes;
                    if !explained {
                        for reference in &old_refs {
                            match reference {
                                ParsedRef::Single { sheet: ref_sheet, cell: ref_cell } => {
                                    if changed_old
                                        .get(ref_sheet)
                                        .is_some_and(|cells| cells.contains(ref_cell))
                                    {
                                        explained = true;
                                        break;
                                    }
                                }
                                ParsedRef::Range { sheet: ref_sheet, start, end } => {
                                    if changed_old.get(ref_sheet).is_some_and(|cells| {
                                        cells.iter().any(|cell| {
                                            cell.row >= start.row
                                                && cell.row <= end.row
                                                && cell.column >= start.column
                                                && cell.column <= end.column
                                        })
                                    }) {
                                        explained = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    prop_assert!(
                        explained,
                        "silent result change at {}!{}: {old_text:?} -> {new_text:?}, {old_result:?} -> {new_result:?}",
                        new_sheet_name,
                        new_cell.to_a1()
                    );
                }
            }
            cx.collect("checked");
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

fn small_format_target_gen() -> Gen<FormatRange> {
    pbt_gen::tuple((
        pbt_gen::tuple((
            pbt_gen::u32_range(1..=20),
            pbt_gen::u32_range(1..=8),
            pbt_gen::u32_range(1..=20),
            pbt_gen::u32_range(1..=8),
        )),
        pbt_gen::tuple((
            pbt_gen::u32_range(0..=3),
            pbt_gen::u32_range(1..=8),
            pbt_gen::u32_range(1..=8),
        )),
        pbt_gen::tuple((pbt_gen::u32_range(1..=20), pbt_gen::u32_range(1..=20))),
    ))
    .map(|((r1, c1, r2, c2), (kind, c3, c4), (r3, r4))| match kind {
        0 => {
            let start = CellRef::new(r1.min(r2), c1.min(c2));
            let end = CellRef::new(r1.max(r2), c1.max(c2));
            FormatRange::Cells(CellRange::new(start, end).expect("valid range"))
        }
        1 => FormatRange::Columns {
            from: c1.min(c3),
            to: c4.max(c1),
        },
        2 => FormatRange::Rows {
            from: r1.min(r3),
            to: r4.max(r1),
        },
        _ => rain_core::whole_sheet_target(),
    })
}

fn apply_format_to_model(
    model: &mut [rain_core::ResolvedCellFormat],
    rows: usize,
    cols: usize,
    target: &FormatRange,
    format: &CellFormat,
) {
    for row in 1..=rows as u32 {
        for col in 1..=cols as u32 {
            let cell = CellRef::new(row, col);
            let hit = match target {
                FormatRange::Cells(range) => range.contains(cell),
                FormatRange::Columns { from, to } => col >= *from && col <= *to,
                FormatRange::Rows { from, to } => row >= *from && row <= *to,
            };
            if !hit {
                continue;
            }
            let entry = &mut model[(row as usize - 1) * cols + (col as usize - 1)];
            if let Some(value) = format.bold {
                entry.bold = value;
            }
            if let Some(value) = format.italic {
                entry.italic = value;
            }
            if let Some(value) = format.underline {
                entry.underline = value;
            }
            if let Some(value) = format.strike {
                entry.strike = value;
            }
            if let Some(value) = format.align {
                entry.align = value;
            }
            if let Some(choice) = format.text {
                entry.text = match choice {
                    ColorChoice::Auto => None,
                    ColorChoice::Named(color) => Some(color),
                };
            }
            if let Some(choice) = format.fill {
                entry.fill = match choice {
                    ColorChoice::Auto => None,
                    ColorChoice::Named(color) => Some(color),
                };
            }
            if let Some(number_format) = &format.number_format {
                entry.number_format = if number_format.is_empty() {
                    None
                } else {
                    Some(number_format.clone())
                };
            }
        }
    }
}

#[tear_pbt::test(runs = 80)]
fn random_format_sequences_match_a_per_cell_model_and_stay_tidy() {
    property(
        pbt_gen::vec(
            pbt_gen::tuple((small_format_target_gen(), cell_format_gen())),
            20..=60,
        ),
        |cx, ops| {
            let rows = 20usize;
            let cols = 8usize;
            let mut spreadsheet = Spreadsheet::new(vec![Sheet::new("S")]);
            let mut model = vec![rain_core::ResolvedCellFormat::default(); rows * cols];
            for (target, format) in &ops {
                let before_lines = spreadsheet.sheets[0].formats.len();
                let applied = spreadsheet
                    .apply_edit(&[rain_core::EditOp::Format {
                        sheet: "S".to_owned(),
                        range: target.clone(),
                        format: format.clone(),
                        restore: None,
                    }])
                    .expect("format applies");
                apply_format_to_model(&mut model, rows, cols, target, format);
                let sheet = &spreadsheet.sheets[0];
                let simplified = rain_core::simplify_format_rules(&sheet.formats);
                prop_assert_eq!(&simplified, &sheet.formats);
                prop_assert!(
                    sheet.formats.len() <= before_lines + 2,
                    "canonical rules jumped from {before_lines} to {}",
                    sheet.formats.len()
                );
                for row in 1..=rows as u32 {
                    for col in 1..=cols as u32 {
                        let cell = CellRef::new(row, col);
                        let expected =
                            model[(row as usize - 1) * cols + (col as usize - 1)].clone();
                        let actual = sheet.cell_format(cell);
                        prop_assert_eq!(
                            &actual,
                            &expected,
                            "cell {cell} after {:?} {:?}",
                            target,
                            format
                        );
                    }
                }
                let text = spreadsheet.to_text();
                let reparsed = Spreadsheet::parse(&text).expect("canonical text parses");
                prop_assert_eq!(&reparsed.to_text(), &text);
                let mut undo_target = spreadsheet.clone();
                undo_target
                    .apply_edit(&applied.reverse_ops)
                    .expect("format reverses");
                cx.collect("steps");
            }
        },
    )
    .total_generation_timeout_ms(None)
    .slow_case_ms(None);
}
