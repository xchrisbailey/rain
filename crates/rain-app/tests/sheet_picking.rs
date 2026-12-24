use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{EditMode, SHEET_FORMULA_INPUT_KEY};
use rain_app::ui::grid::{GridCellPos, GridSelection};
use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, CellValue, ConnectionMode, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn start_app(
    files: &[(&str, &str)],
) -> (
    TempDir,
    Arc<tokio::runtime::Runtime>,
    RainClient,
    Runtime<RainApp>,
) {
    start_app_sized(files, (1280.0, 820.0))
}

fn start_app_sized(
    files: &[(&str, &str)],
    size: (f32, f32),
) -> (
    TempDir,
    Arc<tokio::runtime::Runtime>,
    RainClient,
    Runtime<RainApp>,
) {
    let tmp = TempDir::new().unwrap();
    for (path, contents) in files {
        fs::write(tmp.path().join(path), contents).unwrap();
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
        mode: ConnectionMode::Local,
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
    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime(size, Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    std::thread::sleep(Duration::from_millis(120));
    (tmp, tokio_rt, client, rt)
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
    let deadline = Instant::now() + Duration::from_secs(6);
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
            "timed out waiting for {label}: mode={:?} formula={:?} notice={:?} failure={:?} failed={} conflicts={} inflight={} queue={} pending={:?}",
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.formula_contents(),
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state.spreadsheet.edit.failed_edits.len(),
            rt.state.spreadsheet.edit.conflicts.len(),
            rt.state.spreadsheet.edit.in_flight.is_some(),
            rt.state.spreadsheet.edit.queue.len(),
            rt.state.spreadsheet.edit.pending_conflict_check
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
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn wait_idle(rt: &mut Runtime<RainApp>, label: &str) {
    pump_until(rt, label, |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.pending_conflict_check.is_none()
            && app.spreadsheet.edit.failed_edits.is_empty()
            && app.spreadsheet.edit.conflicts.is_empty()
    });
}

fn cell_rect(rt: &Runtime<RainApp>, row: usize, col: usize) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(format!("sheet-grid-cell-{row}-{col}").as_str()))
        .unwrap_or_else(|| panic!("missing cell {row},{col}"))
        .rect
}

