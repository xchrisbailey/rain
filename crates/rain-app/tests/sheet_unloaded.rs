mod common;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, AppMsg, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{
    DateOrder, DecimalMark, EditMode, EditOrigin, KeptAction, SheetRegion,
};
use rain_app::ui::grid::{GridCellPos, GridSelection};
use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, ConnectionMode, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, FileDialogKind, Key, KeyEvent, Mods, Runtime, SaveFileChoice};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Builder;
use tokio::sync::watch;

struct Switch {
    open: watch::Sender<bool>,
    seen: AtomicUsize,
    fail: AtomicUsize,
}

impl Switch {
    fn new(open: bool) -> Self {
        let (open, _) = watch::channel(open);
        Self {
            open,
            seen: AtomicUsize::new(0),
            fail: AtomicUsize::new(0),
        }
    }

    fn open(&self) {
        let _ = self.open.send_replace(true);
    }

    fn close(&self) {
        let _ = self.open.send_replace(false);
    }

    fn seen(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }

    fn fail(&self, count: usize) {
        self.fail.store(count, Ordering::SeqCst);
    }

    fn take_failure(&self) -> bool {
        let remaining = self.fail.load(Ordering::SeqCst);
        if remaining == 0 {
            false
        } else {
            self.fail.store(remaining - 1, Ordering::SeqCst);
            true
        }
    }

    async fn wait_open(&self) {
        let mut rx = self.open.subscribe();
        let _ = rx.wait_for(|open| *open).await;
    }
}

struct RandomReadHold {
    state: Mutex<u64>,
}

impl RandomReadHold {
    fn new(seed: u64) -> Self {
        Self {
            state: Mutex::new(seed ^ 0x9e37_79b9_7f4a_7c15),
        }
    }

    fn next_delay_ms(&self) -> u64 {
        let mut state = self.state.lock().unwrap();
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        2 + ((*state >> 33) % 24)
    }
}

struct Gate {
    reads: Switch,
    edits: Switch,
    clipboards: Switch,
    exports: Switch,
    random_reads: Option<RandomReadHold>,
}

impl Gate {
    fn with_random_reads(open_reads: bool, random_seed: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            reads: Switch::new(open_reads),
            edits: Switch::new(true),
            clipboards: Switch::new(true),
            exports: Switch::new(true),
            random_reads: random_seed.map(RandomReadHold::new),
        })
    }

    fn open(&self) {
        self.reads.open();
    }

    fn close(&self) {
        self.reads.close();
    }

    fn reads_seen(&self) -> usize {
        self.reads.seen()
    }

    fn fail_reads(&self, count: usize) {
        self.reads.fail(count);
    }

    fn open_edits(&self) {
        self.edits.open();
    }

    fn close_edits(&self) {
        self.edits.close();
    }

    fn edits_seen(&self) -> usize {
        self.edits.seen()
    }

    fn fail_edits(&self, count: usize) {
        self.edits.fail(count);
    }

    fn open_clipboards(&self) {
        self.clipboards.open();
    }

    fn close_clipboards(&self) {
        self.clipboards.close();
    }

    fn clipboards_seen(&self) -> usize {
        self.clipboards.seen()
    }

    fn fail_clipboards(&self, count: usize) {
        self.clipboards.fail(count);
    }

    fn open_exports(&self) {
        self.exports.open();
    }

    fn close_exports(&self) {
        self.exports.close();
    }

    fn exports_seen(&self) -> usize {
        self.exports.seen()
    }
}

async fn fail_request(client: &mut TcpStream) -> std::io::Result<()> {
    client
        .write_all(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
    client.shutdown().await?;
    Ok(())
}

async fn hold_switch(client: &mut TcpStream, switch: &Switch) -> std::io::Result<bool> {
    switch.seen.fetch_add(1, Ordering::SeqCst);
    if switch.take_failure() {
        fail_request(client).await?;
        return Ok(false);
    }
    if !*switch.open.borrow() {
        switch.wait_open().await;
        if switch.take_failure() {
            fail_request(client).await?;
            return Ok(false);
        }
    }
    Ok(true)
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
    if first_line.starts_with("GET ")
        && path.ends_with("/read")
        && let Some(hold) = &gate.random_reads
    {
        tokio::time::sleep(Duration::from_millis(hold.next_delay_ms())).await;
    }
    let switch = if first_line.starts_with("GET ") && path.ends_with("/read") {
        Some(&gate.reads)
    } else if first_line.starts_with("POST ") && path.ends_with("/edit") {
        Some(&gate.edits)
    } else if first_line.starts_with("GET ") && path.ends_with("/clipboard") {
        Some(&gate.clipboards)
    } else if first_line.starts_with("GET ") && path.ends_with("/export") {
        Some(&gate.exports)
    } else {
        None
    };
    if let Some(switch) = switch
        && !hold_switch(&mut client, switch).await?
    {
        return Ok(());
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
    clipboard: rune::clipboard::MemoryClipboard,
    rt: Runtime<RainApp>,
}

fn start_gated_app(files: &[(&str, &str)], open_reads: bool) -> GatedApp {
    start_gated_app_with(files, open_reads, None, true)
}

fn start_gated_app_with(
    files: &[(&str, &str)],
    open_reads: bool,
    random_read_seed: Option<u64>,
    settle: bool,
) -> GatedApp {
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
    let gate = Gate::with_random_reads(open_reads, random_read_seed);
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
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    if settle {
        std::thread::sleep(Duration::from_millis(120));
    }
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
    });
    GatedApp {
        tmp,
        tokio_rt,
        direct,
        gate,
        clipboard,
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

fn wait_seen(
    rt: &mut Runtime<RainApp>,
    gate: &Gate,
    label: &str,
    count: usize,
    read: impl Fn(&Gate) -> usize,
) {
    let mut tries = 0;
    while read(gate) < count {
        rt.frame(1.0 / 60.0);
        tries += 1;
        assert!(tries < 2000, "proxy never saw a {label} request");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_reads(gate: &Gate, rt: &mut Runtime<RainApp>, count: usize) {
    wait_seen(rt, gate, "read", count, |gate| gate.reads_seen());
}

fn wait_edits(gate: &Gate, rt: &mut Runtime<RainApp>, count: usize) {
    wait_seen(rt, gate, "edit", count, |gate| gate.edits_seen());
}

fn wait_clipboards(gate: &Gate, rt: &mut Runtime<RainApp>, count: usize) {
    wait_seen(rt, gate, "clipboard", count, |gate| gate.clipboards_seen());
}

fn select_range(rt: &mut Runtime<RainApp>, a1: &str, b1: &str) {
    let a = CellRef::parse_a1(a1).unwrap();
    let b = CellRef::parse_a1(b1).unwrap();
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(a.row as usize - 1, a.column as usize - 1),
            GridCellPos::new(b.row as usize - 1, b.column as usize - 1),
        ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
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

fn send_key_with(rt: &mut Runtime<RainApp>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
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
        let edit = &app.spreadsheet.edit;
        edit.in_flight.is_none()
            && edit.queue.is_empty()
            && edit.mode == EditMode::Select
            && edit.pending_load.is_none()
            && edit.kept_input.is_empty()
            && edit.kept_paste_wait.is_none()
            && !edit.replaying_kept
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
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(
        disk.contains("hello there\tworld"),
        "replayed text and Return keep the original cell contents and save: {disk}"
    );
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(1, 0),
        "Return after the edit moves to the cell below"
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
    assert_eq!(app.rt.state.spreadsheet.edit.kept_input.len(), 4);
    send_key(&mut app.rt, Key::Escape);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    assert!(app.rt.state.spreadsheet.edit.notice.is_none());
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
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("still loading"), "{notice}");
    assert!(app.rt.state.spreadsheet.selection == GridSelection::single(1, 1));
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "y");
    app.rt.update(|app, _tx| app.switch_sheet(1));
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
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
fn five_return_six_return_replays_two_cells_in_order() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "5");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "6");
    send_key(&mut app.rt, Key::Enter);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(0, 0)
    );
    app.gate.open();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let cells = &parsed.sheet("S").unwrap().cells;
    assert_eq!(
        cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    assert_eq!(
        cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&rain_core::CellValue::Number(6.0))
    );
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(2, 0)
    );
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    stop(app);
}

