mod common;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rain_app::app::{ActiveView, AppMsg, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{
    DateOrder, DecimalMark, EditMode, EditOrigin, KeptAction, SheetRegion,
};
use rain_app::ui::grid::GridSelection;
use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, ConnectionMode, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Builder;
use tokio::sync::watch;

struct Gate {
    open: watch::Sender<bool>,
    reads_seen: AtomicUsize,
    fail_reads: AtomicUsize,
}

impl Gate {
    fn new(open: bool) -> Arc<Self> {
        let (open, _) = watch::channel(open);
        Arc::new(Self {
            open,
            reads_seen: AtomicUsize::new(0),
            fail_reads: AtomicUsize::new(0),
        })
    }

    fn open(&self) {
        let _ = self.open.send_replace(true);
    }

    fn close(&self) {
        let _ = self.open.send_replace(false);
    }

    fn reads_seen(&self) -> usize {
        self.reads_seen.load(Ordering::SeqCst)
    }

    fn fail_reads(&self, count: usize) {
        self.fail_reads.store(count, Ordering::SeqCst);
    }

    async fn wait_open(&self) {
        let mut rx = self.open.subscribe();
        let _ = rx.wait_for(|open| *open).await;
    }
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, String, bool)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "headers",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let lower = line.to_ascii_lowercase();
            lower
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    let total = header_end + content_length;
    while buf.len() < total {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let upgrade = headers.to_ascii_lowercase().contains("upgrade: websocket");
    Ok((buf, headers, upgrade))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn handle_proxy_conn(
    mut client: TcpStream,
    target: SocketAddr,
    gate: Arc<Gate>,
) -> std::io::Result<()> {
    let (request, headers, upgrade) = read_request(&mut client).await?;
    let first_line = headers.lines().next().unwrap_or("");
    if upgrade {
        let mut server = TcpStream::connect(target).await?;
        server.write_all(&request).await?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        return Ok(());
    }
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    if first_line.starts_with("GET ") && path.ends_with("/read") {
        gate.reads_seen.fetch_add(1, Ordering::SeqCst);
        let fail = gate.fail_reads.load(Ordering::SeqCst);
        if fail > 0 {
            gate.fail_reads
                .store(fail.saturating_sub(1), Ordering::SeqCst);
            client
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            client.shutdown().await?;
            return Ok(());
        }
        gate.wait_open().await;
    }
    let mut server = TcpStream::connect(target).await?;
    let pos = find_bytes(&request, b"\r\n\r\n").unwrap_or(request.len());
    let mut rewritten = Vec::with_capacity(request.len() + 24);
    rewritten.extend_from_slice(&request[..pos]);
    rewritten.extend_from_slice(b"\r\nConnection: close");
    rewritten.extend_from_slice(&request[pos..]);
    server.write_all(&rewritten).await?;
    let mut response = Vec::new();
    server.read_to_end(&mut response).await?;
    client.write_all(&response).await?;
    client.shutdown().await?;
    Ok(())
}

async fn gated_proxy(target: SocketAddr, gate: Arc<Gate>) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                let _ = handle_proxy_conn(client, target, gate).await;
            });
        }
    });
    Ok(addr)
}

struct GatedApp {
    tmp: TempDir,
    tokio_rt: Arc<tokio::runtime::Runtime>,
    direct: RainClient,
    gate: Arc<Gate>,
    rt: Runtime<RainApp>,
}

fn start_gated_app(files: &[(&str, &str)], open_reads: bool) -> GatedApp {
    let tmp = TempDir::new().unwrap();
    for (path, contents) in files {
        let abs = tmp.path().join(path);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(abs, contents).unwrap();
    }
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap(),
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    cfg.enable_watcher = true;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let target: SocketAddr = handle
        .base_url()
        .strip_prefix("http://")
        .unwrap()
        .parse()
        .unwrap();
    let gate = Gate::new(open_reads);
    let proxy_addr = tokio_rt
        .block_on(gated_proxy(target, Arc::clone(&gate)))
        .unwrap();
    let proxy_url = format!("http://{proxy_addr}");
    let direct = RainClient::new(handle.base_url(), handle.local_token());
    let client = RainClient::new(&proxy_url, handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: proxy_url,
        ws_connected: false,
        embedded_server: Some(handle),
    };
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client,
        conn,
        AppSettings::default(),
        tmp.path().join(".rain/settings.json"),
    )
    .unwrap();
    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    std::thread::sleep(Duration::from_millis(120));
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
    });
    GatedApp {
        tmp,
        tokio_rt,
        direct,
        gate,
        rt,
    }
}