fn click_cell(rt: &mut Runtime<RainApp>, row: usize, col: usize) {
    let rect = cell_rect(rt, row, col);
    let x = rect[0] + rect[2] * 0.5;
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn drag_cells(rt: &mut Runtime<RainApp>, from: (usize, usize), to: (usize, usize)) {
    let a = cell_rect(rt, from.0, from.1);
    let b = cell_rect(rt, to.0, to.1);
    let ax = a[0] + a[2] * 0.5;
    let ay = a[1] + a[3] * 0.5;
    let bx = b[0] + b[2] * 0.5;
    let by = b[1] + b[3] * 0.5;
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
}

fn external_op(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &SpreadsheetPath,
    op: rain_core::EditOp,
) -> rain_core::SpreadsheetRevision {
    let overview = tokio_rt
        .block_on(client.read_spreadsheet(path))
        .expect("overview");
    let batch = rain_core::EditBatch {
        base_rev: overview.rev,
        ops: vec![op],
        allow_changed_results: false,
        own_revs: Vec::new(),
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(path, &batch))
        .expect("external edit")
        .rev
}

fn click_key(rt: &mut Runtime<RainApp>, key: &str) {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect;
    let x = rect[0] + rect[2] * 0.5;
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn select(rt: &mut Runtime<RainApp>, row: usize, col: usize) {
    rt.update(move |app, _tx| {
        app.spreadsheet
            .set_selection(GridSelection::single(row, col));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut Runtime<RainApp>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn start_typing(rt: &mut Runtime<RainApp>, text: &str) {
    let text = text.to_owned();
    rt.update(move |app, tx| {
        if let Some(first) = text.chars().next() {
            let head = first.to_string();
            app.handle_sheet_key_preview(
                &KeyEvent {
                    key: Key::Text(head),
                    mods: Mods::default(),
                },
                tx,
            );
            if text.len() > first.len_utf8() {
                app.spreadsheet.edit.buffer.replace_text(text.clone());
                app.spreadsheet
                    .edit
                    .formula_buffer
                    .replace_text(text.clone());
                let len = text.len();
                app.spreadsheet.edit.buffer.set_caret(len);
                app.spreadsheet.edit.formula_buffer.set_caret(len);
                app.handle_sheet_editor_changed_from(rain_app::spreadsheet_edit::EditOrigin::Cell);
            }
        }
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

const SHEET: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\t2\t3\n4\t5\t6\n7\t8\t9\n\n@sheet My Sheet\n@rows 1\n10\t20\n30\t40\n";

#[test]
fn click_drag_arrow_pick_and_missing_brackets_save_and_undo_as_one_step() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Open a cell by typing =, click a cell, then arrows replace and extend.
    select(&mut rt, 2, 2); // C3
    start_typing(&mut rt, "=");
    assert!(rt.state.spreadsheet.edit.arrow_pick_mode);
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Replace);
    click_cell(&mut rt, 0, 0); // A1
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1");
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Replace);
    assert_eq!(
        rt.state.spreadsheet.edit.edit_cell,
        Some(CellRef::parse_a1("C3").unwrap())
    );
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1");
    send_key(&mut rt, Key::Right, Mods::SHIFT);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C1");
    send_key(&mut rt, Key::Down, Mods::SHIFT);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2");
    // Typing an operator fixes the picked range; the next click inserts a new reference.
    type_text(&mut rt, "+");
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2+");
    click_cell(&mut rt, 1, 0); // A2
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2+A2");
    // F4 cycles absolute markers on the reference at the caret.
    send_key(&mut rt, Key::Function(4), Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2+$A$2");
    send_key(&mut rt, Key::Function(4), Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2+A$2");
    send_key(&mut rt, Key::Function(4), Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2+$A2");
    send_key(&mut rt, Key::Function(4), Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B1:C2+A2");
    let shown = rt.state.spreadsheet.formula_contents();
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "formula saved");
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains(&shown), "{text}\nshown={shown}");
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        GridCellPos::new(3, 2)
    );

    // Undo restores the previous empty cell in one step.
    send_key(
        &mut rt,
        Key::Command('z'),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    wait_idle(&mut rt, "formula undone");
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(!text.contains("B1:C2+A2"), "{text}");
    assert!(text.contains("@rows 1\n1\t2\t3\n4\t5\t6\n7\t8\t9\n"));
    stop(rt, &tokio_rt);

    // Dragging, heading clicks, private and missing brackets.
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 3, 0); // A4
    start_typing(&mut rt, "=SUM(");
    drag_cells(&mut rt, (0, 1), (1, 2)); // B1:C2
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=SUM(B1:C2");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "missing bracket saved");
    let text = fs::read_to_string(_tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains("=SUM(B1:C2)"), "{text}");

    // Whole column and whole row picks from headings.
    select(&mut rt, 4, 0); // A5
    start_typing(&mut rt, "=SUM(");
    click_key(&mut rt, "sheet-grid-colhead-1");
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=SUM(B:B");
    type_text(&mut rt, ")+SUM(");
    let rowhead = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-rowhead-1"))
        .unwrap()
        .rect;
    let rx = rowhead[0] + rowhead[2] * 0.5;
    let ry = rowhead[1] + rowhead[3] * 0.5;
    rt.pointer_move(rx, ry);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=SUM(B:B)+SUM(2:2");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "whole row and column saved");
    let text = fs::read_to_string(_tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains("=SUM(B:B)+SUM(2:2)"), "{text}");

    // Shift+click extends the picked reference from its anchor.
    select(&mut rt, 6, 0); // A7
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 0, 0); // A1
    rt.physical_input(rune::PhysicalInput::Modifiers(Mods {
        shift: true,
        ..Mods::default()
    }));
    click_cell(&mut rt, 1, 1); // B2 with Shift
    rt.physical_input(rune::PhysicalInput::Modifiers(Mods::default()));
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1:B2");
    send_key(&mut rt, Key::Escape, Mods::default());
    stop(rt, &tokio_rt);
}

#[test]
fn picking_on_another_sheet_returns_to_original_cell_on_enter_and_escape() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Build =A1+'My Sheet'!B2 by picking on the original Sheet and then another Sheet.
    select(&mut rt, 2, 2); // C3
    start_typing(&mut rt, "=A1+");
    click_cell(&mut rt, 0, 0); // A1 on Data (replaces? after A1+ slot inserts A1 -> =A1+A1)
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+A1");
    // Undo text not needed; clear and start over cleanly by selecting another cell.
    send_key(&mut rt, Key::Escape, Mods::default());
    select(&mut rt, 3, 0); // A4 blank
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 0, 0); // A1
    type_text(&mut rt, "+");
    // Click the other Sheet tab while a reference fits: edit stays open.
    click_key(&mut rt, "sheet-tab-1");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("My Sheet"));
    assert_ne!(rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+");
    click_cell(&mut rt, 1, 1); // B2 on My Sheet
    assert_eq!(
        rt.state.spreadsheet.formula_contents(),
        "=A1+'My Sheet'!B2",
        "mode={:?} origin={:?} arrow={} active={:?} edit_sheet={:?} cell={:?} buffer={:?} selection={:?} notice={:?}",
        rt.state.spreadsheet.edit.mode,
        rt.state.spreadsheet.edit.origin,
        rt.state.spreadsheet.edit.arrow_pick_mode,
        rt.state.spreadsheet.active_sheet_name(),
        rt.state.spreadsheet.edit.edit_sheet,
        rt.state.spreadsheet.edit.edit_cell,
        rt.state.spreadsheet.edit.buffer.text,
        rt.state.spreadsheet.selection,
        rt.state.spreadsheet.edit.notice,
    );
    // Return saves to the original cell and goes back to it.
    let shown = rt.state.spreadsheet.formula_contents();
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "return to original sheet", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
            && app.spreadsheet.selection.anchor == GridCellPos::new(3, 0)
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains(&shown), "{text}");
    wait_idle(&mut rt, "cross-sheet formula saved");
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=A1+'My Sheet'!B2")
    );

    // Escape on another Sheet cancels and returns to the original cell.
    select(&mut rt, 4, 0); // A5 blank
    start_typing(&mut rt, "=");
    click_key(&mut rt, "sheet-tab-1");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("My Sheet"));
    click_cell(&mut rt, 0, 0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "='My Sheet'!A1");
    send_key(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Data"));
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        GridCellPos::new(4, 0)
    );
    assert!(
        !fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("'My Sheet'!A1")
    );

    // Picking back on the original Sheet omits the Sheet prefix.
    select(&mut rt, 5, 0); // A6 blank
    start_typing(&mut rt, "=");
    click_key(&mut rt, "sheet-tab-1");
    click_cell(&mut rt, 0, 0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "='My Sheet'!A1");
    click_key(&mut rt, "sheet-tab-0");
    click_cell(&mut rt, 2, 1); // B3 on Data
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=B3");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "back pick saved");
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=B3")
    );

    // Clicking another cell when a reference does not fit saves the cell and selects the cell.
    select(&mut rt, 6, 0); // A7 blank
    start_typing(&mut rt, "=1+2");
    click_cell(&mut rt, 2, 2); // C3
    wait_idle(&mut rt, "no-fit cell click saved");
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        GridCellPos::new(2, 2)
    );
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=1+2")
    );

    // Clicking a tab when a reference does not fit saves and switches.
    select(&mut rt, 7, 0); // A8 blank
    start_typing(&mut rt, "=1+2");
    click_key(&mut rt, "sheet-tab-1");
    pump_until(&mut rt, "tab saves and switches", |app| {
        app.spreadsheet.active_sheet_name() == Some("My Sheet")
            && app.spreadsheet.edit.mode == EditMode::Select
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
    });
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=1+2")
    );
    stop(rt, &tokio_rt);
}

