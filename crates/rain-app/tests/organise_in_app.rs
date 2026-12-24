use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, AppMsg, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::ui::palette::{self, PaletteAction, PaletteEntry};
use rain_client::RainClient;
use rain_core::{
    AppSettings, CellRef, ConnectionMode, FolderPath, PagePath, SearchHit, SpreadsheetPath,
    ThemeMode,
};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime, TextEdit};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn start(
    tmp: &TempDir,
    settings: AppSettings,
) -> (
    Runtime<RainApp>,
    RainClient,
    Arc<tokio::runtime::Runtime>,
    PathBuf,
) {
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = true;
    cfg.enable_watcher = true;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: true,
        embedded_server: Some(handle),
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client.clone(),
        conn,
        settings,
        settings_path.clone(),
    )
    .unwrap();
    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    std::thread::sleep(Duration::from_millis(80));
    (rt, client, tokio_rt, settings_path)
}

fn pump_until(rt: &mut Runtime<RainApp>, label: &str, pred: impl Fn(&RainApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("timed out waiting for {label}");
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

fn write_sheet(vault: &std::path::Path, rel: &str, text: &str) {
    let path = vault.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn budget_sheet() -> &'static str {
    "# rain-spreadsheet 1\n\n@sheet Budget\n@rows 1\nCategory\tPlanned\tActual\nRent\t1450\t1450\nGroceries\t600\t512.4\nTotal\t=SUM(B2:B3)\t=SUM(C2:C3)\n"
}

#[test]
fn creates_spreadsheet_from_sidebar_and_palette_in_current_folder() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client, tokio_rt, _) = start(&tmp, AppSettings::default());

    // A folder with an open Page makes that folder current for creation.
    let work = FolderPath::new("Work").unwrap();
    tokio_rt
        .block_on(client.create_folder(&work, None, None))
        .unwrap();
    let note = PagePath::new("Work/Note.md").unwrap();
    tokio_rt
        .block_on(client.create_page(&note, Some("Note"), Some("Hello")))
        .unwrap();
    rt.update(|app, _tx| {
        app.refresh_folders();
        app.refresh_pages();
    });
    pump_until(&mut rt, "folder and page listed", |app| {
        app.folders.iter().any(|f| f.path == work) && app.pages.iter().any(|p| p.path == note)
    });

    rt.update(|app, _tx| app.open_page("Work/Note.md"));
    pump_until(&mut rt, "note open", |app| {
        app.doc.as_ref().is_some_and(|d| d.path == note)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-new-page").is_some());
    assert!(rt.find("sidebar-new-spreadsheet").is_some());

    rt.click("sidebar-new-spreadsheet");
    pump_until(&mut rt, "first sheet created and open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("Work/Untitled 1.sheet")
            && app.spreadsheet.overview.is_some()
    });
    assert!(tmp.path().join("Work/Untitled 1.sheet").is_file());
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(0, 0)
    );
    let focus_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-grid") && e.focused)
        {
            break;
        }
        assert!(
            Instant::now() < focus_deadline,
            "new sheet grid should be focused ready to type"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    no_overflows(&rt, "created sheet");

    // Creating again picks a free name.
    rt.update(|app, _tx| app.create_untitled_spreadsheet());
    pump_until(&mut rt, "second sheet created and open", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Work/Untitled 2.sheet")
            && app.spreadsheet.overview.is_some()
    });
    assert!(tmp.path().join("Work/Untitled 2.sheet").is_file());

    // Palette action creates a Spreadsheet in the current item's folder too.
    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("New Spreadsheet");
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::NewSpreadsheet));
    });
    pump_until(&mut rt, "palette-created sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("Work/Untitled 3.sheet")
    });
    assert!(tmp.path().join("Work/Untitled 3.sheet").is_file());
    no_overflows(&rt, "palette-created sheet");
}

