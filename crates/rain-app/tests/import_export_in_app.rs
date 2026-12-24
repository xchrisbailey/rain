use std::collections::BTreeSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, AppMsg, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::sheet_files::{ImportModalState, import_summary_line};
use rain_client::RainClient;
use rain_core::{
    AppSettings, ConnectionMode, FolderPath, NoticeKind, Spreadsheet, SpreadsheetPath,
};

use rain_server::{RainServer, ServerConfig, ServerHandle};
use rune::{App, Env, FileDialogKind, Key, KeyEvent, Mods, Runtime, SaveFileChoice};
use tempfile::TempDir;
use tokio::runtime::Builder;

const GROUPS_XLSX: &[u8] = include_bytes!("fixtures/import_groups.xlsx");
const REPORT_GROUPS_XLSX: &[u8] = include_bytes!("fixtures/report_groups.xlsx");
const EXPENSES_CSV: &str = "Date;Description;Amount;Balance;Code\n2024-01-05;Rent;\"-1.450,00\";\"2.540,00\";00412\n2024-02-05;Groceries;\"-512,40\";\"2.027,60\";00413\n";

struct Harness {
    root: TempDir,
    vault: PathBuf,
    tokio_rt: Arc<tokio::runtime::Runtime>,
    client: RainClient,
    rt: Runtime<RainApp>,
    server: Option<ServerHandle>,
}

fn walk_files(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".rain" {
            continue;
        }
        if path.is_dir() {
            walk_files(&path, out);
        } else if let Ok(bytes) = fs::read(&path) {
            out.push((path.to_string_lossy().into_owned(), bytes));
        }
    }
}

fn vault_snapshot(vault: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    walk_files(vault, &mut out);
    out.sort();
    out
}

impl Harness {
    fn start(
        files: &[(&str, &str)],
        folders: &[&str],
        remote: bool,
        settings: AppSettings,
    ) -> Self {
        let root = TempDir::new().unwrap();
        let vault = root.path().join("vault");
        fs::create_dir_all(&vault).unwrap();
        for (rel, contents) in files {
            let path = vault.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
        }
        let tokio_rt = Arc::new(
            Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap(),
        );
        let mut cfg = ServerConfig::new(vault.clone());
        cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        cfg.advertise_host = Some("127.0.0.1".into());
        cfg.seed_if_empty = false;
        cfg.enable_watcher = true;
        cfg.enable_calendar = false;
        let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
        let client = RainClient::new(handle.base_url(), handle.local_token());
        for folder in folders {
            let path = FolderPath::new(*folder).unwrap();
            tokio_rt
                .block_on(client.create_folder(&path, None, None))
                .unwrap();
        }
        let conn = ConnectionInfo {
            mode: if remote {
                ConnectionMode::Remote
            } else {
                ConnectionMode::Local
            },
            server_url: handle.base_url().to_owned(),
            ws_connected: false,
            embedded_server: None,
        };
        let settings_path = vault.join(".rain/settings.json");
        let app_state = RainApp::from_existing_client(
            Arc::clone(&tokio_rt),
            client.clone(),
            conn,
            settings,
            settings_path,
        )
        .unwrap();
        let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
            .with_state(app_state)
            .titlebar(app_titlebar())
            .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(80));
        Self {
            root,
            vault,
            tokio_rt,
            client,
            rt,
            server: Some(handle),
        }
    }

    fn stop(mut self) {
        if let Some(task) = self.rt.state.ws_task.take() {
            task.abort();
        }
        let server = self.server.take();
        let tokio_rt = Arc::clone(&self.tokio_rt);
        drop(self.rt);
        if let Some(server) = server {
            tokio_rt.block_on(server.shutdown());
        }
    }

    fn incoming_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let dir = self.root.path().join("incoming");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

fn pump_until(rt: &mut Runtime<RainApp>, label: &str, mut pred: impl FnMut(&RainApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::sleep(Duration::from_millis(12));
    }
}

fn wait_dialog(rt: &mut Runtime<RainApp>, expected: FileDialogKind) -> rune::FileDialogOptions {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.frame(1.0 / 60.0);
        if let Some((kind, options)) = rt.file_dialog() {
            assert_eq!(kind, expected, "wrong file dialog kind");
            let options = options.clone();
            return options;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for file dialog"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn send_cmd_shift(rt: &mut Runtime<RainApp>, ch: char) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut Runtime<RainApp>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn wait_import_report(rt: &mut Runtime<RainApp>) -> ImportModalState {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        rt.frame(1.0 / 60.0);
        if let Some(modal) = rt.state.import_modal()
            && modal.report_ready()
        {
            rt.frame(1.0 / 60.0);
            return rt.state.import_modal().unwrap().clone();
        }
        if let Some(message) = rt.state.file_message_modal() {
            panic!("import refused: {message:?}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for import report: modal={:?}",
            rt.state.file_transfer.modal
        );
        std::thread::sleep(Duration::from_millis(12));
    }
}

#[test]
fn import_report_has_all_groups_and_cancel_leaves_vault_and_source_unchanged() {
    let mut h = Harness::start(&[], &["Work"], false, AppSettings::default());
    let source = h.incoming_file("import_groups.xlsx", GROUPS_XLSX);
    let before_source = fs::read(&source).unwrap();
    let before_mtime = fs::metadata(&source).unwrap().modified().unwrap();
    let before_vault = vault_snapshot(&h.vault);

    // Import from Cmd+Shift+I (File menu shortcut) opens the native picker seam.
    send_cmd_shift(&mut h.rt, 'i');
    let options = wait_dialog(&mut h.rt, FileDialogKind::Open);
    assert!(
        options
            .filters
            .iter()
            .any(|(_, exts)| exts.iter().any(|e| e == "xlsx") && exts.iter().any(|e| e == "csv"))
    );
    h.rt.resolve_file_dialog(Some(source.clone())).unwrap();
    let modal = wait_import_report(&mut h.rt);

    let plan = modal.plan.as_ref().unwrap().clone();
    let report = &plan.report;
    assert!(
        !report.kept_values.is_empty(),
        "kept values missing: {report:?}"
    );
    assert!(
        report
            .result_differences
            .iter()
            .any(|d| d.formula.contains("1+1")),
        "result difference missing: {:?}",
        report.result_differences
    );
    assert!(
        report
            .changed
            .iter()
            .any(|n| n.kind == NoticeKind::MergedCells)
            && report
                .changed
                .iter()
                .any(|n| n.kind == NoticeKind::HiddenRows)
            && report
                .changed
                .iter()
                .any(|n| n.kind == NoticeKind::HiddenColumns)
            && report
                .changed
                .iter()
                .any(|n| n.kind == NoticeKind::HiddenSheet)
            && report
                .changed
                .iter()
                .any(|n| n.kind == NoticeKind::NamedRange),
        "changed groups missing: {:?}",
        report.changed
    );
    assert!(
        report.dropped.iter().any(|n| n.kind == NoticeKind::Chart)
            && report.dropped.iter().any(|n| n.kind == NoticeKind::Comment),
        "dropped groups missing: {:?}",
        report.dropped
    );
    assert!(!report.unknown.is_empty(), "unknown group missing");
    assert!(
        !report.sheet_renames.is_empty(),
        "sheet rename group missing"
    );

    // One-line summary first with Sheets, cells, formulas; all sections are shown.
    let summary_text =
        h.rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("import-summary"))
            .and_then(|e| e.text)
            .unwrap_or_default();
    assert_eq!(summary_text, import_summary_line(&plan));
    assert!(
        summary_text.contains("Sheets")
            && summary_text.contains("cells")
            && summary_text.contains("formulas"),
        "summary wrong: {summary_text:?}"
    );
    for key in [
        "import-section-results",
        "import-section-kept",
        "import-section-changed",
        "import-section-left-out",
        "import-section-not-recognised",
        "import-name-input",
        "import-folder-button",
        "import-confirm",
        "import-cancel",
    ] {
        assert!(
            h.rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some(key)),
            "missing report element {key}"
        );
    }
    // Details open on clicking a group row; technical notes stay out of the dialog.
    assert!(
        h.rt.elements()
            .iter()
            .all(|e| e.key.as_deref() != Some("import-section-notes"))
    );
    let group_key = "import-group-changed-0";
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(group_key))
    );
    h.rt.click(group_key);
    h.rt.frame(1.0 / 60.0);
    assert!(
        h.rt.elements().iter().any(|e| e
            .key
            .as_deref()
            .is_some_and(|k| k.starts_with("import-detail-changed-0-"))),
        "group details did not open"
    );

    // Keyboard focus stays inside the modal.
    for _ in 0..6 {
        send_key(&mut h.rt, Key::Tab, Mods::default());
    }
    let focused: Vec<String> =
        h.rt.elements()
            .into_iter()
            .filter(|e| e.focused)
            .map(|e| e.path)
            .collect();
    assert!(
        focused.iter().all(|path| path.contains("import-modal")),
        "focus escaped the import dialog: {focused:?}"
    );

    // Escape cancels; nothing was saved and the source was not touched.
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "import cancelled", |app| {
        app.file_transfer.modal.is_none()
    });
    assert_eq!(vault_snapshot(&h.vault), before_vault);
    assert_eq!(fs::read(&source).unwrap(), before_source);
    assert_eq!(
        fs::metadata(&source).unwrap().modified().unwrap(),
        before_mtime
    );
    assert!(!h.vault.join("import_groups.sheet").exists());
    h.stop();
}