#[test]
fn formula_bar_picking_f2_modes_and_cmd_click_work_from_the_keyboard_and_mouse() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Edit an existing formula with F2: arrows move the caret, not pick, until a slot is typed.
    select(&mut rt, 0, 3); // D1 blank
    start_typing(&mut rt, "=A1+B2");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "initial formula saved");
    select(&mut rt, 0, 3);
    send_key(&mut rt, Key::Function(2), Mods::default());
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Edit);
    assert!(!rt.state.spreadsheet.edit.arrow_pick_mode);
    let before = rt.state.spreadsheet.edit.buffer.focus;
    send_key(&mut rt, Key::Left, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+B2");
    assert!(rt.state.spreadsheet.edit.buffer.focus < before);
    // F2 switches arrow picking on; at the end of the formula Left now replaces B2 with A2.
    rt.update(|app, _tx| {
        let len = app.spreadsheet.edit.buffer.text.len();
        app.spreadsheet.edit.buffer.set_caret(len);
        app.spreadsheet.edit.formula_buffer.set_caret(len);
    });
    send_key(&mut rt, Key::Function(2), Mods::default());
    assert!(rt.state.spreadsheet.edit.arrow_pick_mode);
    send_key(&mut rt, Key::Left, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+A2");
    // F2 back off lets arrows move the caret again and never loses text.
    send_key(&mut rt, Key::Function(2), Mods::default());
    let before = rt.state.spreadsheet.edit.buffer.focus;
    send_key(&mut rt, Key::Left, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+A2");
    assert!(rt.state.spreadsheet.edit.buffer.focus < before);
    send_key(&mut rt, Key::Escape, Mods::default());

    // Typing an operator in Edit mode arms arrow picking.
    select(&mut rt, 0, 4); // E1
    start_typing(&mut rt, "=A1");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "formula saved");
    select(&mut rt, 0, 4);
    send_key(&mut rt, Key::Function(2), Mods::default());
    assert!(!rt.state.spreadsheet.edit.arrow_pick_mode);
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1");
    type_text(&mut rt, "+");
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+");
    assert!(rt.state.spreadsheet.edit.arrow_pick_mode);
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+E2");
    send_key(&mut rt, Key::Escape, Mods::default());

    // Formula bar keyboard picking: type =, arrows pick and replace, Escape cancels.
    select(&mut rt, 2, 4); // E3
    click_key(&mut rt, SHEET_FORMULA_INPUT_KEY);
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Edit);
    type_text(&mut rt, "=");
    assert!(rt.state.spreadsheet.edit.arrow_pick_mode);
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=F3");
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=F4");
    send_key(&mut rt, Key::Escape, Mods::default());

    // Formula bar: click, type =, click a cell, then Return saves the shown formula.
    select(&mut rt, 1, 4); // E2 blank
    click_key(&mut rt, SHEET_FORMULA_INPUT_KEY);
    assert_eq!(rt.state.spreadsheet.edit.mode, EditMode::Edit);
    type_text(&mut rt, "=");
    assert!(rt.state.spreadsheet.edit.arrow_pick_mode);
    click_cell(&mut rt, 0, 0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1");
    type_text(&mut rt, "+");
    click_cell(&mut rt, 1, 1);
    let shown = rt.state.spreadsheet.formula_contents();
    assert_eq!(shown, "=A1+B2");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "formula bar picked formula saved");
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains(&shown)
    );

    // Cmd+click adds another reference after a separator inside SUM.
    select(&mut rt, 2, 4); // E3
    start_typing(&mut rt, "=SUM(");
    click_cell(&mut rt, 0, 0); // A1
    rt.physical_input(rune::PhysicalInput::Modifiers(Mods {
        cmd: true,
        ..Mods::default()
    }));
    click_cell(&mut rt, 1, 1); // B2 with Cmd
    rt.physical_input(rune::PhysicalInput::Modifiers(Mods::default()));
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=SUM(A1,B2");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "cmd click formula saved");
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=SUM(A1,B2)")
    );
    let _ = tmp;
    stop(rt, &tokio_rt);
}