#[test]
fn type_ahead_edit_keys_replay_in_order_in_the_text_editor() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "x");
    send_key(&mut app.rt, Key::Left);
    type_text(&mut app.rt, "y");
    send_key(&mut app.rt, Key::Backspace);
    send_key(&mut app.rt, Key::End);
    type_text(&mut app.rt, "z");
    send_key(&mut app.rt, Key::Enter);
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), "xz");
    app.gate.open();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("helloxz\tworld"), "{disk}");
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(1, 0)
    );
    stop(app);
}

#[test]
fn type_ahead_f2_shift_tab_shift_return_tab_delete_and_arrows_replay() {
    let table = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\na\tb\nc\td\ne\tf\n";
    let mut app = start_gated_app(&[("S.sheet", table)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "B2");
    send_key(&mut app.rt, Key::Function(2));
    type_text(&mut app.rt, "!");
    send_key(&mut app.rt, Key::Left);
    send_key(&mut app.rt, Key::Delete);
    type_text(&mut app.rt, "X");
    send_key_with(
        &mut app.rt,
        Key::Tab,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    type_text(&mut app.rt, "Y");
    send_key_with(
        &mut app.rt,
        Key::Enter,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    type_text(&mut app.rt, "Z");
    send_key(&mut app.rt, Key::Tab);
    type_text(&mut app.rt, "Q");
    send_key(&mut app.rt, Key::Enter);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let cells = &parsed.sheet("S").unwrap().cells;
    let text = |a1: &str| cells.get(&CellRef::parse_a1(a1).unwrap()).cloned();
    assert_eq!(text("B2"), Some(rain_core::CellValue::Text("dX".into())));
    assert_eq!(text("A2"), Some(rain_core::CellValue::Text("Y".into())));
    assert_eq!(text("A1"), Some(rain_core::CellValue::Text("Z".into())));
    assert_eq!(text("B1"), Some(rain_core::CellValue::Text("Q".into())));
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(1, 1)
    );
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    stop(app);
}

#[test]
fn type_ahead_down_and_right_replay_after_a_commit() {
    let table = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\na\tb\nc\td\ne\tf\n";
    let mut app = start_gated_app(&[("S.sheet", table)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "1");
    send_key(&mut app.rt, Key::Enter);
    send_key(&mut app.rt, Key::Down);
    type_text(&mut app.rt, "2");
    send_key(&mut app.rt, Key::Right);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let cells = &parsed.sheet("S").unwrap().cells;
    assert_eq!(
        cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Number(1.0))
    );
    assert_eq!(
        cells.get(&CellRef::parse_a1("A3").unwrap()),
        Some(&rain_core::CellValue::Number(2.0))
    );
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(2, 1)
    );
    stop(app);
}

#[test]
fn keys_after_load_join_the_same_undo_group_as_if_never_unloaded() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "7");
    type_text(&mut app.rt, "2");
    app.gate.open();
    pump_until(&mut app.rt, "replayed while editing", |app| {
        app.spreadsheet.edit.pending_load.is_none()
            && app.spreadsheet.edit.kept_input.is_empty()
            && app.spreadsheet.edit.mode == EditMode::Replace
            && app.spreadsheet.edit.buffer.text == "72"
    });
    type_text(&mut app.rt, "0");
    send_cmd(&mut app.rt, 'z', false);
    assert_eq!(
        app.rt.state.spreadsheet.edit.buffer.text, "7",
        "undo covers typing replayed before the load and typed afterwards"
    );
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("7\n"), "{disk}");
    stop(app);
}

#[test]
fn type_ahead_copy_then_paste_replays_in_order() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\none\ttwo\nthree\tfour\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Tab);
    send_cmd(&mut app.rt, 'c', false);
    send_key(&mut app.rt, Key::Down);
    send_cmd(&mut app.rt, 'v', false);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    pump_until(&mut app.rt, "copied cell pasted", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.pending_load.is_none()
            && app.spreadsheet.edit.kept_input.is_empty()
            && app.spreadsheet.clipboard.pending_copy.is_none()
            && app.spreadsheet.clipboard.pending_pastes.is_empty()
            && app.spreadsheet.clipboard.paste_reads_pending == 0
            && app
                .spreadsheet
                .cell(1, 1)
                .is_some_and(|cell| cell.displayed == "two")
    });
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let cells = &parsed.sheet("S").unwrap().cells;
    assert_eq!(
        cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Text("new".into()))
    );
    assert_eq!(
        cells.get(&CellRef::parse_a1("B2").unwrap()),
        Some(&rain_core::CellValue::Text("two".into()))
    );
    stop(app);
}

#[test]
fn type_ahead_text_from_the_formula_field_replays_after_contents() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    app.rt.update(|app, tx| {
        app.handle_sheet_editor_focus(true, EditOrigin::FormulaBar, tx);
    });
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.rt.update(|app, _tx| {
        app.spreadsheet
            .edit
            .formula_buffer
            .replace_text("abc".to_owned());
        app.handle_sheet_editor_changed_from(EditOrigin::FormulaBar);
    });
    assert_eq!(app.rt.state.spreadsheet.formula_contents(), "abc");
    send_key(&mut app.rt, Key::Enter);
    app.gate.open();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("helloabc\tworld"), "{disk}");
    stop(app);
}

#[test]
fn type_ahead_clipboard_commands_and_undo_paste_in_order() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    app.clipboard.set_text("CLIP");
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    send_key(&mut app.rt, Key::Enter);
    send_cmd(&mut app.rt, 'v', false);
    type_text(&mut app.rt, "!");
    send_key(&mut app.rt, Key::Home);
    send_key(&mut app.rt, Key::Delete);
    send_cmd(&mut app.rt, 'z', false);
    send_cmd(&mut app.rt, 'z', true);
    send_cmd(&mut app.rt, 'a', false);
    send_cmd(&mut app.rt, 'x', false);
    send_cmd(&mut app.rt, 'v', false);
    type_text(&mut app.rt, "Z");
    send_key(&mut app.rt, Key::Enter);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("elloCLIP!Z\tworld"), "{disk}");
    stop(app);
}

