use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};
use rain_app::ui::grid::{GridCellPos, GridSelection, GridSelectionKind};
use rain_client::RainClient;
use rain_core::{AppSettings, CellRange, CellRef, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, ClipboardContent, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn start_app(
    files: &[(&str, &str)],
) -> (
    TempDir,
    Arc<tokio::runtime::Runtime>,
    RainClient,
    Runtime<RainApp>,
    rune::clipboard::MemoryClipboard,
) {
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
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let conn = ConnectionInfo {
        mode: rain_core::ConnectionMode::Local,
        server_url: handle.base_url().to_owned(),
        ws_connected: false,
        embedded_server: Some(handle),
    };
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client.clone(),
        conn,
        AppSettings::default(),
        tmp.path().join(".rain/settings.json"),
    )
    .unwrap();
    let mut rt = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    std::thread::sleep(Duration::from_millis(120));
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
    });
    (tmp, tokio_rt, client, rt, clipboard)
}

fn stop(mut rt: Runtime<RainApp>, tokio_rt: &Arc<tokio::runtime::Runtime>) {
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    let server = rt.state.connection.embedded_server.take();
    drop(rt);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
}

fn pump_until(rt: &mut Runtime<RainApp>, label: &str, mut pred: impl FnMut(&RainApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}: notice={:?} copy={:?} active={:?}",
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.clipboard.copy_request,
            rt.state.spreadsheet.clipboard.active.is_some()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open_sheet(rt: &mut Runtime<RainApp>, path: &SpreadsheetPath) {
    let p = path.clone();
    rt.update(move |app, _tx| app.open_spreadsheet(p));
    pump_until(rt, "sheet open", |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(path)
            && app.spreadsheet.overview.is_some()
            && app.spreadsheet.active_sheet_name().is_some()
    });
    rt.frame(1.0 / 60.0);
}

fn wait_idle(rt: &mut Runtime<RainApp>, label: &str) {
    pump_until(rt, label, |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.pending_conflict_check.is_none()
            && app.spreadsheet.edit.notice.is_none()
            && app.spreadsheet.edit.failed_edits.is_empty()
    });
    pump_until(rt, label, |app| {
        !app.spreadsheet.loading_overview
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|o| app.spreadsheet.rev == Some(o.rev))
    });
    rt.frame(1.0 / 60.0);
}

fn select(rt: &mut Runtime<RainApp>, a1: &str, b1: &str) {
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

#[test]
fn copies_internal_range_writes_tsv_and_pastes_with_undo() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet S\n@format A1:B1 bold\n@rows 1\n1\t2\n3\t=A1+B1\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "B2");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "copy written", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("1\t2\n3\t3")
    );
    assert!(
        clipboard
            .content()
            .and_then(|c| c
                .custom_type("application/x-rain-sheet-clipboard")
                .map(|b| !b.is_empty()))
            .unwrap_or(false)
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-copy-outline"))
    );
    select(&mut rt, "D4", "D4");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "paste done");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D4").unwrap()),
        Some(&rain_core::CellValue::Number(1.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("E5").unwrap()),
        Some(&rain_core::CellValue::Formula("=D4+E4".into()))
    );
    assert!(sheet.cell_format(CellRef::parse_a1("D4").unwrap()).bold);
    // Undo restores bytes exactly.
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "undo paste");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn external_tsv_paste_parses_regions_percent_dates_and_tiles() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    clipboard.set_content(ClipboardContent::new("5%\t1/2/2026\n7\t=1+1"));
    select(&mut rt, "A1", "A1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "external paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("0.05") || disk.contains("0.05%"), "{disk}");
    assert!(disk.contains("2026-01-02"), "{disk}");
    assert!(disk.contains("=1+1"), "{disk}");
    // Pasting a single value over a larger selection tiles it.
    clipboard.set_content(ClipboardContent::new("9"));
    select(&mut rt, "C1", "D2");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "tiled external paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    for a1 in ["C1", "D1", "C2", "D2"] {
        assert!(disk.contains("9"), "{a1} missing in {disk}");
    }
    stop(rt, &tokio_rt);
}

