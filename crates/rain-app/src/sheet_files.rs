//! Importing Excel/CSV files and exporting Spreadsheets from the app.
//!
//! Planning and export calculation happen in the core/server, never here. The app
//! only reads the local source for planning and writes the exported bytes on this
//! Mac, so the same flow works against an embedded or a remote server.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rain_client::ClientError;
use rain_core::{
    CellValue, CreateSpreadsheetResponse, ExportFormat, ExportReport, ExportedSpreadsheet,
    FolderPath, ImportFormat, ImportNotice, ImportOptions, ImportPlan, ImportReport, NoticeKind,
    Spreadsheet, SpreadsheetPath, free_import_target,
};
use rune::{FileDialogOptions, SaveFileChoice, TextEdit, Tx};

use crate::app::{ActiveView, AppMsg, DropTarget, RainApp};

/// One asynchronous local plan/save/export task.
type TaskId = u64;

/// Interactive state while importing a file, before anything is saved.
#[derive(Clone, Debug)]
pub struct ImportModalState {
    /// Local source path; only read, never written.
    pub source_path: PathBuf,
    /// Source file name shown in the dialog and used for the default target name.
    pub source_name: String,
    /// CSV option chosen in the report.
    pub csv_all_text: bool,
    /// The plan for the chosen options, once planning has finished.
    pub plan: Option<Arc<ImportPlan>>,
    /// Cached one-line Sheet/cell/formula summary for the current plan.
    pub summary: String,
    /// True while a planning task is running.
    pub planning: bool,
    /// Task id of the in-flight planning request.
    pub planning_task: Option<TaskId>,
    /// True while saving the imported Spreadsheet on the server.
    pub saving: bool,
    /// Task id of the in-flight import save.
    pub saving_task: Option<TaskId>,
    /// True once the name/folder fields have been initialized from the first plan.
    pub fields_ready: bool,
    /// Editable target Spreadsheet stem.
    pub name: TextEdit,
    /// True while the name still follows the source/folder default.
    pub name_auto: bool,
    /// Destination Folder, or vault root when None.
    pub folder: Option<FolderPath>,
    /// Whether the inline Folder picker is open.
    pub folder_menu_open: bool,
    /// Save failure or validation message shown in the dialog.
    pub error: Option<String>,
    /// Report groups whose details are open.
    pub expanded: BTreeSet<String>,
}

impl ImportModalState {
    fn new(path: PathBuf, source_name: String, folder: Option<FolderPath>) -> Self {
        Self {
            source_path: path,
            source_name,
            csv_all_text: false,
            plan: None,
            summary: String::new(),
            planning: true,
            planning_task: None,
            saving: false,
            saving_task: None,
            fields_ready: false,
            name: TextEdit::new(""),
            name_auto: true,
            folder,
            folder_menu_open: false,
            error: None,
            expanded: BTreeSet::new(),
        }
    }

    /// Whether the report dialog is ready to show.
    #[must_use]
    pub fn report_ready(&self) -> bool {
        !self.planning && self.plan.is_some()
    }

    /// Whether a CSV report offers the all-text choice.
    #[must_use]
    pub fn is_csv(&self) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|plan| plan.report.format == ImportFormat::Csv)
    }
}

/// A short message dialog for refused files and task errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMessageModal {
    /// Heading.
    pub title: String,
    /// Why it failed or was refused.
    pub reason: String,
    /// What the person can do next.
    pub advice: String,
    /// Whether Choose Another File... applies.
    pub can_choose_file: bool,
}

/// Summary shown after an export finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportDoneModal {
    /// File written on this Mac.
    pub dest: PathBuf,
    /// One-line summary.
    pub summary: String,
    /// Notices that matter, short enough for the message dialog.
    pub lines: Vec<String>,
}

/// The one file-transfer dialog that may be open.
#[derive(Clone, Debug)]
pub enum FileModal {
    /// Import planning/report/saving dialog.
    Import(Box<ImportModalState>),
    /// Refusal or error message.
    Message(FileMessageModal),
    /// Export completed message with Show in Finder.
    ExportDone(ExportDoneModal),
}

/// A native file picker request waiting for the next frame handler.
#[derive(Clone, Debug)]
pub enum PendingFileAction {
    /// Open an import source picker, optionally dropping into a Folder.
    PickImport { folder: Option<FolderPath> },
    /// Open a save picker for an open Spreadsheet.
    PickExport {
        path: SpreadsheetPath,
        sheet: String,
        multi_sheet: bool,
    },
}

/// State waiting for pending Spreadsheet typing to save before exporting.
#[derive(Clone, Debug)]
pub struct ExportWait {
    /// Spreadsheet being exported.
    pub path: SpreadsheetPath,
    /// When the wait started, so an unreachable server does not hang forever.
    pub started: Instant,
}

/// All app-side import/export state.
#[derive(Clone, Debug)]
pub struct FileTransferState {
    /// The open dialog, if any.
    pub modal: Option<FileModal>,
    /// A native dialog to request on the next frame.
    pub pending_action: Option<PendingFileAction>,
    /// Spreadsheet waiting for its typing to save before the save dialog.
    pub export_wait: Option<ExportWait>,
    /// Task id of the in-flight export request.
    pub export_task: Option<TaskId>,
    /// External file drag currently over the sidebar root or a Folder.
    pub file_drop_target: Option<DropTarget>,
    /// Last export-menu applicability pushed to the native menu.
    pub menu_export_enabled: Option<bool>,
    /// Focus target to apply once its element is shown.
    pub pending_focus: Option<String>,
    next_task: TaskId,
}

