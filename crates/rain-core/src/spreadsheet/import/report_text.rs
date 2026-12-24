//! Plain-language sentences for an import report, shared by the CLI text form and
//! the app's report dialog. Raw JSON keeps its stable notice kinds and details.

use super::{
    CsvColumnOutcome, ImportFormat, ImportNotice, ImportReport, NoticeKind, ResultDifference,
};

/// One line shown in the app or CLI report, with bug-report details behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportTextLine {
    /// The one-sentence summary for this group of events.
    pub sentence: String,
    /// Technical detail lines shown when the line is opened.
    pub details: Vec<String>,
    /// Number of underlying items represented by the line.
    pub count: usize,
}

/// A titled group of report lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportTextGroup {
    /// Stable internal key used by the app for expansion state.
    pub key: &'static str,
    /// Group title shown to the person.
    pub title: &'static str,
    /// Grouped lines in display order.
    pub lines: Vec<ReportTextLine>,
}

/// The plain-language view of an [`ImportReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReportText {
    /// Source file name.
    pub source: String,
    /// Source format.
    pub format: ImportFormat,
    /// CSV conversion lines, converted columns first then columns kept as text.
    pub csv_lines: Vec<String>,
    /// Report groups, most important first.
    pub groups: Vec<ReportTextGroup>,
    /// True when there is nothing to report at all.
    pub nothing_changed: bool,
    /// True when a notice list reached its cap.
    pub truncated: bool,
}

/// One-line report when nothing in the file needed changing.
pub const NOTHING_CHANGED_SENTENCE: &str = "Nothing in this file needed changing.";

/// Builds the plain-language report view.
#[must_use]
pub fn import_report_text(report: &ImportReport) -> ImportReportText {
    let csv_lines = build_csv_lines(report);
    let mut groups = Vec::new();
    let results = result_group(report);
    if !results.lines.is_empty() {
        groups.push(results);
    }
    let kept = kept_group(report);
    if !kept.lines.is_empty() {
        groups.push(kept);
    }
    let changed = changed_group(report);
    if !changed.lines.is_empty() {
        groups.push(changed);
    }
    let left_out = left_out_group(report);
    if !left_out.lines.is_empty() {
        groups.push(left_out);
    }
    let not_recognised = not_recognised_group(report);
    if !not_recognised.lines.is_empty() {
        groups.push(not_recognised);
    }
    let nothing_changed = groups.is_empty() && csv_lines.is_empty();
    ImportReportText {
        source: report.source.clone(),
        format: report.format,
        csv_lines,
        groups,
        nothing_changed,
        truncated: report.truncated,
    }
}

/// Renders the same sentences as plain text for the CLI.
#[must_use]
pub fn render_import_report_text(report: &ImportReport) -> String {
    let text = import_report_text(report);
    let format = match text.format {
        ImportFormat::Xlsx => "xlsx",
        ImportFormat::Csv => "csv",
    };
    let mut out = String::new();
    out.push_str(&format!("Import {} ({format})\n", text.source));
    if text.nothing_changed {
        out.push_str(NOTHING_CHANGED_SENTENCE);
        out.push('\n');
    }
    for line in &text.csv_lines {
        out.push_str(line);
        out.push('\n');
    }
    for group in &text.groups {
        out.push_str(&format!("{}:\n", group.title));
        for line in &group.lines {
            out.push_str(&format!("  {}\n", line.sentence));
        }
    }
    if text.truncated {
        out.push_str("  (report was truncated)\n");
    }
    out
}

fn build_csv_lines(report: &ImportReport) -> Vec<String> {
    if report.csv_all_text {
        return vec!["All cells were kept as text.".to_owned()];
    }
    let mut converted = Vec::new();
    let mut kept = Vec::new();
    for column in &report.csv_columns {
        let header = column.header.trim();
        let subject = if header.is_empty() {
            format!("Column {}", column.column)
        } else {
            format!("Column {}, {},", column.column, header)
        };
        match &column.outcome {
            CsvColumnOutcome::Dates => {
                converted.push(format!("{subject} was read as dates."));
            }
            CsvColumnOutcome::Numbers { decimal_comma } => {
                if *decimal_comma {
                    converted.push(format!(
                        "{subject} was read as numbers with a decimal comma."
                    ));
                } else {
                    converted.push(format!("{subject} was read as numbers."));
                }
            }
            CsvColumnOutcome::KeptText { reason } => {
                let reason = reason.trim().trim_end_matches('.');
                kept.push(format!("{subject} was kept as text: {reason}."));
            }
        }
    }
    converted.extend(kept);
    converted
}

