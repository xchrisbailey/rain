use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::io::{Cursor, Write as _};

use ironcalc_base::expressions::token::get_error_by_english_name;

use super::super::engine::spreadsheet_date_serial;
use super::super::import::date_from_serial;
use super::super::import::formula::has_external_reference;
use super::super::import::xlsx::{DateSystem, is_date_number_format};
use super::super::{
    Alignment, CellFormat, CellRange, CellRef, CellValue, ChartKind, ColorChoice, CondFormatOp,
    CondFormatTone, FormatRange, FormatRule, FrozenPanes, MAX_COLUMNS, MAX_ROWS, NamedColor,
    ResolvedCellFormat, Sheet, SheetChart, Spreadsheet, SpreadsheetDate, column_letters,
    format_number, resolve_format,
};
use super::formula::{PreparedFormula, prepare_formula};
use super::{
    ExportCellResult, ExportError, ExportFormat, ExportNoticeKind, ExportReport, ExportResults,
    ExportedSpreadsheet, SheetExportResults,
};

const XML_DECL: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const MAX_CELL_TEXT: usize = 32_767;
const MAX_FORMULA: usize = 8_192;
const MAX_NUMBER_FORMAT: usize = 255;
const MAX_EXCEL_WIDTH: f64 = 255.0;
const MAX_ROW_STYLE_ROWS: u64 = 100_000;
const MAX_CELL_STYLE_CELLS: u64 = 250_000;
const MAX_TOTAL_CELL_STYLE_CELLS: u64 = 500_000;
const THEME_XML: &str = include_str!("theme.xml");
const METADATA_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><metadata xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:xda="http://schemas.microsoft.com/office/spreadsheetml/2017/dynamicarray"><metadataTypes count="1"><metadataType name="XLDAPR" minSupportedVersion="120000" copy="1" pasteAll="1" pasteValues="1" merge="1" splitFirst="1" rowColShift="1" clearFormats="1" clearComments="1" assign="1" coerce="1" cellMeta="1"/></metadataTypes><futureMetadata name="XLDAPR" count="1"><bk><extLst><ext uri="{bdbb8cdc-fa1e-496e-a857-3c3f30c029c3}"><xda:dynamicArrayProperties fDynamic="1" fCollapsed="0"/></ext></extLst></bk></futureMetadata><cellMetadata count="1"><bk><rc t="1" v="0"/></bk></cellMetadata></metadata>"#;

pub(crate) fn write(
    spreadsheet: &Spreadsheet,
    results: &ExportResults,
) -> Result<ExportedSpreadsheet, ExportError> {
    let mut report = ExportReport::new(ExportFormat::Xlsx);
    report.note("Excel date system: 1900");
    if let Some(problem) = &results.calculation_problem {
        report.notice(
            ExportNoticeKind::CalculationFailed,
            "workbook",
            problem.clone(),
        );
        report.require_recalculation(format!("calculation failed ({problem})"));
    }
    let names = plan_sheet_names(spreadsheet, &mut report);
    let mut styles = StyleBook::default();
    let mut shared = SharedStrings::default();
    let mut has_dynamic_arrays = false;
    let mut sheets_xml = Vec::with_capacity(spreadsheet.sheets.len());
    let mut chart_parts: Vec<(String, Vec<u8>)> = Vec::new();
    let mut drawing_sheets: Vec<usize> = Vec::new();
    let mut chart_count = 0usize;
    for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
        let sheet_results = results.sheet(index, &sheet.name);
        let xml = build_sheet(
            sheet,
            sheet_results,
            &names,
            &names.exported[index],
            &mut styles,
            &mut shared,
            &mut report,
            &mut has_dynamic_arrays,
        )?;
        sheets_xml.push(xml);
        if !sheet.charts.is_empty() {
            let sheet_number = index + 1;
            let mut chart_numbers = Vec::with_capacity(sheet.charts.len());
            for chart in &sheet.charts {
                chart_count += 1;
                chart_numbers.push(chart_count);
                chart_parts.push((
                    format!("xl/charts/chart{chart_count}.xml"),
                    chart_xml(chart, &names.exported[index]).into_bytes(),
                ));
            }
            chart_parts.push((
                format!("xl/drawings/drawing{sheet_number}.xml"),
                drawing_xml(chart_numbers.len()).into_bytes(),
            ));
            chart_parts.push((
                format!("xl/drawings/_rels/drawing{sheet_number}.xml.rels"),
                drawing_rels_xml(&chart_numbers).into_bytes(),
            ));
            chart_parts.push((
                format!("xl/worksheets/_rels/sheet{sheet_number}.xml.rels"),
                sheet_rels_xml(sheet_number).into_bytes(),
            ));
            drawing_sheets.push(sheet_number);
        }
    }

    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
    parts.push((
        "[Content_Types].xml".to_owned(),
        content_types_xml(
            spreadsheet.sheets.len(),
            has_dynamic_arrays,
            &drawing_sheets,
            chart_count,
        )
        .into_bytes(),
    ));
    parts.push((
        "_rels/.rels".to_owned(),
        format!(
            "{XML_DECL}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"
        )
        .into_bytes(),
    ));
    parts.push((
        "xl/workbook.xml".to_owned(),
        workbook_xml(&names, &report).into_bytes(),
    ));
    parts.push((
        "xl/_rels/workbook.xml.rels".to_owned(),
        workbook_rels_xml(spreadsheet.sheets.len(), has_dynamic_arrays).into_bytes(),
    ));
    parts.push(("xl/styles.xml".to_owned(), styles.to_xml().into_bytes()));
    parts.push((
        "xl/sharedStrings.xml".to_owned(),
        shared.to_xml().into_bytes(),
    ));
    parts.push((
        "xl/theme/theme1.xml".to_owned(),
        THEME_XML.as_bytes().to_vec(),
    ));
    if has_dynamic_arrays {
        parts.push((
            "xl/metadata.xml".to_owned(),
            METADATA_XML.as_bytes().to_vec(),
        ));
    }
    parts.extend(chart_parts);
    for (index, xml) in sheets_xml.into_iter().enumerate() {
        parts.push((
            format!("xl/worksheets/sheet{}.xml", index + 1),
            xml.into_bytes(),
        ));
    }

    let bytes = zip_parts(&parts)?;
    Ok(ExportedSpreadsheet {
        bytes,
        report,
        rev: None,
    })
}

fn zip_parts(parts: &[(String, Vec<u8>)]) -> Result<Vec<u8>, ExportError> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in parts {
        writer.start_file(name, options).map_err(|error| {
            ExportError::new(format!("cannot write xlsx entry {name}: {error}"))
        })?;
        writer.write_all(data).map_err(|error| {
            ExportError::new(format!("cannot write xlsx entry {name}: {error}"))
        })?;
    }
    let cursor = writer
        .finish()
        .map_err(|error| ExportError::new(format!("cannot finish xlsx archive: {error}")))?;
    Ok(cursor.into_inner())
}

fn content_types_xml(
    sheet_count: usize,
    dynamic: bool,
    drawing_sheets: &[usize],
    chart_count: usize,
) -> String {
    let mut out = String::from(XML_DECL);
    out.push_str("<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">");
    out.push_str("<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>");
    out.push_str("<Default Extension=\"xml\" ContentType=\"application/xml\"/>");
    out.push_str("<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>");
    for index in 1..=sheet_count {
        out.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{index}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
    }
    out.push_str("<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>");
    out.push_str("<Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>");
    out.push_str("<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>");
    if dynamic {
        out.push_str("<Override PartName=\"/xl/metadata.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheetMetadata+xml\"/>");
    }
    for sheet_number in drawing_sheets {
        out.push_str(&format!(
            "<Override PartName=\"/xl/drawings/drawing{sheet_number}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.drawing+xml\"/>"
        ));
    }
    for chart_number in 1..=chart_count {
        out.push_str(&format!(
            "<Override PartName=\"/xl/charts/chart{chart_number}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.drawingml.chart+xml\"/>"
        ));
    }
    out.push_str("</Types>");
    out
}

fn workbook_xml(names: &SheetNames, report: &ExportReport) -> String {
    let mut out = String::from(XML_DECL);
    out.push_str("<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    out.push_str("<bookViews><workbookView activeTab=\"0\"/></bookViews>");
    out.push_str("<sheets>");
    for (index, name) in names.exported.iter().enumerate() {
        out.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
            escape_attr(name),
            index + 1,
            index + 1
        ));
    }
    out.push_str("</sheets>");
    if report.recalculate_on_load {
        out.push_str("<calcPr fullCalcOnLoad=\"1\"/>");
    }
    out.push_str("</workbook>");
    out
}

fn workbook_rels_xml(sheet_count: usize, dynamic: bool) -> String {
    let mut out = String::from(XML_DECL);
    out.push_str(
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    for index in 1..=sheet_count {
        out.push_str(&format!(
            "<Relationship Id=\"rId{index}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{index}.xml\"/>"
        ));
    }
    let mut next = sheet_count + 1;
    out.push_str(&format!(
        "<Relationship Id=\"rId{next}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>"
    ));
    next += 1;
    out.push_str(&format!(
        "<Relationship Id=\"rId{next}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings\" Target=\"sharedStrings.xml\"/>"
    ));
    next += 1;
    out.push_str(&format!(
        "<Relationship Id=\"rId{next}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"theme/theme1.xml\"/>"
    ));
    if dynamic {
        next += 1;
        out.push_str(&format!(
            "<Relationship Id=\"rId{next}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/sheetMetadata\" Target=\"metadata.xml\"/>"
        ));
    }
    out.push_str("</Relationships>");
    out
}

struct SheetNames {
    exported: Vec<String>,
    renames: Vec<(String, String)>,
}

fn plan_sheet_names(spreadsheet: &Spreadsheet, report: &mut ExportReport) -> SheetNames {
    let mut used: Vec<String> = Vec::new();
    let mut exported = Vec::new();
    let mut renames = Vec::new();
    for sheet in &spreadsheet.sheets {
        let name = excel_sheet_name(&sheet.name, &used);
        if name != sheet.name {
            report.notice(
                ExportNoticeKind::SheetRenamed,
                sheet.name.clone(),
                format!("Sheet name is not valid in Excel; exported as '{name}'"),
            );
            renames.push((sheet.name.clone(), name.clone()));
        }
        used.push(name.clone());
        exported.push(name);
    }
    SheetNames { exported, renames }
}

fn excel_sheet_name(original: &str, used: &[String]) -> String {
    let mut base: String = original
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, ':' | '\\' | '/' | '?' | '*' | '[' | ']') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    base = base.trim_matches('\'').to_owned();
    base = base.chars().take(31).collect();
    if base.trim().is_empty() {
        base = "Sheet".to_owned();
    }
    let unique = |candidate: &str| !used.iter().any(|name| name.eq_ignore_ascii_case(candidate));
    if unique(&base) {
        return base;
    }
    for suffix_index in 2u32..=100_000 {
        let suffix = format!(" ({suffix_index})");
        let max_base = 31usize.saturating_sub(suffix.chars().count());
        let mut prefix: String = base.chars().take(max_base).collect();
        prefix.push_str(&suffix);
        if unique(&prefix) {
            return prefix;
        }
    }
    "Sheet".to_owned()
}