impl Default for FileTransferState {
    fn default() -> Self {
        Self {
            modal: None,
            pending_action: None,
            export_wait: None,
            export_task: None,
            file_drop_target: None,
            menu_export_enabled: None,
            pending_focus: None,
            next_task: 1,
        }
    }
}

impl FileTransferState {
    fn alloc_task(&mut self) -> TaskId {
        let id = self.next_task;
        self.next_task = self.next_task.wrapping_add(1);
        id
    }
}

#[derive(Clone, Debug)]
struct NoticeGroup {
    kind: Option<NoticeKind>,
    count: usize,
    samples: Vec<String>,
    details: Vec<String>,
}

const MAX_DETAIL_ROWS: usize = 250;

fn sample_locations(locations: &[String]) -> String {
    if locations.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = locations.iter().take(3).map(String::as_str).collect();
    if locations.len() > 3 {
        format!(" ({}, +{} more)", shown.join(", "), locations.len() - 3)
    } else {
        format!(" ({})", shown.join(", "))
    }
}

fn kind_label(kind: NoticeKind) -> String {
    kind.to_string().replace('_', " ")
}

fn group_notices(notices: &[ImportNotice]) -> Vec<NoticeGroup> {
    let mut order: Vec<NoticeKind> = Vec::new();
    let mut groups: HashMap<NoticeKind, NoticeGroup> = HashMap::new();
    for notice in notices {
        let group = groups.entry(notice.kind).or_insert_with(|| {
            order.push(notice.kind);
            NoticeGroup {
                kind: Some(notice.kind),
                count: 0,
                samples: Vec::new(),
                details: Vec::new(),
            }
        });
        group.count += 1;
        if group.samples.len() < 3 {
            group.samples.push(notice.location.clone());
        }
        if group.details.len() < MAX_DETAIL_ROWS {
            group
                .details
                .push(format!("{} — {}", notice.location, notice.detail));
        }
    }
    order
        .into_iter()
        .filter_map(|kind| groups.remove(&kind))
        .collect()
}

/// A display group in the import report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReportGroup {
    pub(crate) key: String,
    pub(crate) line: String,
    pub(crate) details: Vec<String>,
    pub(crate) total: usize,
}

fn finish_location_groups(
    order: Vec<String>,
    mut groups: HashMap<String, ReportGroup>,
) -> Vec<ReportGroup> {
    order
        .into_iter()
        .filter_map(|reason| {
            let mut group = groups.remove(&reason)?;
            let samples: Vec<String> = group
                .details
                .iter()
                .take(3)
                .filter_map(|detail| detail.split_whitespace().next().map(str::to_owned))
                .collect();
            let more = group.total.saturating_sub(samples.len());
            let suffix = if more > 0 {
                format!("{}, +{more} more", samples.join(", "))
            } else {
                samples.join(", ")
            };
            group.line = format!("{} ({reason})", group.total);
            if !suffix.is_empty() {
                group.line.push_str(&format!(": {suffix}"));
            }
            Some(group)
        })
        .collect()
}

/// Kept Values grouped by reason, like the CLI text report.
pub(crate) fn kept_groups(report: &ImportReport) -> Vec<ReportGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, ReportGroup> = HashMap::new();
    for kept in &report.kept_values {
        let reason = kept.reason.clone();
        let group = groups.entry(reason.clone()).or_insert_with(|| {
            order.push(reason.clone());
            ReportGroup {
                key: format!("kept-{}", order.len() - 1),
                line: String::new(),
                details: Vec::new(),
                total: 0,
            }
        });
        group.total += 1;
        if group.details.len() < MAX_DETAIL_ROWS {
            let saved = kept.saved.as_deref().unwrap_or("none");
            group.details.push(format!(
                "{}!{}  {}  (saved: {saved}; {reason})",
                kept.sheet, kept.cell, kept.formula
            ));
        }
    }
    finish_location_groups(order, groups)
}

/// Result differences grouped by reason.
pub(crate) fn result_groups(report: &ImportReport) -> Vec<ReportGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, ReportGroup> = HashMap::new();
    for diff in &report.result_differences {
        let reason = diff
            .reason
            .clone()
            .unwrap_or_else(|| "engine result differs from Excel".to_owned());
        let group = groups.entry(reason.clone()).or_insert_with(|| {
            order.push(reason.clone());
            ReportGroup {
                key: format!("results-{}", order.len() - 1),
                line: String::new(),
                details: Vec::new(),
                total: 0,
            }
        });
        group.total += 1;
        if group.details.len() < MAX_DETAIL_ROWS {
            group.details.push(format!(
                "{}!{}  {}  Excel saved {}, Rain calculates {} — {reason}",
                diff.sheet, diff.cell, diff.formula, diff.saved, diff.calculated
            ));
        }
    }
    finish_location_groups(order, groups)
}