#[test]
fn sidebar_tree_holds_both_kinds_rename_move_pin_delete() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client, tokio_rt, settings_path) = start(&tmp, AppSettings::default());
    let work = FolderPath::new("Work").unwrap();
    tokio_rt
        .block_on(client.create_folder(&work, None, None))
        .unwrap();
    let note = PagePath::new("Work/Note.md").unwrap();
    tokio_rt
        .block_on(client.create_page(&note, Some("Note"), Some("Hello")))
        .unwrap();
    write_sheet(tmp.path(), "Work/Budget.sheet", budget_sheet());
    write_sheet(tmp.path(), "Root.sheet", budget_sheet());

    rt.update(|app, _tx| {
        app.refresh_folders();
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "tree lists both kinds", |app| {
        app.pages.iter().any(|p| p.path == note)
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Work/Budget.sheet")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Root.sheet")
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-page-Work/Note.md").is_some());
    assert!(rt.find("sidebar-spreadsheet-Work/Budget.sheet").is_some());
    assert!(rt.find("sidebar-spreadsheet-Root.sheet").is_some());
    // Flat section count only holds the root sheet, not the folder sheet.
    let flat_count = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sidebar-spreadsheets-count"))
        .ok_or("missing root spreadsheets count")
        .unwrap();
    assert_eq!(flat_count.text.as_deref(), Some("1"));
    let folder_count = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sidebar-folder-count-Work"))
        .ok_or("missing folder count")
        .unwrap();
    assert_eq!(folder_count.text.as_deref(), Some("2"));
    no_overflows(&rt, "sidebar tree");

    rt.click("sidebar-spreadsheet-Work/Budget.sheet");
    pump_until(&mut rt, "Budget open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
                == Some("Work/Budget.sheet")
            && app.spreadsheet.overview.is_some()
    });
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(1, 1));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-pin-btn-Work/Budget.sheet").is_some());
    assert!(rt.find("sidebar-move-btn-Work/Budget.sheet").is_some());
    assert!(rt.find("sidebar-rename-btn-Work/Budget.sheet").is_some());
    assert!(rt.find("sidebar-delete-btn-Work/Budget.sheet").is_some());

    // Pin from the row, then Home shows it pinned and recent.
    rt.click("sidebar-pin-btn-Work/Budget.sheet");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .pinned_pages
            .iter()
            .any(|p| p == "Work/Budget.sheet")
    );
    let saved = AppSettings::load(&settings_path).unwrap();
    assert!(saved.pinned_pages.iter().any(|p| p == "Work/Budget.sheet"));
    rt.update(|app, _tx| app.open_home_view());
    pump_until(&mut rt, "pinned sheet on Home", |app| {
        app.active_view == ActiveView::Home
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Work/Budget.sheet")
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("home-pinned-Work/Budget.sheet").is_some());
    assert!(rt.find("home-recent-Work/Budget.sheet").is_some());
    no_overflows(&rt, "home pinned sheet");

    // Rename via the sidebar row keeps the open Spreadsheet and its selection.
    rt.update(|app, _tx| app.open_spreadsheet(SpreadsheetPath::new("Work/Budget.sheet").unwrap()));
    pump_until(&mut rt, "Budget reopened", |app| {
        app.spreadsheet.overview.is_some()
    });
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(1, 1));
    });
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-rename-btn-Work/Budget.sheet");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-rename-input").is_some());
    let focused_keys: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.focused)
        .filter_map(|e| e.key)
        .collect();
    assert!(
        focused_keys.iter().any(|k| k == "sidebar-rename-input"),
        "rename input should be focused, got {focused_keys:?}"
    );
    rt.update(|app, _tx| {
        if let Some((_, edit)) = app.renaming_item.as_mut() {
            edit.replace_text("Work/Spending.sheet");
        }
    });
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    if rt.state.renaming_item.is_some() {
        // Some headless key routes need a frame after the input's submit; retry once.
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    pump_until(&mut rt, "rename follows open sheet", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Work/Spending.sheet")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Work/Spending.sheet")
    });
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(1, 1)
    );
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(1, 1)
    );
    assert!(
        rt.state
            .pinned_pages
            .iter()
            .any(|p| p == "Work/Spending.sheet")
    );
    let saved = AppSettings::load(&settings_path).unwrap();
    assert_eq!(saved.last_open_page.as_deref(), Some("Work/Spending.sheet"));
    s_persisted_pin(&saved);
    no_overflows(&rt, "renamed open sheet");

    // Move via the Move modal into root keeps the selection too.
    rt.click("sidebar-move-btn-Work/Spending.sheet");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("move-modal").is_some());
    rt.click("move-target-root");
    pump_until(&mut rt, "moved to root", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Spending.sheet")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Spending.sheet")
    });
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(1, 1)
    );
    assert!(tmp.path().join("Spending.sheet").is_file());

    // Delete asks first and says Trash.
    rt.click("sidebar-delete-btn-Spending.sheet");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("delete-modal").is_some());
    let msg = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("delete-modal-message"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(msg.contains("Trash"), "delete message: {msg}");
    rt.click("delete-modal-cancel");
    rt.frame(1.0 / 60.0);
    assert!(tmp.path().join("Spending.sheet").is_file());
    rt.click("sidebar-delete-btn-Spending.sheet");
    rt.frame(1.0 / 60.0);
    rt.click("delete-modal-confirm");
    pump_until(&mut rt, "deleted sheet", |app| {
        !app.spreadsheets
            .iter()
            .any(|s| s.path.as_str() == "Spending.sheet")
    });
    assert!(!tmp.path().join("Spending.sheet").exists());
    assert!(!rt.state.pinned_pages.iter().any(|p| p == "Spending.sheet"));
    assert!(rt.state.delete_modal.is_none());
}

fn s_persisted_pin(saved: &AppSettings) {
    assert!(saved.pinned_pages.iter().any(|p| p.ends_with(".sheet")));
}

#[test]
fn folder_delete_reports_counts_and_server_refusal_reason() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client, tokio_rt, _) = start(&tmp, AppSettings::default());
    let work = FolderPath::new("Work").unwrap();
    tokio_rt
        .block_on(client.create_folder(&work, None, None))
        .unwrap();
    let note = PagePath::new("Work/Note.md").unwrap();
    tokio_rt
        .block_on(client.create_page(&note, Some("Note"), Some("Hello")))
        .unwrap();
    write_sheet(tmp.path(), "Work/Budget.sheet", budget_sheet());
    fs::write(tmp.path().join("Work/attachment.bin"), b"unmanaged").unwrap();
    rt.update(|app, _tx| {
        app.refresh_folders();
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "folder listed", |app| {
        app.folders.iter().any(|f| f.path == work)
            && app.pages.iter().any(|p| p.path == note)
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Work/Budget.sheet")
    });
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-folder-edit-Work");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("folder-modal").is_some());
    rt.click("folder-modal-delete");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("delete-modal").is_some());
    let msg = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("delete-modal-message"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(msg.contains("1 page"), "message: {msg}");
    assert!(msg.contains("1 spreadsheet"), "message: {msg}");
    assert!(msg.contains("Trash"), "message: {msg}");
    no_overflows(&rt, "delete folder modal");

    rt.click("delete-modal-confirm");
    pump_until(&mut rt, "folder refusal shown", |app| {
        app.delete_modal
            .as_ref()
            .and_then(|m| m.error.as_deref())
            .is_some_and(|e| e.contains("files Rain does not manage"))
    });
    assert!(tmp.path().join("Work/attachment.bin").exists());
    assert!(tmp.path().join("Work/Note.md").exists());
    assert!(tmp.path().join("Work/Budget.sheet").exists());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("delete-modal-error"))
    );
    no_overflows(&rt, "folder refusal");

    fs::remove_file(tmp.path().join("Work/attachment.bin")).unwrap();
    rt.click("delete-modal-confirm");
    pump_until(&mut rt, "folder deleted", |app| {
        !app.folders.iter().any(|f| f.path == work)
            && app.pages.iter().all(|p| p.path != note)
            && app
                .spreadsheets
                .iter()
                .all(|s| s.path.as_str() != "Work/Budget.sheet")
    });
    assert!(!tmp.path().join("Work/Budget.sheet").exists());
    assert!(rt.state.delete_modal.is_none());
}