#[derive(Default)]
struct SharedStrings {
    strings: Vec<String>,
    index: HashMap<String, usize>,
    count: usize,
}

impl SharedStrings {
    fn intern(&mut self, text: &str) -> usize {
        self.count += 1;
        if let Some(&index) = self.index.get(text) {
            return index;
        }
        let index = self.strings.len();
        self.strings.push(text.to_owned());
        self.index.insert(text.to_owned(), index);
        index
    }

    fn to_xml(&self) -> String {
        let mut out = String::from(XML_DECL);
        out.push_str(&format!(
            "<sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"{}\" uniqueCount=\"{}\">",
            self.count,
            self.strings.len()
        ));
        for text in &self.strings {
            out.push_str("<si><t xml:space=\"preserve\">");
            out.push_str(&escape_text(text));
            out.push_str("</t></si>");
        }
        out.push_str("</sst>");
        out
    }
}

fn named_color_byte(color: NamedColor) -> u8 {
    match color {
        NamedColor::Rose => 0,
        NamedColor::Amber => 1,
        NamedColor::Green => 2,
        NamedColor::Blue => 3,
        NamedColor::Violet => 4,
        NamedColor::Grey => 5,
    }
}

fn named_color_rgb(color: NamedColor, text: bool) -> (u8, u8, u8) {
    match (color, text) {
        (NamedColor::Rose, false) => (0xFA, 0xE3, 0xE7),
        (NamedColor::Rose, true) => (0xB0, 0x3A, 0x48),
        (NamedColor::Amber, false) => (0xFC, 0xF0, 0xD0),
        (NamedColor::Amber, true) => (0x8A, 0x61, 0x00),
        (NamedColor::Green, false) => (0xDE, 0xF3, 0xE4),
        (NamedColor::Green, true) => (0x25, 0x6B, 0x3F),
        (NamedColor::Blue, false) => (0xDD, 0xE8, 0xFA),
        (NamedColor::Blue, true) => (0x2B, 0x5D, 0xA8),
        (NamedColor::Violet, false) => (0xE9, 0xE2, 0xFA),
        (NamedColor::Violet, true) => (0x70, 0x44, 0xAA),
        (NamedColor::Grey, false) => (0xE6, 0xE6, 0xE8),
        (NamedColor::Grey, true) => (0x52, 0x55, 0x5C),
    }
}

fn rgb_hex(rgb: (u8, u8, u8)) -> String {
    format!("FF{:02X}{:02X}{:02X}", rgb.0, rgb.1, rgb.2)
}

fn condfmt_tone_rgb(tone: CondFormatTone, text: bool) -> (u8, u8, u8) {
    match (tone, text) {
        (CondFormatTone::Green, false) => (0xDE, 0xF3, 0xE4),
        (CondFormatTone::Green, true) => (0x25, 0x6B, 0x3F),
        (CondFormatTone::Amber, false) => (0xFC, 0xF0, 0xD0),
        (CondFormatTone::Amber, true) => (0x8A, 0x61, 0x00),
        (CondFormatTone::Red, false) => (0xFA, 0xE3, 0xE7),
        (CondFormatTone::Red, true) => (0xB0, 0x3A, 0x48),
        (CondFormatTone::Blue, false) => (0xDD, 0xE8, 0xFA),
        (CondFormatTone::Blue, true) => (0x2B, 0x5D, 0xA8),
        (CondFormatTone::Violet, false) => (0xE9, 0xE2, 0xFA),
        (CondFormatTone::Violet, true) => (0x70, 0x44, 0xAA),
        (CondFormatTone::Accent, false) => (0xFF, 0xE8, 0xD2),
        (CondFormatTone::Accent, true) => (0x9A, 0x4B, 0x12),
    }
}

fn align_byte(align: Alignment) -> u8 {
    match align {
        Alignment::Auto => 0,
        Alignment::Left => 1,
        Alignment::Center => 2,
        Alignment::Right => 3,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StyleSpec {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    text: Option<NamedColor>,
    fill: Option<NamedColor>,
    align: Alignment,
    number_format: Option<String>,
}

impl Default for StyleSpec {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            text: None,
            fill: None,
            align: Alignment::Auto,
            number_format: None,
        }
    }
}

impl StyleSpec {
    fn from_rule(format: &CellFormat) -> Self {
        let number_format = format.number_format.as_ref().and_then(|code| {
            if code.is_empty() || code.eq_ignore_ascii_case("general") {
                None
            } else {
                Some(code.clone())
            }
        });
        Self {
            bold: format.bold.unwrap_or(false),
            italic: format.italic.unwrap_or(false),
            underline: format.underline.unwrap_or(false),
            strike: format.strike.unwrap_or(false),
            text: match format.text {
                Some(ColorChoice::Named(color)) => Some(color),
                _ => None,
            },
            fill: match format.fill {
                Some(ColorChoice::Named(color)) => Some(color),
                _ => None,
            },
            align: format.align.unwrap_or(Alignment::Auto),
            number_format,
        }
    }

    fn from_resolved(resolved: &ResolvedCellFormat) -> Self {
        let number_format = resolved.number_format.as_ref().and_then(|code| {
            if code.is_empty() || code.eq_ignore_ascii_case("general") {
                None
            } else {
                Some(code.clone())
            }
        });
        Self {
            bold: resolved.bold,
            italic: resolved.italic,
            underline: resolved.underline,
            strike: resolved.strike,
            text: resolved.text,
            fill: resolved.fill,
            align: resolved.align,
            number_format,
        }
    }

    fn is_visible(&self) -> bool {
        self.bold
            || self.italic
            || self.underline
            || self.strike
            || self.text.is_some()
            || self.fill.is_some()
            || self.align != Alignment::Auto
            || self.number_format.is_some()
    }