#[test]
fn import_success_opens_spreadsheet_and_shows_its_folder_with_name_conflict_handling() {
    let existing = "# rain-spreadsheet 1\n\n@sheet Old\n@rows 1\nx\n";
    let settings = AppSettings {
        collapsed_folders: BTreeSet::from(["Work".to_owned()]),
        ..AppSettings::default()
    };
    let mut h = Harness::start(
        &[("Work/import_groups.sheet", existing)],
        &["Work"],
        false,
        settings,
    );
    assert!(h.rt.state.collapsed_folders.contains("Work"));
    let source = h.incoming_file("import_groups.xlsx", GROUPS_XLSX);
    let before_source = fs::read(&source).unwrap();
    let before_mtime = fs::metadata(&source).unwrap().modified().unwrap();

    h.rt.update(|app, _tx| {
        app.request_import_into(Some(FolderPath::new("Work").unwrap()));
    });
    wait_dialog(&mut h.rt, FileDialogKind::Open);
    h.rt.resolve_file_dialog(Some(source.clone())).unwrap();
    let modal = wait_import_report(&mut h.rt);

    // A taken default name gets the same free suffix as the CLI.
    assert_eq!(modal.name.text, "import_groups (2)");
    assert_eq!(modal.folder.as_ref().map(FolderPath::as_str), Some("Work"));

    // Typing a taken name shows the CLI-style error and disables Import.
    h.rt.update(|app, _tx| {
        let modal = app.import_modal_mut();
        modal.name.replace_text("import_groups".to_owned());
        modal.name_auto = false;
    });
    h.rt.frame(1.0 / 60.0);
    let error =
        h.rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("import-error"))
            .and_then(|e| e.text)
            .unwrap_or_default();
    assert!(
        error.contains("already exists") || error.contains("exists") || !error.is_empty(),
        "expected taken-name error, got {error:?}"
    );
    let confirm_label =
        h.rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("import-confirm"))
            .and_then(|e| e.label)
            .unwrap_or_default();
    assert_eq!(confirm_label, "Import");
    // Clicking the disabled Import button does nothing.
    h.rt.click("import-confirm");
    h.rt.frame(1.0 / 60.0);
    assert!(h.rt.state.import_modal().is_some());

    // Renaming allows Import; the Spreadsheet opens and its Folder is expanded in the sidebar.
    h.rt.update(|app, _tx| {
        app.import_modal_mut()
            .name
            .replace_text("Budget".to_owned());
    });
    h.rt.frame(1.0 / 60.0);
    h.rt.click("import-confirm");
    pump_until(&mut h.rt, "imported spreadsheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("Work/Budget.sheet")
            && app.spreadsheet.overview.is_some()
    });
    assert!(h.vault.join("Work/Budget.sheet").is_file());
    assert!(!h.rt.state.collapsed_folders.contains("Work"));
    h.rt.frame(1.0 / 60.0);
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sidebar-spreadsheet-Work/Budget.sheet")),
        "imported spreadsheet row missing in sidebar"
    );
    // The source is unchanged.
    assert_eq!(fs::read(&source).unwrap(), before_source);
    assert_eq!(
        fs::metadata(&source).unwrap().modified().unwrap(),
        before_mtime
    );
    h.stop();
}