#[test]
fn outlines_follow_visible_sheet_and_stay_bounded_for_huge_ranges() {
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 3, 2); // C4
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 0, 0); // A1
    type_text(&mut rt, "+");
    click_cell(&mut rt, 0, 1); // B1
    type_text(&mut rt, "+");
    click_cell(&mut rt, 0, 2); // C1
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let elements = rt.elements();
    let outline_details: Vec<(String, Option<String>, f32, [f32; 4])> = elements
        .iter()
        .filter_map(|e| {
            let key = e.key.clone()?;
            key.starts_with("sheet-ref-outline-").then_some((
                key,
                e.path.clone().into(),
                e.opacity,
                e.visible,
            ))
        })
        .collect();
    let outline_keys: Vec<&str> = outline_details.iter().map(|d| d.0.as_str()).collect();
    assert_eq!(outline_keys.len(), 3, "{outline_details:?}");
    assert!(outline_keys.contains(&"sheet-ref-outline-0-0"));
    assert!(outline_keys.contains(&"sheet-ref-outline-1-0"));
    assert!(outline_keys.contains(&"sheet-ref-outline-2-0"));
    let text_keys: Vec<&str> = elements
        .iter()
        .filter_map(|e| e.key.as_deref())
        .filter(|key| key.starts_with("sheet-ref-text-"))
        .collect();
    assert!(text_keys.len() >= 3, "{text_keys:?}");
    let badges: Vec<&str> = elements
        .iter()
        .filter_map(|e| e.key.as_deref())
        .filter(|key| key.starts_with("sheet-ref-badge-"))
        .collect();
    assert_eq!(badges.len(), 3);
    send_key(&mut rt, Key::Escape, Mods::default());

    // Only visible-Sheet references are outlined:
    select(&mut rt, 4, 2);
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 0, 0); // A1 on Data
    type_text(&mut rt, "+");
    click_key(&mut rt, "sheet-tab-1");
    click_cell(&mut rt, 0, 0); // A1 on My Sheet -> My Sheet!A1
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let details: Vec<(String, Option<String>, f32, [f32; 4])> = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key?;
            key.starts_with("sheet-ref-outline-").then_some((
                key,
                e.path.into(),
                e.opacity,
                e.visible,
            ))
        })
        .collect();
    let keys: Vec<String> = details.iter().map(|d| d.0.clone()).collect();
    assert_eq!(
        keys.len(),
        1,
        "{details:?} formula={:?} active={:?}",
        rt.state.spreadsheet.formula_contents(),
        rt.state.spreadsheet.active_sheet_name(),
    );
    assert_eq!(keys[0], "sheet-ref-outline-1-0");
    click_key(&mut rt, "sheet-tab-0");
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|key| key.starts_with("sheet-ref-outline-"))
        .collect();
    assert_eq!(keys, vec!["sheet-ref-outline-0-0"]);
    send_key(&mut rt, Key::Escape, Mods::default());

    // Whole columns and 100,000-cell ranges draw a bounded number of overlay nodes.
    select(&mut rt, 5, 2);
    start_typing(&mut rt, "=SUM(A:A)+SUM(B1:B100000");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let outlines: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|key| key.starts_with("sheet-ref-outline-") || key.starts_with("sheet-ref-badge-"))
        .collect();
    assert!(outlines.len() <= 12, "{outlines:?}");
    stop(rt, &tokio_rt);
}