    fn key(&self) -> StyleKey {
        StyleKey {
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            strike: self.strike,
            text: self.text.map(named_color_byte),
            fill: self.fill.map(named_color_byte),
            align: align_byte(self.align),
            number_format: self.number_format.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StyleKey {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    text: Option<u8>,
    fill: Option<u8>,
    align: u8,
    number_format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FontKey {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    text: Option<u8>,
}

#[derive(Clone, Debug)]
struct FontEntry {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    text: Option<NamedColor>,
}

#[derive(Clone, Debug)]
struct XfEntry {
    font_id: u32,
    fill_id: u32,
    num_fmt_id: u32,
    align: Alignment,
    spec: StyleSpec,
}

struct StyleBook {
    fonts: Vec<FontEntry>,
    font_ids: HashMap<FontKey, u32>,
    custom_fills: Vec<NamedColor>,
    fill_ids: HashMap<u8, u32>,
    num_fmts: Vec<(u32, String)>,
    num_fmt_ids: HashMap<String, u32>,
    xfs: Vec<XfEntry>,
    xf_ids: HashMap<StyleKey, u32>,
    dxfs: Vec<CondFormatTone>,
}

impl Default for StyleBook {
    fn default() -> Self {
        let default_font = FontEntry {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            text: None,
        };
        let default_spec = StyleSpec::default();
        Self {
            fonts: vec![default_font],
            font_ids: HashMap::new(),
            custom_fills: Vec::new(),
            fill_ids: HashMap::new(),
            num_fmts: Vec::new(),
            num_fmt_ids: HashMap::new(),
            xfs: vec![XfEntry {
                font_id: 0,
                fill_id: 0,
                num_fmt_id: 0,
                align: Alignment::Auto,
                spec: default_spec,
            }],
            xf_ids: HashMap::new(),
            dxfs: Vec::new(),
        }
    }
}

impl StyleBook {
    fn intern(&mut self, spec: &StyleSpec) -> u32 {
        if !spec.is_visible() {
            return 0;
        }
        let key = spec.key();
        if let Some(&id) = self.xf_ids.get(&key) {
            return id;
        }
        let id = self.push_xf(spec);
        self.xf_ids.insert(key, id);
        id
    }

    fn intern_unique(&mut self, spec: &StyleSpec) -> u32 {
        if !spec.is_visible() {
            return 0;
        }
        self.push_xf(spec)
    }

    fn push_xf(&mut self, spec: &StyleSpec) -> u32 {
        let font_key = FontKey {
            bold: spec.bold,
            italic: spec.italic,
            underline: spec.underline,
            strike: spec.strike,
            text: spec.text.map(named_color_byte),
        };
        let font_id = if let Some(&id) = self.font_ids.get(&font_key) {
            id
        } else {
            let id = self.fonts.len() as u32;
            self.fonts.push(FontEntry {
                bold: spec.bold,
                italic: spec.italic,
                underline: spec.underline,
                strike: spec.strike,
                text: spec.text,
            });
            self.font_ids.insert(font_key, id);
            id
        };
        let fill_id = if let Some(color) = spec.fill {
            let byte = named_color_byte(color);
            if let Some(&id) = self.fill_ids.get(&byte) {
                id
            } else {
                let id = 2 + self.custom_fills.len() as u32;
                self.custom_fills.push(color);
                self.fill_ids.insert(byte, id);
                id
            }
        } else {
            0
        };
        let num_fmt_id = if let Some(code) = &spec.number_format {
            if let Some(&id) = self.num_fmt_ids.get(code) {
                id
            } else {
                let id = 164 + self.num_fmts.len() as u32;
                self.num_fmts.push((id, code.clone()));
                self.num_fmt_ids.insert(code.clone(), id);
                id
            }
        } else {
            0
        };
        let id = self.xfs.len() as u32;
        self.xfs.push(XfEntry {
            font_id,
            fill_id,
            num_fmt_id,
            align: spec.align,
            spec: spec.clone(),
        });
        id
    }

    fn xf_spec(&self, id: u32) -> Option<&StyleSpec> {
        self.xfs.get(id as usize).map(|entry| &entry.spec)
    }

    fn intern_dxf(&mut self, tone: CondFormatTone) -> u32 {
        if let Some(index) = self.dxfs.iter().position(|existing| *existing == tone) {
            return index as u32;
        }
        let index = self.dxfs.len() as u32;
        self.dxfs.push(tone);
        index
    }

    fn to_xml(&self) -> String {
        let mut out = String::from(XML_DECL);
        out.push_str(
            "<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">",
        );
        if !self.num_fmts.is_empty() {
            out.push_str(&format!("<numFmts count=\"{}\">", self.num_fmts.len()));
            for (id, code) in &self.num_fmts {
                out.push_str(&format!(
                    "<numFmt numFmtId=\"{id}\" formatCode=\"{}\"/>",
                    escape_attr(code)
                ));
            }
            out.push_str("</numFmts>");
        }
        out.push_str(&format!("<fonts count=\"{}\">", self.fonts.len()));
        for font in &self.fonts {
            out.push_str("<font>");
            if font.bold {
                out.push_str("<b/>");
            }
            if font.italic {
                out.push_str("<i/>");
            }
            if font.strike {
                out.push_str("<strike/>");
            }
            if font.underline {
                out.push_str("<u/>");
            }
            out.push_str("<sz val=\"11\"/>");
            if let Some(color) = font.text {
                out.push_str(&format!(
                    "<color rgb=\"{}\"/>",
                    rgb_hex(named_color_rgb(color, true))
                ));
            }
            out.push_str("<name val=\"Calibri\"/><family val=\"2\"/><scheme val=\"minor\"/>");
            out.push_str("</font>");
        }
        out.push_str("</fonts>");
        out.push_str(&format!(
            "<fills count=\"{}\">",
            self.custom_fills.len() + 2
        ));
        out.push_str("<fill><patternFill patternType=\"none\"/></fill>");
        out.push_str("<fill><patternFill patternType=\"gray125\"/></fill>");
        for color in &self.custom_fills {
            out.push_str(&format!(
                "<fill><patternFill patternType=\"solid\"><fgColor rgb=\"{}\"/><bgColor indexed=\"64\"/></patternFill></fill>",
                rgb_hex(named_color_rgb(*color, false))
            ));
        }
        out.push_str("</fills>");
        out.push_str("<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>");
        out.push_str("<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>");
        out.push_str(&format!("<cellXfs count=\"{}\">", self.xfs.len()));
        for (index, xf) in self.xfs.iter().enumerate() {
            if index == 0 {
                out.push_str(
                    "<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>",
                );
                continue;
            }
            out.push_str(&format!(
                "<xf numFmtId=\"{}\" fontId=\"{}\" fillId=\"{}\" borderId=\"0\" xfId=\"0\"",
                xf.num_fmt_id, xf.font_id, xf.fill_id
            ));
            if xf.num_fmt_id != 0 {
                out.push_str(" applyNumberFormat=\"1\"");
            }
            if xf.font_id != 0 {
                out.push_str(" applyFont=\"1\"");
            }
            if xf.fill_id != 0 {
                out.push_str(" applyFill=\"1\"");
            }
            if xf.align != Alignment::Auto {
                out.push_str(" applyAlignment=\"1\"");
            }
            if xf.align == Alignment::Auto {
                out.push_str("/>");
            } else {
                let horizontal = match xf.align {
                    Alignment::Left => "left",
                    Alignment::Center => "center",
                    Alignment::Right => "right",
                    Alignment::Auto => "left",
                };
                out.push_str(&format!("><alignment horizontal=\"{horizontal}\"/></xf>"));
            }
        }
        out.push_str("</cellXfs>");
        out.push_str("<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>");
        if self.dxfs.is_empty() {
            out.push_str("<dxfs count=\"0\"/>");
        } else {
            out.push_str(&format!("<dxfs count=\"{}\">", self.dxfs.len()));
            for tone in &self.dxfs {
                let fill = rgb_hex(condfmt_tone_rgb(*tone, false));
                let text = rgb_hex(condfmt_tone_rgb(*tone, true));
                out.push_str(&format!(
                    "<dxf><font><color rgb=\"{text}\"/></font><fill><patternFill patternType=\"solid\"><bgColor rgb=\"{fill}\"/></patternFill></fill></dxf>"
                ));
            }
            out.push_str("</dxfs>");
        }
        out.push_str("</styleSheet>");
        out
    }
}

fn intern_spec(
    styles: &mut StyleBook,
    report: &mut ExportReport,
    location: &str,
    mut spec: StyleSpec,
) -> u32 {
    if let Some(code) = &spec.number_format
        && code.chars().count() > MAX_NUMBER_FORMAT
    {
        report.notice(
            ExportNoticeKind::NumberFormatTooLong,
            location.to_owned(),
            format!(
                "number format has {} characters; Excel allows {MAX_NUMBER_FORMAT}; general format used",
                code.chars().count()
            ),
        );
        spec.number_format = None;
    }
    styles.intern(&spec)
}

fn intern_spec_unique(
    styles: &mut StyleBook,
    report: &mut ExportReport,
    location: &str,
    mut spec: StyleSpec,
) -> u32 {
    if let Some(code) = &spec.number_format
        && code.chars().count() > MAX_NUMBER_FORMAT
    {
        report.notice(
            ExportNoticeKind::NumberFormatTooLong,
            location.to_owned(),
            format!(
                "number format has {} characters; Excel allows {MAX_NUMBER_FORMAT}; general format used",
                code.chars().count()
            ),
        );
        spec.number_format = None;
    }
    styles.intern_unique(&spec)
}

struct SheetLayout {
    cell_styles: BTreeMap<CellRef, u32>,
    row_styles: BTreeMap<u32, u32>,
    col_styles: BTreeMap<u32, u32>,
}

fn positive_format(format: &CellFormat) -> bool {
    format.bold != Some(false)
        && format.italic != Some(false)
        && format.underline != Some(false)
        && format.strike != Some(false)
        && format.align != Some(Alignment::Auto)
        && !matches!(format.text, Some(ColorChoice::Auto))
        && !matches!(format.fill, Some(ColorChoice::Auto))
        && format
            .number_format
            .as_deref()
            .is_none_or(|code| !code.is_empty() && !code.eq_ignore_ascii_case("general"))
}

fn canonical_layout_possible(rules: &[FormatRule]) -> bool {
    let mut phase = 0u8;
    let mut last_col = 0u32;
    let mut last_row = 0u32;
    let mut row_total = 0u64;
    let mut cell_total = 0u64;
    let mut cell_rects: Vec<CellRange> = Vec::new();
    let mut has_rows = false;
    let mut has_columns = false;
    for rule in rules {
        if !positive_format(&rule.format) {
            return false;
        }
        match &rule.target {
            FormatRange::Columns { from, to } => {
                if phase > 0 || *from == 0 || *to < *from || *to > MAX_COLUMNS || *from <= last_col
                {
                    return false;
                }
                has_columns = true;
                last_col = *to;
            }
            FormatRange::Rows { from, to } => {
                if phase > 1 || *from == 0 || *to < *from || *to > MAX_ROWS || *from <= last_row {
                    return false;
                }
                has_rows = true;
                phase = 1;
                last_row = *to;
                row_total = row_total.saturating_add(u64::from(*to - *from + 1));
                if row_total > MAX_ROW_STYLE_ROWS {
                    return false;
                }
            }
            FormatRange::Cells(range) => {
                phase = 2;
                if range.start.row == 1 && range.end.row >= MAX_ROWS {
                    return false;
                }
                if range.start.column == 1 && range.end.column >= MAX_COLUMNS {
                    return false;
                }
                let rows = u64::from(range.end.row - range.start.row + 1);
                let cols = u64::from(range.end.column - range.start.column + 1);
                let area = rows.saturating_mul(cols);
                cell_total = cell_total.saturating_add(area);
                if area > MAX_CELL_STYLE_CELLS || cell_total > MAX_TOTAL_CELL_STYLE_CELLS {
                    return false;
                }
                let overlaps = cell_rects.iter().any(|existing| {
                    existing.start.row <= range.end.row
                        && existing.end.row >= range.start.row
                        && existing.start.column <= range.end.column
                        && existing.end.column >= range.start.column
                });
                if overlaps {
                    return false;
                }
                cell_rects.push(*range);
            }
        }
    }
    !(has_rows && has_columns)
}

fn resolved_cell_format(
    sheet: &Sheet,
    cell: CellRef,
    spill_anchors: &BTreeMap<CellRef, CellRef>,
) -> ResolvedCellFormat {
    let mut resolved = sheet.cell_format(cell);
    if resolved.number_format.is_none()
        && let Some(anchor) = spill_anchors.get(&cell)
    {
        resolved.number_format = sheet.cell_format(*anchor).number_format;
    }
    resolved
}

fn build_layout(
    sheet: &Sheet,
    present_cells: &BTreeSet<CellRef>,
    spill_anchors: &BTreeMap<CellRef, CellRef>,
    styles: &mut StyleBook,
    report: &mut ExportReport,
) -> SheetLayout {
    let mut layout = SheetLayout {
        cell_styles: BTreeMap::new(),
        row_styles: BTreeMap::new(),
        col_styles: BTreeMap::new(),
    };
    if canonical_layout_possible(&sheet.formats) {
        let mut last_cell: Option<(u32, u32, CellFormat, u32, u32)> = None;
        for rule in &sheet.formats {
            let spec = StyleSpec::from_rule(&rule.format);
            let location = format!("{}!{}", sheet.name, rule.target);
            match &rule.target {
                FormatRange::Columns { from, to } => {
                    last_cell = None;
                    let id = intern_spec_unique(styles, report, &location, spec);
                    for column in *from..=*to {
                        layout.col_styles.insert(column, id);
                    }
                }
                FormatRange::Rows { from, to } => {
                    last_cell = None;
                    let id = intern_spec_unique(styles, report, &location, spec);
                    for row in *from..=*to {
                        layout.row_styles.insert(row, id);
                    }
                }
                FormatRange::Cells(range) => {
                    let reusable = last_cell.as_ref().is_some_and(
                        |(start_col, end_col, format, last_end, _)| {
                            *start_col == range.start.column
                                && *end_col == range.end.column
                                && *format == rule.format
                                && range.start.row > last_end.saturating_add(1)
                        },
                    );
                    let id = if reusable {
                        let (_, _, _, _, id) = last_cell.as_ref().expect("checked");
                        *id
                    } else {
                        intern_spec_unique(styles, report, &location, spec)
                    };
                    for row in range.start.row..=range.end.row {
                        for column in range.start.column..=range.end.column {
                            layout.cell_styles.insert(CellRef::new(row, column), id);
                        }
                    }
                    last_cell = Some((
                        range.start.column,
                        range.end.column,
                        rule.format.clone(),
                        range.end.row,
                        id,
                    ));
                }
            }
        }
    } else {
        build_fallback_layout(sheet, styles, report, &mut layout);
    }
    if !sheet.formats.is_empty() || !layout.cell_styles.is_empty() {
        let styled: Vec<CellRef> = layout.cell_styles.keys().copied().collect();
        for cell in styled {
            let resolved = resolved_cell_format(sheet, cell, spill_anchors);
            let spec = StyleSpec::from_resolved(&resolved);
            let location = format!("{}!{}", sheet.name, cell.to_a1());
            let id = intern_spec(styles, report, &location, spec);
            layout.cell_styles.insert(cell, id);
        }
        for &cell in present_cells {
            if layout.cell_styles.contains_key(&cell) {
                continue;
            }
            let resolved = resolved_cell_format(sheet, cell, spill_anchors);
            let spec = StyleSpec::from_resolved(&resolved);
            let location = format!("{}!{}", sheet.name, cell.to_a1());
            let id = intern_spec(styles, report, &location, spec);
            if id != 0 {
                layout.cell_styles.insert(cell, id);
            }
        }
    }
    force_date_cells(sheet, styles, report, &mut layout);
    layout
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attr {
    Bold,
    Italic,
    Underline,
    Strike,
    Align,
    Text,
    Fill,
    NumberFormat,
}

const ATTRS: [Attr; 8] = [
    Attr::Bold,
    Attr::Italic,
    Attr::Underline,
    Attr::Strike,
    Attr::Align,
    Attr::Text,
    Attr::Fill,
    Attr::NumberFormat,
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum AttrValue {
    Bool(bool),
    Align(Alignment),
    Color(Option<NamedColor>),
    NumberFormat(Option<String>),
}

impl AttrValue {
    fn default_for(attr: Attr) -> Self {
        match attr {
            Attr::Bold | Attr::Italic | Attr::Underline | Attr::Strike => Self::Bool(false),
            Attr::Align => Self::Align(Alignment::Auto),
            Attr::Text | Attr::Fill => Self::Color(None),
            Attr::NumberFormat => Self::NumberFormat(None),
        }
    }

    fn is_default(&self, attr: Attr) -> bool {
        *self == Self::default_for(attr)
    }
}

fn get_attr(format: &ResolvedCellFormat, attr: Attr) -> AttrValue {
    match attr {
        Attr::Bold => AttrValue::Bool(format.bold),
        Attr::Italic => AttrValue::Bool(format.italic),
        Attr::Underline => AttrValue::Bool(format.underline),
        Attr::Strike => AttrValue::Bool(format.strike),
        Attr::Align => AttrValue::Align(format.align),
        Attr::Text => AttrValue::Color(format.text),
        Attr::Fill => AttrValue::Color(format.fill),
        Attr::NumberFormat => AttrValue::NumberFormat(format.number_format.clone()),
    }
}

fn set_attr(format: &mut ResolvedCellFormat, attr: Attr, value: AttrValue) {
    match (attr, value) {
        (Attr::Bold, AttrValue::Bool(value)) => format.bold = value,
        (Attr::Italic, AttrValue::Bool(value)) => format.italic = value,
        (Attr::Underline, AttrValue::Bool(value)) => format.underline = value,
        (Attr::Strike, AttrValue::Bool(value)) => format.strike = value,
        (Attr::Align, AttrValue::Align(value)) => format.align = value,
        (Attr::Text, AttrValue::Color(value)) => format.text = value,
        (Attr::Fill, AttrValue::Color(value)) => format.fill = value,
        (Attr::NumberFormat, AttrValue::NumberFormat(value)) => {
            format.number_format = value;
        }
        _ => {}
    }
}

fn rule_rect(target: &FormatRange) -> (u32, u32, u32, u32) {
    match target {
        FormatRange::Cells(range) => (
            range.start.row,
            range.end.row,
            range.start.column,
            range.end.column,
        ),
        FormatRange::Columns { from, to } => (1, MAX_ROWS, *from, *to),
        FormatRange::Rows { from, to } => (*from, *to, 1, MAX_COLUMNS),
    }
}

fn choose_value(values: &[(AttrValue, u64)], attr: Attr) -> AttrValue {
    let default = AttrValue::default_for(attr);
    let mut groups: Vec<(AttrValue, u64)> = Vec::new();
    for (value, weight) in values {
        if let Some((_, count)) = groups.iter_mut().find(|(candidate, _)| candidate == value) {
            *count = count.saturating_add(*weight);
        } else {
            groups.push((value.clone(), *weight));
        }
    }
    let default_weight = groups
        .iter()
        .find(|(value, _)| *value == default)
        .map_or(0, |(_, count)| *count);
    let mut best = default.clone();
    let mut best_weight = default_weight;
    for (value, weight) in groups {
        if weight > best_weight || (weight == best_weight && value == default) {
            best = value;
            best_weight = weight;
        }
    }
    best
}

fn build_fallback_layout(
    sheet: &Sheet,
    styles: &mut StyleBook,
    report: &mut ExportReport,
    layout: &mut SheetLayout,
) {
    let mut row_edges = vec![1, MAX_ROWS + 1];
    let mut col_edges = vec![1, MAX_COLUMNS + 1];
    for rule in &sheet.formats {
        let (r1, r2, c1, c2) = rule_rect(&rule.target);
        row_edges.push(r1);
        row_edges.push(r2.saturating_add(1).min(MAX_ROWS + 1));
        col_edges.push(c1);
        col_edges.push(c2.saturating_add(1).min(MAX_COLUMNS + 1));
    }
    row_edges.sort_unstable();
    row_edges.dedup();
    col_edges.sort_unstable();
    col_edges.dedup();
    let row_count = row_edges.len().saturating_sub(1);
    let col_count = col_edges.len().saturating_sub(1);
    if row_count == 0 || col_count == 0 {
        return;
    }
    let mut grid: Vec<Vec<ResolvedCellFormat>> = Vec::with_capacity(row_count);
    for &row in &row_edges[..row_count] {
        let mut cells = Vec::with_capacity(col_count);
        for &column in &col_edges[..col_count] {
            cells.push(resolve_format(&sheet.formats, CellRef::new(row, column)));
        }
        grid.push(cells);
    }

    // Pick the most common value per column segment and attribute for the
    // column style. Default is a candidate too, so clearing a column style is
    // represented without writing every cell.
    let mut col_base: Vec<ResolvedCellFormat> = vec![ResolvedCellFormat::default(); col_count];
    for (c, base) in col_base.iter_mut().enumerate() {
        for attr in ATTRS {
            let mut values: Vec<(AttrValue, u64)> = Vec::with_capacity(row_count);
            for (r, row_segments) in grid.iter().enumerate() {
                let weight = u64::from(row_edges[r + 1] - row_edges[r]);
                values.push((get_attr(&row_segments[c], attr), weight));
            }
            let value = choose_value(&values, attr);
            if !value.is_default(attr) {
                set_attr(base, attr, value);
            }
        }
    }

    // Pick the most common value per row segment and attribute for the row
    // style. A row style overrides a column style in Excel for absent cells.
    let mut row_override: Vec<ResolvedCellFormat> = vec![ResolvedCellFormat::default(); row_count];
    for (r, row_segments) in grid.iter().enumerate() {
        for attr in ATTRS {
            let mut values: Vec<(AttrValue, u64)> = Vec::with_capacity(col_count);
            for (c, cell) in row_segments.iter().enumerate() {
                let weight = u64::from(col_edges[c + 1] - col_edges[c]);
                values.push((get_attr(cell, attr), weight));
            }
            let value = choose_value(&values, attr);
            if !value.is_default(attr) {
                set_attr(&mut row_override[r], attr, value);
            }
        }
    }

    for (c, base) in col_base.iter().enumerate() {
        let spec = StyleSpec::from_resolved(base);
        if !spec.is_visible() {
            continue;
        }
        let from = col_edges[c];
        let to = col_edges[c + 1] - 1;
        let location = format!(
            "{}!{}:{}",
            sheet.name,
            column_letters(from),
            column_letters(to)
        );
        let id = intern_spec(styles, report, &location, spec);
        for column in from..=to {
            layout.col_styles.insert(column, id);
        }
    }

    for (r, overrides) in row_override.iter().enumerate() {
        let spec = StyleSpec::from_resolved(overrides);
        if !spec.is_visible() {
            continue;
        }
        let from = row_edges[r];
        let to = row_edges[r + 1] - 1;
        let span = u64::from(to - from + 1);
        if span > MAX_ROW_STYLE_ROWS {
            report.notice(
                ExportNoticeKind::StyleRangeTooLarge,
                format!("{}!{from}:{to}", sheet.name),
                "row formatting spans too many rows to write compactly; it was not written",
            );
            continue;
        }
        let location = format!("{}!{from}:{to}", sheet.name);
        let id = intern_spec(styles, report, &location, spec);
        for row in from..=to {
            layout.row_styles.insert(row, id);
        }
    }

    // Cell overrides where Excel's row style (if any) or column style for
    // absent cells does not give Rain's resolved format. This includes
    // crossings of row and column styles and explicit default resets.
    let row_visible: Vec<bool> = row_override
        .iter()
        .map(|format| StyleSpec::from_resolved(format).is_visible())
        .collect();
    for r in 0..row_count {
        for c in 0..col_count {
            let current = if row_visible[r] {
                &row_override[r]
            } else {
                &col_base[c]
            };
            let effective = &grid[r][c];
            if effective == current {
                continue;
            }
            let spec = StyleSpec::from_resolved(effective);
            let from_row = row_edges[r];
            let to_row = row_edges[r + 1] - 1;
            let from_col = col_edges[c];
            let to_col = col_edges[c + 1] - 1;
            let rows = u64::from(to_row - from_row + 1);
            let cols = u64::from(to_col - from_col + 1);
            let area = rows.saturating_mul(cols);
            let location = format!(
                "{}!{}{}:{}{}",
                sheet.name,
                column_letters(from_col),
                from_row,
                column_letters(to_col),
                to_row
            );
            if area > MAX_CELL_STYLE_CELLS {
                report.notice(
                    ExportNoticeKind::StyleRangeTooLarge,
                    location,
                    format!(
                        "cell formatting covers {area} cells, too many to write; it was not written"
                    ),
                );
                continue;
            }
            let id = intern_spec(styles, report, &location, spec);
            for row in from_row..=to_row {
                for column in from_col..=to_col {
                    layout.cell_styles.insert(CellRef::new(row, column), id);
                }
            }
        }
    }
}

fn force_date_cells(
    sheet: &Sheet,
    styles: &mut StyleBook,
    report: &mut ExportReport,
    layout: &mut SheetLayout,
) {
    let mut cells: BTreeSet<CellRef> = BTreeSet::new();
    for (cell, value) in &sheet.cells {
        if matches!(value, CellValue::Date(_)) {
            cells.insert(*cell);
        }
    }
    for cell in cells {
        let is_literal_date = matches!(sheet.cells.get(&cell), Some(CellValue::Date(_)));
        let existing = layout.cell_styles.get(&cell).copied().unwrap_or(0);
        let existing_spec = styles.xf_spec(existing).cloned().unwrap_or_default();
        let existing_has_date = existing_spec
            .number_format
            .as_deref()
            .is_some_and(is_date_number_format);
        if is_literal_date && existing_has_date {
            continue;
        }
        let resolved = sheet.cell_format(cell);
        let resolved_date = resolved
            .number_format
            .as_deref()
            .is_some_and(is_date_number_format);
        if !is_literal_date && resolved_date {
            continue;
        }
        let mut spec = existing_spec;
        if resolved_date {
            if let Some(code) = &resolved.number_format {
                spec.number_format = Some(code.clone());
            }
        } else {
            if let Some(code) = &resolved.number_format {
                report.notice(
                    ExportNoticeKind::DateFormatAdded,
                    format!("{}!{}", sheet.name, cell.to_a1()),
                    format!("date cell had number format \"{code}\"; exported with \"yyyy-mm-dd\""),
                );
            }
            spec.number_format = Some("yyyy-mm-dd".to_owned());
        }
        let location = format!("{}!{}", sheet.name, cell.to_a1());
        let id = intern_spec(styles, report, &location, spec);
        layout.cell_styles.insert(cell, id);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sheet(
    sheet: &Sheet,
    sheet_results: Option<&SheetExportResults>,
    names: &SheetNames,
    exported_sheet_name: &str,
    styles: &mut StyleBook,
    shared: &mut SharedStrings,
    report: &mut ExportReport,
    has_dynamic_arrays: &mut bool,
) -> Result<String, ExportError> {
    let mut spill_cells: BTreeSet<CellRef> = BTreeSet::new();
    let mut spill_anchors: BTreeMap<CellRef, CellRef> = BTreeMap::new();
    let mut present_cells: BTreeSet<CellRef> = BTreeSet::new();
    present_cells.extend(sheet.cells.keys().copied());
    present_cells.extend(sheet.kept_values.keys().copied());
    if let Some(results) = sheet_results {
        for (&anchor, extent) in &results.spill_extents {
            present_cells.insert(anchor);
            for row in extent.start.row..=extent.end.row {
                for column in extent.start.column..=extent.end.column {
                    let cell = CellRef::new(row, column);
                    present_cells.insert(cell);
                    if cell != anchor {
                        spill_cells.insert(cell);
                        spill_anchors.insert(cell, anchor);
                    }
                }
            }
        }
    }
    let layout = build_layout(sheet, &present_cells, &spill_anchors, styles, report);
    let mut coords = present_cells;
    coords.extend(layout.cell_styles.keys().copied());

    let mut cells_by_row: BTreeMap<u32, Vec<(u32, String)>> = BTreeMap::new();
    for cell in coords {
        let style_id = layout.cell_styles.get(&cell).copied().unwrap_or(0);
        let xml = if let Some(formula) = sheet.kept_values.get(&cell) {
            build_kept_cell(
                sheet,
                cell,
                formula,
                style_id,
                names,
                exported_sheet_name,
                shared,
                report,
            )
        } else if let Some(value) = sheet.cells.get(&cell) {
            build_stored_cell(
                sheet,
                cell,
                value,
                style_id,
                sheet_results,
                names,
                exported_sheet_name,
                shared,
                report,
                has_dynamic_arrays,
            )
        } else if spill_cells.contains(&cell) {
            build_spilled_cell(sheet, cell, style_id, sheet_results, report)
        } else if layout.cell_styles.contains_key(&cell) {
            format!("<c r=\"{}\" s=\"{style_id}\"/>", cell.to_a1())
        } else {
            continue;
        };
        if !xml.is_empty() {
            cells_by_row
                .entry(cell.row)
                .or_default()
                .push((cell.column, xml));
        }
    }
    for row in layout.row_styles.keys() {
        cells_by_row.entry(*row).or_default();
    }

    let mut min_row = u32::MAX;
    let mut max_row = 0u32;
    let mut min_col = u32::MAX;
    let mut max_col = 0u32;
    for (&row, cells) in &cells_by_row {
        if cells.is_empty() {
            continue;
        }
        min_row = min_row.min(row);
        max_row = max_row.max(row);
        for &(column, _) in cells {
            min_col = min_col.min(column);
            max_col = max_col.max(column);
        }
    }
    let dimension = if max_row == 0 {
        "A1".to_owned()
    } else {
        format!(
            "{}{}:{}{}",
            column_letters(min_col),
            min_row,
            column_letters(max_col),
            max_row
        )
    };

    let mut out = String::from(XML_DECL);
    out.push_str("<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    out.push_str(&format!("<dimension ref=\"{dimension}\"/>"));
    out.push_str(&sheet_views_xml(sheet.frozen, report));
    out.push_str(&cols_xml(sheet, &layout, report));
    out.push_str("<sheetData>");
    for (row, mut cells) in cells_by_row {
        cells.sort_by_key(|(column, _)| *column);
        let row_style = layout.row_styles.get(&row).copied();
        let style_attr = row_style
            .filter(|id| *id != 0)
            .map(|id| format!(" s=\"{id}\" customFormat=\"1\""))
            .unwrap_or_default();
        if cells.is_empty() {
            out.push_str(&format!("<row r=\"{row}\"{style_attr}/>"));
        } else {
            out.push_str(&format!("<row r=\"{row}\"{style_attr}>"));
            for (_, cell_xml) in cells {
                out.push_str(&cell_xml);
            }
            out.push_str("</row>");
        }
    }
    out.push_str("</sheetData>");
    out.push_str(&conditional_formatting_xml(sheet, styles));
    if !sheet.charts.is_empty() {
        out.push_str("<drawing r:id=\"rId1\"/>");
    }
    out.push_str("</worksheet>");
    Ok(out)
}

fn conditional_formatting_xml(sheet: &Sheet, styles: &mut StyleBook) -> String {
    let mut out = String::new();
    for (index, rule) in sheet.conditional_formats.iter().enumerate() {
        let dxf_id = styles.intern_dxf(rule.tone);
        let priority = index + 1;
        let sqref = escape_attr(&rule.range.to_string());
        let top_left = rule.range.start.to_a1();
        out.push_str(&format!("<conditionalFormatting sqref=\"{sqref}\">"));
        match &rule.op {
            CondFormatOp::Gt(value) => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"greaterThan\"><formula>{}</formula></cfRule>",
                escape_formula_text(&format_number(*value))
            )),
            CondFormatOp::Lt(value) => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"lessThan\"><formula>{}</formula></cfRule>",
                escape_formula_text(&format_number(*value))
            )),
            CondFormatOp::Gte(value) => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"greaterThanOrEqual\"><formula>{}</formula></cfRule>",
                escape_formula_text(&format_number(*value))
            )),
            CondFormatOp::Lte(value) => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"lessThanOrEqual\"><formula>{}</formula></cfRule>",
                escape_formula_text(&format_number(*value))
            )),
            CondFormatOp::Between { min, max } => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"between\"><formula>{}</formula><formula>{}</formula></cfRule>",
                escape_formula_text(&format_number(*min)),
                escape_formula_text(&format_number(*max))
            )),
            CondFormatOp::Eq(expected) => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"equal\"><formula>{}</formula></cfRule>",
                escape_formula_text(&excel_operand(expected))
            )),
            CondFormatOp::NotEq(expected) => out.push_str(&format!(
                "<cfRule type=\"cellIs\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"notEqual\"><formula>{}</formula></cfRule>",
                escape_formula_text(&excel_operand(expected))
            )),
            CondFormatOp::Contains(needle) => {
                let text = escape_attr(needle);
                let literal = escape_formula_text(&excel_string_literal(needle));
                out.push_str(&format!(
                    "<cfRule type=\"containsText\" dxfId=\"{dxf_id}\" priority=\"{priority}\" operator=\"containsText\" text=\"{text}\"><formula>NOT(ISERROR(SEARCH({literal},{top_left})))</formula></cfRule>"
                ));
            }
            CondFormatOp::NotEmpty => out.push_str(&format!(
                "<cfRule type=\"notContainsBlanks\" dxfId=\"{dxf_id}\" priority=\"{priority}\"><formula>{}</formula></cfRule>",
                escape_formula_text(&format!("LEN(TRIM({top_left}))>0"))
            )),
        }
        out.push_str("</conditionalFormatting>");
    }
    out
}

