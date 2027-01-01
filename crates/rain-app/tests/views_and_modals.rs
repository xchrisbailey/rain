use rain_app::app::AttachmentImageState;
use rain_app::editor::highlight::CodeSyntaxPalette;
use rain_app::editor::model::{EditorBlockKind, EditorDoc, extract_page_outline};
use rain_app::editor::table::TableAlign;
use rain_app::history::NavLocation;
use rain_app::tabs::{SplitContent, TabTarget};
use rain_core::{ProseFont, ProseSize};
use rune::{ClipboardContent, ClipboardImage, FileDialogKind, Key, KeyEvent, Mods, SaveFileChoice};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{
    ActiveView, AppMsg, CaptureDestination, ConnectionInfo, HistoryModalTab, QueryEmbedState,
    RainApp, RightPanelTab, SheetEmbedState, app_spec, app_titlebar,
};
use rain_app::ui::palette::{self, PaletteAction, PaletteEntry};
use rain_app::updater::{AvailableUpdate, UpdateInstallPhase, compute_sha256_hex};
use rain_client::{ClientError, RainClient};
use rain_core::{
    ActivitySource, AppSettings, CellAssignment, CellAssignments, CellRef, ConnectionMode,
    EditBatch, EditOp, PageExportFormat, PagePath, RollupOp, SavedView, SavedViewLayout,
    SpreadsheetPath, ThemeMode, ThemePreset, TodoFilter, parse_frontmatter,
};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn make_runtime(tmp: &TempDir) -> (Runtime<RainApp>, RainClient) {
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
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: true,
        embedded_server: Some(handle),
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let mut app_state = RainApp::from_existing_client(
        tokio_rt,
        client.clone(),
        conn,
        AppSettings::default(),
        settings_path,
    )
    .unwrap();
    app_state.suppress_external_open = true;
    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    (rt, client)
}

fn make_runtime_unseeded(
    vault: &std::path::Path,
    settings: AppSettings,
) -> (Runtime<RainApp>, RainClient, std::path::PathBuf) {
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(vault.to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: true,
        embedded_server: Some(handle),
    };
    let settings_path = vault.join(".rain/settings.json");
    let mut app_state = RainApp::from_existing_client(
        tokio_rt,
        client.clone(),
        conn,
        settings,
        settings_path.clone(),
    )
    .unwrap();
    app_state.suppress_external_open = true;
    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    (rt, client, settings_path)
}

fn pump_until(rt: &mut Runtime<RainApp>, pred: impl Fn(&RainApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("condition not reached within timeout");
}

fn send_cmd(rt: &mut Runtime<RainApp>, ch: char, shift: bool) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            shift,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn click_text_range(rt: &mut Runtime<RainApp>, key: &str, range: std::ops::Range<usize>) -> bool {
    let Some(rect) = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
    else {
        return false;
    };
    let mut first = None;
    let mut last = None;
    let mut x = rect[0] + 1.0;
    while x < rect[0] + rect[2] {
        if rt
            .text_offset_on_edge_line(key, true, x)
            .is_some_and(|offset| range.contains(&offset))
        {
            first.get_or_insert(x);
            last = Some(x);
        }
        x += 1.0;
    }
    let (Some(first), Some(last)) = (first, last) else {
        return false;
    };
    let x = (first + last) * 0.5;
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    true
}

#[test]
fn palette_fts_search_create_and_jump() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("Tailscale");
        app.refresh_palette_search();
    });
    pump_until(&mut rt, |app| !app.palette.hits.is_empty());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in palette: {:?}",
        rt.overflow_warnings()
    );

    // Unmatched query offers Create page "<query>"
    rt.update(|app, _tx| {
        app.palette.query.replace_text("BrandNewTopic");
        app.refresh_palette_search();
    });
    pump_until(&mut rt, |app| app.palette.hits.is_empty());
    let has_create = palette::build_entries(&rt.state)
        .iter()
        .any(|e| matches!(e, PaletteEntry::CreatePage(t) if t == "BrandNewTopic"));
    assert!(has_create);

    // Execute create entry
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::CreatePage("BrandNewTopic".into()));
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "BrandNewTopic.md")
    });
}

#[test]
fn aggregated_todos_toggle_persists_and_updates_sidebar_badge() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    let initial_open = rt.state.open_todo_count();
    assert!(initial_open >= 3);

    rt.update(|app, _tx| {
        app.open_todos_view();
    });
    pump_until(&mut rt, |app| !app.todos.items.is_empty());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in todos view: {:?}",
        rt.overflow_warnings()
    );

    let first_todo = rt.state.todos.items[0].clone();
    assert!(!first_todo.checked);

    rt.update(move |app, _tx| {
        app.toggle_aggregated_todo(first_todo.page_path.clone(), first_todo.block_index, true);
    });
    pump_until(&mut rt, |app| app.open_todo_count() == initial_open - 1);

    let todos_after = rt
        .state
        .rt
        .block_on(rt.state.client.list_todos(TodoFilter::Done, None))
        .unwrap();
    assert!(todos_after.len() >= 2);
}

#[test]
fn backlinks_panel_navigates_and_creates_unresolved_targets() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    // Welcome.md is loaded by default and linked by Inbox.md and Rain Guide.md.
    rt.update(|app, _tx| {
        app.active_view = ActiveView::Editor;
        app.toggle_backlinks();
    });
    pump_until(&mut rt, |app| {
        app.backlinks.for_path.as_ref().map(PagePath::as_str) == Some("Welcome.md")
    });
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in backlinks panel: {:?}",
        rt.overflow_warnings()
    );
    assert!(!rt.state.backlinks.backlinks.is_empty());
    assert!(
        rt.state
            .backlinks
            .outgoing
            .iter()
            .any(|o| o.resolved_path.is_none())
    );

    // Clicking unresolved outgoing link creates target page.
    let unresolved = rt
        .state
        .backlinks
        .outgoing
        .iter()
        .find(|o| o.resolved_path.is_none())
        .unwrap()
        .target_raw
        .clone();
    let expected_name = format!("{unresolved}.md");
    rt.update(move |app, _tx| {
        app.open_or_create_wikilink(&unresolved);
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == expected_name)
    });
    assert!(tmp.path().join(&expected_name).exists());
}

#[test]
fn pair_modal_renders_qr_claims_and_revokes_device() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    rt.update(|app, _tx| {
        app.open_pair_modal();
    });
    pump_until(&mut rt, |app| app.pair_modal.active_pair.is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in pair modal: {:?}",
        rt.overflow_warnings()
    );

    let uri = rt
        .state
        .pair_modal
        .active_pair
        .as_ref()
        .unwrap()
        .uri
        .clone();
    let tokio_rt = Arc::clone(&rt.state.rt);
    let (paired, info) = tokio_rt
        .block_on(RainClient::pair_claim(&uri, "Smoke Test Mac"))
        .unwrap();

    rt.update(|app, _tx| {
        app.refresh_devices();
    });
    pump_until(&mut rt, |app| {
        app.pair_modal
            .devices
            .iter()
            .any(|d| d.id == info.device_id)
    });

    let dev_id = info.device_id.clone();
    rt.update(move |app, _tx| {
        app.revoke_paired_device(&dev_id);
    });
    pump_until(&mut rt, |app| {
        app.pair_modal
            .devices
            .iter()
            .any(|d| d.id == info.device_id && d.revoked)
    });

    let err = tokio_rt.block_on(paired.list_pages(None)).unwrap_err();
    assert!(matches!(err, ClientError::Unauthorized(_)));
    let _ = fs::metadata(tmp.path().join(".rain/devices.json")).unwrap();
    let _ = ActiveView::Editor;
}

#[test]
fn folder_modal_icon_color_picker_move_and_rename() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    // Open Create Folder modal and verify zero overflows & zero traffic-light overlaps.
    rt.update(|app, _tx| {
        app.open_create_folder_modal(None);
        if let Some(m) = app.folder_modal.as_mut() {
            m.name.replace_text("Work");
            m.icon = Some("briefcase".into());
            m.color = Some("blue".into());
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in folder modal: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
        "traffic-light overlaps in folder modal"
    );

    // Create Work folder with briefcase icon and blue color.
    let work = rain_core::FolderPath::new("Work").unwrap();
    rt.update(move |app, _tx| {
        app.folder_modal = None;
        app.create_folder(work, Some("briefcase".into()), Some("blue".into()));
    });
    pump_until(&mut rt, |app| {
        app.folders.iter().any(|f| {
            f.path.as_str() == "Work"
                && f.icon.as_deref() == Some("briefcase")
                && f.color.as_deref() == Some("blue")
        })
    });
    assert!(tmp.path().join("Work").is_dir());

    // Move Welcome.md into Work using move_page_to_folder.
    let work_dest = rain_core::FolderPath::new("Work").unwrap();
    let welcome = PagePath::new("Welcome.md").unwrap();
    rt.update(move |app, _tx| {
        app.active_view = ActiveView::Editor;
        app.move_page_to_folder(welcome, Some(&work_dest));
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Work/Welcome.md")
    });
    assert!(tmp.path().join("Work/Welcome.md").exists());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with folder breadcrumb: {:?}",
        rt.overflow_warnings()
    );

    // Open Move Page modal and verify zero overflows.
    rt.update(|app, _tx| {
        if let Some(p) = app.doc.as_ref().map(|d| d.path.clone()) {
            app.open_move_page_modal(p);
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in move modal: {:?}",
        rt.overflow_warnings()
    );

    // Toggle collapse and verify persistence to settings.json.
    rt.update(|app, _tx| {
        app.move_modal = None;
        app.toggle_folder_collapsed("Work");
    });
    rt.frame(1.0 / 60.0);
    let saved = AppSettings::load(&tmp.path().join(".rain/settings.json")).unwrap();
    assert!(saved.collapsed_folders.contains("Work"));

    // Rename Work -> Studio and verify active page path updates cleanly.
    let from = rain_core::FolderPath::new("Work").unwrap();
    let to = rain_core::FolderPath::new("Studio").unwrap();
    rt.update(move |app, _tx| {
        app.rename_folder(from, to);
    });
    pump_until(&mut rt, |app| {
        app.folders.iter().any(|f| f.path.as_str() == "Studio")
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Studio/Welcome.md")
    });

    // Open Create Folder modal targeting Studio as parent and confirm parent picker renders cleanly.
    let studio = rain_core::FolderPath::new("Studio").unwrap();
    rt.update(move |app, _tx| {
        app.open_create_folder_modal(Some(studio));
        if let Some(m) = app.folder_modal.as_mut() {
            m.name.replace_text("Sub");
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("folder-modal-parent-list").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with parent picker: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
        "traffic-light overlaps with parent picker"
    );

    // Confirm nested folder creation via submit key (Enter).
    rt.key(rune::KeyEvent {
        key: rune::Key::Enter,
        mods: rune::Mods::default(),
    });
    pump_until(&mut rt, |app| {
        app.folders.iter().any(|f| f.path.as_str() == "Studio/Sub")
    });
    assert!(tmp.path().join("Studio/Sub").is_dir());
}

#[test]
fn home_dashboard_capture_pins_and_todos() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    assert_eq!(rt.state.active_view, ActiveView::Home);
    assert!(!rt.state.home.open_todos.is_empty());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows on initial home: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
        "traffic-light overlaps on initial home"
    );

    // Quick capture a Note to Inbox.
    rt.update(|app, _tx| {
        app.home.capture_kind = rain_app::ui::home_view::CaptureKind::Note;
        app.home.capture_input.replace_text("Captured thought");
        app.quick_capture_to_inbox();
    });
    pump_until(&mut rt, |app| {
        app.home
            .capture_feedback
            .as_deref()
            .is_some_and(|s| s.contains("note"))
    });
    let inbox_md = fs::read_to_string(tmp.path().join("Inbox.md")).unwrap();
    assert!(inbox_md.contains("Captured thought"), "{inbox_md}");

    // Quick capture a Todo to Inbox.
    let open_before = rt.state.home.open_todos.len();
    rt.update(|app, _tx| {
        app.home.capture_kind = rain_app::ui::home_view::CaptureKind::Todo;
        app.home.capture_input.replace_text("Follow up tomorrow");
        app.quick_capture_to_inbox();
    });
    pump_until(&mut rt, |app| {
        app.home
            .open_todos
            .iter()
            .any(|t| t.text == "Follow up tomorrow")
    });
    assert_eq!(rt.state.home.open_todos.len(), open_before + 1);
    let inbox_md = fs::read_to_string(tmp.path().join("Inbox.md")).unwrap();
    assert!(inbox_md.contains("- [ ] Follow up tomorrow"), "{inbox_md}");

    // Complete that todo directly from Home and verify disk + home list update.
    let captured_todo = rt
        .state
        .home
        .open_todos
        .iter()
        .find(|t| t.text == "Follow up tomorrow")
        .unwrap()
        .clone();
    rt.update(move |app, _tx| {
        app.toggle_aggregated_todo(captured_todo.page_path, captured_todo.block_index, true);
    });
    pump_until(&mut rt, |app| {
        !app.home
            .open_todos
            .iter()
            .any(|t| t.text == "Follow up tomorrow")
    });
    let inbox_md = fs::read_to_string(tmp.path().join("Inbox.md")).unwrap();
    assert!(inbox_md.contains("- [x] Follow up tomorrow"), "{inbox_md}");

    // Pin Welcome.md and verify persistence to settings.json.
    let welcome = PagePath::new("Welcome.md").unwrap();
    rt.update(move |app, _tx| {
        app.toggle_pin_page(&welcome);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("home-pinned-Welcome.md").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with pinned card: {:?}",
        rt.overflow_warnings()
    );
    let saved = AppSettings::load(&tmp.path().join(".rain/settings.json")).unwrap();
    assert_eq!(saved.pinned_pages, vec!["Welcome.md".to_owned()]);

    // Rename pinned page and verify pinned_pages follows it cleanly.
    let from = PagePath::new("Welcome.md").unwrap();
    let to = PagePath::new("Start Here.md").unwrap();
    rt.update(move |app, _tx| {
        app.rename_page(from, to);
    });
    pump_until(&mut rt, |app| {
        app.pinned_pages.iter().any(|p| p == "Start Here.md")
            && app.pages.iter().any(|p| p.path.as_str() == "Start Here.md")
    });
    let saved = AppSettings::load(&tmp.path().join(".rain/settings.json")).unwrap();
    assert_eq!(saved.pinned_pages, vec!["Start Here.md".to_owned()]);

    // Unpin Start Here.md.
    let start_here = PagePath::new("Start Here.md").unwrap();
    rt.update(move |app, _tx| {
        app.toggle_pin_page(&start_here);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.pinned_pages.is_empty());
    let saved = AppSettings::load(&tmp.path().join(".rain/settings.json")).unwrap();
    assert!(saved.pinned_pages.is_empty());
}

#[test]
fn calendar_home_card_modal_agenda_and_meeting_notes() {
    use chrono::{Duration as ChronoDuration, Utc};
    use rain_core::{
        CalendarEvent, CalendarEventStatus, CalendarPermission, CalendarProviderKind,
        CalendarSource,
    };
    use rain_server::calendar::MockCalendarProvider;

    let tmp = TempDir::new().unwrap();
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );

    let now = Utc::now();
    let start_1 = (now + ChronoDuration::hours(1)).to_rfc3339();
    let end_1 = (now + ChronoDuration::hours(2)).to_rfc3339();
    let uid_1 = format!("cal-ev-1@{start_1}");
    let start_2 = (now + ChronoDuration::hours(3)).to_rfc3339();
    let end_2 = (now + ChronoDuration::hours(4)).to_rfc3339();
    let uid_2 = format!("cal-ev-2@{start_2}");

    let mock = Arc::new(MockCalendarProvider::new(
        CalendarPermission::NotDetermined,
        vec![
            CalendarSource {
                id: "icloud-work".into(),
                provider: CalendarProviderKind::AppleEventKit,
                account: "iCloud".into(),
                title: "Work".into(),
                color_hex: Some("#2563EB".into()),
                read_only: false,
                enabled: true,
            },
            CalendarSource {
                id: "gmail-personal".into(),
                provider: CalendarProviderKind::AppleEventKit,
                account: "Gmail".into(),
                title: "Personal".into(),
                color_hex: Some("#16A34A".into()),
                read_only: false,
                enabled: true,
            },
        ],
        vec![
            CalendarEvent {
                uid: uid_1.clone(),
                event_id: "cal-ev-1".into(),
                calendar_id: "icloud-work".into(),
                calendar_title: "Work".into(),
                account: "iCloud".into(),
                color_hex: Some("#2563EB".into()),
                title: "Roadmap Sync".into(),
                start_at: start_1,
                end_at: end_1,
                all_day: false,
                location: Some("Zoom".into()),
                url: None,
                notes: None,
                status: CalendarEventStatus::Confirmed,
                linked_page: None,
            },
            CalendarEvent {
                uid: uid_2,
                event_id: "cal-ev-2".into(),
                calendar_id: "gmail-personal".into(),
                calendar_title: "Personal".into(),
                account: "Gmail".into(),
                color_hex: Some("#16A34A".into()),
                title: "Errands".into(),
                start_at: start_2,
                end_at: end_2,
                all_day: false,
                location: None,
                url: None,
                notes: None,
                status: CalendarEventStatus::Confirmed,
                linked_page: None,
            },
        ],
    ));

    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.seed_if_empty = true;
    cfg.enable_watcher = false;
    cfg.calendar_provider = Some(mock);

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
        tokio_rt,
        client,
        conn,
        AppSettings::default(),
        settings_path,
    )
    .unwrap();
    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);

    // NotDetermined state renders Connect Apple Calendar button cleanly.
    assert!(rt.find("home-calendar-connect-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    assert!(rain_app::smoke::traffic_light_overlaps(&rt).is_empty());

    // Request access -> Authorized + both iCloud and Gmail events loaded.
    rt.update(|app, _tx| {
        app.request_calendar_access();
    });
    pump_until(&mut rt, |app| {
        app.calendar.status.permission == CalendarPermission::Authorized
            && app.calendar.events.len() == 2
    });
    assert!(rt.find("home-schedule-card").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    assert!(rain_app::smoke::traffic_light_overlaps(&rt).is_empty());

    // Open Calendar Settings modal and toggle Gmail off.
    rt.update(|app, _tx| {
        app.open_calendar_modal();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("calendar-modal").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );

    rt.update(|app, _tx| {
        app.toggle_calendar_enabled("gmail-personal");
    });
    pump_until(&mut rt, |app| app.calendar.events.len() == 1);
    assert_eq!(rt.state.calendar.events[0].title, "Roadmap Sync");

    // Switch to dedicated Calendar agenda view (`Cmd+3`) and check top-aligned 740 pt geometry.
    rt.update(|app, _tx| {
        app.calendar.modal_open = false;
        app.open_calendar_view();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Calendar);
    assert!(rt.find("calendar-view").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    assert!(rain_app::smoke::traffic_light_overlaps(&rt).is_empty());

    let cal_col = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("calendar-column"))
        .unwrap()
        .rect;
    assert!(
        cal_col[1] < 90.0,
        "expected calendar-column near top, got y={}",
        cal_col[1]
    );
    assert!(
        (cal_col[2] - 740.0).abs() < 1.0,
        "expected 740 pt column, got w={}",
        cal_col[2]
    );

    // Each day header offers a subtle Daily note button that opens or creates that day's note.
    let event_day = chrono::DateTime::parse_from_rfc3339(&rt.state.calendar.events[0].start_at)
        .unwrap()
        .with_timezone(&chrono::Local)
        .date_naive();
    let daily_key = format!("calendar-daily-note-{event_day}");
    assert!(rt.find(&daily_key).is_some(), "missing {daily_key}");
    rt.click(&daily_key);
    rt.frame(1.0 / 60.0);
    let daily_path = format!("Daily/{}.md", event_day.format("%Y-%m-%d"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == daily_path)
    });
    assert!(tmp.path().join(&daily_path).is_file());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after opening daily note from calendar: {:?}",
        rt.overflow_warnings()
    );
    rt.update(|app, _tx| {
        app.open_calendar_view();
    });
    rt.frame(1.0 / 60.0);

    // Check minimum window width (760x520) on Calendar view with sidebar collapsed.
    let mut rt_min = App::new(app_spec(|| unreachable!()))
        .with_state({
            let tmp2 = TempDir::new().unwrap();
            let tokio_rt2 = Arc::new(
                Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap(),
            );
            let mut cfg2 = ServerConfig::new(tmp2.path().to_path_buf());
            cfg2.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
            cfg2.seed_if_empty = true;
            cfg2.enable_watcher = false;
            let h2 = tokio_rt2.block_on(RainServer::start(cfg2)).unwrap();
            let c2 = RainClient::new(h2.base_url(), h2.local_token());
            let conn2 = ConnectionInfo {
                mode: ConnectionMode::Local,
                server_url: h2.base_url().to_owned(),
                ws_connected: true,
                embedded_server: Some(h2),
            };
            let mut s2 = RainApp::from_existing_client(
                tokio_rt2,
                c2,
                conn2,
                AppSettings::default(),
                tmp2.path().join(".rain/settings.json"),
            )
            .unwrap();
            s2.active_view = ActiveView::Calendar;
            s2.sidebar_open = false;
            s2
        })
        .titlebar(app_titlebar())
        .headless_runtime((760.0, 520.0), Env::new(true, 2.0));
    rt_min.frame(1.0 / 60.0);
    assert!(
        rt_min.overflow_warnings().is_empty(),
        "{:?}",
        rt_min.overflow_warnings()
    );
    assert!(rain_app::smoke::traffic_light_overlaps(&rt_min).is_empty());

    // Create linked event note from Calendar event and verify idempotency.
    let uid_create = uid_1.clone();
    rt.update(move |app, _tx| {
        app.open_or_create_event_note(&uid_create);
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str().starts_with("Events/"))
    });
    let created_path = rt.state.doc.as_ref().unwrap().path.clone();

    let uid_reopen = uid_1;
    rt.update(move |app, _tx| {
        app.open_or_create_event_note(&uid_reopen);
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|d| d.path == created_path)
    });
}

#[test]
fn all_theme_presets_render_light_and_dark_without_overflows_or_overlaps() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let settings_path = tmp.path().join(".rain/settings.json");

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
                app.close_overlays();
                app.sidebar_open = true;
                app.backlinks_open = false;
                app.active_view = ActiveView::Home;
            });
            // Pump two frames so Cx::set_titlebar updates chrome_insets.
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            let tb = rain_app::app::titlebar_for_state(&rt.state, mode == ThemeMode::Dark);
            let pal =
                rain_app::ui::theme::ThemePalette::for_theme(preset, mode, mode == ThemeMode::Dark);
            if pal.floating_sidebar {
                assert_eq!(
                    tb.traffic_lights_origin(),
                    Some((pal.sidebar_inset + 16.0, pal.sidebar_inset + 13.0)),
                    "floating sidebar traffic light origin for ({preset:?}, {mode:?})"
                );
            } else {
                assert_eq!(tb.traffic_lights_origin(), None);
            }
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Home ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps in Home ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );

            // Collapsed sidebar restores standard titlebar origin & clears traffic lights.
            rt.update(|app, _tx| {
                app.sidebar_open = false;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rain_app::app::titlebar_for_state(&rt.state, mode == ThemeMode::Dark)
                    .traffic_lights_origin(),
                None
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps in collapsed Home ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
            rt.update(|app, _tx| {
                app.sidebar_open = true;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);

            // Editor + Backlinks
            rt.update(|app, _tx| {
                app.active_view = ActiveView::Editor;
                app.backlinks_open = true;
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Editor+Backlinks ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps in Editor+Backlinks ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );

            // Todos
            rt.update(|app, _tx| {
                app.backlinks_open = false;
                app.open_todos_view();
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Todos ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );

            // Calendar
            rt.update(|app, _tx| {
                app.open_calendar_view();
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Calendar ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );

            // Command Palette
            rt.update(|app, _tx| {
                app.open_palette();
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Palette ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );

            let loaded = AppSettings::load(&settings_path).unwrap();
            assert_eq!(loaded.theme_preset, preset);
        }
    }
}

#[test]
fn daily_note_cmd_d_sidebar_home_palette_and_custom_dates() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let today = chrono::Local::now().date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();
    let expected = format!("Daily/{today_str}.md");

    // Cmd+D from Home creates and opens today's daily note.
    rt.key(rune::KeyEvent {
        key: rune::Key::Command('d'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == expected)
    });
    assert!(tmp.path().join(&expected).is_file());
    let doc = rt.state.doc.as_ref().unwrap();
    assert_eq!(doc.title_edit.text, today_str);
    assert_eq!(doc.rev.value(), 1);
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in daily note editor: {:?}",
        rt.overflow_warnings()
    );
    assert!(rt.find("sidebar-today-btn").is_some());

    // Delete the page, then let the Today sidebar button recreate and open it.
    let client = rt.state.client.clone();
    let tokio_rt = Arc::clone(&rt.state.rt);
    let delete_path = PagePath::new(&expected).unwrap();
    tokio_rt
        .block_on(client.delete_page(&delete_path, true))
        .unwrap();
    assert!(!tmp.path().join(&expected).exists());
    pump_until(&mut rt, |app| {
        !app.pages.iter().any(|p| p.path.as_str() == expected)
    });
    rt.update(|app, _tx| {
        app.open_home_view();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sidebar-today-btn");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == expected)
    });
    assert!(tmp.path().join(&expected).is_file());
    assert_eq!(rt.state.doc.as_ref().unwrap().rev.value(), 1);

    // Home topbar CTAs are hidden while sidebar is open, and appear once sidebar is closed.
    rt.update(|app, _tx| {
        app.open_home_view();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("home-topbar-today").is_none());
    assert!(rt.find("home-topbar-search").is_none());
    assert!(rt.find("home-topbar-new-page").is_none());
    rt.update(|app, _tx| {
        app.set_sidebar_open(false);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("home-topbar-today").is_some());
    assert!(rt.find("home-topbar-search").is_some());
    assert!(rt.find("home-topbar-new-page").is_some());
    rt.click("home-topbar-today");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == expected)
    });
    assert!(palette::build_entries(&rt.state).iter().any(|entry| {
        matches!(
            entry,
            PaletteEntry::Action(palette::PaletteAction::OpenDailyNote)
        )
    }));
    rt.update(|app, _tx| {
        app.open_home_view();
        palette::execute_entry(
            app,
            PaletteEntry::Action(palette::PaletteAction::OpenDailyNote),
        );
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == expected)
    });

    // Explicit date opens that calendar day's daily note.
    rt.update(|app, _tx| {
        app.open_daily_note(Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 29).unwrap()));
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Daily/2026-12-29.md")
    });
    assert!(tmp.path().join("Daily/2026-12-29.md").is_file());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after custom daily note: {:?}",
        rt.overflow_warnings()
    );
}

