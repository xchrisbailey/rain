mod inventory;
mod shared;
mod sheet;
mod styles;
mod theme;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use ironcalc_base::expressions::parser::{Node, new_parser_english};
use ironcalc_base::expressions::types::CellReferenceRC;
use ironcalc_base::language::get_default_language;

use super::super::super::{
    CellFormat, CellRange, CellRef, CellValue, FormatRange, FormatRule, FrozenPanes, MAX_COLUMNS,
    MAX_ROWS, Sheet, Spreadsheet, SpreadsheetDate,
};
use super::formula::{
    DefinedNames, FormulaUsage, TableDef, called_functions, expand_names_and_tables,
    has_external_reference, plain_range_replacement, rename_sheets_in_formula,
    shift_shared_formula, strip_xlfn_prefixes,
};
use super::package::{Package, resolve_target};
use super::xml::{XmlNode, decode_xlsx_escapes, parse_tree};
use super::{
    CachedValue, ImportError, ImportFormat, ImportPlan, ImportReport, KeptValueInfo,
    MAX_IMPORT_FORMAT_RULES, MAX_IMPORT_TEXT_BYTES, NoticeKind, ResultDifference, SheetRename,
    date_from_serial, describe_cached, literal_for_cached, rain_sheet_name_problem,
    sheet_name_from_stem, unique_sheet_name,
};
use crate::spreadsheet::CELL_TEXT_LIMIT;
use crate::spreadsheet::CellValueType;
use crate::spreadsheet::engine::{
    Engine, EngineResult, imported_formula_supported, imported_formula_volatile,
};
use shared::SharedString;
use sheet::{ParsedWorksheet, RawCell, parse_range};
use styles::{FormatKind, Styles};
use theme::ThemeColors;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateSystem {
    Excel1900,
    Excel1904,
}

const MAX_TREE_NODES: usize = 500_000;
const MAX_TREE_TEXT: usize = 64 * 1024 * 1024;

struct Relationship {
    id: String,
    rel_type: String,
    target: String,
    external: bool,
}

struct WorksheetPart {
    final_name: String,
    part_path: String,
}

struct FormulaRecord {
    sheet: String,
    cell: CellRef,
    formula: String,
    cached: Option<CachedValue>,
    date_format: bool,
}