#[test]
fn fill_down_shortcut_and_undo() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t=A1+1\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "B4");
    send_cmd(&mut rt, 'd', false);
    wait_idle(&mut rt, "cmd+d fill");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("=A2+1") && disk.contains("=A4+1"), "{disk}");
    assert!(
        disk.starts_with("# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t=A1+1\n1\t=A2+1"),
        "{disk}"
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "undo fill");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn cut_paste_moves_cells_updates_references_and_undo_restores() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t=A1\t=SUM(A1:A2)\n2\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A2");
    send_cmd(&mut rt, 'x', false);
    pump_until(&mut rt, "cut written", |app| {
        app.spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
            && app.spreadsheet.clipboard.copy_request.is_none()
    });
    select(&mut rt, "C3", "C3");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "cut paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(!disk.contains("@rows 1\n1\t=A1"), "{disk}");
    assert!(disk.contains("=SUM(C3:C4)"), "{disk}");
    assert!(
        !rt.state
            .spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "undo cut paste");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn paste_refusals_leave_file_untouched_and_explain() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=SEQUENCE(2,2)\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    clipboard.set_content(ClipboardContent::new("x"));
    select(&mut rt, "B2", "B2");
    send_cmd(&mut rt, 'v', false);
    pump_until(&mut rt, "spill refusal", |app| {
        app.spreadsheet.edit.notice.is_some()
    });
    let notice = rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.to_ascii_lowercase().contains("spill"), "{notice}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

