use std::collections::BTreeMap;
use std::io::Read as _;

use rain_core::spreadsheet::export::{ExportResults, export_xlsx};
use rain_core::spreadsheet::import::plan_import_bytes;
use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ColorChoice, FormatRange, FrozenPanes,
    MAX_COLUMNS, MAX_ROWS, NamedColor, ResolvedCellFormat, Sheet, Spreadsheet, SpreadsheetDate,
    apply_format_rule, simplify_format_rules, whole_sheet_target,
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

#[derive(Debug)]
struct StrictNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<StrictNode>,
}

impl StrictNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn child(&self, name: &str) -> Option<&StrictNode> {
        self.children.iter().find(|node| node.name == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a StrictNode> + 'a {
        self.children.iter().filter(move |node| node.name == name)
    }
}

fn strict_node(element: &quick_xml::events::BytesStart<'_>) -> StrictNode {
    let mut attrs = Vec::new();
    for attribute in element.attributes().flatten() {
        let key = attribute.key.local_name().as_ref().to_string();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .unwrap()
            .into_owned();
        attrs.push((key, value));
    }
    StrictNode {
        name: element.local_name().as_ref().to_string(),
        attrs,
        children: Vec::new(),
    }
}

fn parse_strict_xml(bytes: &[u8]) -> StrictNode {
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut buffer = Vec::new();
    let mut stack: Vec<StrictNode> = Vec::new();
    let mut root = None;
    loop {
        match reader.read_event_into(&mut buffer).unwrap() {
            quick_xml::events::Event::Start(element) => {
                stack.push(strict_node(&element));
            }
            quick_xml::events::Event::Empty(element) => {
                let node = strict_node(&element);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    root = Some(node);
                }
            }
            quick_xml::events::Event::End(_) => {
                let node = stack.pop().expect("balanced XML");
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    root = Some(node);
                }
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    root.expect("XML root")
}

fn strict_color(rgb: &str, palette: &[(&str, NamedColor)]) -> Option<NamedColor> {
    let rgb = rgb.strip_prefix("FF").unwrap_or(rgb);
    palette
        .iter()
        .find(|(hex, _)| hex.eq_ignore_ascii_case(rgb))
        .map(|(_, color)| *color)
}

const TEXT_PALETTE: [(&str, NamedColor); 6] = [
    ("B03A48", NamedColor::Rose),
    ("8A6100", NamedColor::Amber),
    ("256B3F", NamedColor::Green),
    ("2B5DA8", NamedColor::Blue),
    ("7044AA", NamedColor::Violet),
    ("52555C", NamedColor::Grey),
];

const FILL_PALETTE: [(&str, NamedColor); 6] = [
    ("FAE3E7", NamedColor::Rose),
    ("FCF0D0", NamedColor::Amber),
    ("DEF3E4", NamedColor::Green),
    ("DDE8FA", NamedColor::Blue),
    ("E9E2FA", NamedColor::Violet),
    ("E6E6E8", NamedColor::Grey),
];

fn strict_styles(bytes: &[u8]) -> Vec<ResolvedCellFormat> {
    let root = parse_strict_xml(bytes);
    let mut number_formats = BTreeMap::new();
    if let Some(num_fmts) = root.child("numFmts") {
        for num_fmt in num_fmts.children_named("numFmt") {
            let id = num_fmt.attr("numFmtId").unwrap().parse::<u32>().unwrap();
            number_formats.insert(id, num_fmt.attr("formatCode").unwrap().to_owned());
        }
    }
    let fonts: Vec<_> = root
        .child("fonts")
        .unwrap()
        .children_named("font")
        .map(|font| {
            let text = font
                .child("color")
                .and_then(|color| color.attr("rgb"))
                .and_then(|rgb| strict_color(rgb, &TEXT_PALETTE));
            (
                font.child("b").is_some(),
                font.child("i").is_some(),
                font.child("u").is_some(),
                font.child("strike").is_some(),
                text,
            )
        })
        .collect();
    let fills: Vec<_> = root
        .child("fills")
        .unwrap()
        .children_named("fill")
        .map(|fill| {
            let pattern = fill.child("patternFill")?;
            if pattern.attr("patternType") != Some("solid") {
                return None;
            }
            let rgb = pattern.child("fgColor")?.attr("rgb")?;
            strict_color(rgb, &FILL_PALETTE)
        })
        .collect();
    root.child("cellXfs")
        .unwrap()
        .children_named("xf")
        .map(|xf| {
            let num_fmt_id = xf
                .attr("numFmtId")
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0);
            let font_id = xf
                .attr("fontId")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let fill_id = xf
                .attr("fillId")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let align = match xf
                .child("alignment")
                .and_then(|alignment| alignment.attr("horizontal"))
            {
                Some("left") => Alignment::Left,
                Some("center") => Alignment::Center,
                Some("right") => Alignment::Right,
                _ => Alignment::Auto,
            };
            let (bold, italic, underline, strike, text) = fonts[font_id];
            ResolvedCellFormat {
                bold,
                italic,
                underline,
                strike,
                align,
                text,
                fill: fills[fill_id],
                number_format: if num_fmt_id == 0 {
                    None
                } else {
                    number_formats.get(&num_fmt_id).cloned()
                },
            }
        })
        .collect()
}

#[derive(Default)]
struct StrictSheet {
    cells: BTreeMap<CellRef, u32>,
    row_styles: BTreeMap<u32, u32>,
    col_styles: Vec<(u32, u32, u32)>,
}