pub(crate) fn plan(source: &str, bytes: &[u8]) -> Result<ImportPlan, ImportError> {
    let mut report = ImportReport::new(source, ImportFormat::Xlsx);
    let mut seen: HashSet<String> = HashSet::new();
    let mut package = Package::open(bytes)?;

    let root_rels = if package.has("_rels/.rels") {
        let data = package.read_required("_rels/.rels")?;
        parse_relationships(&data, "_rels/.rels", "")?
    } else {
        Vec::new()
    };
    for rel in &root_rels {
        handle_relationship(rel, "package", &mut report, &mut seen);
    }
    let workbook_path = root_rels
        .iter()
        .find(|rel| rel.rel_type.ends_with("/officeDocument") && !rel.external)
        .map(|rel| rel.target.clone())
        .unwrap_or_else(|| "xl/workbook.xml".to_owned());
    if !package.has(&workbook_path) {
        return Err(ImportError::new(
            "not a readable .xlsx package: missing xl/workbook.xml",
        ));
    }
    let workbook_bytes = package.read_required(&workbook_path)?;
    let workbook_tree = parse_tree(
        &workbook_bytes,
        &workbook_path,
        MAX_TREE_NODES,
        MAX_TREE_TEXT,
    )?;
    inventory::check_workbook(&workbook_tree, &workbook_path, &mut report, &mut seen);

    let date_system = if workbook_tree
        .descendants()
        .find(|node| node.tag_name() == "workbookPr")
        .and_then(|node| node.attr("date1904"))
        .is_some_and(parse_xml_bool)
    {
        DateSystem::Excel1904
    } else {
        DateSystem::Excel1900
    };
    report.note(match date_system {
        DateSystem::Excel1900 => "Excel date system: 1900",
        DateSystem::Excel1904 => "Excel date system: 1904 (serials converted to dates)",
    });

    if workbook_tree
        .descendants()
        .any(|node| node.tag_name() == "workbookProtection")
    {
        report_dropped_once(
            &mut report,
            &mut seen,
            NoticeKind::Protection,
            "workbook",
            "workbook protection was dropped",
        );
    }
    for _ in workbook_tree
        .descendants()
        .filter(|node| node.tag_name() == "externalReference")
    {
        report_dropped_once(
            &mut report,
            &mut seen,
            NoticeKind::ExternalLink,
            "workbook",
            "external workbook link was dropped",
        );
    }
    if workbook_tree
        .descendants()
        .any(|node| node.tag_name() == "pivotCache")
    {
        report_dropped_once(
            &mut report,
            &mut seen,
            NoticeKind::PivotTable,
            "workbook",
            "pivot cache was dropped",
        );
    }

    let raw_sheets: Vec<(String, String, Option<String>)> = workbook_tree
        .descendants()
        .filter(|node| node.tag_name() == "sheet")
        .map(|node| {
            let name = node
                .attr("name")
                .ok_or_else(|| ImportError::new("workbook sheet is missing its name"))?
                .to_owned();
            let rel_id = node
                .attr_rels_id()
                .ok_or_else(|| ImportError::new(format!("sheet '{name}' has no r:id")))?
                .to_owned();
            Ok((name, rel_id, node.attr("state").map(str::to_owned)))
        })
        .collect::<Result<Vec<_>, ImportError>>()?;
    if raw_sheets.is_empty() {
        return Err(ImportError::new("workbook contains no sheets"));
    }

    let mut used_names: Vec<String> = Vec::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut all_final_names: Vec<String> = Vec::new();
    for (original, _, state) in &raw_sheets {
        let final_name = if let Some(reason) = rain_sheet_name_problem(original) {
            let base = sheet_name_from_stem(original);
            let candidate = unique_sheet_name(&base, &used_names);
            report.sheet_renames.push(SheetRename {
                from: original.clone(),
                to: candidate.clone(),
                reason: reason.to_owned(),
            });
            candidate
        } else if used_names
            .iter()
            .any(|used| used.eq_ignore_ascii_case(original))
        {
            let candidate = unique_sheet_name(original, &used_names);
            report.sheet_renames.push(SheetRename {
                from: original.clone(),
                to: candidate.clone(),
                reason: "Sheet name is used by another Sheet".to_owned(),
            });
            candidate
        } else {
            original.clone()
        };
        if final_name != *original {
            renames.push((original.clone(), final_name.clone()));
        }
        used_names.push(final_name.clone());
        all_final_names.push(final_name);
        if state
            .as_deref()
            .is_some_and(|s| s == "hidden" || s == "veryHidden")
        {
            report.changed(
                NoticeKind::HiddenSheet,
                original.clone(),
                "hidden Sheet was made visible",
            );
        }
    }

    let workbook_folder = parent_folder(&workbook_path);
    let wb_rels_path = rels_path(&workbook_path);
    let wb_rels = if package.has(&wb_rels_path) {
        let data = package.read_required(&wb_rels_path)?;
        parse_relationships(&data, &wb_rels_path, &workbook_folder)?
    } else {
        Vec::new()
    };
    for rel in &wb_rels {
        handle_relationship(rel, "workbook", &mut report, &mut seen);
    }
    let rel_by_id: HashMap<&str, &Relationship> =
        wb_rels.iter().map(|rel| (rel.id.as_str(), rel)).collect();

    let mut worksheet_parts: Vec<WorksheetPart> = Vec::new();
    for (index, (original, rel_id, _state)) in raw_sheets.iter().enumerate() {
        let final_name = all_final_names[index].clone();
        let Some(rel) = rel_by_id.get(rel_id.as_str()).copied() else {
            return Err(ImportError::new(format!(
                "sheet '{original}' relationship '{rel_id}' is missing"
            )));
        };
        let is_worksheet = rel.rel_type.ends_with("/worksheet");
        let is_chartsheet = rel.rel_type.ends_with("/chartsheet");
        if is_chartsheet
            || rel.rel_type.ends_with("/macrosheet")
            || rel.rel_type.ends_with("/dialogsheet")
        {
            report_dropped_once(
                &mut report,
                &mut seen,
                if is_chartsheet {
                    NoticeKind::Chart
                } else {
                    NoticeKind::Macro
                },
                format!("sheet '{original}'"),
                if is_chartsheet {
                    "chart sheet was dropped"
                } else {
                    "macro or dialog sheet was dropped"
                },
            );
        } else if !is_worksheet {
            report_unknown_once(
                &mut report,
                &mut seen,
                NoticeKind::UnknownRelationship,
                format!("sheet '{original}'"),
                format!("relationship type {}", rel.rel_type),
            );
        }
        let target = if rel.external || rel.target.is_empty() {
            None
        } else {
            Some(rel.target.clone())
        };
        if is_worksheet {
            let Some(target) = target.clone() else {
                return Err(ImportError::new(format!(
                    "sheet '{original}' has no worksheet part"
                )));
            };
            if !package.has(&target) {
                return Err(ImportError::new(format!(
                    "sheet '{original}' worksheet part '{target}' is missing"
                )));
            }
            worksheet_parts.push(WorksheetPart {
                final_name,
                part_path: target.clone(),
            });
        }
    }
    if worksheet_parts.is_empty() {
        return Err(ImportError::new(
            "workbook contains no worksheet sheets Rain can import",
        ));
    }
    let worksheet_names: Vec<String> = worksheet_parts
        .iter()
        .map(|part| part.final_name.clone())
        .collect();

    let shared_path = wb_rels
        .iter()
        .find(|rel| rel.rel_type.ends_with("/sharedStrings"))
        .map(|rel| rel.target.clone())
        .or_else(|| {
            package
                .has("xl/sharedStrings.xml")
                .then(|| "xl/sharedStrings.xml".to_owned())
        });
    let styles_path = wb_rels
        .iter()
        .find(|rel| rel.rel_type.ends_with("/styles"))
        .map(|rel| rel.target.clone())
        .or_else(|| {
            package
                .has("xl/styles.xml")
                .then(|| "xl/styles.xml".to_owned())
        });
    let theme_path = wb_rels
        .iter()
        .find(|rel| rel.rel_type.ends_with("/theme"))
        .map(|rel| rel.target.clone())
        .or_else(|| {
            package
                .has("xl/theme/theme1.xml")
                .then(|| "xl/theme/theme1.xml".to_owned())
        });

    let theme = if let Some(path) = &theme_path {
        let data = package.read_required(path)?;
        let tree = parse_tree(&data, path, MAX_TREE_NODES, MAX_TREE_TEXT)?;
        inventory::check_theme(&tree, path, &mut report, &mut seen);
        ThemeColors::parse(&tree)
    } else {
        ThemeColors::default()
    };
    let styles = if let Some(path) = &styles_path {
        let data = package.read_required(path)?;
        let tree = parse_tree(&data, path, MAX_TREE_NODES, MAX_TREE_TEXT)?;
        inventory::check_styles(&tree, path, &mut report, &mut seen);
        styles::parse_styles(&tree, theme)?
    } else {
        let empty = XmlNode {
            name: "styleSheet".to_owned(),
            ..XmlNode::default()
        };
        styles::parse_styles(&empty, theme)?
    };
    let shared_strings = if let Some(path) = &shared_path {
        let data = package.read_required(path)?;
        shared::read_shared_strings(&data)?
    } else {
        Vec::new()
    };

    let first_sheet_default = worksheet_names
        .first()
        .cloned()
        .unwrap_or_else(|| "Sheet1".to_owned());
    let mut defined_names = DefinedNames::default();
    for node in workbook_tree
        .descendants()
        .filter(|node| node.tag_name() == "definedName")
    {
        let Some(name) = node.attr("name") else {
            continue;
        };
        let value = node.text().unwrap_or("").trim();
        let local_index = node
            .attr("localSheetId")
            .and_then(|value| value.trim().parse::<usize>().ok());
        if name.starts_with("_xlnm.") {
            let kind = if name.eq_ignore_ascii_case("_xlnm.Print_Area")
                || name.eq_ignore_ascii_case("_xlnm.Print_Titles")
            {
                NoticeKind::PrintSettings
            } else if name.eq_ignore_ascii_case("_xlnm._FilterDatabase") {
                NoticeKind::Filter
            } else {
                NoticeKind::UnknownContent
            };
            report_dropped_once(
                &mut report,
                &mut seen,
                kind,
                format!("defined name {name}"),
                format!("built-in defined name {name} was dropped"),
            );
            continue;
        }
        let default_sheet = local_index
            .and_then(|index| all_final_names.get(index))
            .cloned()
            .unwrap_or_else(|| first_sheet_default.clone());
        let renamed = rename_sheets_in_formula(value, &renames);
        let stripped = strip_xlfn_prefixes(&renamed);
        if has_external_reference(&stripped) {
            report_dropped_once(
                &mut report,
                &mut seen,
                NoticeKind::ExternalLink,
                format!("defined name {name}"),
                format!("defined name {name} references another workbook and was dropped"),
            );
            continue;
        }
        if let Some(range) =
            plain_range_replacement(&stripped, &default_sheet, &worksheet_names, &renames)
        {
            if let Some(index) = local_index {
                let sheet = all_final_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| default_sheet.clone());
                defined_names.local.insert(
                    (sheet.to_ascii_lowercase(), name.to_ascii_lowercase()),
                    range.clone(),
                );
                report.changed(
                    NoticeKind::NamedRange,
                    sheet,
                    format!("defined name {name} = {range} became an ordinary range"),
                );
            } else {
                defined_names
                    .global
                    .insert(name.to_ascii_lowercase(), range.clone());
                report.changed(
                    NoticeKind::NamedRange,
                    "workbook",
                    format!("defined name {name} = {range} became an ordinary range"),
                );
            }
        } else {
            report.unknown(
                NoticeKind::UnknownContent,
                "workbook",
                format!("defined name {name} is not a plain range and was not imported"),
            );
        }
    }

    let mut global_usage = FormulaUsage::default();
    let mut formula_records: Vec<FormulaRecord> = Vec::new();
    let mut sheets: Vec<Sheet> = Vec::new();
    for part in &worksheet_parts {
        let worksheet_bytes = package.read_required(&part.part_path)?;
        let parsed = sheet::parse_worksheet(&worksheet_bytes, &part.final_name)?;
        inventory::check_worksheet(&parsed.tree, &part.final_name, &mut report, &mut seen);
        for element in &parsed.unknown_elements {
            report_unknown_once(
                &mut report,
                &mut seen,
                NoticeKind::UnknownElement,
                part.final_name.clone(),
                format!("element {element}"),
            );
        }
        for attribute in &parsed.unknown_attributes {
            report_unknown_once(
                &mut report,
                &mut seen,
                NoticeKind::UnknownAttribute,
                part.final_name.clone(),
                format!("attribute {attribute}"),
            );
        }

        let sheet_rels_path = rels_path(&part.part_path);
        let folder = parent_folder(&part.part_path);
        let sheet_rels = if package.has(&sheet_rels_path) {
            let data = package.read_required(&sheet_rels_path)?;
            parse_relationships(&data, &sheet_rels_path, &folder)?
        } else {
            Vec::new()
        };
        let mut sheet_tables: Vec<TableDef> = Vec::new();
        for rel in &sheet_rels {
            handle_relationship(rel, &part.final_name, &mut report, &mut seen);
            if rel.rel_type.ends_with("/table") {
                let table_tree = if !rel.external && !rel.target.is_empty() {
                    let target = &rel.target;
                    if package.has(target) {
                        let data = package.read_required(target)?;
                        let tree = parse_tree(&data, target, MAX_TREE_NODES, MAX_TREE_TEXT)?;
                        inventory::check_table(&tree, target, &mut report, &mut seen);
                        Some(tree)
                    } else {
                        report.unknown(
                            NoticeKind::UnknownContent,
                            target.clone(),
                            "table relationship target is missing",
                        );
                        None
                    }
                } else {
                    None
                };
                if let Some(tree) = table_tree
                    && let Some(table) =
                        parse_table(&tree, &part.final_name, &mut report, &mut seen)?
                {
                    sheet_tables.push(table);
                }
            }
        }

        let mut sheet = Sheet::new(part.final_name.clone());
        apply_worksheet_metadata(
            &mut sheet,
            &parsed,
            &styles,
            &part.final_name,
            &mut report,
            &mut seen,
        )?;
        process_raw_cells(
            &mut sheet,
            &parsed.cells,
            &shared_strings,
            &styles,
            date_system,
            &part.final_name,
            &worksheet_names,
            &defined_names,
            &sheet_tables,
            &renames,
            &mut global_usage,
            &mut report,
            &mut seen,
            &mut formula_records,
        )?;
        sheets.push(sheet);
    }

    for table in &global_usage.unknown_tables {
        report_unknown_once(
            &mut report,
            &mut seen,
            NoticeKind::UnknownContent,
            "workbook",
            format!("structured reference to table '{table}' could not be expanded"),
        );
    }
    for name in &global_usage.unknown_names {
        report_unknown_once(
            &mut report,
            &mut seen,
            NoticeKind::UnknownContent,
            "workbook",
            format!("name '{name}' is not a defined range"),
        );
    }

    let mut spreadsheet = Spreadsheet::new(sheets);
    finalize_formulas(
        &mut spreadsheet,
        &mut formula_records,
        &mut report,
        date_system,
    )?;

    drain_unread_parts(&mut package, &mut report, &mut seen)?;

    Ok(ImportPlan {
        report,
        spreadsheet,
    })
}