#[test]
fn trash_view_restores_conflict_copy_and_confirms_permanent_deletes() {
    use rain_app::ui::palette::PaletteAction;
    use rain_core::SpreadsheetPath;

    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);

    // Palette exposes "View Trash" as an action.
    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("trash");
    });
    rt.frame(1.0 / 60.0);
    assert!(
        palette::build_entries(&rt.state)
            .iter()
            .any(|entry| { matches!(entry, PaletteEntry::Action(PaletteAction::ViewTrash)) })
    );
    rt.update(|app, _tx| {
        app.palette_open = false;
        app.request_empty_trash_confirm();
    });
    assert!(rt.state.trash.pending_confirm.is_none());

    // Delete a Page and a Spreadsheet to Trash through the server.
    let page = PagePath::new("Trash/Restore Me.md").unwrap();
    let sheet = SpreadsheetPath::new("Trash/Budget.sheet").unwrap();
    rt.state
        .rt
        .block_on(client.create_page(&page, Some("Restore Me"), Some("original body")))
        .unwrap();
    rt.state
        .rt
        .block_on(client.create_spreadsheet(&sheet, Some("Sheet1")))
        .unwrap();
    rt.state
        .rt
        .block_on(client.delete_page(&page, false))
        .unwrap();
    rt.state
        .rt
        .block_on(client.delete_spreadsheet(&sheet, false))
        .unwrap();
    pump_until(&mut rt, |app| {
        app.trash.items.len() == 2
            && app
                .trash
                .items
                .iter()
                .any(|item| item.kind == rain_core::TrashItemKind::Page)
            && app
                .trash
                .items
                .iter()
                .any(|item| item.kind == rain_core::TrashItemKind::Spreadsheet)
    });
    assert!(rt.find("sidebar-trash-btn").is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("sidebar-trash-badge"))
    );

    // Open Trash view via shortcut and verify no overflows + row controls render.
    rt.update(|app, _tx| {
        app.open_trash_view();
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Trash && app.trash.items.len() == 2
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("trash-view").is_some());
    assert!(rt.find("trash-empty-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in Trash view: {:?}",
        rt.overflow_warnings()
    );
    let page_id = rt
        .state
        .trash
        .items
        .iter()
        .find(|item| item.kind == rain_core::TrashItemKind::Page)
        .unwrap()
        .id
        .clone();
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.key.as_deref() == Some(format!("trash-restore-{page_id}").as_str()))
    );

    // Recreate the destination so Restore hits 409 Conflict and shows inline "Restore as Copy".
    rt.state
        .rt
        .block_on(client.create_page(&page, Some("Replacement"), Some("new body")))
        .unwrap();
    rt.update(|app, _tx| {
        app.restore_trash_item(&page_id, false);
    });
    pump_until(&mut rt, |app| {
        app.trash
            .conflict
            .as_ref()
            .is_some_and(|conflict| conflict.id == page_id)
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.key.as_deref() == Some(format!("trash-conflict-{page_id}").as_str()))
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with trash conflict banner: {:?}",
        rt.overflow_warnings()
    );

    // Restore as Copy succeeds, returns to Editor, and updates sidebar pages.
    rt.update(|app, _tx| {
        app.restore_trash_item(&page_id, true);
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Trash/Restore Me (restored).md")
            && app
                .pages
                .iter()
                .any(|p| p.path.as_str() == "Trash/Restore Me (restored).md")
            && app.trash.conflict.is_none()
    });
    assert!(
        rt.state
            .pages
            .iter()
            .any(|p| p.path.as_str() == "Trash/Restore Me (restored).md")
    );
    assert!(tmp.path().join("Trash/Restore Me (restored).md").is_file());

    // Spreadsheet remains in Trash; permanent delete requires explicit confirmation.
    let sheet_id = rt
        .state
        .trash
        .items
        .iter()
        .find(|item| item.kind == rain_core::TrashItemKind::Spreadsheet)
        .unwrap()
        .id
        .clone();
    rt.update(|app, _tx| {
        app.open_trash_view();
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Trash && app.trash.items.len() == 1
    });
    let confirm_id = sheet_id.clone();
    rt.update(move |app, _tx| {
        app.request_delete_trash_confirm(&confirm_id, "Budget");
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("trash-confirm-modal").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in Trash confirm modal: {:?}",
        rt.overflow_warnings()
    );
    assert_eq!(rt.state.rt.block_on(client.list_trash()).unwrap().len(), 1);
    rt.update(|app, _tx| {
        app.cancel_trash_confirm();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("trash-confirm-modal").is_none());
    assert_eq!(rt.state.trash.items.len(), 1);

    let confirm_id = sheet_id.clone();
    rt.update(move |app, _tx| {
        app.request_delete_trash_confirm(&confirm_id, "Budget");
        app.confirm_trash_action();
    });
    pump_until(&mut rt, |app| app.trash.items.is_empty());
    assert!(rt.find("trash-confirm-modal").is_none());
    assert!(!tmp.path().join(".rain/trash").join(&sheet_id).exists());

    // Empty Trash confirmation flow and WebSocket TrashChanged refresh.
    for name in ["Empty One.md", "Empty Two.md"] {
        let p = PagePath::new(name).unwrap();
        rt.state
            .rt
            .block_on(client.create_page(&p, Some(name), None))
            .unwrap();
        rt.state.rt.block_on(client.delete_page(&p, false)).unwrap();
    }
    pump_until(&mut rt, |app| app.trash.items.len() == 2);
    rt.update(|app, _tx| {
        app.open_trash_view();
        app.request_empty_trash_confirm();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("trash-confirm-modal").is_some());
    rt.update(|app, _tx| {
        app.confirm_trash_action();
    });
    pump_until(&mut rt, |app| app.trash.items.is_empty());
    assert!(rt.find("trash-confirm-modal").is_none());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after emptying Trash: {:?}",
        rt.overflow_warnings()
    );
}

#[test]
fn sidebar_todos_and_palette_tag_filters_stay_overflow_free() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);

    let create_client = client.clone();
    rt.state.rt.block_on(async move {
        create_client
            .create_page(
                &PagePath::new("Work/Plan.md").unwrap(),
                Some("Plan"),
                Some(
                    "---\ntags: [work, rain/app]\n---\n\n# Plan\n\nShip #work/rain.\n\n- [ ] Review #release\n- [ ] Write docs\n",
                ),
            )
            .await
            .unwrap();
        create_client
            .create_page(
                &PagePath::new("Work/Other.md").unwrap(),
                Some("Other"),
                Some("---\ntag: work\n---\n\n- [ ] Call vendor\n"),
            )
            .await
            .unwrap();
        create_client
            .create_page(
                &PagePath::new("Untagged.md").unwrap(),
                Some("Untagged"),
                Some("Plain note.\n"),
            )
            .await
            .unwrap();
    });

    rt.update(|app, _tx| app.refresh_tags());
    pump_until(&mut rt, |app| {
        app.tags.iter().any(|t| t.tag == "work" && t.count == 2)
    });
    assert!(rt.state.tags.iter().any(|t| t.tag == "work/rain"));

    rt.update(|app, _tx| app.open_home_view());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-tags-header").is_some());
    assert!(rt.find("sidebar-tag-work").is_none());
    rt.click("sidebar-tags-header");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-tag-work").is_some());
    assert!(rt.find("sidebar-clear-tag-filter").is_none());
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.overflow_warnings().is_empty(),
            "overflows in sidebar with tags ({preset:?}): {:?}",
            rt.overflow_warnings()
        );
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    rt.click("sidebar-tag-work");
    pump_until(&mut rt, |app| {
        app.active_tag_filter.as_deref() == Some("work") && app.tag_filtered_pages.len() == 2
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-clear-tag-filter").is_some());
    assert!(rt.find("sidebar-page-Work/Plan.md").is_some());
    assert!(rt.find("sidebar-page-Work/Other.md").is_some());
    assert!(rt.find("sidebar-page-Untagged.md").is_none());
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.overflow_warnings().is_empty(),
            "overflows in sidebar with active tag filter ({preset:?}): {:?}",
            rt.overflow_warnings()
        );
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);

    rt.click("sidebar-clear-tag-filter");
    pump_until(&mut rt, |app| {
        app.active_tag_filter.is_none() && app.tag_filtered_pages.is_empty()
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sidebar-clear-tag-filter").is_none());
    assert!(rt.find("sidebar-page-Untagged.md").is_some());

    rt.update(|app, _tx| app.open_todos_view());
    pump_until(&mut rt, |app| !app.todos.items.is_empty());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("todos-tag-filter-all").is_some());
    assert!(rt.find("todos-tag-filter-work").is_some());
    rt.click("todos-tag-filter-work");
    pump_until(&mut rt, |app| {
        app.todos_tag_filter.as_deref() == Some("work")
            && app.todos.items.len() == 3
            && app
                .todos
                .items
                .iter()
                .any(|i| i.page_path.as_str() == "Work/Plan.md")
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .todos
            .items
            .iter()
            .all(|i| i.page_path.as_str().starts_with("Work/"))
    );
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.overflow_warnings().is_empty(),
            "overflows in todos tag filter ({preset:?}): {:?}",
            rt.overflow_warnings()
        );
    }
    rt.update(|app, _tx| app.set_theme_preset(ThemePreset::Atelier));
    rt.frame(1.0 / 60.0);
    rt.click("todos-tag-filter-all");
    pump_until(&mut rt, |app| {
        app.todos_tag_filter.is_none() && app.todos.items.len() > 3
    });

    rt.update(|app, _tx| {
        app.open_palette();
        app.palette.query.replace_text("#work");
    });
    let entries = palette::build_entries(&rt.state);
    assert_eq!(
        entries.first(),
        Some(&PaletteEntry::TagFilter("work".into()))
    );
    rt.update(|app, _tx| {
        assert!(palette::execute_selected(app));
    });
    pump_until(&mut rt, |app| {
        app.active_tag_filter.as_deref() == Some("work") && app.tag_filtered_pages.len() == 2
    });
    assert!(!rt.state.palette_open);
    rt.frame(1.0 / 60.0);
    assert!(rt.overflow_warnings().is_empty());
}

#[test]
fn editor_pastes_image_and_renders_without_overflow() {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let path = PagePath::new("Images.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(create_path, Some("Images".into()), Some("Intro".into()));
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Images.md")
    });

    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let block_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    rt.update(move |_app, tx| {
        tx.focus(
            rain_app::editor::model::EditorDoc::block_key(&block_id),
            false,
        );
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Normal text paste still reaches the focused TextEdit.
    clipboard.set_content(ClipboardContent::new(" hello"));
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.blocks[0].edit.text.contains("hello"))
    });

    // Pasting a clipboard image uploads it and inserts an image block.
    let image = ClipboardImage::from_png(TINY_PNG.to_vec()).unwrap();
    let content = ClipboardContent::default().with_image(image);
    clipboard.set_content(content);
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                matches!(&b.kind, EditorBlockKind::Image { url, .. } if url.starts_with("attachments/"))
            })
        })
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            !doc.dirty
                && !doc.save_in_flight
                && doc.blocks.iter().any(|b| match &b.kind {
                    EditorBlockKind::Image { url, .. } => {
                        rain_core::resolve_attachment_path(&doc.path, url).is_some_and(|path| {
                            matches!(
                                app.loaded_images.get(path.as_str()),
                                Some(AttachmentImageState::Ready(img)) if img.size().is_some()
                            )
                        })
                    }
                    _ => false,
                })
        })
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let image_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| b.is_image())
                .map(|b| b.id.clone())
        })
        .unwrap();
    assert!(rt.find(&format!("editor-image-{image_id}")).is_some());
    assert!(
        rt.find(&format!("editor-image-pixels-{image_id}"))
            .is_some()
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "image editor overflows: {:?}",
        rt.overflow_warnings()
    );
    let markdown = fs::read_to_string(tmp.path().join("Images.md")).unwrap();
    assert!(
        markdown.contains("![pasted-image](attachments/pasted-image-"),
        "{markdown}"
    );
    assert!(!markdown.contains("<!--"));
}

#[test]
fn editor_find_and_replace_shortcuts_navigation_and_undo() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    let path = PagePath::new("Find UI.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Find UI".into()),
            Some("Alpha one\n\nBeta alpha\n\nGamma ALPHA alpha".into()),
        );
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Find UI.md")
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Editor);
    assert_eq!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .map(|b| b.edit.text.as_str())
            .collect::<Vec<_>>(),
        vec!["Alpha one", "Beta alpha", "Gamma ALPHA alpha"]
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "initial find page overflows: {:?}",
        rt.overflow_warnings()
    );

    // Cmd+F opens the find bar, focuses its input, and does not show the replace row.
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.find.open);
    assert!(!rt.state.find.replace_open);
    assert!(rt.find("editor-find-bar").is_some());
    assert!(rt.find("editor-replace-input").is_none());
    let find_input = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("editor-find-input"))
        .expect("find input element");
    assert!(find_input.focused, "find input should receive focus");
    assert!(
        rt.overflow_warnings().is_empty(),
        "find bar overflows: {:?}",
        rt.overflow_warnings()
    );

    // Typing the query finds matches across every block and selects the first match.
    for ch in "alpha".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.find.query.text, "alpha");
    assert_eq!(rt.state.find.matches.len(), 4);
    assert_eq!(rt.state.find.current, 0);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[0].edit.selected(),
        "Alpha"
    );
    assert_eq!(rt.state.doc.as_ref().unwrap().focused_block, 0);

    // Enter and Shift+Enter step across blocks and wrap cleanly.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.find.current, 1);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[1].edit.selected(),
        "alpha"
    );
    assert_eq!(rt.state.doc.as_ref().unwrap().focused_block, 1);

    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.find.current, 0);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[0].edit.selected(),
        "Alpha"
    );

    // Cmd+G / Cmd+Shift+G step next and previous while the bar is open.
    rt.key(KeyEvent {
        key: Key::Command('g'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.find.current, 1);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[1].edit.selected(),
        "alpha"
    );
    rt.key(KeyEvent {
        key: Key::Command('g'),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.find.current, 0);

    // Cmd+Alt+F shows the replace row and focuses the find input.
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: Mods {
            cmd: true,
            alt: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.find.replace_open);
    assert!(rt.find("editor-replace-input").is_some());
    assert!(rt.find("editor-replace-one-btn").is_some());
    assert!(rt.find("editor-replace-all-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "replace row overflows: {:?}",
        rt.overflow_warnings()
    );

    // Focus replace input, type replacement, Enter replaces one match.
    rt.update(|_app, tx| tx.focus("editor-replace-input", false));
    rt.frame(1.0 / 60.0);
    for ch in "omega".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.find.replacement.text, "omega");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[0].edit.text,
        "omega one"
    );
    assert_eq!(rt.state.find.matches.len(), 3);
    assert!(rt.state.doc.as_ref().unwrap().dirty);

    // Escape closes the bar and returns focus to the active editor block.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.find.open);
    assert!(rt.find("editor-find-bar").is_none());
    let active_idx = rt.state.doc.as_ref().unwrap().focused_block;
    let active_id = rt.state.doc.as_ref().unwrap().blocks[active_idx].id.clone();
    let active_key = EditorDoc::block_key(&active_id);
    let block_el = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(active_key.as_str()))
        .expect("active block element");
    assert!(block_el.focused, "Escape should refocus the active block");

    // Cmd+Z undoes the single replacement from the editor.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[0].edit.text,
        "Alpha one"
    );

    // Reopen find, toggle case, and verify the match set narrows to exact-case only.
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.find.open);
    assert_eq!(rt.state.find.matches.len(), 4);
    rt.click("editor-find-case-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.find.case_sensitive);
    assert_eq!(rt.state.find.matches.len(), 2);
    rt.click("editor-find-case-btn");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.find.case_sensitive);
    assert_eq!(rt.state.find.matches.len(), 4);

    // Replace All updates every block in one shot and one Cmd+Z restores them all.
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: Mods {
            cmd: true,
            alt: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        app.find.replacement.replace_text("beta");
    });
    rt.frame(1.0 / 60.0);
    rt.click("editor-replace-all-btn");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .map(|b| b.edit.text.as_str())
            .collect::<Vec<_>>(),
        vec!["beta one", "Beta beta", "Gamma beta beta"]
    );
    assert!(rt.state.find.matches.is_empty());
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .map(|b| b.edit.text.as_str())
            .collect::<Vec<_>>(),
        vec!["Alpha one", "Beta alpha", "Gamma ALPHA alpha"]
    );
    assert_eq!(rt.state.find.matches.len(), 4);

    // Cmd+F pre-fills from a single-line selection in the focused block.
    rt.update(|app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.blocks[0].edit.set_selection(6, 9);
            doc.focused_block = 0;
        }
    });
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.find.replace_open);
    assert_eq!(rt.state.find.query.text, "one");
    assert_eq!(rt.state.find.matches.len(), 1);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);

    // Find bar (with replace row) stays overflow-free across all theme presets and modes.
    rt.update(|app, _tx| {
        app.find.open = true;
        app.find.replace_open = true;
        app.find.query.replace_text("alpha");
        app.recompute_find_matches();
    });
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "find bar overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps with find bar ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }
}

#[test]
fn editor_cmd_l_link_popover_apply_edit_remove_and_theme_overflows() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let path = PagePath::new("Links UI.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Links UI".into()),
            Some("Visit Rain".into()),
        );
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Links UI.md" && !doc.dirty && !doc.save_in_flight
        })
    });
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().unwrap();
        doc.focused_block = 0;
        doc.blocks[0].edit.set_selection(6, 10);
    });
    rt.frame(1.0 / 60.0);

    // Cmd+L opens the popover prefilled from the selection and focuses the URL field.
    rt.key(KeyEvent {
        key: Key::Command('l'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let popover = rt.state.link_popover.as_ref().expect("link popover open");
    assert_eq!(popover.label.text, "Rain");
    assert!(popover.url.text.is_empty());
    assert_eq!(popover.range, (6, 10));
    assert!(!popover.editing_existing);
    assert!(popover.error.is_none());
    assert!(rt.find("editor-link-popover").is_some());
    assert!(rt.find("editor-link-label-input").is_some());
    assert!(rt.find("editor-link-url-input").is_some());
    assert!(rt.find("editor-link-apply-btn").is_some());
    assert!(rt.find("editor-link-cancel-btn").is_some());
    assert!(rt.find("editor-link-remove-btn").is_none());
    let url_input = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("editor-link-url-input"))
        .expect("url input element");
    assert!(url_input.focused, "URL input should receive focus");
    assert!(
        rt.overflow_warnings().is_empty(),
        "link popover overflows: {:?}",
        rt.overflow_warnings()
    );

    // Typing an unsafe scheme surfaces an inline error and does not apply.
    for ch in "javascript:alert(1)".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let popover = rt.state.link_popover.as_ref().expect("popover stays open");
    assert!(popover.error.is_some());
    assert!(rt.state.doc.as_ref().is_some_and(|doc| !doc.dirty));
    assert!(
        !rt.state.doc.as_ref().unwrap().blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, rune::Mark::Link(_)))
    );

    // Entering a safe URL and pressing Enter applies the link and refocuses the block.
    rt.update(|app, _tx| {
        let popover = app.link_popover.as_mut().unwrap();
        popover.url.replace_text("https://example.com");
        popover.error = None;
    });
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.link_popover.is_none());
    assert!(rt.find("editor-link-popover").is_none());
    let doc = rt.state.doc.as_ref().unwrap();
    assert!(doc.dirty);
    assert_eq!(doc.blocks[0].edit.text, "Visit Rain");
    assert!(doc.blocks[0].edit.marks().iter().any(|m| {
        m.start == 6 && m.end == 10 && m.mark == rune::Mark::Link("https://example.com".into())
    }));
    let block_id = doc.blocks[0].id.clone();
    let block_key = EditorDoc::block_key(&block_id);
    assert!(
        rt.elements()
            .into_iter()
            .any(|e| e.key.as_deref() == Some(block_key.as_str()) && e.focused),
        "applying link should refocus the block"
    );
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && fs::read_to_string(tmp.path().join("Links UI.md"))
                .is_ok_and(|md| md.contains("[Rain](https://example.com)"))
    });
    let saved = fs::read_to_string(tmp.path().join("Links UI.md")).unwrap();
    assert!(saved.contains("[Rain](https://example.com)"), "{saved}");
    assert!(!saved.contains("<!--"));

    // Cmd+L on the existing link opens the editor pre-filled and offers Remove.
    rt.key(KeyEvent {
        key: Key::Command('l'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    let popover = rt
        .state
        .link_popover
        .as_ref()
        .expect("existing link popover");
    assert!(popover.editing_existing);
    assert_eq!(popover.label.text, "Rain");
    assert_eq!(popover.url.text, "https://example.com");
    assert!(rt.find("editor-link-remove-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "existing link popover overflows: {:?}",
        rt.overflow_warnings()
    );

    // Zero overflow across all four presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "link popover overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);

    // Editing the URL and pressing Apply updates the link and persists it.
    rt.update(|app, _tx| {
        app.link_popover
            .as_mut()
            .unwrap()
            .url
            .replace_text("https://rust-lang.org");
    });
    rt.frame(1.0 / 60.0);
    rt.click("editor-link-apply-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.link_popover.is_none());
    assert!(rt.state.doc.as_ref().is_some_and(|doc| doc.dirty));
    assert!(
        rt.state.doc.as_ref().unwrap().blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| m.mark == rune::Mark::Link("https://rust-lang.org".into()))
    );
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && fs::read_to_string(tmp.path().join("Links UI.md"))
                .is_ok_and(|md| md.contains("[Rain](https://rust-lang.org)"))
    });

    // Cmd+L again, then Remove strips the mark while keeping the text; Cmd+Z restores it.
    rt.key(KeyEvent {
        key: Key::Command('l'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .link_popover
            .as_ref()
            .is_some_and(|popover| popover.editing_existing)
    );
    rt.click("editor-link-remove-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.link_popover.is_none());
    let doc = rt.state.doc.as_ref().unwrap();
    assert!(doc.dirty);
    assert_eq!(doc.blocks[0].edit.text, "Visit Rain");
    assert!(
        !doc.blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, rune::Mark::Link(_)))
    );
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && fs::read_to_string(tmp.path().join("Links UI.md"))
                .is_ok_and(|md| md.contains("Visit Rain") && !md.contains("rust-lang.org"))
    });
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.doc.as_ref().unwrap().blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| m.mark == rune::Mark::Link("https://rust-lang.org".into()))
    );
}

#[test]
fn editor_paste_url_onto_selection_auto_links_and_undoes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    let path = PagePath::new("Paste Link.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Paste Link".into()),
            Some("Example docs".into()),
        );
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Paste Link.md" && !doc.dirty && !doc.save_in_flight
        })
    });
    let block_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let block_key = EditorDoc::block_key(&block_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_selection(8, 12);
        }
        tx.focus(block_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Pasting a URL onto selected text wraps the selection in a link in one undoable step.
    clipboard.set_content(ClipboardContent::new("https://example.com"));
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let doc = rt.state.doc.as_ref().unwrap();
    assert_eq!(doc.blocks[0].edit.text, "Example docs");
    assert!(doc.dirty);
    assert!(doc.blocks[0].edit.marks().iter().any(|m| {
        m.start == 8 && m.end == 12 && m.mark == rune::Mark::Link("https://example.com".into())
    }));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && fs::read_to_string(tmp.path().join("Paste Link.md"))
                .is_ok_and(|md| md.contains("[docs](https://example.com)"))
    });

    // One Cmd+Z removes the auto-link and restores plain text.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    let doc = rt.state.doc.as_ref().unwrap();
    assert_eq!(doc.blocks[0].edit.text, "Example docs");
    assert!(
        !doc.blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, rune::Mark::Link(_)))
    );

    // Pasting plain non-URL text behaves as normal text paste.
    let block_key = EditorDoc::block_key(&block_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_selection(8, 12);
        }
        tx.focus(block_key, false);
    });
    rt.frame(1.0 / 60.0);
    clipboard.set_content(ClipboardContent::new("plain"));
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.blocks[0].edit.text == "Example plain")
    });
    assert!(
        !rt.state.doc.as_ref().unwrap().blocks[0]
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, rune::Mark::Link(_)))
    );
}

#[test]
fn editor_click_links_opens_safe_urls_rejects_unsafe_and_keeps_wikilinks() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let path = PagePath::new("Click Links.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path,
            Some("Click Links".into()),
            Some("Visit [site](https://example.com) and [[Welcome]]".into()),
        );
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Click Links.md" && !doc.dirty && !doc.save_in_flight
        })
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let block_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let block_key = EditorDoc::block_key(&block_id);

    assert!(
        click_text_range(&mut rt, &block_key, 6..10),
        "could not click external link text"
    );
    assert_eq!(
        rt.state.last_opened_external_url.as_deref(),
        Some("https://example.com")
    );
    assert!(rt.state.status_notice.is_none());

    // Unsafe schemes never dispatch and leave a subtle status notice.
    rt.update(|app, _tx| {
        app.last_opened_external_url = None;
        app.status_notice = None;
        app.open_editor_link("javascript:alert(1)");
        app.open_editor_link("file:///etc/passwd");
    });
    assert!(rt.state.last_opened_external_url.is_none());
    assert!(rt.state.status_notice.is_some());

    // Clicking a wikilink pill still navigates inside Rain.
    assert!(
        click_text_range(&mut rt, &block_key, 15..22),
        "could not click wikilink pill"
    );
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Welcome.md")
    });
    assert!(rt.state.last_opened_external_url.is_none());
}

#[test]
fn deep_links_open_page_sheet_daily_and_confirm_pair_without_switching_servers() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);

    let page = PagePath::new("Work/My Note.md").unwrap();
    let sheet = rain_core::SpreadsheetPath::new("Household/Q1 Budget.sheet").unwrap();
    rt.state
        .rt
        .block_on(client.create_page(&page, Some("My Note"), Some("body")))
        .unwrap();
    rt.state
        .rt
        .block_on(client.create_spreadsheet(&sheet, Some("Budget")))
        .unwrap();

    // Page deep link navigates to the target Page and leaves the Editor view active.
    let mut ok = false;
    rt.update(|app, tx| {
        ok = app.handle_deep_link("rain://page/Work/My%20Note.md", tx);
    });
    assert!(ok);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Work/My Note.md")
    });
    assert!(rt.state.status_notice.is_none());
    assert!(rt.overflow_warnings().is_empty());

    // Spreadsheet deep link opens the target Spreadsheet (normalizing missing extension).
    let mut ok = false;
    rt.update(|app, tx| {
        ok = app.handle_deep_link("rain://sheet/Household/Q1%20Budget", tx);
    });
    assert!(ok);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Spreadsheet
            && app
                .spreadsheet
                .path
                .as_ref()
                .is_some_and(|p| p.as_str() == "Household/Q1 Budget.sheet")
            && app.spreadsheet.active_sheet_name() == Some("Budget")
    });
    assert!(rt.overflow_warnings().is_empty());

    // Daily deep link opens the dated Daily Note.
    let mut ok = false;
    rt.update(|app, tx| {
        ok = app.handle_deep_link("rain://daily/2027-01-15", tx);
    });
    assert!(ok);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Daily/2027-01-15.md")
    });
    assert!(rt.overflow_warnings().is_empty());

    // Pair deep link opens the Remote tab pre-filled with a confirmation prompt, never claiming
    // the code or switching servers on its own.
    let pair_uri = "rain://pair?url=http://100.64.0.1:7426&code=abc123";
    let server_before = rt.state.connection.server_url.clone();
    let doc_before = rt.state.doc.as_ref().map(|d| d.path.clone());
    let mut ok = false;
    rt.update(|app, tx| {
        ok = app.handle_deep_link(pair_uri, tx);
    });
    assert!(ok);
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.pair_modal_open && app.pair_modal.active_pair.is_some()
    });
    assert!(rt.state.pair_modal.connect_tab);
    assert_eq!(rt.state.pair_modal.remote_uri_input.text, pair_uri);
    assert_eq!(
        rt.state.pair_modal.status_msg.as_deref(),
        Some("Confirm pairing with http://100.64.0.1:7426 before connecting.")
    );
    assert_eq!(rt.state.connection.server_url, server_before);
    assert_eq!(
        rt.state.doc.as_ref().map(|d| d.path.clone()),
        doc_before,
        "pair link must not navigate or switch servers without confirmation"
    );

    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| app.set_theme_preset(preset));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.overflow_warnings().is_empty(),
            "overflows in pair confirmation modal ({preset:?}): {:?}",
            rt.overflow_warnings()
        );
        assert!(
            rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
            "traffic-light overlaps in pair confirmation modal ({preset:?})"
        );
    }
    rt.update(|app, _tx| {
        app.close_overlays();
        app.set_theme_preset(ThemePreset::Atelier);
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn deep_links_reject_invalid_and_traversal_urls_without_changing_state() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    rt.update(|app, _tx| app.open_or_create_wikilink("Welcome"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Welcome.md")
    });
    let doc_before = rt.state.doc.as_ref().map(|d| d.path.clone());
    let server_before = rt.state.connection.server_url.clone();
    let mode_before = rt.state.connection.mode;

    for bad in [
        "http://example.com/Welcome.md",
        "file:///etc/passwd",
        "rain://page/../etc/passwd",
        "rain://page/%2e%2e/secret.md",
        "rain://page/.rain/local.token",
        "rain://sheet/../evil.sheet",
        "rain://unknown/foo",
        "rain://pair",
        "rain://pair?url=http://100.64.0.1:7426",
        "",
    ] {
        let mut accepted = true;
        rt.update(|app, tx| {
            accepted = app.handle_deep_link(bad, tx);
        });
        assert!(!accepted, "expected rejection for {bad:?}");
        let notice = rt.state.status_notice.clone().unwrap_or_default();
        assert!(
            notice.starts_with("invalid rain:// link:"),
            "expected invalid-link notice for {bad:?}, got {notice:?}"
        );
        assert_eq!(
            rt.state.doc.as_ref().map(|d| d.path.clone()),
            doc_before,
            "invalid link {bad:?} must leave the current document untouched"
        );
        assert_eq!(rt.state.connection.server_url, server_before);
        assert_eq!(rt.state.connection.mode, mode_before);
    }

    // A subsequent valid link still works and clears the stale notice.
    let mut ok = false;
    rt.update(|app, tx| {
        ok = app.handle_deep_link("rain://page/Inbox", tx);
    });
    assert!(ok);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Inbox.md")
    });
    assert!(rt.state.status_notice.is_none());
}