/// Renamed Sheets as one expandable group.
pub(crate) fn rename_group(report: &ImportReport) -> Option<ReportGroup> {
    if report.sheet_renames.is_empty() {
        return None;
    }
    let total = report.sheet_renames.len();
    let samples: Vec<String> = report
        .sheet_renames
        .iter()
        .take(3)
        .map(|rename| format!("{} -> {}", rename.from, rename.to))
        .collect();
    let mut line = format!("{total} renamed: {}", samples.join(", "));
    if total > 3 {
        line.push_str(&format!(", +{} more", total - 3));
    }
    let details = report
        .sheet_renames
        .iter()
        .take(MAX_DETAIL_ROWS)
        .map(|rename| format!("{} -> {} — {}", rename.from, rename.to, rename.reason))
        .collect();
    Some(ReportGroup {
        key: "renames-0".to_owned(),
        line,
        details,
        total,
    })
}

/// Changed, dropped or unknown notices grouped by kind.
pub(crate) fn notice_groups(notices: &[ImportNotice], section: &str) -> Vec<ReportGroup> {
    group_notices(notices)
        .into_iter()
        .enumerate()
        .map(|(index, group)| {
            let kind = group.kind.unwrap_or(NoticeKind::UnknownContent);
            let mut line = format!("{} {}", kind_label(kind), group.count);
            line.push_str(&sample_locations(&group.samples));
            ReportGroup {
                key: format!("{section}-{index}"),
                line,
                details: group.details,
                total: group.count,
            }
        })
        .collect()
}

/// Counts of Sheets, cells and formulas for the report summary line.
#[must_use]
pub fn plan_counts(spreadsheet: &Spreadsheet) -> (usize, usize, usize) {
    let sheets = spreadsheet.sheets.len();
    let mut cells = 0usize;
    let mut formulas = 0usize;
    for sheet in &spreadsheet.sheets {
        cells += sheet.cells.len();
        formulas += sheet.kept_values.len();
        for value in sheet.cells.values() {
            if matches!(value, CellValue::Formula(_)) {
                formulas += 1;
            }
        }
    }
    (sheets, cells, formulas)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// One-line summary shown first in the report dialog.
#[must_use]
pub fn import_summary_line(plan: &ImportPlan) -> String {
    let (sheets, cells, formulas) = plan_counts(&plan.spreadsheet);
    format!(
        "{} · {} · {}",
        plural(sheets, "Sheet", "Sheets"),
        plural(cells, "cell", "cells"),
        plural(formulas, "formula", "formulas")
    )
}

/// A short suggestion for a refused import, keyed on the core's reason text.
#[must_use]
pub fn import_advice(reason: &str) -> &'static str {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("password") || lower.contains("encrypted") {
        "Remove the password in Excel or Numbers, save a fresh copy, then import it again."
    } else if lower.contains(".xls") || lower.contains("unsupported import file type") {
        "Save the file as .xlsx or CSV, then import it again."
    } else if lower.contains("limit")
        || lower.contains("too large")
        || lower.contains("exceeds")
        || lower.contains("more than")
    {
        "Reduce the file, for example by keeping only the Sheets you need, then try again."
    } else if lower.contains("utf") || lower.contains("encoding") {
        "Save the CSV as UTF-8 or UTF-16 text, then try again."
    } else if lower.contains("cannot open") || lower.contains("cannot read") {
        "Check the file can be read, then try choosing it again."
    } else {
        "Check the file opens in Excel or Numbers; if it is damaged, save a fresh copy as .xlsx or CSV and try again."
    }
}

fn friendly_import_save_error(target: &SpreadsheetPath, error: &ClientError) -> String {
    let lower = error.to_string().to_ascii_lowercase();
    let base = format!("Could not save {target}: {error}.");
    if lower.contains("already exists") || lower.contains("409") {
        format!("{base} Choose another name and try again.")
    } else {
        format!("{base} Check the server connection and try again.")
    }
}

fn existing_names_in_folder(
    spreadsheets: &[rain_core::SpreadsheetSummary],
    folder: Option<&FolderPath>,
) -> Vec<String> {
    let prefix = folder
        .map(|f| format!("{}/", f.as_str()))
        .unwrap_or_default();
    spreadsheets
        .iter()
        .filter_map(|sheet| {
            let rel = sheet.path.as_str().strip_prefix(&prefix)?;
            if rel.contains('/') {
                None
            } else {
                Some(rel.to_owned())
            }
        })
        .collect()
}

fn default_name_for(
    spreadsheets: &[rain_core::SpreadsheetSummary],
    folder: Option<&FolderPath>,
    source_name: &str,
) -> String {
    let existing = existing_names_in_folder(spreadsheets, folder);
    free_import_target(source_name, &existing)
        .map(|path| path.file_stem().to_owned())
        .unwrap_or_else(|_| "Imported".to_owned())
}

fn destination_error_for(
    spreadsheets: &[rain_core::SpreadsheetSummary],
    folder: Option<&FolderPath>,
    name: &str,
) -> Result<SpreadsheetPath, String> {
    let raw = name.trim();
    if raw.is_empty() {
        return Err("Enter a name for the Spreadsheet.".to_owned());
    }
    if raw.contains('/') || raw.contains('\\') {
        return Err("Name cannot contain / or \\.".to_owned());
    }
    if raw.chars().any(char::is_control) {
        return Err("Name cannot contain control characters.".to_owned());
    }
    let stem = if raw.to_ascii_lowercase().ends_with(".sheet") {
        raw[..raw.len() - 6].trim_end()
    } else {
        raw
    };
    if stem.is_empty() {
        return Err("Enter a name for the Spreadsheet.".to_owned());
    }
    let full = match folder {
        Some(f) => format!("{}/{stem}.sheet", f.as_str()),
        None => format!("{stem}.sheet"),
    };
    let path = SpreadsheetPath::new(&full).map_err(|error| error.to_string())?;
    if spreadsheets
        .iter()
        .any(|sheet| sheet.path.as_str().eq_ignore_ascii_case(path.as_str()))
    {
        return Err(format!(
            "spreadsheet already exists: {path}; choose another name"
        ));
    }
    Ok(path)
}