fn stop(app: GatedApp) {
    common::stop_app(app.rt, &app.tokio_rt);
}

fn pump_until(rt: &mut Runtime<RainApp>, label: &str, pred: impl FnMut(&RainApp) -> bool) {
    common::pump_until_with(rt, label, Duration::from_secs(8), pred);
}

fn open_overview(rt: &mut Runtime<RainApp>, path: &SpreadsheetPath) {
    let p = path.clone();
    rt.update(move |app, _tx| app.open_spreadsheet(p));
    pump_until(rt, "overview", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(path)
            && app.spreadsheet.overview.is_some()
            && app.spreadsheet.active_sheet_name().is_some()
    });
    rt.frame(1.0 / 60.0);
}

fn wait_reads(gate: &Gate, rt: &mut Runtime<RainApp>, count: usize) {
    let mut tries = 0;
    while gate.reads_seen() < count {
        rt.frame(1.0 / 60.0);
        tries += 1;
        assert!(tries < 2000, "proxy never saw a read request");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn select(rt: &mut Runtime<RainApp>, a1: &str) {
    let cell = CellRef::parse_a1(a1).unwrap();
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection::single(
            cell.row as usize - 1,
            cell.column as usize - 1,
        ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut Runtime<RainApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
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

fn wait_saved(rt: &mut Runtime<RainApp>) {
    pump_until(rt, "saved", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.mode == EditMode::Select
            && app.spreadsheet.edit.pending_load.is_none()
    });
    rt.frame(1.0 / 60.0);
}

const HELLO: &str = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nhello\tworld\n";

#[test]
fn return_waits_for_contents_keeps_typed_text_after_them_and_saves_once() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    assert!(app.rt.state.spreadsheet.cell(0, 0).is_none());
    send_key(&mut app.rt, Key::Enter);
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    type_text(&mut app.rt, " there");
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), " there");
    send_key(&mut app.rt, Key::Enter);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        HELLO
    );
    app.gate.open();
    pump_until(&mut app.rt, "edit started", |app| {
        app.spreadsheet.edit.pending_load.is_none() && app.spreadsheet.edit.mode == EditMode::Edit
    });
    assert_eq!(
        app.rt.state.spreadsheet.edit.buffer.text, "hello there",
        "typed text arrives after the loaded contents"
    );
    assert_eq!(
        app.rt.state.spreadsheet.edit.original_value,
        Some(rain_core::CellValue::Text("hello".into()))
    );
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(
        disk.contains("hello there\tworld"),
        "saved text should keep the original cell contents: {disk}"
    );
    stop(app);
}