#[test]
fn external_renames_and_deletes_while_picking_keep_the_formula_and_its_cell() {
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Rename the edited Sheet while picking on another Sheet: the edit stays on My Sheet,
    // and Return saves to the original cell on the renamed Sheet.
    select(&mut rt, 3, 0); // A4 on Data
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 0, 0); // A1 on Data
    type_text(&mut rt, "+");
    click_key(&mut rt, "sheet-tab-1");
    click_cell(&mut rt, 1, 1); // B2 on My Sheet
    external_op(
        &client,
        &tokio_rt,
        &path,
        rain_core::EditOp::RenameSheet {
            sheet: "Data".into(),
            name: "Ledger".into(),
            restore: None,
        },
    );
    pump_until(&mut rt, "rename updates edit sheet", |app| {
        app.spreadsheet.edit.edit_sheet.as_deref() == Some("Ledger")
            && app.spreadsheet.active_sheet_name() == Some("My Sheet")
    });
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+'My Sheet'!B2");
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "saved after external rename", |app| {
        app.spreadsheet.active_sheet_name() == Some("Ledger")
            && app.spreadsheet.selection.anchor == GridCellPos::new(3, 0)
            && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
    });
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains("@sheet Ledger"), "{text}");
    assert!(text.contains("=A1+'My Sheet'!B2"), "{text}");

    // Delete the Sheet being picked from: the draft returns to its original Sheet and saves
    // there with the typed text, never into another cell.
    select(&mut rt, 4, 0); // A5 on Ledger
    start_typing(&mut rt, "=");
    click_key(&mut rt, "sheet-tab-1");
    click_cell(&mut rt, 0, 0); // A1 on My Sheet
    assert_eq!(rt.state.spreadsheet.formula_contents(), "='My Sheet'!A1");
    external_op(
        &client,
        &tokio_rt,
        &path,
        rain_core::EditOp::DeleteSheet {
            sheet: "My Sheet".into(),
            restore: None,
        },
    );
    pump_until(&mut rt, "deleted picked sheet", |app| {
        app.spreadsheet.active_sheet_name() == Some("Ledger")
            && app
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| overview.sheets.len() == 1)
    });
    assert_eq!(rt.state.spreadsheet.formula_contents(), "='My Sheet'!A1");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "formula saved after sheet delete");
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    let spreadsheet = rain_core::Spreadsheet::parse(&text).unwrap();
    let ledger = spreadsheet.sheet("Ledger").unwrap();
    assert_eq!(
        ledger.cells.get(&CellRef::parse_a1("A5").unwrap()),
        Some(&CellValue::Formula("='My Sheet'!A1".into())),
        "{text}"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn brackets_in_quotes_stay_and_unrepairable_formulas_save_as_typed() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // A bracket inside a closed quote is not a missing bracket.
    select(&mut rt, 3, 0);
    start_typing(&mut rt, "=\"(\"");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "quoted bracket saved");
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains("=\"(\""), "{text}");
    assert!(!text.contains("=\"(\")"), "{text}");

    // A closed quote with an open function bracket gets the bracket after the quote.
    select(&mut rt, 4, 0);
    start_typing(&mut rt, "=IF(A1>0,\"yes\"");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "bracket after quote saved");
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains("=IF(A1>0,\"yes\")"), "{text}");

    // Mismatched brackets cannot be repaired: save as typed and explain the error.
    select(&mut rt, 5, 0);
    start_typing(&mut rt, "=SUM(A1]");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "unrepairable formula saved");
    let text = fs::read_to_string(tmp.path().join("Pick.sheet")).unwrap();
    assert!(text.contains("=SUM(A1]"), "{text}");
    pump_until(&mut rt, "unrepairable error shown", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("A6").unwrap())
            .is_some_and(|cell| cell.error.is_some())
    });
    select(&mut rt, 5, 0);
    let reason = rt.state.spreadsheet.formula_reason().unwrap_or_default();
    assert!(!reason.contains("#ERROR!"), "{reason}");
    assert!(
        reason.contains("incomplete") || reason.contains("brackets"),
        "{reason}"
    );

    // Undo removes the bad formula in one step.
    send_key(
        &mut rt,
        Key::Command('z'),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    wait_idle(&mut rt, "bad formula undone");
    assert!(
        !fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=SUM(A1]")
    );

    // Clicking the toolbar while writing a formula keeps the text (from #34).
    select(&mut rt, 3, 1);
    random_focus_grid(&mut rt);
    rt.key(KeyEvent {
        key: Key::Text("=".into()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    click_cell(&mut rt, 0, 0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1");
    click_key(&mut rt, "sheet-tool-bold");
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.state.spreadsheet.edit.mode, EditMode::Select);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1");
    send_key(&mut rt, Key::Escape, Mods::default());
    let _ = tmp;
    stop(rt, &tokio_rt);
}

fn random_focus_grid(rt: &mut Runtime<RainApp>) {
    rt.update(|_app, tx| tx.focus("sheet-grid", false));
    rt.frame(1.0 / 60.0);
}

#[test]
fn picking_on_another_sheet_marks_the_edited_cell_and_hides_its_selection() {
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 3, 0); // A4 blank on Data
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 0, 0); // A1 on Data
    type_text(&mut rt, "+");
    click_key(&mut rt, "sheet-tab-1");
    click_cell(&mut rt, 1, 1); // B2 on My Sheet
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A1+'My Sheet'!B2");
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let elements = rt.elements();
    let address = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-address"))
        .and_then(|e| e.text.clone());
    assert_eq!(address.as_deref(), Some("Data!A4"));
    assert!(
        elements
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-tab-editing-0")),
        "edited Sheet tab is not marked"
    );
    let picked = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-cell-1-1"))
        .expect("picked cell");
    assert!(!picked.item_selected, "other Sheet drew a selected cell");
    let col0 = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-colhead-0"))
        .and_then(|e| e.text_color);
    let col1 = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-colhead-1"))
        .and_then(|e| e.text_color);
    assert_eq!(col0, col1, "other Sheet highlighted a column heading");
    let row0 = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-rowhead-0"))
        .and_then(|e| e.text_color);
    let row1 = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-rowhead-1"))
        .and_then(|e| e.text_color);
    assert_eq!(row0, row1, "other Sheet highlighted a row heading");
    assert!(
        elements
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-ref-outline-1-0")),
        "picked reference outline missing"
    );
    send_key(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Data"));
    assert_eq!(rt.state.spreadsheet.selection_address(), "A4");
    stop(rt, &tokio_rt);
}

#[test]
fn narrow_error_explanation_keeps_half_the_formula_width_and_full_text() {
    let raw = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n0\t=1/0\t=B1\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app_sized(&[("Err.sheet", raw)], (760.0, 560.0));
    let path = SpreadsheetPath::new("Err.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(&mut rt, "narrow error cells loaded", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("C1").unwrap())
            .is_some_and(|cell| cell.error.is_some())
    });
    assert!(rt.state.sidebar_open, "sidebar should be open");
    select(&mut rt, 0, 2);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "narrow overflow: {:?}",
        rt.overflow_warnings()
    );
    let elements = rt.elements();
    let bar = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-formula-bar"))
        .expect("formula bar");
    let input = elements
        .iter()
        .find(|e| e.key.as_deref() == Some(SHEET_FORMULA_INPUT_KEY))
        .expect("formula input");
    assert!(
        input.rect[2] >= bar.rect[2] * 0.5,
        "formula input squeezed to {} of formula bar {}",
        input.rect[2],
        bar.rect[2]
    );
    let full = rt.state.spreadsheet.formula_reason().unwrap();
    let reason = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("sheet-formula-reason"))
        .expect("formula reason");
    let own_line = reason.rect[1] >= bar.rect[1] + bar.rect[3] - 0.5;
    assert!(
        own_line || reason.help.as_deref() == Some(full.as_str()),
        "reason is neither below the formula nor complete in a tooltip: {:?} help={:?}",
        reason.rect,
        reason.help
    );
    assert!(
        reason.rect[1] + reason.rect[3] <= 560.0,
        "reason outside window: {:?}",
        reason.rect
    );
    stop(rt, &tokio_rt);
}