#[test]
fn kept_replace_warning_drops_queued_keys_and_keeps_start_text() {
    let kept = "# rain-spreadsheet 1\n\n@sheet S\n@kept A1 =SLOW()\n@rows 1\n42\n";
    let mut app = start_gated_app(&[("S.sheet", kept)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "x");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "y");
    send_key(&mut app.rt, Key::Enter);
    app.gate.open();
    pump_until(&mut app.rt, "kept replace warning", |app| {
        app.spreadsheet.edit.kept_warning.is_some()
    });
    let warning = app.rt.state.spreadsheet.edit.kept_warning.clone().unwrap();
    assert!(matches!(warning.action, KeptAction::Replace { ref text } if text == "x"));
    assert_eq!(warning.append_text, "");
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(
        notice.contains("text you typed was not applied"),
        "{notice}"
    );
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        kept
    );
    app.rt.update(|app, tx| app.confirm_sheet_kept_warning(tx));
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "x");
    stop(app);
}

#[test]
fn undo_requested_while_waiting_runs_after_a_queued_commit() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    app.rt.update(|app, _tx| app.request_sheet_history(false));
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    assert_eq!(app.rt.state.spreadsheet.edit.kept_input.len(), 4);
    app.gate.open();
    pump_until(&mut app.rt, "queued undo saved", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.pending_load.is_none()
            && app.spreadsheet.edit.kept_input.is_empty()
            && app
                .spreadsheet
                .edit
                .histories
                .get(&path)
                .is_some_and(|history| history.redo.len() == 1)
    });
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(app);
}

#[test]
fn kept_keys_are_bounded_with_a_notice() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "x");
    for _ in 0..300 {
        app.rt.key(KeyEvent {
            key: Key::Text("a".to_owned()),
            mods: Mods::default(),
        });
    }
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.edit.kept_input.len() <= 256);
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("Too many keys"), "{notice}");
    send_key(&mut app.rt, Key::Escape);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_none());
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    stop(app);
}

#[test]
fn kept_value_warning_stops_replay_and_drops_typed_text() {
    let kept = "# rain-spreadsheet 1\n\n@sheet S\n@kept A1 =SLOW()\n@rows 1\n42\n";
    let mut app = start_gated_app(&[("S.sheet", kept)], false);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    wait_reads(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "x");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "y");
    send_key(&mut app.rt, Key::Enter);
    app.gate.open();
    pump_until(&mut app.rt, "kept edit warning", |app| {
        app.spreadsheet.edit.kept_warning.is_some()
    });
    let warning = app.rt.state.spreadsheet.edit.kept_warning.clone().unwrap();
    assert!(matches!(warning.action, KeptAction::Edit));
    assert_eq!(
        warning.append_text, "",
        "typed keys after the warning are dropped"
    );
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(
        notice.contains("text you typed was not applied"),
        "{notice}"
    );
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    app.rt.update(|app, tx| app.confirm_sheet_kept_warning(tx));
    assert_eq!(app.rt.state.spreadsheet.edit.buffer.text, "=SLOW()");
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
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "y");
    send_key(&mut app.rt, Key::Enter);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    pump_until(&mut app.rt, "spill refusal", |app| {
        app.spreadsheet.edit.pending_load.is_none() && app.spreadsheet.edit.notice.is_some()
    });
    let notice = app.rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.to_ascii_lowercase().contains("spill"), "{notice}");
    assert!(
        notice.contains("text you typed was not applied"),
        "{notice}"
    );
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(
        app.rt.state.spreadsheet.selection,
        GridSelection::single(0, 1),
        "dropped keys do not move to another cell"
    );
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        spilled
    );
    stop(app);
}

#[test]
fn failed_save_stops_pending_replay_and_says_text_was_not_applied() {
    let two_sheets =
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nhello\n\n@sheet Other\n@rows 1\nother\n";
    let mut app = start_gated_app(&[("S.sheet", two_sheets)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.fail_edits(1);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "bad");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    pump_until(&mut app.rt, "failed save", |app| {
        app.spreadsheet.edit.has_failed_for(&path)
    });
    app.gate.close();
    app.rt.update(|app, _tx| app.switch_sheet(1));
    app.rt.frame(1.0 / 60.0);
    pump_until(&mut app.rt, "other sheet loading", |app| {
        !app.spreadsheet
            .cell_contents_known(CellRef::parse_a1("A1").unwrap())
    });
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "z");
    send_key(&mut app.rt, Key::Enter);
    type_text(&mut app.rt, "w");
    send_key(&mut app.rt, Key::Enter);
    assert!(app.rt.state.spreadsheet.edit.pending_load.is_some());
    app.gate.open();
    pump_until(&mut app.rt, "failed save stopped replay", |app| {
        app.spreadsheet.edit.pending_load.is_none()
    });
    assert!(app.rt.state.spreadsheet.edit.kept_input.is_empty());
    assert_eq!(app.rt.state.spreadsheet.edit.mode, EditMode::Select);
    let notice = app
        .rt
        .state
        .spreadsheet
        .edit
        .notice
        .clone()
        .unwrap_or_default();
    assert!(
        notice.contains("text you typed was not applied"),
        "{notice}"
    );
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        two_sheets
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

fn element_rect(rt: &Runtime<RainApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn wait_save_dialog(rt: &mut Runtime<RainApp>) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        rt.frame(1.0 / 60.0);
        if let Some((kind, _)) = rt.file_dialog() {
            assert_eq!(kind, FileDialogKind::Save);
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for save dialog"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_copy_ready(rt: &mut Runtime<RainApp>) {
    pump_until(rt, "copy written", |app| {
        let clipboard = &app.spreadsheet.clipboard;
        clipboard.active.is_some()
            && clipboard.pending_copy.is_none()
            && clipboard.copy_request.is_none()
            && clipboard.pending_write.is_none()
            && !clipboard.write_dispatched
    });
}

#[test]
fn copy_waits_for_earlier_edits_and_copies_the_new_contents() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    assert!(app.rt.state.spreadsheet.edit.in_flight.is_some());
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    assert!(app.rt.state.spreadsheet.clipboard.pending_copy.is_some());
    assert!(app.rt.state.spreadsheet.clipboard.copy_request.is_none());
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    app.gate.open_edits();
    wait_copy_ready(&mut app.rt);
    assert_eq!(
        app.clipboard.text().as_deref().map(String::as_str),
        Some("new")
    );
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        initial.replace("old", "new")
    );
    stop(app);
}

#[test]
fn copy_after_pending_edit_is_refused_when_the_edit_fails() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    assert!(app.rt.state.spreadsheet.clipboard.pending_copy.is_some());
    app.gate.fail_edits(1);
    app.gate.open_edits();
    pump_until(&mut app.rt, "copy refused after failed save", |app| {
        app.spreadsheet.clipboard.pending_copy.is_none()
            && app
                .spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("Could not copy"))
    });
    assert!(app.rt.state.spreadsheet.clipboard.copy_request.is_none());
    assert!(app.clipboard.text().is_none());
    stop(app);
}