fn parse_xml_bool(value: &str) -> bool {
    matches!(value.trim(), "1" | "true" | "TRUE" | "True")
}

fn parent_folder(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((folder, _)) => folder.to_owned(),
        None => String::new(),
    }
}

fn rels_path(part: &str) -> String {
    let (folder, file) = match part.rsplit_once('/') {
        Some((folder, file)) => (folder, file),
        None => ("", part),
    };
    if folder.is_empty() {
        format!("_rels/{file}.rels")
    } else {
        format!("{folder}/_rels/{file}.rels")
    }
}

fn parse_relationships(
    bytes: &[u8],
    part: &str,
    base_folder: &str,
) -> Result<Vec<Relationship>, ImportError> {
    let tree = parse_tree(bytes, part, 100_000, 8 * 1024 * 1024)?;
    let mut rels = Vec::new();
    for node in tree
        .descendants()
        .filter(|node| node.tag_name() == "Relationship")
    {
        let id = node.attr("Id").unwrap_or("").to_owned();
        let rel_type = node.attr("Type").unwrap_or("").to_owned();
        let raw_target = node.attr("Target").unwrap_or("");
        let external = node
            .attr("TargetMode")
            .is_some_and(|mode| mode.eq_ignore_ascii_case("External"));
        let target = if external {
            raw_target.to_owned()
        } else {
            resolve_target(base_folder, raw_target).ok_or_else(|| {
                ImportError::new(format!(
                    "{part}: invalid relationship target '{raw_target}'"
                ))
            })?
        };
        if rel_type.is_empty() || id.is_empty() {
            return Err(ImportError::new(format!(
                "{part}: relationship is missing Id or Type"
            )));
        }
        rels.push(Relationship {
            id,
            rel_type,
            target,
            external,
        });
    }
    Ok(rels)
}

fn handle_relationship(
    rel: &Relationship,
    location: &str,
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
) {
    let kind = rel.rel_type.rsplit('/').next().unwrap_or("");
    match kind {
        "officeDocument"
        | "worksheet"
        | "sharedStrings"
        | "styles"
        | "theme"
        | "calcChain"
        | "table"
        | "hyperlinks"
        | "hyperlink"
        | "core-properties"
        | "extended-properties"
        | "custom-properties"
        | "metadata"
        | "customXml"
        | "image" => {}
        "chartsheet" | "chart" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Chart,
                location,
                format!(
                    "chart relationship {} ({}) was dropped",
                    rel.target, rel.rel_type
                ),
            );
        }
        "vbaProject" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Macro,
                location,
                format!("macro project {} was dropped", rel.target),
            );
        }
        "externalLink" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::ExternalLink,
                location,
                format!("external workbook link {} was dropped", rel.target),
            );
        }
        "pivotTable" | "pivotCacheDefinition" | "pivotCacheRecords" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::PivotTable,
                location,
                format!("pivot table part {} was dropped", rel.target),
            );
        }
        "comments" | "threadedComment" | "threadedComments" | "commentsExtensible" | "person" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Comment,
                location,
                format!("comments part {} was dropped", rel.target),
            );
        }
        "drawing" | "vmlDrawing" | "picture" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Image,
                location,
                format!("drawing or image part {} was dropped", rel.target),
            );
        }
        "printerSettings" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::PrintSettings,
                location,
                "printer settings were dropped",
            );
        }
        "queryTable" | "connections" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::ExternalLink,
                location,
                "external data connection was dropped",
            );
        }
        "macrosheet" | "dialogsheet" => {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Macro,
                location,
                "macro or dialog sheet was dropped",
            );
        }
        _ => {
            report_unknown_once(
                report,
                seen,
                NoticeKind::UnknownRelationship,
                location,
                format!("relationship type {} ({})", rel.rel_type, rel.target),
            );
        }
    }
}

pub(crate) fn report_changed_once(
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
    kind: NoticeKind,
    location: impl Into<String>,
    detail: impl Into<String>,
) {
    let location = location.into();
    let detail = detail.into();
    let key = format!("changed|{kind}|{location}|{detail}");
    if seen.insert(key) {
        report.changed(kind, location, detail);
    }
}

pub(crate) fn report_dropped_once(
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
    kind: NoticeKind,
    location: impl Into<String>,
    detail: impl Into<String>,
) {
    let location = location.into();
    let detail = detail.into();
    let key = format!("dropped|{kind}|{location}|{detail}");
    if seen.insert(key) {
        report.dropped(kind, location, detail);
    }
}

pub(crate) fn report_unknown_once(
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
    kind: NoticeKind,
    location: impl Into<String>,
    detail: impl Into<String>,
) {
    let location = location.into();
    let detail = detail.into();
    let key = format!("unknown|{kind}|{location}|{detail}");
    if seen.insert(key) {
        report.unknown(kind, location, detail);
    }
}

