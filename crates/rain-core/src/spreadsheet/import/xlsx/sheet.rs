use std::collections::BTreeSet;

use super::super::super::{CellRef, MAX_COLUMNS, MAX_ROWS};
use super::super::xml::{XmlEvent, XmlNode, XmlReader, XmlStart, string_text};
use super::super::{ImportError, MAX_IMPORT_CELLS};

const MAX_XML_EVENTS: usize = 100_000_000;

#[derive(Clone, Debug, Default)]
pub(crate) struct RawFormula {
    pub(crate) kind: Option<String>,
    pub(crate) reference: Option<String>,
    pub(crate) shared_index: Option<String>,
    pub(crate) text: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawCell {
    pub(crate) cell: CellRef,
    pub(crate) style: i32,
    pub(crate) cell_type: Option<String>,
    pub(crate) value: Option<String>,
    pub(crate) inline_text: Option<String>,
    pub(crate) inline_rich: bool,
    pub(crate) dynamic_array: bool,
    pub(crate) formula: Option<RawFormula>,
}

#[derive(Clone, Debug)]
pub(crate) struct RowMeta {
    pub(crate) row: u32,
    pub(crate) style: i32,
    pub(crate) custom_format: bool,
    pub(crate) hidden: bool,
    pub(crate) has_custom_height: bool,
}

pub(crate) struct ParsedWorksheet {
    pub(crate) tree: XmlNode,
    pub(crate) cells: Vec<RawCell>,
    pub(crate) rows: Vec<RowMeta>,
    pub(crate) unknown_elements: BTreeSet<String>,
    pub(crate) unknown_attributes: BTreeSet<String>,
}

const ROW_ATTRS: &[&str] = &[
    "r",
    "spans",
    "s",
    "customFormat",
    "ht",
    "customHeight",
    "hidden",
    "outlineLevel",
    "collapsed",
    "thickTop",
    "thickBot",
    "ph",
    "dyDescent",
];
const CELL_ATTRS: &[&str] = &["r", "s", "t", "cm", "vm", "ph"];
struct RowState {
    index: Option<u32>,
    style: i32,
    custom_format: bool,
    hidden: bool,
    custom_height: bool,
    next_col: u32,
    cells: Vec<RawCell>,
}

#[derive(Default)]
struct CellState {
    reference: Option<String>,
    style: i32,
    cell_type: Option<String>,
    dynamic_array: bool,
    value: Option<String>,
    inline_text: Option<String>,
    inline_rich: bool,
    formula: Option<RawFormula>,
}

pub(crate) fn parse_worksheet(
    bytes: &[u8],
    sheet_name: &str,
) -> Result<ParsedWorksheet, ImportError> {
    let context = format!("worksheet {sheet_name}");
    let mut reader = XmlReader::new(bytes, context.clone(), MAX_XML_EVENTS);
    let mut tags: Vec<String> = Vec::new();
    let mut tree_stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let mut in_sheet_data = false;
    let mut preserve_stack: Vec<bool> = vec![false];
    let mut row: Option<RowState> = None;
    let mut cell: Option<CellState> = None;
    let mut in_value = false;
    let mut in_formula = false;
    let mut inline_depth = 0usize;
    let mut inline_skip_phonetic = 0usize;
    let mut inline_t: Option<(bool, usize)> = None;
    let mut last_row = 0u32;
    let mut cells_out = Vec::new();
    let mut rows_out = Vec::new();
    let mut cell_count = 0usize;
    let mut unknown_elements = BTreeSet::new();
    let mut unknown_attributes = BTreeSet::new();

    loop {
        match reader.next_event()? {
            XmlEvent::Start(start) => {
                let inherited = *preserve_stack.last().unwrap_or(&false);
                let preserve = match start.attr_xml("space") {
                    Some("preserve") => true,
                    Some("default") => false,
                    Some(_) => inherited,
                    None => inherited,
                };
                preserve_stack.push(preserve);
                tags.push(start.name.clone());
                if start.name == "sheetData" {
                    in_sheet_data = true;
                    continue;
                }
                if in_sheet_data {
                    open_sheet_data(
                        &start,
                        &mut row,
                        &mut cell,
                        &mut in_value,
                        &mut in_formula,
                        &mut inline_depth,
                        &mut inline_skip_phonetic,
                        &mut inline_t,
                        preserve,
                        &mut unknown_elements,
                        &mut unknown_attributes,
                    )?;
                    continue;
                }
                tree_stack.push(XmlNode {
                    name: start.name,
                    attrs: start.attrs,
                    ..XmlNode::default()
                });
            }
            XmlEvent::Empty(start) => {
                if start.name == "sheetData" {
                    continue;
                }
                if in_sheet_data {
                    match start.name.as_str() {
                        "row" => {
                            if let Some(state) = start_row(&start)? {
                                let row_index = state.index.unwrap_or(last_row.saturating_add(1));
                                if row_index == 0 || row_index > MAX_ROWS {
                                    return Err(ImportError::new(format!(
                                        "worksheet {sheet_name}: row number out of range: {row_index}"
                                    )));
                                }
                                if state.style != 0
                                    || state.custom_format
                                    || state.hidden
                                    || state.custom_height
                                {
                                    rows_out.push(RowMeta {
                                        row: row_index,
                                        style: state.style,
                                        custom_format: state.custom_format,
                                        hidden: state.hidden,
                                        has_custom_height: state.custom_height,
                                    });
                                }
                                last_row = last_row.max(row_index);
                            }
                        }
                        "c" => {
                            let mut new_cell = start_cell(&start)?;
                            let r = finalize_cell(
                                &mut new_cell,
                                &mut row,
                                last_row,
                                sheet_name,
                                &mut cell_count,
                            )?;
                            if let Some(parent_row) = row.as_mut() {
                                parent_row.cells.push(r);
                            }
                        }
                        "f" => {
                            if let Some(c) = cell.as_mut() {
                                c.formula = Some(parse_formula(&start));
                            }
                        }
                        "v" => {
                            if let Some(c) = cell.as_mut()
                                && c.value.is_none()
                            {
                                c.value = Some(String::new());
                            }
                        }
                        "is" => {
                            if let Some(c) = cell.as_mut()
                                && c.inline_text.is_none()
                            {
                                c.inline_text = Some(String::new());
                            }
                        }
                        "r" | "rPr" => {
                            if let Some(c) = cell.as_mut()
                                && inline_depth > 0
                                && inline_skip_phonetic == 0
                            {
                                c.inline_rich = true;
                            }
                        }
                        "t" | "rPh" | "extLst" => {}
                        other => {
                            unknown_elements.insert(format!("sheetData/{other}"));
                        }
                    }
                    continue;
                }
                let node = XmlNode {
                    name: start.name,
                    attrs: start.attrs,
                    ..XmlNode::default()
                };
                attach(&mut tree_stack, &mut root, node);
            }
            XmlEvent::End(name) => {
                preserve_stack.pop();
                tags.pop();
                if name == "sheetData" {
                    in_sheet_data = false;
                    continue;
                }
                if in_sheet_data {
                    close_sheet_data(
                        &name,
                        sheet_name,
                        &mut row,
                        &mut cell,
                        &mut in_value,
                        &mut in_formula,
                        &mut inline_depth,
                        &mut inline_skip_phonetic,
                        &mut inline_t,
                        &mut last_row,
                        &mut cells_out,
                        &mut rows_out,
                        &mut cell_count,
                    )?;
                    continue;
                }
                if let Some(node) = tree_stack.pop() {
                    attach(&mut tree_stack, &mut root, node);
                }
            }
            XmlEvent::Text(text) | XmlEvent::CData(text) => {
                if !in_sheet_data {
                    if let Some(node) = tree_stack.last_mut() {
                        node.text.push_str(&text);
                        node.has_text = true;
                    }
                    continue;
                }
                if in_formula {
                    if let Some(c) = cell.as_mut()
                        && let Some(formula) = c.formula.as_mut()
                    {
                        formula.text.get_or_insert_with(String::new).push_str(&text);
                    }
                } else if in_value {
                    if let Some(c) = cell.as_mut() {
                        c.value.get_or_insert_with(String::new).push_str(&text);
                    }
                } else if let Some((_, _)) = inline_t
                    && inline_skip_phonetic == 0
                    && let Some(c) = cell.as_mut()
                    && let Some(inline) = c.inline_text.as_mut()
                {
                    inline.push_str(&text);
                }
            }
            XmlEvent::Eof => break,
        }
    }
    if in_sheet_data {
        return Err(ImportError::new(format!(
            "{context}: sheetData was not closed"
        )));
    }
    let tree = root.ok_or_else(|| ImportError::new(format!("{context}: empty worksheet part")))?;
    Ok(ParsedWorksheet {
        tree,
        cells: cells_out,
        rows: rows_out,
        unknown_elements,
        unknown_attributes,
    })
}

fn attach(stack: &mut [XmlNode], root: &mut Option<XmlNode>, node: XmlNode) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else if root.is_none() {
        *root = Some(node);
    }
}

