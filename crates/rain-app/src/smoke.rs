//! End-to-end headless Rune UI smoke suite (`rain-app --smoke`).
//!
//! Spawns a real ephemeral [`RainServer`] over a seeded temporary vault, drives the
//! production [`RainApp`] through `rune::Runtime`, verifies zero layout overflow
//! warnings at every step, and exercises all 7 core desktop workflows.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::{ClientError, RainClient};
use rain_core::{AppSettings, BlockKind, ConnectionMode, PagePath, TodoFilter};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Chrome, Env, Key, KeyEvent, Mods, Runtime, TextEdit};
use tempfile::TempDir;
use tokio::runtime::Builder;

use crate::app::{ActiveView, ConnectionInfo, RainApp, app_spec, titlebar_for_state};
use crate::editor::model::{EditorBlockKind, SlashCommand};
use crate::editor::ops::{
    apply_slash_command, apply_wikilink_selection, backspace_at_start, check_live_prefix,
    indent_block, split_block_on_enter, sync_slash_menu, sync_wikilink_menu,
};
use crate::ui::palette;

const WINDOW_SIZE: (f32, f32) = (1280.0, 820.0);
const TIMEOUT: Duration = Duration::from_secs(4);

/// Runs all 7 end-to-end headless Rune smoke scenarios against an ephemeral `RainServer`.
pub fn run_smoke_suite() -> Result<(), String> {
    let tmp = TempDir::new().map_err(|e| format!("failed to create temp vault: {e}"))?;
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build tokio runtime: {e}"))?,
    );

    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = true;
    cfg.enable_watcher = true;

    let handle = tokio_rt
        .block_on(RainServer::start(cfg))
        .map_err(|e| format!("failed to start ephemeral rain-server: {e}"))?;
    let server_url = handle.base_url().to_owned();
    let local_token = handle.local_token().to_owned();
    let client = RainClient::new(&server_url, &local_token);
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: server_url.clone(),
        ws_connected: false,
        embedded_server: Some(handle),
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client.clone(),
        conn,
        AppSettings::default(),
        settings_path,
    )
    .map_err(|e| format!("failed to initialize RainApp: {e}"))?;

    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(crate::app::app_titlebar())
        .headless_runtime(WINDOW_SIZE, Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);

    // Give the WebSocket event forwarder a brief window to complete its handshake.
    std::thread::sleep(Duration::from_millis(120));

    // Scenario 1: Seeded vault loads, sidebar renders pages, zero overflow warnings.
    scenario_1_seeded_vault(&rt)?;

    // Toggle sidebar closed via Cmd+\ and verify traffic lights stay clear, then restore.
    send_cmd(&mut rt, '\\', false);
    if rt.state.sidebar_open {
        return Err("scenario 1: expected Cmd+\\ to collapse sidebar".into());
    }
    assert_no_overflows(&rt, "scenario 1 (sidebar collapsed)")?;
    send_cmd(&mut rt, '\\', false);
    if !rt.state.sidebar_open {
        return Err("scenario 1: expected Cmd+\\ to reopen sidebar".into());
    }

    // Scenario 2: Create page, live Markdown prefixes, Enter split, Backspace downgrade & merge,
    // Tab indent, `/` slash menu, save, and verify `.md` on disk.
    scenario_2_block_editing(&mut rt, tmp.path())?;

    // Scenario 3: Insert `[[wikilink]]`, navigate to target, verify Backlinks panel.
    scenario_3_wikilink_and_backlinks(&mut rt, tmp.path())?;

    // Scenario 4: Aggregated Todos view, toggle checkbox, verify disk + FTS/todo index.
    scenario_4_aggregated_todos(&mut rt, tmp.path(), &tokio_rt, &client)?;

    // Scenario 5: Cmd+K Quick Switcher, FTS5 search, jump to matched page.
    scenario_5_quick_switcher(&mut rt)?;

    // Scenario 6: Connect Device QR modal, pair a second client, verify access, revoke.
    scenario_6_device_pairing(&mut rt, &tokio_rt)?;

    // Scenario 7: External mutation while RainApp is open reloads live over WebSocket.
    scenario_7_live_websocket_reload(&mut rt, &tokio_rt, &client)?;

    // Cleanly shut down the embedded server if still held.
    let maybe_server = rt.state.connection.embedded_server.take();
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    if let Some(server) = maybe_server {
        tokio_rt.block_on(server.shutdown());
    }

    Ok(())
}