#[test]
fn cmd_k_finds_both_kinds_and_jumps_to_sheet_cell_far_down() {
    let tmp = TempDir::new().unwrap();
    let mut big = String::from("# rain-spreadsheet 1\n\n@sheet Budget\n@rows 1\nNeedle\n");
    big.push_str("@columns A=96\n@rows 1\n");
    // Ensure the needle appears far down and far right.
    big.push_str("@rows 200\n");
    let mut row = String::new();
    for i in 0..30 {
        if i > 0 {
            row.push('\t');
        }
        if i == 25 {
            row.push_str("NeedleFar");
        } else {
            row.push('x');
        }
    }
    big.push_str(&row);
    big.push('\n');
    write_sheet(tmp.path(), "Budget.sheet", &big);
    write_sheet(tmp.path(), "Notes.md", "# Notes\n\nNeedle in a page.\n");
    let (mut rt, _client, _tokio_rt, _) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "fixtures listed", |app| {
        app.pages.iter().any(|p| p.path.as_str() == "Notes.md")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Budget.sheet")
    });

    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Needle");
        app.refresh_palette_search();
    });
    pump_until(&mut rt, "both kinds of hit", |app| {
        !app.palette.indexing
            && app
                .palette
                .hits
                .iter()
                .any(|h| matches!(h, SearchHit::Page(_)))
            && app
                .palette
                .hits
                .iter()
                .any(|h| matches!(h, SearchHit::Spreadsheet(_)))
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("palette-indexing").is_none());
    let sheet_hit = rt
        .state
        .palette
        .hits
        .iter()
        .find_map(|h| match h {
            SearchHit::Spreadsheet(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap();
    assert!(sheet_hit.sheet == "Budget");
    // The hit shows name, Sheet, cell and row in the palette UI.
    let all_text: String = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(all_text.contains(&sheet_hit.title), "{all_text}");
    assert!(all_text.contains("Budget!"), "{all_text}");
    assert!(all_text.contains(&sheet_hit.row), "{all_text}");
    assert!(
        sheet_hit.row.contains("NeedleFar") || all_text.contains("NeedleFar"),
        "{all_text}"
    );
    assert!(rt.elements().iter().any(|e| {
        e.key
            .as_deref()
            .is_some_and(|k| k.starts_with("palette-hit-sheet-badge-"))
    }));
    no_overflows(&rt, "palette mixed hits");

    let sheet_idx = palette::build_entries(&rt.state)
        .iter()
        .position(|e| matches!(e, PaletteEntry::Hit(SearchHit::Spreadsheet(h)) if h.cell == sheet_hit.cell && h.sheet == sheet_hit.sheet))
        .unwrap();
    rt.update(move |app, _tx| {
        app.palette.selected = sheet_idx;
        assert!(palette::execute_selected(app));
    });
    let cell = CellRef::parse_a1(&sheet_hit.cell).unwrap();
    let row0 = (cell.row - 1) as usize;
    let col0 = (cell.column - 1) as usize;
    pump_until(&mut rt, "opened at matching sheet and cell", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Budget.sheet")
            && app.spreadsheet.selection.anchor == rain_app::ui::grid::GridCellPos::new(row0, col0)
            && app
                .spreadsheet
                .cells
                .contains_key(&CellRef::new(cell.row, cell.column))
    });
    let cell_key = format!("sheet-grid-cell-{row0}-{col0}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.elements().iter().any(|e| {
            e.key.as_deref() == Some(cell_key.as_str()) && e.visible[2] > 0.0 && e.visible[3] > 0.0
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "far cell did not scroll into view"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    no_overflows(&rt, "jumped to far cell");

    // Jumping within the already open Spreadsheet also selects and reveals a far cell.
    rt.update(|app, _tx| {
        app.open_spreadsheet_at(
            SpreadsheetPath::new("Budget.sheet").unwrap(),
            Some("Budget"),
            Some(CellRef::new(1, 1)),
        );
    });
    pump_until(&mut rt, "same sheet jump back to A1", |app| {
        app.spreadsheet.selection.anchor == rain_app::ui::grid::GridCellPos::new(0, 0)
    });
    assert!(rt.find("sheet-grid-cell-0-0").is_some());
    no_overflows(&rt, "same sheet jump");
}

#[test]
fn links_suggestions_backlinks_and_panel_space() {
    let tmp = TempDir::new().unwrap();
    write_sheet(tmp.path(), "Budget.sheet", budget_sheet());
    write_sheet(
        tmp.path(),
        "Links.md",
        "# Links\n\nSee [[Budget]] and [[Budget.sheet]].\n",
    );
    write_sheet(tmp.path(), "Solo.md", "# Solo\n\nNothing links here.\n");
    let (mut rt, _client, _tokio_rt, _) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "vault listed", |app| {
        app.pages.iter().any(|p| p.path.as_str() == "Links.md") && app.spreadsheets.len() == 1
    });

    // Link navigation opens Spreadsheet for [[Budget]] and [[Budget.sheet]].
    rt.update(|app, _tx| app.open_or_create_wikilink("Budget"));
    pump_until(&mut rt, "[[Budget]] opens sheet", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Budget.sheet")
    });
    rt.update(|app, _tx| app.open_or_create_wikilink("Missing.sheet"));
    pump_until(&mut rt, "[[Missing.sheet]] creates Spreadsheet", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Missing.sheet")
    });
    assert!(tmp.path().join("Missing.sheet").is_file());
    rt.update(|app, _tx| app.open_or_create_wikilink("FreshTopic"));
    pump_until(&mut rt, "missing link creates Page", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "FreshTopic.md")
    });
    assert!(tmp.path().join("FreshTopic.md").is_file());

    // Wikilink suggestions include the Spreadsheet.
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().unwrap();
        doc.blocks.clear();
        let mut block = rain_app::editor::model::EditorBlock {
            id: "b0".into(),
            indent: 0,
            kind: rain_app::editor::model::EditorBlockKind::Paragraph,
            edit: rune::TextEdit::new("[[Bud").rich(),
        };
        block.edit.anchor = 5;
        block.edit.focus = 5;
        doc.blocks.push(block);
        rain_app::editor::ops::sync_wikilink_menu(doc, 0);
    });
    rt.frame(1.0 / 60.0);
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        texts.iter().any(|t| t.contains("Budget.sheet")),
        "wikilink suggestions: {texts:?}"
    );

    // Backlinks panel works on a Spreadsheet that has incoming links.
    rt.update(|app, _tx| {
        app.active_view = ActiveView::Spreadsheet;
        app.open_spreadsheet(SpreadsheetPath::new("Budget.sheet").unwrap());
        app.set_backlinks_open(true);
        app.refresh_backlinks();
    });
    pump_until(&mut rt, "sheet backlinks loaded", |app| {
        app.spreadsheet.overview.is_some()
            && app
                .backlinks
                .for_item
                .as_ref()
                .is_some_and(|i| i.as_str() == "Budget.sheet")
            && !app.backlinks.backlinks.is_empty()
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("backlinks-frame").is_some());
    assert!(rt.find("backlink-item-0").is_some());
    no_overflows(&rt, "sheet with Backlinks panel");

    // A Spreadsheet with no incoming links leaves the panel out, giving the grid full width.
    rt.update(|app, _tx| {
        app.open_spreadsheet(SpreadsheetPath::new("Missing.sheet").unwrap());
        app.refresh_backlinks();
    });
    pump_until(&mut rt, "solo sheet loaded", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Missing.sheet")
            && app.spreadsheet.overview.is_some()
            && app
                .backlinks
                .for_item
                .as_ref()
                .is_some_and(|i| i.as_str() == "Missing.sheet")
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.backlinks_open);
    assert!(rt.find("backlinks-frame").is_none());
    no_overflows(&rt, "sheet without Backlinks panel");
}

