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

    // Welcome.md is open by default and linked by Inbox.md and Rain Guide.md.
    rt.update(|app, _tx| {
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