fn scenario_1_seeded_vault(rt: &Runtime<RainApp>) -> Result<(), String> {
    let names: Vec<&str> = rt.state.pages.iter().map(|p| p.path.as_str()).collect();
    for expected in ["Welcome.md", "Inbox.md", "Rain Guide.md"] {
        if !names.contains(&expected) {
            return Err(format!(
                "scenario 1: missing seeded page {expected}; got {names:?}"
            ));
        }
    }
    if !rt.state.sidebar_open {
        return Err("scenario 1: expected sidebar open by default".into());
    }
    if rt.state.active_view != ActiveView::Home {
        return Err(format!(
            "scenario 1: expected ActiveView::Home on boot, got {:?}",
            rt.state.active_view
        ));
    }
    assert_no_overflows(rt, "scenario 1 (seeded vault)")
}

fn scenario_2_block_editing(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    // Create page via Cmd+N.
    send_cmd(rt, 'n', false);
    pump_until(rt, "scenario 2: create Untitled 1.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Untitled 1.md")
    })?;

    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc loaded");
        doc.title_edit.replace_text("Smoke Notes");

        // Heading live prefix: `# `
        doc.blocks[0].edit = TextEdit::new("# Overview").rich();
        check_live_prefix(doc, 0);
        let b0 = &doc.blocks[0];
        assert!(
            matches!(b0.kind, EditorBlockKind::Heading { level: 1 }) && b0.edit.text == "Overview",
            "expected H1 Overview"
        );
        move_caret_to_end(&mut doc.blocks[0].edit);

        // Enter split -> block 1 paragraph
        let idx1 = split_block_on_enter(doc, 0);
        doc.blocks[idx1].edit = TextEdit::new("- [ ] First task").rich();
        check_live_prefix(doc, idx1);
        assert!(matches!(
            doc.blocks[idx1].kind,
            EditorBlockKind::Todo { checked: false }
        ));
        move_caret_to_end(&mut doc.blocks[idx1].edit);

        // Enter split -> empty todo -> Backspace downgrades to paragraph
        let idx2 = split_block_on_enter(doc, idx1);
        doc.blocks[idx2].edit.anchor = 0;
        doc.blocks[idx2].edit.focus = 0;
        backspace_at_start(doc, idx2);
        assert!(matches!(doc.blocks[idx2].kind, EditorBlockKind::Paragraph));

        // Bullet live prefix + Tab indent
        doc.blocks[idx2].edit = TextEdit::new("- Bullet item").rich();
        check_live_prefix(doc, idx2);
        assert!(matches!(doc.blocks[idx2].kind, EditorBlockKind::Bullet));
        let indented = indent_block(doc, idx2, 1);
        assert!(indented && doc.blocks[idx2].indent == 1);
        move_caret_to_end(&mut doc.blocks[idx2].edit);

        // Enter split -> empty bullet -> outdent -> downgrade -> paragraph for `/` slash menu
        let idx3 = split_block_on_enter(doc, idx2);
        doc.blocks[idx3].indent = 0;
        doc.blocks[idx3].kind = EditorBlockKind::Paragraph;
        doc.blocks[idx3].edit = TextEdit::new("/quo").rich();
        sync_slash_menu(doc, idx3);
        let applied = apply_slash_command(doc, SlashCommand::Quote);
        assert!(applied && matches!(doc.blocks[idx3].kind, EditorBlockKind::Quote));
        doc.blocks[idx3].edit = TextEdit::new("Quoted wisdom").rich();
        move_caret_to_end(&mut doc.blocks[idx3].edit);

        // Enter split + Backspace merge check across two paragraphs
        let idx4 = split_block_on_enter(doc, idx3);
        doc.blocks[idx4].edit = TextEdit::new("Alpha ").rich();
        move_caret_to_end(&mut doc.blocks[idx4].edit);
        let idx5 = split_block_on_enter(doc, idx4);
        doc.blocks[idx5].edit = TextEdit::new("Beta").rich();
        doc.blocks[idx5].edit.anchor = 0;
        doc.blocks[idx5].edit.focus = 0;
        let merged = backspace_at_start(doc, idx5);
        assert_eq!(merged, Some(idx4));
        assert_eq!(doc.blocks[idx4].edit.text, "Alpha Beta");
        doc.mark_dirty();
    });

    // Save via Cmd+S.
    send_cmd(rt, 's', false);
    pump_until(rt, "scenario 2: save completes", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| !d.dirty && !d.save_in_flight && d.rev.0 >= 2)
    })?;

    let disk = fs::read_to_string(vault.join("Untitled 1.md"))
        .map_err(|e| format!("scenario 2: failed to read saved markdown: {e}"))?;
    for expected in [
        "# Overview",
        "- [ ] First task",
        "  - Bullet item",
        "> Quoted wisdom",
        "Alpha Beta",
    ] {
        if !disk.contains(expected) {
            return Err(format!(
                "scenario 2: expected {expected:?} in saved markdown:\n{disk}"
            ));
        }
    }
    if disk.contains("<!--") {
        return Err(format!(
            "scenario 2: saved markdown must not contain HTML comments:\n{disk}"
        ));
    }

    assert_no_overflows(rt, "scenario 2 (block editing)")
}

