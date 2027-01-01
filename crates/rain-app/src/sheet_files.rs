//! Importing Excel/CSV files and exporting Spreadsheets from the app.
//!
//! Planning and export calculation happen in the core/server, never here. The app
//! only reads the local source for planning and writes the exported bytes on this
//! Mac, so the same flow works against an embedded or a remote server.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rain_client::ClientError;
use rain_core::{
    CellValue, CreateSpreadsheetResponse, ExportFormat, ExportNotice, ExportNoticeKind,
    ExportReport, ExportedSpreadsheet, FolderPath, ImportFormat, ImportOptions, ImportPlan, Page,
    PageExportFormat, PageExportOptions, Spreadsheet, SpreadsheetPath, export_page_html,
    export_page_pdf, free_import_target,
};
use rune::{FileDialogOptions, SaveFileChoice, TextEdit, Tx};

use crate::app::{ActiveView, AppMsg, DropTarget, RainApp};

/// One asynchronous local plan/save/export task.
type TaskId = u64;

const FOLDER_DROP_ERROR: &str = "rain:dropped-folder";

/// Interactive state while importing a file, before anything is saved.
#[derive(Clone, Debug)]
pub struct ImportModalState {
    pub source_path: PathBuf,
    pub source_name: String,
    pub csv_all_text: bool,
    pub plan: Option<Arc<ImportPlan>>,
    pub summary: String,
    pub planning: bool,
    pub planning_task: Option<TaskId>,
    pub saving: bool,
    pub saving_task: Option<TaskId>,
    /// True once the name/folder fields have been initialized from the first plan.
    pub fields_ready: bool,
    pub name: TextEdit,
    /// True while the name still follows the source/folder default.
    pub name_auto: bool,
    /// Destination Folder, or vault root when None.
    pub folder: Option<FolderPath>,
    pub folder_menu_open: bool,
    pub error: Option<String>,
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
    pub title: String,
    pub reason: String,
    pub advice: String,
    pub can_choose_file: bool,
}

/// Summary shown after an export finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportDoneModal {
    pub dest: PathBuf,
    pub summary: String,
    /// Notices that matter, short enough for the message dialog.
    pub lines: Vec<String>,
}

/// The one file-transfer dialog that may be open.
#[derive(Clone, Debug)]
pub enum FileModal {
    Import(Box<ImportModalState>),
    Message(FileMessageModal),
    ExportDone(ExportDoneModal),
}

/// A native file picker request waiting for the next frame handler.
#[derive(Clone, Debug)]
pub enum PendingFileAction {
    PickImport {
        folder: Option<FolderPath>,
    },
    PickExport {
        path: SpreadsheetPath,
        sheet: String,
        multi_sheet: bool,
    },
    PickPageExport {
        format: PageExportFormat,
    },
}

/// State waiting for pending Spreadsheet typing to save before exporting.
#[derive(Clone, Debug)]
pub struct ExportWait {
    pub path: SpreadsheetPath,
    /// When the wait started, so an unreachable server does not hang forever.
    pub started: Instant,
}

/// All app-side import/export state.
#[derive(Clone, Debug)]
pub struct FileTransferState {
    pub modal: Option<FileModal>,
    pub pending_action: Option<PendingFileAction>,
    pub export_wait: Option<ExportWait>,
    pub export_task: Option<TaskId>,
    pub file_drop_target: Option<DropTarget>,
    pub menu_export_enabled: Option<bool>,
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
            "A Spreadsheet named \"{path}\" already exists. Choose another name."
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

/// Options for the native save dialog for Page export.
#[must_use]
pub fn page_export_dialog_options(format: PageExportFormat, page_stem: &str) -> FileDialogOptions {
    let (label, filter, ext) = match format {
        PageExportFormat::Html => ("HTML", "HTML Document (.html)", "html"),
        PageExportFormat::Pdf => ("PDF", "PDF Document (.pdf)", "pdf"),
    };
    let mut opts = FileDialogOptions {
        title: format!("Export {page_stem} as {label}"),
        file_name: Some(format!("{page_stem}.{ext}")),
        filter_label: Some("Format:".to_owned()),
        confirm_label: Some("Export".to_owned()),
        ..FileDialogOptions::default()
    };
    opts.directory = downloads_dir();
    opts.filters = vec![(filter.to_owned(), vec![ext.to_owned()])];
    opts
}

static DOWNLOADS_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

fn discover_downloads_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Downloads");
    dir.is_dir().then_some(dir)
}