#[test]
fn csv_import_notes_and_all_text_option_updates_report() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    let source = h.incoming_file("expenses.csv", EXPENSES_CSV.as_bytes());
    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let modal = wait_import_report(&mut h.rt);
    let plan = modal.plan.as_ref().unwrap().clone();
    assert_eq!(plan.report.format, rain_core::ImportFormat::Csv);
    assert_eq!(modal.summary, "1 Sheet · 15 cells · 0 formulas");
    let expected_lines = [
        "Column A, Date, was read as dates.",
        "Column C, Amount, was read as numbers with a decimal comma.",
        "Column D, Balance, was read as numbers with a decimal comma.",
        "Column E, Code, was kept as text: its heading looks like an ID, so numbers with leading zeros stay as written.",
    ];
    for (index, expected) in expected_lines.iter().enumerate() {
        assert_eq!(
            element_text(&h.rt, &format!("import-csv-line-{index}")),
            *expected,
            "csv line {index}"
        );
    }
    assert!(
        h.rt.elements()
            .iter()
            .all(|e| e.key.as_deref() != Some("import-note-0")),
        "technical notes should not be in the dialog"
    );
    let checkbox =
        h.rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("import-csv-all-text"))
            .unwrap();
    assert_eq!(checkbox.label.as_deref(), Some("Keep everything as text"));
    assert!(
        h.rt.elements()
            .iter()
            .filter_map(|e| e.text.as_deref())
            .all(|text| !text.contains("boolean") && !text.contains("CSV encoding")),
        "technical wording leaked into the dialog"
    );
    let first_date = rain_core::CellRef::parse_a1("A2").unwrap();
    assert!(matches!(
        plan.spreadsheet.sheets[0].cells.get(&first_date),
        Some(rain_core::CellValue::Date(_))
    ));

    h.rt.click("import-csv-all-text");
    pump_until(&mut h.rt, "all-text replan", |app| {
        app.import_modal().is_some_and(|modal| {
            modal.report_ready()
                && modal
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.report.format == rain_core::ImportFormat::Csv)
                && modal.plan.as_ref() != Some(&plan)
        })
    });
    h.rt.frame(1.0 / 60.0);
    let after = h.rt.state.import_modal().unwrap().clone();
    assert!(after.csv_all_text);
    assert_eq!(
        element_text(&h.rt, "import-csv-line-0"),
        "All cells were kept as text."
    );
    let after_plan = after.plan.as_ref().unwrap();
    assert!(matches!(
        after_plan.spreadsheet.sheets[0].cells.get(&first_date),
        Some(rain_core::CellValue::Text(text)) if text == "2024-01-05"
    ));
    // Toggle back restores converted values and the conversion lines.
    h.rt.click("import-csv-all-text");
    pump_until(&mut h.rt, "all-text reverted", |app| {
        app.import_modal().is_some_and(|modal| {
            modal.report_ready()
                && !modal.csv_all_text
                && modal.plan.as_ref().is_some_and(|plan| {
                    matches!(
                        plan.spreadsheet.sheets[0].cells.get(&first_date),
                        Some(rain_core::CellValue::Date(_))
                    )
                })
        })
    });
    h.rt.frame(1.0 / 60.0);
    assert_eq!(
        element_text(&h.rt, "import-csv-line-0"),
        "Column A, Date, was read as dates."
    );
    h.stop();
}

#[test]
fn report_dialog_uses_plain_wording_for_report_groups() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    let source = h.incoming_file("report_groups.xlsx", REPORT_GROUPS_XLSX);
    h.rt.update(|app, _tx| app.begin_import_path(source, None));
    let _ = wait_import_report(&mut h.rt);
    h.rt.frame(1.0 / 60.0);
    let sections = [
        ("import-section-results", "Results that differ"),
        ("import-section-kept", "Formulas kept as results"),
        ("import-section-changed", "Changed"),
        ("import-section-left-out", "Left out"),
        ("import-section-not-recognised", "Not recognised"),
    ];
    for (key, title) in sections {
        assert_eq!(element_text(&h.rt, key), title, "section {key}");
    }
    let labels: Vec<String> = [
        "import-group-results-0",
        "import-group-kept-0",
        "import-group-changed-0",
        "import-group-changed-1",
        "import-group-changed-2",
        "import-group-left-out-0",
        "import-group-left-out-1",
        "import-group-not-recognised-0",
    ]
    .into_iter()
    .map(|key| element_label(&h.rt, key))
    .collect();
    assert_eq!(
        labels,
        vec![
            "1 result differs from Excel's. Rain calculates it as 2, Excel had 999 (Data!D1).",
            "1 formula uses FOOBAR, which Rain can't calculate. Its last result from Excel is kept (Data!C1).",
            "Sheet \" Good \" is now named \"Good\" because Sheet names can't start or end with a space.",
            "Merged cells were split: Data!A1:B1.",
            "1 hidden row is now visible in Data.",
            "1 chart was left out.",
            "1 comment was left out.",
            "1 part of the file was not recognised.",
        ]
    );
    let visible_words: Vec<String> =
        h.rt.elements()
            .into_iter()
            .filter_map(|e| e.text.or(e.label))
            .collect();
    for text in &visible_words {
        for banned in [
            "xl/",
            "chart1",
            "engine",
            "boolean",
            "delimiter",
            "encoding",
        ] {
            assert!(!text.contains(banned), "{banned} appeared in {text:?}");
        }
    }
    // Opening a line reveals its technical detail.
    h.rt.click("import-group-left-out-0");
    h.rt.frame(1.0 / 60.0);
    let detail = element_text(&h.rt, "import-detail-left-out-0-0");
    assert!(
        detail.contains("xl/charts/chart1.xml"),
        "detail should keep bug-report location: {detail:?}"
    );
    no_overflows(&h.rt, "report groups dialog");
    h.stop();
}

#[test]
fn import_fields_match_with_border_focus_ring_and_taken_name_error() {
    let existing = "# rain-spreadsheet 1

@sheet Data
@rows 1
old
";
    let mut h = Harness::start(
        &[("report_groups.sheet", existing)],
        &["Work"],
        false,
        AppSettings::default(),
    );
    let source = h.incoming_file("report_groups.xlsx", REPORT_GROUPS_XLSX);
    h.rt.update(|app, _tx| app.begin_import_path(source, None));
    let _ = wait_import_report(&mut h.rt);
    h.rt.frame(1.0 / 60.0);
    let palette = rain_app::ui::theme::ThemePalette::for_theme(
        h.rt.state.settings.theme_preset,
        h.rt.state.settings.theme,
        true,
    );
    let elements = h.rt.elements();
    let name = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("import-name-input"))
        .unwrap();
    let folder = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("import-folder-button"))
        .unwrap();
    assert_eq!(name.effective_fill, Some(palette.surface), "Name fill");
    assert_eq!(folder.effective_fill, Some(palette.surface), "Folder fill");
    assert_eq!(name.border_color, Some(palette.border), "Name border");
    assert_eq!(folder.border_color, Some(palette.border), "Folder border");
    assert!(name.focused, "Name field should be focused on open");

    // Taken name shows the error state and gives the Name field a danger border.
    h.rt.update(|app, _tx| {
        let modal = app.import_modal_mut();
        modal.name.replace_text("report_groups".to_owned());
        modal.name_auto = false;
    });
    h.rt.frame(1.0 / 60.0);
    assert_eq!(
        element_text(&h.rt, "import-error"),
        "A Spreadsheet named \"report_groups.sheet\" already exists. Choose another name."
    );
    let elements = h.rt.elements();
    let name = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("import-name-input"))
        .unwrap();
    let folder = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("import-folder-button"))
        .unwrap();
    assert_eq!(name.border_color, Some(palette.danger), "Name error border");
    assert_eq!(name.effective_fill, folder.effective_fill);
    assert_eq!(name.effective_fill, Some(palette.surface));
    assert!(
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some("import-confirm"))
            .is_some_and(|e| e.disabled)
    );
    no_overflows(&h.rt, "taken name error state");
    h.stop();
}

