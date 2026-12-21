use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::ui::palette::{self, PaletteEntry};
use rain_client::{ClientError, RainClient};
use rain_core::{AppSettings, ConnectionMode, PagePath, TodoFilter};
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
    let app_state = RainApp::from_existing_client(
        tokio_rt,
        client.clone(),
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
    (rt, client)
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