#[test]
fn local_folder_rename_and_delete_move_both_kinds_and_open_sheet() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client, tokio_rt, settings_path) = start(&tmp, AppSettings::default());
    let work = FolderPath::new("Work").unwrap();
    tokio_rt
        .block_on(client.create_folder(&work, None, None))
        .unwrap();
    let note = PagePath::new("Work/Note.md").unwrap();
    tokio_rt
        .block_on(client.create_page(&note, Some("Note"), Some("Hello")))
        .unwrap();
    write_sheet(tmp.path(), "Work/Budget.sheet", budget_sheet());
    rt.update(|app, _tx| {
        app.refresh_folders();
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "folder items", |app| {
        app.pages.iter().any(|p| p.path == note)
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Work/Budget.sheet")
    });
    rt.update(|app, _tx| {
        app.open_spreadsheet(SpreadsheetPath::new("Work/Budget.sheet").unwrap());
        app.toggle_pin_item(&rain_core::VaultItemPath::Page(note.clone()));
    });
    pump_until(&mut rt, "sheet opened", |app| {
        app.spreadsheet.overview.is_some()
    });
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(1, 1));
        app.toggle_pin_item(&rain_core::VaultItemPath::Spreadsheet(
            SpreadsheetPath::new("Work/Budget.sheet").unwrap(),
        ));
    });
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| {
        app.rename_folder(
            FolderPath::new("Work").unwrap(),
            FolderPath::new("Archive/Work").unwrap(),
        );
    });
    pump_until(&mut rt, "folder renamed with both kinds", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
            == Some("Archive/Work/Budget.sheet")
            && app
                .pages
                .iter()
                .any(|p| p.path.as_str() == "Archive/Work/Note.md")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Archive/Work/Budget.sheet")
    });
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(1, 1)
    );
    let saved = AppSettings::load(&settings_path).unwrap();
    assert!(
        saved
            .pinned_pages
            .iter()
            .any(|p| p == "Archive/Work/Budget.sheet")
    );
    assert!(
        saved
            .pinned_pages
            .iter()
            .any(|p| p == "Archive/Work/Note.md")
    );
    assert_eq!(
        saved.last_open_page.as_deref(),
        Some("Archive/Work/Budget.sheet")
    );

    rt.update(|app, _tx| {
        app.delete_folder(FolderPath::new("Archive/Work").unwrap());
    });
    pump_until(&mut rt, "folder deleted with both kinds", |app| {
        app.folders
            .iter()
            .all(|f| !f.path.as_str().starts_with("Archive/Work"))
            && app
                .pages
                .iter()
                .all(|p| !p.path.as_str().starts_with("Archive/Work"))
            && app
                .spreadsheets
                .iter()
                .all(|s| !s.path.as_str().starts_with("Archive/Work"))
    });
    assert!(!tmp.path().join("Archive/Work").exists());
    assert!(rt.state.pinned_pages.is_empty());
}