fn import_dialog_options() -> FileDialogOptions {
    FileDialogOptions {
        title: "Import Spreadsheet".to_owned(),
        confirm_label: Some("Import".to_owned()),
        filters: vec![(
            "Excel Workbook or CSV".to_owned(),
            vec![
                "xlsx".to_owned(),
                "xlsm".to_owned(),
                "csv".to_owned(),
                "tsv".to_owned(),
            ],
        )],
        ..FileDialogOptions::default()
    }
}

/// Options for the native save dialog: Spreadsheet name in Downloads, .xlsx or CSV.
#[must_use]
pub fn export_dialog_options(
    spreadsheet_title: &str,
    sheet: &str,
    multi_sheet: bool,
) -> FileDialogOptions {
    let mut opts = FileDialogOptions {
        title: format!("Export {spreadsheet_title}"),
        file_name: Some(format!("{spreadsheet_title}.xlsx")),
        filter_label: Some("Format:".to_owned()),
        confirm_label: Some("Export".to_owned()),
        ..FileDialogOptions::default()
    };
    opts.directory = downloads_dir();
    if multi_sheet {
        opts.message = Some(format!("CSV exports only the open Sheet: {sheet}"));
    }
    opts.filters = vec![
        ("Excel Workbook (.xlsx)".to_owned(), vec!["xlsx".to_owned()]),
        (format!("CSV — open Sheet: {sheet}"), vec!["csv".to_owned()]),
    ];
    opts
}

/// The user's Downloads folder when it exists.
#[must_use]
pub fn downloads_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Downloads");
    dir.is_dir().then_some(dir)
}

/// Resolves the chosen Save dialog answer to a format and final path.
#[must_use]
pub fn resolve_export_choice(choice: &SaveFileChoice) -> Option<(ExportFormat, PathBuf)> {
    let by_filter = match choice.filter_index {
        Some(0) => Some(ExportFormat::Xlsx),
        Some(1) => Some(ExportFormat::Csv),
        _ => None,
    };
    let ext = choice
        .path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let by_ext = match ext.as_deref() {
        Some("xlsx") => Some(ExportFormat::Xlsx),
        Some("csv") => Some(ExportFormat::Csv),
        _ => None,
    };
    let format = by_filter.or(by_ext)?;
    let mut path = choice.path.clone();
    match format {
        ExportFormat::Xlsx => {
            if ext.as_deref() != Some("xlsx") {
                path.set_extension("xlsx");
            }
        }
        ExportFormat::Csv => {
            if ext.as_deref() != Some("csv") {
                path.set_extension("csv");
            }
        }
    }
    Some((format, path))
}

static EXPORT_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_export_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(format!("the folder {} does not exist", parent.display()));
    }
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = EXPORT_TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let temp = parent.join(format!(".rain-export-{pid}-{nanos}-{counter}.tmp"));
    let write_result = (|| -> Result<(), std::io::Error> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, dest)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not write {}: {error}", dest.display()));
    }
    Ok(())
}

fn export_done_lines(report: &ExportReport) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for notice in report.notices.iter().take(6) {
        lines.push(format!("{}: {}", notice.location, notice.detail));
    }
    if report.notices.len() > 6 {
        lines.push(format!("and {} more notices", report.notices.len() - 6));
    }
    if report.recalculate_on_load
        && let Some(reason) = report.recalculate_reason.as_deref()
    {
        lines.push(format!("Excel will recalculate on load: {reason}"));
    }
    if report.truncated {
        lines.push("The report was truncated.".to_owned());
    }
    if lines.is_empty() {
        lines.push("No changes were needed.".to_owned());
    }
    lines
}

impl RainApp {
    /// Import modal state, when an import dialog is open.
    #[must_use]
    pub fn import_modal(&self) -> Option<&ImportModalState> {
        match self.file_transfer.modal.as_ref() {
            Some(FileModal::Import(modal)) => Some(modal.as_ref()),
            _ => None,
        }
    }

    /// Mutable import modal state for rendered controls.
    pub fn import_modal_mut(&mut self) -> &mut ImportModalState {
        match self.file_transfer.modal.as_mut() {
            Some(FileModal::Import(modal)) => modal.as_mut(),
            _ => panic!("import modal is not open"),
        }
    }

    /// Export completion message, when one is open.
    #[must_use]
    pub fn export_done_modal(&self) -> Option<&ExportDoneModal> {
        match self.file_transfer.modal.as_ref() {
            Some(FileModal::ExportDone(done)) => Some(done),
            _ => None,
        }
    }

    /// Refusal/error message modal, when one is open.
    #[must_use]
    pub fn file_message_modal(&self) -> Option<&FileMessageModal> {
        match self.file_transfer.modal.as_ref() {
            Some(FileModal::Message(message)) => Some(message),
            _ => None,
        }
    }