#[test]
fn f2_double_click_and_formula_bar_click_all_wait_for_loaded_contents() {
    for gesture in ["f2", "double", "formula"] {
        let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        open_overview(&mut app.rt, &path);
        wait_reads(&app.gate, &mut app.rt, 1);
        select(&mut app.rt, "A1");
        match gesture {
            "f2" => send_key(&mut app.rt, Key::Function(2)),
            "double" => {
                app.rt
                    .update(|app, _tx| app.handle_sheet_cell_double_press());
                app.rt.frame(1.0 / 60.0);
            }
            "formula" => {
                app.rt.update(|app, tx| {
                    app.handle_sheet_editor_focus(true, EditOrigin::FormulaBar, tx);
                });
                app.rt.frame(1.0 / 60.0);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            app.rt.state.spreadsheet.edit.mode,
            EditMode::Select,
            "{gesture}"
        );
        assert!(
            app.rt.state.spreadsheet.edit.pending_load.is_some(),
            "{gesture}"
        );
        app.gate.open();
        pump_until(&mut app.rt, gesture, |app| {
            app.spreadsheet.edit.pending_load.is_none()
                && app.spreadsheet.edit.mode == EditMode::Edit
        });
        assert_eq!(
            app.rt.state.spreadsheet.edit.buffer.text, "hello",
            "{gesture}"
        );
        stop(app);
    }
}

#[test]
fn typing_over_unknown_cell_waits_then_replaces_instead_of_appending() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "xy");
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "xy");
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    pump_until(&mut app.rt, "replace started", |app| {
        app.spreadsheet.edit.pending_load.is_none()
            && app.spreadsheet.edit.mode == EditMode::Replace
    });
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "xy");
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(
        disk.contains("xy\tworld") && !disk.contains("helloxy"),
        "typing replaces the unknown cell: {disk}"
    );
    stop(app);
}

#[test]
fn escape_and_commit_keys_wait_without_saving_or_moving() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "x");
    for key in [Key::Enter, Key::Tab, Key::Down, Key::Right] {
        send_key(&mut app.rt, key);
    }
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(0, 0)
    );
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        HELLO
    );
    send_key(&mut app.rt, Key::Escape);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    app.gate.open();
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.cell(0, 0).is_some()
    });
    assert_eq!(
        app.rt.state.spreadsheet.formula_contents(),
        "hello",
        "Escape cancels the pending edit"
    );
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        HELLO
    );
    stop(app);
}

#[test]
fn selecting_elsewhere_and_switching_sheet_cancel_and_mention_typed_text() {
    let two_sheets =
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nhello\tworld\n\n@sheet Other\n@rows 1\n9\n";
    let mut app = start_gated_app(
        &[
            ("S.sheet", two_sheets),
            ("T.sheet", "# rain-spreadsheet 1\n\n@sheet T\n@rows 1\n5\n"),
        ],
        false,
    );
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "x");
    select(&mut app.rt, "B2");
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("still loading"), "{notice}");
    assert!(app.rt.state.spreadsheet.selection == GridSelection::single(1, 1));
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "y");
    app.rt.update(|app, _tx| app.switch_sheet(1));
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("still loading"), "{notice}");
    app.gate.open();
    pump_until(&mut app.rt, "other cells", |app| {
        app.spreadsheet.cell(0, 0).is_some()
    });
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        two_sheets
    );
    let t_path = SpreadsheetPath::new("T.sheet").unwrap();
    app.gate.close();
    open_overview(&mut app.rt, &t_path);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "z");
    let s_path = SpreadsheetPath::new("S.sheet").unwrap();
    app.rt.update(|app, _tx| app.open_spreadsheet(s_path));
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("still loading"), "{notice}");
    app.gate.open();
    pump_until(&mut app.rt, "file reopened", |app| {
        app.spreadsheet.cell(0, 0).is_some()
    });
    stop(app);
}

#[test]
fn kept_value_f2_warning_keeps_typed_text_after_contents() {
    let kept = "# rain-spreadsheet 1\n\n@sheet S\n@kept A1 =SLOW()\n@rows 1\n42\n";
    let mut app = start_gated_app(&[("S.sheet", kept)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "x");
    app.gate.open();
    pump_until(&mut app.rt, "kept edit warning", |app| {
        app.spreadsheet.edit.kept_warning.is_some()
    });
    let warning = app.rt.state.spreadsheet.edit.kept_warning.clone().unwrap();
    assert!(matches!(warning.action, KeptAction::Edit));
    assert_eq!(warning.append_text, "x");
    app.rt.update(|app, tx| app.confirm_sheet_kept_warning(tx));
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "=SLOW()x");
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        kept
    );
    stop(app);
}