#[test]
fn long_names_and_deep_folders_have_no_overflows() {
    let tmp = TempDir::new().unwrap();
    let long_path = "This Is A Very Long Folder Name That Keeps Going/Another Extremely Long Folder Name For Planning/Nested Finance and Budgeting Archive";
    write_sheet(
        tmp.path(),
        &format!("{long_path}/Very Long Spreadsheet Name For The Annual Budget.sheet"),
        budget_sheet(),
    );
    write_sheet(
        tmp.path(),
        &format!("{long_path}/This Is A Very Long Page Title That Should Truncate Gracefully.md"),
        "# Long\n",
    );
    let (mut rt, _client, tokio_rt, _) = start(&tmp, AppSettings::default());
    for part in long_path.split('/') {
        let full = long_path
            .split('/')
            .collect::<Vec<_>>()
            .iter()
            .take_while(|p| **p != part)
            .copied()
            .chain(std::iter::once(part))
            .collect::<Vec<_>>()
            .join("/");
        let fp = FolderPath::new(full).unwrap();
        let _ = tokio_rt.block_on(_client.create_folder(&fp, None, None));
    }
    rt.update(|app, _tx| {
        app.refresh_folders();
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "deep folder items", |app| {
        app.folders.iter().any(|f| f.path.as_str() == long_path)
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str().contains("Very Long Spreadsheet"))
            && app
                .pages
                .iter()
                .any(|p| p.path.as_str().contains("Very Long Page"))
    });
    // Deep folders start expanded; assert the tree and Home fit with zero overflows.
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-spreadsheet-This Is A Very Long Folder Name That Keeps Going/Another Extremely Long Folder Name For Planning/Nested Finance and Budgeting Archive/Very Long Spreadsheet Name For The Annual Budget.sheet").is_some());
    no_overflows(&rt, "deep long sidebar");
    rt.update(|app, _tx| app.open_home_view());
    pump_until(&mut rt, "home deep lists", |app| {
        app.active_view == ActiveView::Home
    });
    rt.frame(1.0 / 60.0);
    no_overflows(&rt, "deep long home");

    let sheet_path = SpreadsheetPath::new(format!(
        "{long_path}/Very Long Spreadsheet Name For The Annual Budget.sheet"
    ))
    .unwrap();
    rt.update(move |app, _tx| app.open_spreadsheet(sheet_path));
    pump_until(&mut rt, "long sheet open", |app| {
        app.spreadsheet.overview.is_some()
    });
    rt.frame(1.0 / 60.0);
    no_overflows(&rt, "long sheet view");

    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Very Long");
    });
    rt.frame(1.0 / 60.0);
    no_overflows(&rt, "palette long query");
    rt.update(|app, _tx| app.close_overlays());

    let page_path = PagePath::new(format!(
        "{long_path}/This Is A Very Long Page Title That Should Truncate Gracefully.md"
    ))
    .unwrap();
    rt.update(move |app, _tx| {
        app.open_delete_modal(rain_app::ui::delete_modal::DeleteTarget::Page(page_path))
    });
    rt.frame(1.0 / 60.0);
    no_overflows(&rt, "long delete modal");
}

#[test]
fn live_remote_changes_follow_rename_folder_and_delete() {
    let tmp = TempDir::new().unwrap();
    write_sheet(tmp.path(), "Work/Budget.sheet", budget_sheet());
    write_sheet(tmp.path(), "Work/Note.md", "# Note\n");
    let (mut rt, client, tokio_rt, _) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.refresh_pages();
        app.refresh_spreadsheets();
        app.refresh_folders();
    });
    pump_until(&mut rt, "initial items", |app| {
        app.spreadsheets
            .iter()
            .any(|s| s.path.as_str() == "Work/Budget.sheet")
            && app.pages.iter().any(|p| p.path.as_str() == "Work/Note.md")
    });
    rt.update(|app, _tx| {
        app.open_spreadsheet(SpreadsheetPath::new("Work/Budget.sheet").unwrap());
    });
    pump_until(&mut rt, "sheet open", |app| {
        app.spreadsheet.overview.is_some()
    });
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(1, 1));
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        app.toggle_pin_item(&rain_core::VaultItemPath::Spreadsheet(
            SpreadsheetPath::new("Work/Budget.sheet").unwrap(),
        ))
    });

    // Another client renames the open Spreadsheet.
    tokio_rt
        .block_on(client.rename_spreadsheet(
            &SpreadsheetPath::new("Work/Budget.sheet").unwrap(),
            &SpreadsheetPath::new("Work/Spending.sheet").unwrap(),
            None,
        ))
        .unwrap();
    pump_until(&mut rt, "follow remote rename", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Work/Spending.sheet")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Work/Spending.sheet")
            && app.pinned_pages.iter().any(|p| p == "Work/Spending.sheet")
    });
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(1, 1)
    );

    // Another client creates a new Spreadsheet: sidebar updates live.
    tokio_rt
        .block_on(client.create_spreadsheet(&SpreadsheetPath::new("Extra.sheet").unwrap(), None))
        .unwrap();
    pump_until(&mut rt, "remote create listed", |app| {
        app.spreadsheets
            .iter()
            .any(|s| s.path.as_str() == "Extra.sheet")
    });

    // Another client renames the Folder: open sheet and pin follow the moved path.
    tokio_rt
        .block_on(client.rename_folder(
            &FolderPath::new("Work").unwrap(),
            &FolderPath::new("Archive/Work").unwrap(),
            true,
        ))
        .unwrap();
    pump_until(&mut rt, "folder rename live", |app| {
        app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str)
            == Some("Archive/Work/Spending.sheet")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Archive/Work/Spending.sheet")
            && app
                .pinned_pages
                .iter()
                .any(|p| p == "Archive/Work/Spending.sheet")
    });
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(1, 1)
    );
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("sidebar-spreadsheet-Archive/Work/Spending.sheet")
            .is_some()
    );
    no_overflows(&rt, "after remote folder rename");

    // Another client deletes a Spreadsheet; list updates and open view reports missing.
    tokio_rt
        .block_on(client.delete_spreadsheet(&SpreadsheetPath::new("Extra.sheet").unwrap(), false))
        .unwrap();
    pump_until(&mut rt, "remote delete listed", |app| {
        !app.spreadsheets
            .iter()
            .any(|s| s.path.as_str() == "Extra.sheet")
    });
    // Remote folder delete removes items from sidebar and flags open sheet.
    tokio_rt
        .block_on(client.delete_folder(&FolderPath::new("Archive/Work").unwrap(), false))
        .unwrap();
    pump_until(&mut rt, "folder delete live", |app| {
        app.spreadsheets
            .iter()
            .all(|s| !s.path.as_str().starts_with("Archive/Work/"))
            && app.spreadsheet.missing_notice.is_some()
    });
    rt.frame(1.0 / 60.0);
    no_overflows(&rt, "after remote folder delete");
}