fn parse_table(
    tree: &XmlNode,
    sheet_name: &str,
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
) -> Result<Option<TableDef>, ImportError> {
    let display_name = tree
        .attr("displayName")
        .or_else(|| tree.attr("name"))
        .unwrap_or("Table");
    let name = tree.attr("name").unwrap_or(display_name).to_owned();
    let display_name = display_name.to_owned();
    let Some(reference) = tree.attr("ref") else {
        report.unknown(
            NoticeKind::UnknownContent,
            sheet_name.to_owned(),
            format!("table {name} is missing its range"),
        );
        return Ok(None);
    };
    let Some((first_row, first_column, last_row, last_column)) = parse_range(reference) else {
        report.unknown(
            NoticeKind::UnknownContent,
            sheet_name.to_owned(),
            format!("table {name} has an invalid range '{reference}'"),
        );
        return Ok(None);
    };
    if first_row == 0
        || first_column == 0
        || last_row > MAX_ROWS
        || last_column > MAX_COLUMNS
        || first_row > last_row
        || first_column > last_column
    {
        return Err(ImportError::new(format!(
            "table {name} range '{reference}' is outside spreadsheet limits"
        )));
    }
    let header_rows = tree
        .attr("headerRowCount")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(1);
    let totals_rows = tree
        .attr("totalsRowCount")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    let mut columns = Vec::new();
    if let Some(columns_node) = tree.child("tableColumns") {
        for column in columns_node.children_named("tableColumn") {
            if let Some(name) = column.attr("name") {
                columns.push(name.to_owned());
            }
        }
    }
    let table_def = TableDef {
        name: name.clone(),
        sheet: sheet_name.to_owned(),
        first_row,
        first_column,
        last_row,
        last_column,
        header_rows,
        totals_rows,
        columns,
    };
    if display_name != name {
        report_dropped_once(
            report,
            seen,
            NoticeKind::TableStyle,
            sheet_name.to_owned(),
            format!("table alias {display_name} was dropped; references to {name} were kept"),
        );
    }
    report_changed_once(
        report,
        seen,
        NoticeKind::TableReference,
        sheet_name.to_owned(),
        format!("table {name} on {reference} was turned into ordinary ranges"),
    );
    if tree.child("tableStyleInfo").is_some() {
        report_dropped_once(
            report,
            seen,
            NoticeKind::TableStyle,
            sheet_name.to_owned(),
            format!("table style on {name} was not imported"),
        );
    }
    if tree
        .descendants()
        .any(|node| node.tag_name() == "autoFilter")
    {
        report_dropped_once(
            report,
            seen,
            NoticeKind::Filter,
            sheet_name.to_owned(),
            format!("table filter on {name} ({reference}) was dropped"),
        );
    }
    if tree
        .descendants()
        .any(|node| node.tag_name() == "calculatedColumnFormula")
    {
        report_dropped_once(
            report,
            seen,
            NoticeKind::TableStyle,
            sheet_name.to_owned(),
            format!("table {name} calculated column metadata was dropped; formulas stay in cells"),
        );
    }
    Ok(Some(table_def))
}