fn excel_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn excel_operand(raw: &str) -> String {
    if let Ok(value) = raw.trim().parse::<f64>()
        && value.is_finite()
    {
        return format_number(value);
    }
    excel_string_literal(raw)
}

const CAT_AXIS_ID: &str = "111111111";
const VAL_AXIS_ID: &str = "222222222";

struct ChartSeries {
    name: Option<CellRange>,
    categories: Option<CellRange>,
    values: CellRange,
}

fn chart_series(range: CellRange) -> Vec<ChartSeries> {
    let rows = range.end.row - range.start.row + 1;
    let cols = range.end.column - range.start.column + 1;
    if cols == 1 {
        return vec![ChartSeries {
            name: None,
            categories: None,
            values: range,
        }];
    }
    let has_header = rows >= 2;
    let data_start_row = range.start.row + u32::from(has_header);
    let categories = CellRange::new(
        CellRef::new(data_start_row, range.start.column),
        CellRef::new(range.end.row, range.start.column),
    )
    .ok();
    let mut series = Vec::new();
    for column in (range.start.column + 1)..=range.end.column {
        let Ok(values) = CellRange::new(
            CellRef::new(data_start_row, column),
            CellRef::new(range.end.row, column),
        ) else {
            continue;
        };
        let name = has_header.then(|| CellRange::single(CellRef::new(range.start.row, column)));
        series.push(ChartSeries {
            name,
            categories,
            values,
        });
    }
    series
}