#[test]
fn copy_range_follows_a_structure_edit_that_arrives_while_waiting() {
    use rain_app::sheet_actions::SheetMenuAction;
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n2\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "10");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.rt.update(|app, tx| {
        app.open_row_heading_menu(0, [300.0, 100.0], tx);
        app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
    });
    app.rt.frame(1.0 / 60.0);
    select_range(&mut app.rt, "A1", "A2");
    send_cmd(&mut app.rt, 'c', false);
    assert!(app.rt.state.spreadsheet.clipboard.pending_copy.is_some());
    app.gate.open_edits();
    wait_copy_ready(&mut app.rt);
    assert_eq!(
        app.clipboard.text().as_deref().map(String::as_str),
        Some("10\n2")
    );
    stop(app);
}

#[test]
fn paste_waits_for_a_pending_copy_and_uses_the_place_when_pressed() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    assert_eq!(app.rt.state.spreadsheet.clipboard.pending_pastes.len(), 1);
    assert!(app.clipboard.text().is_none());
    app.gate.open_clipboards();
    pump_until(&mut app.rt, "deferred paste saved", |app| {
        app.spreadsheet
            .cell(0, 2)
            .is_some_and(|cell| cell.displayed == "5")
            && app.spreadsheet.clipboard.pending_pastes.is_empty()
    });
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let sheet = rain_core::Spreadsheet::parse(&disk).unwrap();
    assert_eq!(
        sheet
            .sheet("S")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    stop(app);
}

#[test]
fn cut_then_paste_waits_for_the_cut_copy_and_moves_once() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'x', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    assert_eq!(app.rt.state.spreadsheet.clipboard.pending_pastes.len(), 1);
    app.gate.open_clipboards();
    pump_until(&mut app.rt, "cut paste saved", |app| {
        app.spreadsheet
            .cell(0, 2)
            .is_some_and(|cell| cell.displayed == "5")
            && app.spreadsheet.clipboard.pending_pastes.is_empty()
    });
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let sheet = rain_core::Spreadsheet::parse(&disk).unwrap();
    let cells = &sheet.sheet("S").unwrap().cells;
    assert!(!cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
    assert_eq!(
        cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    stop(app);
}

#[test]
fn paste_does_nothing_if_selection_sheet_or_copy_changes_while_copying() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n\n@sheet Other\n@rows 1\n9\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    select(&mut app.rt, "D1");
    assert!(app.rt.state.spreadsheet.clipboard.pending_pastes.is_empty());
    assert!(
        app.rt
            .state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Nothing was pasted"))
    );
    app.gate.open_clipboards();
    wait_copy_ready(&mut app.rt);
    assert!(
        app.rt
            .state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("selection moved"))
    );
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Switching Sheet after pressing paste also cancels it and says so.
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 2);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    app.rt.update(|app, _tx| app.switch_sheet(1));
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.clipboard.pending_pastes.is_empty());
    assert!(
        app.rt
            .state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Sheet changed"))
    );
    app.gate.open_clipboards();
    wait_copy_ready(&mut app.rt);
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(app);
}

#[test]
fn paste_does_nothing_and_says_so_when_the_copy_fails() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    assert_eq!(app.rt.state.spreadsheet.clipboard.pending_pastes.len(), 1);
    app.gate.fail_clipboards(1);
    app.gate.open_clipboards();
    pump_until(&mut app.rt, "failed copy cancels paste", |app| {
        app.spreadsheet.clipboard.pending_pastes.is_empty()
            && app.spreadsheet.clipboard.copy_request.is_none()
            && app
                .spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|notice| {
                    notice.contains("Nothing was pasted") && notice.contains("copy failed")
                })
    });
    assert!(app.clipboard.text().is_none());
    assert_eq!(
        fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(app);
}

#[test]
fn copying_to_another_spreadsheet_waits_for_the_copy() {
    let a = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n7\n";
    let b = "# rain-spreadsheet 1\n\n@sheet T\n@rows 1\n";
    let mut app = start_gated_app(&[("A.sheet", a), ("B.sheet", b)], true);
    let pa = SpreadsheetPath::new("A.sheet").unwrap();
    let pb = SpreadsheetPath::new("B.sheet").unwrap();
    open_overview(&mut app.rt, &pa);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    open_overview(&mut app.rt, &pb);
    pump_until(&mut app.rt, "B cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    select(&mut app.rt, "C2");
    send_cmd(&mut app.rt, 'v', false);
    assert_eq!(app.rt.state.spreadsheet.clipboard.pending_pastes.len(), 1);
    app.gate.open_clipboards();
    pump_until(&mut app.rt, "cross paste saved", |app| {
        app.spreadsheet
            .cell(1, 2)
            .is_some_and(|cell| cell.displayed == "7")
            && app.spreadsheet.clipboard.pending_pastes.is_empty()
    });
    let disk = fs::read_to_string(app.tmp.path().join("B.sheet")).unwrap();
    let sheet = rain_core::Spreadsheet::parse(&disk).unwrap();
    assert_eq!(
        sheet
            .sheet("T")
            .unwrap()
            .cells
            .get(&CellRef::parse_a1("C2").unwrap()),
        Some(&rain_core::CellValue::Number(7.0))
    );
    stop(app);
}

#[test]
fn switching_file_after_paste_cancels_it_and_says_so() {
    let a = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n7\n";
    let b = "# rain-spreadsheet 1\n\n@sheet T\n@rows 1\n";
    let mut app = start_gated_app(&[("A.sheet", a), ("B.sheet", b)], true);
    let pa = SpreadsheetPath::new("A.sheet").unwrap();
    let pb = SpreadsheetPath::new("B.sheet").unwrap();
    open_overview(&mut app.rt, &pa);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    open_overview(&mut app.rt, &pb);
    let notice = app
        .rt
        .state
        .spreadsheet
        .edit
        .notice
        .clone()
        .unwrap_or_default();
    assert!(notice.contains("Nothing was pasted"), "{notice}");
    assert!(notice.contains("file changed"), "{notice}");
    app.gate.open_clipboards();
    wait_copy_ready(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("A.sheet")).unwrap();
    assert_eq!(disk, a);
    stop(app);
}

#[test]
fn selection_stats_wait_for_earlier_edits() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "10");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    select_range(&mut app.rt, "A1", "A1");
    app.rt.update(|app, _tx| {
        app.spreadsheet.stats_pending_since = Some(Instant::now() - Duration::from_secs(1));
    });
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.stats_inflight.is_none());
    assert!(app.rt.state.spreadsheet.stats.is_none());
    app.gate.open_edits();
    pump_until(&mut app.rt, "stats after save", |app| {
        app.spreadsheet
            .stats
            .as_ref()
            .is_some_and(|stats| stats.sum == 10.0)
    });
    stop(app);
}