#[test]
fn code_block_language_picker_copy_and_highlighting() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    let path = PagePath::new("Code.md").unwrap();
    rt.update(move |app, _tx| {
        app.create_page(
            path,
            Some("Code".into()),
            Some("```\nlet x = 42; // note\n```\n".into()),
        );
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Code.md" && !doc.save_in_flight)
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Code.md" && !doc.dirty && !doc.save_in_flight)
    });

    let block_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Code { .. }))
                .map(|b| b.id.clone())
        })
        .expect("code block");
    let raw = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
        .map(|b| b.edit.text.clone())
        .unwrap();
    assert_eq!(raw, "let x = 42; // note");
    assert!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .find(|b| b.id == block_id)
            .unwrap()
            .edit
            .marks()
            .is_empty()
    );

    // Open the language picker from the code block header.
    rt.click(&format!("code-lang-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .code_lang_picker
            .as_ref()
            .is_some_and(|picker| picker.block_id == block_id)
    );
    assert!(rt.find(&format!("code-lang-input-{block_id}")).is_some());
    assert!(rt.find("code-lang-opt-rust").is_some());

    // Picking Rust updates the fence on disk and applies syntax marks.
    rt.click("code-lang-opt-rust");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.code_lang_picker.is_none());
    let saved_id = block_id.clone();
    pump_until(&mut rt, move |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                b.id == saved_id
                    && matches!(&b.kind, EditorBlockKind::Code { language: Some(lang) } if lang == "rust")
            }) && !doc.dirty
                && !doc.save_in_flight
        })
    });
    let disk = fs::read_to_string(tmp.path().join("Code.md")).unwrap();
    assert!(
        disk.contains("```rust\n"),
        "expected rust fence on disk: {disk}"
    );
    assert!(!disk.contains("```plain"));
    let block = rt
        .state
        .doc
        .as_ref()
        .unwrap()
        .blocks
        .iter()
        .find(|b| b.id == block_id)
        .unwrap();
    assert_eq!(block.edit.text, raw);
    assert!(
        block
            .edit
            .marks()
            .iter()
            .any(|m| matches!(m.mark, rune::Mark::Color(_)))
    );
    assert!(
        block
            .edit
            .marks()
            .iter()
            .any(|m| m.mark == rune::Mark::Italic)
    );

    // Copy button copies the raw code body (without fences) and shows Copied.
    rt.click(&format!("code-copy-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .copied_code_block
            .as_ref()
            .is_some_and(|(id, _)| id == &block_id)
    );
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Copied")),
        "expected Copied feedback on code block button"
    );
    pump_until(&mut rt, |_app| {
        clipboard.text().as_deref().map(String::as_str) == Some(raw.as_str())
    });

    // Typing a custom language and pressing Enter applies it and closes the picker.
    rt.click(&format!("code-lang-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    for ch in "python".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.code_lang_picker.is_none());
    let python_id = block_id.clone();
    pump_until(&mut rt, move |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                b.id == python_id
                    && matches!(&b.kind, EditorBlockKind::Code { language: Some(lang) } if lang == "python")
            }) && !doc.dirty
                && !doc.save_in_flight
        })
    });
    let disk = fs::read_to_string(tmp.path().join("Code.md")).unwrap();
    assert!(
        disk.contains("```python\n"),
        "expected python fence on disk: {disk}"
    );

    // Cmd+Z undoes the language change back to rust.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    let undo_id = block_id.clone();
    pump_until(&mut rt, move |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                b.id == undo_id
                    && matches!(&b.kind, EditorBlockKind::Code { language: Some(lang) } if lang == "rust")
            }) && !doc.dirty
                && !doc.save_in_flight
        })
    });
    let disk = fs::read_to_string(tmp.path().join("Code.md")).unwrap();
    assert!(
        disk.contains("```rust\n"),
        "undo should restore rust fence: {disk}"
    );

    // Zero overflows with the code block and picker across all 4 presets in light and dark.
    rt.click(&format!("code-lang-btn-{block_id}"));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.code_lang_picker.is_some());
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            let expected_keyword = CodeSyntaxPalette::for_dark(mode == ThemeMode::Dark).keyword;
            let highlighted = rt
                .state
                .doc
                .as_ref()
                .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
                .is_some_and(|block| {
                    block
                        .edit
                        .marks()
                        .iter()
                        .any(|m| m.mark == rune::Mark::Color(expected_keyword.to_owned()))
                });
            assert!(
                highlighted,
                "syntax colours not synced for ({preset:?}, {mode:?})"
            );
            assert!(
                rt.overflow_warnings().is_empty(),
                "code block overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }
}

#[test]
fn editor_frontmatter_free_page_saves_without_synthesizing_frontmatter() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let path = PagePath::new("External.md").unwrap();
    rt.state
        .rt
        .block_on(client.update_page_markdown(&path, "# External\n\nOriginal paragraph.\n", None))
        .unwrap();

    rt.update(|app, _tx| app.open_page("External.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "External.md" && !doc.save_in_flight && !doc.dirty
        })
    });
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert!(doc.frontmatter.is_empty());
        assert!(!doc.properties.expanded);
        assert!(doc.properties.editors.is_empty());
    }
    assert!(rt.find("editor-properties-toggle").is_some());
    assert!(rt.find("editor-properties-panel").is_none());

    // Editing a body paragraph must not synthesize a YAML frontmatter block.
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().unwrap();
        let block = doc
            .blocks
            .iter_mut()
            .find(|b| {
                matches!(b.kind, EditorBlockKind::Paragraph) && b.edit.text.contains("Original")
            })
            .expect("paragraph block");
        block.edit.replace_text("Edited paragraph.");
        doc.mark_dirty();
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("External.md")).unwrap();
    assert!(
        !disk.starts_with("---"),
        "frontmatter-free file grew a frontmatter header: {disk:?}"
    );
    assert!(!disk.contains("---\n"), "{disk:?}");
    assert!(disk.contains("Edited paragraph."), "{disk:?}");
    let (fm, _) = parse_frontmatter(&disk);
    assert!(fm.is_empty(), "unexpected frontmatter: {fm:?}");
    assert!(rt.overflow_warnings().is_empty());
}

#[test]
fn editor_properties_inspector_adds_edits_removes_undoes_and_preserves_yaml_comments() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let path = PagePath::new("Project.md").unwrap();
    let original = "---\n# keep me\ntitle: Project\ntags:\n  - work\n  - rain\nauthor: Sam\nreviewed: no\n---\n\n# Project\n\nBody.\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&path, original, None))
        .unwrap();

    rt.update(|app, _tx| app.open_page("Project.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Project.md" && !doc.save_in_flight && !doc.dirty
        })
    });
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert!(!doc.properties.expanded);
        assert_eq!(
            doc.frontmatter.extra.get("author").map(String::as_str),
            Some("Sam")
        );
        assert_eq!(
            doc.frontmatter.extra.get("reviewed").map(String::as_str),
            Some("no")
        );
        assert!(
            doc.frontmatter
                .source
                .as_deref()
                .is_some_and(|source| source.contains("# keep me"))
        );
    }
    assert!(rt.find("editor-properties-toggle").is_some());
    assert!(rt.find("editor-properties-panel").is_none());

    rt.click("editor-properties-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.doc.as_ref().unwrap().properties.expanded);
    assert!(rt.find("editor-properties-panel").is_some());
    assert!(rt.find("prop-val-author").is_some());
    assert!(rt.find("prop-del-reviewed").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "properties panel overflows: {:?}",
        rt.overflow_warnings()
    );

    // Expanded panel must render cleanly across all theme presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
                app.sidebar_open = true;
                app.backlinks_open = false;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "properties panel overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Edit an existing property inline; Cmd+Z / Cmd+Shift+Z undo and redo it cleanly.
    fill_input(&mut rt, "prop-val-author", "Alex");
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    assert_eq!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .frontmatter
            .extra
            .get("author")
            .map(String::as_str),
        Some("Alex")
    );
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(
            doc.frontmatter.extra.get("author").map(String::as_str),
            Some("Sam"),
            "Cmd+Z should restore the original property value"
        );
        assert_eq!(
            doc.properties
                .editors
                .get("author")
                .map(|editor| editor.text.as_str()),
            Some("Sam"),
            "the property editor should resync after undo"
        );
    }
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    assert_eq!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .frontmatter
            .extra
            .get("author")
            .map(String::as_str),
        Some("Alex"),
        "Cmd+Shift+Z should redo the property edit"
    );

    // Add a custom property through the inline form.
    rt.click("prop-add-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.doc.as_ref().unwrap().properties.adding);
    assert!(rt.find("prop-new-key").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "add-property form overflows: {:?}",
        rt.overflow_warnings()
    );
    fill_input(&mut rt, "prop-new-key", "status");
    fill_input(&mut rt, "prop-new-val", "active");
    rt.click("prop-new-submit");
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert!(!doc.properties.adding);
        assert_eq!(
            doc.frontmatter.extra.get("status").map(String::as_str),
            Some("active")
        );
    }
    assert!(rt.find("prop-val-status").is_some());

    // Remove an existing property.
    rt.click("prop-del-reviewed");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .doc
            .as_ref()
            .unwrap()
            .frontmatter
            .extra
            .contains_key("reviewed")
    );

    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(disk.contains("# keep me"), "YAML comment lost:\n{disk}");
    assert!(
        !disk.contains("reviewed"),
        "removed property stayed:\n{disk}"
    );
    let (fm, _) = parse_frontmatter(&disk);
    assert_eq!(fm.title.as_deref(), Some("Project"));
    assert_eq!(fm.extra.get("author").map(String::as_str), Some("Alex"));
    assert_eq!(fm.extra.get("status").map(String::as_str), Some("active"));
    assert!(!fm.extra.contains_key("reviewed"));
    assert_eq!(
        fm.extra.get("tags").map(String::as_str),
        Some("\n  - work\n  - rain")
    );
    assert!(
        fm.source
            .as_deref()
            .is_some_and(|source| source.contains("# keep me")),
        "comment not preserved in source: {fm:?}"
    );

    // Reload from the server and round-trip another body edit; comments and properties survive.
    rt.update(|app, _tx| app.open_page("Project.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Project.md" && !doc.save_in_flight && !doc.dirty
        })
    });
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(
            doc.frontmatter.extra.get("author").map(String::as_str),
            Some("Alex")
        );
        assert_eq!(
            doc.frontmatter.extra.get("status").map(String::as_str),
            Some("active")
        );
        assert!(!doc.frontmatter.extra.contains_key("reviewed"));
        assert!(
            doc.frontmatter
                .source
                .as_deref()
                .is_some_and(|source| source.contains("# keep me"))
        );
    }
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().unwrap();
        let block = doc
            .blocks
            .iter_mut()
            .find(|b| matches!(b.kind, EditorBlockKind::Paragraph) && b.edit.text == "Body.")
            .expect("body paragraph");
        block.edit.replace_text("Body edited.");
        doc.mark_dirty();
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(disk.contains("# keep me"), "{disk}");
    let (fm, _) = parse_frontmatter(&disk);
    assert_eq!(fm.extra.get("author").map(String::as_str), Some("Alex"));
    assert_eq!(fm.extra.get("status").map(String::as_str), Some("active"));
    assert_eq!(
        fm.extra.get("tags").map(String::as_str),
        Some("\n  - work\n  - rain")
    );
    assert!(rt.overflow_warnings().is_empty());
}

#[test]
fn views_create_table_inline_edit_board_move_themes_and_open() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);

    let alpha = PagePath::new("Alpha.md").unwrap();
    let beta = PagePath::new("Beta.md").unwrap();
    let alpha_md = "---
# keep comment
title: Alpha
status: active
---

# Alpha

Alpha body verbatim.
";
    let beta_md = "---
title: Beta
status: done
---

# Beta

Beta body.
";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&alpha, alpha_md, None))
        .unwrap();
    rt.state
        .rt
        .block_on(client.update_page_markdown(&beta, beta_md, None))
        .unwrap();

    // Cmd+Shift+V opens the Database Views workspace.
    send_cmd(&mut rt, 'v', true);
    pump_until(&mut rt, |app| app.active_view == ActiveView::Views);
    pump_until(&mut rt, |app| {
        !app.views.loading
            && app.views.rows.iter().any(|row| row.path == alpha)
            && app.views.rows.iter().any(|row| row.path == beta)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("views-topbar").is_some());
    assert!(rt.find("views-tab-all").is_some());
    assert!(rt.find("views-new-btn").is_some());
    assert!(rt.find("views-layout-table").is_some());
    assert!(rt.find("views-layout-board").is_some());
    assert!(rt.find("views-filter-bar").is_some());
    assert!(rt.find("views-table").is_some());
    assert!(rt.find("views-sort-title").is_some());
    assert!(rt.find("views-sort-tags").is_some());
    assert!(rt.find("sidebar-nav-views").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "views default overflows: {:?}",
        rt.overflow_warnings()
    );

    // Create and save a named view through the inline form.
    rt.click("views-new-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("views-create-form").is_some());
    assert!(rt.find("views-create-name").is_some());
    rt.update(|app, _tx| {
        app.views.name_input.replace_text("Projects");
        app.views.folder_input.replace_text("");
        app.views.tag_input.replace_text("");
        app.views.columns_input.replace_text("status, priority");
        app.views.group_by_input.replace_text("status");
    });
    rt.click("views-create-submit");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.views.active_view_id.as_deref() == Some("projects")
            && app.views.saved_views.iter().any(|view| {
                view.id == "projects"
                    && view.name == "Projects"
                    && view.columns == vec!["status", "priority"]
                    && view.group_by == "status"
            })
            && !app.views.loading
    });
    pump_until(&mut rt, |app| {
        app.views
            .saved_views
            .iter()
            .any(|view| view.name == "Projects")
            && tmp.path().join(".rain/views.json").is_file()
    });
    let persisted = fs::read_to_string(tmp.path().join(".rain/views.json")).unwrap();
    assert!(persisted.contains("Projects"), "{persisted}");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("views-tab-projects").is_some());
    assert!(rt.find("views-delete-btn").is_some());
    assert!(rt.find("views-sort-status").is_some());
    assert!(rt.find("views-sort-priority").is_some());
    assert!(rt.find("views-sort-tags").is_some());
    assert_eq!(rt.state.views.active_spec.layout, SavedViewLayout::Table);

    // Inline Table cell edit updates the file while preserving YAML comment and body.
    let alpha_idx = rt
        .state
        .views
        .rows
        .iter()
        .position(|row| row.path == alpha)
        .expect("alpha row");
    rt.click(&format!("views-cell-{alpha_idx}-priority"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("views-cell-input").is_some());
    assert!(rt.find("views-cell-save").is_some());
    fill_input(&mut rt, "views-cell-input", "high");
    rt.click("views-cell-save");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.views
            .rows
            .iter()
            .find(|row| row.path == alpha)
            .and_then(|row| row.properties.get("priority"))
            .map(String::as_str)
            == Some("high")
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let disk = fs::read_to_string(tmp.path().join("Alpha.md")).unwrap();
        if disk.contains("priority: high") {
            assert!(disk.contains("# keep comment"), "{disk}");
            let (fm, body) = parse_frontmatter(&disk);
            assert_eq!(fm.extra.get("priority").map(String::as_str), Some("high"));
            assert_eq!(
                body,
                "
# Alpha

Alpha body verbatim.
"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "property update did not save:\n{disk}"
        );
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(15));
    }

    // Switching to Board groups cards by status and moving a card updates frontmatter.
    rt.click("views-layout-board");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.active_spec.layout, SavedViewLayout::Board);
    assert!(rt.find("views-board").is_some());
    assert!(rt.find("views-board-col-active").is_some());
    assert!(rt.find("views-board-col-done").is_some());
    assert!(rt.find("views-board-col-no-status").is_some());
    assert!(rt.find(&format!("views-card-{alpha_idx}")).is_some());
    assert!(
        rt.find(&format!("views-card-move-{alpha_idx}-done"))
            .is_some()
    );
    rt.click(&format!("views-card-move-{alpha_idx}-done"));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.views
            .rows
            .iter()
            .find(|row| row.path == alpha)
            .and_then(|row| row.properties.get("status"))
            .map(String::as_str)
            == Some("done")
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let disk = fs::read_to_string(tmp.path().join("Alpha.md")).unwrap();
        if disk.contains("status: done") {
            assert!(disk.contains("# keep comment"), "{disk}");
            assert!(disk.contains("priority: high"), "{disk}");
            assert!(
                disk.ends_with(
                    "
# Alpha

Alpha body verbatim.
"
                ),
                "{disk}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "status move did not save:\n{disk}"
        );
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(15));
    }

    // Zero overflow warnings across all theme presets in both Table and Board layouts.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            for layout in [SavedViewLayout::Table, SavedViewLayout::Board] {
                rt.update(move |app, _tx| {
                    app.set_theme_preset(preset);
                    app.settings.theme = mode;
                    app.sidebar_open = true;
                    app.backlinks_open = false;
                    app.views.active_spec.layout = layout;
                });
                rt.frame(1.0 / 60.0);
                rt.frame(1.0 / 60.0);
                assert!(
                    rt.overflow_warnings().is_empty(),
                    "overflows in Views ({layout:?}, {preset:?}, {mode:?}): {:?}",
                    rt.overflow_warnings()
                );
                assert!(
                    rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                    "traffic overlaps in Views ({layout:?}, {preset:?}, {mode:?})"
                );
            }
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
        app.views.active_spec.layout = SavedViewLayout::Board;
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Clicking a Board card opens the Page in the Editor.
    rt.click(&format!("views-card-open-{alpha_idx}"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path == alpha && !doc.save_in_flight)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("editor-view").is_some() || rt.state.doc.is_some());
}

#[test]
fn editor_outline_tabs_callout_cards_round_trip_and_theme_matrix() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let page = PagePath::new("Editor Polish.md").unwrap();
    let markdown = "---\ntitle: Editor Polish\n---\n\n# Chapter One\n\nIntro paragraph.\n\n## Section **Two**\n\n> [!tip] Fast workflow\n\n> [!warning] Watch out\n\n### Deep Dive\n\n> Ordinary quote\n\n## Section Three\n\nEnd.\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&page, markdown, None))
        .unwrap();

    rt.update(|app, _tx| app.open_page("Editor Polish.md"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path == page && !doc.save_in_flight)
    });
    rt.frame(1.0 / 60.0);
    rt.enable_key_warnings();

    let outline = extract_page_outline(rt.state.doc.as_ref().unwrap());
    assert_eq!(outline.len(), 4);
    assert_eq!(
        outline.iter().map(|item| item.level).collect::<Vec<_>>(),
        vec![1, 2, 3, 2]
    );
    assert_eq!(
        outline
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Chapter One", "Section Two", "Deep Dive", "Section Three"]
    );
    let h2 = outline[1].clone();
    let h3 = outline[2].clone();

    // Opening the inspector lands on Backlinks with both tabs visible.
    rt.click("editor-backlinks-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.backlinks_open);
    assert_eq!(rt.state.right_panel_tab, RightPanelTab::Backlinks);
    assert!(rt.find("inspector-tab-backlinks").is_some());
    assert!(rt.find("inspector-tab-outline").is_some());

    // Switching to Outline lists every heading in order and clicking H2 focuses it.
    rt.click("inspector-tab-outline");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.right_panel_tab, RightPanelTab::Outline);
    assert!(rt.find("inspector-outline-content").is_some());
    for item in &outline {
        assert!(
            rt.find(&format!("outline-item-{}", item.block_id))
                .is_some(),
            "missing outline item {}",
            item.title
        );
    }
    rt.click(&format!("outline-item-{}", h2.block_id));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.doc.as_ref().unwrap().focused_block, h2.block_index);
    assert_ne!(h2.block_index, h3.block_index);

    // Callout quote blocks render as semantic callout cards while staying editable GFM quotes.
    let doc = rt.state.doc.as_ref().unwrap();
    let tip_id = doc
        .blocks
        .iter()
        .find(|block| block.edit.text.starts_with("[!tip]"))
        .expect("tip callout block")
        .id
        .clone();
    let warning_id = doc
        .blocks
        .iter()
        .find(|block| block.edit.text.starts_with("[!warning]"))
        .expect("warning callout block")
        .id
        .clone();
    let ordinary_quote = doc
        .blocks
        .iter()
        .find(|block| block.edit.text == "Ordinary quote")
        .expect("ordinary quote block");
    assert!(
        !rt.find(&format!("editor-callout-{}", ordinary_quote.id))
            .is_some()
    );
    assert!(rt.find(&format!("editor-callout-{tip_id}")).is_some());
    assert!(rt.find(&format!("editor-callout-{warning_id}")).is_some());
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    for expected in ["TIP", "Fast workflow", "WARNING", "Watch out"] {
        assert!(
            texts.iter().any(|text| text == expected),
            "missing callout text {expected}: {texts:?}"
        );
    }

    // Editing a callout saves back as plain GFM blockquote Markdown on disk.
    rt.update(|app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            if let Some(block) = doc
                .blocks
                .iter_mut()
                .find(|block| block.edit.text.starts_with("[!tip]"))
            {
                block.edit.replace_text("[!tip] Fast workflow saved");
            }
            doc.mark_dirty();
            app.flush_save(false);
        }
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let disk = fs::read_to_string(tmp.path().join("Editor Polish.md")).unwrap_or_default();
        if disk.contains("> [!tip] Fast workflow saved") {
            assert!(disk.contains("> [!warning] Watch out"), "{disk}");
            assert!(disk.contains("> Ordinary quote"), "{disk}");
            assert!(disk.contains("# Chapter One"), "{disk}");
            assert!(disk.contains("## Section **Two**"), "{disk}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "callout edit did not save:\n{disk}"
        );
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(15));
    }

    // Zero overflow, key, and a11y issues for the inspector callouts across all themes.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Editor Outline ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in Editor Outline ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic overlaps in Editor Outline ({preset:?}, {mode:?})"
            );
            let a11y_issues: Vec<_> = rt
                .a11y_audit()
                .into_iter()
                .filter(|issue| {
                    issue.key.as_deref().is_some_and(|key| {
                        key.starts_with("inspector-")
                            || key.starts_with("outline-item-")
                            || key.starts_with("editor-callout-")
                    })
                })
                .collect();
            assert!(
                a11y_issues.is_empty(),
                "a11y issues in Editor Outline ({preset:?}, {mode:?}): {a11y_issues:?}"
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn views_board_drag_drop_updates_frontmatter_and_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let alpha = PagePath::new("Drag Alpha.md").unwrap();
    let beta = PagePath::new("Drag Beta.md").unwrap();
    let alpha_md = "---\n# keep comment\ntitle: Drag Alpha\nstatus: active\n---\n\n# Drag Alpha\n\nAlpha body verbatim.\n";
    let beta_md = "---\ntitle: Drag Beta\nstatus: done\n---\n\n# Drag Beta\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&alpha, alpha_md, None))
        .unwrap();
    rt.state
        .rt
        .block_on(client.update_page_markdown(&beta, beta_md, None))
        .unwrap();

    send_cmd(&mut rt, 'v', true);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Views
            && !app.views.loading
            && app.views.rows.iter().any(|row| row.path == alpha)
            && app.views.rows.iter().any(|row| row.path == beta)
    });
    rt.enable_key_warnings();
    rt.click("views-layout-board");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("views-board-col-active").is_some());
    assert!(rt.find("views-board-col-done").is_some());
    let alpha_idx = rt
        .state
        .views
        .rows
        .iter()
        .position(|row| row.path == alpha)
        .expect("alpha row");
    let card_key = format!("views-card-{alpha_idx}");
    let card_rect = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(card_key.as_str()))
        .expect("card rect")
        .rect;
    let (sx, sy) = (card_rect[0] + 5.0, card_rect[1] + card_rect[3] * 0.5);
    let (tx, ty) = rt.find("views-board-col-done").expect("done column");

    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx + 12.0, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.dragging_card.as_ref(), Some(&alpha));
    rt.pointer_move(tx, ty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.drag_over_column.as_deref(), Some("done"));
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows while dragging card: {:?}",
        rt.overflow_warnings()
    );
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.views.dragging_card.is_none());
    assert!(rt.state.views.drag_over_column.is_none());

    pump_until(&mut rt, |app| {
        app.views
            .rows
            .iter()
            .find(|row| row.path == alpha)
            .and_then(|row| row.properties.get("status"))
            .map(String::as_str)
            == Some("done")
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let disk = fs::read_to_string(tmp.path().join("Drag Alpha.md")).unwrap_or_default();
        if disk.contains("status: done") {
            assert!(disk.contains("# keep comment"), "{disk}");
            assert!(disk.contains("title: Drag Alpha"), "{disk}");
            assert!(disk.ends_with("Alpha body verbatim.\n"), "{disk}");
            let (fm, body) = parse_frontmatter(&disk);
            assert_eq!(fm.extra.get("status").map(String::as_str), Some("done"));
            assert_eq!(body, "\n# Drag Alpha\n\nAlpha body verbatim.\n");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "drag-drop status update did not save:\n{disk}"
        );
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(15));
    }

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Board drag ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in Board drag ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
}

fn type_text(rt: &mut Runtime<RainApp>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
}