fn sample_list(items: &[String], limit: usize) -> String {
    let shown: Vec<&str> = items.iter().take(limit).map(String::as_str).collect();
    if items.len() > limit {
        format!("{}, and {} more", shown.join(", "), items.len() - limit)
    } else {
        shown.join(", ")
    }
}

fn sample_cells(locations: &[String]) -> String {
    let shown: Vec<&str> = locations.iter().take(3).map(String::as_str).collect();
    if locations.len() > 3 {
        format!("{}, and {} more", shown.join(", "), locations.len() - 3)
    } else {
        shown.join(", ")
    }
}

fn join_clauses(clauses: &[String], more: usize) -> String {
    let mut text = match clauses.len() {
        0 => String::new(),
        1 => clauses[0].clone(),
        2 => format!("{} and {}", clauses[0], clauses[1]),
        3 => format!("{}, {}, and {}", clauses[0], clauses[1], clauses[2]),
        _ => clauses.join(", "),
    };
    if more > 0 {
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(&format!("and {more} more"));
    }
    text
}

fn result_group(report: &ImportReport) -> ReportTextGroup {
    let mut order: Vec<Option<String>> = Vec::new();
    let mut groups: Vec<(Option<String>, Vec<&ResultDifference>)> = Vec::new();
    for diff in &report.result_differences {
        let reason = diff
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned);
        if let Some((_, items)) = groups.iter_mut().find(|(key, _)| *key == reason) {
            items.push(diff);
        } else {
            order.push(reason.clone());
            groups.push((reason, vec![diff]));
        }
    }
    let mut lines = Vec::new();
    for reason in order {
        let Some((_, items)) = groups.iter().find(|(key, _)| *key == reason) else {
            continue;
        };
        let count = items.len();
        let reason_phrase = reason
            .as_deref()
            .map(|reason| format!(" because {}", plain_difference_reason(reason)))
            .unwrap_or_default();
        let sentence = if count == 1 {
            let diff = items[0];
            format!(
                "1 result differs from Excel's{reason_phrase}. Rain calculates it as {}, Excel had {} ({}!{}).",
                diff.calculated, diff.saved, diff.sheet, diff.cell
            )
        } else {
            let clauses: Vec<String> = items
                .iter()
                .take(3)
                .map(|diff| {
                    format!(
                        "{}!{} as {} (Excel had {})",
                        diff.sheet, diff.cell, diff.calculated, diff.saved
                    )
                })
                .collect();
            let more = count.saturating_sub(clauses.len());
            format!(
                "{count} results differ from Excel's{reason_phrase}. Rain calculates {}.",
                join_clauses(&clauses, more)
            )
        };
        let details = items
            .iter()
            .map(|diff| {
                format!(
                    "{}!{}  {}  Excel had {}; Rain calculates {}; reason: {}",
                    diff.sheet,
                    diff.cell,
                    diff.formula,
                    diff.saved,
                    diff.calculated,
                    diff.reason.as_deref().unwrap_or("none")
                )
            })
            .collect();
        lines.push(ReportTextLine {
            sentence,
            details,
            count,
        });
    }
    ReportTextGroup {
        key: "results",
        title: "Results that differ",
        lines,
    }
}

fn plain_difference_reason(reason: &str) -> String {
    let trimmed = reason.trim().trim_end_matches('.');
    match trimmed {
        "hidden rows are visible now" => "hidden rows are now visible".to_owned(),
        other => other.to_owned(),
    }
}

fn kept_group(report: &ImportReport) -> ReportTextGroup {
    let mut groups: Vec<(String, Vec<&super::KeptValueInfo>)> = Vec::new();
    for kept in &report.kept_values {
        if let Some((_, items)) = groups.iter_mut().find(|(reason, _)| *reason == kept.reason) {
            items.push(kept);
        } else {
            groups.push((kept.reason.clone(), vec![kept]));
        }
    }
    let mut lines = Vec::new();
    for (reason, items) in groups {
        let count = items.len();
        let locations: Vec<String> = items
            .iter()
            .map(|kept| format!("{}!{}", kept.sheet, kept.cell))
            .collect();
        let sentence = kept_sentence(&reason, count, &sample_cells(&locations));
        let details = items
            .iter()
            .map(|kept| {
                format!(
                    "{}!{}  {}  saved: {}; reason: {}",
                    kept.sheet,
                    kept.cell,
                    kept.formula,
                    kept.saved.as_deref().unwrap_or("none"),
                    reason
                )
            })
            .collect();
        lines.push(ReportTextLine {
            sentence,
            details,
            count,
        });
    }
    ReportTextGroup {
        key: "kept",
        title: "Formulas kept as results",
        lines,
    }
}