#[test]
fn filter_list_waits_for_an_edit_and_refreshes_from_the_saved_file() {
    use rain_app::sheet_actions::SheetMenuAction;
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nName\tAmount\nA\t1\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "B2");
    type_text(&mut app.rt, "5");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.rt.update(|app, tx| {
        app.open_column_heading_menu(1, [300.0, 100.0], tx);
        app.run_sheet_menu_action(SheetMenuAction::FilterColumn, tx);
    });
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.filters.panel.is_none());
    assert!(app.rt.state.spreadsheet.pending_dialog.is_some());
    app.gate.open_edits();
    pump_until(&mut app.rt, "filter values loaded", |app| {
        let Some(panel) = &app.spreadsheet.filters.panel else {
            return false;
        };
        app.spreadsheet
            .filters
            .sheets
            .get(&panel.sheet)
            .and_then(|entry| entry.caches.get(&panel.column))
            .is_some_and(|cache| cache.loaded && cache.distinct.iter().any(|(key, _)| key == "5"))
    });
    let panel = app.rt.state.spreadsheet.filters.panel.as_ref().unwrap();
    let cache = &app
        .rt
        .state
        .spreadsheet
        .filters
        .sheets
        .get(&panel.sheet)
        .unwrap()
        .caches[&panel.column];
    assert!(cache.distinct.iter().all(|(key, _)| key != "1"));
    stop(app);
}

#[test]
fn sort_dialog_waits_for_an_edit_before_choosing_direction_words() {
    use rain_app::sheet_actions::SheetMenuAction;
    use rain_app::sheet_filter::ColumnKind;
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nName\tAmount\nA\t1\nB\t2\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "B2");
    type_text(&mut app.rt, "abc");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.rt.update(|app, tx| {
        app.open_column_heading_menu(1, [300.0, 100.0], tx);
        app.run_sheet_menu_action(SheetMenuAction::SortMultiple, tx);
    });
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.sort_dialog.is_none());
    app.gate.open_edits();
    pump_until(&mut app.rt, "sort dialog", |app| {
        app.spreadsheet.sort_dialog.is_some()
    });
    let dialog = app.rt.state.spreadsheet.sort_dialog.clone().unwrap();
    assert_eq!(
        dialog.column_kind_for_level(&app.rt.state.spreadsheet, 0),
        Some(ColumnKind::Text)
    );
    stop(app);
}

#[test]
fn double_click_fill_waits_for_an_edit_that_extends_the_neighbouring_data() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t10\n2\t20\n3\t30\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "B4");
    type_text(&mut app.rt, "40");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    select_range(&mut app.rt, "A1", "A3");
    let h = element_rect(&app.rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    app.rt.pointer_move(hx, hy);
    app.rt.pointer_down(hx, hy);
    app.rt.pointer_up(hx, hy);
    app.rt.frame(1.0 / 60.0);
    app.rt.pointer_move(hx, hy);
    app.rt.pointer_down(hx, hy);
    app.rt.pointer_up(hx, hy);
    app.rt.frame(1.0 / 60.0);
    assert!(
        app.rt
            .state
            .spreadsheet
            .clipboard
            .pending_fill_to_data
            .is_some()
    );
    app.gate.open_edits();
    pump_until(&mut app.rt, "fill to data saved", |app| {
        app.spreadsheet
            .cell(3, 0)
            .is_some_and(|cell| cell.displayed == "4")
    });
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&rain_core::CellValue::Number(4.0))
    );
    assert!(!sheet.cells.contains_key(&CellRef::parse_a1("A5").unwrap()));
    stop(app);
}

#[test]
fn cmd_arrow_waits_for_an_edit_to_fill_the_next_cell() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n\n\n3\n4\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A2");
    type_text(&mut app.rt, "2");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "A4");
    assert_eq!(app.rt.state.spreadsheet.selection.anchor.row, 3);
    app.rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    app.rt.frame(1.0 / 60.0);
    assert_eq!(app.rt.state.spreadsheet.selection.anchor.row, 3);
    assert!(app.rt.state.spreadsheet.deferred_edge.is_some());
    app.gate.open_edits();
    pump_until(&mut app.rt, "cmd arrow after save", |app| {
        app.spreadsheet.selection.anchor.row == 1
            && app.spreadsheet.active_sheet_name() == Some("S")
    });
    stop(app);
}

#[test]
fn export_waits_for_an_earlier_edit_and_includes_it() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.gate.close_exports();
    app.rt.update(|app, _tx| {
        assert!(app.request_export());
    });
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.file_transfer.export_wait.is_some());
    assert_eq!(app.gate.exports_seen(), 0);
    app.gate.open_edits();
    wait_save_dialog(&mut app.rt);
    assert_eq!(app.gate.exports_seen(), 0);
    app.gate.open_exports();
    let dest = app.tmp.path().join("out.csv");
    app.rt
        .resolve_save_file_dialog(Some(SaveFileChoice {
            path: dest.clone(),
            filter_index: Some(1),
        }))
        .unwrap();
    pump_until(&mut app.rt, "export done", |app| {
        app.export_done_modal().is_some()
    });
    let csv = fs::read_to_string(&dest).unwrap();
    assert!(csv.contains("new"), "{csv}");
    stop(app);
}

#[test]
fn opening_a_link_to_a_cell_on_a_queued_new_sheet_waits_for_the_sheet() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.rt.update(|app, tx| {
        app.add_sheet(tx);
    });
    app.rt.frame(1.0 / 60.0);
    let target = CellRef::parse_a1("B2").unwrap();
    let p = path.clone();
    app.rt.update(move |app, _tx| {
        app.open_spreadsheet_at(p, Some("Sheet1"), Some(target));
    });
    app.rt.frame(1.0 / 60.0);
    assert!(app.rt.state.spreadsheet.sheet_notice.is_none());
    app.gate.open_edits();
    pump_until(&mut app.rt, "link target after save", |app| {
        app.spreadsheet.active_sheet_name() == Some("Sheet1")
            && app.spreadsheet.selection.anchor.row == 1
            && app.spreadsheet.selection.anchor.col == 1
    });
    assert!(app.rt.state.spreadsheet.sheet_notice.is_none());
    stop(app);
}

#[test]
fn deleting_an_open_sheet_waits_for_its_edit_to_save_into_trash() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    let p = path.clone();
    app.rt.update(move |app, _tx| app.delete_spreadsheet(p));
    app.rt.frame(1.0 / 60.0);
    assert!(app.tmp.path().join("S.sheet").is_file());
    assert_eq!(app.rt.state.spreadsheet.pending_deletes.len(), 1);
    app.gate.open_edits();
    pump_until(&mut app.rt, "delete after save", |app| {
        app.spreadsheet.pending_deletes.is_empty()
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    while app.tmp.path().join("S.sheet").is_file() {
        app.rt.frame(1.0 / 60.0);
        assert!(Instant::now() < deadline, "file was not deleted");
    }
    let trash = app.tmp.path().join(".rain/trash");
    let contents: Vec<String> = fs::read_dir(&trash)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap_or_default())
        .collect();
    assert!(
        contents.iter().any(|text| text.contains("new")),
        "trashed file did not include the saved edit: {contents:?}"
    );
    assert!(
        app.rt.state.spreadsheet.edit.failed_edits.is_empty()
            && app.rt.state.spreadsheet.edit.failed_edit.is_none()
    );
    stop(app);
}