fn fill_input(rt: &mut Runtime<RainApp>, key: &str, text: &str) {
    rt.update(|_app, tx| {
        tx.focus(key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    type_text(rt, text);
}

#[test]
fn editor_table_insert_edit_save_reopen_and_undo() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let path = PagePath::new("Tables.md").unwrap();
    rt.update(move |app, _tx| {
        app.create_page(path, Some("Tables".into()), Some("".into()));
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Tables.md" && !doc.save_in_flight)
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Tables.md" && !doc.dirty && !doc.save_in_flight
        })
    });
    rt.frame(1.0 / 60.0);

    // Type /table and accept the slash command to insert an editable table.
    let para_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let para_key = EditorDoc::block_key(&para_id);
    rt.update(move |_app, tx| {
        tx.focus(para_key, false);
    });
    rt.frame(1.0 / 60.0);
    type_text(&mut rt, "/table");
    assert!(rt.state.doc.as_ref().unwrap().slash_menu.is_some());
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let table_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                .map(|b| b.id.clone())
        })
        .expect("table inserted via /table");
    assert!(rt.find(&format!("editor-table-{table_id}")).is_some());
    assert!(rt.find(&format!("table-add-row-{table_id}")).is_some());
    assert!(rt.find(&format!("table-add-col-{table_id}")).is_some());
    assert!(rt.find(&format!("table-hdr-{table_id}-0")).is_some());
    assert!(rt.find(&format!("table-cell-{table_id}-0-0")).is_some());

    // Edit header and body cells through the cell text inputs.
    fill_input(&mut rt, &format!("table-hdr-{table_id}-0"), "Name");
    fill_input(&mut rt, &format!("table-hdr-{table_id}-1"), "Count");
    fill_input(&mut rt, &format!("table-cell-{table_id}-0-0"), "Apples");
    fill_input(&mut rt, &format!("table-cell-{table_id}-0-1"), "3");

    // Add a row and a column from the toolbar, then edit the new cells.
    rt.click(&format!("table-add-row-{table_id}"));
    rt.frame(1.0 / 60.0);
    rt.click(&format!("table-add-col-{table_id}"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("table-cell-{table_id}-1-0")).is_some());
    fill_input(&mut rt, &format!("table-hdr-{table_id}-2"), "Note");
    fill_input(&mut rt, &format!("table-cell-{table_id}-0-2"), "fresh");
    fill_input(&mut rt, &format!("table-cell-{table_id}-1-0"), "Pears");
    fill_input(&mut rt, &format!("table-cell-{table_id}-1-1"), "5");

    // Cycle alignments: col 0 None -> Left, col 1 None -> Left -> Center.
    rt.click(&format!("table-align-{table_id}-0"));
    rt.frame(1.0 / 60.0);
    rt.click(&format!("table-align-{table_id}-1"));
    rt.frame(1.0 / 60.0);
    rt.click(&format!("table-align-{table_id}-1"));
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
            panic!("expected table block");
        };
        assert_eq!(table.alignments[0], TableAlign::Left);
        assert_eq!(table.alignments[1], TableAlign::Center);
    }

    // Wait for the debounced save, then confirm GFM round-trip on disk.
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Tables.md")).unwrap();
    let expected =
        "| Name | Count | Note |\n| :--- | :---: | --- |\n| Apples | 3 | fresh |\n| Pears | 5 |  |";
    assert!(disk.contains(expected), "disk markdown:\n{disk}");
    assert!(!disk.contains("<!--"));

    // Reload the page from the server and verify the table round-trips.
    let reopened = PagePath::new("Tables.md").unwrap();
    rt.update(move |app, _tx| {
        app.doc = None;
        app.open_page(reopened.as_str());
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Tables.md"
                && !doc.save_in_flight
                && doc.blocks.iter().any(|b| {
                    matches!(&b.kind, EditorBlockKind::Table(t) if t.headers[0].text == "Name" && t.rows.len() == 2)
                })
        })
    });

    let reopened_table_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                .map(|b| b.id.clone())
        })
        .expect("table after reopen");
    assert!(
        rt.find(&format!("editor-table-{reopened_table_id}"))
            .is_some()
    );

    // Tab moves focus across table cells in order and Shift+Tab moves back.
    rt.update(|_app, tx| {
        tx.focus(format!("table-hdr-{reopened_table_id}-0"), false);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let next_cell_key = format!("table-hdr-{reopened_table_id}-1");
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(next_cell_key.as_str()) && e.focused),
        "Tab should focus the next table cell"
    );
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    let prev_cell_key = format!("table-hdr-{reopened_table_id}-0");
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(prev_cell_key.as_str()) && e.focused),
        "Shift+Tab should focus the previous table cell"
    );

    // A final alignment toggle saves and Cmd+Z undoes it back to plain alignment.
    rt.click(&format!("table-align-{reopened_table_id}-2"));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Tables.md")).unwrap();
    assert!(
        disk.contains("| :--- | :---: | :--- |"),
        "expected col 2 left alignment: {disk}"
    );
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Tables.md")).unwrap();
    assert!(
        disk.contains("| :--- | :---: | --- |"),
        "Cmd+Z should restore col 2 alignment: {disk}"
    );
    assert!(disk.contains("| Apples | 3 | fresh |"), "{disk}");

    // Editing a table cell saves, and Cmd+Z / Cmd+Shift+Z undo and redo that edit.
    fill_input(
        &mut rt,
        &format!("table-cell-{reopened_table_id}-0-0"),
        "Cherries",
    );
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Tables.md")).unwrap();
    assert!(disk.contains("| Cherries | 3 | fresh |"), "{disk}");
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Tables.md")).unwrap();
    assert!(
        disk.contains("| Apples | 3 | fresh |"),
        "Cmd+Z should undo the cell edit: {disk}"
    );
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Tables.md")).unwrap();
    assert!(
        disk.contains("| Cherries | 3 | fresh |"),
        "Cmd+Shift+Z should redo the cell edit: {disk}"
    );

    // Zero overflows across all presets in light and dark.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "table overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }
}

#[test]
fn editor_raw_extension_edit_saves_and_preserves_surrounding_blocks() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let source = "Intro paragraph\n\n[^1]: Original note\n\n<div>\nraw html\n</div>\n\n```rain-habit\n- name: stretch\n  cadence: daily\n```\n\nOutro paragraph\n";
    let path = PagePath::new("Raw Blocks.md").unwrap();
    rt.update(move |app, _tx| {
        app.create_page(path, Some("Raw Blocks".into()), Some(source.into()));
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Raw Blocks.md" && !doc.save_in_flight)
    });
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Raw Blocks.md" && !doc.dirty && !doc.save_in_flight
        })
    });
    rt.frame(1.0 / 60.0);

    let footnote_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| {
                    matches!(
                        &b.kind,
                        EditorBlockKind::RawExtension { kind, .. } if kind == "footnote"
                    )
                })
                .map(|b| b.id.clone())
        })
        .expect("footnote raw extension");
    let html_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| {
                    matches!(
                        &b.kind,
                        EditorBlockKind::RawExtension { kind, .. } if kind == "html"
                    )
                })
                .map(|b| b.id.clone())
        })
        .expect("html raw extension");
    let habit_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| {
                    matches!(
                        &b.kind,
                        EditorBlockKind::RawExtension { kind, .. } if kind == "rain-habit"
                    )
                })
                .map(|b| b.id.clone())
        })
        .expect("rain-habit raw extension");

    // Collapsed by default: body text shown, no text input yet.
    assert!(rt.find(&format!("raw-ext-toggle-{footnote_id}")).is_some());
    assert!(rt.find(&format!("raw-ext-input-{footnote_id}")).is_none());
    assert!(
        rt.overflow_warnings().is_empty(),
        "raw extension collapsed overflow: {:?}",
        rt.overflow_warnings()
    );

    // Toggle Edit and replace the footnote body.
    rt.click(&format!("raw-ext-toggle-{footnote_id}"));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("raw-ext-input-{footnote_id}")).is_some());
    fill_input(
        &mut rt,
        &format!("raw-ext-input-{footnote_id}"),
        "[^1]: Updated note",
    );
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Raw Blocks.md")).unwrap();
    assert!(disk.contains("[^1]: Updated note"), "{disk}");
    assert!(!disk.contains("Original note"), "{disk}");
    assert!(disk.contains("<div>\nraw html\n</div>"), "{disk}");
    assert!(
        disk.contains("```rain-habit\n- name: stretch\n  cadence: daily\n```"),
        "{disk}"
    );
    assert!(disk.contains("Intro paragraph"), "{disk}");
    assert!(disk.contains("Outro paragraph"), "{disk}");

    // Toggle Done collapses the editor back to formatted text.
    rt.click(&format!("raw-ext-toggle-{footnote_id}"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("raw-ext-input-{footnote_id}")).is_none());

    // The untouched html and rain-habit raw blocks expose Edit buttons too.
    assert!(rt.find(&format!("raw-ext-toggle-{html_id}")).is_some());
    assert!(rt.find(&format!("raw-ext-toggle-{habit_id}")).is_some());
    rt.click(&format!("raw-ext-toggle-{habit_id}"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("raw-ext-input-{habit_id}")).is_some());
    // Opening raw edit does not change the saved markdown.
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Raw Blocks.md")).unwrap();
    assert!(
        disk.contains("```rain-habit\n- name: stretch\n  cadence: daily\n```"),
        "{disk}"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "raw extension overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
}

#[test]
fn editor_multiblock_paste_and_cross_block_edit_shortcuts() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    let path = PagePath::new("Multi Block.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(create_path, Some("Multi Block".into()), Some(String::new()));
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Multi Block.md" && !doc.dirty && !doc.save_in_flight
            })
    });

    // Paste a multi-block Markdown document into the empty first paragraph.
    let block_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let block_key = EditorDoc::block_key(&block_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_caret(0);
        }
        tx.focus(block_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let markdown = "# Plan\n\nHello **bold** [[Inbox]]\n\n- [ ] Ship\n- Bullet\n\n```rust\nfn main() {}\n```\n";
    clipboard.set_content(ClipboardContent::new(markdown));
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.blocks.len() == 5 && !doc.dirty && !doc.save_in_flight)
    });

    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(doc.blocks[0].kind, EditorBlockKind::Heading { level: 1 });
        assert_eq!(doc.blocks[1].kind, EditorBlockKind::Paragraph);
        assert_eq!(doc.blocks[1].edit.text, "Hello bold Inbox");
        assert!(
            doc.blocks[1]
                .edit
                .marks()
                .iter()
                .any(|m| m.mark == rune::Mark::Bold)
        );
        assert!(
            doc.blocks[1]
                .edit
                .marks()
                .iter()
                .any(|m| { matches!(&m.mark, rune::Mark::Pill(id) if id == "wikilink:Inbox") })
        );
        assert_eq!(doc.blocks[2].kind, EditorBlockKind::Todo { checked: false });
        assert_eq!(doc.blocks[3].kind, EditorBlockKind::Bullet);
        assert_eq!(
            doc.blocks[4].kind,
            EditorBlockKind::Code {
                language: Some("rust".into())
            }
        );
    }
    let disk = fs::read_to_string(tmp.path().join("Multi Block.md")).unwrap();
    assert!(disk.contains("# Plan"), "{disk}");
    assert!(disk.contains("**bold**"), "{disk}");
    assert!(disk.contains("[[Inbox]]"), "{disk}");
    assert!(disk.contains("- [ ] Ship"), "{disk}");
    assert!(disk.contains("```rust"), "{disk}");
    assert!(!disk.contains("<!--"), "{disk}");

    // One Cmd+Z undoes the entire multi-block paste.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].edit.text, "");
    }

    // Build a three-paragraph page for cross-block selection, copy, indent, delete, and undo.
    let path2 = PagePath::new("Select Blocks.md").unwrap();
    let create_path2 = path2.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            create_path2,
            Some("Select Blocks".into()),
            Some("One\n\nTwo\n\nThree".into()),
        );
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Select Blocks.md"
                    && doc.blocks.len() == 3
                    && !doc.dirty
                    && !doc.save_in_flight
            })
    });
    let first_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let first_key = EditorDoc::block_key(&first_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            let end = doc.blocks[0].edit.text.len();
            doc.blocks[0].edit.set_caret(end);
        }
        tx.focus(first_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Extend cross-block selection down one block via Cmd+Shift+Down.
    rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.doc.as_ref().unwrap().selected_blocks, Some((0, 1)));
    assert!(rt.state.doc.as_ref().unwrap().is_block_selected(0));
    assert!(rt.state.doc.as_ref().unwrap().is_block_selected(1));
    assert!(!rt.state.doc.as_ref().unwrap().is_block_selected(2));

    // Cmd+C copies the selected blocks as clean canonical GFM.
    clipboard.set_content(ClipboardContent::new(""));
    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |_| {
        clipboard.text().as_deref().map(String::as_str) == Some("One\n\nTwo\n")
    });

    // Tab indents every selected block.
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(doc.blocks[0].indent, 1);
        assert_eq!(doc.blocks[1].indent, 1);
        assert_eq!(doc.blocks[2].indent, 0);
    }
    assert_eq!(rt.state.doc.as_ref().unwrap().selected_blocks, Some((0, 1)));

    // Selection highlight renders without overflow across every preset and color mode.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "selection overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);

    // Backspace deletes the selected blocks and focuses the remaining one.
    rt.key(KeyEvent {
        key: Key::Backspace,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].edit.text, "Three");
        assert!(doc.selected_blocks.is_none());
    }

    // Cmd+Z restores the whole deleted selection in one step.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(doc.blocks[0].edit.text, "One");
        assert_eq!(doc.blocks[1].edit.text, "Two");
        assert_eq!(doc.blocks[2].edit.text, "Three");
        assert_eq!(doc.blocks[0].indent, 1);
        assert_eq!(doc.blocks[1].indent, 1);
    }
}

#[test]
fn navigation_history_back_forward_buttons_rename_and_delete() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let page_a = PagePath::new("Page A.md").unwrap();
    let page_b = PagePath::new("Page B.md").unwrap();
    let page_c = PagePath::new("Page C.md").unwrap();
    for (path, title) in [
        (&page_a, "Page A"),
        (&page_b, "Page B"),
        (&page_c, "Page C"),
    ] {
        rt.state
            .rt
            .block_on(client.create_page(path, Some(title), Some("body")))
            .unwrap();
    }
    rt.update(|app, _tx| app.refresh_pages());
    pump_until(&mut rt, |app| {
        [&page_a, &page_b, &page_c]
            .iter()
            .all(|path| app.pages.iter().any(|p| &p.path == *path))
    });

    let cmd_key = |ch: char| KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    let on_page = |app: &RainApp, path: &PagePath| {
        app.active_view == ActiveView::Editor && app.doc.as_ref().is_some_and(|d| &d.path == path)
    };

    // Home -> Page A -> Wikilink Page B -> Todos.
    rt.update(|app, _tx| app.open_home_view());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav_history.entries, vec![NavLocation::Home]);
    rt.update(|app, _tx| app.open_page("Page A.md"));
    pump_until(&mut rt, |app| on_page(app, &page_a));
    rt.update(|app, _tx| app.open_or_create_wikilink("Page B"));
    pump_until(&mut rt, |app| on_page(app, &page_b));
    rt.update(|app, _tx| app.open_todos_view());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.nav_history.entries,
        vec![
            NavLocation::Home,
            NavLocation::Page(page_a.clone()),
            NavLocation::Page(page_b.clone()),
            NavLocation::Todos,
        ]
    );
    assert_eq!(rt.state.nav_history.cursor, Some(3));

    // Cmd+[ steps back through Todos -> B -> A -> Home.
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_b));
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_a));
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| app.active_view == ActiveView::Home);
    assert_eq!(rt.state.nav_history.cursor, Some(0));

    // Cmd+] steps forward Home -> A -> B -> Todos.
    rt.key(cmd_key(']'));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_a));
    rt.key(cmd_key(']'));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_b));
    rt.key(cmd_key(']'));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| app.active_view == ActiveView::Todos);

    // Going back then opening a new Page truncates forward history.
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_b));
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_a));
    rt.update(|app, _tx| app.open_page("Page C.md"));
    pump_until(&mut rt, |app| on_page(app, &page_c));
    assert_eq!(
        rt.state.nav_history.entries,
        vec![
            NavLocation::Home,
            NavLocation::Page(page_a.clone()),
            NavLocation::Page(page_c.clone()),
        ]
    );
    assert_eq!(rt.state.nav_history.cursor, Some(2));
    assert!(!rt.state.nav_history.can_go_forward());

    // Topbar Back/Forward buttons work and render cleanly across all theme presets.
    assert!(rt.find("topbar-nav-back").is_some());
    assert!(rt.find("topbar-nav-forward").is_some());
    rt.click("topbar-nav-back");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_a));
    assert_eq!(rt.state.nav_history.cursor, Some(1));

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "navigation history overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlap ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);

    rt.click("topbar-nav-forward");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_c));
    assert_eq!(rt.state.nav_history.cursor, Some(2));

    // Renaming a visited Page remaps its history entry and Back follows the new path.
    let renamed_a = PagePath::new("Renamed A.md").unwrap();
    {
        let from = page_a.clone();
        let to = renamed_a.clone();
        rt.update(move |app, _tx| app.rename_page(from, to));
    }
    pump_until(&mut rt, |app| {
        app.pages.iter().any(|p| p.path == renamed_a)
            && !app.pages.iter().any(|p| p.path == page_a)
            && app
                .nav_history
                .entries
                .contains(&NavLocation::Page(renamed_a.clone()))
    });
    assert!(
        !rt.state
            .nav_history
            .entries
            .contains(&NavLocation::Page(page_a.clone()))
    );
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &renamed_a));

    // Deleting a visited Page removes it from history; Back skips it cleanly.
    rt.key(cmd_key(']'));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| on_page(app, &page_c));
    {
        let target = renamed_a.clone();
        rt.update(move |app, _tx| app.delete_page(target));
    }
    pump_until(&mut rt, |app| {
        !app.pages.iter().any(|p| p.path == renamed_a)
            && !app
                .nav_history
                .entries
                .contains(&NavLocation::Page(renamed_a.clone()))
    });
    assert_eq!(
        rt.state.nav_history.entries,
        vec![NavLocation::Home, NavLocation::Page(page_c.clone()),]
    );
    rt.key(cmd_key('['));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| app.active_view == ActiveView::Home);
    assert_eq!(rt.state.nav_history.cursor, Some(0));

    // A stale missing location already in history is skipped while stepping back.
    let ghost = PagePath::new("Ghost.md").unwrap();
    rt.update(move |app, _tx| {
        app.nav_history.entries = vec![
            NavLocation::Home,
            NavLocation::Page(ghost),
            NavLocation::Todos,
        ];
        app.nav_history.cursor = Some(2);
        app.active_view = ActiveView::Todos;
    });
    rt.update(|app, _tx| {
        assert!(app.navigate_back());
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Home);
    assert_eq!(
        rt.state.nav_history.entries,
        vec![NavLocation::Home, NavLocation::Todos]
    );
    assert_eq!(rt.state.nav_history.cursor, Some(0));
}

#[test]
fn template_modal_creates_page_with_substitution_and_all_theme_presets() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    // The Cmd+K palette action opens the modal.
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::NewFromTemplate));
    });
    pump_until(&mut rt, |app| {
        app.template_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading)
    });
    assert!(rt.state.templates.is_empty());
    assert!(rt.find("template-modal").is_some());
    assert!(rt.find("template-create-starter").is_some());

    // Empty state fits cleanly under every preset.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.overflow_warnings().is_empty(),
            "empty template modal overflows ({preset:?}): {:?}",
            rt.overflow_warnings()
        );
        assert!(rt.find("template-modal").is_some());
        assert!(rt.find("template-create-starter").is_some());
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
    });
    rt.frame(1.0 / 60.0);

    // Create the starter template from the empty state; it appears selected with a dated name.
    rt.click("template-create-starter");
    pump_until(&mut rt, |app| {
        app.templates.iter().any(|t| t.name == "Meeting Note")
            && app
                .template_modal
                .as_ref()
                .is_some_and(|modal| !modal.loading)
    });
    assert!(tmp.path().join("Templates/Meeting Note.md").is_file());
    let dest = rt.state.template_modal.as_ref().unwrap().dest.text.clone();
    assert!(dest.starts_with("Meeting Note "), "{dest}");
    assert!(dest.ends_with(".md"), "{dest}");

    // Template list state also fits cleanly under every preset.
    for &preset in ThemePreset::ALL {
        rt.update(move |app, _tx| {
            app.set_theme_preset(preset);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.overflow_warnings().is_empty(),
            "template modal overflows ({preset:?}): {:?}",
            rt.overflow_warnings()
        );
        assert!(rt.find("template-option-0").is_some());
        assert!(rt.find("template-dest-input").is_some());
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
    });
    rt.frame(1.0 / 60.0);

    // Pick a destination path and create the page through the modal button.
    assert!(rt.find("sidebar-create-btn").is_some());
    rt.update(|app, _tx| {
        app.template_modal
            .as_mut()
            .unwrap()
            .dest
            .replace_text("Meetings/Kickoff.md");
    });
    rt.frame(1.0 / 60.0);
    rt.click("template-modal-create");
    pump_until(&mut rt, |app| {
        app.template_modal.is_none()
            && app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Meetings/Kickoff.md")
    });
    pump_until(&mut rt, |app| {
        app.pages
            .iter()
            .any(|page| page.path.as_str() == "Meetings/Kickoff.md")
    });
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after template apply: {:?}",
        rt.overflow_warnings()
    );

    let disk = fs::read_to_string(tmp.path().join("Meetings/Kickoff.md")).unwrap();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    assert!(disk.contains("# Kickoff"), "{disk}");
    assert!(disk.contains(&today), "{disk}");
    assert!(!disk.contains("{{"), "{disk}");
    assert!(!disk.contains("<!--"), "{disk}");
    let page = rt.state.doc.as_ref().unwrap();
    assert_eq!(page.path.as_str(), "Meetings/Kickoff.md");
}

fn send_cmd_comma(rt: &mut Runtime<RainApp>) {
    rt.key(KeyEvent {
        key: Key::Command(','),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn settings_modal_shortcut_tabs_and_theme_presets_stay_overflow_free() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    send_cmd_comma(&mut rt);
    assert!(
        rt.state.settings_modal.is_some(),
        "Cmd+, should open Settings"
    );
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });
    assert!(rt.find("settings-modal").is_some());
    assert!(rt.find("settings-choose-vault-btn").is_some());
    assert!(rt.find("settings-vault-path-input").is_some());
    assert!(rt.find("settings-switch-vault-btn").is_some());
    assert!(rt.find("sidebar-settings-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in settings vault tab: {:?}",
        rt.overflow_warnings()
    );

    rt.click("settings-tab-folders");
    rt.frame(1.0 / 60.0);
    for key in [
        "settings-inbox-input",
        "settings-daily-folder-input",
        "settings-calendar-folder-input",
        "settings-templates-folder-input",
        "settings-save-folders-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} in Folders tab");
    }
    rt.click("settings-tab-appearance");
    rt.frame(1.0 / 60.0);
    for key in [
        "settings-theme-system",
        "settings-theme-light",
        "settings-theme-dark",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} in Appearance tab");
    }
    for &preset in ThemePreset::ALL {
        assert!(
            rt.find(&format!("settings-preset-{}", preset.as_str()))
                .is_some(),
            "missing preset {}",
            preset.as_str()
        );
    }
    rt.click("settings-tab-connection");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-open-pair-btn").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in settings connection tab: {:?}",
        rt.overflow_warnings()
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            for tab in [
                "settings-tab-vault",
                "settings-tab-folders",
                "settings-tab-appearance",
                "settings-tab-connection",
            ] {
                rt.click(tab);
                rt.frame(1.0 / 60.0);
                rt.frame(1.0 / 60.0);
                assert!(rt.find("settings-modal").is_some());
                assert!(
                    rt.overflow_warnings().is_empty(),
                    "overflows in settings ({tab}, {preset:?}, {mode:?}): {:?}",
                    rt.overflow_warnings()
                );
            }
        }
    }

    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.settings_modal.is_none(),
        "Escape should close Settings"
    );
}

#[test]
fn sidebar_footer_leaves_theme_and_pairing_to_settings() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    for key in ["sidebar-settings-btn", "sidebar-trash-btn"] {
        assert!(rt.find(key).is_some(), "missing {key} in sidebar footer");
    }
    assert!(rt.find("sidebar-vault-count").is_none());
    assert!(rt.find("sidebar-reveal-btn").is_none());
    assert!(rt.find("sidebar-connection-status").is_none());

    rt.click("sidebar-settings-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-vault-count").is_some());
    assert!(rt.find("settings-reveal-vault-btn").is_some());
    rt.click("settings-tab-appearance");
    rt.frame(1.0 / 60.0);
    for (key, mode) in [
        ("settings-theme-light", ThemeMode::Light),
        ("settings-theme-dark", ThemeMode::Dark),
        ("settings-theme-system", ThemeMode::System),
    ] {
        rt.click(key);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.theme, mode);
    }
    for &preset in ThemePreset::ALL {
        rt.click(&format!("settings-preset-{}", preset.as_str()));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.theme_preset, preset);
        assert!(
            rt.overflow_warnings().is_empty(),
            "overflows with {preset:?}: {:?}",
            rt.overflow_warnings()
        );
    }

    rt.click("settings-tab-connection");
    rt.frame(1.0 / 60.0);
    rt.click("settings-open-pair-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.settings_modal.is_none());
    assert!(rt.state.pair_modal_open);
    pump_until(&mut rt, |app| app.pair_modal.active_pair.is_some());
}
#[test]
fn settings_appearance_and_folders_persist_to_disk() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let settings_path = tmp.path().join(".rain/settings.json");

    send_cmd_comma(&mut rt);
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });

    rt.click("settings-tab-appearance");
    rt.frame(1.0 / 60.0);
    rt.click("settings-theme-dark");
    rt.frame(1.0 / 60.0);
    rt.click("settings-preset-sunshower");
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| app.flush_persistence());
    let saved = AppSettings::load(&settings_path).unwrap();
    assert_eq!(saved.theme, ThemeMode::Dark);
    assert_eq!(saved.theme_preset, ThemePreset::Sunshower);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&settings_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    rt.click("settings-tab-folders");
    rt.frame(1.0 / 60.0);
    fill_input(&mut rt, "settings-inbox-input", "Capture/Inbox.md");
    fill_input(&mut rt, "settings-daily-folder-input", "Journal");
    fill_input(&mut rt, "settings-calendar-folder-input", "Calendar/Events");
    fill_input(&mut rt, "settings-templates-folder-input", "Note Templates");
    rt.frame(1.0 / 60.0);

    // Invalid paths are rejected inline without touching the saved settings.
    fill_input(&mut rt, "settings-inbox-input", "../escape.md");
    rt.click("settings-save-folders-btn");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .settings_modal
            .as_ref()
            .and_then(|modal| modal.error_msg.as_deref())
            .is_some_and(|message| message.contains("Inbox page")),
        "invalid inbox page should surface an inline error"
    );
    fill_input(&mut rt, "settings-inbox-input", "Capture/Inbox.md");

    rt.click("settings-save-folders-btn");
    pump_until(&mut rt, |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.saving && modal.status_msg.as_deref() == Some("Settings saved")
        })
    });
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after saving folders: {:?}",
        rt.overflow_warnings()
    );

    let saved = AppSettings::load(&settings_path).unwrap();
    assert_eq!(saved.inbox_page.as_deref(), Some("Capture/Inbox.md"));

    let daily: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join(".rain/daily.json")).unwrap())
            .unwrap();
    assert_eq!(daily["folder"], "Journal");
    let calendar: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join(".rain/calendar.json")).unwrap())
            .unwrap();
    assert_eq!(calendar["events_folder"], "Calendar/Events");
    let templates: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join(".rain/templates.json")).unwrap())
            .unwrap();
    assert_eq!(templates["folder"], "Note Templates");
}