fn kept_sentence(reason: &str, count: usize, locations: &str) -> String {
    if let Some(function) = reason.strip_prefix("unsupported function ") {
        return if count == 1 {
            format!(
                "1 formula uses {function}, which Rain can't calculate. Its last result from Excel is kept ({locations})."
            )
        } else {
            format!(
                "{count} formulas use {function}, which Rain can't calculate. Their last results from Excel are kept ({locations})."
            )
        };
    }
    let (one, many) = match reason {
        "formula cannot be parsed" => (
            "1 formula can't be read as a formula, so Rain can't calculate it",
            "{count} formulas can't be read as formulas, so Rain can't calculate them",
        ),
        "formula is not supported by the calculation engine" => (
            "1 formula isn't supported by Rain",
            "{count} formulas aren't supported by Rain",
        ),
        "formula could not be calculated" => (
            "1 formula couldn't be calculated",
            "{count} formulas couldn't be calculated",
        ),
        "external workbook reference is not supported" => (
            "1 formula refers to another workbook, which Rain can't calculate",
            "{count} formulas refer to another workbook, which Rain can't calculate",
        ),
        "formula is outside Rain's calculation limits" => (
            "1 formula is too large or complex for Rain to calculate",
            "{count} formulas are too large or complex for Rain to calculate",
        ),
        "array formula result differs from the saved range" => (
            "1 array formula doesn't match the result Excel saved",
            "{count} array formulas don't match the result Excel saved",
        ),
        "formula depends on a Kept Value" => (
            "1 formula depends on a result Rain can't calculate",
            "{count} formulas depend on results Rain can't calculate",
        ),
        _ => (
            "1 formula can't be calculated by Rain",
            "{count} formulas can't be calculated by Rain",
        ),
    };
    let subject = if count == 1 {
        one.to_owned()
    } else {
        many.replace("{count}", &count.to_string())
    };
    if count == 1 {
        format!("{subject}. Its last result from Excel is kept ({locations}).")
    } else {
        format!("{subject}. Their last results from Excel are kept ({locations}).")
    }
}

fn changed_group(report: &ImportReport) -> ReportTextGroup {
    let mut lines = Vec::new();
    for rename in &report.sheet_renames {
        lines.push(ReportTextLine {
            sentence: rename_sentence(rename),
            details: vec![format!(
                "\"{}\" -> \"{}\" ({})",
                rename.from, rename.to, rename.reason
            )],
            count: 1,
        });
    }
    let mut groups: Vec<(NoticeKind, Vec<&ImportNotice>)> = Vec::new();
    for notice in &report.changed {
        if let Some((_, items)) = groups.iter_mut().find(|(kind, _)| *kind == notice.kind) {
            items.push(notice);
        } else {
            groups.push((notice.kind, vec![notice]));
        }
    }
    for (kind, items) in groups {
        let sentence = changed_sentence(kind, &items);
        let details = items
            .iter()
            .map(|notice| format!("{} [{}]: {}", notice.location, notice.kind, notice.detail))
            .collect();
        let count = items.len();
        lines.push(ReportTextLine {
            sentence,
            details,
            count,
        });
    }
    ReportTextGroup {
        key: "changed",
        title: "Changed",
        lines,
    }
}

fn rename_sentence(rename: &super::SheetRename) -> String {
    let base = format!("Sheet \"{}\" is now named \"{}\"", rename.from, rename.to);
    let reason = match rename.reason.as_str() {
        "Sheet name has leading or trailing whitespace" => {
            " because Sheet names can't start or end with a space"
        }
        "Sheet name is empty" => " because a Sheet needs a name",
        "Sheet name contains a control character" => {
            " because Sheet names can't contain control characters"
        }
        "Sheet name is used by another Sheet" => " because another Sheet already has that name",
        other if other.to_ascii_lowercase().contains("whitespace") => {
            " because Sheet names can't start or end with a space"
        }
        other if other.to_ascii_lowercase().contains("another sheet") => {
            " because another Sheet already has that name"
        }
        _ => " because Rain couldn't use the old name as it was",
    };
    format!("{base}{reason}.")
}

fn unique_locations(notices: &[&ImportNotice]) -> Vec<String> {
    let mut out = Vec::new();
    for notice in notices {
        if !out.contains(&notice.location) {
            out.push(notice.location.clone());
        }
    }
    out
}