#[test]
fn clicking_the_edited_cell_is_allowed_and_warns_about_circular_references() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", SHEET)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select(&mut rt, 3, 2); // C4 blank
    start_typing(&mut rt, "=");
    click_cell(&mut rt, 3, 2); // its own cell is not blocked
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=C4");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "self reference saved");
    pump_until(&mut rt, "circular error shown", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("C4").unwrap())
            .is_some_and(|cell| cell.error.as_deref() == Some("#CIRC!"))
    });
    select(&mut rt, 3, 2);
    let reason = rt.state.spreadsheet.formula_reason().unwrap_or_default();
    assert!(!reason.contains("#CIRC!"), "{reason}");
    assert!(
        reason.contains("circular") || reason.contains("itself"),
        "{reason}"
    );
    let notice = rt
        .state
        .spreadsheet
        .sheet_notice
        .clone()
        .unwrap_or_default();
    assert!(notice.contains("Circular reference"), "{notice}");
    assert!(
        fs::read_to_string(tmp.path().join("Pick.sheet"))
            .unwrap()
            .contains("=C4")
    );
    stop(rt, &tokio_rt);
}

#[test]
fn formula_bar_explains_every_error_and_its_start_cell() {
    let raw = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n0\t=1/0\t=B1\t=A1\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Err.sheet", raw)]);
    let path = SpreadsheetPath::new("Err.sheet").unwrap();
    open_sheet(&mut rt, &path);
    pump_until(&mut rt, "error cells loaded", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("C1").unwrap())
            .is_some_and(|cell| cell.error.is_some())
    });
    // C1 propagates B1's #DIV/0!, and the reason names both the problem and start cell.
    select(&mut rt, 0, 2);
    let reason = rt.state.spreadsheet.formula_reason().unwrap_or_default();
    assert!(!reason.contains("#DIV/0!"), "{reason}");
    assert!(reason.contains("divides by zero"), "{reason}");
    assert!(reason.contains("The error starts in Data!B1."), "{reason}");
    // B1 itself explains how to fix it.
    select(&mut rt, 0, 1);
    let reason = rt.state.spreadsheet.formula_reason().unwrap_or_default();
    assert!(!reason.contains("#DIV/0!"), "{reason}");
    assert!(
        reason.contains("IFERROR") || reason.contains("divisor"),
        "{reason}"
    );
    // Circular reference in D2 is explained and warned about after saving.
    select(&mut rt, 1, 3); // D2 blank
    start_typing(&mut rt, "=D2");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "circular formula saved");
    pump_until(&mut rt, "circular result shown", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("D2").unwrap())
            .is_some_and(|cell| cell.error.as_deref() == Some("#CIRC!"))
    });
    select(&mut rt, 1, 3);
    let reason = rt.state.spreadsheet.formula_reason().unwrap_or_default();
    assert!(!reason.contains("#CIRC!"), "{reason}");
    assert!(
        reason.contains("circular") || reason.contains("itself"),
        "{reason}"
    );
    let notice = rt
        .state
        .spreadsheet
        .sheet_notice
        .clone()
        .unwrap_or_default();
    assert!(notice.to_lowercase().contains("circular"), "{notice}");
    stop(rt, &tokio_rt);
}