fn scenario_3_wikilink_and_backlinks(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
) -> Result<(), String> {
    let rev_before = rt
        .state
        .doc
        .as_ref()
        .ok_or_else(|| "scenario 3: missing doc".to_owned())?
        .rev;
    rt.update(|app, _tx| {
        let doc = app.doc.as_mut().expect("doc loaded");
        let last = doc.blocks.len() - 1;
        let next_idx = split_block_on_enter(doc, last);
        doc.blocks[next_idx].kind = EditorBlockKind::Paragraph;
        doc.blocks[next_idx].indent = 0;
        doc.blocks[next_idx].edit = TextEdit::new("See [[Rain").rich();
        let end = doc.blocks[next_idx].edit.text.len();
        doc.blocks[next_idx].edit.anchor = end;
        doc.blocks[next_idx].edit.focus = end;
        sync_wikilink_menu(doc, next_idx);
        let ok = apply_wikilink_selection(doc, "Rain Guide");
        assert!(ok, "wikilink selection should apply");
    });

    send_cmd(rt, 's', false);
    pump_until(rt, "scenario 3: save wikilink", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| !d.dirty && !d.save_in_flight && d.rev > rev_before)
    })
    .map_err(|e| {
        let d = rt.state.doc.as_ref();
        format!(
            "{e} (rev_before={}, rev_now={:?}, dirty={:?}, in_flight={:?}, conflict={:?}, notice={:?}, blocks={:?})",
            rev_before.0,
            d.map(|x| x.rev.0),
            d.map(|x| x.dirty),
            d.map(|x| x.save_in_flight),
            d.and_then(|x| x.conflict.as_ref().map(|c| c.current_rev.0)),
            rt.state.status_notice,
            d.map(|x| x.to_core_blocks()),
        )
    })?;

    let disk = fs::read_to_string(vault.join("Untitled 1.md"))
        .map_err(|e| format!("scenario 3: read markdown failed: {e}"))?;
    if !disk.contains("[[Rain Guide]]") {
        let d = rt.state.doc.as_ref();
        return Err(format!(
            "scenario 3: expected [[Rain Guide]] on disk (rev_before={}, rev_after={:?}, dirty={:?}, in_flight={:?}, blocks={:?}):\n{disk}",
            rev_before.0,
            d.map(|x| x.rev.0),
            d.map(|x| x.dirty),
            d.map(|x| x.save_in_flight),
            d.map(|x| x.to_core_blocks()),
        ));
    }

    // Navigate to target page and toggle Backlinks panel via Cmd+Shift+B.
    rt.update(|app, _tx| {
        app.open_page("Rain Guide.md");
    });
    pump_until(rt, "scenario 3: open Rain Guide.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Rain Guide.md")
    })?;

    send_cmd(rt, 'b', true);
    pump_until(rt, "scenario 3: backlinks loaded", |app| {
        app.backlinks_open
            && app.backlinks.for_path.as_ref().map(PagePath::as_str) == Some("Rain Guide.md")
            && app
                .backlinks
                .backlinks
                .iter()
                .any(|b| b.source_path.as_str() == "Untitled 1.md")
    })?;

    assert_no_overflows(rt, "scenario 3 (wikilink & backlinks)")
}