#[test]
fn indexing_results_preserve_choice_and_old_settings_restore() {
    let tmp = TempDir::new().unwrap();
    write_sheet(tmp.path(), "Budget.sheet", budget_sheet());
    let (mut rt, _client, _tokio_rt, settings_path) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Budget");
    });
    // Simulate an indexing reply with one choice, then a refreshed list that inserts a hit ahead of it.
    rt.update(|app, _tx| {
        app.palette.search_generation += 1;
        let generation = app.palette.search_generation;
        app.palette.search_pending = true;
        let sheet_hit = SearchHit::Spreadsheet(rain_core::SpreadsheetSearchHit {
            kind: "spreadsheet".into(),
            path: SpreadsheetPath::new("Budget.sheet").unwrap(),
            title: "Budget".into(),
            sheet: "Budget".into(),
            cell: "A1".into(),
            row: "Category Planned Actual".into(),
            snippet: "Budget".into(),
            score: 2.0,
        });
        app.msg_tx
            .send(AppMsg::SearchResults {
                query: "Budget".into(),
                generation,
                hits: vec![sheet_hit],
                indexing: true,
            })
            .unwrap();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.palette.indexing);
    assert!(rt.find("palette-indexing").is_some());
    no_overflows(&rt, "palette indexing note");
    let chosen_idx = palette::build_entries(&rt.state)
        .iter()
        .position(|e| matches!(e, PaletteEntry::Hit(SearchHit::Spreadsheet(_))))
        .unwrap();
    rt.update(move |app, _tx| app.palette.selected = chosen_idx);
    let chosen_entry = palette::build_entries(&rt.state)[chosen_idx].clone();
    rt.update(|app, _tx| {
        let generation = app.palette.search_generation;
        let page_hit = SearchHit::Page(rain_core::PageSearchHit {
            path: PagePath::new("Welcome.md").unwrap(),
            title: "Welcome".into(),
            snippet: "Budget".into(),
            score: 1.0,
        });
        let sheet_hit = SearchHit::Spreadsheet(rain_core::SpreadsheetSearchHit {
            kind: "spreadsheet".into(),
            path: SpreadsheetPath::new("Budget.sheet").unwrap(),
            title: "Budget".into(),
            sheet: "Budget".into(),
            cell: "A1".into(),
            row: "Category Planned Actual".into(),
            snippet: "Budget".into(),
            score: 2.0,
        });
        app.msg_tx
            .send(AppMsg::SearchResults {
                query: "Budget".into(),
                generation,
                hits: vec![page_hit, sheet_hit],
                indexing: false,
            })
            .unwrap();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.palette.indexing);
    assert!(rt.find("palette-indexing").is_none());
    let entries = palette::build_entries(&rt.state);
    assert_eq!(
        entries[rt.state.palette.selected], chosen_entry,
        "selection should follow the chosen entry, not reset"
    );

    // Restore panels and last open Spreadsheet across a fresh App launch.
    rt.update(|app, _tx| {
        app.open_spreadsheet(SpreadsheetPath::new("Budget.sheet").unwrap());
        app.set_sidebar_open(false);
        app.set_backlinks_open(true);
    });
    pump_until(&mut rt, "sheet opened and saved", |app| {
        app.spreadsheet.overview.is_some()
    });
    let saved = AppSettings::load(&settings_path).unwrap();
    assert!(!saved.sidebar_open);
    assert!(saved.backlinks_open);
    assert_eq!(saved.last_open_page.as_deref(), Some("Budget.sheet"));
    assert!(
        fs::read_to_string(settings_path.with_file_name("recents.json"))
            .unwrap()
            .contains("Budget.sheet")
    );

    let rt2_tokio = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = true;
    let handle = rt2_tokio.block_on(RainServer::start(cfg)).unwrap();
    let client2 = RainClient::new(handle.base_url(), handle.local_token());
    let conn2 = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: true,
        embedded_server: Some(handle),
    };
    let state2 = RainApp::from_existing_client(
        rt2_tokio,
        client2,
        conn2,
        AppSettings::load(&settings_path).unwrap(),
        settings_path.clone(),
    )
    .unwrap();
    assert_eq!(state2.active_view, ActiveView::Spreadsheet);
    assert_eq!(
        state2
            .spreadsheet
            .path
            .as_ref()
            .map(SpreadsheetPath::as_str),
        Some("Budget.sheet")
    );
    assert!(!state2.sidebar_open);
    assert!(state2.backlinks_open);

    // Missing last open file restores Home instead of failing.
    let mut missing = AppSettings::load(&settings_path).unwrap();
    missing.last_open_page = Some("Gone.sheet".into());
    let tmp2 = TempDir::new().unwrap();
    let (rt_missing, _c, _t, _) = start(&tmp2, missing);
    assert_eq!(rt_missing.state.active_view, ActiveView::Home);
    assert!(rt_missing.state.spreadsheet.path.is_none());

    // Legacy settings and a vault with only Pages still load.
    let legacy_path = tmp.path().join("legacy.json");
    fs::write(&legacy_path, r#"{"theme":"light","sidebar_open":true}"#).unwrap();
    let legacy = AppSettings::load(&legacy_path).unwrap();
    assert_eq!(legacy.theme, ThemeMode::Light);
}

#[test]
fn switching_server_saves_old_page_and_clears_old_vault_state_keeping_pins() {
    let tmp_a = TempDir::new().unwrap();
    write_sheet(tmp_a.path(), "Fin/Budget.sheet", budget_sheet());
    write_sheet(tmp_a.path(), "Note.md", "# Note\n\nOriginal text\n");
    let settings = AppSettings {
        pinned_pages: vec!["Fin/Budget.sheet".to_owned(), "Note.md".to_owned()],
        last_open_page: Some("Fin/Budget.sheet".to_owned()),
        ..AppSettings::default()
    };
    let (mut rt, _client_a, tokio_rt, settings_path) = start(&tmp_a, settings);
    pump_until(&mut rt, "A loaded", |app| {
        app.pages.iter().any(|p| p.path.as_str() == "Note.md")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Fin/Budget.sheet")
    });
    rt.update(|app, _tx| app.open_page("Note.md"));
    pump_until(&mut rt, "A Note open", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Note.md")
    });
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().unwrap();
        doc.blocks[0].edit = TextEdit::new("Saved before switch").rich();
        doc.mark_dirty();
        app.palette.hits = vec![SearchHit::Page(rain_core::PageSearchHit {
            path: PagePath::new("Note.md").unwrap(),
            title: "Note".into(),
            snippet: "old".into(),
            score: 1.0,
        })];
        app.palette.indexing = true;
        app.backlinks.for_path = Some(PagePath::new("Note.md").unwrap());
        app.backlinks.for_item = Some(rain_core::VaultItemPath::Page(
            PagePath::new("Note.md").unwrap(),
        ));
        app.pending_sheet_target = Some(rain_app::organize::PendingSheetTarget {
            path: SpreadsheetPath::new("Fin/Budget.sheet").unwrap(),
            sheet: Some("Budget".into()),
            cell: None,
        });
    });

    // Server B has unrelated files that share file names with the old vault's pins.
    let tmp_b = TempDir::new().unwrap();
    write_sheet(tmp_b.path(), "Copy/Budget.sheet", budget_sheet());
    write_sheet(
        tmp_b.path(),
        "Archive/Note.md",
        "# Note\n\nNew vault text\n",
    );
    let mut cfg_b = ServerConfig::new(tmp_b.path().to_path_buf());
    cfg_b.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg_b.advertise_host = Some("127.0.0.1".into());
    cfg_b.seed_if_empty = false;
    cfg_b.enable_watcher = false;
    cfg_b.enable_calendar = false;
    let handle_b = tokio_rt.block_on(RainServer::start(cfg_b)).unwrap();
    let url_b = handle_b.base_url().to_owned();
    let token_b = handle_b.local_token().to_owned();

    let old_tx = rt.state.msg_tx.clone();
    rt.update(move |app, _tx| {
        app.msg_tx
            .send(AppMsg::RemoteConnected {
                url: url_b,
                token: token_b,
                device_id: None,
            })
            .unwrap();
    });
    pump_until(&mut rt, "server B loaded", |app| {
        app.pages
            .iter()
            .any(|p| p.path.as_str() == "Archive/Note.md")
            && app
                .spreadsheets
                .iter()
                .any(|s| s.path.as_str() == "Copy/Budget.sheet")
    });
    // Dirty Page was saved to the old server before switching.
    let old_note = fs::read_to_string(tmp_a.path().join("Note.md")).unwrap();
    assert!(old_note.contains("Saved before switch"), "{old_note}");
    let new_note = fs::read_to_string(tmp_b.path().join("Archive/Note.md")).unwrap();
    assert!(new_note.contains("New vault text"), "{new_note}");

    assert_eq!(rt.state.active_view, ActiveView::Home);
    assert!(rt.state.doc.is_none());
    assert!(rt.state.spreadsheet.path.is_none());
    assert!(rt.state.pending_sheet_target.is_none());
    assert!(rt.state.palette.hits.is_empty());
    assert!(!rt.state.palette.indexing);
    assert!(rt.state.backlinks.for_path.is_none());
    assert!(rt.state.backlinks.for_item.is_none());
    assert!(rt.state.pages.iter().all(|p| p.path.as_str() != "Note.md"));
    assert!(
        rt.state
            .spreadsheets
            .iter()
            .all(|s| s.path.as_str() != "Fin/Budget.sheet")
    );
    assert!(
        rt.state
            .folders
            .iter()
            .any(|f| f.path.as_str() == "Archive")
    );
    // Old vault pins survive in settings and are not remapped to same-name files in B.
    assert!(
        rt.state
            .pinned_pages
            .iter()
            .any(|p| p == "Fin/Budget.sheet")
    );
    assert!(rt.state.pinned_pages.iter().any(|p| p == "Note.md"));
    assert!(
        !rt.state
            .pinned_pages
            .iter()
            .any(|p| p == "Copy/Budget.sheet")
    );
    assert!(!rt.state.pinned_pages.iter().any(|p| p == "Archive/Note.md"));
    let saved = AppSettings::load(&settings_path).unwrap();
    assert!(saved.pinned_pages.iter().any(|p| p == "Fin/Budget.sheet"));
    assert!(saved.pinned_pages.iter().any(|p| p == "Note.md"));
    assert_eq!(saved.connection_mode, ConnectionMode::Remote);

    // Late replies from the old channel are ignored.
    let fake = AppMsg::PagesLoaded {
        request_id: 99,
        mutation_epoch: 0,
        pages: vec![rain_core::PageSummary {
            path: PagePath::new("Old.md").unwrap(),
            title: "Old".into(),
            rev: Default::default(),
            updated_at: None,
            open_todos: 0,
            total_todos: 0,
        }],
    };
    assert!(old_tx.send(fake).is_err());
    rt.update(|app, _tx| {
        app.drain_messages();
    });
    assert!(rt.state.pages.iter().all(|p| p.path.as_str() != "Old.md"));
    no_overflows(&rt, "after server switch");
    drop(handle_b);
}