#[test]
fn settings_vault_switch_flushes_dirty_page_and_tracks_recent_vaults() {
    let base = TempDir::new().unwrap();
    let vault_a = base.path().join("Vault A");
    let vault_b = base.path().join("Vault B");
    fs::create_dir_all(&vault_a).unwrap();
    fs::write(vault_a.join("Alpha.md"), "# Alpha\n\nOriginal text\n").unwrap();
    let (mut rt, _client_a, settings_path) =
        make_runtime_unseeded(&vault_a, AppSettings::default());

    pump_until(&mut rt, |app| {
        app.pages.iter().any(|p| p.path.as_str() == "Alpha.md")
    });
    rt.update(|app, _tx| {
        app.doc = None;
        app.open_page("Alpha.md");
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Alpha.md" && !doc.save_in_flight)
    });
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("Alpha open");
        doc.blocks[0].edit.replace_text("Edited in A");
        doc.mark_dirty();
    });
    assert!(rt.state.doc.as_ref().is_some_and(|doc| doc.dirty));

    // An invalid target (existing regular file) fails asynchronously without losing the
    // dirty page or the old embedded server.
    let invalid_target = base.path().join("Not A Folder");
    fs::write(&invalid_target, "file").unwrap();
    rt.update(|app, _tx| app.open_settings_modal());
    let mut invalid_outcome: Option<Result<(), String>> = None;
    rt.update(|app, _tx| {
        invalid_outcome = Some(app.switch_vault(invalid_target.clone()));
        assert!(app.vault_switch_in_flight);
    });
    assert_eq!(invalid_outcome.unwrap(), Ok(()));
    pump_until(&mut rt, |app| !app.vault_switch_in_flight);
    assert!(
        rt.state
            .settings_modal
            .as_ref()
            .and_then(|modal| modal.error_msg.as_deref())
            .is_some_and(|message| message.contains("is not a folder")),
        "invalid target should surface an inline error"
    );
    assert_eq!(rt.state.current_vault_path(), vault_a);
    assert!(
        rt.state
            .connection
            .embedded_server
            .as_ref()
            .is_some_and(|server| server.vault_path() == &vault_a),
        "old embedded server should be restored after a failed switch"
    );
    let doc_state = rt.state.doc.as_ref().map(|doc| {
        (
            doc.path.as_str().to_owned(),
            doc.dirty,
            doc.save_in_flight,
            doc.blocks.first().map(|block| block.edit.text.clone()),
        )
    });
    assert!(
        rt.state.doc.as_ref().is_some_and(|doc| {
            doc.path.as_str() == "Alpha.md"
                && doc
                    .blocks
                    .first()
                    .is_some_and(|block| block.edit.text.contains("Edited in A"))
        }),
        "edited page should remain open after a failed switch: {doc_state:?}"
    );
    rt.update(|app, _tx| app.close_settings_modal());

    let target_b = vault_b.clone();
    let mut switch_outcome: Option<Result<(), String>> = None;
    rt.update(|app, _tx| {
        switch_outcome = Some(app.switch_vault(target_b.clone()));
        assert!(app.vault_switch_in_flight);
    });
    assert_eq!(switch_outcome.unwrap(), Ok(()));
    pump_until(&mut rt, |app| !app.vault_switch_in_flight);

    assert!(vault_b.is_dir(), "new vault directory should be created");
    assert_eq!(rt.state.active_view, ActiveView::Home);
    assert!(rt.state.doc.is_none());
    assert_eq!(
        rt.state
            .connection
            .embedded_server
            .as_ref()
            .map(|server| server.vault_path().clone()),
        Some(vault_b.clone())
    );
    let disk_a = fs::read_to_string(vault_a.join("Alpha.md")).unwrap();
    assert!(
        disk_a.contains("Edited in A"),
        "dirty page was not flushed before switching:\n{disk_a}"
    );

    pump_until(&mut rt, |app| {
        app.pages.iter().any(|p| p.path.as_str() == "Welcome.md")
    });
    assert!(
        rt.state.pages.iter().all(|p| p.path.as_str() != "Alpha.md"),
        "stale Vault A pages remained: {:?}",
        rt.state
            .pages
            .iter()
            .map(|p| p.path.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(rt.state.current_vault_path(), vault_b);

    let saved = AppSettings::load(&settings_path).unwrap();
    assert_eq!(saved.vault_path, Some(vault_b.clone()));
    assert_eq!(saved.recent_vaults.first(), Some(&vault_b));
    assert_eq!(saved.recent_vaults.get(1), Some(&vault_a));

    rt.update(|app, _tx| app.open_settings_modal());
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-recent-vault-0").is_some());
    assert!(rt.find("settings-recent-vault-1").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in settings vault tab with recents: {:?}",
        rt.overflow_warnings()
    );

    rt.click("settings-recent-vault-1");
    pump_until(&mut rt, |app| {
        !app.vault_switch_in_flight && app.pages.iter().any(|p| p.path.as_str() == "Alpha.md")
    });
    assert_eq!(rt.state.current_vault_path(), vault_a);
    assert!(
        rt.state
            .pages
            .iter()
            .all(|p| p.path.as_str() != "Welcome.md"),
        "stale Vault B pages remained"
    );
    let switched_back = AppSettings::load(&settings_path).unwrap();
    assert_eq!(switched_back.vault_path, Some(vault_a.clone()));
    assert_eq!(switched_back.recent_vaults.first(), Some(&vault_a));
    assert_eq!(switched_back.recent_vaults.get(1), Some(&vault_b));
}

#[test]
fn live_sheet_embed_renders_updates_edits_and_opens_spreadsheet() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);

    let sheet = SpreadsheetPath::new("Budget.sheet").unwrap();
    let created = rt
        .state
        .rt
        .block_on(client.create_spreadsheet(&sheet, Some("Summary")))
        .unwrap();
    let set_cells = |cells: Vec<(&str, &str)>| {
        CellAssignments(
            cells
                .into_iter()
                .map(|(addr, value)| CellAssignment {
                    cell: CellRef::parse_a1(addr).unwrap(),
                    value: value.to_owned().into(),
                    kept: None,
                })
                .collect(),
        )
    };
    let initial_edit = rt
        .state
        .rt
        .block_on(client.edit_spreadsheet(
            &sheet,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "Summary".into(),
                    cells: set_cells(vec![
                        ("A1", "Item"),
                        ("B1", "Cost"),
                        ("A2", "Coffee"),
                        ("B2", "3.5"),
                        ("A3", "Tea"),
                        ("B3", "=B2*2"),
                    ]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();

    let page = PagePath::new("Budget Embed.md").unwrap();
    let markdown = "---\ntitle: Budget Embed\n---\n\nBefore embed.\n\n```rain-sheet\npath: Budget.sheet\nsheet: Summary\nrange: A1:B3\n```\n\nAfter embed.\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&page, markdown, None))
        .unwrap();

    rt.update(|app, _tx| app.open_page("Budget Embed.md"));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Budget Embed.md")
            && app.sheet_embeds.values().any(|state| {
                matches!(
                    state,
                    SheetEmbedState::Loaded { rows, .. }
                        if rows.iter().flatten().any(|value| value == "Coffee")
                            && rows.iter().flatten().any(|value| value == "7")
                )
            })
    });
    let block_id = rt
        .state
        .doc
        .as_ref()
        .unwrap()
        .blocks
        .iter()
        .find(|block| {
            matches!(
                &block.kind,
                EditorBlockKind::RawExtension { kind, .. } if kind == "rain-sheet"
            )
        })
        .unwrap()
        .id
        .clone();
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("embed-sheet-card-{block_id}")).is_some());
    assert!(rt.find(&format!("embed-sheet-open-{block_id}")).is_some());
    assert!(rt.find(&format!("raw-edit-toggle-{block_id}")).is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Coffee")),
        "cell value not rendered"
    );
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("7")),
        "formula result not rendered"
    );

    let disk = fs::read_to_string(tmp.path().join("Budget Embed.md")).unwrap();
    assert!(
        disk.contains("```rain-sheet\npath: Budget.sheet\nsheet: Summary\nrange: A1:B3\n```"),
        "raw fenced markdown must stay verbatim on disk: {disk}"
    );

    // Live update from the Spreadsheet arrives over WebSocket.
    std::thread::sleep(Duration::from_millis(150));
    rt.state
        .rt
        .block_on(client.edit_spreadsheet(
            &sheet,
            &EditBatch {
                base_rev: initial_edit.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "Summary".into(),
                    cells: set_cells(vec![("A2", "Espresso")]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
    pump_until(&mut rt, |app| {
        app.sheet_embeds.values().any(|state| {
            matches!(
                state,
                SheetEmbedState::Loaded { rows, .. }
                    if rows.iter().flatten().any(|value| value == "Espresso")
            )
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Espresso")),
        "updated cell value not rendered"
    );

    // Edit the raw block spec and click Done to save and re-fetch.
    rt.click(&format!("raw-edit-toggle-{block_id}"));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("raw-ext-input-{block_id}")).is_some());
    assert!(rt.find(&format!("embed-sheet-card-{block_id}")).is_none());
    fill_input(
        &mut rt,
        &format!("raw-ext-input-{block_id}"),
        "path: Budget.sheet\nsheet: Summary\nrange: A1:B2",
    );
    rt.click(&format!("raw-edit-toggle-{block_id}"));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
            && app.sheet_embeds.values().any(|state| {
                matches!(
                    state,
                    SheetEmbedState::Loaded { rows, .. }
                        if rows.len() == 2 && rows.iter().flatten().all(|value| value != "Tea")
                )
            })
    });
    let disk = fs::read_to_string(tmp.path().join("Budget Embed.md")).unwrap();
    assert!(
        disk.contains("```rain-sheet\npath: Budget.sheet\nsheet: Summary\nrange: A1:B2\n```"),
        "edited embed spec not saved: {disk}"
    );
    assert!(
        disk.contains("Before embed.") && disk.contains("After embed."),
        "{disk}"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "sheet embed overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "sheet embed traffic overlaps ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }

    // Open jumps to the Spreadsheet.
    rt.click(&format!("embed-sheet-open-{block_id}"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Spreadsheet);
    assert_eq!(rt.state.spreadsheet.path.as_ref(), Some(&sheet));
}

#[test]
fn live_query_embed_renders_matches_navigates_and_fits_all_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);

    let alpha = PagePath::new("Work/Alpha.md").unwrap();
    let beta = PagePath::new("Work/Beta.md").unwrap();
    let gamma = PagePath::new("Personal/Gamma.md").unwrap();
    for (path, title, tags, due) in [
        (&alpha, "Alpha", "project", "2026-02-01"),
        (&beta, "Beta", "project", "2026-03-01"),
        (&gamma, "Gamma", "personal", "2026-01-01"),
    ] {
        let markdown = format!(
            "---\ntitle: {title}\ntags: [{tags}]\nstatus: active\ndue: {due}\n---\n\n# {title}\n"
        );
        rt.state
            .rt
            .block_on(client.update_page_markdown(path, &markdown, None))
            .unwrap();
    }

    let page = PagePath::new("Query Embed.md").unwrap();
    let query =
        "tag: project\nwhere: status = active\ncolumns: status, due\nsort: title asc\nlimit: 10";
    let markdown = format!("---\ntitle: Query Embed\n---\n\n```rain-query\n{query}\n```\n");
    rt.state
        .rt
        .block_on(client.update_page_markdown(&page, &markdown, None))
        .unwrap();
    rt.update(|app, _tx| app.open_page("Query Embed.md"));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Query Embed.md")
            && app.query_embeds.values().any(|state| {
                matches!(
                    state,
                    QueryEmbedState::Loaded { rows, .. }
                        if rows.len() == 2
                            && rows[0].title == "Alpha"
                            && rows[1].title == "Beta"
                )
            })
    });
    let block_id = rt
        .state
        .doc
        .as_ref()
        .unwrap()
        .blocks
        .iter()
        .find(|block| {
            matches!(
                &block.kind,
                EditorBlockKind::RawExtension { kind, .. } if kind == "rain-query"
            )
        })
        .unwrap()
        .id
        .clone();
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("embed-query-card-{block_id}")).is_some());
    assert!(rt.find(&format!("raw-edit-toggle-{block_id}")).is_some());
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|el| el.text).collect();
    assert!(texts.iter().any(|text| text == "Alpha"), "{texts:?}");
    assert!(texts.iter().any(|text| text == "Beta"), "{texts:?}");
    assert!(
        texts.iter().any(|text| text == "2026-02-01"),
        "requested column value missing: {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text == "2 matches"),
        "match count missing: {texts:?}"
    );

    // Clicking a result row navigates to that Page.
    rt.click(&format!("embed-query-row-{block_id}-0"));
    rt.frame(1.0 / 60.0);
    let target = alpha.as_str().to_owned();
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == target)
    });

    // Reopen the embedding Page and verify zero overflows across all themes.
    rt.update(|app, _tx| app.open_page("Query Embed.md"));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Query Embed.md")
            && app.query_embeds.values().any(
                |state| matches!(state, QueryEmbedState::Loaded { rows, .. } if rows.len() == 2),
            )
    });
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "query embed overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "query embed traffic overlaps ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }
}

fn start_mock_update_server(
    checksum_body: String,
    dmg_body: Vec<u8>,
    requests: usize,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut request_line = String::new();
            {
                let mut reader = BufReader::new(&mut stream);
                let _ = reader.read_line(&mut request_line);
                let mut header = String::new();
                loop {
                    header.clear();
                    if reader.read_line(&mut header).is_err()
                        || header == "\r\n"
                        || header == "\n"
                        || header.is_empty()
                    {
                        break;
                    }
                }
            }
            let path = request_line.split_whitespace().nth(1).unwrap_or("/");
            let (content_type, body): (&str, &[u8]) = if path.ends_with(".sha256") {
                ("text/plain", checksum_body.as_bytes())
            } else if path.ends_with(".json") {
                ("application/json", checksum_body.as_bytes())
            } else {
                ("application/octet-stream", dmg_body.as_slice())
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), handle)
}

fn assert_update_ui_clean(rt: &Runtime<RainApp>, label: &str) {
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in {label}: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in {label}: {:?}",
        rt.key_warnings()
    );
    let a11y_issues: Vec<_> = rt
        .a11y_audit()
        .into_iter()
        .filter(|issue| {
            issue.key.as_deref().is_some_and(|key| {
                key.starts_with("update-")
                    || key.starts_with("settings-update-")
                    || key.starts_with("settings-install-update")
                    || key.starts_with("settings-download-update")
            })
        })
        .collect();
    assert!(
        a11y_issues.is_empty(),
        "a11y issues in {label}: {a11y_issues:?}"
    );
}
fn start_mock_releases_server(rt: &Runtime<RainApp>, body: &'static str) -> String {
    let listener = rt
        .state
        .rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    rt.state.rt.spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}/releases")
}

#[test]
fn update_checker_banner_download_dismiss_and_settings_persist() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    assert!(rt.state.update_state.suppress_update_check);
    assert!(rt.state.settings.check_for_updates);

    let dmg_url =
        "https://github.com/xchrisbailey/rain/releases/download/v99.0.0/Rain-99.0.0-arm64.dmg";
    let release_url = "https://github.com/xchrisbailey/rain/releases/tag/v99.0.0";
    let mock_body = r#"[{
        "tag_name": "v99.0.0",
        "draft": false,
        "prerelease": false,
        "html_url": "https://github.com/xchrisbailey/rain/releases/tag/v99.0.0",
        "published_at": "2026-01-02T00:00:00Z",
        "assets": [
            { "name": "Rain-99.0.0-arm64.dmg", "browser_download_url": "https://github.com/xchrisbailey/rain/releases/download/v99.0.0/Rain-99.0.0-arm64.dmg" }
        ]
    }]"#;
    let endpoint = start_mock_releases_server(&rt, mock_body);
    rt.update(move |app, _tx| {
        app.update_state.update_endpoint = endpoint;
    });

    rt.update(|app, _tx| app.open_settings_modal());
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });
    rt.click("settings-tab-connection");
    rt.frame(1.0 / 60.0);
    for key in [
        "settings-updates-card",
        "settings-updates-version",
        "settings-updates-status",
        "settings-auto-updates-toggle",
        "settings-check-updates-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} in Updates card");
    }
    assert!(rt.find("settings-download-update-btn").is_none());
    assert!(rt.overflow_warnings().is_empty());

    // Toggling automatic checks persists immediately.
    rt.click("settings-auto-updates-toggle");
    rt.frame(1.0 / 60.0);
    let saved = AppSettings::load(&rt.state.settings_path).unwrap();
    assert!(!saved.check_for_updates);
    rt.click("settings-auto-updates-toggle");
    rt.frame(1.0 / 60.0);
    let saved = AppSettings::load(&rt.state.settings_path).unwrap();
    assert!(saved.check_for_updates);

    // Manual check hits the local mock endpoint and surfaces the banner + download button.
    rt.click("settings-check-updates-btn");
    pump_until(&mut rt, |app| {
        !app.update_state.checking && app.update_state.available.is_some()
    });
    assert_eq!(
        rt.state.update_state.last_checked_status.as_deref(),
        Some("Update available: v99.0.0")
    );
    assert_eq!(
        rt.state
            .update_state
            .available
            .as_ref()
            .and_then(|update| update.dmg_url.as_deref()),
        Some(dmg_url)
    );
    assert!(rt.find("settings-install-update-btn").is_some());
    assert!(rt.find("settings-download-update-btn").is_some());
    assert!(rt.find("update-available-banner").is_some());

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.click("settings-tab-connection");
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("settings-updates-card").is_some());
            assert!(rt.find("update-available-banner").is_some());
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in update UI ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| {
        app.last_opened_external_url = None;
    });
    rt.click("settings-download-update-btn");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last_opened_external_url.as_deref(), Some(dmg_url));

    rt.update(|app, _tx| app.close_settings_modal());
    rt.frame(1.0 / 60.0);
    for key in [
        "update-available-banner",
        "update-banner-install",
        "update-banner-notes",
        "update-banner-dismiss",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} in update banner");
    }
    assert!(rt.overflow_warnings().is_empty());

    rt.update(|app, _tx| {
        app.last_opened_external_url = None;
    });
    rt.click("update-banner-notes");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.last_opened_external_url.as_deref(),
        Some(release_url)
    );

    rt.click("update-banner-dismiss");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-available-banner").is_none());
    assert!(rt.state.update_state.available.is_none());
    let saved = AppSettings::load(&rt.state.settings_path).unwrap();
    assert_eq!(saved.dismissed_update_version.as_deref(), Some("99.0.0"));
    assert!(saved.check_for_updates);

    // A dismissed version stays hidden on automatic checks but a newer release appears.
    let dismissed_update = AvailableUpdate {
        version: "99.0.0".to_owned(),
        tag_name: "v99.0.0".to_owned(),
        release_url: release_url.to_owned(),
        dmg_url: Some(dmg_url.to_owned()),
        sha256: Some("0".repeat(64)),
        sha256_url: None,
        published_at: None,
        is_prerelease: false,
    };
    rt.update({
        let dismissed_update = dismissed_update.clone();
        move |app, _tx| {
            app.update_state.manual_check = false;
            app.msg_tx
                .send(AppMsg::UpdateCheckFinished(Ok(Some(dismissed_update))))
                .unwrap();
            app.drain_messages();
        }
    });
    assert!(rt.state.update_state.available.is_none());

    let newer_update = AvailableUpdate {
        version: "99.1.0".to_owned(),
        tag_name: "v99.1.0".to_owned(),
        release_url: "https://github.com/xchrisbailey/rain/releases/tag/v99.1.0".to_owned(),
        dmg_url: None,
        sha256: None,
        sha256_url: None,
        published_at: None,
        is_prerelease: false,
    };
    rt.update(move |app, _tx| {
        app.update_state.manual_check = false;
        app.msg_tx
            .send(AppMsg::UpdateCheckFinished(Ok(Some(newer_update))))
            .unwrap();
        app.drain_messages();
    });
    assert_eq!(
        rt.state
            .update_state
            .available
            .as_ref()
            .map(|update| update.version.as_str()),
        Some("99.1.0")
    );

    assert!(rt.state.update_state.suppress_update_check);
}

#[test]
fn verified_update_install_streams_progress_and_verifies_sha256() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    let dmg = vec![0x5au8; 700 * 1024];
    let digest = compute_sha256_hex(&dmg);
    let (base, server) =
        start_mock_update_server(format!("{digest}  Rain-99.0.0-arm64.dmg\n"), dmg, 2);
    let dmg_url = format!("{base}/Rain-99.0.0-arm64.dmg");
    let sha_url = format!("{base}/Rain-99.0.0-arm64.dmg.sha256");
    let update_root = tmp.path().join("updates");
    let update = AvailableUpdate {
        version: "99.0.0".to_owned(),
        tag_name: "v99.0.0".to_owned(),
        release_url: "https://github.com/xchrisbailey/rain/releases/tag/v99.0.0".to_owned(),
        dmg_url: Some(dmg_url.clone()),
        sha256: None,
        sha256_url: Some(sha_url.clone()),
        published_at: None,
        is_prerelease: false,
    };
    let update_root_for_app = update_root.clone();
    rt.update(move |app, _tx| {
        app.open_home_view();
        app.update_state.available = Some(update);
        app.update_state.allow_local_update_urls = true;
        app.update_state.skip_os_install = true;
        app.update_state.update_temp_root = Some(update_root_for_app);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-available-banner").is_some());
    assert!(rt.find("update-banner-install").is_some());
    assert!(rt.find("update-banner-download").is_none());

    // Idle banner stays clean across every preset and appearance.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("update-banner-install").is_some());
            assert_update_ui_clean(&rt, &format!("update banner idle ({preset:?}, {mode:?})"));
        }
    }

    // Downloading shows the live status and progress bar cleanly across themes.
    rt.update(|app, _tx| {
        app.update_state.install_phase = UpdateInstallPhase::Downloading {
            downloaded_bytes: 350 * 1024,
            total_bytes: Some(700 * 1024),
        };
    });
    rt.frame(1.0 / 60.0);
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("update-progress-bar").is_some());
            assert!(
                rt.find("update-progress-status").is_some(),
                "missing progress status"
            );
            assert_update_ui_clean(
                &rt,
                &format!("update banner downloading ({preset:?}, {mode:?})"),
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
        app.update_state.install_phase = UpdateInstallPhase::Idle;
    });
    rt.frame(1.0 / 60.0);

    // Settings Updates card exposes Install + manual fallback and progress cleanly.
    rt.update(|app, _tx| app.open_settings_modal());
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });
    rt.click("settings-tab-connection");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-install-update-btn").is_some());
    assert!(rt.find("settings-download-update-btn").is_some());
    rt.update(|app, _tx| {
        app.update_state.install_phase = UpdateInstallPhase::Downloading {
            downloaded_bytes: 350 * 1024,
            total_bytes: Some(700 * 1024),
        };
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-update-progress-bar").is_some());
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("settings-update-progress-bar").is_some());
            assert_update_ui_clean(&rt, &format!("settings update card ({preset:?}, {mode:?})"));
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
        app.update_state.install_phase = UpdateInstallPhase::Idle;
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| app.close_settings_modal());
    rt.frame(1.0 / 60.0);

    // Clicking Install & Restart streams the DMG, verifies SHA-256, and reaches ready state.
    assert!(rt.find("update-banner-install").is_some());
    rt.click("update-banner-install");
    pump_until(&mut rt, |app| {
        matches!(
            app.update_state.install_phase,
            UpdateInstallPhase::ReadyToRelaunch { .. } | UpdateInstallPhase::Failed(_)
        )
    });
    server.join().unwrap();
    match &rt.state.update_state.install_phase {
        UpdateInstallPhase::ReadyToRelaunch { summary } => {
            assert!(summary.contains("99.0.0"), "{summary}");
        }
        other => panic!("expected ready state, got {other:?}"),
    }
    assert_eq!(
        rt.state
            .update_state
            .last_checked_status
            .as_deref()
            .map(|status| status.contains("99.0.0")),
        Some(true)
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-progress-bar").is_some());
    assert_update_ui_clean(&rt, "update banner ready to relaunch");
}

#[test]
fn tampered_update_is_rejected_and_offers_manual_fallback() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    let dmg = vec![0x33u8; 300 * 1024];
    let wrong_digest = compute_sha256_hex(b"some other dmg");
    let (base, server) =
        start_mock_update_server(format!("{wrong_digest}  Rain-99.0.0-arm64.dmg\n"), dmg, 2);
    let dmg_url = format!("{base}/Rain-99.0.0-arm64.dmg");
    let sha_url = format!("{base}/Rain-99.0.0-arm64.dmg.sha256");
    let update_root = tmp.path().join("updates");
    let update = AvailableUpdate {
        version: "99.0.0".to_owned(),
        tag_name: "v99.0.0".to_owned(),
        release_url: "https://github.com/xchrisbailey/rain/releases/tag/v99.0.0".to_owned(),
        dmg_url: Some(dmg_url.clone()),
        sha256: None,
        sha256_url: Some(sha_url.clone()),
        published_at: None,
        is_prerelease: false,
    };
    let update_root_for_app = update_root.clone();
    rt.update(move |app, _tx| {
        app.open_home_view();
        app.update_state.available = Some(update);
        app.update_state.allow_local_update_urls = true;
        app.update_state.skip_os_install = true;
        app.update_state.update_temp_root = Some(update_root_for_app);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.find("update-banner-install").is_some());
    rt.click("update-banner-install");
    pump_until(&mut rt, |app| {
        matches!(
            app.update_state.install_phase,
            UpdateInstallPhase::Failed(_)
        )
    });
    server.join().unwrap();
    match &rt.state.update_state.install_phase {
        UpdateInstallPhase::Failed(message) => {
            assert!(message.starts_with("Checksum mismatch"), "{message}");
        }
        other => panic!("expected failed state, got {other:?}"),
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-error-msg").is_some());
    assert!(rt.find("update-banner-download").is_some());
    assert!(rt.find("update-banner-install").is_some());
    assert_eq!(
        fs::read_dir(&update_root).unwrap().count(),
        0,
        "tampered download temp directory must be deleted"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("update-error-msg").is_some());
            assert!(rt.find("update-banner-download").is_some());
            assert!(rt.find("update-banner-install").is_some());
            assert_update_ui_clean(&rt, &format!("update banner failed ({preset:?}, {mode:?})"));
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);

    rt.update(|app, _tx| app.open_settings_modal());
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });
    rt.click("settings-tab-connection");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-update-error").is_some());
    assert!(rt.find("settings-install-update-btn").is_some());
    assert!(rt.find("settings-download-update-btn").is_some());
    assert_update_ui_clean(&rt, "settings update card failed");
}
#[test]
fn workspace_tabs_switch_close_rename_and_delete() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client, _settings_path) =
        make_runtime_unseeded(tmp.path(), AppSettings::default());

    let alpha = PagePath::new("Alpha.md").unwrap();
    let beta = PagePath::new("Beta.md").unwrap();
    let renamed = PagePath::new("Alpha Renamed.md").unwrap();
    let budget = SpreadsheetPath::new("Budget.sheet").unwrap();
    rt.state
        .rt
        .block_on(client.create_page(&alpha, Some("Alpha"), Some("Alpha body")))
        .unwrap();
    rt.state
        .rt
        .block_on(client.create_page(&beta, Some("Beta"), Some("Beta body")))
        .unwrap();
    rt.state
        .rt
        .block_on(client.create_spreadsheet(&budget, Some("Sheet1")))
        .unwrap();
    rt.update(|app, _tx| {
        app.refresh_pages();
        app.refresh_spreadsheets();
    });
    pump_until(&mut rt, |app| {
        app.pages.iter().any(|page| page.path == alpha)
            && app.pages.iter().any(|page| page.path == beta)
            && app.spreadsheets.iter().any(|sheet| sheet.path == budget)
    });

    rt.update(|app, _tx| app.open_page("Alpha.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == alpha)
            && app
                .workspace_tabs
                .tabs
                .contains(&TabTarget::Page(alpha.clone()))
    });
    rt.update(|app, _tx| app.open_page("Beta.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == beta)
            && app
                .workspace_tabs
                .tabs
                .contains(&TabTarget::Page(beta.clone()))
    });
    let budget_open = budget.clone();
    rt.update(move |app, _tx| app.open_spreadsheet(budget_open));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&budget)
            && app.spreadsheet.overview.is_some()
            && app
                .workspace_tabs
                .tabs
                .contains(&TabTarget::Spreadsheet(budget.clone()))
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.workspace_tabs.tabs,
        vec![
            TabTarget::Page(alpha.clone()),
            TabTarget::Page(beta.clone()),
            TabTarget::Spreadsheet(budget.clone()),
        ]
    );
    assert!(rt.find("workspace-tab-bar").is_some());
    for index in 0..3 {
        assert!(
            rt.find(&format!("workspace-tab-{index}")).is_some(),
            "missing workspace tab {index}"
        );
        assert!(
            rt.find(&format!("workspace-tab-close-{index}")).is_some(),
            "missing workspace tab close {index}"
        );
    }

    // Clicking a tab selects it; clicking its close button closes the tab.
    rt.click("workspace-tab-0");
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == alpha)
    });
    rt.click("workspace-tab-close-1");
    pump_until(&mut rt, |app| {
        app.workspace_tabs.tabs
            == vec![
                TabTarget::Page(alpha.clone()),
                TabTarget::Spreadsheet(budget.clone()),
            ]
    });
    rt.update(|app, _tx| app.open_page("Beta.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == beta)
            && app.workspace_tabs.tabs
                == vec![
                    TabTarget::Page(alpha.clone()),
                    TabTarget::Page(beta.clone()),
                    TabTarget::Spreadsheet(budget.clone()),
                ]
    });

    rt.update(|app, _tx| app.open_page("Alpha.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == alpha)
            && app.workspace_tabs.active == Some(0)
    });
    send_cmd(&mut rt, '2', false);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == beta)
    });
    send_cmd(&mut rt, '3', false);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Spreadsheet && app.spreadsheet.path.as_ref() == Some(&budget)
    });

    send_cmd(&mut rt, '1', false);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == alpha)
    });
    send_cmd(&mut rt, '2', false);
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == beta)
    });
    send_cmd(&mut rt, 'w', false);
    pump_until(&mut rt, |app| {
        app.workspace_tabs.tabs
            == vec![
                TabTarget::Page(alpha.clone()),
                TabTarget::Spreadsheet(budget.clone()),
            ]
            && app.workspace_tabs.active_target() == Some(TabTarget::Spreadsheet(budget.clone()))
            && app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&budget)
    });

    send_cmd(&mut rt, '1', false);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == alpha)
    });
    {
        let from = alpha.clone();
        let to = renamed.clone();
        rt.update(move |app, _tx| app.rename_page(from, to));
    }
    pump_until(&mut rt, |app| {
        app.pages.iter().any(|page| page.path == renamed)
            && !app.pages.iter().any(|page| page.path == alpha)
            && app
                .workspace_tabs
                .tabs
                .contains(&TabTarget::Page(renamed.clone()))
            && !app
                .workspace_tabs
                .tabs
                .contains(&TabTarget::Page(alpha.clone()))
            && app.doc.as_ref().is_some_and(|doc| doc.path == renamed)
    });

    {
        let path = renamed.clone();
        rt.update(move |app, _tx| app.delete_page(path));
    }
    pump_until(&mut rt, |app| {
        !app.pages.iter().any(|page| page.path == renamed)
            && app.workspace_tabs.tabs == vec![TabTarget::Spreadsheet(budget.clone())]
            && app.workspace_tabs.active_target() == Some(TabTarget::Spreadsheet(budget.clone()))
            && app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&budget)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("workspace-tab-bar").is_none());
}