#[test]
fn undo_right_after_typing_and_two_quick_undos_wait_in_order() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\none\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "two");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    send_cmd(&mut app.rt, 'z', false);
    app.gate.open_edits();
    let disk_path = app.tmp.path().join("S.sheet");
    pump_until(&mut app.rt, "undo after typing saved", |app| {
        app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
            && fs::read_to_string(&disk_path).is_ok_and(|disk| disk == initial)
    });
    assert!(app.rt.state.spreadsheet.edit.notice.is_none());
    stop(app);
}

#[test]
fn two_quick_undos_queue_behind_each_other() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\none\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "two");
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "three");
    send_key(&mut app.rt, Key::Enter);
    wait_saved(&mut app.rt);
    app.gate.close_edits();
    send_cmd(&mut app.rt, 'z', false);
    send_cmd(&mut app.rt, 'z', false);
    app.gate.open_edits();
    let disk_path = app.tmp.path().join("S.sheet");
    pump_until(&mut app.rt, "two undos done", |app| {
        app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
            && fs::read_to_string(&disk_path).is_ok_and(|disk| disk == initial)
    });
    assert!(app.rt.state.spreadsheet.edit.notice.is_none());
    stop(app);
}

#[test]
fn adding_and_renaming_sheets_queue_behind_edits() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.rt.update(|app, tx| app.add_sheet(tx));
    app.rt.frame(1.0 / 60.0);
    app.gate.open_edits();
    pump_until(&mut app.rt, "new sheet opens after save", |app| {
        app.spreadsheet.active_sheet_name() == Some("Sheet1")
    });
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(
        disk.contains("@sheet Sheet1") && disk.contains("new"),
        "{disk}"
    );
    stop(app);

    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    app.rt.update(|app, tx| {
        app.start_sheet_rename(0, tx);
        app.spreadsheet
            .chrome
            .rename
            .as_mut()
            .unwrap()
            .edit
            .replace_text("Data".to_owned());
        app.submit_sheet_rename(tx);
    });
    app.rt.frame(1.0 / 60.0);
    app.gate.open_edits();
    pump_until(&mut app.rt, "renamed sheet after save", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
    });
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    assert!(
        disk.contains("@sheet Data") && disk.contains("new"),
        "{disk}"
    );
    stop(app);
}

#[test]
fn moving_a_saved_spreadsheet_keeps_its_pending_edit() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nold\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    select(&mut app.rt, "A1");
    type_text(&mut app.rt, "new");
    send_key(&mut app.rt, Key::Enter);
    wait_edits(&app.gate, &mut app.rt, 1);
    let item = rain_core::VaultItemPath::Spreadsheet(path.clone());
    let folder = rain_core::FolderPath::new("Moved").unwrap();
    app.rt.update(|app, _tx| {
        app.move_item_to_folder(item, Some(&folder));
    });
    app.gate.open_edits();
    pump_until(&mut app.rt, "moved after save", |app| {
        app.spreadsheet
            .path
            .as_ref()
            .is_some_and(|path| path.as_str() == "Moved/S.sheet")
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
    });
    let disk = fs::read_to_string(app.tmp.path().join("Moved/S.sheet")).unwrap();
    assert!(disk.contains("new"), "{disk}");
    stop(app);
}

#[test]
fn undo_right_after_pasting_undoes_the_paste() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_copy_ready(&mut app.rt);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    send_cmd(&mut app.rt, 'z', false);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        app.rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        app.rt.frame(1.0 / 60.0);
        let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
        if disk == initial
            && app.rt.state.spreadsheet.edit.queue.is_empty()
            && app.rt.state.spreadsheet.edit.in_flight.is_none()
        {
            break;
        }
        assert!(Instant::now() < deadline, "paste was not undone: {disk}");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.rt.state.spreadsheet.edit.notice.is_none());
    stop(app);
}

#[test]
fn undo_pressed_while_copy_and_paste_are_pending_runs_after_the_paste() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_clipboards();
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_clipboards(&app.gate, &mut app.rt, 1);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    send_cmd(&mut app.rt, 'z', false);
    assert_eq!(app.rt.state.spreadsheet.clipboard.pending_pastes.len(), 1);
    assert_eq!(app.rt.state.spreadsheet.clipboard.deferred_history.len(), 1);
    app.gate.open_clipboards();
    let disk_path = app.tmp.path().join("S.sheet");
    pump_until(&mut app.rt, "quick paste then undo", |app| {
        app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.clipboard.pending_pastes.is_empty()
            && app.spreadsheet.clipboard.paste_reads_pending == 0
            && app.spreadsheet.clipboard.deferred_history.is_empty()
            && app
                .spreadsheet
                .edit
                .histories
                .get(&path)
                .is_some_and(|history| history.redo.len() == 1)
            && fs::read_to_string(&disk_path).is_ok_and(|disk| disk == initial)
    });
    assert!(app.rt.state.spreadsheet.edit.notice.is_none());
    stop(app);
}

#[test]
fn two_quick_pastes_and_cut_then_paste_twice_do_not_error() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'c', false);
    wait_copy_ready(&mut app.rt);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    send_cmd(&mut app.rt, 'v', false);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        app.rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        app.rt.frame(1.0 / 60.0);
        let undo = app
            .rt
            .state
            .spreadsheet
            .edit
            .histories
            .get(&path)
            .map_or(0, |history| history.undo.len());
        if undo >= 2
            && app.rt.state.spreadsheet.edit.queue.is_empty()
            && app.rt.state.spreadsheet.edit.in_flight.is_none()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "two pastes did not both save: undo={undo} notice={:?}",
            app.rt.state.spreadsheet.edit.notice
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.rt.state.spreadsheet.edit.notice.is_none());
    stop(app);

    let mut app = start_gated_app(&[("S.sheet", initial)], true);
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    select(&mut app.rt, "A1");
    send_cmd(&mut app.rt, 'x', false);
    wait_copy_ready(&mut app.rt);
    select(&mut app.rt, "C1");
    send_cmd(&mut app.rt, 'v', false);
    send_cmd(&mut app.rt, 'v', false);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        app.rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        app.rt.frame(1.0 / 60.0);
        if app.rt.state.spreadsheet.edit.queue.is_empty()
            && app.rt.state.spreadsheet.edit.in_flight.is_none()
            && app.rt.state.spreadsheet.edit.notice.is_some()
        {
            break;
        }
        if app.rt.state.spreadsheet.edit.queue.is_empty()
            && app.rt.state.spreadsheet.edit.in_flight.is_none()
            && app
                .rt
                .state
                .spreadsheet
                .edit
                .histories
                .get(&path)
                .map_or(0, |h| h.undo.len())
                >= 1
        {
            std::thread::sleep(Duration::from_millis(30));
            break;
        }
        assert!(Instant::now() < deadline, "cut then paste twice stalled");
        std::thread::sleep(Duration::from_millis(5));
    }
    let notice = app.rt.state.spreadsheet.edit.notice.clone();
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    let sheet = rain_core::Spreadsheet::parse(&disk).unwrap();
    let cells = &sheet.sheet("S").unwrap().cells;
    assert!(notice.is_none(), "cut then paste twice said: {notice:?}");
    assert!(!cells.contains_key(&CellRef::parse_a1("A1").unwrap()));
    assert_eq!(
        cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    stop(app);
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn parse_random_seed(raw: &str) -> Result<u64, String> {
    let raw = raw.trim();
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|err| format!("invalid seed {raw:?}: {err}"))
    } else {
        raw.parse::<u64>()
            .map_err(|err| format!("invalid seed {raw:?}: {err}"))
    }
}