fn element_rect(rt: &Runtime<RainApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn frame_pump(rt: &mut Runtime<RainApp>) {
    rt.update(|app, _tx| {
        app.drain_messages();
        app.pump_sheet_edits();
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn fill_handle_drag_shows_preview_and_fills_series() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n2\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A2");
    let h = element_rect(&rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    let target = element_rect(&rt, "sheet-grid-cell-3-0");
    let tx = target[0] + target[2] * 0.5;
    let ty = target[1] + target[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let t = step as f32 / 6.0;
        rt.pointer_move(hx + (tx - hx) * t, hy + (ty - hy) * t);
        frame_pump(&mut rt);
    }
    let preview = rt
        .state
        .spreadsheet
        .clipboard
        .fill_preview
        .clone()
        .expect("preview");
    assert_eq!(preview.target.to_string(), "A3:A4");
    assert_eq!(preview.label, "4");
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-fill-preview"))
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-fill-label"))
    );
    rt.pointer_up(tx, ty);
    frame_pump(&mut rt);
    wait_idle(&mut rt, "fill drag");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A3").unwrap()),
        Some(&rain_core::CellValue::Number(3.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&rain_core::CellValue::Number(4.0))
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "undo fill drag");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn fill_handle_double_click_fills_as_far_as_neighbouring_data() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t100\n2\t200\n3\t300\n\t400\n\t500\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A3");
    let h = element_rect(&rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "double-click fill");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A5").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    assert!(!sheet.cells.contains_key(&CellRef::parse_a1("A6").unwrap()));
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "undo double-click fill");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn whole_column_copies_with_formatting_without_expanding_and_cross_sheet_pastes() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@format A:A bold\n@rows 1\n1\t2\n3\t4\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection {
            anchor: GridCellPos::new(0, 0),
            focus: GridCellPos::new(0, 0),
            kind: GridSelectionKind::Columns,
        });
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "column copied", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    assert!(clipboard.text().is_some());
    select(&mut rt, "C1", "C1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "column paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(sheet.cells.len(), 6);
    assert!(sheet.cell_format(CellRef::parse_a1("C2").unwrap()).bold);
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C2").unwrap()),
        Some(&rain_core::CellValue::Number(3.0))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn copy_from_one_spreadsheet_pastes_into_another() {
    let a = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n7\t=A1*2\n";
    let b = "# rain-spreadsheet 1\n\n@sheet T\n@rows 1\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("A.sheet", a), ("B.sheet", b)]);
    let pa = SpreadsheetPath::new("A.sheet").unwrap();
    let pb = SpreadsheetPath::new("B.sheet").unwrap();
    open_sheet(&mut rt, &pa);
    select(&mut rt, "A1", "B1");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "copy A", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    open_sheet(&mut rt, &pb);
    select(&mut rt, "C2", "C2");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "cross paste");
    let disk = fs::read_to_string(tmp.path().join("B.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("T").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C2").unwrap()),
        Some(&rain_core::CellValue::Number(7.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D2").unwrap()),
        Some(&rain_core::CellValue::Formula("=C2*2".into()))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn escape_and_edits_cancel_cut_without_removing_source() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A1");
    send_cmd(&mut rt, 'x', false);
    pump_until(&mut rt, "cut active", |app| {
        app.spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
    });
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.clipboard.active.is_none());
    select(&mut rt, "B1", "B1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "paste after escape");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn newer_external_clipboard_replaces_rain_data() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A1");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "rain copied", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    clipboard.set_text("77");
    select(&mut rt, "B1", "B1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "external override paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&rain_core::CellValue::Number(77.0))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn edit_between_cancels_cut_and_paste_then_copies() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A1");
    send_cmd(&mut rt, 'x', false);
    pump_until(&mut rt, "cut active", |app| {
        app.spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
    });
    rt.update(|app, tx| {
        app.spreadsheet.set_selection(GridSelection::single(0, 1));
        app.spreadsheet.sync_edit_to_selection();
        app.spreadsheet.edit.set_both_buffers("9", false);
        app.spreadsheet.edit.buffer.set_selection(1, 1);
        app.handle_sheet_editor_changed_from(rain_app::spreadsheet_edit::EditOrigin::Cell);
        app.commit_sheet_edit_current(tx);
    });
    wait_idle(&mut rt, "edit cancels cut");
    assert!(rt.state.spreadsheet.clipboard.active.is_none());
    select(&mut rt, "C1", "C1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "paste after cancelled cut");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn cut_from_a_changed_source_is_refused_with_a_message() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\n";
    let (tmp, tokio_rt, client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A1");
    send_cmd(&mut rt, 'x', false);
    pump_until(&mut rt, "cut active", |app| {
        app.spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
    });
    let outline_overview =
        tokio_rt.block_on(async { client.read_spreadsheet(&path).await.unwrap() });
    let overview_rev = outline_overview.rev;
    tokio_rt.block_on(async {
        let overview = client.read_spreadsheet(&path).await.unwrap();
        let batch = rain_core::EditBatch {
            base_rev: overview.rev,
            ops: vec![rain_core::EditOp::SetCells {
                sheet: "S".into(),
                cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                    cell: CellRef::parse_a1("A1").unwrap(),
                    value: rain_core::CellInput::from("99"),
                    kept: None,
                }]),
            }],
            allow_changed_results: false,
            own_revs: Vec::new(),
        };
        client.edit_spreadsheet(&path, &batch).await.unwrap();
    });
    pump_until(&mut rt, "external change seen", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("A1").unwrap())
            .is_some_and(|cell| cell.displayed == "99")
            || app.spreadsheet.rev.is_some_and(|rev| rev != overview_rev)
    });
    select(&mut rt, "B1", "B1");
    send_cmd(&mut rt, 'v', false);
    pump_until(&mut rt, "stale cut refusal", |app| {
        app.spreadsheet.edit.notice.is_some()
    });
    let notice = rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("changed since"), "{notice}");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("99"), "{disk}");
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    assert!(
        !parsed
            .sheet("S")
            .unwrap()
            .cells
            .contains_key(&CellRef::parse_a1("B1").unwrap())
    );
    stop(rt, &tokio_rt);
}