fn scenario_4_aggregated_todos(
    rt: &mut Runtime<RainApp>,
    vault: &std::path::Path,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    let open_before = rt.state.open_todo_count();

    // Open Aggregated Todos view via Cmd+2.
    send_cmd(rt, '2', false);
    pump_until(rt, "scenario 4: todos loaded", |app| {
        app.active_view == ActiveView::Todos
            && app.todos.items.iter().any(|t| t.text == "First task")
    })?;
    assert_no_overflows(rt, "scenario 4 (todos view open)")?;

    let target = rt
        .state
        .todos
        .items
        .iter()
        .find(|t| t.text == "First task")
        .cloned()
        .ok_or_else(|| "scenario 4: missing 'First task' in todos".to_owned())?;

    rt.update(move |app, _tx| {
        app.toggle_aggregated_todo(target.page_path, target.block_index, true);
    });
    pump_until(rt, "scenario 4: sidebar badge decremented", |app| {
        app.open_todo_count() == open_before.saturating_sub(1)
    })?;

    let disk = fs::read_to_string(vault.join("Untitled 1.md"))
        .map_err(|e| format!("scenario 4: failed to read Untitled 1.md: {e}"))?;
    if !disk.contains("- [x] First task") {
        return Err(format!(
            "scenario 4: expected '- [x] First task' on disk:\n{disk}"
        ));
    }

    let done_todos = tokio_rt
        .block_on(client.list_todos(TodoFilter::Done, None))
        .map_err(|e| format!("scenario 4: list_todos failed: {e}"))?;
    if !done_todos.iter().any(|t| t.text == "First task") {
        return Err("scenario 4: index did not report 'First task' as done".into());
    }

    assert_no_overflows(rt, "scenario 4 (todos toggled)")
}

fn scenario_5_quick_switcher(rt: &mut Runtime<RainApp>) -> Result<(), String> {
    // Open Cmd+K quick switcher.
    send_cmd(rt, 'k', false);
    pump_until(rt, "scenario 5: palette opened", |app| app.palette_open)?;

    rt.update(|app, _tx| {
        app.palette.query.replace_text("Quoted wisdom");
        app.refresh_palette_search();
    });
    pump_until(rt, "scenario 5: FTS5 hit found", |app| {
        app.palette.hits.iter().any(
            |h| matches!(h, rain_core::SearchHit::Page(h) if h.path.as_str() == "Untitled 1.md"),
        )
    })?;
    assert_no_overflows(rt, "scenario 5 (palette open)")?;

    rt.update(|app, _tx| {
        let hit_idx = palette::build_entries(app)
            .iter()
            .position(|e| {
                matches!(
                    e,
                    palette::PaletteEntry::Hit(rain_core::SearchHit::Page(h))
                        if h.path.as_str() == "Untitled 1.md"
                )
            })
            .unwrap_or(0);
        app.palette.selected = hit_idx;
        let ok = palette::execute_selected(app);
        assert!(ok, "execute_selected should open matched page");
    });

    pump_until(rt, "scenario 5: jumped to Untitled 1.md", |app| {
        !app.palette_open
            && app.active_view == ActiveView::Editor
            && app
                .doc
                .as_ref()
                .is_some_and(|d| d.path.as_str() == "Untitled 1.md")
    })?;

    assert_no_overflows(rt, "scenario 5 (after palette jump)")
}

fn scenario_6_device_pairing(
    rt: &mut Runtime<RainApp>,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
) -> Result<(), String> {
    // Open Connect Device modal via Cmd+Shift+P.
    send_cmd(rt, 'p', true);
    pump_until(rt, "scenario 6: pair modal ready", |app| {
        app.pair_modal_open && app.pair_modal.active_pair.is_some()
    })?;

    let pair = rt
        .state
        .pair_modal
        .active_pair
        .as_ref()
        .ok_or_else(|| "scenario 6: missing active pairing session".to_owned())?
        .clone();
    if pair.qr_modules.is_empty() {
        return Err("scenario 6: expected non-empty QR matrix".into());
    }
    if !pair.uri.starts_with("rain://pair?") {
        return Err(format!("scenario 6: unexpected pairing URI: {}", pair.uri));
    }
    assert_no_overflows(rt, "scenario 6 (pair modal with QR)")?;

    // Claim pairing with a second RainClient.
    let (paired, claim_info) = tokio_rt
        .block_on(RainClient::pair_claim(&pair.uri, "Smoke Companion"))
        .map_err(|e| format!("scenario 6: pair_claim failed: {e}"))?;
    let paired_pages = tokio_rt
        .block_on(paired.list_pages(None))
        .map_err(|e| format!("scenario 6: paired list_pages failed: {e}"))?;
    if paired_pages.len() < 3 {
        return Err(format!(
            "scenario 6: expected >=3 pages via paired client, got {}",
            paired_pages.len()
        ));
    }

    // Refresh device list, revoke paired device, confirm immediate rejection.
    rt.update(|app, _tx| {
        app.refresh_devices();
    });
    let dev_id = claim_info.device_id.clone();
    pump_until(rt, "scenario 6: paired device listed", |app| {
        app.pair_modal.devices.iter().any(|d| d.id == dev_id)
    })?;

    let revoke_id = claim_info.device_id.clone();
    rt.update(move |app, _tx| {
        app.revoke_paired_device(&revoke_id);
    });
    let check_id = claim_info.device_id;
    pump_until(rt, "scenario 6: device revoked", |app| {
        app.pair_modal
            .devices
            .iter()
            .any(|d| d.id == check_id && d.revoked)
    })?;

    match tokio_rt.block_on(paired.list_pages(None)) {
        Err(ClientError::Unauthorized(_)) => {}
        other => {
            return Err(format!(
                "scenario 6: expected Unauthorized after revoke, got {other:?}"
            ));
        }
    }

    // Dismiss modal with Escape.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    if rt.state.pair_modal_open {
        return Err("scenario 6: Escape did not dismiss pair modal".into());
    }

    assert_no_overflows(rt, "scenario 6 (after dismiss)")
}