#[test]
fn palette_folds_duplicate_spreadsheet_hits_for_the_same_cell() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client, _tokio_rt, _) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Budget");
        app.palette.search_generation += 1;
        let generation = app.palette.search_generation;
        app.palette.search_pending = true;
        let sheet_hit = SearchHit::Spreadsheet(rain_core::SpreadsheetSearchHit {
            kind: "spreadsheet".into(),
            path: SpreadsheetPath::new("Budget.sheet").unwrap(),
            title: "Budget".into(),
            sheet: "Budget".into(),
            cell: "A1".into(),
            row: "Category Planned".into(),
            snippet: "Budget".into(),
            score: 4.0,
        });
        let page_hit = SearchHit::Page(rain_core::PageSearchHit {
            path: PagePath::new("Budget Notes.md").unwrap(),
            title: "Budget Notes".into(),
            snippet: "Budget".into(),
            score: 3.0,
        });
        app.msg_tx
            .send(AppMsg::SearchResults {
                query: "Budget".into(),
                generation,
                hits: vec![sheet_hit.clone(), sheet_hit, page_hit],
                indexing: false,
            })
            .unwrap();
    });
    rt.update(|app, _tx| {
        app.drain_messages();
    });
    rt.frame(1.0 / 60.0);
    let sheet_entries = palette::build_entries(&rt.state)
        .iter()
        .filter(|entry| matches!(entry, PaletteEntry::Hit(SearchHit::Spreadsheet(_))))
        .count();
    assert_eq!(sheet_entries, 1);
    assert_eq!(rt.state.palette.hits.len(), 2);
    no_overflows(&rt, "deduped palette");
}