fn apply_worksheet_metadata(
    sheet: &mut Sheet,
    parsed: &ParsedWorksheet,
    styles: &Styles,
    sheet_name: &str,
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
) -> Result<(), ImportError> {
    let tree = &parsed.tree;
    let mut rule_count = 0usize;

    if let Some(sheet_views) = tree.child("sheetViews") {
        for view in sheet_views.children_named("sheetView") {
            if !view.bool_attr("showGridLines", true) {
                report_changed_once(
                    report,
                    seen,
                    NoticeKind::Gridlines,
                    sheet_name.to_owned(),
                    "hidden gridlines are shown",
                );
            }
            if let Some(pane) = view.child("pane") {
                let state = pane.attr("state").unwrap_or("");
                if state == "frozen" || state == "frozenSplit" {
                    let columns = parse_split(pane.attr("xSplit")).min(MAX_COLUMNS);
                    let rows = parse_split(pane.attr("ySplit")).min(MAX_ROWS);
                    sheet.frozen = FrozenPanes { rows, columns };
                } else if state == "split" {
                    report_changed_once(
                        report,
                        seen,
                        NoticeKind::SplitPanes,
                        sheet_name.to_owned(),
                        "split panes were not kept",
                    );
                }
            }
        }
    }
    if tree.child("sheetProtection").is_some() {
        report_dropped_once(
            report,
            seen,
            NoticeKind::Protection,
            sheet_name.to_owned(),
            "sheet protection was dropped",
        );
    }
    if tree.child("protectedRanges").is_some() {
        report_dropped_once(
            report,
            seen,
            NoticeKind::Protection,
            sheet_name.to_owned(),
            "protected ranges were dropped",
        );
    }
    if let Some(merges) = tree.child("mergeCells") {
        for merge in merges.children_named("mergeCell") {
            if let Some(reference) = merge.attr("ref") {
                let rendered = match parse_range(reference) {
                    Some((r1, c1, r2, c2)) => {
                        let start = CellRef::new(r1, c1);
                        let end = CellRef::new(r2, c2);
                        if start == end {
                            start.to_a1()
                        } else {
                            format!("{}:{}", start.to_a1(), end.to_a1())
                        }
                    }
                    None => reference.to_owned(),
                };
                report.changed(
                    NoticeKind::MergedCells,
                    format!("{sheet_name}!{rendered}"),
                    format!("merged cells {rendered} were split apart"),
                );
            }
        }
    }
    for cf in tree.children_named("conditionalFormatting") {
        report_dropped_once(
            report,
            seen,
            NoticeKind::ConditionalFormatting,
            sheet_name.to_owned(),
            format!(
                "conditional formatting on {} was dropped",
                cf.attr("sqref").unwrap_or("range")
            ),
        );
    }
    for dv in tree.children_named("dataValidations") {
        for validation in dv.children_named("dataValidation") {
            report_dropped_once(
                report,
                seen,
                NoticeKind::DataValidation,
                sheet_name.to_owned(),
                format!(
                    "data validation on {} was dropped",
                    validation.attr("sqref").unwrap_or("range")
                ),
            );
        }
    }
    if let Some(filter) = tree.child("autoFilter") {
        report_dropped_once(
            report,
            seen,
            NoticeKind::Filter,
            sheet_name.to_owned(),
            format!(
                "auto filter on {} was dropped",
                filter.attr("ref").unwrap_or("range")
            ),
        );
    }
    if let Some(hyperlinks) = tree.child("hyperlinks") {
        for link in hyperlinks.children_named("hyperlink") {
            if let Some(reference) = link.attr("ref") {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::Hyperlink,
                    format!("{sheet_name}!{reference}"),
                    "cell hyperlink was dropped",
                );
            }
        }
    }
    for tag in [
        "pageMargins",
        "pageSetup",
        "printOptions",
        "headerFooter",
        "rowBreaks",
        "colBreaks",
    ] {
        if tree.child(tag).is_some() {
            report_dropped_once(
                report,
                seen,
                NoticeKind::PrintSettings,
                sheet_name.to_owned(),
                format!("print setting <{tag}> was dropped"),
            );
        }
    }
    for tag in [
        "drawing",
        "legacyDrawing",
        "legacyDrawingHF",
        "picture",
        "oleObjects",
        "controls",
    ] {
        if tree.child(tag).is_some() {
            report_dropped_once(
                report,
                seen,
                NoticeKind::Image,
                sheet_name.to_owned(),
                format!("worksheet object <{tag}> was dropped"),
            );
        }
    }
    if let Some(ext_list) = tree.child("extLst") {
        for ext in ext_list.children_named("ext") {
            let uri = ext.attr("uri").unwrap_or("unknown extension");
            let has_cf = ext.descendants().any(|node| {
                let name = node.tag_name().to_ascii_lowercase();
                name.contains("conditionalformat") || name == "cfrule"
            });
            let has_dv = ext.descendants().any(|node| {
                let name = node.tag_name().to_ascii_lowercase();
                name.contains("datavalidation")
            });
            if has_cf {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::ConditionalFormatting,
                    sheet_name.to_owned(),
                    "conditional formatting extension was dropped",
                );
            }
            if has_dv {
                report_dropped_once(
                    report,
                    seen,
                    NoticeKind::DataValidation,
                    sheet_name.to_owned(),
                    "data validation extension was dropped",
                );
            }
            if !has_cf && !has_dv {
                report_unknown_once(
                    report,
                    seen,
                    NoticeKind::UnknownExtension,
                    sheet_name.to_owned(),
                    format!("extension {uri} was not understood"),
                );
            }
        }
    }

    if let Some(cols) = tree.child("cols") {
        let mut col_work = 0usize;
        for col in cols.children_named("col") {
            let min = col
                .attr("min")
                .and_then(|value| value.trim().parse::<u32>().ok())
                .unwrap_or(0);
            let max = col
                .attr("max")
                .and_then(|value| value.trim().parse::<u32>().ok())
                .unwrap_or(0);
            if min == 0 || max == 0 || min > max || max > MAX_COLUMNS {
                return Err(ImportError::new(format!(
                    "worksheet {sheet_name}: invalid column definition {min}..{max}"
                )));
            }
            let hidden = col.bool_attr("hidden", false);
            if hidden {
                report.changed(
                    NoticeKind::HiddenColumns,
                    sheet_name.to_owned(),
                    format!("hidden columns {min}-{max} were made visible"),
                );
            }
            let custom_width = col.bool_attr("customWidth", false);
            let width = col
                .attr("width")
                .and_then(|value| value.trim().parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 0.0);
            if custom_width
                && let Some(width) = width
                && width > 0.0
            {
                let span = (max - min + 1) as usize;
                col_work += span;
                if col_work > 1_000_000 {
                    return Err(ImportError::new(format!(
                        "worksheet {sheet_name}: too many column width definitions"
                    )));
                }
                let pixels = (width * 9.0).round().clamp(1.0, f64::from(u32::MAX)) as u32;
                for column in min..=max {
                    sheet.column_widths.insert(column, pixels);
                }
            }
            let style_id = col
                .attr("style")
                .and_then(|value| value.trim().parse::<i32>().ok())
                .unwrap_or(0);
            if style_id != 0 {
                let target = FormatRange::Columns { from: min, to: max };
                let format = styles.build_format(
                    style_id,
                    report,
                    seen,
                    &format!("{sheet_name}!{}:{}", column_letter(min), column_letter(max)),
                );
                push_format_rule(sheet, target, format, &mut rule_count, sheet_name)?;
            }
        }
    }

    let mut hidden_rows: BTreeSet<u32> = BTreeSet::new();
    let mut custom_height_seen = false;
    let mut row_rules: BTreeMap<i32, (u32, u32)> = BTreeMap::new();
    for row in &parsed.rows {
        if row.hidden {
            hidden_rows.insert(row.row);
        }
        if row.has_custom_height {
            custom_height_seen = true;
        }
        if row.custom_format && row.style != 0 {
            let entry = row_rules.entry(row.style).or_insert((row.row, row.row));
            if row.row <= entry.1.saturating_add(1) {
                entry.1 = entry.1.max(row.row);
            } else {
                let format = styles.build_format(
                    row.style,
                    report,
                    seen,
                    &format!("{sheet_name}!rows {}:{}", entry.0, entry.1),
                );
                push_format_rule(
                    sheet,
                    FormatRange::Rows {
                        from: entry.0,
                        to: entry.1,
                    },
                    format,
                    &mut rule_count,
                    sheet_name,
                )?;
                *entry = (row.row, row.row);
            }
        }
    }
    for (style_id, (from, to)) in row_rules {
        let format = styles.build_format(
            style_id,
            report,
            seen,
            &format!("{sheet_name}!rows {from}:{to}"),
        );
        push_format_rule(
            sheet,
            FormatRange::Rows { from, to },
            format,
            &mut rule_count,
            sheet_name,
        )?;
    }
    if custom_height_seen {
        report_dropped_once(
            report,
            seen,
            NoticeKind::Style,
            sheet_name.to_owned(),
            "custom row heights are not kept",
        );
    }
    if !hidden_rows.is_empty() {
        let mut run_start: Option<u32> = None;
        let mut previous = 0u32;
        for row in hidden_rows {
            match run_start {
                Some(_) if row == previous.saturating_add(1) => previous = row,
                Some(start) => {
                    report.changed(
                        NoticeKind::HiddenRows,
                        sheet_name.to_owned(),
                        format!("hidden rows {start}-{previous} were made visible"),
                    );
                    run_start = Some(row);
                    previous = row;
                }
                None => {
                    run_start = Some(row);
                    previous = row;
                }
            }
        }
        if let Some(start) = run_start {
            report.changed(
                NoticeKind::HiddenRows,
                sheet_name.to_owned(),
                format!("hidden rows {start}-{previous} were made visible"),
            );
        }
    }

    let mut style_map: BTreeMap<u32, BTreeMap<u32, i32>> = BTreeMap::new();
    for raw in &parsed.cells {
        if raw.style != 0 {
            style_map
                .entry(raw.cell.row)
                .or_default()
                .insert(raw.cell.column, raw.style);
        }
    }
    let mut rectangles: BTreeMap<(u32, u32, i32), Vec<(u32, u32)>> = BTreeMap::new();
    for (row, columns) in style_map {
        let mut iter = columns.into_iter().peekable();
        while let Some((column, style)) = iter.next() {
            let start = column;
            let mut end = column;
            while let Some((next_col, next_style)) = iter.peek().copied() {
                if next_col == end.saturating_add(1) && next_style == style {
                    end = next_col;
                    iter.next();
                } else {
                    break;
                }
            }
            let key = (start, end, style);
            let spans = rectangles.entry(key).or_default();
            if let Some(last) = spans.last_mut()
                && last.1.saturating_add(1) >= row
            {
                last.1 = last.1.max(row);
            } else {
                spans.push((row, row));
            }
        }
    }
    for ((start_col, end_col, style_id), spans) in rectangles {
        for (row_start, row_end) in spans {
            let start = CellRef::new(row_start, start_col);
            let end = CellRef::new(row_end, end_col);
            let target_range = CellRange::new(start, end).map_err(|message| {
                ImportError::new(format!("worksheet {sheet_name}: {message}"))
            })?;
            let format = styles.build_format(
                style_id,
                report,
                seen,
                &format!("{sheet_name}!{target_range}"),
            );
            push_format_rule(
                sheet,
                FormatRange::Cells(target_range),
                format,
                &mut rule_count,
                sheet_name,
            )?;
        }
    }
    Ok(())
}

fn parse_split(value: Option<&str>) -> u32 {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .map_or(0, |value| {
            value.round().clamp(0.0, f64::from(MAX_ROWS)) as u32
        })
}

fn column_letter(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        letters.push((b'A' + rem as u8) as char);
        column = (column - 1) / 26;
    }
    letters.iter().rev().collect()
}