#[test]
fn refreshed_cell_still_showing_old_contents_waits_for_new_value() {
    use rain_core::{CellAssignment, CellAssignments, CellInput, EditBatch, EditOp, VaultEvent};
    let mut app = start_gated_app(&[("S.sheet", HELLO)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "initial cell", |app| {
        app.spreadsheet.cell(0, 0).is_some()
    });
    select(&mut app.rt, "A1");
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), "hello");
    let base_rev = app.rt.state.spreadsheet.rev.unwrap();
    app.gate.close();
    let response = app
        .tokio_rt
        .block_on(app.direct.edit_spreadsheet(
            &path,
            &EditBatch {
                base_rev,
                ops: vec![EditOp::SetCells {
                    sheet: "S".into(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1("A1").unwrap(),
                        value: CellInput::Typed("fresh".into()),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
    let rev = response.rev;
    let changed_ranges = response.changed_ranges.clone();
    let structure = response.structure.clone();
    app.rt.update(move |app, tx| {
        let _ = tx;
        let _ = app
            .msg_tx
            .send(AppMsg::WsEvent(VaultEvent::SpreadsheetUpdated {
                path,
                rev,
                changed_ranges,
                structure,
            }));
        app.drain_messages();
    });
    app.rt.frame(1.0 / 60.0);
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), "");
    assert!(
        app.rt
            .state
            .spreadsheet
            .cell_contents_known(CellRef::parse_a1("B1").unwrap()),
        "a cell outside the changed range is still known while the block refreshes"
    );
    send_key(&mut app.rt, Key::Function(2));
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    pump_until(&mut app.rt, "refreshed edit", |app| {
        app.spreadsheet.edit.pending_load.is_none() && app.spreadsheet.edit.mode == EditMode::Edit
    });
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "fresh");
    stop(app);
}

#[test]
fn kept_value_warning_appears_after_contents_load() {
    let kept = "# rain-spreadsheet 1\n\n@sheet S\n@kept A1 =SLOW()\n@rows 1\n42\n";
    let mut app = start_gated_app(&[("S.sheet", kept)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "x");
    assert!(app.rt.state.spreadsheet.edit.kept_warning.is_none());
    app.gate.open();
    pump_until(&mut app.rt, "kept warning", |app| {
        app.spreadsheet.edit.kept_warning.is_some()
    });
    let warning = app.rt.state.spreadsheet.edit.kept_warning.clone().unwrap();
    assert!(matches!(warning.action, KeptAction::Replace { .. }));
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "=SLOW()");
    app.rt.update(|app, tx| app.confirm_sheet_kept_warning(tx));
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "x");
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(!disk.contains("@kept"), "{disk}");
    assert!(disk.contains("x"), "{disk}");
    stop(app);
}

#[test]
fn spilled_result_refusal_appears_after_contents_load() {
    let spilled = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=SEQUENCE(2,2)\n";
    let mut app = start_gated_app(&[("S.sheet", spilled)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "B1");
    type_text(&mut app.rt, "z");
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    pump_until(&mut app.rt, "spill refusal", |app| {
        app.spreadsheet.edit.pending_load.is_none() && app.spreadsheet.edit.notice.is_some()
    });
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.to_ascii_lowercase().contains("spill"), "{notice}");
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        spilled
    );
    stop(app);
}

#[test]
fn failed_load_shows_existing_message_and_keeps_typed_text_until_retry() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    app.gate.fail_reads(1000);
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, " x");
    pump_until(&mut app.rt, "load notice", |app| {
        app.spreadsheet
            .load_notice()
            .is_some_and(|notice| notice.contains("Some cells could not be loaded"))
    });
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), " x");
    app.gate.fail_reads(0);
    pump_until(&mut app.rt, "retry completes edit", |app| {
        app.spreadsheet.edit.pending_load.is_none() && app.spreadsheet.edit.mode == EditMode::Edit
    });
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "hello x");
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        HELLO
    );
    stop(app);
}