fn absolute_cell_ref(cell: CellRef) -> String {
    format!("${}${}", column_letters(cell.column), cell.row)
}

fn absolute_range_ref(range: CellRange) -> String {
    if range.start == range.end {
        absolute_cell_ref(range.start)
    } else {
        format!(
            "{}:{}",
            absolute_cell_ref(range.start),
            absolute_cell_ref(range.end)
        )
    }
}

fn chart_formula(sheet_name: &str, range: CellRange) -> String {
    let quoted = sheet_name.replace('\'', "''");
    format!("'{quoted}'!{}", absolute_range_ref(range))
}

fn chart_series_xml(series: &ChartSeries, index: usize, sheet_name: &str) -> String {
    let mut out = String::from("<c:ser>");
    out.push_str(&format!(
        "<c:idx val=\"{index}\"/><c:order val=\"{index}\"/>"
    ));
    if let Some(name) = series.name {
        out.push_str(&format!(
            "<c:tx><c:strRef><c:f>{}</c:f></c:strRef></c:tx>",
            escape_formula_text(&chart_formula(sheet_name, name))
        ));
    }
    if let Some(categories) = series.categories {
        out.push_str(&format!(
            "<c:cat><c:strRef><c:f>{}</c:f></c:strRef></c:cat>",
            escape_formula_text(&chart_formula(sheet_name, categories))
        ));
    }
    out.push_str(&format!(
        "<c:val><c:numRef><c:f>{}</c:f></c:numRef></c:val>",
        escape_formula_text(&chart_formula(sheet_name, series.values))
    ));
    out.push_str("</c:ser>");
    out
}