fn random_action_sequence(seed: u64) -> Vec<(Key, Mods)> {
    let mut state = seed;
    let mut next = || splitmix64(&mut state);
    let len = 5 + (next() % 10) as usize;
    let words = [
        "5", "7", "12", "42", "a", "b", "cat", "word", "hello", "0", "3.5",
    ];
    let mut actions = Vec::new();
    while actions.len() < len {
        match next() % 83 {
            0..=32 => {
                let word = words[(next() % words.len() as u64) as usize];
                if next() % 4 == 0 {
                    actions.push((Key::Text(word.to_owned()), Mods::default()));
                } else {
                    for ch in word.chars() {
                        actions.push((Key::Text(ch.to_string()), Mods::default()));
                    }
                }
            }
            33..=39 => {
                let shift = next() % 4 == 0;
                actions.push((
                    Key::Enter,
                    Mods {
                        shift,
                        ..Mods::default()
                    },
                ));
            }
            40..=45 => {
                let shift = next() % 4 == 0;
                actions.push((
                    Key::Tab,
                    Mods {
                        shift,
                        ..Mods::default()
                    },
                ));
            }
            46..=60 => {
                let key = match next() % 4 {
                    0 => Key::Left,
                    1 => Key::Right,
                    2 => Key::Up,
                    _ => Key::Down,
                };
                let shift = next() % 4 == 0;
                actions.push((
                    key,
                    Mods {
                        shift,
                        ..Mods::default()
                    },
                ));
            }
            61..=68 => actions.push((Key::Backspace, Mods::default())),
            69..=72 => actions.push((Key::Delete, Mods::default())),
            73..=76 => actions.push((Key::Function(2), Mods::default())),
            77..=79 => actions.push((Key::Home, Mods::default())),
            _ => actions.push((Key::End, Mods::default())),
        }
    }
    if next() % 100 < 40 {
        let clip = match next() % 6 {
            0 => (Key::Command('c'), false),
            1 => (Key::Command('x'), false),
            2 => (Key::Command('v'), false),
            3 => (Key::Command('z'), false),
            4 => (Key::Command('z'), true),
            _ => (Key::Command('a'), false),
        };
        actions.push((
            clip.0,
            Mods {
                cmd: true,
                shift: clip.1,
                ..Mods::default()
            },
        ));
    }
    actions
}

fn random_table() -> String {
    let mut out = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n".to_owned();
    for row in 0..50 {
        let mut cells = Vec::new();
        for col in 0..6 {
            let cell = match (row, col) {
                (0..=5, 5) => format!("=B{}+{}", row + 1, col + 1),
                (_, 5) => format!("=SUM(B{}:B{})", row + 1, row + 1),
                (_, 1) => format!("{}", row * 10 + col),
                (_, 3) => format!("{}", row + col),
                (_, 0) | (_, 2) | (_, 4) => {
                    if row % 2 == 0 {
                        format!("text{row}c{col}")
                    } else {
                        format!("w{row}-{col}")
                    }
                }
                _ => String::new(),
            };
            cells.push(cell);
        }
        out.push_str(&cells.join("\t"));
        out.push('\n');
    }
    out
}

fn sheet_clipboard_idle(app: &RainApp) -> bool {
    let clip = &app.spreadsheet.clipboard;
    clip.pending_copy.is_none()
        && clip.copy_request.is_none()
        && clip.pending_write.is_none()
        && !clip.write_dispatched
        && clip.pending_pastes.is_empty()
        && clip.paste_reads_pending == 0
        && clip.deferred_history.is_empty()
}

fn sheet_compare_idle(app: &RainApp) -> bool {
    let edit = &app.spreadsheet.edit;
    let clip = &app.spreadsheet.clipboard;
    edit.queue.is_empty()
        && edit.in_flight.is_none()
        && edit.pending_conflict_check.is_none()
        && edit.pending_load.is_none()
        && edit.kept_input.is_empty()
        && edit.kept_paste_wait.is_none()
        && edit.kept_paste_ready.is_none()
        && !edit.replaying_kept
        && clip.pending_copy.is_none()
        && clip.copy_request.is_none()
        && clip.pending_write.is_none()
        && !clip.write_dispatched
        && clip.pending_pastes.is_empty()
        && clip.paste_reads_pending == 0
        && clip.deferred_history.is_empty()
        && edit.failed_edits.is_empty()
        && edit.conflicts.is_empty()
        && app.spreadsheet.chrome.result_refusal.is_none()
        && app.spreadsheet.cell_contents_known(CellRef::new(
            app.spreadsheet.selection.anchor.row as u32 + 1,
            app.spreadsheet.selection.anchor.col as u32 + 1,
        ))
}