/// Starts checking whether the user's Downloads folder exists without touching the UI thread.
pub fn warm_downloads_dir() {
    let _ = DOWNLOADS_DIR.set(discover_downloads_dir());
}

/// The user's Downloads folder when it exists, from the startup check.
#[must_use]
pub fn downloads_dir() -> Option<PathBuf> {
    DOWNLOADS_DIR.get().cloned().flatten()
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

fn write_export_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(format!("the folder {} does not exist", parent.display()));
    }
    rain_core::atomic::write_atomic(dest, bytes, ".rain-export", None)
        .map_err(|error| format!("could not write {}: {error}", dest.display()))
}

fn render_page_export_bytes(page: &Page, format: PageExportFormat) -> Vec<u8> {
    let options = PageExportOptions::default();
    match format {
        PageExportFormat::Html => export_page_html(page, &options).into_bytes(),
        PageExportFormat::Pdf => export_page_pdf(page, &options),
    }
}

fn write_page_export_bytes(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    rain_core::atomic::write_atomic(dest, bytes, ".rain-export", None)
        .map_err(|error| format!("could not write {}: {error}", dest.display()))
}

fn generate_and_write_page_export(
    page: &Page,
    format: PageExportFormat,
    dest: &Path,
) -> Result<usize, String> {
    let bytes = render_page_export_bytes(page, format);
    write_page_export_bytes(dest, &bytes)?;
    Ok(bytes.len())
}

fn human_export_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} bytes", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes as f64 / 1024.0).round().max(1.0) as usize)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn export_folder_name(dest: &Path) -> String {
    if let Some(parent) = dest.parent()
        && downloads_dir().as_deref() == Some(parent)
    {
        return "Downloads".to_owned();
    }
    dest.parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this folder".to_owned())
}

fn export_notice_sentence(notice: &ExportNotice, formula_like: Option<usize>) -> String {
    match notice.kind {
        ExportNoticeKind::SheetRenamed => format!(
            "A Sheet name was changed to fit Excel ({}).",
            notice.location
        ),
        ExportNoticeKind::CellTextTruncated => {
            "Some cell text was cut off at Excel's 32,767 character limit.".to_owned()
        }
        ExportNoticeKind::FormulaTooLong => {
            "A formula was too long for Excel, so its value was saved instead.".to_owned()
        }
        ExportNoticeKind::ColumnWidthClamped => {
            "A column width was adjusted to fit Excel's limits.".to_owned()
        }
        ExportNoticeKind::FrozenPanesClamped => {
            "Frozen panes were reduced to fit Excel's limits.".to_owned()
        }
        ExportNoticeKind::DateFormatAdded => {
            "Dates were given a date format so they read as dates in Excel.".to_owned()
        }
        ExportNoticeKind::DatePrecision => {
            "A date or time could not be saved exactly in Excel.".to_owned()
        }
        ExportNoticeKind::DateOutOfRange => {
            "A date is outside the range Excel can store.".to_owned()
        }
        ExportNoticeKind::KeptValueExternalWorkbook => {
            "A kept formula refers to another workbook, so its value was saved instead.".to_owned()
        }
        ExportNoticeKind::KeptValueNotWritten => {
            "A kept formula was saved as its value instead of a formula.".to_owned()
        }
        ExportNoticeKind::FormulaResultMissing => {
            "A formula had no calculated result to save.".to_owned()
        }
        ExportNoticeKind::FormulaErrorUnsupported => {
            "A formula's error is not one Excel understands.".to_owned()
        }
        ExportNoticeKind::StyleRangeTooLarge => {
            "Some formatting applies to too many cells for Excel, so it was left out.".to_owned()
        }
        ExportNoticeKind::NumberFormatTooLong => {
            "A number format was too long for Excel, so it was left out.".to_owned()
        }
        ExportNoticeKind::CsvFormulaPrefix => {
            let count = formula_like.unwrap_or_else(|| {
                notice
                    .detail
                    .split_whitespace()
                    .next()
                    .and_then(|word| word.parse::<usize>().ok())
                    .unwrap_or(0)
            });
            if count == 1 {
                "1 text cell looks like a formula to other apps and was written as shown."
                    .to_owned()
            } else {
                format!(
                    "{count} text cells look like formulas to other apps and were written as shown."
                )
            }
        }
        ExportNoticeKind::CalculationFailed => {
            "Formulas could not be calculated, so their results were not saved to Excel.".to_owned()
        }
    }
}