#[test]
fn missing_searched_sheet_opens_file_and_says_the_sheet_was_not_found() {
    let tmp = TempDir::new().unwrap();
    write_sheet(tmp.path(), "Budget.sheet", budget_sheet());
    let (mut rt, _client, _tokio_rt, _) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, "sheet listed", |app| {
        app.spreadsheets
            .iter()
            .any(|s| s.path.as_str() == "Budget.sheet")
    });
    rt.update(|app, _tx| {
        app.open_spreadsheet_at(
            SpreadsheetPath::new("Budget.sheet").unwrap(),
            Some("Renamed Since Index"),
            Some(CellRef::new(2, 2)),
        );
    });
    pump_until(&mut rt, "file opens and notices missing sheet", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref().map(SpreadsheetPath::as_str) == Some("Budget.sheet")
            && app.spreadsheet.overview.is_some()
            && app
                .spreadsheet
                .sheet_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("Renamed Since Index"))
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-target-notice").is_some());
    let notice: String = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(notice.contains("Renamed Since Index"), "notice: {notice}");
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        rain_app::ui::grid::GridCellPos::new(0, 0)
    );
    no_overflows(&rt, "missing searched sheet notice");
}

#[test]
fn persistence_is_ordered_atomic_and_flushes_on_quit() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client, tokio_rt, settings_path) = start(&tmp, AppSettings::default());
    rt.update(|app, _tx| {
        app.set_sidebar_open(false);
        app.set_sidebar_open(true);
        app.set_sidebar_open(false);
        app.set_backlinks_open(true);
        app.record_recent("First.sheet");
        app.record_recent("Second.sheet");
    });
    // Loading waits for queued saves; newest state wins.
    let saved = AppSettings::load(&settings_path).unwrap();
    assert!(!saved.sidebar_open);
    assert!(saved.backlinks_open);
    let recent_path = settings_path.with_file_name("recents.json");
    let loaded_recent = rain_app::recent::load_recent(&settings_path);
    assert_eq!(loaded_recent[0], "Second.sheet");
    assert_eq!(loaded_recent[1], "First.sheet");
    assert!(recent_path.is_file());

    // Queue another write and quit without an explicit flush: Drop writes the last state.
    rt.update(|app, _tx| {
        app.set_sidebar_open(true);
        app.record_recent("Last.sheet");
    });
    drop(rt);
    let saved_raw = fs::read_to_string(&settings_path).unwrap();
    let saved: AppSettings = serde_json::from_str(&saved_raw).unwrap();
    assert!(saved.sidebar_open);
    let recents_raw = fs::read_to_string(&recent_path).unwrap();
    let recents: serde_json::Value = serde_json::from_str(&recents_raw).unwrap();
    assert_eq!(recents["items"][0], "Last.sheet");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&recent_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let tmp_entries: Vec<_> = fs::read_dir(tmp.path().join(".rain"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("recents-tmp") || name.contains("settings-tmp"))
        .collect();
    assert!(
        tmp_entries.is_empty(),
        "leftover temp files: {tmp_entries:?}"
    );
    drop(tokio_rt);
}