#[test]
fn split_view_page_and_spreadsheet_swap_live_refresh_and_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    std::thread::sleep(Duration::from_millis(150));

    let page = PagePath::new("Split Doc.md").unwrap();
    let markdown = "# Split Doc\n\nReadable **preview** with [[Split Budget]].\n\n- [ ] Review budget\n- Bullet item\n\n1. Numbered item\n\n> Quoted line\n\n```rust\nfn main() {}\n```\n\n| Item | Cost |\n| --- | --- |\n| Coffee | 3.5 |\n\nA long paragraph with words that should wrap cleanly inside the secondary pane without overflowing any layout box across every theme preset.\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&page, markdown, None))
        .unwrap();
    let sheet = SpreadsheetPath::new("Split Budget.sheet").unwrap();
    let created = rt
        .state
        .rt
        .block_on(client.create_spreadsheet(&sheet, Some("Summary")))
        .unwrap();
    let set_cells = |cells: Vec<(&str, &str)>| {
        CellAssignments(
            cells
                .into_iter()
                .map(|(addr, value)| CellAssignment {
                    cell: CellRef::parse_a1(addr).unwrap(),
                    value: value.to_owned().into(),
                    kept: None,
                })
                .collect(),
        )
    };
    let first_edit = rt
        .state
        .rt
        .block_on(client.edit_spreadsheet(
            &sheet,
            &EditBatch {
                base_rev: created.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "Summary".into(),
                    cells: set_cells(vec![
                        ("A1", "Item"),
                        ("B1", "Cost"),
                        ("A2", "Coffee"),
                        ("B2", "3.5"),
                    ]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();

    rt.update(|app, _tx| app.open_page("Split Doc.md"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == page)
            && app
                .workspace_tabs
                .tabs
                .contains(&TabTarget::Page(page.clone()))
    });
    rt.frame(1.0 / 60.0);

    send_cmd(&mut rt, '\\', false);
    pump_until(&mut rt, |app| {
        app.split_pane.open
            && app.split_pane.target.is_some()
            && matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("split-pane-shell").is_some());
    assert!(rt.find("workspace-tab-bar").is_some());
    assert!(rt.find("topbar-split-toggle").is_some());
    assert!(rt.find("editor-split-btn").is_some());

    let sheet_target = sheet.clone();
    rt.update(move |app, _tx| app.open_in_split(TabTarget::Spreadsheet(sheet_target)));
    pump_until(&mut rt, |app| {
        matches!(
            app.split_pane.content,
            Some(SplitContent::Spreadsheet { ref rows, .. })
                if rows.iter().flatten().any(|value| value == "Coffee")
        )
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Editor);
    assert!(rt.find("split-pane-secondary").is_some());
    assert!(rt.find("split-pane-header").is_some());
    assert!(rt.find("split-pane-swap").is_some());
    assert!(rt.find("split-pane-promote").is_some());
    assert!(rt.find("split-pane-close").is_some());
    assert!(rt.find("split-sheet-open-full").is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Coffee")),
        "spreadsheet split preview missing Coffee"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "split sheet overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "split sheet traffic overlaps ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });

    std::thread::sleep(Duration::from_millis(150));
    rt.state
        .rt
        .block_on(client.edit_spreadsheet(
            &sheet,
            &EditBatch {
                base_rev: first_edit.rev,
                ops: vec![EditOp::SetCells {
                    sheet: "Summary".into(),
                    cells: set_cells(vec![("A2", "Espresso")]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
    pump_until(&mut rt, |app| {
        matches!(
            app.split_pane.content,
            Some(SplitContent::Spreadsheet { ref rows, .. })
                if rows.iter().flatten().any(|value| value == "Espresso")
        )
    });

    rt.update(|app, _tx| app.swap_split_pane());
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&sheet)
            && app.split_pane.target == Some(TabTarget::Page(page.clone()))
            && matches!(
                app.split_pane.content,
                Some(SplitContent::Page(ref split_page)) if split_page.path == page
            )
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("split-pane-page").is_some(),
        "secondary Page reading view missing"
    );
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Readable")),
        "rendered Page paragraph missing"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "split page overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });

    std::thread::sleep(Duration::from_millis(150));
    let updated_markdown = markdown.replace("Readable **preview**", "Fresh **preview**");
    rt.state
        .rt
        .block_on(client.update_page_markdown(&page, &updated_markdown, None))
        .unwrap();
    pump_until(&mut rt, |app| {
        matches!(
            &app.split_pane.content,
            Some(SplitContent::Page(split_page))
                if split_page.blocks.iter().any(|block| match &block.kind {
                    rain_core::BlockKind::Paragraph { text } => text.contains("Fresh"),
                    _ => false,
                })
        )
    });

    let link_key = rt
        .elements()
        .into_iter()
        .find_map(|el| {
            let key = el.key?;
            key.contains("-link-").then_some(key)
        })
        .expect("split wikilink element");
    rt.click(&link_key);
    pump_until(&mut rt, |app| {
        app.split_pane.target == Some(TabTarget::Spreadsheet(sheet.clone()))
            && matches!(
                app.split_pane.content,
                Some(SplitContent::Spreadsheet { .. })
            )
    });

    let page_clone = page.clone();
    rt.update(move |app, _tx| {
        app.open_in_split(TabTarget::Page(page_clone.clone()));
    });
    pump_until(&mut rt, |app| {
        app.split_pane.target == Some(TabTarget::Page(page.clone()))
            && matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    });
    rt.frame(1.0 / 60.0);
    rt.click("split-pane-promote");
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == page)
    });

    rt.click("split-pane-close");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.split_pane.open);
    assert!(!rt.state.split_pane.focused);
    assert!(rt.find("split-pane-shell").is_none());
    send_cmd(&mut rt, '\\', false);
    pump_until(&mut rt, |app| app.split_pane.open);
    send_cmd(&mut rt, '\\', false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.split_pane.open);

    // The Editor topbar split button opens Split View and the header close button closes it.
    rt.click("editor-split-btn");
    pump_until(&mut rt, |app| app.split_pane.open);
    rt.click("split-pane-close");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.split_pane.open);
}

#[test]
fn export_page_html_and_pdf_from_palette_writes_standalone_files() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);

    // With no Page open the palette omits Page export actions and shows a clear notice.
    let entries = palette::build_entries(&rt.state);
    for action in [PaletteAction::ExportPageHtml, PaletteAction::ExportPagePdf] {
        assert!(
            !entries
                .iter()
                .any(|entry| matches!(entry, PaletteEntry::Action(a) if *a == action)),
            "{action:?} should not be offered without an open Page"
        );
    }
    rt.update(|app, _tx| {
        assert!(!app.request_page_export(PageExportFormat::Html));
    });
    assert_eq!(
        rt.state.status_notice.as_deref(),
        Some("Open a Page to export")
    );
    rt.update(|app, _tx| app.status_notice = None);

    // Open a rich Page with frontmatter, markdown, todos, code, table and unsafe input.
    let page_path = PagePath::new("Export Test.md").unwrap();
    let body = "---\ntitle: Export Test\ntags: work\n---\n\n# Exporting\n\nHello **world** with [[Alias|Wiki]] and <script>alert(1)</script>.\n\n- [x] Done\n- [ ] Open\n\n\u{60}\u{60}\u{60}rust\nfn main() {}\n\u{60}\u{60}\u{60}\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n";
    rt.update(move |app, _tx| {
        app.create_page(page_path, Some("Export Test".into()), Some(body.into()));
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Export Test.md")
    });
    rt.update(|app, _tx| app.status_notice = None);
    rt.frame(1.0 / 60.0);

    let entries = palette::build_entries(&rt.state);
    for action in [PaletteAction::ExportPageHtml, PaletteAction::ExportPagePdf] {
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, PaletteEntry::Action(a) if *a == action)),
            "{action:?} should be offered with an open Page"
        );
    }

    let out_dir = tmp.path().join("exports");
    fs::create_dir_all(&out_dir).unwrap();

    // Export Page as HTML through the palette action and save dialog.
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::ExportPageHtml));
    });
    let options = wait_save_dialog(&mut rt, "Export Test.html");
    assert_eq!(options.title, "Export Export Test as HTML");
    assert!(options.filters[0].1.iter().any(|ext| ext == "html"));
    let html_dest = out_dir.join("Export Test.html");
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: html_dest.clone(),
        filter_index: Some(0),
    }))
    .unwrap();
    pump_until(&mut rt, |app| {
        app.status_notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Exported Export Test.html ("))
    });
    let html = fs::read_to_string(&html_dest).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("<title>Export Test</title>"));
    assert!(html.contains("<strong>world</strong>"));
    assert!(html.contains("<span class=\"wikilink\">Wiki</span>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("<table><thead>"));
    assert!(html.contains("type=\"checkbox\" disabled checked"));

    // Export Page as PDF through the palette action and save dialog.
    rt.update(|app, _tx| app.status_notice = None);
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::ExportPagePdf));
    });
    let options = wait_save_dialog(&mut rt, "Export Test.pdf");
    assert_eq!(options.title, "Export Export Test as PDF");
    assert!(options.filters[0].1.iter().any(|ext| ext == "pdf"));
    let pdf_dest = out_dir.join("Export Test.pdf");
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: pdf_dest.clone(),
        filter_index: Some(0),
    }))
    .unwrap();
    pump_until(&mut rt, |app| {
        app.status_notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Exported Export Test.pdf ("))
    });
    let pdf = fs::read(&pdf_dest).unwrap();
    assert!(pdf.starts_with(b"%PDF-1.4"));
    assert!(pdf.ends_with(b"%%EOF\n"));
    assert!(
        pdf.windows(b"Export Test".len())
            .any(|w| w == b"Export Test")
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after exporting: {:?}",
        rt.overflow_warnings()
    );

    // Direct headless API writes synchronously and reports the same notice.
    let direct = out_dir.join("Direct.html");
    let mut wrote = false;
    rt.update(|app, _tx| {
        wrote = app.export_active_page_to(PageExportFormat::Html, direct.clone());
    });
    assert!(wrote);
    assert!(direct.is_file());
    let notice = rt.state.status_notice.clone().unwrap_or_default();
    assert!(notice.starts_with("Exported Direct.html ("), "{notice}");
}

fn wait_save_dialog(rt: &mut Runtime<RainApp>, expected_name: &str) -> rune::FileDialogOptions {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.frame(1.0 / 60.0);
        if let Some((kind, options)) = rt.file_dialog() {
            assert_eq!(kind, FileDialogKind::Save, "wrong file dialog kind");
            assert_eq!(
                options.file_name.as_deref(),
                Some(expected_name),
                "unexpected suggested filename"
            );
            return options.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Page export save dialog"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn graph_fixture_vault() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path();
    fs::write(
        vault.join("Alpha.md"),
        "---\ntags: [project]\n---\n\n# Alpha\n\nLinks [[Beta]] and [[Ghost]].\n",
    )
    .unwrap();
    fs::create_dir_all(vault.join("Work")).unwrap();
    fs::write(
        vault.join("Work/Beta.md"),
        "---\ntags: [project/sub]\n---\n\n# Beta\n\nBack to [[Gamma]].\n",
    )
    .unwrap();
    fs::write(
        vault.join("Work/Gamma.md"),
        "# Gamma\n\nNo outgoing links.\n",
    )
    .unwrap();
    fs::write(vault.join("Isolated.md"), "# Isolated\n").unwrap();
    tmp
}

#[test]
fn graph_view_global_local_search_zoom_inspector_and_live_refresh() {
    let tmp = graph_fixture_vault();
    let (mut rt, client, _settings_path) =
        make_runtime_unseeded(tmp.path(), AppSettings::default());
    rt.enable_key_warnings();

    // Cmd+Shift+G opens the global Knowledge Graph and records nav history.
    send_cmd(&mut rt, 'g', true);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app.graph.graph.nodes.iter().any(|n| n.id == "Alpha.md")
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav_history.current(), Some(&NavLocation::Graph));
    assert!(rt.find("graph-canvas").is_some());
    assert!(rt.find("graph-stats").is_some());
    assert!(rt.find("graph-mode-global").is_some());
    assert!(rt.find("graph-mode-local").is_some());
    assert!(rt.find("graph-zoom-out").is_some());
    assert!(rt.find("graph-zoom-reset").is_some());
    assert!(rt.find("graph-zoom-in").is_some());
    assert!(rt.find("graph-search-input").is_some());
    assert!(rt.find("graph-inspector").is_some());
    assert!(rt.find("graph-node-list").is_some());
    assert!(rt.find("graph-node-0").is_some());
    assert!(
        rt.state
            .graph
            .layout
            .nodes
            .iter()
            .any(|n| n.node.id == "unresolved:ghost" && n.node.unresolved)
    );
    assert!(rt.state.graph.layout.edges.iter().any(|(s, t, resolved)| {
        !*resolved
            && rt.state.graph.layout.nodes[*s].node.id == "Alpha.md"
            && rt.state.graph.layout.nodes[*t].node.id == "unresolved:ghost"
    }));
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in global graph: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in global graph: {:?}",
        rt.key_warnings()
    );

    // Select a node from the inspector list and inspect its links.
    let beta_idx = rt
        .state
        .graph
        .layout
        .nodes
        .iter()
        .position(|n| n.node.id == "Work/Beta.md")
        .unwrap();
    rt.click(&format!("graph-node-{beta_idx}"));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.graph.selected_node.as_deref(),
        Some("Work/Beta.md")
    );
    assert!(rt.find("graph-selected-card").is_some());
    assert!(rt.find("graph-open-selected").is_some());
    assert!(rt.find("graph-selected-links").is_some());
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in graph inspector: {:?}",
        rt.key_warnings()
    );

    // Zoom buttons clamp cleanly and reset to 100%.
    rt.click("graph-zoom-in");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.zoom > 1.0);
    rt.click("graph-zoom-reset");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.zoom, 1.0);
    rt.click("graph-zoom-out");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.zoom < 1.0);
    rt.click("graph-zoom-reset");
    rt.frame(1.0 / 60.0);

    // Search narrows the rendered layout to matching nodes.
    rt.update(|app, _tx| {
        app.graph.search_edit.replace_text("Gamma");
    });
    pump_until(&mut rt, |app| {
        app.graph.layout.nodes.len() == 1 && app.graph.layout.nodes[0].node.id == "Work/Gamma.md"
    });
    assert!(rt.find("graph-list-empty").is_none());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in filtered graph: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in filtered graph: {:?}",
        rt.key_warnings()
    );

    rt.update(|app, _tx| {
        app.graph.search_edit.replace_text("");
    });
    pump_until(&mut rt, |app| app.graph.layout.nodes.len() >= 5);

    // Local mode uses the active Page (Alpha.md) as its BFS center.
    rt.click("graph-mode-local");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("graph-depth-1").is_some());
    assert!(rt.find("graph-depth-2").is_some());
    let local_ids = |rt: &Runtime<RainApp>| -> Vec<String> {
        rt.state
            .graph
            .layout
            .nodes
            .iter()
            .map(|n| n.node.id.clone())
            .collect()
    };
    let one_hop = local_ids(&rt);
    assert!(one_hop.contains(&"Alpha.md".to_owned()));
    assert!(one_hop.contains(&"Work/Beta.md".to_owned()));
    assert!(one_hop.contains(&"unresolved:ghost".to_owned()));
    assert!(!one_hop.contains(&"Work/Gamma.md".to_owned()));
    assert!(!one_hop.contains(&"Isolated.md".to_owned()));
    assert!(rt.overflow_warnings().is_empty());
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in local graph: {:?}",
        rt.key_warnings()
    );

    rt.click("graph-depth-2");
    rt.frame(1.0 / 60.0);
    let two_hop = local_ids(&rt);
    assert!(two_hop.contains(&"Work/Gamma.md".to_owned()));
    assert!(!two_hop.contains(&"Isolated.md".to_owned()));
    assert!(rt.overflow_warnings().is_empty());

    // Selecting a node and pressing Open Page navigates to that Page in the Editor.
    let gamma_idx = rt
        .state
        .graph
        .layout
        .nodes
        .iter()
        .position(|n| n.node.id == "Work/Gamma.md")
        .unwrap();
    rt.click(&format!("graph-node-{gamma_idx}"));
    rt.frame(1.0 / 60.0);
    rt.click("graph-open-selected");
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Work/Gamma.md")
    });
    assert!(rt.find("graph-canvas").is_none());

    // Back in the graph, a live server update refreshes the graph automatically.
    rt.update(|app, _tx| app.open_graph_view(false));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app.graph.graph.nodes.iter().any(|n| n.id == "Alpha.md")
    });
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime
        .block_on(client.create_page(
            &PagePath::new("Live.md").unwrap(),
            Some("Live"),
            Some("# Live\n\n[[Beta]]\n"),
        ))
        .unwrap();
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app.graph.graph.nodes.iter().any(|n| n.id == "Live.md")
    });
    assert!(
        rt.state
            .graph
            .layout
            .nodes
            .iter()
            .any(|n| n.node.id == "Live.md")
    );

    // Sidebar nav and palette entries open the graph.
    rt.update(|app, _tx| app.open_home_view());
    pump_until(&mut rt, |app| app.active_view == ActiveView::Home);
    rt.click("sidebar-nav-graph");
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Graph && !app.graph.loading
    });
    rt.update(|app, _tx| {
        app.open_page("Work/Beta.md");
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Work/Beta.md")
    });
    rt.update(|app, _tx| {
        palette::execute_entry(app, PaletteEntry::Action(PaletteAction::OpenLocalGraph));
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Graph
            && !app.graph.loading
            && app.graph.filter.local_center.as_ref().map(PagePath::as_str) == Some("Work/Beta.md")
    });
    let center_ids: Vec<&str> = rt
        .state
        .graph
        .layout
        .nodes
        .iter()
        .map(|n| n.node.id.as_str())
        .collect();
    assert!(center_ids.contains(&"Work/Beta.md"));
    assert!(center_ids.contains(&"Alpha.md"));
    assert!(center_ids.contains(&"Work/Gamma.md"));
    assert!(!center_ids.contains(&"Isolated.md"));
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in local graph: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in palette local graph: {:?}",
        rt.key_warnings()
    );

    // Palette exposes both Knowledge Graph actions.
    assert!(
        PaletteAction::ALL.contains(&PaletteAction::OpenGraph)
            && PaletteAction::ALL.contains(&PaletteAction::OpenLocalGraph)
    );
    assert_eq!(PaletteAction::OpenGraph.label(), "Open Knowledge Graph");
    assert_eq!(
        PaletteAction::OpenLocalGraph.label(),
        "Open Local Graph for Current Page"
    );
}

#[test]
fn graph_view_renders_without_overflows_across_all_theme_presets_and_modes() {
    let tmp = graph_fixture_vault();
    let (mut rt, _client, _settings_path) =
        make_runtime_unseeded(tmp.path(), AppSettings::default());

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
                app.open_graph_view(false);
            });
            pump_until(&mut rt, |app| {
                app.active_view == ActiveView::Graph
                    && !app.graph.loading
                    && app.graph.layout.nodes.len() >= 5
            });
            rt.frame(1.0 / 60.0);
            let first_idx = 0usize;
            rt.click(&format!("graph-node-{first_idx}"));
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Graph ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps in Graph ({preset:?}, {mode:?}): {:?}",
                rain_app::smoke::traffic_light_overlaps(&rt)
            );

            rt.update(|app, _tx| app.set_graph_local());
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Local Graph ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
}

#[test]
fn sheet_conditional_formatting_rules_add_undo_redo_and_theme_layout() {
    use rain_app::ui::grid::{GridCellPos, GridSelection};
    use rain_app::ui::theme::ThemePalette;
    use rain_core::{
        CellAssignment, CellAssignments, CellRef, CondFormatTone, EditBatch, EditOp,
        SpreadsheetPath,
    };

    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let path = SpreadsheetPath::new("Rules.sheet").unwrap();
    let created = rt
        .state
        .rt
        .block_on(client.create_spreadsheet(&path, Some("Data")))
        .unwrap();
    let batch = EditBatch {
        base_rev: created.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(
                [
                    ("A1", "Name"),
                    ("B1", "Amount"),
                    ("A2", "Rent"),
                    ("B2", "1500"),
                    ("A3", "Food"),
                    ("B3", "50"),
                    ("A4", "Refund"),
                    ("B4", "-10"),
                    ("A5", "Coffee"),
                    ("B5", "500"),
                ]
                .into_iter()
                .map(|(a1, value)| CellAssignment {
                    cell: CellRef::parse_a1(a1).unwrap(),
                    value: value.into(),
                    kept: None,
                })
                .collect(),
            ),
        }],
        allow_changed_results: false,
        origin: None,
    };
    rt.state
        .rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .unwrap();
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(&path)
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B2").unwrap())
                .is_some_and(|cell| cell.displayed == "1500")
    });
    rt.frame(1.0 / 60.0);

    // Select B2:B5 so the Rules range is pre-filled from the selection.
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(1, 1),
            GridCellPos::new(4, 1),
        ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-condfmt-popover").is_some());
    assert_eq!(rt.state.spreadsheet.condfmt.range.text, "B2:B5");
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );

    let type_into = |rt: &mut Runtime<RainApp>, key: &str, value: &str| {
        rt.click(key);
        rt.frame(1.0 / 60.0);
        for ch in value.chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            rt.frame(1.0 / 60.0);
        }
    };
    // Rule 1: B2:B5 > 100 -> Green.
    type_into(&mut rt, "sheet-condfmt-value", "100");
    rt.click("sheet-condfmt-tone-green");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-add");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.spreadsheet.conditional_formats().len() == 1
            && app.spreadsheet.conditional_formats()[0].tone == CondFormatTone::Green
    });
    let file = tmp.path().join("Rules.sheet");
    pump_until(&mut rt, |_| {
        fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("@condfmt B2:B5 gt 100 green")
    });
    let disk = fs::read_to_string(&file).unwrap();
    assert!(disk.contains("@condfmt B2:B5 gt 100 green"), "{disk}");

    // Matching cells evaluate to the Green tone; B3/B5 do not match.
    let palette = ThemePalette::for_theme(ThemePreset::Atelier, ThemeMode::Light, false);
    let b2 = rt.state.spreadsheet.grid_cell(1, 1, &palette);
    assert_eq!(
        b2.style.fill,
        Some(palette.conditional_fill(CondFormatTone::Green))
    );
    let b3 = rt.state.spreadsheet.grid_cell(2, 1, &palette);
    assert_ne!(
        b3.style.fill,
        Some(palette.conditional_fill(CondFormatTone::Green))
    );

    // Rule 2: B2:B5 < 0 -> Red.
    rt.click("sheet-condfmt-op-lt");
    rt.frame(1.0 / 60.0);
    type_into(&mut rt, "sheet-condfmt-value", "0");
    rt.click("sheet-condfmt-tone-red");
    rt.frame(1.0 / 60.0);
    rt.click("sheet-condfmt-add");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.spreadsheet.conditional_formats().len() == 2
    });
    pump_until(&mut rt, |_| {
        fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("@condfmt B2:B5 lt 0 red")
    });
    let disk = fs::read_to_string(&file).unwrap();
    assert!(disk.contains("@condfmt B2:B5 lt 0 red"), "{disk}");
    let b4 = rt.state.spreadsheet.grid_cell(3, 1, &palette);
    assert_eq!(
        b4.style.fill,
        Some(palette.conditional_fill(CondFormatTone::Red))
    );

    // Cmd+Z removes the last rule and Cmd+Shift+Z restores it.
    send_cmd(&mut rt, 'z', false);
    pump_until(&mut rt, |app| {
        app.spreadsheet.conditional_formats().len() == 1
    });
    pump_until(&mut rt, |_| {
        !fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("@condfmt B2:B5 lt 0 red")
    });
    send_cmd(&mut rt, 'z', true);
    pump_until(&mut rt, |app| {
        app.spreadsheet.conditional_formats().len() == 2
    });
    pump_until(&mut rt, |_| {
        fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("@condfmt B2:B5 lt 0 red")
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );

    // Zero overflow warnings across all four presets in Light and Dark with the panel open.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Spreadsheet rules popover ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);

    // Delete one rule with the × button and verify the file updates.
    rt.click("sheet-condfmt-del-1");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.spreadsheet.conditional_formats().len() == 1
    });
    pump_until(&mut rt, |_| {
        !fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("@condfmt B2:B5 lt 0 red")
    });
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
}