#[test]
fn refused_files_show_reason_and_advice() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());

    // Password-protected (OLE compound file header).
    let locked = h.incoming_file("locked.xlsx", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1rest");
    h.rt.update(|app, _tx| app.begin_import_path(locked, None));
    pump_until(&mut h.rt, "refused import", |app| {
        app.file_message_modal().is_some()
    });
    let message = h.rt.state.file_message_modal().unwrap().clone();
    assert!(
        message.reason.to_lowercase().contains("password"),
        "reason: {}",
        message.reason
    );
    assert!(
        message.advice.to_lowercase().contains("password"),
        "advice: {}",
        message.advice
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("file-message-reason"))
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("file-message-advice"))
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("file-message-choose"))
    );
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "message closed", |app| {
        app.file_transfer.modal.is_none()
    });

    // Damaged xlsx.
    let damaged = h.incoming_file("damaged.xlsx", b"not a zip");
    h.rt.update(|app, _tx| app.begin_import_path(damaged, None));
    pump_until(&mut h.rt, "damaged refused", |app| {
        app.file_message_modal().is_some()
    });
    let message = h.rt.state.file_message_modal().unwrap().clone();
    assert!(
        !message.reason.is_empty() && !message.advice.is_empty(),
        "damaged reason/advice missing: {message:?}"
    );
    send_key(&mut h.rt, Key::Escape, Mods::default());

    // Unsupported type from a drop.
    let txt = h.incoming_file("notes.txt", b"hello");
    h.rt.update(|app, _tx| app.import_dropped_files(&[txt], None));
    pump_until(&mut h.rt, "unsupported refused", |app| {
        app.file_message_modal().is_some()
    });
    let message = h.rt.state.file_message_modal().unwrap().clone();
    assert!(
        message.reason.contains(".xlsx") || message.reason.contains("unsupported"),
        "reason: {}",
        message.reason
    );
    assert!(!message.advice.is_empty());
    h.stop();
}

fn no_overflows(rt: &Runtime<RainApp>, label: &str) {
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in {label}: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rain_app::smoke::traffic_light_overlaps(rt).is_empty(),
        "traffic overlaps in {label}"
    );
}

fn element_text(rt: &Runtime<RainApp>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.text)
        .unwrap_or_default()
}

fn element_label(rt: &Runtime<RainApp>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.label.or(e.text))
        .unwrap_or_default()
}

fn element_rect(rt: &Runtime<RainApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("element {key} not found"))
}

#[test]
fn dropped_file_imports_into_folder_or_root_with_visible_target_and_clear_refusals() {
    let mut h = Harness::start(
        &[("Page.md", "# Page\n")],
        &["Work"],
        false,
        AppSettings::default(),
    );
    let source = h.incoming_file("import_groups.xlsx", GROUPS_XLSX);
    h.rt.frame(1.0 / 60.0);
    let folder_rect = element_rect(&h.rt, "sidebar-folder-Work");
    let folder_pt = (
        folder_rect[0] + folder_rect[2] * 0.5,
        folder_rect[1] + folder_rect[3] * 0.5,
    );

    // Hovering a Folder with a Finder file shows a visible drop target and does not
    // start an in-app Page/Spreadsheet drag.
    h.rt.drag_files(vec![source.clone()], Some(folder_pt));
    h.rt.frame(1.0 / 60.0);
    h.rt.frame(1.0 / 60.0);
    assert_eq!(
        h.rt.state.file_transfer.file_drop_target,
        Some(rain_app::app::DropTarget::Folder(
            FolderPath::new("Work").unwrap()
        ))
    );
    assert!(h.rt.state.drag_over_target.is_none());
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sidebar-folder-file-drop-Work")),
        "folder drop target is not visible"
    );
    assert!(
        h.rt.elements().iter().filter(|e| !e.exiting).all(|e| {
            !matches!(
                e.key.as_deref(),
                Some("sidebar-folder-count-Work")
                    | Some("sidebar-folder-add-page-Work")
                    | Some("sidebar-folder-add-sheet-Work")
                    | Some("sidebar-folder-edit-Work")
            )
        }),
        "folder count and buttons should be hidden while a file is over the row"
    );
    no_overflows(&h.rt, "folder file-drop target");

    // Dropping there begins planning into that Folder.
    h.rt.drop_files(vec![source.clone()], Some(folder_pt));
    pump_until(&mut h.rt, "folder drop planning starts", |app| {
        app.import_modal().is_some()
    });
    let modal = h.rt.state.import_modal().unwrap().clone();
    assert_eq!(modal.folder.as_ref().map(FolderPath::as_str), Some("Work"));
    assert!(h.rt.state.drag_over_target.is_none());
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "drop import cancelled", |app| {
        app.file_transfer.modal.is_none()
    });
    assert!(!h.vault.join("Work/import_groups.sheet").exists());

    // Hovering the sidebar root shows the root drop target.
    h.rt.frame(1.0 / 60.0);
    let root_rect = element_rect(&h.rt, "sidebar-tree");
    let root_pt = (root_rect[0] + 20.0, root_rect[1] + 8.0);
    h.rt.drag_files(vec![source.clone()], Some(root_pt));
    h.rt.frame(1.0 / 60.0);
    h.rt.frame(1.0 / 60.0);
    assert_eq!(
        h.rt.state.file_transfer.file_drop_target,
        Some(rain_app::app::DropTarget::Root)
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sidebar-file-drop-root")),
        "root drop target is not visible"
    );
    no_overflows(&h.rt, "root file-drop target");
    h.rt.drop_files(vec![source.clone()], Some(root_pt));
    pump_until(&mut h.rt, "root drop planning starts", |app| {
        app.import_modal().is_some()
    });
    assert_eq!(h.rt.state.import_modal().unwrap().folder, None);
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "root drop cancelled", |app| {
        app.file_transfer.modal.is_none()
    });

    // Several files, a Folder and an unsupported type each give a clear message.
    h.rt.update(|app, _tx| {
        app.import_dropped_files(
            &[source.clone(), source.clone()],
            Some(FolderPath::new("Work").unwrap()),
        );
    });
    pump_until(&mut h.rt, "multi-file message", |app| {
        app.file_message_modal().is_some()
    });
    let message = h.rt.state.file_message_modal().unwrap().clone();
    assert!(message.reason.contains("2 files"), "{}", message.reason);
    send_key(&mut h.rt, Key::Escape, Mods::default());

    h.rt.update(|app, _tx| {
        app.import_dropped_files(&[h.root.path().join("incoming")], None);
    });
    pump_until(&mut h.rt, "folder message", |app| {
        app.file_message_modal().is_some()
    });
    let message = h.rt.state.file_message_modal().unwrap().clone();
    assert!(message.title.contains("Folders"), "{}", message.title);
    send_key(&mut h.rt, Key::Escape, Mods::default());

    let txt = h.incoming_file("notes.txt", b"hello");
    h.rt.update(|app, _tx| app.import_dropped_files(&[txt], None));
    pump_until(&mut h.rt, "unsupported message", |app| {
        app.file_message_modal().is_some()
    });
    h.stop();
}