#[test]
fn picking_by_click_drag_and_arrows_skips_hidden_rows_and_ranges_cover_them() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\tTotal\na\t10\t=x\nb\t20\t=x\nc\t10\t=x\nd\t30\t=x\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Pick.sheet", initial)]);
    let path = SpreadsheetPath::new("Pick.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Hide Amount <= 15 (rows 2 and 4). Visible data rows are 3 (b/20) and 5 (d/30).
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-colhead-1"))
        .unwrap()
        .rect;
    let x = rect[0] + rect[2] * 0.5;
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "sheet-menu-col-filter");
    pump_until(&mut rt, "filter panel", |app| {
        app.spreadsheet
            .filters
            .panel
            .as_ref()
            .is_some_and(|panel| panel.selection_initialized)
    });
    click_key(&mut rt, "sheet-filter-tab-conditions");
    click_key(&mut rt, "sheet-filter-cond-more");
    rt.update(|app, _tx| {
        app.spreadsheet
            .filters
            .panel
            .as_mut()
            .unwrap()
            .condition_a
            .replace_text("15".to_owned());
    });
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "sheet-filter-apply");
    pump_until(&mut rt, "filter active", |app| {
        app.spreadsheet.has_active_filter()
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.spreadsheet.display_row_count(),
        rain_core::MAX_ROWS as usize - 2
    );

    // Type "=" in C3 (display row 1, sheet row 3) and click A3 (display row 1, col 0).
    select(&mut rt, 2, 2);
    start_typing(&mut rt, "=");
    assert!(rt.state.spreadsheet.edit.arrow_pick_mode);
    click_cell(&mut rt, 1, 0);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A3");
    // Down moves to the next visible row (A5), skipping hidden row 4.
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A5");
    // Shift+Up extends over the full range including the hidden row.
    send_key(&mut rt, Key::Up, Mods::SHIFT);
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=A3:A5");
    send_key(&mut rt, Key::Escape, Mods::default());

    // Drag from visible row A3 (display row 1) to visible row A5 (display row 2):
    // the picked range covers the hidden row between them, as in Excel.
    select(&mut rt, 5, 2); // C6
    start_typing(&mut rt, "=SUM(");
    drag_cells(&mut rt, (1, 0), (2, 0));
    assert_eq!(rt.state.spreadsheet.formula_contents(), "=SUM(A3:A5");
    type_text(&mut rt, ")");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "picked formula saved");
    let disk = fs::read_to_string(_tmp.path().join("Pick.sheet")).unwrap();
    assert!(disk.contains("=SUM(A3:A5)"), "{disk}");
    stop(rt, &tokio_rt);
}