fn push_format_rule(
    sheet: &mut Sheet,
    target: FormatRange,
    format: CellFormat,
    count: &mut usize,
    sheet_name: &str,
) -> Result<(), ImportError> {
    if format.is_empty() {
        return Ok(());
    }
    *count += 1;
    if *count > MAX_IMPORT_FORMAT_RULES {
        return Err(ImportError::new(format!(
            "worksheet {sheet_name} has more than {MAX_IMPORT_FORMAT_RULES} format rules"
        )));
    }
    sheet.formats.push(FormatRule { target, format });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_raw_cells(
    sheet: &mut Sheet,
    raw_cells: &[RawCell],
    shared_strings: &[SharedString],
    styles: &Styles,
    date_system: DateSystem,
    sheet_name: &str,
    worksheet_names: &[String],
    defined_names: &DefinedNames,
    tables: &[TableDef],
    renames: &[(String, String)],
    usage: &mut FormulaUsage,
    report: &mut ImportReport,
    _seen: &mut HashSet<String>,
    formula_records: &mut Vec<FormulaRecord>,
) -> Result<(), ImportError> {
    let mut shared_anchors: HashMap<String, (CellRef, String)> = HashMap::new();
    for raw in raw_cells {
        let Some(formula) = &raw.formula else {
            continue;
        };
        if formula.kind.as_deref() != Some("shared") {
            continue;
        }
        let si = formula.shared_index.as_ref().ok_or_else(|| {
            ImportError::new(format!(
                "worksheet {sheet_name}: shared formula at {} has no si",
                raw.cell
            ))
        })?;
        if let Some(text) = &formula.text
            && !text.is_empty()
        {
            if let Some(existing) = shared_anchors.get(si) {
                if existing.1 != *text {
                    return Err(ImportError::new(format!(
                        "worksheet {sheet_name}: duplicate shared formula anchor si={si}"
                    )));
                }
            } else {
                shared_anchors.insert(si.clone(), (raw.cell, text.clone()));
            }
        }
    }

    let mut text_bytes = 0usize;
    for raw in raw_cells {
        let format_kind = styles.format_kind(raw.style);
        let date_format = format_kind == FormatKind::Date;
        let mut formula_info: Option<(String, Option<String>)> = None;
        if let Some(formula) = &raw.formula {
            let kind = formula.kind.as_deref().unwrap_or("normal");
            match kind {
                "shared" => {
                    let si = formula.shared_index.as_ref().ok_or_else(|| {
                        ImportError::new(format!(
                            "worksheet {sheet_name}: shared formula at {} has no si",
                            raw.cell
                        ))
                    })?;
                    let body = if let Some(text) = &formula.text
                        && !text.is_empty()
                    {
                        text.clone()
                    } else {
                        let Some((anchor_cell, anchor_text)) = shared_anchors.get(si) else {
                            return Err(ImportError::new(format!(
                                "worksheet {sheet_name}: shared formula si={si} at {} has no anchor",
                                raw.cell
                            )));
                        };
                        shift_shared_formula(anchor_text, *anchor_cell, raw.cell)
                    };
                    formula_info = Some((body, None));
                }
                "array" => {
                    let body = formula.text.clone().unwrap_or_default();
                    formula_info = Some((body, Some("array formula is not supported".to_owned())));
                    let range = formula
                        .reference
                        .as_deref()
                        .map_or_else(|| raw.cell.to_a1(), str::to_owned);
                    report.changed(
                        NoticeKind::ArrayFormula,
                        format!("{sheet_name}!{range}"),
                        format!(
                            "array formula at {} was kept with its saved result",
                            raw.cell
                        ),
                    );
                }
                "dataTable" => {
                    let body = formula
                        .text
                        .clone()
                        .filter(|text| !text.is_empty())
                        .unwrap_or_else(|| "TABLE()".to_owned());
                    formula_info =
                        Some((body, Some("data table formula is not supported".to_owned())));
                }
                _ => {
                    if let Some(text) = &formula.text
                        && !text.trim().is_empty()
                    {
                        formula_info = Some((text.clone(), None));
                    }
                }
            }
        }

        if let Some((raw_body, mut keep_reason)) = formula_info {
            let body = raw_body.strip_prefix('=').unwrap_or(&raw_body);
            let renamed = rename_sheets_in_formula(body, renames);
            let stripped = strip_xlfn_prefixes(&renamed);
            let mut local_usage = FormulaUsage::default();
            let expanded = expand_names_and_tables(
                &stripped,
                sheet_name,
                raw.cell,
                worksheet_names,
                defined_names,
                tables,
                &mut local_usage,
            );
            usage.named_ranges.extend(local_usage.named_ranges);
            usage.tables.extend(local_usage.tables);
            usage
                .unknown_tables
                .extend(local_usage.unknown_tables.iter().cloned());
            usage
                .unknown_names
                .extend(local_usage.unknown_names.iter().cloned());
            if keep_reason.is_none() {
                if has_external_reference(&stripped) {
                    keep_reason = Some("external workbook reference is not supported".to_owned());
                } else if !local_usage.unknown_tables.is_empty() {
                    keep_reason = Some("unknown table reference".to_owned());
                } else if !local_usage.unknown_names.is_empty() {
                    keep_reason = Some(format!(
                        "unknown name {}",
                        local_usage
                            .unknown_names
                            .iter()
                            .next()
                            .cloned()
                            .unwrap_or_default()
                    ));
                } else if let Some(function) = called_functions(&expanded)
                    .into_iter()
                    .find(|name| get_default_language().functions.lookup(name).is_none())
                {
                    keep_reason = Some(format!("unsupported function {function}"));
                } else if formula_does_not_parse(&expanded, sheet_name, raw.cell, worksheet_names) {
                    keep_reason = Some("formula cannot be parsed".to_owned());
                }
            }
            let formula_text = format!("={expanded}");
            if keep_reason.is_none()
                && !imported_formula_supported(worksheet_names, sheet_name, raw.cell, &formula_text)
            {
                keep_reason = Some("formula is outside Rain's calculation limits".to_owned());
            }
            if let Some(reason) = keep_reason {
                let cached = parse_cached_value(raw, shared_strings)?;
                let saved = cached.as_ref().map(describe_cached);
                if let Some(cached) = &cached {
                    let literal = literal_for_cached(cached, date_format, date_system);
                    sheet.cells.insert(raw.cell, literal);
                } else {
                    sheet.cells.remove(&raw.cell);
                }
                sheet.kept_values.insert(raw.cell, formula_text.clone());
                report.kept_values.push(KeptValueInfo {
                    sheet: sheet_name.to_owned(),
                    cell: raw.cell,
                    formula: formula_text,
                    saved,
                    reason,
                });
            } else {
                let cached = parse_cached_value(raw, shared_strings)?;
                sheet
                    .cells
                    .insert(raw.cell, CellValue::Formula(formula_text.clone()));
                formula_records.push(FormulaRecord {
                    sheet: sheet_name.to_owned(),
                    cell: raw.cell,
                    formula: formula_text,
                    cached,
                    date_format,
                });
            }
            continue;
        }

        // Literal cell (or a placeholder cell covered by an array formula).
        let Some(value) = literal_cell_value(
            raw,
            shared_strings,
            format_kind,
            date_system,
            sheet_name,
            report,
            &mut text_bytes,
        )?
        else {
            continue;
        };
        if let CellValue::Text(text) = &value
            && text.is_empty()
            && raw.value.is_none()
            && raw.inline_text.is_none()
        {
            continue;
        }
        text_bytes = text_bytes.saturating_add(match &value {
            CellValue::Text(text) => text.len(),
            _ => 0,
        });
        if text_bytes > MAX_IMPORT_TEXT_BYTES {
            return Err(ImportError::new(
                "imported cell text exceeds the import memory limit",
            ));
        }
        if let CellValue::Text(text) = &value
            && text.chars().count() > CELL_TEXT_LIMIT
        {
            return Err(ImportError::new(format!(
                "cell {sheet_name}!{} exceeds {CELL_TEXT_LIMIT} characters",
                raw.cell
            )));
        }
        sheet.cells.insert(raw.cell, value);
    }
    Ok(())
}

fn parse_cached_value(
    raw: &RawCell,
    shared_strings: &[SharedString],
) -> Result<Option<CachedValue>, ImportError> {
    let cell_type = raw.cell_type.as_deref().unwrap_or("n");
    match cell_type {
        "str" => Ok(raw
            .value
            .as_deref()
            .map(|text| CachedValue::Text(decode_xlsx_escapes(text)))),
        "b" => Ok(raw
            .value
            .as_deref()
            .map(|text| CachedValue::Bool(matches!(text.trim(), "1" | "true" | "TRUE" | "True")))),
        "e" => Ok(raw
            .value
            .as_deref()
            .map(|text| CachedValue::Error(text.trim().to_owned()))),
        "s" => {
            let Some(text) = raw.value.as_deref() else {
                return Ok(None);
            };
            let index = text
                .trim()
                .parse::<usize>()
                .map_err(|_| ImportError::new(format!("invalid shared string index '{text}'")))?;
            let string = shared_strings.get(index).ok_or_else(|| {
                ImportError::new(format!("shared string index {index} is out of range"))
            })?;
            Ok(Some(CachedValue::Text(string.text.clone())))
        }
        "inlineStr" => Ok(raw
            .inline_text
            .as_deref()
            .map(|text| CachedValue::Text(decode_xlsx_escapes(text)))),
        "d" => Ok(raw
            .value
            .as_deref()
            .map(|text| CachedValue::Text(text.trim().to_owned()))),
        _ => {
            let Some(text) = raw.value.as_deref() else {
                return Ok(None);
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let number = trimmed
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(|| {
                    ImportError::new(format!("invalid number '{text}' in cached cell value"))
                })?;
            Ok(Some(CachedValue::Number(number)))
        }
    }
}

fn literal_cell_value(
    raw: &RawCell,
    shared_strings: &[SharedString],
    format_kind: FormatKind,
    date_system: DateSystem,
    sheet_name: &str,
    report: &mut ImportReport,
    text_bytes: &mut usize,
) -> Result<Option<CellValue>, ImportError> {
    let location = format!("{sheet_name}!{}", raw.cell);
    let cell_type = raw.cell_type.as_deref().unwrap_or("n");
    match cell_type {
        "s" => {
            let text = raw.value.as_deref().unwrap_or("0");
            let index = text.trim().parse::<usize>().map_err(|_| {
                ImportError::new(format!(
                    "worksheet {sheet_name}: invalid shared string index '{text}'"
                ))
            })?;
            let string = shared_strings.get(index).ok_or_else(|| {
                ImportError::new(format!(
                    "worksheet {sheet_name}: shared string index {index} is out of range"
                ))
            })?;
            if string.rich {
                report.changed(
                    NoticeKind::RichText,
                    location,
                    "rich text inside the cell was flattened to plain text",
                );
            }
            *text_bytes = text_bytes.saturating_add(string.text.len());
            if string.text.chars().count() > CELL_TEXT_LIMIT {
                return Err(ImportError::new(format!(
                    "cell {sheet_name}!{} exceeds {CELL_TEXT_LIMIT} characters",
                    raw.cell
                )));
            }
            Ok(Some(CellValue::Text(string.text.clone())))
        }
        "inlineStr" => {
            if raw.inline_rich {
                report.changed(
                    NoticeKind::RichText,
                    location,
                    "rich text inside the cell was flattened to plain text",
                );
            }
            let text = decode_xlsx_escapes(raw.inline_text.as_deref().unwrap_or(""));
            if text.chars().count() > CELL_TEXT_LIMIT {
                return Err(ImportError::new(format!(
                    "cell {sheet_name}!{} exceeds {CELL_TEXT_LIMIT} characters",
                    raw.cell
                )));
            }
            Ok(Some(CellValue::Text(text)))
        }
        "str" => {
            let text = decode_xlsx_escapes(raw.value.as_deref().unwrap_or(""));
            Ok(Some(CellValue::Text(text)))
        }
        "b" => {
            let Some(text) = raw.value.as_deref() else {
                return Ok(None);
            };
            Ok(Some(CellValue::Bool(matches!(
                text.trim(),
                "1" | "true" | "TRUE" | "True"
            ))))
        }
        "e" => {
            let Some(text) = raw.value.as_deref() else {
                return Ok(None);
            };
            report.note("Error cell values are stored as text");
            Ok(Some(CellValue::Text(text.trim().to_owned())))
        }
        "d" => {
            let Some(text) = raw.value.as_deref() else {
                return Ok(None);
            };
            if let Some(date) = SpreadsheetDate::parse(text.trim()) {
                Ok(Some(CellValue::Date(date)))
            } else {
                report.unknown(
                    NoticeKind::UnknownContent,
                    location,
                    format!("date cell value '{text}' could not be read"),
                );
                Ok(Some(CellValue::Text(text.trim().to_owned())))
            }
        }
        _ => {
            if cell_type != "n" {
                report.unknown(
                    NoticeKind::UnknownContent,
                    location.clone(),
                    format!("cell type '{cell_type}' was not understood; value stored as text"),
                );
                return Ok(raw
                    .value
                    .as_deref()
                    .map(|text| CellValue::Text(text.to_owned())));
            }
            let Some(text) = raw.value.as_deref() else {
                return Ok(None);
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let number = trimmed
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(|| {
                    ImportError::new(format!(
                        "worksheet {sheet_name}: invalid number '{text}' at {}",
                        raw.cell
                    ))
                })?;
            match format_kind {
                FormatKind::Date => {
                    if let Some(date) = date_from_serial(number, date_system) {
                        Ok(Some(CellValue::Date(date)))
                    } else {
                        report.changed(
                            NoticeKind::TimeOrDuration,
                            location,
                            format!(
                                "date serial {} cannot be represented as a date and is stored as a number",
                                crate::spreadsheet::format_number(number)
                            ),
                        );
                        Ok(Some(CellValue::Number(number)))
                    }
                }
                FormatKind::Time => {
                    report.changed(
                        NoticeKind::TimeOrDuration,
                        location,
                        "time-only value cannot be represented as a date and is stored as a number with its time format",
                    );
                    Ok(Some(CellValue::Number(number)))
                }
                FormatKind::Duration => {
                    report.changed(
                        NoticeKind::TimeOrDuration,
                        location,
                        "duration cannot be represented as a date and is stored as a number with its elapsed-time format",
                    );
                    Ok(Some(CellValue::Number(number)))
                }
                _ => Ok(Some(CellValue::Number(number))),
            }
        }
    }
}

fn formula_does_not_parse(
    body: &str,
    sheet_name: &str,
    cell: CellRef,
    worksheet_names: &[String],
) -> bool {
    let mut parser = new_parser_english(worksheet_names.to_vec(), Vec::new(), HashMap::new());
    let context = CellReferenceRC {
        sheet: sheet_name.to_owned(),
        row: cell.row as i32,
        column: cell.column as i32,
    };
    matches!(parser.parse(body, &context), Node::ParseErrorKind(_))
}

fn finalize_formulas(
    spreadsheet: &mut Spreadsheet,
    formula_records: &mut Vec<FormulaRecord>,
    report: &mut ImportReport,
    date_system: DateSystem,
) -> Result<(), ImportError> {
    for _pass in 0..5 {
        let snapshot = calculate_all(Arc::new(spreadsheet.clone()), Duration::from_secs(5))?;
        let mut converted = false;
        let mut remaining = Vec::new();
        for record in formula_records.drain(..) {
            let result = snapshot.get(&(record.sheet.clone(), record.cell));
            let unsupported = result.is_some_and(result_is_unsupported);
            if unsupported {
                converted = true;
                if let Some(sheet) = spreadsheet
                    .sheets
                    .iter_mut()
                    .find(|sheet| sheet.name == record.sheet)
                {
                    if let Some(cached) = &record.cached {
                        let literal = literal_for_cached(cached, record.date_format, date_system);
                        sheet.cells.insert(record.cell, literal);
                    } else {
                        sheet.cells.remove(&record.cell);
                    }
                    sheet
                        .kept_values
                        .insert(record.cell, record.formula.clone());
                    report.kept_values.push(KeptValueInfo {
                        sheet: record.sheet.clone(),
                        cell: record.cell,
                        formula: record.formula.clone(),
                        saved: record.cached.as_ref().map(describe_cached),
                        reason: "formula is not supported by the calculation engine".to_owned(),
                    });
                }
            } else {
                remaining.push(record);
            }
        }
        *formula_records = remaining;
        if !converted {
            for record in formula_records.iter() {
                if imported_formula_volatile(&record.formula) {
                    continue;
                }
                let Some(cached) = &record.cached else {
                    continue;
                };
                let Some(result) = snapshot.get(&(record.sheet.clone(), record.cell)) else {
                    continue;
                };
                if let Some(difference) = compare_result(record, cached, result, date_system) {
                    report.result_differences.push(difference);
                }
            }
            return Ok(());
        }
    }
    Err(ImportError::new(
        "import refused: formula recalculation did not settle",
    ))
}

fn calculate_all(
    spreadsheet: Arc<Spreadsheet>,
    timeout: Duration,
) -> Result<HashMap<(String, CellRef), EngineResult>, ImportError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_spreadsheet = Arc::clone(&spreadsheet);
    std::thread::Builder::new()
        .name("rain-import-calc".to_owned())
        .stack_size(128 * 1024 * 1024)
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let engine = Engine::new(Arc::clone(&worker_spreadsheet), "UTC")
                    .map_err(|error| error.message())?;
                let mut results = HashMap::new();
                for (index, sheet) in worker_spreadsheet.sheets.iter().enumerate() {
                    for (cell, value) in &sheet.cells {
                        if !matches!(value, CellValue::Formula(_))
                            || sheet.kept_values.contains_key(cell)
                        {
                            continue;
                        }
                        if let Some(result) = engine.result_at(index as u32, *cell)? {
                            results.insert((sheet.name.clone(), *cell), result);
                        }
                    }
                }
                Ok::<_, String>(results)
            }));
            let outcome = match outcome {
                Ok(result) => result,
                Err(payload) => Err(format!(
                    "formula engine panicked: {}",
                    super::panic_message(&*payload)
                )),
            };
            let _ = tx.send(outcome);
        })
        .map_err(|error| {
            ImportError::new(format!(
                "could not start calculation worker for import: {error}"
            ))
        })?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(results)) => Ok(results),
        Ok(Err(message)) => Err(ImportError::new(format!(
            "cannot calculate imported formulas: {message}"
        ))),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ImportError::new(
            "import refused: spreadsheet took too long to calculate",
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(ImportError::new(
            "import refused: calculation worker stopped unexpectedly",
        )),
    }
}