fn export_done_lines(report: &ExportReport) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for notice in report.notices.iter() {
        let sentence = export_notice_sentence(notice, report.formula_like_text_cells);
        if !lines.contains(&sentence) {
            lines.push(sentence);
        }
    }
    if report.recalculate_on_load {
        lines.push("Excel will calculate the formulas again when it opens the file.".to_owned());
    }
    if lines.len() > 6 {
        lines.truncate(6);
        lines.push("And more export notices.".to_owned());
    }
    if report.truncated {
        lines.push("Some export report details were left out.".to_owned());
    }
    if lines.is_empty() {
        lines.push("Nothing needed changing.".to_owned());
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

    /// Whether exporting the open Page applies to the current screen.
    #[must_use]
    pub fn page_export_applicable(&self) -> bool {
        self.active_view == ActiveView::Editor && self.doc.is_some()
    }

    fn active_page_snapshot(&self) -> Option<Page> {
        let doc = self.doc.as_ref()?;
        let trimmed = doc.title_edit.text.trim();
        let title = if trimmed.is_empty() {
            doc.initial_title.clone()
        } else {
            trimmed.to_owned()
        };
        Some(Page {
            path: doc.path.clone(),
            title,
            rev: doc.rev,
            frontmatter: doc.build_frontmatter(),
            blocks: doc.to_core_blocks(),
        })
    }

    /// Queues the save dialog for exporting the open Page as HTML or PDF.
    pub fn request_page_export(&mut self, format: PageExportFormat) -> bool {
        if !self.page_export_applicable() {
            self.status_notice = Some("Open a Page to export".to_owned());
            return false;
        }
        if self.file_transfer.modal.is_some() || self.file_transfer.pending_action.is_some() {
            return false;
        }
        self.close_other_overlays_for_file();
        self.file_transfer.pending_action = Some(PendingFileAction::PickPageExport { format });
        true
    }

    /// Requests exporting the open Page through the native save dialog.
    pub fn export_active_page(&mut self, format: PageExportFormat, _tx: &mut Tx) -> bool {
        self.request_page_export(format)
    }

    /// Exports the open Page directly to `dest` (used by tests and headless flows).
    pub fn export_active_page_to(&mut self, format: PageExportFormat, dest: PathBuf) -> bool {
        let Some(page) = self.active_page_snapshot() else {
            self.status_notice = Some("Open a Page to export".to_owned());
            return false;
        };
        match generate_and_write_page_export(&page, format, &dest) {
            Ok(bytes) => {
                let file_name = dest
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dest.display().to_string());
                self.status_notice = Some(format!("Exported {file_name} ({bytes} bytes)"));
                true
            }
            Err(message) => {
                self.status_notice = Some(format!("Export failed: {message}"));
                false
            }
        }
    }

    fn start_page_export_job(&mut self, format: PageExportFormat, dest: PathBuf) {
        let Some(page) = self.active_page_snapshot() else {
            self.status_notice = Some("Open a Page to export".to_owned());
            return;
        };
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let dest_for_result = dest.clone();
        self.rt.spawn_blocking(move || {
            let result = generate_and_write_page_export(&page, format, &dest)
                .map(|bytes| (dest_for_result, format, bytes));
            let _ = tx.send(AppMsg::PageExported(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    fn handle_page_export_choice(&mut self, format: PageExportFormat, choice: &SaveFileChoice) {
        let mut dest = choice.path.clone();
        let expected = format.extension();
        let extension = dest
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        if extension.as_deref() != Some(expected) {
            dest.set_extension(expected);
        }
        self.start_page_export_job(format, dest);
    }

    /// Shows the outcome of a background Page export in the status notice.
    pub(crate) fn apply_page_exported(
        &mut self,
        result: Result<(PathBuf, PageExportFormat, usize), String>,
    ) {
        match result {
            Ok((dest, _format, bytes)) => {
                let file_name = dest
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dest.display().to_string());
                self.status_notice = Some(format!("Exported {file_name} ({bytes} bytes)"));
            }
            Err(message) => {
                self.status_notice = Some(format!("Export failed: {message}"));
            }
        }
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
            // Dropped Folders are classified here so the UI thread never touches the disk.
            let result = if path.is_dir() {
                Err(FOLDER_DROP_ERROR.to_owned())
            } else {
                rain_core::plan_import_file_with_options(&path, &options)
                    .map_err(|error| error.message)
            };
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
            Err(reason) if reason == FOLDER_DROP_ERROR => {
                let name = self
                    .import_modal()
                    .map(|modal| modal.source_name.clone())
                    .unwrap_or_else(|| source_name.to_owned());
                self.show_file_message(
                    "Folders cannot be imported",
                    format!("{name} is a folder, not an .xlsx or .csv file."),
                    "Drop an .xlsx or .csv file on the sidebar or a Folder.",
                );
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
                    self.settings.collapsed_folders = (*self.collapsed_folders).clone();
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
        let result_refusal = self
            .spreadsheet
            .chrome
            .result_refusal
            .as_ref()
            .filter(|refusal| refusal.path == path);
        if self.spreadsheet.edit.kept_warning.is_some()
            || !self.spreadsheet.edit.conflicts.is_empty()
            || self.spreadsheet.edit.failed_edit.is_some()
            || result_refusal.is_some()
        {
            let reason = if let Some(warning) = &self.spreadsheet.edit.kept_warning {
                format!(
                    "{}!{} would change another formula's result; resolve it first.",
                    warning.sheet,
                    warning.cell.to_a1()
                )
            } else if !self.spreadsheet.edit.conflicts.is_empty() {
                "Resolve the Spreadsheet cell conflict first.".to_owned()
            } else if let Some(refusal) = result_refusal {
                format!("A Spreadsheet change was refused: {}", refusal.message)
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
                let size = human_export_size(bytes_len);
                let folder = export_folder_name(&dest);
                let summary = match report.format {
                    ExportFormat::Csv => format!(
                        "Saved Sheet {} as {file_name} in {folder} ({size})",
                        sheet.as_deref().unwrap_or("?"),
                    ),
                    ExportFormat::Xlsx => format!("Saved {file_name} in {folder} ({size})"),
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
        *self.file_transfer = FileTransferState {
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
            } else if self.spreadsheet.edit.kept_warning.is_some()
                || !self.spreadsheet.edit.conflicts.is_empty()
                || self.spreadsheet.edit.failed_edit.is_some()
                || self.spreadsheet.edit.has_failed_for(&wait.path)
                || self
                    .spreadsheet
                    .chrome
                    .result_refusal
                    .as_ref()
                    .is_some_and(|refusal| refusal.path == wait.path)
            {
                let reason =
                    if let Some(warning) = &self.spreadsheet.edit.kept_warning {
                        format!(
                            "{}!{} would change another formula's result; resolve it first.",
                            warning.sheet,
                            warning.cell.to_a1()
                        )
                    } else if !self.spreadsheet.edit.conflicts.is_empty() {
                        "Resolve the Spreadsheet cell conflict first.".to_owned()
                    } else if let Some(refusal) = self
                        .spreadsheet
                        .chrome
                        .result_refusal
                        .as_ref()
                        .filter(|refusal| refusal.path == wait.path)
                    {
                        format!("A Spreadsheet change was refused: {}", refusal.message)
                    } else {
                        self.spreadsheet.edit.failure.clone().unwrap_or_else(|| {
                            "The last Spreadsheet change was not saved.".to_owned()
                        })
                    };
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
                PendingFileAction::PickPageExport { format } => {
                    let page_stem = self
                        .doc
                        .as_ref()
                        .map(|doc| doc.path.file_stem().to_owned())
                        .unwrap_or_else(|| "Page".to_owned());
                    let options = page_export_dialog_options(format, &page_stem);
                    tx.save_file_with_filter(options, move |app: &mut RainApp, result, _tx| {
                        match result {
                            Ok(Some(choice)) => app.handle_page_export_choice(format, &choice),
                            Ok(None) => {}
                            Err(error) => {
                                app.status_notice =
                                    Some(format!("Cannot open the save dialog: {error}"));
                            }
                        }
                    });
                }
            }
        }
        changed
    }
}