fn join_sheets(names: &[String]) -> String {
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => {
            let last = names.len() - 1;
            format!("{}, and {}", names[..last].join(", "), names[last])
        }
    }
}

fn hidden_count(notices: &[&ImportNotice], prefix: &str) -> usize {
    let mut total = 0usize;
    for notice in notices {
        let Some(rest) = notice.detail.strip_prefix(prefix) else {
            total += 1;
            continue;
        };
        let Some(range) = rest.split_whitespace().next() else {
            total += 1;
            continue;
        };
        let mut parts = range.split('-');
        let Some(start) = parts.next().and_then(|value| value.parse::<usize>().ok()) else {
            total += 1;
            continue;
        };
        let end = parts
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(start)
            .max(start);
        total += end - start + 1;
    }
    total
}

fn named_range_name(detail: &str) -> Option<&str> {
    detail
        .strip_prefix("defined name ")?
        .split(" =")
        .next()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn changed_sentence(kind: NoticeKind, notices: &[&ImportNotice]) -> String {
    let count = notices.len();
    let locations = unique_locations(notices);
    let sample = sample_list(&locations, 3);
    match kind {
        NoticeKind::MergedCells => {
            if count == 1 {
                format!("Merged cells were split: {}.", locations[0])
            } else {
                format!("{count} merged ranges were split: {sample}.")
            }
        }
        NoticeKind::HiddenRows => {
            let rows = hidden_count(notices, "hidden rows ");
            let subject = if rows == 1 {
                "1 hidden row is now visible".to_owned()
            } else {
                format!("{rows} hidden rows are now visible")
            };
            format!("{subject} in {}.", join_sheets(&locations))
        }
        NoticeKind::HiddenColumns => {
            let columns = hidden_count(notices, "hidden columns ");
            let columns = columns.max(1);
            let subject = if columns == 1 {
                "1 hidden column is now visible".to_owned()
            } else {
                format!("{columns} hidden columns are now visible")
            };
            format!("{subject} in {}.", join_sheets(&locations))
        }
        NoticeKind::HiddenSheet => {
            if count == 1 {
                format!("1 hidden Sheet is now visible: {}.", locations[0])
            } else {
                format!("{count} hidden Sheets are now visible: {sample}.")
            }
        }
        NoticeKind::NamedRange => {
            if count == 1 {
                if let Some(name) = named_range_name(&notices[0].detail) {
                    format!("Named range \"{name}\" was replaced by the cells it refers to.")
                } else {
                    "1 named range was replaced by the cells it refers to.".to_owned()
                }
            } else {
                format!("{count} named ranges were replaced by the cells they refer to.")
            }
        }
        NoticeKind::TableReference => {
            if count == 1 {
                "1 table was turned into ordinary cells.".to_owned()
            } else {
                format!("{count} tables were turned into ordinary cells.")
            }
        }
        NoticeKind::ArrayFormula => {
            if count == 1 {
                "1 array formula was kept with its saved result.".to_owned()
            } else {
                format!("{count} array formulas were kept with their saved results.")
            }
        }
        NoticeKind::SplitPanes => {
            "Split panes were replaced by frozen or ordinary panes.".to_owned()
        }
        NoticeKind::Gridlines => "Hidden gridlines are now shown.".to_owned(),
        NoticeKind::RichText => {
            if count == 1 {
                "Rich text in 1 cell was simplified to plain text.".to_owned()
            } else {
                format!("Rich text in {count} cells was simplified to plain text.")
            }
        }
        NoticeKind::Color => {
            if count == 1 {
                "1 colour was changed to the nearest of Rain's colours.".to_owned()
            } else {
                format!("{count} colours were changed to the nearest of Rain's colours.")
            }
        }
        NoticeKind::TimeOrDuration => {
            if count == 1 {
                "1 time or duration was stored as a number.".to_owned()
            } else {
                format!("{count} times or durations were stored as numbers.")
            }
        }
        NoticeKind::Style => {
            if count == 1 {
                "1 font or style setting was simplified to fit Rain.".to_owned()
            } else {
                format!("{count} font or style settings were simplified to fit Rain.")
            }
        }
        _ => {
            if count == 1 {
                "1 change was made so the file fits Rain.".to_owned()
            } else {
                format!("{count} changes were made so the file fits Rain.")
            }
        }
    }
}

fn left_out_group(report: &ImportReport) -> ReportTextGroup {
    let mut groups: Vec<(NoticeKind, Vec<&ImportNotice>)> = Vec::new();
    for notice in &report.dropped {
        if let Some((_, items)) = groups.iter_mut().find(|(kind, _)| *kind == notice.kind) {
            items.push(notice);
        } else {
            groups.push((notice.kind, vec![notice]));
        }
    }
    let lines = groups
        .into_iter()
        .map(|(kind, items)| {
            let (one, many) = left_out_nouns(kind);
            let count = items.len();
            let subject = if count == 1 {
                format!("1 {one}")
            } else {
                format!("{count} {many}")
            };
            let verb = if count == 1 { "was" } else { "were" };
            let details = items
                .iter()
                .map(|notice| format!("{} [{}]: {}", notice.location, notice.kind, notice.detail))
                .collect();
            ReportTextLine {
                sentence: format!("{subject} {verb} left out."),
                details,
                count,
            }
        })
        .collect();
    ReportTextGroup {
        key: "left-out",
        title: "Left out",
        lines,
    }
}

fn left_out_nouns(kind: NoticeKind) -> (&'static str, &'static str) {
    match kind {
        NoticeKind::Chart => ("chart", "charts"),
        NoticeKind::Image => ("image or drawing", "images or drawings"),
        NoticeKind::Comment => ("comment", "comments"),
        NoticeKind::DataValidation => ("data validation rule", "data validation rules"),
        NoticeKind::ConditionalFormatting => (
            "conditional formatting rule",
            "conditional formatting rules",
        ),
        NoticeKind::PivotTable => ("pivot table", "pivot tables"),
        NoticeKind::Macro => ("macro", "macros"),
        NoticeKind::ExternalLink => ("link to another workbook", "links to another workbook"),
        NoticeKind::Hyperlink => ("cell hyperlink", "cell hyperlinks"),
        NoticeKind::Protection => ("protection setting", "protection settings"),
        NoticeKind::Filter => ("filter", "filters"),
        NoticeKind::PrintSettings => ("print setting", "print settings"),
        NoticeKind::Style => ("font or style setting", "font or style settings"),
        NoticeKind::TableStyle => ("table style", "table styles"),
        NoticeKind::TimeOrDuration => ("time or duration", "times or durations"),
        NoticeKind::ArrayFormula => ("array formula", "array formulas"),
        NoticeKind::NamedRange => ("named range", "named ranges"),
        NoticeKind::TableReference => ("table", "tables"),
        NoticeKind::MergedCells => ("merged range", "merged ranges"),
        NoticeKind::HiddenRows => ("hidden row", "hidden rows"),
        NoticeKind::HiddenColumns => ("hidden column", "hidden columns"),
        NoticeKind::HiddenSheet => ("hidden Sheet", "hidden Sheets"),
        NoticeKind::SplitPanes => ("split pane", "split panes"),
        NoticeKind::Gridlines => ("gridline setting", "gridline settings"),
        NoticeKind::RichText => ("cell with rich text", "cells with rich text"),
        NoticeKind::Color => ("colour", "colours"),
        _ => ("item", "items"),
    }
}

fn not_recognised_group(report: &ImportReport) -> ReportTextGroup {
    let mut groups: Vec<(NoticeKind, Vec<&ImportNotice>)> = Vec::new();
    for notice in &report.unknown {
        if let Some((_, items)) = groups.iter_mut().find(|(kind, _)| *kind == notice.kind) {
            items.push(notice);
        } else {
            groups.push((notice.kind, vec![notice]));
        }
    }
    let lines = groups
        .into_iter()
        .map(|(kind, items)| {
            let (one, many) = not_recognised_nouns(kind);
            let count = items.len();
            let subject = if count == 1 {
                format!("1 {one}")
            } else {
                format!("{count} {many}")
            };
            let verb = if count == 1 { "was" } else { "were" };
            let details = items
                .iter()
                .map(|notice| format!("{} [{}]: {}", notice.location, notice.kind, notice.detail))
                .collect();
            ReportTextLine {
                sentence: format!("{subject} {verb} not recognised."),
                details,
                count,
            }
        })
        .collect();
    ReportTextGroup {
        key: "not-recognised",
        title: "Not recognised",
        lines,
    }
}

fn not_recognised_nouns(kind: NoticeKind) -> (&'static str, &'static str) {
    match kind {
        NoticeKind::UnknownPart => ("part of the file", "parts of the file"),
        NoticeKind::UnknownElement | NoticeKind::UnknownAttribute => {
            ("detail in a Sheet", "details in a Sheet")
        }
        NoticeKind::UnknownRelationship => ("link inside the file", "links inside the file"),
        NoticeKind::UnknownExtension => ("extension", "extensions"),
        _ => ("item", "items"),
    }
}