#[test]
fn import_original_change_while_report_open_is_never_rewritten() {
    let mut h = Harness::start(&[], &["Work"], false, AppSettings::default());
    let source = h.incoming_file("import_groups.xlsx", GROUPS_XLSX);
    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let _modal = wait_import_report(&mut h.rt);

    // An external process changes the source while the report is open.
    std::thread::sleep(Duration::from_millis(20));
    let external_bytes = b"changed externally while report open";
    fs::write(&source, external_bytes).unwrap();
    let external_mtime = fs::metadata(&source).unwrap().modified().unwrap();

    h.rt.click("import-confirm");
    pump_until(&mut h.rt, "import saved after external change", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("import_groups.sheet")
            && app.spreadsheet.overview.is_some()
    });
    // The planned content came from the earlier read; the source itself keeps the
    // external bytes and modification time.
    assert_eq!(fs::read(&source).unwrap(), external_bytes);
    assert_eq!(
        fs::metadata(&source).unwrap().modified().unwrap(),
        external_mtime
    );
    let saved = fs::read_to_string(h.vault.join("import_groups.sheet")).unwrap();
    assert!(saved.contains("@sheet"));
    h.stop();
}

#[test]
fn import_save_failures_stay_in_dialog_with_reason_and_retry() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    let csv = "Name,Amount\nRent,1450\n";
    let source = h.incoming_file("money.csv", csv.as_bytes());
    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let modal = wait_import_report(&mut h.rt);
    assert_eq!(modal.name.text, "money");

    // Someone else creates the same file while the report is open.
    let taken = SpreadsheetPath::new("money.sheet").unwrap();
    h.tokio_rt
        .block_on(h.client.create_spreadsheet(&taken, None))
        .unwrap();
    h.rt.click("import-confirm");
    pump_until(&mut h.rt, "name-taken save failure shown", |app| {
        app.import_modal()
            .is_some_and(|modal| !modal.saving && modal.error.is_some())
    });
    assert!(h.rt.state.import_modal().is_some());
    let error = element_text(&h.rt, "import-error");
    assert!(
        error.contains("already exists")
            || error.contains("exists")
            || error.contains("Could not save"),
        "error text: {error:?}"
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("import-confirm"))
    );
    let label =
        h.rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("import-confirm"))
            .and_then(|e| e.label)
            .unwrap_or_default();
    assert_eq!(label, "Try Again");
    // The sheet opens even though the row shows an error and the dialog stays open.
    assert!(h.rt.state.spreadsheet.path.as_ref() != Some(&taken));
    assert!(h.rt.state.import_modal().unwrap().error.is_some());

    // Renaming and trying again succeeds.
    h.rt.update(|app, _tx| {
        app.import_modal_mut()
            .name
            .replace_text("money2".to_owned());
    });
    h.rt.frame(1.0 / 60.0);
    h.rt.click("import-confirm");
    pump_until(&mut h.rt, "retry import saved", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("money2.sheet")
            && app.spreadsheet.overview.is_some()
    });
    assert!(h.vault.join("money2.sheet").is_file());
    h.stop();

    // Server gone: the dialog stays with the connection reason and Import can be tried again.
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    let source = h.incoming_file("money.csv", csv.as_bytes());
    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let _modal = wait_import_report(&mut h.rt);
    let server = h.server.take().unwrap();
    h.tokio_rt.block_on(server.shutdown());
    h.rt.click("import-confirm");
    pump_until(&mut h.rt, "server-gone save failure shown", |app| {
        app.import_modal()
            .is_some_and(|modal| !modal.saving && modal.error.is_some())
    });
    let error = element_text(&h.rt, "import-error");
    assert!(
        error.to_lowercase().contains("could not save")
            || error.to_lowercase().contains("connection"),
        "error text: {error:?}"
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("import-confirm"))
    );
    assert!(!h.vault.join("money.sheet").exists());
    h.stop();
}

#[test]
fn import_planning_is_off_main_thread_cancellable_and_switch_safe() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    // A large CSV keeps planning busy long enough to observe the progress dialog.
    let mut csv = String::from("id,name,amount,date,note\n");
    for i in 0..3000 {
        csv.push_str(&format!(
            "{i},item{i},{}.50,2024-01-{:02},row {i}\n",
            i % 100,
            (i % 28) + 1
        ));
    }
    let source = h.incoming_file("large.csv", csv.as_bytes());
    let before = vault_snapshot(&h.vault);

    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    // begin_import_path returns before reading/planning the workbook.
    assert!(
        h.rt.state
            .import_modal()
            .is_some_and(|modal| modal.planning)
    );
    h.rt.frame(1.0 / 60.0);
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("import-progress-bar")),
        "progress sign missing while planning"
    );
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("import-cancel"))
    );
    no_overflows(&h.rt, "import planning dialog");

    // Cancel immediately; the late planning result is ignored and nothing is saved.
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "planning cancelled", |app| {
        app.file_transfer.modal.is_none()
    });
    for _ in 0..30 {
        h.rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vault_snapshot(&h.vault), before);

    // Switching vaults during planning clears the dialog and leaves the new vault clean.
    let new_vault = tempfile::TempDir::new().unwrap();
    let mut cfg = ServerConfig::new(new_vault.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    cfg.enable_watcher = true;
    cfg.enable_calendar = false;
    let new_server = h.tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let new_url = new_server.base_url().to_owned();
    let new_token = new_server.local_token().to_owned();

    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    h.rt.frame(1.0 / 60.0);
    let tx = h.rt.state.msg_tx.clone();
    tx.send(AppMsg::RemoteConnectedApply {
        url: new_url.clone(),
        token: new_token,
        device_id: None,
    })
    .unwrap();
    pump_until(&mut h.rt, "switched to other server", |app| {
        app.connection.server_url == new_url && app.file_transfer.modal.is_none()
    });
    for _ in 0..30 {
        h.rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!new_vault.path().join("large.sheet").exists());
    assert_eq!(vault_snapshot(&h.vault), before);
    h.tokio_rt.block_on(new_server.shutdown());

    // Closing the window during planning also leaves no Spreadsheet behind.
    h.rt.update(|app, _tx| {
        app.begin_import_path(source.clone(), None);
    });
    h.rt.frame(1.0 / 60.0);
    h.rt.update(|app, _tx| {
        assert!(app.handle_close_request());
        app.dismiss_file_overlays();
    });
    for _ in 0..30 {
        h.rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vault_snapshot(&h.vault), before);
    h.stop();
}