#[allow(clippy::too_many_arguments)]
fn open_sheet_data(
    start: &XmlStart,
    row: &mut Option<RowState>,
    cell: &mut Option<CellState>,
    in_value: &mut bool,
    in_formula: &mut bool,
    inline_depth: &mut usize,
    inline_skip_phonetic: &mut usize,
    inline_t: &mut Option<(bool, usize)>,
    preserve: bool,
    unknown_elements: &mut BTreeSet<String>,
    unknown_attributes: &mut BTreeSet<String>,
) -> Result<(), ImportError> {
    match start.name.as_str() {
        "row" => {
            if row.is_some() {
                return Err(ImportError::new("worksheet has nested <row> elements"));
            }
            *row = start_row(start)?;
        }
        "c" => {
            if cell.is_some() {
                return Err(ImportError::new("worksheet has nested <c> elements"));
            }
            *cell = Some(start_cell(start)?);
        }
        "v" => {
            if let Some(c) = cell.as_mut() {
                *in_value = true;
                c.value.get_or_insert_with(String::new);
            }
        }
        "f" => {
            if let Some(c) = cell.as_mut() {
                *in_formula = true;
                c.formula = Some(parse_formula(start));
            }
        }
        "is" => {
            if let Some(c) = cell.as_mut() {
                *inline_depth = 1;
                c.inline_text = Some(String::new());
                c.inline_rich = false;
            }
        }
        "t" if *inline_depth > 0 => {
            if let Some(c) = cell.as_mut() {
                let start_len = c.inline_text.as_ref().map_or(0, String::len);
                *inline_t = Some((preserve, start_len));
            }
        }
        "r" | "rPr" if *inline_depth > 0 => {
            if *inline_skip_phonetic == 0
                && let Some(c) = cell.as_mut()
            {
                c.inline_rich = true;
            }
        }
        "rPh" if *inline_depth > 0 => {
            *inline_skip_phonetic += 1;
        }
        "extLst" => {}
        other => {
            unknown_elements.insert(format!("sheetData/{other}"));
        }
    }
    for attr in &start.attrs {
        if attr.namespace.is_none() {
            let allowed = match start.name.as_str() {
                "row" => ROW_ATTRS.contains(&attr.name.as_str()),
                "c" => CELL_ATTRS.contains(&attr.name.as_str()),
                "f" => matches!(attr.name.as_str(), "t" | "ref" | "si" | "ca" | "aca"),
                "v" | "is" | "t" | "r" | "rPr" | "rPh" => true,
                _ => true,
            };
            if !allowed {
                unknown_attributes.insert(format!("sheetData/{}@{}", start.name, attr.name));
            }
        }
    }
    Ok(())
}