    /// Whether exporting applies to the open screen.
    #[must_use]
    pub fn export_applicable(&self) -> bool {
        self.active_view == ActiveView::Spreadsheet
            && self.spreadsheet.path.is_some()
            && !self.spreadsheet.loading_overview
            && self
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| overview.problem.is_none())
            && self.spreadsheet.active_sheet_name().is_some()
    }

    fn close_other_overlays_for_file(&mut self) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
    }

    /// Opens the Import picker (`File > Import Spreadsheet...` / `Cmd+K`).
    pub fn request_import(&mut self) {
        self.request_import_into(None);
    }

    /// Opens the Import picker with a pre-chosen destination Folder.
    pub fn request_import_into(&mut self, folder: Option<FolderPath>) {
        if self.file_transfer.modal.is_some() {
            return;
        }
        self.close_other_overlays_for_file();
        self.file_transfer.pending_action = Some(PendingFileAction::PickImport { folder });
    }

    /// Shows a short refusal/error dialog.
    pub fn show_file_message(
        &mut self,
        title: impl Into<String>,
        reason: impl Into<String>,
        advice: impl Into<String>,
    ) {
        self.close_other_overlays_for_file();
        self.file_transfer.pending_action = None;
        self.file_transfer.export_wait = None;
        self.file_transfer.file_drop_target = None;
        self.file_transfer.pending_focus = Some("file-message-close".to_owned());
        self.file_transfer.modal = Some(FileModal::Message(FileMessageModal {
            title: title.into(),
            reason: reason.into(),
            advice: advice.into(),
            can_choose_file: false,
        }));
    }

    fn show_refused_import(&mut self, source_name: &str, reason: &str) {
        self.close_other_overlays_for_file();
        self.file_transfer.pending_action = None;
        self.file_transfer.export_wait = None;
        self.file_transfer.pending_focus = Some("file-message-close".to_owned());
        self.file_transfer.modal = Some(FileModal::Message(FileMessageModal {
            title: format!("Cannot import {source_name}"),
            reason: reason.to_owned(),
            advice: import_advice(reason).to_owned(),
            can_choose_file: true,
        }));
    }

    /// Handles dropped Finder files; one file imports, anything else explains why not.
    pub fn import_dropped_files(&mut self, files: &[PathBuf], folder: Option<FolderPath>) {
        self.file_transfer.file_drop_target = None;
        if self.file_transfer.modal.is_some() {
            return;
        }
        match files {
            [] => {}
            [only] if only.is_dir() => {
                let name = only
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "folder".to_owned());
                self.show_file_message(
                    "Folders cannot be imported",
                    format!("{name} is a folder, not an .xlsx or .csv file."),
                    "Drop an .xlsx or .csv file on the sidebar or a Folder.",
                );
            }
            [only] => self.begin_import_path(only.clone(), folder),
            many => self.show_file_message(
                "Drop one file at a time",
                format!(
                    "You dropped {}. Rain imports one Spreadsheet at a time.",
                    plural(many.len(), "file", "files")
                ),
                "Drop a single .xlsx or .csv file on the sidebar or a Folder.",
            ),
        }
    }

    /// Starts planning a local .xlsx or CSV source without touching the vault.
    pub fn begin_import_path(&mut self, path: PathBuf, folder: Option<FolderPath>) {
        if self.file_transfer.modal.is_some() {
            return;
        }
        self.flush_save_if_dirty();
        self.close_other_overlays_for_file();
        self.file_transfer.pending_action = None;
        self.file_transfer.export_wait = None;
        self.file_transfer.file_drop_target = None;
        let source_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let mut modal = ImportModalState::new(path, source_name, folder);
        let task = self.file_transfer.alloc_task();
        modal.planning_task = Some(task);
        self.file_transfer.modal = Some(FileModal::Import(Box::new(modal)));
        self.file_transfer.pending_focus = Some("import-cancel".to_owned());
        self.spawn_import_plan(task);
    }

    fn spawn_import_plan(&mut self, task: TaskId) {
        let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_ref() else {
            return;
        };
        let path = modal.source_path.clone();
        let source_name = modal.source_name.clone();
        let options = ImportOptions {
            csv_all_text: modal.csv_all_text,
        };
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn_blocking(move || {
            let result = rain_core::plan_import_file_with_options(&path, &options)
                .map_err(|error| error.message);
            let _ = tx.send(AppMsg::ImportPlanned {
                task,
                source_name,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Re-runs CSV planning with the current all-text choice, keeping the report open.
    pub fn toggle_import_csv_all_text(&mut self) {
        let ready = matches!(
            self.file_transfer.modal.as_ref(),
            Some(FileModal::Import(modal)) if modal.report_ready() && modal.is_csv() && !modal.saving
        );
        if !ready {
            return;
        }
        let task = self.file_transfer.alloc_task();
        if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut() {
            modal.csv_all_text = !modal.csv_all_text;
            modal.planning = true;
            modal.error = None;
            modal.planning_task = Some(task);
        }
        self.spawn_import_plan(task);
    }

    /// Switches the import destination Folder, keeping or refreshing the default name.
    pub fn set_import_folder(&mut self, folder: Option<FolderPath>) {
        self.file_transfer.pending_focus = Some("import-folder-button".to_owned());
        let source_name = match self.file_transfer.modal.as_ref() {
            Some(FileModal::Import(modal)) => modal.source_name.clone(),
            _ => return,
        };
        let default_stem = default_name_for(&self.spreadsheets, folder.as_ref(), &source_name);
        if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut() {
            modal.folder = folder;
            modal.folder_menu_open = false;
            modal.error = None;
            if modal.name_auto {
                modal.name = TextEdit::new(default_stem);
            }
        }
    }

    /// Destination path for the current report fields.
    pub fn import_destination(&self) -> Result<SpreadsheetPath, String> {
        let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_ref() else {
            return Err("No import is open.".to_owned());
        };
        if modal.plan.is_none() {
            return Err("Checking the file...".to_owned());
        }
        destination_error_for(&self.spreadsheets, modal.folder.as_ref(), &modal.name.text)
    }

    /// Toggles a report group's details in the import dialog.
    pub fn toggle_import_group(&mut self, group_key: String) {
        if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut()
            && !modal.expanded.remove(&group_key)
        {
            modal.expanded.insert(group_key);
        }
    }

    /// Confirms the report: saves the planned `.sheet` text through the server.
    pub fn confirm_import(&mut self) {
        let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_ref() else {
            return;
        };
        if modal.planning || modal.saving || modal.plan.is_none() {
            return;
        }
        let target = match self.import_destination() {
            Ok(path) => path,
            Err(error) => {
                if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut() {
                    modal.error = Some(error);
                }
                return;
            }
        };
        let Some(plan) = modal.plan.clone() else {
            return;
        };
        let task = self.file_transfer.alloc_task();
        if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut() {
            modal.saving = true;
            modal.saving_task = Some(task);
            modal.error = None;
            modal.folder_menu_open = false;
        }
        self.file_transfer.pending_focus = Some("import-modal".to_owned());
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let target_for_task = target.clone();
        self.rt.spawn(async move {
            let plan_for_text = Arc::clone(&plan);
            let text = match tokio::task::spawn_blocking(move || plan_for_text.to_text()).await {
                Ok(text) => text,
                Err(error) => {
                    let result = Err(format!("Could not prepare the import: {error}"));
                    let _ = tx.send(AppMsg::ImportSaved {
                        task,
                        target: target_for_task,
                        result,
                    });
                    if let Some(w) = waker {
                        w();
                    }
                    return;
                }
            };
            let result: Result<CreateSpreadsheetResponse, String> = client
                .import_spreadsheet(&target_for_task, &text)
                .await
                .map_err(|error| friendly_import_save_error(&target_for_task, &error));
            let _ = tx.send(AppMsg::ImportSaved {
                task,
                target: target_for_task,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Applies a finished import plan; stale task ids are ignored.
    pub(crate) fn apply_import_planned(
        &mut self,
        task: TaskId,
        source_name: &str,
        result: Result<ImportPlan, String>,
    ) -> bool {
        let matches = matches!(
            self.file_transfer.modal.as_ref(),
            Some(FileModal::Import(modal)) if modal.planning_task == Some(task)
        );
        if !matches {
            return false;
        }
        match result {
            Ok(plan) => {
                let summary = import_summary_line(&plan);
                let was_ready = matches!(
                    self.file_transfer.modal.as_ref(),
                    Some(FileModal::Import(modal)) if modal.fields_ready
                );
                let plan_arc = Arc::new(plan);
                let source_name = self
                    .import_modal()
                    .map(|modal| modal.source_name.clone())
                    .unwrap_or_else(|| source_name.to_owned());
                let folder = self.import_modal().and_then(|modal| modal.folder.clone());
                let default_stem = self
                    .import_modal()
                    .filter(|modal| !modal.fields_ready)
                    .map(|_| default_name_for(&self.spreadsheets, folder.as_ref(), &source_name));
                if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut() {
                    modal.plan = Some(plan_arc);
                    modal.summary = summary;
                    modal.planning = false;
                    modal.planning_task = None;
                    modal.saving = false;
                    modal.saving_task = None;
                    modal.error = None;
                    if !modal.fields_ready {
                        modal.fields_ready = true;
                        modal.name = TextEdit::new(default_stem.unwrap_or_default());
                        modal.name_auto = true;
                    }
                }
                self.file_transfer.pending_focus = Some(if was_ready {
                    "import-csv-all-text".to_owned()
                } else {
                    "import-name-input".to_owned()
                });
                true
            }
            Err(reason) => {
                self.show_refused_import(source_name, &reason);
                true
            }
        }
    }

    /// Applies a finished server import save; failures stay in the dialog for retry.
    pub(crate) fn apply_import_saved(
        &mut self,
        task: TaskId,
        _target: SpreadsheetPath,
        result: Result<CreateSpreadsheetResponse, String>,
    ) -> bool {
        let matches = matches!(
            self.file_transfer.modal.as_ref(),
            Some(FileModal::Import(modal)) if modal.saving_task == Some(task)
        );
        if !matches {
            return false;
        }
        match result {
            Ok(created) => {
                self.file_transfer.modal = None;
                self.file_transfer.pending_focus = None;
                let path = created.path;
                if let Some(folder) = path.folder()
                    && self.collapsed_folders.remove(folder)
                {
                    self.settings.collapsed_folders = self.collapsed_folders.clone();
                    self.persist_settings();
                }
                self.bump_spreadsheets_mutation();
                self.refresh_spreadsheets();
                self.refresh_folders();
                self.open_spreadsheet(path);
                self.refresh_home_todos();
                true
            }
            Err(reason) => {
                if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_mut() {
                    modal.saving = false;
                    modal.saving_task = None;
                    modal.error = Some(reason);
                }
                self.file_transfer.pending_focus = Some("import-confirm".to_owned());
                true
            }
        }
    }

    /// Requests exporting the open Spreadsheet (`File > Export Spreadsheet...` / `Cmd+K`).
    pub fn request_export(&mut self) -> bool {
        if !self.export_applicable() || self.file_transfer.modal.is_some() {
            return false;
        }
        if self.spreadsheet.edit.mode != crate::spreadsheet_edit::EditMode::Select {
            self.commit_sheet_edit_no_sync();
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return false;
        };
        if self.spreadsheet.edit.kept_warning.is_some()
            || !self.spreadsheet.edit.conflicts.is_empty()
            || self.spreadsheet.edit.failed_edit.is_some()
        {
            let reason = if let Some(warning) = &self.spreadsheet.edit.kept_warning {
                format!(
                    "{}!{} would change another formula's result; resolve it first.",
                    warning.sheet,
                    warning.cell.to_a1()
                )
            } else if !self.spreadsheet.edit.conflicts.is_empty() {
                "Resolve the Spreadsheet cell conflict first.".to_owned()
            } else {
                self.spreadsheet
                    .edit
                    .failure
                    .clone()
                    .unwrap_or_else(|| "The last Spreadsheet change was not saved.".to_owned())
            };
            self.show_file_message(
                "Export needs your changes saved",
                reason,
                "Save or resolve the Spreadsheet changes, then choose File > Export Spreadsheet again.",
            );
            return true;
        }
        if self.has_unsaved_sheet_edits() {
            self.file_transfer.export_wait = Some(ExportWait {
                path,
                started: Instant::now(),
            });
            return true;
        }
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return false;
        };
        self.close_other_overlays_for_file();
        self.queue_export_picker(path, sheet);
        true
    }

    fn queue_export_picker(&mut self, path: SpreadsheetPath, sheet: String) {
        if self.file_transfer.modal.is_some() || self.file_transfer.pending_action.is_some() {
            return;
        }
        let multi_sheet = self
            .spreadsheet
            .overview
            .as_ref()
            .is_some_and(|overview| overview.sheets.len() > 1);
        self.file_transfer.pending_action = Some(PendingFileAction::PickExport {
            path,
            sheet,
            multi_sheet,
        });
    }

    fn handle_export_choice(
        &mut self,
        path: SpreadsheetPath,
        sheet: String,
        choice: &SaveFileChoice,
    ) {
        let Some((format, dest)) = resolve_export_choice(choice) else {
            self.show_file_message(
                "Export needs a file type",
                "The chosen file name does not end in .xlsx or .csv.",
                "Choose Excel Workbook (.xlsx) or CSV (.csv) in the save dialog.",
            );
            return;
        };
        let sheet_for_csv = match format {
            ExportFormat::Csv => Some(sheet),
            ExportFormat::Xlsx => None,
        };
        self.start_export_job(path, sheet_for_csv, dest, format);
    }

    fn start_export_job(
        &mut self,
        path: SpreadsheetPath,
        sheet: Option<String>,
        dest: PathBuf,
        format: ExportFormat,
    ) {
        let task = self.file_transfer.alloc_task();
        self.file_transfer.export_task = Some(task);
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let path_for_job = path.clone();
        let dest_for_job = dest.clone();
        let sheet_for_job = sheet.clone();
        self.rt.spawn(async move {
            let exported = match client
                .export_spreadsheet(&path_for_job, format, sheet_for_job.as_deref())
                .await
            {
                Ok(exported) => exported,
                Err(error) => {
                    let message = format!("Could not export {}: {error}", path_for_job);
                    let _ = tx.send(AppMsg::ExportFinished {
                        task,
                        dest: dest_for_job,
                        target: path_for_job,
                        sheet: sheet_for_job,
                        result: Err(message),
                    });
                    if let Some(w) = waker {
                        w();
                    }
                    return;
                }
            };
            let bytes = exported.bytes.clone();
            let dest_for_write = dest_for_job.clone();
            let write_result = tokio::task::spawn_blocking(move || {
                write_export_bytes_atomic(&dest_for_write, &bytes)
            })
            .await;
            let result = match write_result {
                Ok(Ok(())) => Ok(exported),
                Ok(Err(message)) => Err(message),
                Err(error) => Err(format!("Export write task failed: {error}")),
            };
            let _ = tx.send(AppMsg::ExportFinished {
                task,
                dest: dest_for_job,
                target: path_for_job,
                sheet: sheet_for_job,
                result,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Applies a finished export, showing the short message dialog on success.
    pub(crate) fn apply_export_finished(
        &mut self,
        task: TaskId,
        dest: PathBuf,
        target: SpreadsheetPath,
        sheet: Option<String>,
        result: Result<ExportedSpreadsheet, String>,
    ) -> bool {
        if self.file_transfer.export_task != Some(task) {
            return false;
        }
        self.file_transfer.export_task = None;
        match result {
            Ok(exported) => {
                let bytes_len = exported.bytes.len();
                let report = exported.report;
                let file_name = dest
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dest.display().to_string());
                let summary = match report.format {
                    ExportFormat::Csv => format!(
                        "Exported Sheet {} to {file_name} ({bytes_len} bytes)",
                        sheet.as_deref().unwrap_or("?"),
                    ),
                    ExportFormat::Xlsx => format!(
                        "Exported {} to {file_name} ({bytes_len} bytes)",
                        target.file_stem()
                    ),
                };
                let lines = export_done_lines(&report);
                self.close_other_overlays_for_file();
                self.file_transfer.pending_focus = Some("export-done".to_owned());
                self.file_transfer.modal = Some(FileModal::ExportDone(ExportDoneModal {
                    dest,
                    summary,
                    lines,
                }));
                true
            }
            Err(reason) => {
                let write_failed = reason.contains("could not write") || reason.contains("folder");
                let advice = if write_failed {
                    "No file was written. Choose a folder you can write to and export again."
                } else {
                    "No file was written. Check the server connection and try again."
                };
                self.show_file_message("Export failed", reason, advice);
                true
            }
        }
    }

    /// Reveals a written export in Finder (macOS).
    pub fn reveal_path_in_finder(&self, path: &Path) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .arg("-R")
                .arg(path)
                .spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
        }
    }

    /// Closes the current file dialog; Cancel during saving keeps the dialog open.
    pub fn cancel_file_modal(&mut self) {
        if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_ref()
            && modal.saving
        {
            return;
        }
        self.file_transfer.modal = None;
        self.file_transfer.pending_focus = None;
    }

    /// Closes the current file dialog without saving (Close button / Escape).
    pub fn close_file_modal(&mut self) {
        self.cancel_file_modal();
    }

    /// Dismisses transient file overlays when Escape or a server swap happens.
    pub fn dismiss_file_overlays(&mut self) {
        self.file_transfer.pending_action = None;
        self.file_transfer.export_wait = None;
        self.file_transfer.file_drop_target = None;
        if let Some(FileModal::Import(modal)) = self.file_transfer.modal.as_ref()
            && modal.saving
        {
            return;
        }
        self.file_transfer.modal = None;
        self.file_transfer.pending_focus = None;
    }

    /// Clears all file work when switching vaults, so late replies cannot land in the new vault.
    pub(crate) fn reset_file_transfer_for_switch(&mut self) {
        let menu_state = self.file_transfer.menu_export_enabled;
        self.file_transfer = FileTransferState {
            menu_export_enabled: menu_state,
            ..FileTransferState::default()
        };
    }

    /// Runs every frame: pending native dialog requests, waiting saves, focus and menu sync.
    pub(crate) fn tick_file_transfer(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some(key) = self.file_transfer.pending_focus.take()
            && !key.is_empty()
        {
            tx.focus_when_shown(key.as_str(), false);
        }
        let export_enabled = self.export_applicable();
        if self.file_transfer.menu_export_enabled != Some(export_enabled) {
            self.file_transfer.menu_export_enabled = Some(export_enabled);
            crate::commands::update_export_menu(self, export_enabled);
        }
        if let Some(wait) = self.file_transfer.export_wait.clone() {
            let same_sheet = self.spreadsheet.path.as_ref() == Some(&wait.path)
                && self.file_transfer.modal.is_none();
            if !self.export_applicable() || !same_sheet {
                self.file_transfer.export_wait = None;
            } else if self.spreadsheet.edit.failed_edit.is_some()
                || self.spreadsheet.edit.has_failed_for(&wait.path)
            {
                let reason = self
                    .spreadsheet
                    .edit
                    .failure
                    .clone()
                    .unwrap_or_else(|| "The last Spreadsheet change was not saved.".to_owned());
                self.file_transfer.export_wait = None;
                self.show_file_message(
                    "Export needs your changes saved",
                    reason,
                    "Save or resolve the Spreadsheet changes, then choose File > Export Spreadsheet again.",
                );
                changed = true;
            } else if !self.has_unsaved_sheet_edits() {
                self.file_transfer.export_wait = None;
                if let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) {
                    self.queue_export_picker(wait.path, sheet);
                    changed = true;
                }
            } else if wait.started.elapsed() > Duration::from_secs(8) {
                self.file_transfer.export_wait = None;
                self.show_file_message(
                    "Export is waiting for your changes to save",
                    "Your Spreadsheet changes have not finished saving yet.",
                    "Check the server connection, then save and export again.",
                );
                changed = true;
            }
        }
        if let Some(action) = self.file_transfer.pending_action.take() {
            changed = true;
            match action {
                PendingFileAction::PickImport { folder } => {
                    let options = import_dialog_options();
                    tx.open_file(
                        options,
                        move |app: &mut RainApp, result, _tx| match result {
                            Ok(Some(path)) => app.begin_import_path(path, folder),
                            Ok(None) => {}
                            Err(error) => app.show_file_message(
                                "Cannot open the file picker",
                                error.to_string(),
                                "Try File > Import Spreadsheet again.",
                            ),
                        },
                    );
                }
                PendingFileAction::PickExport {
                    path,
                    sheet,
                    multi_sheet,
                } => {
                    let title = path.file_stem().to_owned();
                    let options = export_dialog_options(&title, &sheet, multi_sheet);
                    let requested_sheet = sheet.clone();
                    tx.save_file_with_filter(options, move |app: &mut RainApp, result, _tx| {
                        match result {
                            Ok(Some(choice)) => {
                                app.handle_export_choice(
                                    path.clone(),
                                    requested_sheet.clone(),
                                    &choice,
                                );
                            }
                            Ok(None) => {}
                            Err(error) => app.show_file_message(
                                "Cannot open the save dialog",
                                error.to_string(),
                                "Try File > Export Spreadsheet again.",
                            ),
                        }
                    });
                }
            }
        }
        changed
    }
}