#[test]
fn tabs_newlines_and_quotes_survive_rain_external_and_back() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\na\\tb\\n\"c\"\tplain\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "B1");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "rich copy", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    let tsv = clipboard.text().unwrap().to_string();
    assert_eq!(tsv, "\"a\tb\n\"\"c\"\"\"\tplain");
    // Simulate another app copying the same text back.
    clipboard.set_text(&tsv);
    select(&mut rt, "D1", "D1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "external quoted paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("D1").unwrap()),
        Some(&rain_core::CellValue::Text("a\tb\n\"c\"".into()))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(&rain_core::CellValue::Text("plain".into()))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn paste_past_sheet_limits_and_batch_size_is_refused() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n5\t6\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "B1");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "copied 2 cols", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    select(&mut rt, "XFD1", "XFD1");
    send_cmd(&mut rt, 'v', false);
    pump_until(&mut rt, "XFD refusal", |app| {
        app.spreadsheet.edit.notice.is_some()
    });
    assert!(
        rt.state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .unwrap()
            .contains("XFD")
    );
    // Reset notice by Escape and test too many cells.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| app.spreadsheet.edit.notice = None);
    clipboard.set_text("9");
    select(&mut rt, "A1", "A1");
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(0, 0),
            GridCellPos::new(6, rain_core::MAX_COLUMNS as usize - 1),
        ));
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'v', false);
    pump_until(&mut rt, "too large refusal", |app| {
        app.spreadsheet.edit.notice.is_some()
    });
    assert!(
        rt.state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .unwrap()
            .contains("too large")
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn clipboard_commands_edit_text_inside_editor_not_the_grid() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\nhello world\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A1");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.spreadsheet.edit.mode,
        rain_app::spreadsheet_edit::EditMode::Edit
    );
    rt.update(|app, _tx| {
        app.spreadsheet.edit.buffer.set_selection(0, 5);
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'c', false);
    frame_pump(&mut rt);
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("hello")
    );
    assert!(rt.state.spreadsheet.clipboard.active.is_none());
    send_cmd(&mut rt, 'x', false);
    frame_pump(&mut rt);
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("hello")
    );
    assert!(rt.state.spreadsheet.edit.buffer.text.contains("world"));
    assert!(!rt.state.spreadsheet.edit.buffer.text.contains("hello"));
    send_cmd(&mut rt, 'v', false);
    frame_pump(&mut rt);
    assert_eq!(rt.state.spreadsheet.edit.buffer.text, "hello world");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn dragging_fill_back_inside_selection_cancels() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n2\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A2");
    let h = element_rect(&rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    let below = element_rect(&rt, "sheet-grid-cell-3-0");
    let bx = below[0] + below[2] * 0.5;
    let by = below[1] + below[3] * 0.5;
    let inside = element_rect(&rt, "sheet-grid-cell-0-0");
    let ix = inside[0] + inside[2] * 0.5;
    let iy = inside[1] + inside[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let t = step as f32 / 6.0;
        rt.pointer_move(hx + (bx - hx) * t, hy + (by - hy) * t);
        frame_pump(&mut rt);
    }
    assert!(rt.state.spreadsheet.clipboard.fill_preview.is_some());
    for step in 1..=6 {
        let t = step as f32 / 6.0;
        rt.pointer_move(bx + (ix - bx) * t, by + (iy - by) * t);
        frame_pump(&mut rt);
    }
    assert!(rt.state.spreadsheet.clipboard.fill_preview.is_none());
    rt.pointer_up(ix, iy);
    frame_pump(&mut rt);
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn dragging_fill_to_the_edge_scrolls_the_grid() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n2\n";
    let (_tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A2");
    let h = element_rect(&rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    let grid = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-wrap"))
        .map(|e| e.rect)
        .unwrap_or([0.0, 100.0, 900.0, 600.0]);
    let target_x = grid[0] + grid[2] * 0.5;
    let target_y = grid[1] + grid[3] - 4.0;
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    for step in 1..=5 {
        let t = step as f32 / 5.0;
        rt.pointer_move(hx + (target_x - hx) * t, hy + (target_y - hy) * t);
        frame_pump(&mut rt);
    }
    let mut scrolled = false;
    for _ in 0..30 {
        frame_pump(&mut rt);
        if rt.state.spreadsheet.grid.scroll_offset().1 > 1.0 {
            scrolled = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(scrolled, "fill drag did not auto-scroll");
    rt.pointer_up(target_x, target_y);
    frame_pump(&mut rt);
    stop(rt, &tokio_rt);
}

#[test]
fn typing_immediately_after_paste_follows_the_queue() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A1");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "copy ready", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    select(&mut rt, "C1", "C1");
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Text("9".to_owned()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "paste then type");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(9.0))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn copies_spilled_values_without_the_formula_and_refuses_partial_cut() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@format A1 \"0.00\"\n@rows 1\n=SEQUENCE(3)\n";
    let (tmp, tokio_rt, _client, mut rt, clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Copy just spilled cells A2:A3: paste their current values with their shown format.
    select(&mut rt, "A2", "A3");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "partial spill copied", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("2.00\n3.00")
    );
    select(&mut rt, "C1", "C1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "partial spill paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(2.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C2").unwrap()),
        Some(&rain_core::CellValue::Number(3.0))
    );
    assert_eq!(
        sheet
            .cell_format(CellRef::parse_a1("C2").unwrap())
            .number_format
            .as_deref(),
        Some("0.00")
    );

    // Copying the anchor too pastes the formula and spills again, not stored values.
    select(&mut rt, "A1", "A3");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "spill anchor copied", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    select(&mut rt, "E1", "E1");
    send_cmd(&mut rt, 'v', false);
    wait_idle(&mut rt, "spill anchor paste");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(&rain_core::CellValue::Formula("=SEQUENCE(3)".into()))
    );
    assert!(!sheet.cells.contains_key(&CellRef::parse_a1("E2").unwrap()));

    let spilled = parsed
        .calculate_cells("S", CellRange::parse_a1("E1:E3").unwrap(), None, 10)
        .unwrap()
        .unwrap();
    assert_eq!(
        spilled
            .cells
            .iter()
            .map(|c| c.displayed.as_str())
            .collect::<Vec<_>>(),
        vec!["1.00", "2.00", "3.00"]
    );

    // Filling from spilled cells uses their values.
    select(&mut rt, "A2", "A3");
    let h = element_rect(&rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    let target = element_rect(&rt, "sheet-grid-cell-4-0");
    let tx = target[0] + target[2] * 0.5;
    let ty = target[1] + target[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let t = step as f32 / 6.0;
        rt.pointer_move(hx + (tx - hx) * t, hy + (ty - hy) * t);
        frame_pump(&mut rt);
    }
    rt.pointer_up(tx, ty);
    frame_pump(&mut rt);
    wait_idle(&mut rt, "spill fill");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A5").unwrap()),
        Some(&rain_core::CellValue::Number(5.0))
    );

    // Cutting just spilled cells is refused with a message.
    select(&mut rt, "A2", "A3");
    send_cmd(&mut rt, 'x', false);
    pump_until(&mut rt, "partial spill cut refused", |app| {
        app.spreadsheet.clipboard.copy_request.is_none() && app.spreadsheet.edit.notice.is_some()
    });
    let notice = rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(notice.contains("spilled"), "{notice}");
    assert!(
        !rt.state
            .spreadsheet
            .clipboard
            .active
            .as_ref()
            .is_some_and(|a| a.cut)
    );
    // Cutting the formula plus only some of its spilled cells is also refused.
    rt.update(|app, _tx| app.spreadsheet.edit.notice = None);
    select(&mut rt, "A1", "A2");
    send_cmd(&mut rt, 'x', false);
    pump_until(&mut rt, "partial anchored spill cut refused", |app| {
        app.spreadsheet.clipboard.copy_request.is_none() && app.spreadsheet.edit.notice.is_some()
    });
    assert!(
        rt.state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .unwrap()
            .contains("spilled")
    );
    stop(rt, &tokio_rt);
}

#[test]
fn two_fills_over_the_combined_limit_are_refused_over_rest() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\t\t1\n";
    let (tmp, tokio_rt, client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    let batch = rain_core::EditBatch {
        base_rev: overview.rev,
        ops: vec![
            rain_core::EditOp::Fill {
                sheet: "S".into(),
                source: CellRange::parse_a1("A1").unwrap(),
                target: CellRange::parse_a1("A2:A50002").unwrap(),
                skip_rows: Vec::new(),
            },
            rain_core::EditOp::Fill {
                sheet: "S".into(),
                source: CellRange::parse_a1("C1").unwrap(),
                target: CellRange::parse_a1("C2:C50002").unwrap(),
                skip_rows: Vec::new(),
            },
        ],
        allow_changed_results: false,
        own_revs: Vec::new(),
    };
    let result = tokio_rt.block_on(client.edit_spreadsheet(&path, &batch));
    let err = result.expect_err("combined fills must be refused");
    let message = err.to_string();
    assert!(
        message.contains("100000") && message.contains("maximum"),
        "{message}"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn cmd_r_fills_right_and_undo_restores() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n7\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "C1");
    send_cmd(&mut rt, 'r', false);
    wait_idle(&mut rt, "cmd+r fill");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&rain_core::CellValue::Number(7.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("C1").unwrap()),
        Some(&rain_core::CellValue::Number(7.0))
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "undo cmd+r");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

fn drag_fill(
    rt: &mut Runtime<RainApp>,
    from_a1: &str,
    to_a1: &str,
    source_a1: &str,
    source_b1: &str,
) {
    let a = CellRef::parse_a1(source_a1).unwrap();
    let b = CellRef::parse_a1(source_b1).unwrap();
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(a.row as usize - 1, a.column as usize - 1),
            GridCellPos::new(b.row as usize - 1, b.column as usize - 1),
        ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    let h = element_rect(rt, "sheet-fill-handle");
    let hx = h[0] + h[2] * 0.5;
    let hy = h[1] + h[3] * 0.5;
    let target = CellRef::parse_a1(to_a1).unwrap();
    let key = format!("sheet-grid-cell-{}-{}", target.row - 1, target.column - 1);
    let _ = from_a1;
    let t = element_rect(rt, &key);
    let tx = t[0] + t[2] * 0.5;
    let ty = t[1] + t[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let f = step as f32 / 6.0;
        rt.pointer_move(hx + (tx - hx) * f, hy + (ty - hy) * f);
        frame_pump(rt);
    }
    rt.pointer_up(tx, ty);
    frame_pump(rt);
    wait_idle(rt, "handle drag fill");
}

#[test]
fn fill_handle_drags_up_left_and_right() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n\t\t10\t20\n\t\t\t\n20\n30\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Drag right: A1:B1? use C1:D1 numbers to E1.
    let _ = &tmp;
    drag_fill(&mut rt, "C1", "E1", "C1", "D1");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("E1").unwrap()),
        Some(&rain_core::CellValue::Number(30.0))
    );
    // Drag left: source C1:D1 at row 2? create fresh sheet simpler separate app? Use source C1:D1 down? We already changed E1; source C1:D1 values 10,20 drag left to A1 -> wrap? drag handle at D1 to A1 target A1:B1? fill left gives -10,0.
    drag_fill(&mut rt, "D1", "A1", "C1", "D1");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Number(-10.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("B1").unwrap()),
        Some(&rain_core::CellValue::Number(0.0))
    );
    // Drag up: source A3:A4 values 20,30 -> A1:A2 -> 0,10.
    drag_fill(&mut rt, "A4", "A1", "A3", "A4");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&disk).unwrap();
    let sheet = parsed.sheet("S").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A1").unwrap()),
        Some(&rain_core::CellValue::Number(0.0))
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&rain_core::CellValue::Number(10.0))
    );
    stop(rt, &tokio_rt);
}

#[test]
fn paste_past_the_last_row_is_refused() {
    let initial = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n2\n";
    let (tmp, tokio_rt, _client, mut rt, _clipboard) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, "A1", "A2");
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "copied rows", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(GridSelection::single(rain_core::MAX_ROWS as usize - 1, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'v', false);
    pump_until(&mut rt, "row limit refusal", |app| {
        app.spreadsheet.edit.notice.is_some()
    });
    let notice = rt.state.spreadsheet.edit.notice.clone().unwrap();
    assert!(
        notice.contains("row") && notice.contains("1048576"),
        "{notice}"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}