#[test]
fn random_type_ahead_matches_fully_loaded_app() {
    let seed_env = std::env::var("RAIN_SHEET_RANDOM_SEED").ok();
    let runs_env = std::env::var("RAIN_SHEET_RANDOM_RUNS").ok();
    let configured_seed = seed_env
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| parse_random_seed(raw).unwrap_or_else(|err| panic!("{err}")));
    let runs = runs_env
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            raw.parse::<usize>()
                .unwrap_or_else(|err| panic!("invalid RAIN_SHEET_RANDOM_RUNS {raw:?}: {err}"))
        })
        .unwrap_or_else(|| if configured_seed.is_some() { 1 } else { 4 })
        .max(1);
    let base_seed = configured_seed.unwrap_or(0x7f4a_7c15_3c6e_f372);
    let table = random_table();
    let mut seeds = Vec::with_capacity(runs);
    let mut mix_state = base_seed;
    for index in 0..runs {
        let seed = if index == 0 {
            base_seed
        } else {
            splitmix64(&mut mix_state)
        };
        seeds.push(seed);
    }
    for seed in seeds {
        let mut seq_state = seed ^ 0xa5a5_5a5a_1234_5678;
        let start_row = 4 + (splitmix64(&mut seq_state) % 8) as usize;
        let start_col = (splitmix64(&mut seq_state) % 5) as usize;
        let actions = random_action_sequence(splitmix64(&mut seq_state));
        let start_addr = CellRef::new(start_row as u32 + 1, start_col as u32 + 1).to_a1();
        let files = [("Data.sheet", table.as_str())];

        let mut loaded = start_gated_app_with(&files, true, None, false);
        let loaded_path = SpreadsheetPath::new("Data.sheet").unwrap();
        open_overview(&mut loaded.rt, &loaded_path);
        pump_until(&mut loaded.rt, "loaded visible cells", |app| {
            app.spreadsheet.visible_cells_loaded()
        });
        select(&mut loaded.rt, "A41");
        pump_until(&mut loaded.rt, "loaded second block", |app| {
            app.spreadsheet
                .cell_contents_known(CellRef::parse_a1("A41").unwrap())
        });
        select(&mut loaded.rt, &start_addr);
        pump_until(&mut loaded.rt, "loaded start cell", |app| {
            app.spreadsheet
                .cell_contents_known(CellRef::parse_a1(&start_addr).unwrap())
        });
        loaded.rt.update(|_app, tx| tx.focus("sheet-grid", false));
        loaded.rt.frame(1.0 / 60.0);

        let mut gated = start_gated_app_with(&files, true, Some(seed), false);
        let gated_path = SpreadsheetPath::new("Data.sheet").unwrap();
        open_overview(&mut gated.rt, &gated_path);
        select(&mut gated.rt, &start_addr);
        gated.rt.update(|_app, tx| tx.focus("sheet-grid", false));
        gated.rt.frame(1.0 / 60.0);

        loaded.clipboard.set_text("7");
        gated.clipboard.set_text("7");
        loaded.rt.frame(1.0 / 60.0);

        for (index, (key, mods)) in actions.iter().enumerate() {
            loaded.rt.key(KeyEvent {
                key: key.clone(),
                mods: *mods,
            });
            loaded.rt.frame(1.0 / 60.0);
            gated.rt.key(KeyEvent {
                key: key.clone(),
                mods: *mods,
            });
            gated.rt.frame(1.0 / 60.0);
            let clip_deadline = Instant::now() + Duration::from_secs(4);
            while !sheet_clipboard_idle(&loaded.rt.state) || !sheet_clipboard_idle(&gated.rt.state)
            {
                loaded.rt.update(|state, _tx| {
                    state.drain_messages();
                    state.pump_sheet_edits();
                });
                loaded.rt.frame(1.0 / 60.0);
                gated.rt.update(|state, _tx| {
                    state.drain_messages();
                    state.pump_sheet_edits();
                });
                gated.rt.frame(1.0 / 60.0);
                assert!(
                    Instant::now() < clip_deadline,
                    "seed {seed} start {start_addr} actions {actions:?}: clipboard did not settle after {index} {key:?}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            if index + 2 < actions.len() && splitmix64(&mut seq_state).is_multiple_of(3) {
                std::thread::sleep(Duration::from_millis(splitmix64(&mut seq_state) % 5));
            }
        }

        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            loaded.rt.update(|state, _tx| {
                state.drain_messages();
                state.pump_sheet_edits();
            });
            loaded.rt.frame(1.0 / 60.0);
            gated.rt.update(|state, _tx| {
                state.drain_messages();
                state.pump_sheet_edits();
            });
            gated.rt.frame(1.0 / 60.0);
            if sheet_compare_idle(&loaded.rt.state) && sheet_compare_idle(&gated.rt.state) {
                break;
            }
            if Instant::now() >= deadline {
                panic!(
                    "seed {seed} did not settle: start={start_addr} actions={actions:?} loaded(pending={} kept={} paste_wait={} mode={:?} queue={} inflight={}) gated(pending={} kept={} paste_wait={} mode={:?} queue={} inflight={})",
                    loaded.rt.state.spreadsheet.edit.pending_load.is_some(),
                    loaded.rt.state.spreadsheet.edit.kept_input.len(),
                    loaded.rt.state.spreadsheet.edit.kept_paste_wait.is_some(),
                    loaded.rt.state.spreadsheet.edit.mode,
                    loaded.rt.state.spreadsheet.edit.queue.len(),
                    loaded.rt.state.spreadsheet.edit.in_flight.is_some(),
                    gated.rt.state.spreadsheet.edit.pending_load.is_some(),
                    gated.rt.state.spreadsheet.edit.kept_input.len(),
                    gated.rt.state.spreadsheet.edit.kept_paste_wait.is_some(),
                    gated.rt.state.spreadsheet.edit.mode,
                    gated.rt.state.spreadsheet.edit.queue.len(),
                    gated.rt.state.spreadsheet.edit.in_flight.is_some(),
                );
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let loaded_disk = fs::read_to_string(loaded.tmp.path().join("Data.sheet")).unwrap();
        let gated_disk = fs::read_to_string(gated.tmp.path().join("Data.sheet")).unwrap();
        assert_eq!(
            gated_disk, loaded_disk,
            "seed {seed} start {start_addr} actions {actions:?}: files differ"
        );
        let le = &loaded.rt.state.spreadsheet.edit;
        let ge = &gated.rt.state.spreadsheet.edit;
        assert_eq!(
            ge.mode, le.mode,
            "seed {seed} start {start_addr} actions {actions:?}: mode differs"
        );
        stop(gated);
        stop(loaded);
    }
}

#[test]
fn a_refresh_keeps_formats_widths_and_frozen_rows_that_are_still_saving() {
    let mut app = start_gated_app(&[("S.sheet", HELLO)], true);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_overview(&mut app.rt, &path);
    pump_until(&mut app.rt, "cells loaded", |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    app.gate.close_edits();
    let ops = vec![
        rain_core::EditOp::Format {
            sheet: "S".into(),
            range: rain_core::FormatRange::Cells(rain_core::CellRange::parse_a1("A1").unwrap()),
            format: rain_core::CellFormat {
                bold: Some(true),
                ..Default::default()
            },
            restore: None,
        },
        rain_core::EditOp::SetColumnWidths {
            sheet: "S".into(),
            widths: vec![rain_core::ColumnWidth {
                column: 2,
                width: Some(200),
            }],
            restore: None,
        },
        rain_core::EditOp::SetFrozen {
            sheet: "S".into(),
            frozen: rain_core::FrozenPanes {
                rows: 1,
                columns: 0,
            },
            restore: None,
        },
    ];
    let pending = path.clone();
    app.rt.update(move |app, _tx| {
        for op in ops {
            app.enqueue_sheet_ops(pending.clone(), vec![op]);
        }
    });
    let shown = |app: &RainApp| {
        let sheet = app.spreadsheet.active_sheet_overview().unwrap();
        (
            sheet.format_rules.len(),
            sheet.column_widths.get(&2).copied(),
            sheet.frozen.rows,
        )
    };
    assert_eq!(shown(&app.rt.state), (1, Some(200), 1));

    // Somebody else's edit refreshes the overview, which knows nothing of the three yet.
    let current = app
        .tokio_rt
        .block_on(app.direct.read_spreadsheet(&path))
        .unwrap();
    let other = app
        .tokio_rt
        .block_on(app.direct.edit_spreadsheet(
            &path,
            &rain_core::EditBatch {
                base_rev: current.rev,
                ops: vec![rain_core::EditOp::ClearCells {
                    sheet: "S".into(),
                    cells: serde_json::from_str("[\"B1\"]").unwrap(),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
    pump_until(&mut app.rt, "overview refreshed", |app| {
        app.spreadsheet
            .overview
            .as_ref()
            .is_some_and(|overview| overview.rev >= other.rev)
    });
    assert_eq!(shown(&app.rt.state), (1, Some(200), 1));

    app.gate.open_edits();
    wait_saved(&mut app.rt);
    let disk = fs::read_to_string(app.tmp.path().join("S.sheet")).unwrap();
    for part in ["@format A1 bold", "B=200", "@frozen rows=1"] {
        assert!(disk.contains(part), "{part} saved: {disk}");
    }
    stop(app);
}