const BUDGET: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130\n@frozen rows=1\n@format A1:C1 bold\n@format B2:C4 \"$#,##0.00\"\n@rows 1\nName\tAmount\tDouble\nRent\t1450\t=B2*2\nFood\t600\t=B3*2\nNote\t'=1+1\t\n\n@sheet Summary\n@rows 1\nLabel\tTotal\nAll\t=Data!B2+Data!B3\n";

fn open_spreadsheet(h: &mut Harness, path: &str) {
    let path = SpreadsheetPath::new(path).unwrap();
    let p = path.clone();
    h.rt.update(move |app, _tx| app.open_spreadsheet(p));
    pump_until(&mut h.rt, "spreadsheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&path)
            && app.spreadsheet.overview.is_some()
            && app.spreadsheet.active_sheet_name().is_some()
    });
    h.rt.frame(1.0 / 60.0);
}

#[test]
fn export_dialog_choices_disabled_menu_messages_and_reimport_equality() {
    let mut h = Harness::start(
        &[("Budget.sheet", BUDGET)],
        &[],
        false,
        AppSettings::default(),
    );
    // No Spreadsheet open: export does not apply, palette omits it and the menu item is disabled.
    assert!(!h.rt.state.export_applicable());
    assert!(!h.rt.state.request_export());
    h.rt.frame(1.0 / 60.0);
    assert_eq!(h.rt.state.file_transfer.menu_export_enabled, Some(false));
    let entries = rain_app::ui::palette::build_entries(&h.rt.state);
    assert!(
        !entries.iter().any(|entry| matches!(
            entry,
            rain_app::ui::palette::PaletteEntry::Action(
                rain_app::ui::palette::PaletteAction::ExportSpreadsheet
            )
        )),
        "Export action should not apply with no Spreadsheet open"
    );
    #[cfg(target_os = "macos")]
    {
        let items = rain_app::commands::menu_items(false);
        let export = items
            .iter()
            .find(|item| item.item_id() == "file.export")
            .expect("export menu item");
        assert!(!export.is_enabled());
        let items = rain_app::commands::menu_items(true);
        let export = items
            .iter()
            .find(|item| item.item_id() == "file.export")
            .expect("export menu item");
        assert!(export.is_enabled());
    }
    // Import is always in the palette.
    assert!(entries.iter().any(|entry| matches!(
        entry,
        rain_app::ui::palette::PaletteEntry::Action(
            rain_app::ui::palette::PaletteAction::ImportFile
        )
    )));

    open_spreadsheet(&mut h, "Budget.sheet");
    assert!(h.rt.state.export_applicable());
    h.rt.frame(1.0 / 60.0);
    assert_eq!(h.rt.state.file_transfer.menu_export_enabled, Some(true));
    let entries = rain_app::ui::palette::build_entries(&h.rt.state);
    assert!(entries.iter().any(|entry| matches!(
        entry,
        rain_app::ui::palette::PaletteEntry::Action(
            rain_app::ui::palette::PaletteAction::ExportSpreadsheet
        )
    )));

    // Export to .xlsx through Cmd+Shift+E (File menu shortcut).
    let dest_dir = h.root.path().join("exports");
    fs::create_dir_all(&dest_dir).unwrap();
    let dest_xlsx = dest_dir.join("Budget.xlsx");
    send_cmd_shift(&mut h.rt, 'e');
    let options = wait_dialog(&mut h.rt, FileDialogKind::Save);
    assert_eq!(options.title, "Export Budget");
    assert_eq!(options.file_name.as_deref(), Some("Budget.xlsx"));
    assert_eq!(options.directory, rain_app::sheet_files::downloads_dir());
    assert_eq!(options.filters.len(), 2);
    assert!(options.filters[0].1.iter().any(|e| e == "xlsx"));
    assert!(options.filters[1].1.iter().any(|e| e == "csv"));
    assert!(
        options.message.as_deref().unwrap_or("").contains("Data"),
        "save dialog did not name the active Sheet: {:?}",
        options.message
    );
    assert!(
        format!("{:?}", options.filters).contains("Data"),
        "save dialog filters did not name the active Sheet: {:?}",
        options.filters
    );
    h.rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: dest_xlsx.clone(),
        filter_index: Some(0),
    }))
    .unwrap();
    pump_until(&mut h.rt, "xlsx export done modal", |app| {
        app.export_done_modal().is_some()
    });
    h.rt.frame(1.0 / 60.0);
    let bytes = fs::read(&dest_xlsx).unwrap();
    assert!(
        bytes.starts_with(b"PK"),
        "xlsx output is not a zip workbook"
    );
    let done = h.rt.state.export_done_modal().unwrap().clone();
    assert_eq!(
        done.summary, "Saved Budget.xlsx in exports (5 KB)",
        "{}",
        done.summary
    );
    assert!(!done.lines.is_empty());
    for key in [
        "export-done-modal",
        "export-done-summary",
        "export-show-in-finder",
        "export-done",
    ] {
        assert!(
            h.rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some(key)),
            "missing {key}"
        );
    }
    no_overflows(&h.rt, "export done message");
    h.rt.click("export-done");
    pump_until(&mut h.rt, "export message closed", |app| {
        app.file_transfer.modal.is_none()
    });

    // The exported .xlsx imports again to the same Spreadsheet as the original.
    h.rt.update(|app, _tx| app.begin_import_path(dest_xlsx.clone(), None));
    let modal = wait_import_report(&mut h.rt);
    let imported = modal.plan.as_ref().unwrap().spreadsheet.clone();
    let original = Spreadsheet::parse(BUDGET).unwrap();
    assert_eq!(
        imported, original,
        "exported xlsx did not import back to the original"
    );
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "reimport cancelled", |app| {
        app.file_transfer.modal.is_none()
    });

    // CSV exports only the open Sheet; Summary is active now.
    h.rt.update(|app, _tx| app.switch_sheet(1));
    pump_until(&mut h.rt, "Summary active", |app| {
        app.spreadsheet.active_sheet_name() == Some("Summary")
    });
    let dest_csv = dest_dir.join("Budget.csv");
    h.rt.update(|app, _tx| {
        assert!(app.request_export());
    });
    let options = wait_dialog(&mut h.rt, FileDialogKind::Save);
    assert!(
        options.message.as_deref().unwrap_or("").contains("Summary"),
        "CSV dialog did not name the open Sheet: {:?}",
        options.message
    );
    assert!(format!("{:?}", options.filters).contains("Summary"));
    h.rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: dest_csv.clone(),
        filter_index: Some(1),
    }))
    .unwrap();
    pump_until(&mut h.rt, "csv export done", |app| {
        app.export_done_modal().is_some()
    });
    let done = h.rt.state.export_done_modal().unwrap().clone();
    assert!(
        done.summary
            .starts_with("Saved Sheet Summary as Budget.csv in exports ("),
        "{}",
        done.summary
    );
    assert!(
        done.summary.ends_with(" KB)") || done.summary.ends_with(" bytes)"),
        "{}",
        done.summary
    );
    let csv = fs::read_to_string(&dest_csv).unwrap();
    assert!(
        csv.contains("Label,Total\r\nAll,2050\r\n"),
        "csv was {csv:?}"
    );
    h.rt.click("export-done");
    pump_until(&mut h.rt, "csv message closed", |app| {
        app.file_transfer.modal.is_none()
    });

    // CSV formula-like text is reported like the CLI and written as displayed.
    h.rt.update(|app, _tx| app.switch_sheet(0));
    pump_until(&mut h.rt, "Data active", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
    });
    let dest_formula = dest_dir.join("Data.csv");
    h.rt.update(|app, _tx| {
        assert!(app.request_export());
    });
    wait_dialog(&mut h.rt, FileDialogKind::Save);
    h.rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: dest_formula.clone(),
        filter_index: Some(1),
    }))
    .unwrap();
    pump_until(&mut h.rt, "formula-like csv export done", |app| {
        app.export_done_modal().is_some()
    });
    let done = h.rt.state.export_done_modal().unwrap().clone();
    let line_text = done.lines.join(" ");
    assert!(
        line_text
            .contains("1 text cell looks like a formula to other apps and was written as shown."),
        "formula-like notice missing: {line_text:?}"
    );
    let csv = fs::read_to_string(&dest_formula).unwrap();
    assert!(csv.contains("=1+1"), "csv was {csv:?}");
    assert!(
        csv.contains("Rent,\"$1,450.00\",\"$2,900.00\""),
        "csv was {csv:?}"
    );
    h.stop();
}