fn cat_axis_xml() -> String {
    format!(
        "<c:catAx><c:axId val=\"{CAT_AXIS_ID}\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling><c:delete val=\"0\"/><c:axPos val=\"b\"/><c:majorTickMark val=\"out\"/><c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/><c:crossAx val=\"{VAL_AXIS_ID}\"/><c:crosses val=\"autoZero\"/><c:auto val=\"1\"/><c:lblAlgn val=\"ctr\"/><c:lblOffset val=\"100\"/><c:noMultiLvlLbl val=\"0\"/></c:catAx>"
    )
}

fn val_axis_xml() -> String {
    format!(
        "<c:valAx><c:axId val=\"{VAL_AXIS_ID}\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling><c:delete val=\"0\"/><c:axPos val=\"l\"/><c:majorGridlines/><c:numFmt formatCode=\"General\" sourceLinked=\"1\"/><c:majorTickMark val=\"out\"/><c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/><c:crossAx val=\"{CAT_AXIS_ID}\"/><c:crosses val=\"autoZero\"/><c:crossBetween val=\"between\"/></c:valAx>"
    )
}

fn chart_xml(chart: &SheetChart, sheet_name: &str) -> String {
    let title = if chart.title.trim().is_empty() {
        chart.display_title()
    } else {
        chart.title.clone()
    };
    let all_series = chart_series(chart.range);
    let series: Vec<&ChartSeries> = match chart.kind {
        ChartKind::Pie => all_series.iter().take(1).collect(),
        ChartKind::Bar | ChartKind::Line => all_series.iter().collect(),
    };
    let mut out = String::from(XML_DECL);
    out.push_str("<c:chartSpace xmlns:c=\"http://schemas.openxmlformats.org/drawingml/2006/chart\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    out.push_str("<c:chart>");
    out.push_str(&format!(
        "<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang=\"en-US\"/><a:t>{}</a:t></a:r></a:p></c:rich></c:tx><c:overlay val=\"0\"/></c:title>",
        escape_text(&title)
    ));
    out.push_str("<c:autoTitleDeleted val=\"0\"/>");
    out.push_str("<c:plotArea><c:layout/>");
    let mut rendered_series = String::new();
    for (index, ser) in series.iter().enumerate() {
        rendered_series.push_str(&chart_series_xml(ser, index, sheet_name));
    }
    match chart.kind {
        ChartKind::Bar => {
            out.push_str("<c:barChart><c:barDir val=\"col\"/><c:grouping val=\"clustered\"/><c:varyColors val=\"0\"/>");
            out.push_str(&rendered_series);
            out.push_str(&format!(
                "<c:gapWidth val=\"150\"/><c:axId val=\"{CAT_AXIS_ID}\"/><c:axId val=\"{VAL_AXIS_ID}\"/></c:barChart>"
            ));
            out.push_str(&cat_axis_xml());
            out.push_str(&val_axis_xml());
        }
        ChartKind::Line => {
            out.push_str("<c:lineChart><c:grouping val=\"standard\"/><c:varyColors val=\"0\"/>");
            out.push_str(&rendered_series);
            out.push_str(&format!(
                "<c:marker val=\"1\"/><c:axId val=\"{CAT_AXIS_ID}\"/><c:axId val=\"{VAL_AXIS_ID}\"/></c:lineChart>"
            ));
            out.push_str(&cat_axis_xml());
            out.push_str(&val_axis_xml());
        }
        ChartKind::Pie => {
            out.push_str("<c:pieChart><c:varyColors val=\"1\"/>");
            out.push_str(&rendered_series);
            out.push_str("<c:firstSliceAng val=\"0\"/></c:pieChart>");
        }
    }
    out.push_str("</c:plotArea>");
    out.push_str("<c:legend><c:legendPos val=\"b\"/><c:overlay val=\"0\"/></c:legend>");
    out.push_str("<c:plotVisOnly val=\"1\"/>");
    out.push_str("</c:chart>");
    out.push_str("</c:chartSpace>");
    out
}

fn drawing_xml(chart_count: usize) -> String {
    let mut out = String::from(XML_DECL);
    out.push_str("<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    for index in 0..chart_count {
        let top_row = index * 16;
        let bottom_row = top_row + 15;
        let rel_id = index + 1;
        out.push_str("<xdr:twoCellAnchor editAs=\"oneCell\">");
        out.push_str(&format!(
            "<xdr:from><xdr:col>5</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>{top_row}</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>"
        ));
        out.push_str(&format!(
            "<xdr:to><xdr:col>12</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>{bottom_row}</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to>"
        ));
        out.push_str(&format!(
            "<xdr:graphicFrame macro=\"\"><xdr:nvGraphicFramePr><xdr:cNvPr id=\"{}\" name=\"Chart {}\"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr><xdr:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/></xdr:xfrm><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/chart\"><c:chart xmlns:c=\"http://schemas.openxmlformats.org/drawingml/2006/chart\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" r:id=\"rId{rel_id}\"/></a:graphicData></a:graphic></xdr:graphicFrame><xdr:clientData/>",
            index + 2,
            index + 1
        ));
        out.push_str("</xdr:twoCellAnchor>");
    }
    out.push_str("</xdr:wsDr>");
    out
}

fn drawing_rels_xml(chart_numbers: &[usize]) -> String {
    let mut out = String::from(XML_DECL);
    out.push_str(
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    for (index, chart_number) in chart_numbers.iter().enumerate() {
        let rel_id = index + 1;
        out.push_str(&format!(
            "<Relationship Id=\"rId{rel_id}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart\" Target=\"../charts/chart{chart_number}.xml\"/>"
        ));
    }
    out.push_str("</Relationships>");
    out
}

fn sheet_rels_xml(sheet_number: usize) -> String {
    format!(
        "{XML_DECL}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing\" Target=\"../drawings/drawing{sheet_number}.xml\"/></Relationships>"
    )
}
fn sheet_views_xml(frozen: FrozenPanes, report: &mut ExportReport) -> String {
    let mut rows = frozen.rows;
    let mut columns = frozen.columns;
    if rows >= MAX_ROWS {
        report.notice(
            ExportNoticeKind::FrozenPanesClamped,
            "frozen panes",
            format!("frozen row count {rows} clamped to {}", MAX_ROWS - 1),
        );
        rows = MAX_ROWS - 1;
    }
    if columns >= MAX_COLUMNS {
        report.notice(
            ExportNoticeKind::FrozenPanesClamped,
            "frozen panes",
            format!(
                "frozen column count {columns} clamped to {}",
                MAX_COLUMNS - 1
            ),
        );
        columns = MAX_COLUMNS - 1;
    }
    let mut out = String::from("<sheetViews><sheetView workbookViewId=\"0\">");
    if rows == 0 && columns == 0 {
        out.push_str("<selection activeCell=\"A1\" sqref=\"A1\"/>");
    } else {
        let top_left_col = column_letters(columns + 1);
        let top_left_row = rows + 1;
        let top_left = format!("{top_left_col}{top_left_row}");
        let mut pane = String::from("<pane");
        if columns > 0 {
            pane.push_str(&format!(" xSplit=\"{columns}\""));
        }
        if rows > 0 {
            pane.push_str(&format!(" ySplit=\"{rows}\""));
        }
        let active_pane = match (rows > 0, columns > 0) {
            (true, true) => "bottomRight",
            (true, false) => "bottomLeft",
            (false, true) => "topRight",
            (false, false) => "topLeft",
        };
        pane.push_str(&format!(
            " topLeftCell=\"{top_left}\" activePane=\"{active_pane}\" state=\"frozen\"/>"
        ));
        out.push_str(&pane);
        if rows > 0 && columns > 0 {
            let top_right = format!("{}1", column_letters(columns + 1));
            let bottom_left = format!("A{}", rows + 1);
            out.push_str(&format!(
                "<selection pane=\"topRight\" activeCell=\"{top_right}\" sqref=\"{top_right}\"/>"
            ));
            out.push_str(&format!(
                "<selection pane=\"bottomLeft\" activeCell=\"{bottom_left}\" sqref=\"{bottom_left}\"/>"
            ));
            out.push_str(&format!(
                "<selection pane=\"bottomRight\" activeCell=\"{top_left}\" sqref=\"{top_left}\"/>"
            ));
        } else {
            out.push_str(&format!(
                "<selection pane=\"{active_pane}\" activeCell=\"{top_left}\" sqref=\"{top_left}\"/>"
            ));
        }
    }
    out.push_str("</sheetView></sheetViews>");
    out
}

fn cols_xml(sheet: &Sheet, layout: &SheetLayout, report: &mut ExportReport) -> String {
    let mut widths: BTreeMap<u32, u32> = BTreeMap::new();
    for (&column, &pixels) in &sheet.column_widths {
        if column == 0 || column > MAX_COLUMNS {
            continue;
        }
        let max_pixels = (MAX_EXCEL_WIDTH * 9.0).round() as u32;
        if pixels == 0 {
            report.notice(
                ExportNoticeKind::ColumnWidthClamped,
                format!("column {}", column_letters(column)),
                "column width 0 pixels cannot be written to Excel; default width used",
            );
            continue;
        }
        let clamped = pixels.min(max_pixels);
        if clamped != pixels {
            report.notice(
                ExportNoticeKind::ColumnWidthClamped,
                format!("column {}", column_letters(column)),
                format!(
                    "column width {pixels} pixels exceeds Excel's maximum; clamped to {max_pixels} pixels"
                ),
            );
        }
        widths.insert(column, clamped);
    }
    let mut columns: BTreeSet<u32> = BTreeSet::new();
    columns.extend(widths.keys().copied());
    columns.extend(layout.col_styles.keys().copied());
    if columns.is_empty() {
        return String::new();
    }
    let mut spans: Vec<(u32, u32, Option<u32>, Option<u32>)> = Vec::new();
    let mut current: Option<(u32, u32, Option<u32>, Option<u32>)> = None;
    let mut previous = 0u32;
    for column in columns {
        let style = layout
            .col_styles
            .get(&column)
            .copied()
            .filter(|id| *id != 0);
        let width = widths.get(&column).copied();
        match current {
            Some((start, end, cur_style, cur_width))
                if column == previous + 1 && cur_style == style && cur_width == width =>
            {
                current = Some((start, column, cur_style, cur_width));
                let _ = end;
            }
            Some(span) => {
                spans.push(span);
                current = Some((column, column, style, width));
            }
            None => current = Some((column, column, style, width)),
        }
        previous = column;
    }
    if let Some(span) = current {
        spans.push(span);
    }
    let mut out = String::from("<cols>");
    for (min, max, style, width) in spans {
        out.push_str(&format!("<col min=\"{min}\" max=\"{max}\""));
        if let Some(pixels) = width {
            let chars = f64::from(pixels) / 9.0;
            let mut formatted = format!("{chars:.6}");
            while formatted.ends_with('0') {
                formatted.pop();
            }
            if formatted.ends_with('.') {
                formatted.pop();
            }
            out.push_str(&format!(" width=\"{formatted}\" customWidth=\"1\""));
        }
        if let Some(id) = style {
            out.push_str(&format!(" style=\"{id}\""));
        }
        out.push_str("/>");
    }
    out.push_str("</cols>");
    out
}

#[allow(clippy::too_many_arguments)]
fn build_kept_cell(
    sheet: &Sheet,
    cell: CellRef,
    formula: &str,
    style_id: u32,
    names: &SheetNames,
    exported_sheet_name: &str,
    shared: &mut SharedStrings,
    report: &mut ExportReport,
) -> String {
    let location = format!("{}!{}", sheet.name, cell.to_a1());
    let stored = sheet.cells.get(&cell).cloned();
    if has_external_reference(formula) {
        report.notice(
            ExportNoticeKind::KeptValueExternalWorkbook,
            location,
            "Kept Value formula refers to another workbook; its value was written instead",
        );
        return match stored {
            Some(value) => build_literal_cell(cell, &value, style_id, shared, report),
            None => String::new(),
        };
    }
    let (exported, single_cell_array) = match prepare_formula(
        formula,
        &names.renames,
        &names.exported,
        exported_sheet_name,
        cell,
        false,
    ) {
        PreparedFormula::Normal(text) => (text, false),
        PreparedFormula::Array(text) => (text, true),
    };
    if exported.chars().count() > MAX_FORMULA {
        report.notice(
            ExportNoticeKind::FormulaTooLong,
            format!("{}!{}", sheet.name, cell.to_a1()),
            format!(
                "Kept Value formula has {} characters; Excel allows {MAX_FORMULA}; its value was written instead",
                exported.chars().count()
            ),
        );
        return match stored {
            Some(value) => build_literal_cell(cell, &value, style_id, shared, report),
            None => String::new(),
        };
    }
    let mut cell_xml = format!("<c r=\"{}\"", cell.to_a1());
    cell_xml.push_str(&format!(" s=\"{style_id}\""));

    let cached = match stored {
        Some(CellValue::Text(text)) => {
            cell_xml.push_str(" t=\"str\"");
            Some((
                Some("str"),
                escape_text(&truncate_text(&text, &location, report)),
            ))
        }
        Some(CellValue::Number(number)) => Some((None, format_number(number))),
        Some(CellValue::Bool(value)) => {
            cell_xml.push_str(" t=\"b\"");
            Some((
                Some("b"),
                if value {
                    "1".to_owned()
                } else {
                    "0".to_owned()
                },
            ))
        }
        Some(CellValue::Date(date)) => match spreadsheet_date_serial(date) {
            Some(serial) => {
                check_date_precision(date, serial, &location, report);
                Some((None, format_number(serial)))
            }
            None => {
                report.notice(
                    ExportNoticeKind::DateOutOfRange,
                    location,
                    "date is outside Excel's 1900 date range; value was not written",
                );
                None
            }
        },
        Some(CellValue::Formula(text)) => {
            let code = text.strip_prefix('=').unwrap_or(&text).trim().to_owned();
            if is_xlsx_error(&code) {
                cell_xml.push_str(" t=\"e\"");
                Some((Some("e"), code))
            } else {
                report.require_recalculation("a Kept Value has no usable saved result");
                None
            }
        }
        None => {
            report.require_recalculation("a Kept Value has no saved result");
            None
        }
    };
    cell_xml.push('>');
    if single_cell_array {
        cell_xml.push_str(&format!(
            "<f t=\"array\" ref=\"{}\">{}</f>",
            cell.to_a1(),
            escape_formula_text(&exported)
        ));
    } else {
        cell_xml.push_str(&format!("<f>{}</f>", escape_formula_text(&exported)));
    }
    if let Some((_, value)) = cached {
        cell_xml.push_str(&format!("<v>{value}</v>"));
    }
    cell_xml.push_str("</c>");
    cell_xml
}

#[allow(clippy::too_many_arguments)]
fn build_stored_cell(
    sheet: &Sheet,
    cell: CellRef,
    value: &CellValue,
    style_id: u32,
    sheet_results: Option<&SheetExportResults>,
    names: &SheetNames,
    exported_sheet_name: &str,
    shared: &mut SharedStrings,
    report: &mut ExportReport,
    has_dynamic_arrays: &mut bool,
) -> String {
    let CellValue::Formula(formula) = value else {
        return build_literal_cell(cell, value, style_id, shared, report);
    };
    let location = format!("{}!{}", sheet.name, cell.to_a1());
    if is_error_literal(formula) {
        let code = formula
            .strip_prefix('=')
            .unwrap_or(formula)
            .trim()
            .to_owned();
        if is_xlsx_error(&code) {
            let mut out = format!("<c r=\"{}\" s=\"{style_id}\"", cell.to_a1());
            out.push_str(&format!(" t=\"e\"><v>{code}</v></c>"));
            return out;
        }
    }
    if has_external_reference(formula) {
        report.notice(
            ExportNoticeKind::KeptValueExternalWorkbook,
            location,
            "formula refers to another workbook; its value was written instead",
        );
        let result = sheet_results.and_then(|results| results.cells.get(&cell));
        return match result {
            Some(result) => build_result_literal_cell(cell, result, style_id, shared, report),
            None => String::new(),
        };
    }
    let result = sheet_results.and_then(|results| results.cells.get(&cell));
    let extent = sheet_results
        .and_then(|results| results.spill_extents.get(&cell))
        .copied();
    let dynamic = extent.is_some();
    let prepared = prepare_formula(
        formula,
        &names.renames,
        &names.exported,
        exported_sheet_name,
        cell,
        dynamic,
    );
    let (exported, single_cell_array) = match prepared {
        PreparedFormula::Normal(text) => (text, false),
        PreparedFormula::Array(text) => (text, true),
    };
    if exported.chars().count() > MAX_FORMULA {
        report.notice(
            ExportNoticeKind::FormulaTooLong,
            format!("{}!{}", sheet.name, cell.to_a1()),
            format!(
                "formula has {} characters; Excel allows {MAX_FORMULA}; its value was written instead",
                exported.chars().count()
            ),
        );
        return match result {
            Some(result) => build_result_literal_cell(cell, result, style_id, shared, report),
            None => String::new(),
        };
    }
    if dynamic {
        *has_dynamic_arrays = true;
    }
    let mut out = format!("<c r=\"{}\" s=\"{style_id}\"", cell.to_a1());
    let mut cached: Option<(Option<&'static str>, String)> = None;
    if let Some(result) = result {
        match cached_result(result, &location, report) {
            CachedOutcome::Value(t, v) => cached = Some((t, v)),
            CachedOutcome::NoValue => {}
            CachedOutcome::Unsupported => {
                report.notice(
                    ExportNoticeKind::FormulaErrorUnsupported,
                    location.clone(),
                    "formula result is an error code Excel does not support; cached result omitted",
                );
                report.require_recalculation(
                    "a formula result was an error code Excel does not support",
                );
            }
        }
    } else {
        report.notice(
            ExportNoticeKind::FormulaResultMissing,
            location.clone(),
            "no calculated result was available; Excel will calculate this formula",
        );
        report.require_recalculation("a formula result was not available");
    }
    if let Some((t, _)) = &cached
        && let Some(t) = t
    {
        out.push_str(&format!(" t=\"{t}\""));
    }
    if dynamic {
        out.push_str(" cm=\"1\"");
    }
    out.push('>');
    if let Some(extent) = extent {
        out.push_str(&format!(
            "<f t=\"array\" ref=\"{}\">{}</f>",
            extent,
            escape_formula_text(&exported)
        ));
    } else if single_cell_array {
        out.push_str(&format!(
            "<f t=\"array\" ref=\"{}\">{}</f>",
            cell.to_a1(),
            escape_formula_text(&exported)
        ));
    } else {
        out.push_str(&format!("<f>{}</f>", escape_formula_text(&exported)));
    }
    if let Some((_, value)) = cached {
        out.push_str(&format!("<v>{value}</v>"));
    }
    out.push_str("</c>");
    out
}

enum CachedOutcome {
    Value(Option<&'static str>, String),
    NoValue,
    Unsupported,
}

fn cached_result(
    result: &ExportCellResult,
    location: &str,
    report: &mut ExportReport,
) -> CachedOutcome {
    match result.value_type {
        super::super::CellValueType::Error => {
            let code = result
                .error
                .as_deref()
                .unwrap_or(result.displayed.as_str())
                .trim()
                .to_owned();
            if is_xlsx_error(&code) {
                CachedOutcome::Value(Some("e"), code)
            } else {
                CachedOutcome::Unsupported
            }
        }
        super::super::CellValueType::Number | super::super::CellValueType::Date => {
            let number = match &result.value {
                CellValue::Number(number) => *number,
                _ => match result.displayed.trim().parse::<f64>() {
                    Ok(number) => number,
                    Err(_) => return CachedOutcome::Unsupported,
                },
            };
            if !number.is_finite() {
                return CachedOutcome::Unsupported;
            }
            CachedOutcome::Value(None, format_number(number))
        }
        super::super::CellValueType::Text => {
            let text = match &result.value {
                CellValue::Text(text) => text.clone(),
                _ => result.displayed.clone(),
            };
            let text = truncate_text(&text, location, report);
            CachedOutcome::Value(Some("str"), escape_text(&text))
        }
        super::super::CellValueType::Boolean => {
            let value = match &result.value {
                CellValue::Bool(value) => *value,
                _ => result.displayed.eq_ignore_ascii_case("true"),
            };
            CachedOutcome::Value(
                Some("b"),
                if value {
                    "1".to_owned()
                } else {
                    "0".to_owned()
                },
            )
        }
        super::super::CellValueType::Empty => CachedOutcome::NoValue,
    }
}

fn build_result_literal_cell(
    cell: CellRef,
    result: &ExportCellResult,
    style_id: u32,
    shared: &mut SharedStrings,
    report: &mut ExportReport,
) -> String {
    let location = format!("{}!{}", "Sheet", cell.to_a1());
    match result.value_type {
        super::super::CellValueType::Text => {
            let text = match &result.value {
                CellValue::Text(text) => text.clone(),
                _ => result.displayed.clone(),
            };
            build_literal_cell(cell, &CellValue::Text(text), style_id, shared, report)
        }
        super::super::CellValueType::Boolean => {
            let value = matches!(result.value, CellValue::Bool(true));
            build_literal_cell(cell, &CellValue::Bool(value), style_id, shared, report)
        }
        super::super::CellValueType::Number | super::super::CellValueType::Date => {
            let number = match &result.value {
                CellValue::Number(number) => Some(*number),
                _ => result.displayed.trim().parse::<f64>().ok(),
            };
            match number {
                Some(number) if number.is_finite() => {
                    build_literal_cell(cell, &CellValue::Number(number), style_id, shared, report)
                }
                _ => String::new(),
            }
        }
        super::super::CellValueType::Error => {
            let code = result
                .error
                .as_deref()
                .unwrap_or(result.displayed.as_str())
                .trim()
                .to_owned();
            if is_xlsx_error(&code) {
                let mut out = format!("<c r=\"{}\" s=\"{style_id}\"", cell.to_a1());
                out.push_str(&format!(" t=\"e\"><v>{code}</v></c>"));
                out
            } else {
                let _ = location;
                String::new()
            }
        }
        super::super::CellValueType::Empty => String::new(),
    }
}

fn build_spilled_cell(
    sheet: &Sheet,
    cell: CellRef,
    style_id: u32,
    sheet_results: Option<&SheetExportResults>,
    report: &mut ExportReport,
) -> String {
    let Some(result) = sheet_results.and_then(|results| results.cells.get(&cell)) else {
        let location = format!("{}!{}", sheet.name, cell.to_a1());
        report.notice(
            ExportNoticeKind::FormulaResultMissing,
            location,
            "a spilled result was not available; Excel will recalculate it",
        );
        report.require_recalculation("a spilled cell result was not available");
        return format!("<c r=\"{}\" s=\"{style_id}\"/>", cell.to_a1());
    };
    let location = format!("{}!{}", sheet.name, cell.to_a1());
    let mut out = format!("<c r=\"{}\" s=\"{style_id}\"", cell.to_a1());
    match cached_result(result, &location, report) {
        CachedOutcome::Value(t, value) => {
            if let Some(t) = t {
                out.push_str(&format!(" t=\"{t}\""));
            }
            out.push_str(&format!("><v>{value}</v></c>"));
            out
        }
        CachedOutcome::NoValue => format!("<c r=\"{}\" s=\"{style_id}\"/>", cell.to_a1()),
        CachedOutcome::Unsupported => {
            report.require_recalculation(
                "a spilled cell result was an error code Excel does not support",
            );
            format!("<c r=\"{}\" s=\"{style_id}\"/>", cell.to_a1())
        }
    }
}

fn build_literal_cell(
    cell: CellRef,
    value: &CellValue,
    style_id: u32,
    shared: &mut SharedStrings,
    report: &mut ExportReport,
) -> String {
    let mut out = format!("<c r=\"{}\" s=\"{style_id}\"", cell.to_a1());
    match value {
        CellValue::Text(text) => {
            let text = truncate_text(text, &format!("cell {}", cell.to_a1()), report);
            let index = shared.intern(&text);
            out.push_str(&format!(" t=\"s\"><v>{index}</v></c>"));
        }
        CellValue::Number(number) => {
            if !number.is_finite() {
                report.notice(
                    ExportNoticeKind::FormulaResultMissing,
                    format!("cell {}", cell.to_a1()),
                    "non-finite number cannot be written to Excel; cell left empty",
                );
                out.push_str("/>");
            } else {
                out.push_str(&format!("><v>{}</v></c>", format_number(*number)));
            }
        }
        CellValue::Bool(value) => {
            out.push_str(&format!(
                " t=\"b\"><v>{}</v></c>",
                if *value { "1" } else { "0" }
            ));
        }
        CellValue::Date(date) => match spreadsheet_date_serial(*date) {
            Some(serial) => {
                check_date_precision(*date, serial, &format!("cell {}", cell.to_a1()), report);
                out.push_str(&format!("><v>{}</v></c>", format_number(serial)));
            }
            None => {
                report.notice(
                    ExportNoticeKind::DateOutOfRange,
                    format!("cell {}", cell.to_a1()),
                    "date is outside Excel's 1900 date range; cell left empty",
                );
                out.push_str("/>");
            }
        },
        CellValue::Formula(formula) => {
            let code = formula
                .strip_prefix('=')
                .unwrap_or(formula)
                .trim()
                .to_owned();
            if is_xlsx_error(&code) {
                out.push_str(&format!(" t=\"e\"><v>{code}</v></c>"));
            } else {
                out.push_str("/>");
            }
        }
    }
    out
}

fn truncate_text(text: &str, location: &str, report: &mut ExportReport) -> String {
    let count = text.chars().count();
    if count <= MAX_CELL_TEXT {
        return text.to_owned();
    }
    report.notice(
        ExportNoticeKind::CellTextTruncated,
        location.to_owned(),
        format!("text has {count} characters; Excel allows {MAX_CELL_TEXT}; truncated to {MAX_CELL_TEXT}"),
    );
    text.chars().take(MAX_CELL_TEXT).collect()
}

fn check_date_precision(
    date: SpreadsheetDate,
    serial: f64,
    location: &str,
    report: &mut ExportReport,
) {
    if date_from_serial(serial, DateSystem::Excel1900) != Some(date) {
        report.notice(
            ExportNoticeKind::DatePrecision,
            location.to_owned(),
            "date or time is more precise than an Excel serial number can hold",
        );
    }
}

fn is_error_literal(formula: &str) -> bool {
    formula
        .strip_prefix('=')
        .is_some_and(|name| get_error_by_english_name(name.trim()).is_some())
}

fn is_xlsx_error(code: &str) -> bool {
    matches!(
        code,
        "#NULL!" | "#DIV/0!" | "#VALUE!" | "#REF!" | "#NAME?" | "#NUM!" | "#N/A"
    )
}

fn is_xml_invalid(ch: char) -> bool {
    matches!(ch as u32, 0x0..=0x8 | 0xB | 0xC | 0xE..=0x1F | 0xFFFE | 0xFFFF)
}

fn starts_x_escape(chars: &[char], index: usize) -> bool {
    if index + 6 >= chars.len() {
        return false;
    }
    chars[index] == '_'
        && chars[index + 1] == 'x'
        && chars[index + 6] == '_'
        && chars[index + 2..index + 6]
            .iter()
            .all(|ch| ch.is_ascii_hexdigit())
}

fn escape_text(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if is_xml_invalid(ch) {
            out.push_str(&format!("_x{:04X}_", ch as u32));
        } else if ch == '_' && starts_x_escape(&chars, index) {
            out.push_str("_x005F_");
        } else {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\r' => out.push_str("_x000D_"),
                _ => out.push(ch),
            }
        }
        index += 1;
    }
    out
}

fn escape_formula_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if is_xml_invalid(ch) {
            out.push_str(&format!("_x{:04X}_", ch as u32));
        } else {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '\r' => out.push_str("&#xD;"),
                _ => out.push(ch),
            }
        }
    }
    out
}

fn escape_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if is_xml_invalid(ch) {
            out.push_str(&format!("_x{:04X}_", ch as u32));
        } else {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\n' => out.push_str("&#xA;"),
                '\r' => out.push_str("&#xD;"),
                '\t' => out.push_str("&#x9;"),
                _ => out.push(ch),
            }
        }
    }
    out
}