fn start_row(start: &XmlStart) -> Result<Option<RowState>, ImportError> {
    let index = match start.attr("r") {
        Some(raw) => Some(
            raw.trim()
                .parse::<u32>()
                .map_err(|_| ImportError::new(format!("invalid row number '{raw}'")))?,
        ),
        None => None,
    };
    let style = start
        .attr("s")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(0);
    let custom_format = start.bool_attr("customFormat", false);
    let hidden = start.bool_attr("hidden", false);
    let has_custom_height = start.attr("ht").is_some() && start.bool_attr("customHeight", false)
        || start.bool_attr("customHeight", false);
    let state = RowState {
        index,
        style,
        custom_format,
        hidden,
        custom_height: has_custom_height,
        next_col: 1,
        cells: Vec::new(),
    };
    if let Some(idx) = state.index
        && (idx == 0 || idx > MAX_ROWS)
    {
        return Err(ImportError::new(format!("row number out of range: {idx}")));
    }
    Ok(Some(state))
}

fn start_cell(start: &XmlStart) -> Result<CellState, ImportError> {
    let style = start
        .attr("s")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(0);
    Ok(CellState {
        reference: start.attr("r").map(str::to_owned),
        style,
        cell_type: start.attr("t").map(str::to_owned),
        dynamic_array: start
            .attr("cm")
            .is_some_and(|value| !matches!(value.trim(), "0" | "")),
        value: None,
        inline_text: None,
        inline_rich: false,
        formula: None,
    })
}

fn parse_formula(start: &XmlStart) -> RawFormula {
    RawFormula {
        kind: start.attr("t").map(str::to_owned),
        reference: start.attr("ref").map(str::to_owned),
        shared_index: start.attr("si").map(str::to_owned),
        text: None,
    }
}