impl StrictSheet {
    fn parse(bytes: &[u8]) -> Self {
        let root = parse_strict_xml(bytes);
        let mut sheet = Self::default();
        if let Some(cols) = root.child("cols") {
            for col in cols.children_named("col") {
                let min = col.attr("min").unwrap().parse::<u32>().unwrap();
                let max = col.attr("max").unwrap().parse::<u32>().unwrap();
                let style = col
                    .attr("style")
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(0);
                sheet.col_styles.push((min, max, style));
            }
        }
        if let Some(data) = root.child("sheetData") {
            for row in data.children_named("row") {
                let row_number = row.attr("r").unwrap().parse::<u32>().unwrap();
                if let Some(style) = row.attr("s").and_then(|value| value.parse::<u32>().ok()) {
                    sheet.row_styles.insert(row_number, style);
                }
                for cell in row.children_named("c") {
                    let reference = CellRef::parse_a1(cell.attr("r").unwrap()).unwrap();
                    let style = cell
                        .attr("s")
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or(0);
                    sheet.cells.insert(reference, style);
                }
            }
        }
        sheet
    }

    // A present <c> without s has style 0 and does not inherit row/column
    // formatting; only absent cells take row and then column styles.
    fn style_at(&self, cell: CellRef) -> u32 {
        if let Some(&style) = self.cells.get(&cell) {
            return style;
        }
        if let Some(&style) = self.row_styles.get(&cell.row) {
            return style;
        }
        self.col_styles
            .iter()
            .find(|(min, max, _)| cell.column >= *min && cell.column <= *max)
            .map_or(0, |(_, _, style)| *style)
    }
}

fn zip_part(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut file = archive.by_name(name).unwrap();
    let mut out = Vec::new();
    file.read_to_end(&mut out).unwrap();
    out
}

fn check_strict_formats(spreadsheet: &Spreadsheet, exported: &[u8], results: &ExportResults) {
    let styles = strict_styles(&zip_part(exported, "xl/styles.xml"));
    for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
        let sheet_xml = zip_part(exported, &format!("xl/worksheets/sheet{}.xml", index + 1));
        let strict = StrictSheet::parse(&sheet_xml);
        let resolved = |cell: CellRef| {
            let style = strict.style_at(cell);
            styles
                .get(style as usize)
                .unwrap_or_else(|| panic!("unknown style {style} at {}", cell.to_a1()))
                .clone()
        };
        let mut spill_anchors: BTreeMap<CellRef, CellRef> = BTreeMap::new();
        let sheet_results = results
            .sheets
            .iter()
            .find(|result| result.name == sheet.name);
        if let Some(sheet_results) = sheet_results {
            for (&anchor, extent) in &sheet_results.spill_extents {
                for row in extent.start.row..=extent.end.row {
                    for column in extent.start.column..=extent.end.column {
                        let cell = CellRef::new(row, column);
                        if cell != anchor {
                            spill_anchors.insert(cell, anchor);
                        }
                    }
                }
            }
        }
        let expected = |cell: CellRef| {
            let mut format = sheet.cell_format(cell);
            if format.number_format.is_none()
                && let Some(anchor) = spill_anchors.get(&cell)
            {
                format.number_format = sheet.cell_format(*anchor).number_format;
            }
            format
        };
        for &cell in strict.cells.keys() {
            assert_eq!(
                resolved(cell),
                expected(cell),
                "{}!{} present cell style",
                sheet.name,
                cell.to_a1()
            );
        }
        let mut filled: Vec<CellRef> = sheet.cells.keys().copied().collect();
        filled.extend(sheet.kept_values.keys().copied());
        if let Some(sheet_results) = sheet_results {
            filled.extend(sheet_results.cells.keys().copied());
        }
        filled.sort_unstable();
        filled.dedup();
        for cell in filled {
            assert!(
                strict.cells.contains_key(&cell),
                "{}!{} filled cell missing from worksheet XML",
                sheet.name,
                cell.to_a1()
            );
            assert_eq!(
                resolved(cell),
                expected(cell),
                "{}!{} filled cell style",
                sheet.name,
                cell.to_a1()
            );
        }
        for row in 1..=10 {
            for column in 1..=10 {
                let cell = CellRef::new(row, column);
                assert_eq!(
                    resolved(cell),
                    expected(cell),
                    "{}!{} effective style",
                    sheet.name,
                    cell.to_a1()
                );
            }
        }
    }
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
        check_strict_formats(&spreadsheet, &exported.bytes, &results);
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
            let mut expected_formats = expected.formats.clone();
            if let Some(sheet_results) = results
                .sheets
                .iter()
                .find(|result| result.name == expected.name)
            {
                // Export intentionally writes the spill anchor's number format onto spilled cells
                // that have no explicit number format of their own (see check_strict_formats).
                for (&anchor, extent) in &sheet_results.spill_extents {
                    let Some(number_format) = expected.cell_format(anchor).number_format else {
                        continue;
                    };
                    for row in extent.start.row..=extent.end.row {
                        for column in extent.start.column..=extent.end.column {
                            let cell = CellRef::new(row, column);
                            if cell != anchor && expected.cell_format(cell).number_format.is_none()
                            {
                                expected_formats = apply_format_rule(
                                    &expected_formats,
                                    &FormatRange::Cells(CellRange::single(cell)),
                                    &CellFormat {
                                        number_format: Some(number_format.clone()),
                                        ..CellFormat::default()
                                    },
                                );
                            }
                        }
                    }
                }
            }
            prop_assert_eq!(
                &simplify_format_rules(&actual.formats),
                &simplify_format_rules(&expected_formats),
                "formats for {}",
                expected.name
            );
        }
    })
    .check();
}