#[test]
fn export_saves_unsaved_typing_first_or_tells_the_person() {
    let mut h = Harness::start(
        &[("Budget.sheet", BUDGET)],
        &[],
        false,
        AppSettings::default(),
    );
    open_spreadsheet(&mut h, "Budget.sheet");
    // Type into an empty cell and immediately ask to export without pressing Enter.
    h.rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(4, 0));
    });
    h.rt.frame(1.0 / 60.0);
    for ch in "TypedValue".chars() {
        h.rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        h.rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        h.rt.state.spreadsheet.edit.mode,
        rain_app::spreadsheet_edit::EditMode::Replace,
        "typing did not start an edit"
    );
    h.rt.update(|app, _tx| {
        assert!(app.request_export());
        // The draft is committed and the save dialog waits for the save to settle.
        assert!(app.file_transfer.export_wait.is_some());
    });
    let dest = h.root.path().join("typed.csv");
    let options = wait_dialog(&mut h.rt, FileDialogKind::Save);
    assert!(options.filters[1].1.iter().any(|e| e == "csv"));
    h.rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: dest.clone(),
        filter_index: Some(1),
    }))
    .unwrap();
    pump_until(&mut h.rt, "typed export done", |app| {
        app.export_done_modal().is_some()
    });
    let csv = fs::read_to_string(&dest).unwrap();
    assert!(
        csv.contains("TypedValue"),
        "typed value was not saved first: {csv:?}"
    );

    // If the save cannot finish, the person is told and no dialog opens.
    let mut h2 = Harness::start(
        &[("Budget.sheet", BUDGET)],
        &[],
        false,
        AppSettings::default(),
    );
    open_spreadsheet(&mut h2, "Budget.sheet");
    let server = h2.server.take().unwrap();
    h2.tokio_rt.block_on(server.shutdown());
    h2.rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(4, 0));
    });
    h2.rt.frame(1.0 / 60.0);
    for ch in "Lost".chars() {
        h2.rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        h2.rt.frame(1.0 / 60.0);
    }
    h2.rt.update(|app, _tx| {
        assert!(app.request_export());
    });
    pump_until(&mut h2.rt, "unsaved export told", |app| {
        app.file_message_modal().is_some()
    });
    let message = h2.rt.state.file_message_modal().unwrap().clone();
    assert!(message.title.contains("saved"), "{}", message.title);
    assert!(h2.rt.file_dialog().is_none());
    h.stop();
    h2.stop();
}

#[test]
fn remote_server_import_and_export_use_local_source_and_destination() {
    let mut h = Harness::start(
        &[("Budget.sheet", BUDGET)],
        &["Work"],
        true,
        AppSettings::default(),
    );
    assert_eq!(h.rt.state.connection.mode, ConnectionMode::Remote);
    let source = h.incoming_file("remote.csv", b"Name,Amount\nRent,1450\n");
    h.rt.update(|app, _tx| {
        app.request_import_into(Some(FolderPath::new("Work").unwrap()));
    });
    wait_dialog(&mut h.rt, FileDialogKind::Open);
    h.rt.resolve_file_dialog(Some(source.clone())).unwrap();
    let modal = wait_import_report(&mut h.rt);
    assert_eq!(modal.folder.as_ref().map(FolderPath::as_str), Some("Work"));
    h.rt.click("import-confirm");
    pump_until(&mut h.rt, "remote import open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("Work/remote.sheet")
            && app.spreadsheet.overview.is_some()
    });
    assert!(h.vault.join("Work/remote.sheet").is_file());
    // Export through the remote server, written locally on this Mac.
    let dest = h.root.path().join("remote-export.csv");
    h.rt.update(|app, _tx| {
        assert!(app.request_export());
    });
    wait_dialog(&mut h.rt, FileDialogKind::Save);
    h.rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: dest.clone(),
        filter_index: Some(1),
    }))
    .unwrap();
    pump_until(&mut h.rt, "remote export done", |app| {
        app.export_done_modal().is_some()
    });
    assert!(dest.is_file());
    let csv = fs::read_to_string(&dest).unwrap();
    assert!(
        csv.contains("Name,Amount\r\nRent,1450\r\n"),
        "csv was {csv:?}"
    );
    h.stop();
}

#[test]
fn import_folder_picker_changes_destination_and_validation_blocks_empty_name() {
    let mut h = Harness::start(
        &[],
        &["Work", "Work/Finance"],
        false,
        AppSettings::default(),
    );
    let source = h.incoming_file("report.csv", b"a,b\n1,2\n");
    h.rt.update(|app, _tx| app.begin_import_path(source, None));
    let _ = wait_import_report(&mut h.rt);
    h.rt.click("import-folder-button");
    h.rt.frame(1.0 / 60.0);
    assert!(
        h.rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("import-folder-menu"))
    );
    h.rt.click("import-folder-option-Work");
    h.rt.frame(1.0 / 60.0);
    let modal = h.rt.state.import_modal().unwrap().clone();
    assert_eq!(modal.folder.as_ref().map(FolderPath::as_str), Some("Work"));
    assert_eq!(
        h.rt.state.import_destination().unwrap().as_str(),
        "Work/report.sheet"
    );
    // Empty name shows an error and Import is disabled.
    h.rt.update(|app, _tx| {
        app.import_modal_mut().name.replace_text("".to_owned());
        app.import_modal_mut().name_auto = false;
    });
    h.rt.frame(1.0 / 60.0);
    assert!(
        !element_text(&h.rt, "import-error").is_empty(),
        "empty name should show validation error"
    );
    h.rt.click("import-confirm");
    h.rt.frame(1.0 / 60.0);
    assert!(h.rt.state.import_modal().is_some());
    h.stop();
}