#[test]
fn spreadsheet_charts_insert_render_live_update_undo_and_themes() {
    use rain_app::ui::grid::{GridCellPos, GridSelection};
    use rain_app::ui::sheet_charts::extract_chart_data;
    use std::collections::BTreeMap;

    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    let tokio_rt = Builder::new_current_thread().enable_all().build().unwrap();

    let path = SpreadsheetPath::new("Charts.sheet").unwrap();
    let created = tokio_rt
        .block_on(client.create_spreadsheet(&path, Some("Data")))
        .unwrap();
    let cells = [
        ("A1", "Month"),
        ("B1", "Spent"),
        ("A2", "Jan"),
        ("B2", "10"),
        ("A3", "Feb"),
        ("B3", "20"),
        ("A4", "Mar"),
        ("B4", "30"),
    ];
    let batch = EditBatch {
        base_rev: created.rev,
        ops: vec![EditOp::SetCells {
            sheet: "Data".to_owned(),
            cells: CellAssignments(
                cells
                    .iter()
                    .map(|(a1, value)| CellAssignment {
                        cell: CellRef::parse_a1(a1).unwrap(),
                        value: (*value).into(),
                        kept: None,
                    })
                    .collect(),
            ),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .unwrap();
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("B2").unwrap())
                .is_some_and(|cell| cell.displayed == "10")
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-chart-btn").is_some());
    assert!(rt.find("sheet-charts-panel").is_none());
    assert!(
        rt.overflow_warnings().is_empty(),
        "initial chart sheet overflows: {:?}",
        rt.overflow_warnings()
    );

    // Selecting A1:B4 prefills the popover range.
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(0, 0),
            GridCellPos::new(3, 1),
        ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sheet-chart-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-chart-popover").is_some());
    assert_eq!(rt.state.spreadsheet.chart_ui.range.text, "A1:B4");
    assert!(rt.find("sheet-chart-title").is_some());
    assert!(rt.find("sheet-chart-range").is_some());

    let add_chart = |rt: &mut Runtime<RainApp>, kind_key: &str, title: &str, expected: usize| {
        if rt.find("sheet-chart-popover").is_none() {
            rt.click("sheet-chart-btn");
            rt.frame(1.0 / 60.0);
        }
        rt.click(kind_key);
        rt.frame(1.0 / 60.0);
        let title = title.to_owned();
        rt.update(move |app, _tx| {
            app.spreadsheet.chart_ui.title.replace_text(&title);
            app.spreadsheet.chart_ui.range.replace_text("A1:B4");
        });
        rt.frame(1.0 / 60.0);
        rt.click("sheet-chart-add");
        rt.frame(1.0 / 60.0);
        pump_until(rt, |app| {
            app.spreadsheet
                .active_sheet_overview()
                .is_some_and(|sheet| sheet.charts.len() == expected)
        });
    };
    add_chart(&mut rt, "sheet-chart-kind-bar", "Monthly Spend", 1);
    add_chart(&mut rt, "sheet-chart-kind-line", "Revenue vs Cost", 2);
    add_chart(&mut rt, "sheet-chart-kind-pie", "Budget Split", 3);

    // Charts save to the .sheet file as plain-text @chart directives.
    pump_until(&mut rt, |_| {
        fs::read_to_string(tmp.path().join("Charts.sheet"))
            .is_ok_and(|disk| disk.contains("@chart c3 pie A1:B4 \"Budget Split\""))
    });
    let disk = fs::read_to_string(tmp.path().join("Charts.sheet")).unwrap();
    assert!(
        disk.contains("@chart c1 bar A1:B4 \"Monthly Spend\""),
        "{disk}"
    );
    assert!(
        disk.contains("@chart c2 line A1:B4 \"Revenue vs Cost\""),
        "{disk}"
    );
    assert!(
        disk.contains("@chart c3 pie A1:B4 \"Budget Split\""),
        "{disk}"
    );

    // Chart cards, vector canvases, titles, badges, legends and remove buttons render.
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-charts-panel").is_some());
    for id in ["c1", "c2", "c3"] {
        assert!(rt.find(&format!("sheet-chart-card-{id}")).is_some());
        assert!(rt.find(&format!("sheet-chart-canvas-{id}")).is_some());
        assert!(rt.find(&format!("sheet-chart-del-{id}")).is_some());
        assert!(rt.find(&format!("sheet-chart-legend-{id}")).is_some());
    }
    assert!(rt.find("sheet-chart-labels-c1").is_some());
    assert!(rt.find("sheet-chart-labels-c2").is_some());
    assert!(rt.find("sheet-chart-title-c1").is_some());

    // Undo removes the last chart (Pie c3); redo restores it.
    send_cmd(&mut rt, 'z', false);
    pump_until(&mut rt, |app| {
        app.spreadsheet
            .active_sheet_overview()
            .is_some_and(|sheet| sheet.charts.len() == 2)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-chart-card-c3").is_none());
    assert!(rt.find("sheet-chart-card-c2").is_some());
    send_cmd(&mut rt, 'z', true);
    pump_until(&mut rt, |app| {
        app.spreadsheet
            .active_sheet_overview()
            .is_some_and(|sheet| sheet.charts.len() == 3)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-chart-card-c3").is_some());

    // Editing a cell in the range refreshes chart data live.
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::single(1, 1));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    for ch in '5'.to_string().chars().chain('0'.to_string().chars()) {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("B2").unwrap())
            .is_some_and(|cell| cell.displayed == "50")
    });
    rt.frame(1.0 / 60.0);
    let chart = rt.state.spreadsheet.active_sheet_overview().unwrap().charts[0].clone();
    let range_cells: BTreeMap<CellRef, rain_core::SheetCell> = rt
        .state
        .spreadsheet
        .cells
        .iter()
        .filter(|(cell, _)| chart.range.contains(**cell))
        .map(|(cell, value)| (*cell, value.clone()))
        .collect();
    let data = extract_chart_data(&chart.range, &range_cells);
    assert_eq!(data.labels, vec!["Jan", "Feb", "Mar"]);
    assert_eq!(data.series[0].values, vec![50.0, 20.0, 30.0]);
    assert!(rt.find("sheet-chart-card-c1").is_some());
    assert!(rt.find("sheet-chart-canvas-c1").is_some());

    // Zero layout overflow and key warnings across all 4 theme presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in charts ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in charts ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(
                rain_app::smoke::traffic_light_overlaps(&rt).is_empty(),
                "traffic-light overlaps in charts ({preset:?}, {mode:?})"
            );
            assert!(rt.find("sheet-charts-panel").is_some());
            for id in ["c1", "c2", "c3"] {
                assert!(rt.find(&format!("sheet-chart-card-{id}")).is_some());
                assert!(rt.find(&format!("sheet-chart-canvas-{id}")).is_some());
            }
        }
    }
}

#[test]
fn activity_history_modal_shortcuts_restore_and_theme_layout() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    let page = PagePath::new("History Demo.md").unwrap();
    let cli_client = client.clone().with_source(ActivitySource::Cli);
    let initial = "# History Demo\n\nfirst line\n\nsecond line\n";
    rt.state
        .rt
        .block_on(cli_client.update_page_markdown(&page, initial, None))
        .unwrap();
    let mcp_markdown = "# History Demo\n\nfirst line\n\nsecond line\n\nthird line\n";
    rt.state
        .rt
        .block_on(client.mcp_call(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "write_page",
                "arguments": {
                    "path": "History Demo.md",
                    "markdown": mcp_markdown
                }
            }
        })))
        .unwrap();

    // Open the page in the app and edit it so an App-sourced save captures a snapshot.
    rt.update(|app, _tx| app.open_page("History Demo.md"));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path == page && !doc.save_in_flight)
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc open");
        let block = doc
            .blocks
            .iter_mut()
            .find(|block| block.edit.text.contains("third line"))
            .expect("third line block");
        block.edit.replace_text("third line edited in app");
        doc.mark_dirty();
        app.flush_save(false);
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    std::thread::sleep(Duration::from_millis(160));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });

    // Cmd+Shift+H opens the Activity & Version History modal on Vault Activity.
    send_cmd(&mut rt, 'h', true);
    pump_until(&mut rt, |app| {
        app.history_modal
            .as_ref()
            .is_some_and(|modal| modal.entries.len() >= 3 && !modal.loading)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("history-modal").is_some());
    assert!(rt.find("history-tab-activity").is_some());
    assert!(rt.find("history-tab-page").is_some());
    assert!(rt.find("activity-row-0").is_some());
    let activity_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    for badge in ["App", "MCP", "CLI"] {
        assert!(
            activity_texts.iter().any(|text| text == badge),
            "missing activity source badge {badge}: {activity_texts:?}"
        );
    }
    assert!(
        activity_texts.iter().any(|text| text == "History Demo.md"),
        "missing activity target path: {activity_texts:?}"
    );
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());
    assert!(rt.overflow_warnings().is_empty());

    // Page History tab shows snapshots and a unified diff with added/removed lines.
    rt.click("history-tab-page");
    pump_until(&mut rt, |app| {
        app.history_modal.as_ref().is_some_and(|modal| {
            modal.active_tab == HistoryModalTab::PageHistory
                && !modal.snapshots.is_empty()
                && modal.diff.is_some()
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("history-snap-0").is_some());
    assert!(rt.find("history-restore-btn").is_some());
    assert!(rt.find("history-diff-view").is_some());
    let modal = rt.state.history_modal.as_ref().unwrap();
    let diff = modal.diff.as_ref().unwrap();
    assert!(diff.lines.iter().any(|line| {
        line.kind == rain_core::DiffLineKind::Added && line.text == "third line edited in app"
    }));
    assert!(diff.lines.iter().any(|line| {
        line.kind == rain_core::DiffLineKind::Removed && line.text == "third line"
    }));
    let diff_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(diff_texts.iter().any(|text| text == "+"));
    assert!(diff_texts.iter().any(|text| text == "-"));
    assert!(
        diff_texts
            .iter()
            .any(|text| text == "third line edited in app")
    );

    // Zero overflow and key warnings across all presets in Light and Dark on both tabs.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Page History ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in Page History ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            rt.click("history-tab-activity");
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("activity-row-0").is_some());
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in Vault Activity ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in Vault Activity ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            rt.click("history-tab-page");
            rt.frame(1.0 / 60.0);
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Editor topbar history button opens directly on the Page History tab.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.history_modal.is_none(), "Escape closes history");
    assert!(rt.find("editor-history-btn").is_some());
    rt.click("editor-history-btn");
    pump_until(&mut rt, |app| {
        app.history_modal.as_ref().is_some_and(|modal| {
            modal.active_tab == HistoryModalTab::PageHistory
                && !modal.snapshots.is_empty()
                && modal.diff.is_some()
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .history_modal
            .as_ref()
            .is_some_and(|modal| modal.active_tab == HistoryModalTab::PageHistory)
    );

    // Clicking Restore Version reverts the Page on disk and in the editor.
    rt.click("history-restore-btn");
    pump_until(&mut rt, |app| {
        app.history_modal.as_ref().is_some_and(|modal| {
            !modal.restoring && modal.status.as_deref() == Some("Restored snapshot")
        }) && app.doc.as_ref().is_some_and(|doc| {
            doc.blocks
                .iter()
                .any(|block| block.edit.text.contains("third line"))
                && !doc
                    .blocks
                    .iter()
                    .any(|block| block.edit.text.contains("edited in app"))
        })
    });
    rt.frame(1.0 / 60.0);
    let disk = fs::read_to_string(tmp.path().join("History Demo.md")).unwrap();
    assert!(disk.contains("third line"), "disk: {disk}");
    assert!(!disk.contains("edited in app"), "disk: {disk}");
    assert!(rt.find("history-modal-status").is_some());
    let status_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(
        status_texts.iter().any(|text| text == "Restored snapshot"),
        "missing restore feedback: {status_texts:?}"
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after restore: {:?}",
        rt.overflow_warnings()
    );
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    // Activity rows open the target Page and dismiss the modal.
    rt.click("history-tab-activity");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.click("activity-row-0");
    pump_until(&mut rt, |app| {
        app.history_modal.is_none()
            && app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| doc.path == page)
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());
}

#[test]
fn clip_modal_shortcut_ssrf_sample_article_and_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    // Cmd+Shift+U opens the Clip Web Page modal with all inputs and buttons rendered.
    send_cmd(&mut rt, 'u', true);
    assert!(rt.state.clip_modal.is_some());
    rt.frame(1.0 / 60.0);
    for key in [
        "clip-modal",
        "clip-url-input",
        "clip-path-input",
        "clip-tags-input",
        "clip-cancel-btn",
        "clip-submit-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in clip modal: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in clip modal: {:?}",
        rt.key_warnings()
    );

    // Palette action also exists with the Cmd+Shift+U hint.
    assert!(
        PaletteAction::ALL
            .iter()
            .any(|a| *a == PaletteAction::ClipWebPage && a.label() == "Clip Web Page...")
    );

    // SSRF loopback URL is rejected with inline error feedback and no page created.
    rt.update(|app, _tx| {
        if let Some(modal) = app.clip_modal.as_mut() {
            modal.url_input.replace_text("http://127.0.0.1/secret");
        }
        app.submit_clip_modal(None);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.clip_modal.is_some());
    let err = rt
        .state
        .clip_modal
        .as_ref()
        .and_then(|modal| modal.error.clone())
        .expect("expected SSRF error");
    assert!(err.contains("not allowed"), "{err}");
    assert!(rt.find("clip-error").is_some());
    assert!(!tmp.path().join("Clippings").exists());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with clip error: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings with clip error: {:?}",
        rt.key_warnings()
    );

    // Clip with a supplied sample HTML article.
    let sample_html = r#"<html><head><meta property="og:title" content="Sample Article"><script>window.x=1</script><style>.x{display:none}</style></head><body><nav>Menu</nav><article><h1>Sample Article</h1><p>Hello <strong>bold</strong> and <em>italic</em> and <code>code()</code> plus <a href="/docs/guide">docs</a>.</p><ul><li>First item</li><li>Second item</li></ul><blockquote><p>Wise quote</p></blockquote><pre><code class="language-rust">fn main() {}</code></pre><hr></article><footer>Footer text</footer></body></html>"#;
    let sample_owned = sample_html.to_owned();
    rt.update(move |app, _tx| {
        if let Some(modal) = app.clip_modal.as_mut() {
            modal
                .url_input
                .replace_text("https://example.com/articles/sample");
            modal.tags_input.replace_text("research, reading");
            modal.path_input.replace_text("");
        }
        app.submit_clip_modal(Some(sample_owned));
    });
    pump_until(&mut rt, |app| {
        app.clip_modal.is_none()
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Clippings/Sample Article.md"
                    && doc.initial_title == "Sample Article"
            })
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Editor);
    assert_eq!(
        rt.state.status_notice.as_deref(),
        Some("Clipped Sample Article")
    );
    let doc_path = rt.state.doc.as_ref().unwrap().path.as_str().to_owned();
    let disk = fs::read_to_string(tmp.path().join(&doc_path)).unwrap();
    assert!(
        disk.contains("source: https://example.com/articles/sample"),
        "{disk}"
    );
    assert!(disk.contains("clipped_at:"), "{disk}");
    assert!(
        disk.contains("tags: [clipped, research, reading]"),
        "{disk}"
    );
    assert!(disk.contains("# Sample Article"), "{disk}");
    assert!(disk.contains("**bold**"), "{disk}");
    assert!(disk.contains("*italic*"), "{disk}");
    assert!(disk.contains("\u{60}code()\u{60}"), "{disk}");
    assert!(
        disk.contains("[docs](https://example.com/docs/guide)"),
        "{disk}"
    );
    assert!(disk.contains("- First item"), "{disk}");
    assert!(disk.contains("> Wise quote"), "{disk}");
    assert!(disk.contains("\u{60}\u{60}\u{60}rust"), "{disk}");
    for leaked in ["window.x", "display:none", "Menu", "Footer text"] {
        assert!(!disk.contains(leaked), "leaked {leaked}: {disk}");
    }
    let (fm, _) = parse_frontmatter(&disk);
    assert_eq!(
        fm.extra.get("source").map(String::as_str),
        Some("https://example.com/articles/sample")
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after clipping: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings after clipping: {:?}",
        rt.key_warnings()
    );

    // Zero overflows and zero key warnings across all 4 presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
                app.open_clip_modal();
                if let Some(modal) = app.clip_modal.as_mut() {
                    modal
                        .url_input
                        .replace_text("https://example.com/articles/sample");
                    modal.error = Some(
                        "URL host '127.0.0.1' is not allowed (private or loopback address)"
                            .to_owned(),
                    );
                }
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in clip modal ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in clip modal ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            for key in [
                "clip-modal",
                "clip-url-input",
                "clip-path-input",
                "clip-tags-input",
                "clip-error",
                "clip-cancel-btn",
                "clip-submit-btn",
            ] {
                assert!(
                    rt.find(key).is_some(),
                    "missing {key} in clip modal ({preset:?}, {mode:?})"
                );
            }
        }
    }
    rt.update(|app, _tx| {
        app.close_clip_modal();
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::System;
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn quick_capture_overlay_todo_to_today_and_theme_layout() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    // Open a Page so we can prove capturing to Today leaves it untouched.
    rt.update(|app, _tx| app.open_page("Welcome.md"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Welcome.md" && !doc.save_in_flight)
    });
    rt.frame(1.0 / 60.0);
    let open_before = rt.state.doc.as_ref().unwrap().path.clone();

    // Cmd+Shift+N opens Quick Capture.
    send_cmd(&mut rt, 'n', true);
    assert!(rt.state.capture_modal.is_some());
    rt.frame(1.0 / 60.0);
    for key in [
        "capture-modal",
        "capture-mode-note",
        "capture-mode-todo",
        "capture-dest-today",
        "capture-dest-inbox",
        "capture-dest-custom",
        "capture-text-input",
        "capture-tags-input",
        "capture-cancel-btn",
        "capture-submit-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(rt.find("capture-custom-path").is_none());
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    // Choose Todo, keep Today, enter text and tag, then capture.
    rt.click("capture-mode-todo");
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        let modal = app.capture_modal.as_mut().unwrap();
        assert_eq!(modal.destination, CaptureDestination::Today);
        modal.text_input.replace_text("Pay rent");
        modal.tags_input.replace_text("#urgent");
    });
    rt.frame(1.0 / 60.0);
    rt.click("capture-submit-btn");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let daily_path = format!("Daily/{today}.md");
    let expected_status = format!("Captured to {daily_path}");
    pump_until(&mut rt, |app| {
        app.capture_modal.is_none()
            && app.status_notice.as_deref() == Some(expected_status.as_str())
    });
    assert_eq!(rt.state.active_view, ActiveView::Editor);
    assert_eq!(
        rt.state.doc.as_ref().map(|doc| doc.path.clone()),
        Some(open_before)
    );
    let disk = fs::read_to_string(tmp.path().join(&daily_path)).unwrap();
    assert!(disk.contains("- [ ] Pay rent #urgent"), "{disk}");
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    // Zero overflow and key warnings across all 4 presets in Light and Dark, including
    // the conditional custom-path field and inline error.
    send_cmd(&mut rt, 'n', true);
    rt.frame(1.0 / 60.0);
    rt.click("capture-dest-custom");
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        let modal = app.capture_modal.as_mut().unwrap();
        modal.custom_path.replace_text("Projects/Ideas.md");
        modal.tags_input.replace_text("#work #idea");
        modal.error = Some("Could not save capture".to_owned());
    });
    rt.frame(1.0 / 60.0);
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("capture-modal").is_some());
            assert!(rt.find("capture-custom-path").is_some());
            assert!(rt.find("capture-error").is_some());
            assert!(
                rt.overflow_warnings().is_empty(),
                "capture modal overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "capture modal key warnings ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.set_theme(ThemeMode::System);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Custom page destination creates a missing Page and appends the captured note.
    rt.update(|app, _tx| {
        let modal = app.capture_modal.as_mut().unwrap();
        modal.error = None;
        modal.text_input.replace_text("## Idea\n\nCapture anywhere");
    });
    rt.frame(1.0 / 60.0);
    rt.click("capture-submit-btn");
    let custom_status = "Captured to Projects/Ideas.md";
    pump_until(&mut rt, |app| {
        app.capture_modal.is_none() && app.status_notice.as_deref() == Some(custom_status)
    });
    let custom = fs::read_to_string(tmp.path().join("Projects/Ideas.md")).unwrap();
    assert!(custom.contains("Capture anywhere #work #idea"), "{custom}");
    assert_eq!(
        rt.state.doc.as_ref().map(|doc| doc.path.clone()),
        Some(PagePath::new("Welcome.md").unwrap())
    );

    // Cancel closes the modal without capturing.
    send_cmd(&mut rt, 'n', true);
    rt.frame(1.0 / 60.0);
    rt.click("capture-cancel-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.capture_modal.is_none());
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());
}

#[test]
fn quick_capture_deep_link_prefills_and_appends_to_inbox() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();
    assert_eq!(rt.state.active_view, ActiveView::Home);

    rt.update(|app, tx| {
        assert!(app.handle_deep_link(
            "rain://capture?text=Ship%20it&target=inbox&todo=false&tag=work",
            tx
        ));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("capture-modal").is_some());
    let modal = rt.state.capture_modal.as_ref().unwrap();
    assert_eq!(modal.text_input.text, "Ship it");
    assert!(!modal.is_todo);
    assert_eq!(modal.destination, CaptureDestination::Inbox);
    assert_eq!(modal.tags_input.text, "#work");
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    rt.click("capture-submit-btn");
    pump_until(&mut rt, |app| {
        app.capture_modal.is_none() && app.status_notice.as_deref() == Some("Captured to Inbox.md")
    });
    assert_eq!(rt.state.active_view, ActiveView::Home);
    let inbox = fs::read_to_string(tmp.path().join("Inbox.md")).unwrap();
    assert!(inbox.contains("Ship it #work"), "{inbox}");
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());
}

#[test]
fn import_markdown_modal_preview_execute_open_and_themes() {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    let source = TempDir::new().unwrap();
    fs::create_dir_all(source.path().join(".obsidian")).unwrap();
    fs::write(source.path().join(".obsidian/config.json"), "{\"x\":1}").unwrap();
    fs::create_dir_all(source.path().join("assets")).unwrap();
    fs::write(source.path().join("assets/hero.png"), TINY_PNG).unwrap();
    fs::create_dir_all(source.path().join("Guides")).unwrap();
    fs::write(
        source.path().join("Guides/Welcome.md"),
        "---\ntitle: Welcome\n# kept comment\ncustom_key: kept\n---\n\n![[hero.png|300]]\n\n> [!NOTE] Callout\n",
    )
    .unwrap();

    assert!(PaletteAction::ALL.iter().any(|action| {
        *action == PaletteAction::ImportMarkdownFolder
            && action.label() == "Import Markdown / Obsidian Folder..."
    }));

    // Settings Vault tab exposes the entry point and opens the modal.
    rt.update(|app, _tx| {
        app.open_settings_modal();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-import-md-btn").is_some());
    rt.click("settings-import-md-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.import_md_modal.is_some());
    for key in [
        "import-md-modal",
        "import-md-source",
        "import-md-dest",
        "import-md-choose-btn",
        "import-md-policy-rename",
        "import-md-policy-skip",
        "import-md-preview-btn",
        "import-md-run-btn",
        "import-md-close-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in import modal: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings in import modal: {:?}",
        rt.key_warnings()
    );

    // Empty source shows inline error feedback without touching the vault.
    rt.click("import-md-preview-btn");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("import-md-error").is_some());
    let err = rt
        .state
        .import_md_modal
        .as_ref()
        .and_then(|modal| modal.error.clone())
        .expect("expected empty source error");
    assert!(err.contains("source folder"), "{err}");
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with import error: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings with import error: {:?}",
        rt.key_warnings()
    );

    // Preview a temp Obsidian folder with a dry-run plan.
    let source_str = source.path().to_str().unwrap().to_owned();
    rt.update(move |app, _tx| {
        if let Some(modal) = app.import_md_modal.as_mut() {
            modal.source_input.replace_text(source_str);
            modal.dest_folder_input.replace_text("Imported");
        }
        app.preview_markdown_import();
    });
    pump_until(&mut rt, |app| {
        app.import_md_modal
            .as_ref()
            .is_some_and(|modal| !modal.busy && (modal.plan.is_some() || modal.error.is_some()))
    });
    rt.frame(1.0 / 60.0);
    let plan = rt
        .state
        .import_md_modal
        .as_ref()
        .and_then(|modal| modal.plan.clone())
        .expect("expected import plan");
    assert_eq!(plan.pages.len(), 1);
    assert_eq!(plan.attachments.len(), 1);
    assert_eq!(plan.converted_embeds, 1);
    assert_eq!(plan.warnings, Vec::<String>::new());
    assert!(!tmp.path().join("Imported/Guides/Welcome.md").exists());
    assert!(rt.find("import-md-plan-summary").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows with import plan: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings with import plan: {:?}",
        rt.key_warnings()
    );

    // Conflict policy toggle updates state and clears the stale plan.
    rt.click("import-md-policy-skip");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.import_md_modal.as_ref().unwrap().on_conflict,
        rain_core::MarkdownImportConflictPolicy::Skip
    );
    rt.click("import-md-policy-rename");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.import_md_modal.as_ref().unwrap().on_conflict,
        rain_core::MarkdownImportConflictPolicy::Rename
    );

    // Run the import, verify summary, disk output and vault refresh.
    rt.click("import-md-run-btn");
    pump_until(&mut rt, |app| {
        app.import_md_modal
            .as_ref()
            .is_some_and(|modal| !modal.busy && (modal.result.is_some() || modal.error.is_some()))
    });
    rt.frame(1.0 / 60.0);
    let result = rt
        .state
        .import_md_modal
        .as_ref()
        .and_then(|modal| modal.result.clone())
        .expect("expected import result");
    assert_eq!(result.imported_pages.len(), 1);
    assert_eq!(
        result.imported_pages[0].as_str(),
        "Imported/Guides/Welcome.md"
    );
    assert_eq!(result.imported_attachments.len(), 1);
    assert_eq!(result.converted_embeds, 1);
    assert!(rt.find("import-md-result-summary").is_some());
    assert_eq!(
        rt.state.status_notice.as_deref(),
        Some("Imported 1 pages and 1 attachments")
    );
    let disk = fs::read_to_string(tmp.path().join("Imported/Guides/Welcome.md")).unwrap();
    assert!(disk.contains("custom_key: kept"), "{disk}");
    assert!(disk.contains("# kept comment"), "{disk}");
    assert!(disk.contains("![hero.png](attachments/hero.png)"), "{disk}");
    assert!(disk.contains("> [!note] Callout"), "{disk}");
    assert!(!disk.contains(".obsidian"), "{disk}");
    let attachment_path = result.imported_attachments[0].as_str().to_owned();
    assert_eq!(
        fs::read(tmp.path().join(&attachment_path)).unwrap(),
        TINY_PNG.to_vec()
    );
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after import: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings after import: {:?}",
        rt.key_warnings()
    );

    pump_until(&mut rt, |app| {
        app.pages
            .iter()
            .any(|page| page.path.as_str() == "Imported/Guides/Welcome.md")
    });
    rt.update(|app, _tx| {
        app.open_page("Imported/Guides/Welcome.md");
    });
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| doc.path.as_str() == "Imported/Guides/Welcome.md")
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_view, ActiveView::Editor);
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows after opening imported page: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings after opening imported page: {:?}",
        rt.key_warnings()
    );

    // Zero overflows and zero key warnings across all 4 presets in Light and Dark.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let plan_clone = plan.clone();
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
                app.open_import_md_modal();
                if let Some(modal) = app.import_md_modal.as_mut() {
                    modal.source_input.replace_text("/tmp/obsidian-vault");
                    modal.dest_folder_input.replace_text("Imported");
                    modal.plan = Some(plan_clone);
                }
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in import modal plan ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in import modal plan ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            for key in [
                "import-md-modal",
                "import-md-source",
                "import-md-dest",
                "import-md-choose-btn",
                "import-md-policy-rename",
                "import-md-policy-skip",
                "import-md-preview-btn",
                "import-md-run-btn",
                "import-md-close-btn",
                "import-md-plan-summary",
            ] {
                assert!(
                    rt.find(key).is_some(),
                    "missing {key} in import modal ({preset:?}, {mode:?})"
                );
            }

            let result_clone = result.clone();
            rt.update(move |app, _tx| {
                if let Some(modal) = app.import_md_modal.as_mut() {
                    modal.plan = None;
                    modal.result = Some(result_clone);
                }
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in import modal result ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in import modal result ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(rt.find("import-md-result-summary").is_some());

            rt.update(|app, _tx| {
                if let Some(modal) = app.import_md_modal.as_mut() {
                    modal.result = None;
                    modal.error = Some(
                        "invalid markdown import: source folder does not exist: /missing/vault"
                            .to_owned(),
                    );
                }
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in import modal error ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in import modal error ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(rt.find("import-md-error").is_some());
        }
    }
    rt.update(|app, _tx| {
        app.close_import_md_modal();
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::System;
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn database_view_rollups_query_embed_footer_and_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    let alpha = PagePath::new("Rollup/Alpha.md").unwrap();
    let beta = PagePath::new("Rollup/Beta.md").unwrap();
    let alpha_md =
        "---\ntitle: Alpha\ntags: [rollup]\namount: $1,200.50\nstatus: active\n---\n\n# Alpha\n";
    let beta_md = "---\ntitle: Beta\ntags: [rollup]\namount: 300\nstatus: done\n---\n\n# Beta\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&alpha, alpha_md, None))
        .unwrap();
    rt.state
        .rt
        .block_on(client.update_page_markdown(&beta, beta_md, None))
        .unwrap();
    let view = SavedView {
        id: "rollups".into(),
        name: "Rollups".into(),
        layout: SavedViewLayout::Table,
        folder: Some("Rollup".into()),
        tag: None,
        columns: vec!["amount".into(), "status".into()],
        group_by: "status".into(),
        sort_by: Some("title".into()),
        sort_desc: false,
        rollups: Default::default(),
    };
    rt.state.rt.block_on(client.upsert_view(&view)).unwrap();

    send_cmd(&mut rt, 'v', true);
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Views
            && !app.views.loading
            && app.views.active_view_id.as_deref() == Some("rollups")
            && app.views.rows.len() == 2
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("views-rollup-footer").is_some());
    assert!(rt.find("views-rollup-cell-amount").is_some());
    assert!(rt.find("views-rollup-cell-status").is_some());
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|el| el.text).collect();
    assert!(texts.iter().any(|text| text == "2 pages"), "{texts:?}");
    assert!(texts.iter().any(|text| text == "Calc"), "{texts:?}");

    // Cycle amount: None -> COUNT -> SUM -> AVG.
    rt.click("views-rollup-cell-amount");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.views.active_spec.rollups.get("amount"),
        Some(&RollupOp::Count)
    );
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|el| el.text).collect();
    assert!(texts.iter().any(|text| text == "COUNT 2"), "{texts:?}");

    rt.click("views-rollup-cell-amount");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.views.active_spec.rollups.get("amount"),
        Some(&RollupOp::Sum)
    );
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|el| el.text).collect();
    assert!(texts.iter().any(|text| text == "SUM 1500.5"), "{texts:?}");

    rt.click("views-rollup-cell-amount");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.views.active_spec.rollups.get("amount"),
        Some(&RollupOp::Avg)
    );
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|el| el.text).collect();
    assert!(texts.iter().any(|text| text == "AVG 750.25"), "{texts:?}");

    // The rollup choice persists to .rain/views.json.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let persisted = fs::read_to_string(tmp.path().join(".rain/views.json")).unwrap_or_default();
        if persisted.contains("\"amount\"") && persisted.contains("\"avg\"") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "rollup did not persist to views.json: {persisted}"
        );
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(15));
    }

    // Views Table footer fits every theme preset with zero warnings.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "views rollup overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "views rollup key warnings ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(rt.find("views-rollup-footer").is_some());
            assert!(rt.find("views-rollup-cell-amount").is_some());
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);

    // A live rain-query embed with rollup: amount=sum renders its summary footer row.
    let embed_path = PagePath::new("Rollup Embed.md").unwrap();
    let markdown = "---\ntitle: Rollup Embed\n---\n\n```rain-query\ntag: rollup\ncolumns: amount, status\nsort: title asc\nrollup: amount=sum\n```\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&embed_path, markdown, None))
        .unwrap();
    rt.update(|app, _tx| app.open_page("Rollup Embed.md"));
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| doc.path == embed_path)
            && app.query_embeds.values().any(|state| {
                matches!(
                    state,
                    QueryEmbedState::Loaded { rows, rollups, .. }
                        if rows.len() == 2
                            && rollups.get("amount").map(String::as_str) == Some("1500.5")
                )
            })
    });
    let block_id = rt
        .state
        .doc
        .as_ref()
        .unwrap()
        .blocks
        .iter()
        .find(|block| {
            matches!(
                &block.kind,
                EditorBlockKind::RawExtension { kind, .. } if kind == "rain-query"
            )
        })
        .unwrap()
        .id
        .clone();
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&format!("embed-query-rollup-{block_id}")).is_some());
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|el| el.text).collect();
    assert!(
        texts.iter().any(|text| text == "SUM amount 1500.5"),
        "query embed rollup missing: {texts:?}"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "query embed rollup overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "query embed rollup key warnings ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(rt.find(&format!("embed-query-rollup-{block_id}")).is_some());
        }
    }
}