fn result_is_unsupported(result: &EngineResult) -> bool {
    if result.value_type != CellValueType::Error {
        return false;
    }
    let error = result
        .error
        .as_deref()
        .unwrap_or(result.displayed.as_str())
        .trim()
        .to_ascii_uppercase();
    matches!(error.as_str(), "#NAME?" | "#N/IMPL!" | "#ERROR!")
}

fn compare_result(
    record: &FormulaRecord,
    cached: &CachedValue,
    result: &EngineResult,
    date_system: DateSystem,
) -> Option<ResultDifference> {
    let calculated = describe_result(result);
    let differs = match cached {
        CachedValue::Number(saved) => {
            if result.error.is_some() {
                true
            } else {
                match result.value {
                    CellValue::Number(computed) => {
                        let saved = if date_system == DateSystem::Excel1904 && record.date_format {
                            *saved + 1462.0
                        } else {
                            *saved
                        };
                        !approx_equal(saved, computed)
                    }
                    _ => true,
                }
            }
        }
        CachedValue::Text(saved) => {
            if result.error.is_some() {
                true
            } else {
                match &result.value {
                    CellValue::Text(text) => text != saved,
                    _ => true,
                }
            }
        }
        CachedValue::Bool(saved) => {
            if result.error.is_some() {
                true
            } else {
                match result.value {
                    CellValue::Bool(value) => value != *saved,
                    _ => true,
                }
            }
        }
        CachedValue::Error(saved) => {
            if result.value_type != CellValueType::Error {
                true
            } else {
                let computed = result
                    .error
                    .clone()
                    .unwrap_or_else(|| result.displayed.clone());
                normalize_error(&computed) != normalize_error(saved)
            }
        }
    };
    if differs {
        Some(ResultDifference {
            sheet: record.sheet.clone(),
            cell: record.cell,
            formula: record.formula.clone(),
            saved: describe_cached(cached),
            calculated,
        })
    } else {
        None
    }
}