#[test]
fn import_report_with_hundreds_of_lines_scrolls_and_opens_details_fast() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    let mut report = rain_core::ImportReport {
        source: "Huge.xlsx".to_owned(),
        format: rain_core::ImportFormat::Xlsx,
        changed: Vec::new(),
        dropped: Vec::new(),
        unknown: Vec::new(),
        sheet_renames: Vec::new(),
        kept_values: Vec::new(),
        result_differences: Vec::new(),
        notes: Vec::new(),
        truncated: false,
        csv_columns: Vec::new(),
        csv_all_text: false,
    };
    for index in 0..600u32 {
        let cell = rain_core::CellRef::new((index % 5000) + 1, (index % 20) + 1);
        report.result_differences.push(rain_core::ResultDifference {
            sheet: "Data".to_owned(),
            cell,
            formula: format!("=A{} + 1", index + 1),
            saved: format!("{}", index + 1000),
            calculated: format!("{}", index),
            reason: None,
        });
        report.changed.push(rain_core::ImportNotice {
            kind: NoticeKind::MergedCells,
            location: format!("Data!A{}", index + 1),
            detail: "merged cells were split apart".to_owned(),
        });
    }
    let plan = Arc::new(rain_core::ImportPlan {
        report,
        spreadsheet: Spreadsheet::new(vec![]),
    });
    let summary = import_summary_line(&plan);
    let modal = ImportModalState {
        source_path: h.root.path().join("Huge.xlsx"),
        source_name: "Huge.xlsx".to_owned(),
        csv_all_text: false,
        plan: Some(plan),
        summary,
        planning: false,
        planning_task: None,
        saving: false,
        saving_task: None,
        fields_ready: true,
        name: rune::TextEdit::new("Huge"),
        name_auto: false,
        folder: None,
        folder_menu_open: false,
        error: None,
        expanded: BTreeSet::new(),
    };
    h.rt.update(move |app, _tx| {
        app.file_transfer.modal = Some(rain_app::sheet_files::FileModal::Import(Box::new(modal)));
        app.file_transfer.pending_focus = Some("import-name-input".to_owned());
    });
    let start = Instant::now();
    h.rt.frame(1.0 / 60.0);
    let first_frame = start.elapsed();
    assert!(
        first_frame < Duration::from_secs(1),
        "opening report took {first_frame:?}"
    );
    no_overflows(&h.rt, "huge import report");
    let scroll_axes =
        h.rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("import-report-scroll"))
            .map(|e| e.scroll_axes)
            .unwrap_or([false, false]);
    assert!(
        scroll_axes[1],
        "report body should scroll vertically; axes={scroll_axes:?}"
    );
    assert_eq!(
        element_text(&h.rt, "import-section-results"),
        "Results that differ"
    );
    assert_eq!(element_text(&h.rt, "import-section-changed"), "Changed");
    assert!(
        element_label(&h.rt, "import-group-results-0")
            .starts_with("600 results differ from Excel's."),
        "{}",
        element_label(&h.rt, "import-group-results-0")
    );

    // Opening a group with hundreds of lines stays responsive and caps long detail lists.
    let start = Instant::now();
    h.rt.click("import-group-results-0");
    h.rt.frame(1.0 / 60.0);
    let open_frame = start.elapsed();
    assert!(
        open_frame < Duration::from_secs(1),
        "opening details took {open_frame:?}"
    );
    let details =
        h.rt.elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("import-detail-results-0-"))
            })
            .count();
    assert!(
        details > 0 && details <= 250,
        "rendered {details} detail rows"
    );
    let texts: Vec<String> = h.rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        texts.iter().any(|text| text.contains("350 more")),
        "long detail list should say how many more lines there are"
    );
    no_overflows(&h.rt, "huge import report expanded");
    h.stop();
}

#[test]
fn export_done_message_uses_plain_size_folder_and_recalculation_words() {
    let sheet = "# rain-spreadsheet 1\n\n@sheet Data\n@kept C2 =WEBSERVICE(\"https://example.test\")\n@rows 1\nName\tValue\nA\t2\n";
    let mut h = Harness::start(
        &[("WithKept.sheet", sheet)],
        &[],
        false,
        AppSettings::default(),
    );
    open_spreadsheet(&mut h, "WithKept.sheet");
    let dest_dir = h.root.path().join("exports");
    fs::create_dir_all(&dest_dir).unwrap();
    let dest = dest_dir.join("WithKept.xlsx");
    h.rt.update(|app, _tx| {
        assert!(app.request_export());
    });
    wait_dialog(&mut h.rt, FileDialogKind::Save);
    h.rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: dest,
        filter_index: Some(0),
    }))
    .unwrap();
    pump_until(&mut h.rt, "kept export done", |app| {
        app.export_done_modal().is_some()
    });
    let done = h.rt.state.export_done_modal().unwrap().clone();
    assert!(
        done.summary.starts_with("Saved WithKept.xlsx in exports (")
            && done.summary.ends_with(" KB)"),
        "{}",
        done.summary
    );
    assert!(
        done.lines
            .iter()
            .any(|line| line == "Excel will calculate the formulas again when it opens the file."),
        "{:?}",
        done.lines
    );
    assert!(
        done.lines
            .iter()
            .all(|line| !line.contains("bytes)") && !line.contains("recalculate on load")),
        "{:?}",
        done.lines
    );
    h.stop();
}

#[test]
fn return_in_name_field_imports_and_escape_cancels() {
    let mut h = Harness::start(&[], &[], false, AppSettings::default());
    let source = h.incoming_file("keys.csv", b"Name,Amount\nRent,1450\n");
    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let _ = wait_import_report(&mut h.rt);
    h.rt.frame(1.0 / 60.0);
    let focused =
        h.rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .map(|e| e.key.unwrap_or_default())
            .unwrap_or_default();
    assert_eq!(
        focused, "import-name-input",
        "report should focus the Name field"
    );
    // Escape cancels without saving.
    send_key(&mut h.rt, Key::Escape, Mods::default());
    pump_until(&mut h.rt, "escape cancelled report", |app| {
        app.file_transfer.modal.is_none()
    });
    assert!(!h.vault.join("keys.sheet").exists());

    // Return in the Name field imports.
    h.rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let _ = wait_import_report(&mut h.rt);
    h.rt.frame(1.0 / 60.0);
    send_key(&mut h.rt, Key::Enter, Mods::default());
    pump_until(&mut h.rt, "return imported sheet", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("keys.sheet")
            && app.spreadsheet.overview.is_some()
    });
    assert!(h.vault.join("keys.sheet").is_file());
    h.stop();
}