fn finalize_cell(
    cell: &mut CellState,
    row: &mut Option<RowState>,
    last_row: u32,
    sheet_name: &str,
    cell_count: &mut usize,
) -> Result<RawCell, ImportError> {
    let reference = if let Some(raw) = &cell.reference {
        if raw.trim().is_empty() {
            return Err(ImportError::new(format!(
                "worksheet {sheet_name}: empty cell reference"
            )));
        }
        CellRef::parse_a1(raw)
            .map_err(|e| ImportError::new(format!("worksheet {sheet_name}: {e}")))?
    } else {
        let row_index = row
            .as_ref()
            .and_then(|r| r.index)
            .unwrap_or_else(|| last_row.saturating_add(1));
        let column = row.as_ref().map_or(1, |r| r.next_col);
        if row_index == 0 || row_index > MAX_ROWS || column == 0 || column > MAX_COLUMNS {
            return Err(ImportError::new(format!(
                "worksheet {sheet_name}: implicit cell address out of range"
            )));
        }
        CellRef::new(row_index, column)
    };
    if let Some(row) = row.as_mut() {
        if row.index.is_none() {
            row.index = Some(reference.row);
        }
        if reference.column >= row.next_col {
            row.next_col = reference.column.saturating_add(1);
        }
    }
    *cell_count += 1;
    if *cell_count > MAX_IMPORT_CELLS {
        return Err(ImportError::new(format!(
            "worksheet {sheet_name} has more than {MAX_IMPORT_CELLS} cells"
        )));
    }
    if let Some(formula) = cell.formula.as_mut()
        && formula.text.is_none()
    {
        // Keep None for a self-closing formula element; daughters have no text.
    }
    Ok(RawCell {
        cell: reference,
        style: cell.style,
        cell_type: cell.cell_type.clone(),
        value: cell.value.clone(),
        inline_text: cell.inline_text.clone(),
        inline_rich: cell.inline_rich,
        dynamic_array: cell.dynamic_array,
        formula: cell.formula.take(),
    })
}

#[allow(clippy::too_many_arguments)]
fn close_sheet_data(
    name: &str,
    sheet_name: &str,
    row: &mut Option<RowState>,
    cell: &mut Option<CellState>,
    in_value: &mut bool,
    in_formula: &mut bool,
    inline_depth: &mut usize,
    inline_skip_phonetic: &mut usize,
    inline_t: &mut Option<(bool, usize)>,
    last_row: &mut u32,
    cells_out: &mut Vec<RawCell>,
    rows_out: &mut Vec<RowMeta>,
    cell_count: &mut usize,
) -> Result<(), ImportError> {
    match name {
        "t" => {
            if let Some((preserve, start_len)) = inline_t.take()
                && let Some(c) = cell.as_mut()
                && let Some(inline) = c.inline_text.as_mut()
            {
                let kept = string_text(&inline[start_len..], preserve).to_owned();
                inline.truncate(start_len);
                inline.push_str(&kept);
            }
        }
        "rPh" => {
            *inline_skip_phonetic = inline_skip_phonetic.saturating_sub(1);
        }
        "v" => {
            *in_value = false;
        }
        "f" => {
            *in_formula = false;
        }
        "is" => {
            *inline_depth = 0;
            *inline_skip_phonetic = 0;
            *inline_t = None;
            if let Some(c) = cell.as_mut()
                && c.inline_text.is_none()
            {
                c.inline_text = Some(String::new());
            }
        }
        "c" => {
            let Some(mut current) = cell.take() else {
                return Err(ImportError::new(format!(
                    "worksheet {sheet_name}: closing </c> without an open cell"
                )));
            };
            let raw = finalize_cell(&mut current, row, *last_row, sheet_name, cell_count)?;
            if let Some(parent_row) = row.as_mut() {
                parent_row.cells.push(raw);
            }
        }
        "row" => {
            let Some(mut current) = row.take() else {
                return Err(ImportError::new(format!(
                    "worksheet {sheet_name}: closing </row> without an open row"
                )));
            };
            let row_index = match current.index {
                Some(index) => index,
                None => current
                    .cells
                    .first()
                    .map(|cell| cell.cell.row)
                    .unwrap_or_else(|| last_row.saturating_add(1)),
            };
            if row_index == 0 || row_index > MAX_ROWS {
                return Err(ImportError::new(format!(
                    "worksheet {sheet_name}: row number out of range: {row_index}"
                )));
            }
            if current.style != 0
                || current.custom_format
                || current.hidden
                || current.custom_height
            {
                rows_out.push(RowMeta {
                    row: row_index,
                    style: current.style,
                    custom_format: current.custom_format,
                    hidden: current.hidden,
                    has_custom_height: current.custom_height,
                });
            }
            for cell in current.cells.drain(..) {
                cells_out.push(cell);
            }
            *last_row = (*last_row).max(row_index);
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn parse_range(value: &str) -> Option<(u32, u32, u32, u32)> {
    let value = value.trim();
    if let Some((left, right)) = value.split_once(':') {
        let a = parse_cell_ref(left)?;
        let b = parse_cell_ref(right)?;
        Some((
            a.row.min(b.row),
            a.column.min(b.column),
            a.row.max(b.row),
            a.column.max(b.column),
        ))
    } else {
        let a = parse_cell_ref(value)?;
        Some((a.row, a.column, a.row, a.column))
    }
}

fn parse_cell_ref(raw: &str) -> Option<CellRef> {
    let trimmed = raw.trim().trim_start_matches('$');
    let without_dollars: String = trimmed.chars().filter(|c| *c != '$').collect();
    CellRef::parse_a1(&without_dollars).ok()
}