#[test]
fn tabular_paste_into_page_and_table_cell_saves_and_undoes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    let path = PagePath::new("Paste Grid.md").unwrap();
    rt.update(|app, _tx| {
        app.create_page(path, Some("Paste Grid".into()), Some(String::new()));
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app.doc.as_ref().is_some_and(|doc| {
                doc.path.as_str() == "Paste Grid.md" && !doc.dirty && !doc.save_in_flight
            })
    });

    let para_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let para_key = EditorDoc::block_key(&para_id);
    rt.update(move |app, tx| {
        if let Some(doc) = app.doc.as_mut() {
            doc.focused_block = 0;
            doc.blocks[0].edit.set_caret(0);
        }
        tx.focus(para_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    clipboard.set_content(ClipboardContent::new(
        "Name\tAmount\nCoffee\t4.50\nTea\t3.00",
    ));
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                && !doc.dirty
                && !doc.save_in_flight
        })
    });
    let disk = fs::read_to_string(tmp.path().join("Paste Grid.md")).unwrap();
    for expected in [
        "| Name | Amount |",
        "| --- | --- |",
        "| Coffee | 4.50 |",
        "| Tea | 3.00 |",
    ] {
        assert!(disk.contains(expected), "missing {expected:?}:\n{disk}");
    }

    // One Cmd+Z restores the original empty paragraph.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(doc.blocks[0].kind, EditorBlockKind::Paragraph));
        assert_eq!(doc.blocks[0].edit.text, "");
    }

    // Re-paste the grid to get a table, then paste a 2x2 TSV into a body cell.
    let para_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let para_key = EditorDoc::block_key(&para_id);
    rt.update(move |_app, tx| {
        tx.focus(para_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, |app| {
        app.doc.as_ref().is_some_and(|doc| {
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                && !doc.dirty
                && !doc.save_in_flight
        })
    });
    let table_id = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| {
            doc.blocks
                .iter()
                .find(|b| matches!(b.kind, EditorBlockKind::Table(_)))
                .map(|b| b.id.clone())
        })
        .unwrap();

    // Focus body row 1, column 1 ("Tea", "3.00") and paste a 2x2 TSV.
    let cell_key = format!("table-cell-{table_id}-1-1");
    rt.update(move |_app, tx| {
        tx.focus(cell_key, false);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    clipboard.set_content(ClipboardContent::new("x\ty\nz\tw"));
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
            panic!("expected table block");
        };
        assert_eq!(table.headers.len(), 3, "columns auto-expanded");
        assert_eq!(table.rows.len(), 3, "rows auto-expanded");
        assert_eq!(table.rows[0][0].text, "Coffee");
        assert_eq!(table.rows[0][1].text, "4.50");
        assert_eq!(table.rows[1][1].text, "x");
        assert_eq!(table.rows[1][2].text, "y");
        assert_eq!(table.rows[2][1].text, "z");
        assert_eq!(table.rows[2][2].text, "w");
    }
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let disk = fs::read_to_string(tmp.path().join("Paste Grid.md")).unwrap();
    assert!(disk.contains("| Tea | x | y |"), "{disk}");
    assert!(disk.contains("|  | z | w |"), "{disk}");

    // One Cmd+Z undoes the whole grid paste back to the 2x2 table.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    {
        let doc = rt.state.doc.as_ref().unwrap();
        let EditorBlockKind::Table(table) = &doc.blocks[0].kind else {
            panic!("expected table after undo");
        };
        assert_eq!(table.headers.len(), 2);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1][0].text, "Tea");
        assert_eq!(table.rows[1][1].text, "3.00");
    }
    assert!(
        rt.overflow_warnings().is_empty(),
        "paste grid overflows: {:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "paste grid key warnings: {:?}",
        rt.key_warnings()
    );
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}\n{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn settings_git_backups_init_snapshot_sync_and_theme_layout() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();
    rt.update(|app, _tx| app.open_settings_modal());
    pump_until(&mut rt, |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.loading_prefs
                && !modal.git.busy
                && modal
                    .git
                    .status
                    .as_ref()
                    .is_some_and(|status| !status.initialized)
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-git-card").is_some());
    assert!(rt.find("settings-git-init-btn").is_some());
    assert!(rt.find("settings-git-msg-input").is_none());
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in git card before init: {:?}",
        rt.overflow_warnings()
    );
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    rt.click("settings-git-init-btn");
    pump_until(&mut rt, |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.git.busy
                && modal
                    .git
                    .status
                    .as_ref()
                    .is_some_and(|status| status.initialized)
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(tmp.path().join(".git").is_dir());
    let ignore = fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
    assert!(ignore.contains(".rain/index.db*"), "{ignore}");
    assert!(ignore.contains(".rain/local.token"), "{ignore}");
    for key in [
        "settings-git-card",
        "settings-git-branch",
        "settings-git-dirty",
        "settings-git-msg-input",
        "settings-git-commit-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} in git card");
    }
    assert!(rt.find("settings-git-sync-btn").is_none());
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    rt.update(|_app, tx| {
        tx.scroll_to_instant_f64("settings-panel", 0.0, 480.0);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    fill_input(&mut rt, "settings-git-msg-input", "UI snapshot");
    rt.click("settings-git-commit-btn");
    pump_until(&mut rt, |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.git.busy
                && modal
                    .git
                    .status
                    .as_ref()
                    .is_some_and(|status| !status.recent_commits.is_empty())
        })
    });
    rt.frame(1.0 / 60.0);
    let modal = rt.state.settings_modal.as_ref().unwrap();
    assert_eq!(
        modal.git.status.as_ref().unwrap().recent_commits[0].message,
        "UI snapshot"
    );
    assert!(
        modal
            .git
            .message
            .as_deref()
            .is_some_and(|message| message.contains("Committed"))
    );
    assert!(rt.find("settings-git-commit-0").is_some());
    assert!(rt.find("settings-git-message").is_some());
    assert_eq!(
        run_git(tmp.path(), &["log", "-1", "--format=%s"]),
        "UI snapshot"
    );
    let tracked = run_git(tmp.path(), &["ls-files"]);
    assert!(
        tracked.lines().any(|line| line == "Welcome.md"),
        "{tracked}"
    );
    assert!(
        !tracked.lines().any(|line| line.contains("local.token")),
        "{tracked}"
    );
    assert!(
        !tracked.lines().any(|line| line.contains("index.db")),
        "{tracked}"
    );
    assert!(rt.overflow_warnings().is_empty());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    let remote = TempDir::new().unwrap();
    run_git(remote.path(), &["init", "--bare", "--initial-branch=main"]);
    run_git(
        tmp.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    rt.click("settings-tab-vault");
    pump_until(&mut rt, |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.git.busy
                && modal
                    .git
                    .status
                    .as_ref()
                    .is_some_and(|status| status.remote.as_deref() == Some("origin"))
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-git-sync-btn").is_some());
    rt.click("settings-git-sync-btn");
    pump_until(&mut rt, |app| {
        app.settings_modal.as_ref().is_some_and(|modal| {
            !modal.git.busy
                && modal
                    .git
                    .message
                    .as_deref()
                    .is_some_and(|message| message.contains("pushed"))
        })
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-git-sync-btn").is_some());
    assert!(rt.find("settings-git-message").is_some());

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.set_theme(mode);
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflows in git card ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "key warnings in git card ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
            assert!(rt.find("settings-git-card").is_some());
            assert!(rt.find("settings-git-commit-0").is_some());
        }
    }
}

#[test]
fn editor_markdown_prefix_and_slash_commands_preserve_focus() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    rt.enable_key_warnings();

    let path = PagePath::new("List Focus.md").unwrap();
    let create_path = path.clone();
    rt.update(move |app, _tx| {
        app.create_page(create_path, Some("List Focus".into()), Some(String::new()));
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "List Focus.md")
    });
    rt.frame(1.0 / 60.0);

    // 1. Live Markdown prefixes: `- `, `1. `, `# `, `- [ ] `, `> `, ```` ``` ````, `---`
    let cases: &[(&str, &str)] = &[
        ("- ", "bullet item"),
        ("1. ", "numbered item"),
        ("# ", "heading item"),
        ("- [ ] ", "todo item"),
        ("> ", "quoted item"),
        ("```", "let x = 1;"),
        ("---", "after divider"),
    ];
    for &(prefix, follow_up) in cases {
        let idx = rt.state.doc.as_ref().unwrap().blocks.len() - 1;
        let block_id = rt.state.doc.as_ref().unwrap().blocks[idx].id.clone();
        let block_key = EditorDoc::block_key(&block_id);
        rt.click(&block_key);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some(block_key.as_str()) && e.focused),
            "block should be focused before typing prefix {prefix:?}"
        );

        type_text(&mut rt, prefix);
        rt.frame(1.0 / 60.0);

        let focused_idx = rt.state.doc.as_ref().unwrap().focused_block;
        let expected_id = rt.state.doc.as_ref().unwrap().blocks[focused_idx]
            .id
            .clone();
        let expected_key = EditorDoc::block_key(&expected_id);
        let focused_el = rt.elements().into_iter().find(|e| e.focused);
        assert!(
            focused_el
                .as_ref()
                .is_some_and(|e| e.key.as_deref() == Some(expected_key.as_str())),
            "focus lost after typing prefix {prefix:?}: expected {expected_key:?}, got {:?}",
            focused_el.map(|e| e.key)
        );
        assert!(
            rt.state.doc.as_ref().unwrap().blocks[focused_idx]
                .edit
                .focused,
            "TextEdit::focused should remain true after prefix {prefix:?}"
        );

        type_text(&mut rt, follow_up);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.doc.as_ref().unwrap().blocks[focused_idx].edit.text,
            follow_up,
            "typing after prefix {prefix:?} should land in the converted block"
        );

        // Press Enter twice (or once on code/paragraph) to get a fresh empty Paragraph for the next case.
        rt.update(|app, tx| {
            if let Some(doc) = app.doc.as_mut() {
                let new_id = doc.fresh_block_id();
                let next_idx = doc.blocks.len();
                doc.blocks.push(rain_app::editor::model::EditorBlock {
                    id: new_id.clone(),
                    indent: 0,
                    kind: EditorBlockKind::Paragraph,
                    edit: rune::TextEdit::new("").rich(),
                });
                doc.focused_block = next_idx;
                tx.focus(EditorDoc::block_key(&new_id), false);
            }
        });
        rt.frame(1.0 / 60.0);
    }

    // 2. Slash menu `/list` + Enter keeps focus in the converted Bullet block.
    let idx = rt.state.doc.as_ref().unwrap().blocks.len() - 1;
    let block_id = rt.state.doc.as_ref().unwrap().blocks[idx].id.clone();
    let block_key = EditorDoc::block_key(&block_id);
    rt.click(&block_key);
    rt.frame(1.0 / 60.0);
    type_text(&mut rt, "/list");
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let focused_el = rt.elements().into_iter().find(|e| e.focused);
    assert!(
        focused_el
            .as_ref()
            .is_some_and(|e| e.key.as_deref() == Some(block_key.as_str())),
        "focus lost after /list + Enter: expected {block_key:?}, got {:?}",
        focused_el.map(|e| e.key)
    );
    type_text(&mut rt, "from slash menu");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[idx].edit.text,
        "from slash menu"
    );

    // 3. Backspace on empty bullet downgrades to paragraph without losing focus,
    // and mouse-clicking a slash command item keeps focus in the converted block.
    rt.update(|app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            let b = &mut doc.blocks[idx];
            b.edit.replace_text("");
        }
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Backspace,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.doc.as_ref().unwrap().blocks[idx].kind,
        EditorBlockKind::Paragraph
    ));
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(block_key.as_str()) && e.focused),
        "focus lost after Backspace downgrade to Paragraph"
    );

    type_text(&mut rt, "/to");
    rt.frame(1.0 / 60.0);
    rt.click("slash-item-Todo");
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.doc.as_ref().unwrap().blocks[idx].kind,
        EditorBlockKind::Todo { checked: false }
    ));
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(block_key.as_str()) && e.focused),
        "focus lost after clicking slash-item-Todo"
    );
    type_text(&mut rt, "clicked todo");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.doc.as_ref().unwrap().blocks[idx].edit.text,
        "clicked todo"
    );

    assert!(
        rt.key_warnings().unwrap_or(&[]).is_empty(),
        "key warnings during block conversion: {:?}",
        rt.key_warnings()
    );
}

#[test]
fn mermaid_diagrams_render_edit_save_split_and_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, client) = make_runtime(&tmp);
    rt.enable_key_warnings();
    std::thread::sleep(Duration::from_millis(150));

    let page = PagePath::new("Mermaid Showcase.md").unwrap();
    let markdown = "\u{60}\u{60}\u{60}mermaid\nflowchart TD\n  A[Start] --> B{Ready?}\n  B -->|Yes| C([Ship it])\n  B -->|No| D((Iterate))\n  subgraph Core\n    A --> D\n  end\n\u{60}\u{60}\u{60}\n\n\u{60}\u{60}\u{60}mermaid\nsequenceDiagram\n  participant A as Alice\n  actor B as Bob\n  A->>B: Hello Bob\n  B-->>A: Hi Alice\n  Note right of A: Remember this\n\u{60}\u{60}\u{60}\n\n\u{60}\u{60}\u{60}mermaid\nstateDiagram-v2\n  [*] --> Idle\n  Idle --> Done : Finish\n  Done --> [*]\n\u{60}\u{60}\u{60}\n\n\u{60}\u{60}\u{60}mermaid\npie showData\n  title Pets\n  \"Dogs\" : 42\n  \"Cats\" : 30\n\u{60}\u{60}\u{60}\n\n\u{60}\u{60}\u{60}mermaid\nflowchart TD\n  A -->\n\u{60}\u{60}\u{60}\n";
    rt.state
        .rt
        .block_on(client.update_page_markdown(&page, markdown, None))
        .unwrap();
    rt.update(|app, _tx| app.open_page("Mermaid Showcase.md"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path == page && !doc.save_in_flight && doc.blocks.len() >= 5)
    });
    rt.frame(1.0 / 60.0);

    let mermaid_ids: Vec<String> = rt
        .state
        .doc
        .as_ref()
        .unwrap()
        .blocks
        .iter()
        .filter_map(|block| match &block.kind {
            EditorBlockKind::Code { language } if language.as_deref() == Some("mermaid") => {
                Some(block.id.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(mermaid_ids.len(), 5, "expected 5 mermaid blocks");
    for id in &mermaid_ids[..4] {
        assert!(
            rt.find(&format!("mermaid-diagram-{id}")).is_some(),
            "mermaid diagram card missing for {id}"
        );
        assert!(
            rt.find(&format!("mermaid-header-{id}")).is_some(),
            "mermaid header missing for {id}"
        );
        assert!(
            rt.find(&format!("mermaid-edit-toggle-{id}")).is_some(),
            "mermaid edit toggle missing for {id}"
        );
        assert!(
            rt.find(&format!("code-copy-btn-{id}")).is_some(),
            "mermaid copy button missing for {id}"
        );
        assert!(
            rt.find(&format!("mermaid-diagram-{id}-stage-canvas"))
                .is_some(),
            "mermaid vector canvas missing for {id}"
        );
    }
    let bad_id = &mermaid_ids[4];
    assert!(rt.find(&format!("mermaid-error-{bad_id}")).is_some());
    assert!(rt.find(&format!("mermaid-edit-source-{bad_id}")).is_some());
    assert!(rt.find(&format!("mermaid-raw-{bad_id}")).is_some());
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    for expected in [
        "Ready?",
        "Ship it",
        "Iterate",
        "Core",
        "Alice",
        "Bob",
        "Hello Bob",
        "Remember this",
        "Idle",
        "Finish",
        "Dogs",
    ] {
        assert!(
            texts.iter().any(|text| text.contains(expected)),
            "rendered diagram text missing {expected:?}: {texts:?}"
        );
    }

    // All four theme presets in Light and Dark render without overflow or key warnings.
    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "mermaid overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "mermaid key warnings ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);

    // Clicking Edit opens the source editor with a live preview below it.
    let edit_id = mermaid_ids[0].clone();
    rt.click(&format!("mermaid-edit-toggle-{edit_id}"));
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .mermaid_edit_blocks
            .contains(&edit_id)
    );
    assert!(rt.find(&EditorDoc::block_key(&edit_id)).is_some());
    assert!(rt.find(&format!("mermaid-diagram-{edit_id}")).is_some());

    // Editing the source updates the preview live.
    let update_id = edit_id.clone();
    rt.update(move |app, _tx| {
        if let Some(doc) = app.doc.as_mut() {
            if let Some(block) = doc.blocks.iter_mut().find(|b| b.id == update_id) {
                block.edit.replace_text(
                    "flowchart TD\n  A[Start] --> B{Launch?}\n  B -->|Go| C[Done]".to_owned(),
                );
            }
            doc.mark_dirty();
        }
    });
    rt.frame(1.0 / 60.0);
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(
        texts.iter().any(|text| text.contains("Launch?")),
        "live preview did not update: {texts:?}"
    );
    assert!(texts.iter().any(|text| text.contains("Done")));

    // Saving keeps plain GFM ```mermaid fences on disk.
    rt.update(|app, _tx| app.flush_save(false));
    pump_until(&mut rt, |app| {
        app.doc
            .as_ref()
            .is_some_and(|doc| !doc.dirty && !doc.save_in_flight)
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let disk = fs::read_to_string(tmp.path().join("Mermaid Showcase.md")).unwrap_or_default();
        if disk.contains("B{Launch?}") {
            assert_eq!(
                disk.matches("```mermaid").count(),
                5,
                "plain GFM mermaid fences not preserved: {disk}"
            );
            assert!(disk.contains("sequenceDiagram"));
            assert!(disk.contains("stateDiagram-v2"));
            assert!(disk.contains("pie showData"));
            assert!(!disk.contains("<!--"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "mermaid edit did not save: {disk}"
        );
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(20));
    }

    // Done closes the source editor cleanly.
    rt.click(&format!("mermaid-edit-toggle-{edit_id}"));
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .doc
            .as_ref()
            .unwrap()
            .mermaid_edit_blocks
            .contains(&edit_id)
    );
    assert!(rt.find(&EditorDoc::block_key(&edit_id)).is_none());
    assert!(rt.find(&format!("mermaid-diagram-{edit_id}")).is_some());
    assert!(rt.key_warnings().unwrap_or(&[]).is_empty());

    // /mermaid inserts a valid starter diagram and opens it in edit mode with focus kept.
    let slash_path = PagePath::new("Mermaid Slash.md").unwrap();
    let slash_create = slash_path.clone();
    rt.update(move |app, _tx| {
        app.create_page(
            slash_create,
            Some("Mermaid Slash".into()),
            Some(String::new()),
        );
    });
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Mermaid Slash.md")
    });
    rt.frame(1.0 / 60.0);
    let para_id = rt.state.doc.as_ref().unwrap().blocks[0].id.clone();
    let para_key = EditorDoc::block_key(&para_id);
    rt.update(move |_app, tx| {
        tx.focus(para_key, false);
    });
    rt.frame(1.0 / 60.0);
    type_text(&mut rt, "/mermaid");
    assert!(
        rt.state
            .doc
            .as_ref()
            .and_then(|doc| doc.slash_menu.as_ref())
            .is_some_and(|menu| menu.query == "mermaid")
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let slash_block = rt
        .state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.iter().find(|b| b.id == para_id))
        .expect("mermaid block inserted");
    assert!(matches!(
        &slash_block.kind,
        EditorBlockKind::Code { language: Some(lang) } if lang == "mermaid"
    ));
    assert!(slash_block.edit.text.contains("A[Start] --> B{Ready?}"));
    assert!(
        rt.state
            .doc
            .as_ref()
            .unwrap()
            .mermaid_edit_blocks
            .contains(&para_id)
    );
    assert!(rt.find(&format!("mermaid-diagram-{para_id}")).is_some());
    assert!(rt.find(&format!("mermaid-error-{para_id}")).is_none());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(&EditorDoc::block_key(&para_id)) && e.focused),
        "focus not preserved after /mermaid slash command"
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(&EditorDoc::block_key(&para_id)) && e.focused),
        "mermaid source input not focused after /mermaid"
    );

    // Split View renders Mermaid diagrams in the reading pane.
    let split_page = page.clone();
    rt.update(move |app, _tx| app.open_in_split(TabTarget::Page(split_page)));
    pump_until(&mut rt, |app| {
        matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    });
    rt.frame(1.0 / 60.0);
    for index in 0..4 {
        assert!(
            rt.find(&format!("split-mermaid-{index}")).is_some(),
            "split view mermaid diagram {index} missing"
        );
        assert!(
            rt.find(&format!("split-mermaid-{index}-stage-canvas"))
                .is_some(),
            "split view mermaid canvas {index} missing"
        );
    }
    assert!(rt.find("split-mermaid-4").is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("MERMAID")),
        "editor mermaid badge missing"
    );

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            rt.update(move |app, _tx| {
                app.set_theme_preset(preset);
                app.settings.theme = mode;
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.overflow_warnings().is_empty(),
                "mermaid split overflows ({preset:?}, {mode:?}): {:?}",
                rt.overflow_warnings()
            );
            assert!(
                rt.key_warnings().unwrap_or(&[]).is_empty(),
                "mermaid split key warnings ({preset:?}, {mode:?}): {:?}",
                rt.key_warnings()
            );
        }
    }
    rt.update(|app, _tx| {
        app.set_theme_preset(ThemePreset::Atelier);
        app.settings.theme = ThemeMode::Light;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.overflow_warnings().is_empty());
}

#[test]
fn prose_typography_settings_persist_and_render_across_fonts_sizes_and_themes() {
    let tmp = TempDir::new().unwrap();
    let (mut rt, _client) = make_runtime(&tmp);
    let settings_path = tmp.path().join(".rain/settings.json");
    rt.enable_key_warnings();

    // Settings -> Appearance exposes Reading Typography controls and persists atomically.
    send_cmd_comma(&mut rt);
    pump_until(&mut rt, |app| {
        app.settings_modal
            .as_ref()
            .is_some_and(|modal| !modal.loading_prefs)
    });
    rt.click("settings-tab-appearance");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-typography-card").is_some());
    for key in [
        "settings-prose-font-sans",
        "settings-prose-font-serif",
        "settings-prose-size-compact",
        "settings-prose-size-comfortable",
        "settings-prose-size-large",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} in Appearance tab");
    }
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflows in Settings Appearance typography card: {:?}",
        rt.overflow_warnings()
    );

    rt.click("settings-prose-font-serif");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.settings.prose_font, ProseFont::Serif);
    rt.click("settings-prose-size-large");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.settings.prose_size, ProseSize::Large);
    rt.state.flush_persistence();
    let saved = AppSettings::load(&settings_path).unwrap();
    assert_eq!(saved.prose_font, ProseFont::Serif);
    assert_eq!(saved.prose_size, ProseSize::Large);

    for &font in ProseFont::ALL {
        rt.click(&format!("settings-prose-font-{}", font.as_str()));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.prose_font, font);
    }
    for &size in ProseSize::ALL {
        rt.click(&format!("settings-prose-size-{}", size.as_str()));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.settings.prose_size, size);
    }
    rt.state.flush_persistence();
    let saved = AppSettings::load(&settings_path).unwrap();
    assert_eq!(saved.prose_font, ProseFont::Serif);
    assert_eq!(saved.prose_size, ProseSize::Large);

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.settings_modal.is_none());

    // Seed a multi-section Page exercising every editorial block kind.
    let client = rt.state.client.clone();
    let markdown = "# Chapter One\n\nFirst paragraph with **bold** and *italic* text that is deliberately long enough to wrap across several lines inside the editorial measure so the reading line height and vertical rhythm are exercised.\n\nSecond paragraph with a [[Welcome]] link to verify inline link layout.\n\n## Section Two\n\n### Deep Dive\n\n#### Details\n\n- First bullet\n  - Nested bullet\n- Second bullet\n\n1. First step\n2. Second step\n\n- [ ] Open task\n- [x] Done task\n\n> A quoted paragraph that should render italic with generous padding.\n\n> [!tip] Fast workflow\n\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n";
    rt.state.rt.block_on(async move {
        client
            .create_page(
                &PagePath::new("Typography.md").unwrap(),
                Some("Editorial Typography"),
                Some(markdown),
            )
            .await
            .unwrap();
    });
    rt.update(|app, _tx| app.open_page("Typography.md"));
    pump_until(&mut rt, |app| {
        app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|doc| doc.path.as_str() == "Typography.md" && doc.blocks.len() >= 10)
    });
    rt.frame(1.0 / 60.0);

    // Open the same Page in Split View so Editor and Split reading pane render together.
    let page = PagePath::new("Typography.md").unwrap();
    let split_page = page.clone();
    rt.update(move |app, _tx| {
        app.open_in_split(TabTarget::Page(split_page));
    });
    pump_until(&mut rt, |app| {
        app.split_pane.open
            && app.split_pane.target == Some(TabTarget::Page(page.clone()))
            && matches!(app.split_pane.content, Some(SplitContent::Page(_)))
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("editor-column").is_some());
    assert!(rt.find("split-pane-page").is_some());

    for &preset in ThemePreset::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            for &font in ProseFont::ALL {
                for &size in ProseSize::ALL {
                    rt.update(move |app, _tx| {
                        app.settings.theme_preset = preset;
                        app.settings.theme = mode;
                        app.settings.prose_font = font;
                        app.settings.prose_size = size;
                        app.sidebar_open = true;
                        app.backlinks_open = false;
                        app.active_view = ActiveView::Editor;
                    });
                    rt.frame(1.0 / 60.0);
                    rt.frame(1.0 / 60.0);
                    assert!(
                        rt.find("editor-column").is_some() && rt.find("split-pane-page").is_some(),
                        "Editor or Split pane missing ({font:?}, {size:?}, {preset:?}, {mode:?})"
                    );
                    assert!(
                        rt.overflow_warnings().is_empty(),
                        "overflows in prose views ({font:?}, {size:?}, {preset:?}, {mode:?}): {:?}",
                        rt.overflow_warnings()
                    );
                    assert!(
                        rt.key_warnings().unwrap_or(&[]).is_empty(),
                        "key warnings in prose views ({font:?}, {size:?}, {preset:?}, {mode:?}): {:?}",
                        rt.key_warnings()
                    );
                }
            }
        }
    }
}