#[test]
fn formula_bar_loading_placeholder_waits_to_avoid_flicker() {
    let two_sheets =
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nhello\n\n@sheet Other\n@rows 1\n9\n";
    let mut app = start_gated_app(&[("S.sheet", two_sheets)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    app.gate.open();
    pump_until(&mut app.rt, "first cells loaded", |app| {
        app.spreadsheet.cell(0, 0).is_some() && !app.spreadsheet.selected_cell_loading_indicator()
    });
    app.gate.close();
    app.rt.update(|app, _tx| {
        app.switch_sheet(1);
        assert!(!app.spreadsheet.selected_cell_loading_indicator());
    });
    pump_until(&mut app.rt, "loading indicator", |app| {
        app.spreadsheet.selected_cell_loading_indicator()
    });
    assert!(
        app.rt
            .state
            .spreadsheet
            .formula_a11y_label()
            .contains("loading")
    );
    assert_eq!(
        app.rt.state.spreadsheet.formula_reason().as_deref(),
        Some("Loading...")
    );
    app.gate.open();
    pump_until(&mut app.rt, "other cells loaded", |app| {
        app.spreadsheet.cell(0, 0).is_some() && !app.spreadsheet.selected_cell_loading_indicator()
    });
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), "9");
    stop(app);
}

#[test]
fn sort_words_wait_for_known_column_kind_instead_of_guessing() {
    use rain_app::sheet_filter::{TableBounds, column_kind_known};
    use rain_app::sheet_sort::{sort_direction_label, sort_menu_label};
    use rain_core::SortDirection;
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    let used = app
        .rt
        .state
        .spreadsheet
        .active_sheet_overview()
        .unwrap()
        .used_range
        .unwrap();
    let table = TableBounds {
        start_row: used.start.row - 1,
        end_row: used.end.row - 1,
        start_col: used.start.column - 1,
        end_col: used.end.column - 1,
        heading_row: false,
    };
    assert_eq!(column_kind_known(&app.rt.state.spreadsheet, table, 0), None);
    assert_eq!(sort_direction_label(None, SortDirection::Asc), "Ascending");
    assert_eq!(
        sort_menu_label(None, SortDirection::Desc),
        "Sort descending"
    );
    app.gate.open();
    pump_until(&mut app.rt, "column kind known", |app| {
        column_kind_known(&app.spreadsheet, table, 0).is_some()
    });
    assert_eq!(
        column_kind_known(&app.rt.state.spreadsheet, table, 0),
        Some(rain_app::sheet_filter::ColumnKind::Text)
    );
    stop(app);
}

#[test]
fn double_click_and_formula_focus_use_real_pointer_and_focus_paths() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    let rect = app
        .rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-formula-input"))
        .map(|e| e.rect)
        .unwrap();
    let x = rect[0] + rect[2] * 0.5;
    let y = rect[1] + rect[3] * 0.5;
    app.rt.pointer_move(x, y);
    app.rt.pointer_down(x, y);
    app.rt.pointer_up(x, y);
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    type_text(&mut app.rt, "x");
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), "x");
    app.gate.open();
    pump_until(&mut app.rt, "formula edit", |app| {
        app.spreadsheet.edit.pending_load.is_none() && app.spreadsheet.edit.mode == EditMode::Edit
    });
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "hellox");
    stop(app);
}

#[test]
fn a_selected_cell_scrolled_out_of_view_still_loads_so_typing_is_not_stuck() {
    let rows: String = (1..=3000).map(|row| format!("r{row}\n")).collect();
    let file = format!("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n{rows}");
    let mut app = start_gated_app(&[("S.sheet", &file)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    // Selected without scrolling to it, as after scrolling far away from a selection.
    select(&mut app.rt, "A2500");
    pump_until(&mut app.rt, "off-screen contents shown", |app| {
        app.spreadsheet.formula_contents() == "r2500"
    });
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "!");
    pump_until(&mut app.rt, "editor open", |app| {
        app.spreadsheet.edit.mode == EditMode::Edit
    });
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);

    select(&mut app.rt, "A1200");
    type_text(&mut app.rt, "new");
    pump_until(&mut app.rt, "replace started", |app| {
        app.spreadsheet.edit.mode == EditMode::Replace
    });
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);

    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert_eq!(
        disk,
        file.replace("\nr2500\n", "\nr2500!\n")
            .replace("\nr1200\n", "\nnew\n")
    );
    stop(app);
}