fn scenario_7_live_websocket_reload(
    rt: &mut Runtime<RainApp>,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    client: &RainClient,
) -> Result<(), String> {
    rt.update(|app, _tx| {
        app.open_page("Welcome.md");
    });
    pump_until(rt, "scenario 7: open Welcome.md", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Welcome.md" && !d.dirty)
    })?;

    let rev_before = rt
        .state
        .doc
        .as_ref()
        .ok_or_else(|| "scenario 7: missing doc".to_owned())?
        .rev;

    let welcome_path =
        PagePath::new("Welcome.md").map_err(|e| format!("scenario 7: bad path: {e}"))?;
    let marker = "Live websocket smoke ping";
    tokio_rt
        .block_on(client.append_markdown(&welcome_path, marker, None))
        .map_err(|e| format!("scenario 7: external append failed: {e}"))?;

    pump_until(rt, "scenario 7: live WebSocket reload", |app| {
        let Some(doc) = app.doc.as_ref() else {
            return false;
        };
        if doc.path.as_str() != "Welcome.md" || doc.rev <= rev_before {
            return false;
        }
        doc.to_core_blocks().iter().any(|b| match &b.kind {
            BlockKind::Paragraph { text } => text.contains(marker),
            _ => false,
        })
    })?;

    assert_no_overflows(rt, "scenario 7 (live WS reload)")
}

fn move_caret_to_end(edit: &mut TextEdit) {
    let end = edit.text.len();
    edit.anchor = end;
    edit.focus = end;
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

fn pump_until(
    rt: &mut Runtime<RainApp>,
    label: &str,
    pred: impl Fn(&RainApp) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("timed out waiting for: {label}"))
}

/// Returns visible text, icon, button, or textbox elements intersecting Rune's 4 pt clearance box
/// around the macOS traffic lights configured by [`titlebar_for_state`].
#[must_use]
pub fn traffic_light_overlaps(rt: &Runtime<RainApp>) -> Vec<(String, [f32; 4])> {
    let Some(lights) = titlebar_for_state(&rt.state, true)
        .mac_chrome(Chrome::DEFAULT)
        .traffic_light_rects()
    else {
        return Vec::new();
    };
    let m = 4.0;
    let left = lights.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let top = lights.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
    let right = lights
        .iter()
        .map(|r| r[0] + r[2])
        .fold(f32::NEG_INFINITY, f32::max);
    let bottom = lights
        .iter()
        .map(|r| r[1] + r[3])
        .fold(f32::NEG_INFINITY, f32::max);
    let zone = [left - m, top - m, right + m, bottom + m];

    rt.elements()
        .into_iter()
        .filter_map(|e| {
            let drawn = e.text.is_some() || matches!(e.role, "icon" | "button" | "textbox");
            let v = e.visible;
            let (x1, y1) = (v[0] + v[2], v[1] + v[3]);
            (drawn
                && e.opacity > 0.01
                && v[2] > 0.0
                && v[3] > 0.0
                && v[0] < zone[2]
                && x1 > zone[0]
                && v[1] < zone[3]
                && y1 > zone[1])
                .then_some((e.path, e.visible))
        })
        .collect()
}

fn assert_no_overflows(rt: &Runtime<RainApp>, label: &str) -> Result<(), String> {
    let warnings = rt.overflow_warnings();
    if !warnings.is_empty() {
        return Err(format!("layout overflow warnings in {label}: {warnings:?}"));
    }
    let overlaps = traffic_light_overlaps(rt);
    if !overlaps.is_empty() {
        return Err(format!("traffic-light overlaps in {label}: {overlaps:?}"));
    }
    Ok(())
}