fn describe_result(result: &EngineResult) -> String {
    if let Some(error) = &result.error {
        return error.clone();
    }
    match &result.value {
        CellValue::Text(text) => text.clone(),
        CellValue::Number(number) => crate::spreadsheet::format_number(*number),
        CellValue::Bool(true) => "TRUE".to_owned(),
        CellValue::Bool(false) => "FALSE".to_owned(),
        CellValue::Date(date) => date.to_iso(),
        CellValue::Formula(formula) => formula.clone(),
    }
}

fn normalize_error(error: &str) -> String {
    error.trim().to_ascii_uppercase()
}

fn approx_equal(a: f64, b: f64) -> bool {
    if a == b {
        return true;
    }
    let diff = (a - b).abs();
    let scale = a.abs().max(b.abs());
    diff <= 1e-9 + 1e-12 * scale
}

fn drain_unread_parts(
    package: &mut Package,
    report: &mut ImportReport,
    seen: &mut HashSet<String>,
) -> Result<(), ImportError> {
    let names: Vec<String> = package.names().to_vec();
    for name in names {
        if package.is_drained(&name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let kind = if lower == "[content_types].xml"
            || lower.ends_with(".xml") && lower.starts_with("docprops/")
            || lower == "docprops/thumbnail.jpeg"
            || lower == "xl/calcchain.xml"
            || lower.starts_with("xl/theme/")
            || lower.starts_with("xl/metadata")
        {
            None
        } else if lower.starts_with("xl/worksheets/") && !lower.contains("/_rels/") {
            Some((
                NoticeKind::UnknownPart,
                "unreferenced worksheet part was ignored".to_owned(),
            ))
        } else if lower.starts_with("xl/tables/") {
            Some((
                NoticeKind::UnknownPart,
                "unreferenced table part was ignored".to_owned(),
            ))
        } else if lower.contains("vba") || lower.contains("activex") || lower.contains("macrosheet")
        {
            Some((NoticeKind::Macro, "macro part was dropped".to_owned()))
        } else if lower.starts_with("xl/charts/") || lower.contains("chartsheet") {
            Some((NoticeKind::Chart, "chart part was dropped".to_owned()))
        } else if lower.starts_with("xl/media/") || lower.starts_with("xl/drawings/") {
            Some((
                NoticeKind::Image,
                "drawing or image part was dropped".to_owned(),
            ))
        } else if lower.starts_with("xl/pivot") {
            Some((
                NoticeKind::PivotTable,
                "pivot table part was dropped".to_owned(),
            ))
        } else if lower.starts_with("xl/externallinks/") {
            Some((
                NoticeKind::ExternalLink,
                "external workbook link part was dropped".to_owned(),
            ))
        } else if lower.starts_with("xl/comments")
            || lower.starts_with("xl/threadedcomments/")
            || lower.starts_with("xl/persons/")
        {
            Some((NoticeKind::Comment, "comments part was dropped".to_owned()))
        } else if lower.starts_with("xl/printersettings/") {
            Some((
                NoticeKind::PrintSettings,
                "print settings were dropped".to_owned(),
            ))
        } else {
            Some((
                NoticeKind::UnknownPart,
                "package part was not understood and was ignored".to_owned(),
            ))
        };
        if let Some((kind, detail)) = kind {
            if matches!(kind, NoticeKind::UnknownPart) {
                report_unknown_once(report, seen, kind, name.clone(), detail);
            } else {
                report_dropped_once(report, seen, kind, name.clone(), detail);
            }
        }
        package.drain(&name)?;
    }
    Ok(())
}
