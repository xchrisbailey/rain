use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};
use rain_app::ui::grid::{GridCellPos, GridSelection, GridSelectionKind};
use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, ConnectionMode, SpreadsheetPath};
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
    start_app_with_size(files, (1280.0, 820.0))
}

fn start_app_with_size(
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
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
    });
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
    let deadline = Instant::now() + Duration::from_secs(5);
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
            "timed out waiting for {label}: path={:?} rev={:?} mode={:?} notice={:?} failure={:?} menu={:?} deleted={} active={:?} edit_sheet={:?}",
            rt.state.spreadsheet.path,
            rt.state.spreadsheet.rev,
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state
                .spreadsheet
                .chrome
                .menu
                .as_ref()
                .map(|m| m.target.clone()),
            rt.state.spreadsheet.edit.edit_deleted,
            rt.state.spreadsheet.active_sheet_name(),
            rt.state.spreadsheet.edit.edit_sheet,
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
            && app.spreadsheet.edit.failed_edits.is_empty()
            && app.spreadsheet.edit.notice.is_none()
            && app.spreadsheet.chrome.result_refusal.is_none()
    });
    pump_until(rt, label, |app| {
        !app.spreadsheet.loading_overview
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| app.spreadsheet.rev == Some(overview.rev))
    });
    rt.frame(1.0 / 60.0);
}

fn element_rect(rt: &Runtime<RainApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn click_key(rt: &mut Runtime<RainApp>, key: &str) {
    let r = element_rect(rt, key);
    let x = r[0] + r[2] * 0.5;
    let y = r[1] + r[3] * 0.5;
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn right_click_key(rt: &mut Runtime<RainApp>, key: &str) {
    let r = element_rect(rt, key);
    let x = r[0] + r[2] * 2.0 / 5.0;
    let y = r[1] + r[3] * 0.5;
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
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

fn menu_labels(rt: &Runtime<RainApp>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("sheet-menu-"))
        })
        .filter_map(|e| e.label.or(e.text))
        .collect()
}

#[test]
fn row_heading_menu_inserts_and_deletes_with_undo_and_keeps_formatting() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=96\n@frozen rows=1 columns=1\n@format A1:B1 bold\n@rows 1\nHead\tValue\nr2\t2\nr3\t3\nr4\t4\nr5\t5\nr6\t6\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    right_click_key(&mut rt, "sheet-grid-rowhead-3");
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Insert 1 row above".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Insert 1 row below".to_owned()),
        "{labels:?}"
    );
    assert!(labels.contains(&"Delete row 4".to_owned()), "{labels:?}");
    rt.click("sheet-menu-row-insert-above");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "row inserted");
    let after_insert = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_insert.contains("@rows 1\nHead\tValue\nr2\t2\nr3\t3\n@rows 5\nr4\t4\nr5\t5\nr6\t6\n"),
        "{after_insert}"
    );
    assert_eq!(rt.state.spreadsheet.selection.kind, GridSelectionKind::Rows);
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 4);

    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "row insert undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    send_cmd(&mut rt, 'z', true);
    wait_idle(&mut rt, "row insert redone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        after_insert
    );

    // Delete the row again through the menu.
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection {
            anchor: GridCellPos::new(4, 0),
            focus: GridCellPos::new(4, 0),
            kind: GridSelectionKind::Rows,
        });
    });
    rt.frame(1.0 / 60.0);
    right_click_key(&mut rt, "sheet-grid-rowhead-4");
    assert!(menu_labels(&rt).contains(&"Delete row 5".to_owned()));
    rt.click("sheet-menu-row-delete");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "row deleted");
    let after_delete = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(!after_delete.contains("r4\t4"), "{after_delete}");
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "delete undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        after_insert
    );
    stop(rt, &tokio_rt);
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
                app.handle_sheet_editor_changed_from(rain_app::spreadsheet_edit::EditOrigin::Cell);
            }
        }
    });
    rt.frame(1.0 / 60.0);
}

fn commit_edit(rt: &mut Runtime<RainApp>) {
    rt.update(|app, tx| {
        let _ = app.handle_sheet_key_preview(
            &KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            },
            tx,
        );
    });
    rt.frame(1.0 / 60.0);
}

fn select_rows(rt: &mut Runtime<RainApp>, first0: usize, last0: usize) {
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection {
            anchor: GridCellPos::new(first0, 0),
            focus: GridCellPos::new(last0, 0),
            kind: GridSelectionKind::Rows,
        });
    });
    rt.frame(1.0 / 60.0);
}

fn select_cols(rt: &mut Runtime<RainApp>, first0: usize, last0: usize) {
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection {
            anchor: GridCellPos::new(0, first0),
            focus: GridCellPos::new(0, last0),
            kind: GridSelectionKind::Columns,
        });
    });
    rt.frame(1.0 / 60.0);
}

fn select_cells(rt: &mut Runtime<RainApp>, r1: usize, c1: usize, r2: usize, c2: usize) {
    rt.update(move |app, _tx| {
        app.spreadsheet.set_selection(GridSelection::cells(
            GridCellPos::new(r1, c1),
            GridCellPos::new(r2, c2),
        ));
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn multi_row_column_and_keyboard_menus_close_and_act_by_selection() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=96 C=80\n@frozen rows=1 columns=1\n@format A1:C1 bold\n@rows 1\nH1\tH2\tH3\nr2\tr2b\tr2c\nr3\tr3b\tr3c\nr4\tr4b\tr4c\nr5\tr5b\tr5c\nr6\tr6b\tr6c\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Right-click inside a multi-row selection keeps it; labels carry the count and span.
    select_rows(&mut rt, 2, 4);
    right_click_key(&mut rt, "sheet-grid-rowhead-3");
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Insert 3 rows above".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Insert 3 rows below".to_owned()),
        "{labels:?}"
    );
    assert!(labels.contains(&"Delete rows 3-5".to_owned()), "{labels:?}");
    assert_eq!(rt.state.spreadsheet.selection.kind, GridSelectionKind::Rows);
    rt.click("sheet-menu-row-insert-below");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "3 rows inserted below");
    let after_below = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_below.contains("@rows 9\nr6\tr6b\tr6c\n"),
        "{after_below}"
    );
    assert!(
        after_below.contains("@columns A=130 B=96 C=80"),
        "{after_below}"
    );
    assert!(
        after_below.contains("@frozen rows=1 columns=1"),
        "{after_below}"
    );
    assert!(after_below.contains("@format A1:C1 bold"), "{after_below}");
    assert_eq!(rt.state.spreadsheet.selection.kind, GridSelectionKind::Rows);
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 2);
    assert_eq!(rt.state.spreadsheet.selection.focus.row, 4);
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "insert below undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Right-click outside the selection selects that heading first.
    select_cells(&mut rt, 1, 1, 2, 2);
    right_click_key(&mut rt, "sheet-grid-rowhead-0");
    assert_eq!(rt.state.spreadsheet.selection.kind, GridSelectionKind::Rows);
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 0);
    assert!(menu_labels(&rt).contains(&"Delete row 1".to_owned()));
    // Escape closes the menu without changing anything else.
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.spreadsheet.chrome.menu.is_none());

    // Right-click inside a cell range keeps the range and acts on its rows.
    select_cells(&mut rt, 1, 1, 2, 2);
    right_click_key(&mut rt, "sheet-grid-rowhead-1");
    assert_eq!(
        rt.state.spreadsheet.selection.kind,
        GridSelectionKind::Cells
    );
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        GridCellPos::new(1, 1)
    );
    assert!(menu_labels(&rt).contains(&"Insert 2 rows above".to_owned()));

    // Keyboard reaches the same row and column menu from the grid.
    send_key(&mut rt, Key::Escape, Mods::default());
    rt.update(|app, tx| {
        app.open_selection_menu_keyboard(tx);
    });
    rt.frame(1.0 / 60.0);
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Insert 2 rows above".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Insert 2 columns left".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "Delete columns B-C"),
        "{labels:?}"
    );
    // A click elsewhere closes the menu.
    rt.click("sheet-menu-backdrop");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.chrome.menu.is_none());

    // Column menus use column letters and operate on every selected column.
    select_cols(&mut rt, 1, 2);
    right_click_key(&mut rt, "sheet-grid-colhead-2");
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Insert 2 columns left".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Insert 2 columns right".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Delete columns B-C".to_owned()),
        "{labels:?}"
    );
    rt.click("sheet-menu-col-insert-left");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "columns inserted left");
    let after_cols = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_cols.contains("@columns A=130 D=96 E=80"),
        "{after_cols}"
    );
    assert!(after_cols.contains("@format A1:E1 bold"), "{after_cols}");
    assert_eq!(
        rt.state.spreadsheet.selection.kind,
        GridSelectionKind::Columns
    );
    assert_eq!(rt.state.spreadsheet.selection.anchor.col, 3);
    assert_eq!(rt.state.spreadsheet.selection.focus.col, 4);
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "column insert undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Delete selected rows and columns; undo restores them.
    select_rows(&mut rt, 3, 5);
    right_click_key(&mut rt, "sheet-grid-rowhead-4");
    rt.click("sheet-menu-row-delete");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "rows 4-6 deleted");
    let after_rows = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(!after_rows.contains("r4\t"), "{after_rows}");
    assert!(!after_rows.contains("r6\t"), "{after_rows}");
    assert_eq!(rt.state.spreadsheet.selection.kind, GridSelectionKind::Rows);
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 3);
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "rows restored");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    select_cols(&mut rt, 1, 2);
    right_click_key(&mut rt, "sheet-grid-colhead-1");
    rt.click("sheet-menu-col-delete");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "columns B-C deleted");
    let after_delete_cols = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_delete_cols.contains("@columns A=130"),
        "{after_delete_cols}"
    );
    assert!(
        after_delete_cols.contains("@format A1 bold"),
        "{after_delete_cols}"
    );
    assert_eq!(
        rt.state.spreadsheet.selection.kind,
        GridSelectionKind::Columns
    );
    assert_eq!(rt.state.spreadsheet.selection.anchor.col, 1);
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "columns restored");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn quick_inserts_and_typing_after_insert_never_hit_the_wrong_rows() {
    use rain_app::sheet_actions::SheetMenuAction;
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\tr1b\nr2\tr2b\nr3\tr3b\nr4\tr4b\nr5\tr5b\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Press "Insert 1 row above" three times quickly without waiting for replies.
    select_rows(&mut rt, 3, 3);
    rt.update(|app, tx| {
        for _ in 0..3 {
            app.open_row_heading_menu(3, [300.0, 300.0], tx);
            app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
        }
    });
    pump_until(&mut rt, "three rows inserted", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| overview.rev.0 >= 4)
    });
    let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        text.contains("@rows 1\nr1\tr1b\nr2\tr2b\nr3\tr3b\n@rows 7\nr4\tr4b\nr5\tr5b\n"),
        "{text}"
    );
    assert!(rt.state.spreadsheet.edit.failed_edits.is_empty());
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 6);
    stop(rt, &tokio_rt);

    // Insert above and type at once: the typed text lands in the moved cell.
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    select_rows(&mut rt, 1, 1);
    rt.update(|app, tx| {
        app.open_row_heading_menu(1, [300.0, 300.0], tx);
        app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
    });
    rt.frame(1.0 / 60.0);
    start_typing(&mut rt, "typed");
    commit_edit(&mut rt);
    wait_idle(&mut rt, "insert then typing");
    let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        text.contains("@rows 1\nr1\tr1b\n@rows 3\ntyped\tr2b\nr3\tr3b\nr4\tr4b\nr5\tr5b\n"),
        "{text}"
    );
    assert_eq!(
        rt.state
            .spreadsheet
            .cells
            .get(&CellRef::parse_a1("A3").unwrap())
            .map(|c| c.displayed.as_str()),
        Some("typed")
    );
    stop(rt, &tokio_rt);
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
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(path, &batch))
        .expect("external edit")
        .rev
}

#[test]
fn external_insert_delete_rename_and_delete_sheet_while_typing_keep_text_safe() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\nr2\nr3\n\n@sheet Other\n@rows 1\n=Data!A1\n";
    // Insert above the cell being edited.
    {
        let (_tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        open_sheet(&mut rt, &path);
        rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(1, 0)));
        rt.frame(1.0 / 60.0);
        start_typing(&mut rt, "draft");
        external_op(
            &client,
            &tokio_rt,
            &path,
            rain_core::EditOp::InsertRows {
                sheet: "Data".into(),
                row: 2,
                count: 1,
                restore: None,
            },
        );
        pump_until(&mut rt, "draft follows insert", |app| {
            app.spreadsheet.edit.edit_cell == Some(CellRef::parse_a1("A3").unwrap())
                && app.spreadsheet.edit.buffer.text == "draft"
        });
        commit_edit(&mut rt);
        wait_idle(&mut rt, "moved draft saved");
        let text = fs::read_to_string(
            rt.state
                .spreadsheet
                .path
                .as_ref()
                .map(|_| _tmp.path().join("S.sheet"))
                .unwrap(),
        )
        .unwrap();
        assert!(text.contains("@rows 1\nr1\n@rows 3\ndraft\nr3\n"), "{text}");
        stop(rt, &tokio_rt);
    }

    // Delete the edited row: text stays, is not saved elsewhere, commit refuses safely.
    {
        let (tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        open_sheet(&mut rt, &path);
        rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(1, 0)));
        rt.frame(1.0 / 60.0);
        start_typing(&mut rt, "lost");
        external_op(
            &client,
            &tokio_rt,
            &path,
            rain_core::EditOp::DeleteRows {
                sheet: "Data".into(),
                row: 2,
                count: 1,
                restore: None,
            },
        );
        pump_until(&mut rt, "deleted row notice", |app| {
            app.spreadsheet.edit.edit_deleted
                && app
                    .spreadsheet
                    .edit
                    .notice
                    .as_deref()
                    .is_some_and(|n| n.contains("deleted"))
        });
        assert_eq!(rt.state.spreadsheet.edit.buffer.text, "lost");
        commit_edit(&mut rt);
        assert_eq!(rt.state.spreadsheet.edit.buffer.text, "lost");
        assert_ne!(
            rt.state.spreadsheet.edit.mode,
            rain_app::spreadsheet_edit::EditMode::Select
        );
        let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
        assert!(!text.contains("lost"), "{text}");
        assert!(text.contains("@rows 1\nr1\nr3\n"), "{text}");
        stop(rt, &tokio_rt);
    }

    // Rename the Sheet while typing: draft and formula links follow it.
    {
        let (tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        open_sheet(&mut rt, &path);
        rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(0, 0)));
        rt.frame(1.0 / 60.0);
        start_typing(&mut rt, "kept");
        external_op(
            &client,
            &tokio_rt,
            &path,
            rain_core::EditOp::RenameSheet {
                sheet: "Data".into(),
                name: "Renamed".into(),
                restore: None,
            },
        );
        pump_until(&mut rt, "draft follows sheet rename", |app| {
            app.spreadsheet.edit.edit_sheet.as_deref() == Some("Renamed")
                && app.spreadsheet.active_sheet_name() == Some("Renamed")
                && app.spreadsheet.edit.buffer.text == "kept"
        });
        assert_eq!(
            rt.state.spreadsheet.selection.anchor,
            GridCellPos::new(0, 0)
        );
        commit_edit(&mut rt);
        wait_idle(&mut rt, "draft saved in renamed sheet");
        let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
        assert!(
            text.contains("@sheet Renamed\n@rows 1\nkept\nr2\nr3\n"),
            "{text}"
        );
        assert!(text.contains("=Renamed!A1"), "{text}");
        assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Renamed"));
        assert_eq!(
            rt.state.spreadsheet.selection.anchor,
            GridCellPos::new(1, 0)
        );
        stop(rt, &tokio_rt);
    }

    // Delete the Sheet while typing: text stays, is not saved, and a neighbour opens.
    {
        let (tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        open_sheet(&mut rt, &path);
        rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(0, 0)));
        rt.frame(1.0 / 60.0);
        start_typing(&mut rt, "gone");
        external_op(
            &client,
            &tokio_rt,
            &path,
            rain_core::EditOp::DeleteSheet {
                sheet: "Data".into(),
                restore: None,
            },
        );
        pump_until(&mut rt, "sheet deleted while typing", |app| {
            app.spreadsheet.edit.edit_deleted
                && app.spreadsheet.active_sheet_name() == Some("Other")
                && app
                    .spreadsheet
                    .edit
                    .notice
                    .as_deref()
                    .is_some_and(|n| n.contains("deleted"))
        });
        assert_eq!(rt.state.spreadsheet.edit.buffer.text, "gone");
        commit_edit(&mut rt);
        assert_eq!(rt.state.spreadsheet.edit.buffer.text, "gone");
        let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
        assert!(!text.contains("gone"), "{text}");
        assert!(!text.contains("@sheet Data"), "{text}");
        stop(rt, &tokio_rt);
    }
}

fn set_rename_text(rt: &mut Runtime<RainApp>, text: &str) {
    let text = text.to_owned();
    rt.update(move |app, _tx| {
        if let Some(rename) = app.spreadsheet.chrome.rename.as_mut() {
            rename.edit.replace_text(text);
            rename.error = None;
        }
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn sheet_tabs_add_rename_validate_cancel_and_undo() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nvalue\n\n@sheet Second\n@rows 1\nother\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // The + button adds a Sheet and opens it; undo removes it and returns to a neighbour.
    click_key(&mut rt, "sheet-tab-add");
    pump_until(&mut rt, "sheet added and opened", |app| {
        app.spreadsheet.overview.as_ref().is_some_and(|overview| {
            overview.sheets.len() == 3 && app.spreadsheet.active_sheet_name() == Some("Sheet1")
        }) && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    let added = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(added.contains("@sheet Sheet1"), "{added}");
    send_cmd(&mut rt, 'z', false);
    pump_until(&mut rt, "added sheet undone", |app| {
        app.spreadsheet.overview.as_ref().is_some_and(|overview| {
            overview.sheets.len() == 2 && app.spreadsheet.active_sheet_name() != Some("Sheet1")
        }) && app.spreadsheet.edit.queue.is_empty()
            && app.spreadsheet.edit.in_flight.is_none()
    });
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Right-clicking a tab opens the Sheet menu; Rename focuses the inline field.
    right_click_key(&mut rt, "sheet-tab-1");
    let labels = menu_labels(&rt);
    assert!(labels.contains(&"Rename Sheet".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Move Sheet Left".to_owned()), "{labels:?}");
    assert!(
        labels.contains(&"Move Sheet Right".to_owned()),
        "{labels:?}"
    );
    assert!(labels.contains(&"Delete Sheet".to_owned()), "{labels:?}");
    rt.click("sheet-menu-sheet-rename");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("sheet-tab-rename").is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-tab-rename") && e.focused)
    );

    // Invalid and duplicate names keep the field open and show the reason.
    set_rename_text(&mut rt, "   ");
    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.spreadsheet.chrome.rename.is_some());
    assert_eq!(
        rt.state
            .spreadsheet
            .chrome
            .rename
            .as_ref()
            .and_then(|r| r.error.clone())
            .as_deref(),
        Some("A Sheet name cannot be empty.")
    );
    assert!(rt.find("sheet-rename-error").is_some());
    set_rename_text(&mut rt, "data");
    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.spreadsheet.chrome.rename.is_some());
    assert!(
        rt.state
            .spreadsheet
            .chrome
            .rename
            .as_ref()
            .and_then(|r| r.error.as_deref())
            .is_some_and(|e| e.contains("already exists"))
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Escape cancels without changing the Sheet.
    set_rename_text(&mut rt, "Cancelled");
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.spreadsheet.chrome.rename.is_none());
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Double-click also starts renaming in place; Return commits.
    let tab = element_rect(&rt, "sheet-tab-1");
    let x = tab[0] + tab[2] * 0.5;
    let y = tab[1] + tab[3] * 0.5;
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.spreadsheet.chrome.rename.is_some(),
        "double-click should start rename"
    );
    set_rename_text(&mut rt, "Renamed");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "sheet renamed");
    let renamed = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(renamed.contains("@sheet Renamed"), "{renamed}");
    assert!(!renamed.contains("@sheet Second"), "{renamed}");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Renamed"));
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "sheet rename undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    send_cmd(&mut rt, 'z', true);
    wait_idle(&mut rt, "sheet rename redone");
    assert!(
        fs::read_to_string(tmp.path().join("S.sheet"))
            .unwrap()
            .contains("@sheet Renamed")
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "rename undone again");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn sheet_tabs_reorder_by_drag_and_menu_and_delete_with_neighbours_and_refs() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nvalue\nsecond\n\n@sheet Second\n@rows 1\nother\n\n@sheet Third\n@rows 1\nthird\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(1, 0)));
    rt.frame(1.0 / 60.0);

    // Drag tab 1 (Second) to the left of tab 0 (Data): visible gap state then drop.
    let first = element_rect(&rt, "sheet-tab-0");
    let second = element_rect(&rt, "sheet-tab-1");
    let (sx, sy) = (second[0] + second[2] * 0.5, second[1] + second[3] * 0.5);
    let (tx, ty) = (first[0] + 4.0, first[1] + first[3] * 0.5);
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx + 12.0, sy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(tx, ty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.spreadsheet.chrome.drag.target_gap, Some(0));
    assert!(rt.find("sheet-tab-drop-0").is_some());
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "sheet dragged");
    let names: Vec<String> = rt
        .state
        .spreadsheet
        .overview
        .as_ref()
        .unwrap()
        .sheets
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(names, vec!["Second", "Data", "Third"]);
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Data"));
    assert_eq!(
        rt.state.spreadsheet.selection.anchor,
        GridCellPos::new(1, 0)
    );

    // Sheet menu can move it back; undo/redo keep the active Sheet.
    right_click_key(&mut rt, "sheet-tab-1");
    rt.click("sheet-menu-sheet-left");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "sheet moved left");
    let names: Vec<String> = rt
        .state
        .spreadsheet
        .overview
        .as_ref()
        .unwrap()
        .sheets
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(names, vec!["Data", "Second", "Third"]);
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "move left undone");
    assert!(
        fs::read_to_string(tmp.path().join("S.sheet"))
            .unwrap()
            .contains("@sheet Second\n@rows 1\nother\n\n@sheet Data")
    );
    send_cmd(&mut rt, 'z', true);
    wait_idle(&mut rt, "move left redone");
    let redone = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        redone.contains("@sheet Data\n@rows 1\nvalue\nsecond\n\n@sheet Second"),
        "{redone}"
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "move left undone again");

    // Deleting the open Sheet opens its neighbour; undo brings it back and opens it.
    // Current order is Second, Data, Third and Data is open.
    let before_delete = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    right_click_key(&mut rt, "sheet-tab-1");
    rt.click("sheet-menu-sheet-delete");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "active sheet deleted");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Third"));
    assert!(
        !fs::read_to_string(tmp.path().join("S.sheet"))
            .unwrap()
            .contains("@sheet Data")
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "deleted sheet restored");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Data"));
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        before_delete
    );
    stop(rt, &tokio_rt);

    // Last Sheet cannot be deleted; the reason is shown in the menu.
    let single = "# rain-spreadsheet 1\n\n@sheet Only\n@rows 1\nvalue\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("One.sheet", single)]);
    let path = SpreadsheetPath::new("One.sheet").unwrap();
    open_sheet(&mut rt, &path);
    right_click_key(&mut rt, "sheet-tab-0");
    assert!(
        menu_labels(&rt).contains(&"Delete Sheet".to_owned()),
        "{:?}",
        menu_labels(&rt)
    );
    let reason = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-menu-sheet-delete-reason"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(reason.contains("last Sheet cannot be deleted"), "{reason}");
    send_key(&mut rt, Key::Escape, Mods::default());
    stop(rt, &tokio_rt);

    // Deleting a Sheet that formulas elsewhere point at says so, and undo restores.
    let refs =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n5\n\n@sheet Summary\n@rows 1\n=Data!A1\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Refs.sheet", refs)]);
    let path = SpreadsheetPath::new("Refs.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.click("sheet-tab-1");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "summary open", |app| {
        app.spreadsheet.active_sheet_name() == Some("Summary")
    });
    right_click_key(&mut rt, "sheet-tab-0");
    rt.click("sheet-menu-sheet-delete");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "sheet deleted with refs notice", |app| {
        app.spreadsheet
            .sheet_notice
            .as_deref()
            .is_some_and(|n| n.contains("Deleted Sheet \"Data\"") && n.contains("#REF!"))
    });
    let deleted = fs::read_to_string(tmp.path().join("Refs.sheet")).unwrap();
    assert!(!deleted.contains("@sheet Data"), "{deleted}");
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "referenced sheet restored");
    assert_eq!(
        fs::read_to_string(tmp.path().join("Refs.sheet")).unwrap(),
        refs
    );
    stop(rt, &tokio_rt);
}

#[test]
fn many_tabs_and_long_names_fit_a_narrow_window() {
    let mut text = String::from("# rain-spreadsheet 1\n");
    for index in 0..12 {
        text.push_str(&format!(
            "\n@sheet Long Sheet Name {index}\n@rows 1\ncell {index}\n"
        ));
    }
    let (_tmp, tokio_rt, _client, mut rt) =
        start_app_with_size(&[("Wide.sheet", text.as_str())], (760.0, 560.0));
    let path = SpreadsheetPath::new("Wide.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Activate a tab near the end so the strip must handle scrolling/clipping.
    rt.update(|app, _tx| app.switch_sheet(10));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.overflow_warnings().is_empty(),
        "overflow warnings: {:?} calc={:?} rev={:?}",
        rt.overflow_warnings(),
        rt.state.spreadsheet.calculation_problem,
        rt.state.spreadsheet.rev
    );
    let add = element_rect(&rt, "sheet-tab-add");
    assert!(
        add[0] >= 0.0 && add[0] + add[2] <= 760.5,
        "add button out of window: {add:?}"
    );
    let footer = element_rect(&rt, "sheet-footer");
    assert!(
        footer[0] + footer[2] <= 760.5,
        "footer overflow: {footer:?}"
    );
    assert!(rt.find("sheet-tabs-scroll").is_some());
    stop(rt, &tokio_rt);
}

#[test]
fn result_change_refusal_explains_cell_and_insert_anyway_is_one_undo() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1 H\n=SUM(A3:INDEX(A:F,4,2))\n@rows 3\n5\t4\n@rows 4\n\t7\n";
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("Data.sheet", initial)]);
    let path = SpreadsheetPath::new("Data.sheet").unwrap();
    open_sheet(&mut rt, &path);
    let canonical = rain_core::Spreadsheet::parse(initial).unwrap().to_text();

    select_rows(&mut rt, 1, 1);
    right_click_key(&mut rt, "sheet-grid-rowhead-1");
    rt.click("sheet-menu-row-insert-above");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "result refusal banner", |app| {
        app.spreadsheet.chrome.result_refusal.is_some()
    });
    let banner = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-result-refusal-text"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(banner.contains("Data!H1"), "{banner}");
    assert!(banner.contains('9') && banner.contains("16"), "{banner}");
    assert!(banner.contains("INDEX"), "{banner}");
    assert!(rt.state.spreadsheet.chrome.menu.is_none());
    let apply_btn = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-refusal-apply"))
        .unwrap();
    assert_eq!(apply_btn.label.as_deref(), Some("Insert anyway"));
    assert_eq!(
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("sheet-refusal-cancel"))
            .and_then(|e| e.label),
        Some("Cancel".to_owned())
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("Data.sheet")).unwrap(),
        initial
    );

    // Cancel leaves the file and history untouched.
    rt.click("sheet-refusal-cancel");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.chrome.result_refusal.is_none());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Data.sheet")).unwrap(),
        initial
    );
    assert!(
        rt.state
            .spreadsheet
            .edit
            .histories
            .get(&path)
            .is_none_or(|h| h.undo.is_empty())
    );

    // Insert anyway accepts with allow_changed_results and adds one undo step.
    right_click_key(&mut rt, "sheet-grid-rowhead-1");
    rt.click("sheet-menu-row-insert-above");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "second refusal", |app| {
        app.spreadsheet.chrome.result_refusal.is_some()
    });
    rt.click("sheet-refusal-apply");
    pump_until(&mut rt, "insert anyway applied", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("H1").unwrap())
            .is_some_and(|cell| cell.displayed == "9")
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    let applied = fs::read_to_string(tmp.path().join("Data.sheet")).unwrap();
    assert!(applied.contains("=SUM(A4:INDEX(A:F,4,2))"), "{applied}");
    assert_eq!(
        rt.state
            .spreadsheet
            .edit
            .histories
            .get(&path)
            .map(|h| h.undo.len()),
        Some(1)
    );
    send_cmd(&mut rt, 'z', false);
    pump_until(&mut rt, "insert anyway undone", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("H1").unwrap())
            .is_some_and(|cell| cell.displayed == "16")
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    assert_eq!(
        fs::read_to_string(tmp.path().join("Data.sheet")).unwrap(),
        canonical
    );
    let cells = tokio_rt
        .block_on(client.read_spreadsheet_cells(
            &path,
            Some("Data"),
            Some(rain_core::CellRange::parse_a1("H1:H1").unwrap()),
            None,
            Some(10),
        ))
        .unwrap();
    assert_eq!(cells.cells[0].displayed, "16");
    stop(rt, &tokio_rt);
}

#[test]
fn limits_last_row_column_broken_formula_and_stale_revision_have_clear_messages() {
    use rain_app::sheet_actions::SheetMenuAction;
    // Inserting above a filled last row is refused by the server with a limit message.
    let last_row = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1048576\nx\n";
    {
        let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Last.sheet", last_row)]);
        let path = SpreadsheetPath::new("Last.sheet").unwrap();
        open_sheet(&mut rt, &path);
        rt.update(|app, tx| {
            app.spreadsheet.set_selection(GridSelection {
                anchor: GridCellPos::new(1_048_575, 0),
                focus: GridCellPos::new(1_048_575, 0),
                kind: GridSelectionKind::Rows,
            });
            app.open_row_heading_menu(1_048_575, [200.0, 200.0], tx);
            app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
        });
        pump_until(&mut rt, "last row limit notice", |app| {
            app.spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("push filled cells past the last row"))
        });
        assert!(rt.state.spreadsheet.edit.failed_edits.is_empty());
        assert_eq!(
            fs::read_to_string(tmp.path().join("Last.sheet")).unwrap(),
            last_row
        );

        // Inserting below the last row is disabled with a reason and changes nothing.
        rt.update(|app, tx| {
            app.open_row_heading_menu(1_048_575, [200.0, 200.0], tx);
            let entries = app.sheet_menu_entries();
            let below = entries
                .iter()
                .find(|e| e.action == SheetMenuAction::InsertRowsBelow)
                .unwrap();
            assert!(below.disabled);
            assert_eq!(
                below.reason.as_deref(),
                Some("Cannot insert rows below the last row.")
            );
            app.run_sheet_menu_action(SheetMenuAction::InsertRowsBelow, tx);
        });
        assert!(
            rt.state
                .spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("Cannot insert rows below the last row"))
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("Last.sheet")).unwrap(),
            last_row
        );

        // Same for the last column via the column menu.
        rt.update(|app, tx| {
            app.spreadsheet.set_selection(GridSelection {
                anchor: GridCellPos::new(0, 16_383),
                focus: GridCellPos::new(0, 16_383),
                kind: GridSelectionKind::Columns,
            });
            app.open_column_heading_menu(16_383, [400.0, 200.0], tx);
            let entries = app.sheet_menu_entries();
            let right = entries
                .iter()
                .find(|e| e.action == SheetMenuAction::InsertColumnsRight)
                .unwrap();
            assert!(right.disabled);
            assert_eq!(
                right.reason.as_deref(),
                Some("Cannot insert columns to the right of the last column.")
            );
            app.run_sheet_menu_action(SheetMenuAction::InsertColumnsRight, tx);
        });
        assert!(
            rt.state.spreadsheet.edit.notice.as_deref().is_some_and(
                |n| n.contains("Cannot insert columns to the right of the last column")
            )
        );
        stop(rt, &tokio_rt);
    }

    // A formula that cannot be rewritten safely is refused with its cell, never accepted.
    let broken = "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=INVALID(A1\n";
    {
        let (tmp, tokio_rt, _client, mut rt) = start_app(&[("Broken.sheet", broken)]);
        let path = SpreadsheetPath::new("Broken.sheet").unwrap();
        open_sheet(&mut rt, &path);
        select_rows(&mut rt, 0, 0);
        right_click_key(&mut rt, "sheet-grid-rowhead-0");
        rt.click("sheet-menu-row-insert-above");
        rt.frame(1.0 / 60.0);
        pump_until(&mut rt, "broken formula notice", |app| {
            app.spreadsheet.edit.notice.is_some()
        });
        let notice = rt.state.spreadsheet.edit.notice.clone().unwrap();
        assert!(notice.contains("break a formula"), "{notice}");
        assert!(notice.contains("S!A2"), "{notice}");
        assert!(rt.state.spreadsheet.edit.failed_edits.is_empty());
        assert_eq!(
            fs::read_to_string(tmp.path().join("Broken.sheet")).unwrap(),
            broken
        );
        stop(rt, &tokio_rt);
    }

    // A stale structural edit is refused with a clear message and the newer file stays.
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\nr2\n";
    {
        let (tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
        let path = SpreadsheetPath::new("S.sheet").unwrap();
        open_sheet(&mut rt, &path);
        let newer = external_op(
            &client,
            &tokio_rt,
            &path,
            rain_core::EditOp::InsertRows {
                sheet: "Data".into(),
                row: 1,
                count: 1,
                restore: None,
            },
        );
        rt.update(|app, tx| {
            app.open_row_heading_menu(0, [300.0, 300.0], tx);
            app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
        });
        pump_until(&mut rt, "stale structure notice", |app| {
            app.spreadsheet
                .edit
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("not applied") && n.contains("moved"))
        });
        assert!(rt.state.spreadsheet.edit.failed_edits.is_empty());
        assert!(rt.state.spreadsheet.rev.is_some_and(|rev| rev.0 >= newer.0));
        let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
        // Only the external insert happened: r1 and r2 moved down one row.
        assert!(text.contains("@rows 2\nr1\nr2\n"), "{text}");
        assert_eq!(text.matches("r1").count(), 1, "{text}");
        stop(rt, &tokio_rt);
    }
}

#[test]
fn deleting_all_rows_or_all_columns_is_handled_and_undo_restores() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na\tb\nc\td\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Select every column through its heading and delete them all.
    select_cols(&mut rt, 0, 16_383);
    right_click_key(&mut rt, "sheet-grid-colhead-0");
    let labels = menu_labels(&rt);
    assert!(
        labels.iter().any(|l| l.starts_with("Delete columns A-")),
        "{labels:?}"
    );
    rt.click("sheet-menu-col-delete");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "all columns deleted");
    let no_cols = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        !no_cols.contains("@rows") && !no_cols.contains('\t'),
        "{no_cols}"
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "all columns restored");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Select every row and delete them all; undo restores.
    select_rows(&mut rt, 0, 1_048_575);
    right_click_key(&mut rt, "sheet-grid-rowhead-0");
    let labels = menu_labels(&rt);
    assert!(
        labels.iter().any(|l| l == "Delete rows 1-1048576"),
        "{labels:?}"
    );
    rt.click("sheet-menu-row-delete");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "all rows deleted");
    let no_rows = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        !no_rows.contains("@rows") && !no_rows.contains('\t'),
        "{no_rows}"
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "all rows restored");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    stop(rt, &tokio_rt);
}

#[test]
fn undo_and_redo_cover_typed_and_menu_actions_and_open_the_affected_sheet() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\n1\n\n@sheet Other\n@rows 1\nh\nx\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Type in Data.
    rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(0, 0)));
    rt.frame(1.0 / 60.0);
    start_typing(&mut rt, "typed");
    commit_edit(&mut rt);
    wait_idle(&mut rt, "typed cell saved");
    assert!(
        fs::read_to_string(tmp.path().join("S.sheet"))
            .unwrap()
            .contains("@sheet Data\n@rows 1\ntyped\n")
    );

    // Switch to Other and insert a row above row 2.
    rt.click("sheet-tab-1");
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "Other open", |app| {
        app.spreadsheet.active_sheet_name() == Some("Other")
    });
    select_rows(&mut rt, 1, 1);
    right_click_key(&mut rt, "sheet-grid-rowhead-1");
    rt.click("sheet-menu-row-insert-above");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "Other row inserted");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Other"));
    let after_both = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_both.contains("@sheet Other\n@rows 1\nh\n@rows 3\nx\n"),
        "{after_both}"
    );

    // Undo the insert in Other, then undo the typed cell in Data: the app opens Data.
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "Other insert undone");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Other"));
    send_cmd(&mut rt, 'z', false);
    pump_until(&mut rt, "typed edit undone on Data", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
            && app
                .spreadsheet
                .cells
                .get(&CellRef::parse_a1("A1").unwrap())
                .is_some_and(|cell| cell.displayed == "1")
    });
    wait_idle(&mut rt, "undo idle");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Redo both: redo the typed cell in Data, then the row insert and open Other.
    send_cmd(&mut rt, 'z', true);
    wait_idle(&mut rt, "typed edit redone");
    assert_eq!(rt.state.spreadsheet.active_sheet_name(), Some("Data"));
    send_cmd(&mut rt, 'z', true);
    pump_until(&mut rt, "row insert redone on Other", |app| {
        app.spreadsheet.active_sheet_name() == Some("Other")
            && app.spreadsheet.overview.as_ref().is_some_and(|overview| {
                overview.sheets.iter().any(|sheet| {
                    sheet.name == "Other"
                        && sheet.used_range.is_some_and(|range| range.end.row == 3)
                })
            })
    });
    wait_idle(&mut rt, "redo idle");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        after_both
    );
    stop(rt, &tokio_rt);
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

fn settle(rt: &mut Runtime<RainApp>, label: &str) {
    settle_inner(rt, label, false);
}

fn settle_history(rt: &mut Runtime<RainApp>, label: &str) {
    settle_inner(rt, label, true);
}

fn settle_inner(rt: &mut Runtime<RainApp>, label: &str, allow_hidden_notice: bool) {
    record_random_step(format!("settle {label}"));
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        if let Some(notice) = rt.state.spreadsheet.edit.notice.clone() {
            let hidden = notice.starts_with("Row ")
                && notice.ends_with("is hidden by the filter; clear the filter to see it.");
            if allow_hidden_notice && hidden {
                record_random_step(format!("hidden notice during {label}: {notice}"));
            } else {
                let lower = notice.to_lowercase();
                assert!(
                    !notice.starts_with("Could not ")
                        && !lower.contains("could not")
                        && !lower.contains("failed"),
                    "unexpected error notice during {label}: {notice:?}; steps={:?}",
                    random_steps()
                );
                record_random_step(format!("refusal during {label}: {notice}"));
            }
            rt.state.spreadsheet.edit.notice = None;
        }
        let idle = {
            let app = &rt.state;
            let spread = &app.spreadsheet;
            spread.edit.in_flight.is_none()
                && spread.edit.queue.is_empty()
                && spread.edit.failed_edits.is_empty()
                && spread.edit.conflicts.is_empty()
                && spread.chrome.result_refusal.is_none()
                && spread.edit.notice.is_none()
                && spread.chrome.pending_open_sheet.is_none()
                && spread.chrome.pending_history_sheet.is_none()
                && spread.filters.pending_hidden.is_none()
                && spread
                    .overview
                    .as_ref()
                    .is_some_and(|overview| app.spreadsheet.rev == Some(overview.rev))
                && !spread.loading_overview
                && spread.clipboard.copy_request.is_none()
                && spread.clipboard.pending_write.is_none()
                && spread.clipboard.fill_drag.is_none()
        };
        if idle {
            for _ in 0..2 {
                rt.update(|state, _tx| {
                    state.drain_messages();
                    state.pump_sheet_edits();
                });
                rt.frame(1.0 / 60.0);
            }
            return;
        }
        if let Some(pending) = rt.state.spreadsheet.filters.pending_hidden.as_ref() {
            let pending_desc = format!(
                "path={:?} sheet={:?} hidden={:?} action={:?}",
                pending.path, pending.sheet, pending.hidden_rows, pending.action
            );
            if let Err(err) = rt.try_click("sheet-hidden-confirm") {
                if rt.state.spreadsheet.filters.pending_hidden.is_none() {
                    continue;
                }
                let keys: Vec<String> = rt
                    .elements()
                    .into_iter()
                    .filter_map(|e| e.key)
                    .filter(|k| {
                        k.contains("hidden")
                            || k.starts_with("sheet-sort")
                            || k.starts_with("sheet-filter")
                    })
                    .collect();
                panic!(
                    "settle {label}: hidden confirm click failed: {err}; pending={pending_desc}; active_view={:?}; active_sheet={:?}; panel={} sort={} notice={:?}; keys={keys:?}; steps={:?}",
                    rt.state.active_view,
                    rt.state.spreadsheet.active_sheet_name(),
                    rt.state.spreadsheet.filters.panel.is_some(),
                    rt.state.spreadsheet.sort_dialog.is_some(),
                    rt.state.spreadsheet.edit.notice,
                    random_steps(),
                );
            }
            rt.frame(1.0 / 60.0);
            continue;
        }
        if rt.state.spreadsheet.chrome.result_refusal.is_some() {
            if let Err(err) = rt.try_click("sheet-refusal-apply") {
                if rt.state.spreadsheet.chrome.result_refusal.is_none() {
                    continue;
                }
                panic!(
                    "settle {label}: result refusal apply click failed: {err}; refusal={:?}; steps={:?}",
                    rt.state
                        .spreadsheet
                        .chrome
                        .result_refusal
                        .as_ref()
                        .map(|r| (r.message.clone(), r.apply_label.clone())),
                    random_steps(),
                );
            }
            rt.frame(1.0 / 60.0);
            continue;
        }
        assert!(
            Instant::now() < deadline,
            "settle timed out for {label}: mode={:?} notice={:?} failure={:?} refusal={:?} conflicts={} failed={} queue={} inflight={} rev={:?} overview_rev={:?} pending_open={:?} steps={:?}",
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state
                .spreadsheet
                .chrome
                .result_refusal
                .as_ref()
                .map(|r| r.apply_label.clone()),
            rt.state.spreadsheet.edit.conflicts.len(),
            rt.state.spreadsheet.edit.failed_edits.len(),
            rt.state.spreadsheet.edit.queue.len(),
            rt.state.spreadsheet.edit.in_flight.is_some(),
            rt.state.spreadsheet.rev,
            rt.state.spreadsheet.overview.as_ref().map(|o| o.rev),
            rt.state.spreadsheet.chrome.pending_open_sheet,
            random_steps(),
        );
        std::thread::sleep(Duration::from_millis(8));
    }
}

thread_local! {
    static RANDOM_STEPS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn record_random_step(step: impl Into<String>) {
    RANDOM_STEPS.with(|steps| {
        let mut steps = steps.borrow_mut();
        steps.push(step.into());
        if steps.len() > 100 {
            steps.remove(0);
        }
    });
}

fn random_steps() -> Vec<String> {
    RANDOM_STEPS.with(|steps| steps.borrow().clone())
}

fn random_focus_grid(rt: &mut Runtime<RainApp>) {
    rt.update(|_app, tx| tx.focus("sheet-grid", false));
    rt.frame(1.0 / 60.0);
}

fn random_text_key(rt: &mut Runtime<RainApp>, ch: char) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn random_drag_cells(rt: &mut Runtime<RainApp>, from: (usize, usize), to: (usize, usize)) {
    let a = element_rect(rt, &format!("sheet-grid-cell-{}-{}", from.0, from.1));
    let b = element_rect(rt, &format!("sheet-grid-cell-{}-{}", to.0, to.1));
    let (ax, ay) = (a[0] + a[2] * 0.5, a[1] + a[3] * 0.5);
    let (bx, by) = (b[0] + b[2] * 0.5, b[1] + b[3] * 0.5);
    rt.pointer_move(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.pointer_move((ax + bx) * 0.5, (ay + by) * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
}

fn run_random_round(seed: u64) {
    use rain_app::sheet_actions::SheetMenuAction;
    record_random_step(format!("seed {seed}"));
    let raw = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=96\n@frozen rows=1\n@format A1:B1 bold\n@rows 1\nh1\th2\n1\t2\n3\t4\n5\t6\n\n@sheet Other\n@rows 1\nhello\tworld\n";
    let original = rain_core::Spreadsheet::parse(raw).unwrap().to_text();
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("Random.sheet", original.as_str())]);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let path = SpreadsheetPath::new("Random.sheet").unwrap();
    open_sheet(&mut rt, &path);
    let mut rng = Rng(seed);
    let mut step = 0usize;
    for _ in 0..36 {
        step += 1;
        let kind = rng.range(142);
        record_random_step(format!(
            "step {step} kind {kind} mode={:?}",
            rt.state.spreadsheet.edit.mode
        ));
        if kind < 14 {
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target = rng.range(sheet_count);
            let row = rng.range(8);
            let col = rng.range(4);
            rt.update(move |app, _tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet
                    .set_selection(GridSelection::single(row, col));
                app.spreadsheet.sync_edit_to_selection();
            });
            rt.frame(1.0 / 60.0);
            let text = match rng.range(4) {
                0 => format!("{}", rng.range(1000)),
                1 => format!("t{step}"),
                2 => format!("=A1+{}", rng.range(5)),
                _ => format!("note {step}"),
            };
            start_typing(&mut rt, &text);
            if rt.state.spreadsheet.edit.mode == rain_app::spreadsheet_edit::EditMode::Select {
                rt.update(|app, _tx| app.spreadsheet.edit.notice = None);
            } else {
                commit_edit(&mut rt);
            }
            settle(&mut rt, &format!("step {step} typed {text}"));
        } else if kind < 18 {
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target_sheet_index = rng.range(sheet_count);
            let requested_row = 2 + rng.range(6);
            let requested_col = 2 + rng.range(2);
            rt.update(move |app, _tx| {
                if app.spreadsheet.active_sheet != target_sheet_index {
                    app.switch_sheet(target_sheet_index);
                }
                app.spreadsheet
                    .set_selection(GridSelection::single(requested_row, requested_col));
                app.spreadsheet.sync_edit_to_selection();
            });
            rt.frame(1.0 / 60.0);
            random_focus_grid(&mut rt);
            // A filter can move the selection to a visible row when the requested row is hidden.
            let selected = rt.state.spreadsheet.selection.anchor;
            let original_row = selected.row;
            let original_col = selected.col;
            random_text_key(&mut rt, '=');
            let original_sheet = rt
                .state
                .spreadsheet
                .active_sheet_name()
                .map(str::to_owned)
                .expect("sheet name");
            let picks = 1 + rng.range(2);
            for pick_index in 0..picks {
                if pick_index > 0 {
                    random_text_key(&mut rt, '+');
                }
                let gesture = rng.range(4);
                record_random_step(format!(
                    "pick gesture {gesture} picks={picks} index={pick_index}"
                ));
                match gesture {
                    0 => {
                        let row = rng.range(6);
                        let col = rng.range(4);
                        click_key(&mut rt, &format!("sheet-grid-cell-{row}-{col}"));
                    }
                    1 => {
                        let r1 = rng.range(5);
                        let c1 = rng.range(3);
                        let r2 = (r1 + rng.range(2)).min(5);
                        let c2 = (c1 + rng.range(2)).min(3);
                        random_drag_cells(&mut rt, (r1, c1), (r2, c2));
                    }
                    2 => {
                        let key = match rng.range(4) {
                            0 => Key::Right,
                            1 => Key::Down,
                            2 => Key::Left,
                            _ => Key::Up,
                        };
                        let shift = rng.range(2) == 0;
                        let mods = if shift {
                            Mods {
                                shift: true,
                                ..Mods::default()
                            }
                        } else {
                            Mods::default()
                        };
                        rt.key(KeyEvent { key, mods });
                        rt.frame(1.0 / 60.0);
                        if rng.range(2) == 0 {
                            let key2 = match rng.range(4) {
                                0 => Key::Right,
                                1 => Key::Down,
                                2 => Key::Left,
                                _ => Key::Up,
                            };
                            rt.key(KeyEvent { key: key2, mods });
                            rt.frame(1.0 / 60.0);
                        }
                    }
                    _ => {
                        if sheet_count > 1 {
                            let active = rt.state.spreadsheet.active_sheet;
                            let other = (active + 1 + rng.range(sheet_count - 1)) % sheet_count;
                            click_key(&mut rt, &format!("sheet-tab-{other}"));
                            rt.frame(1.0 / 60.0);
                            let row = rng.range(4);
                            let col = rng.range(3);
                            click_key(&mut rt, &format!("sheet-grid-cell-{row}-{col}"));
                            if rng.range(2) == 0 {
                                let original_index = rt
                                    .state
                                    .spreadsheet
                                    .overview
                                    .as_ref()
                                    .and_then(|overview| {
                                        overview
                                            .sheets
                                            .iter()
                                            .position(|sheet| sheet.name == original_sheet)
                                    })
                                    .unwrap_or(0);
                                click_key(&mut rt, &format!("sheet-tab-{original_index}"));
                                rt.frame(1.0 / 60.0);
                            }
                        } else {
                            let row = rng.range(6);
                            let col = rng.range(4);
                            click_key(&mut rt, &format!("sheet-grid-cell-{row}-{col}"));
                        }
                    }
                }
                if rng.range(4) == 0 {
                    rt.key(KeyEvent {
                        key: Key::Function(4),
                        mods: Mods::default(),
                    });
                    rt.frame(1.0 / 60.0);
                }
            }
            let shown = rt.state.spreadsheet.formula_contents();
            rt.update(|app, tx| {
                let _ = app.handle_sheet_key_preview(
                    &KeyEvent {
                        key: Key::Enter,
                        mods: Mods::default(),
                    },
                    tx,
                );
            });
            rt.frame(1.0 / 60.0);
            settle(&mut rt, &format!("step {step} picked formula"));
            let cell = CellRef::new(original_row as u32 + 1, original_col as u32 + 1);
            let range = rain_core::CellRange::single(cell);
            let reply = tokio_rt
                .block_on(client.read_spreadsheet_cells(
                    &path,
                    Some(&original_sheet),
                    Some(range),
                    None,
                    Some(1),
                ))
                .unwrap();
            let saved = reply
                .cells
                .into_iter()
                .find(|c| c.cell == cell)
                .map(|c| c.contents);
            assert_eq!(
                saved,
                Some(rain_core::CellValue::Formula(shown.clone())),
                "seed={seed} step={step} picking saved formula mismatch sheet={original_sheet} cell={cell:?} shown={shown:?} mode={:?} active_sheet={:?} selection={:?} notice={:?} steps={:?}",
                rt.state.spreadsheet.edit.mode,
                rt.state.spreadsheet.active_sheet_name(),
                rt.state.spreadsheet.selection,
                rt.state.spreadsheet.edit.notice,
                random_steps(),
            );
        } else if kind < 28 {
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target = rng.range(sheet_count);
            let first = rng.range(7);
            let last = (first + rng.range(2)).min(8);
            let action = if rng.range(2) == 0 {
                SheetMenuAction::InsertRowsAbove
            } else {
                SheetMenuAction::InsertRowsBelow
            };
            rt.update(move |app, tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection {
                    anchor: GridCellPos::new(first, 0),
                    focus: GridCellPos::new(last, 0),
                    kind: GridSelectionKind::Rows,
                });
                app.open_row_heading_menu(first, [200.0, 200.0], tx);
                app.run_sheet_menu_action(action, tx);
            });
            settle(&mut rt, &format!("step {step} row insert"));
        } else if kind < 40 {
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target = rng.range(sheet_count);
            let first = rng.range(7);
            let last = (first + rng.range(2)).min(8);
            rt.update(move |app, tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection {
                    anchor: GridCellPos::new(first, 0),
                    focus: GridCellPos::new(last, 0),
                    kind: GridSelectionKind::Rows,
                });
                app.open_row_heading_menu(first, [200.0, 200.0], tx);
                app.run_sheet_menu_action(SheetMenuAction::DeleteRows, tx);
            });
            settle(&mut rt, &format!("step {step} row delete"));
        } else if kind < 53 {
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target = rng.range(sheet_count);
            let first = rng.range(5);
            let last = (first + rng.range(2)).min(6);
            let action = if rng.range(2) == 0 {
                SheetMenuAction::InsertColumnsLeft
            } else {
                SheetMenuAction::InsertColumnsRight
            };
            rt.update(move |app, tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection {
                    anchor: GridCellPos::new(0, first),
                    focus: GridCellPos::new(0, last),
                    kind: GridSelectionKind::Columns,
                });
                app.open_column_heading_menu(first, [200.0, 100.0], tx);
                app.run_sheet_menu_action(action, tx);
            });
            settle(&mut rt, &format!("step {step} column insert"));
        } else if kind < 64 {
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target = rng.range(sheet_count);
            let first = rng.range(5);
            let last = (first + rng.range(2)).min(6);
            rt.update(move |app, tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection {
                    anchor: GridCellPos::new(0, first),
                    focus: GridCellPos::new(0, last),
                    kind: GridSelectionKind::Columns,
                });
                app.open_column_heading_menu(first, [200.0, 100.0], tx);
                app.run_sheet_menu_action(SheetMenuAction::DeleteColumns, tx);
            });
            settle(&mut rt, &format!("step {step} column delete"));
        } else if kind < 72 {
            let count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            if count < 4 {
                rt.update(|app, tx| app.add_sheet(tx));
                settle(&mut rt, &format!("step {step} add sheet"));
            }
        } else if kind < 80 {
            let new_name = format!("Renamed{step}");
            rt.update(move |app, tx| {
                if let Some(name) = app.spreadsheet.active_sheet_name().map(str::to_owned) {
                    app.start_sheet_rename_named(&name, tx);
                    if let Some(rename) = app.spreadsheet.chrome.rename.as_mut() {
                        rename.edit.replace_text(new_name);
                    }
                    app.submit_sheet_rename(tx);
                }
            });
            settle(&mut rt, &format!("step {step} rename sheet"));
        } else if kind < 86 {
            let count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            if count > 1 {
                let index = rng.range(count);
                let can_left = index > 0;
                let can_right = index + 1 < count;
                let left = if can_left && can_right {
                    rng.range(2) == 0
                } else {
                    can_left
                };
                rt.update(move |app, tx| {
                    app.open_sheet_menu(index, [300.0, 700.0], tx);
                    app.run_sheet_menu_action(
                        if left {
                            SheetMenuAction::MoveSheetLeft
                        } else {
                            SheetMenuAction::MoveSheetRight
                        },
                        tx,
                    );
                });
                settle(&mut rt, &format!("step {step} move sheet"));
            }
        } else if kind < 92 {
            let count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            if count > 1 {
                let index = rng.range(count);
                let name = rt
                    .state
                    .spreadsheet
                    .overview
                    .as_ref()
                    .and_then(|overview| overview.sheets.get(index))
                    .map(|sheet| sheet.name.clone())
                    .unwrap();
                rt.update(move |app, tx| {
                    app.open_sheet_menu(index, [300.0, 700.0], tx);
                    app.run_sheet_menu_action(SheetMenuAction::DeleteSheet, tx);
                });
                settle(&mut rt, &format!("step {step} delete sheet {name}"));
            }
        } else if kind < 100 || (104..108).contains(&kind) {
            let cut = kind >= 104;
            let sheet_count = rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .map(|o| o.sheets.len())
                .unwrap_or(1);
            let target = rng.range(sheet_count);
            let r1 = rng.range(5);
            let c1 = rng.range(4);
            let r2 = (r1 + rng.range(2)).min(6);
            let c2 = (c1 + rng.range(2)).min(4);
            let dr = rng.range(7);
            let dc = rng.range(5);
            rt.update(move |app, _tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection::cells(
                    GridCellPos::new(r1, c1),
                    GridCellPos::new(r2, c2),
                ));
                app.spreadsheet.sync_edit_to_selection();
            });
            rt.frame(1.0 / 60.0);
            send_cmd(&mut rt, if cut { 'x' } else { 'c' }, false);
            if cut && let Some(notice) = rt.state.spreadsheet.edit.notice.clone() {
                assert!(
                    notice.contains("Cannot cut while rows are hidden by a filter."),
                    "seed={seed} step={step}: unexpected notice on cut: {notice:?}; steps={:?}",
                    random_steps()
                );
                rt.state.spreadsheet.edit.notice = None;
            }
            settle(&mut rt, &format!("step {step} copy"));
            rt.update(move |app, _tx| {
                app.spreadsheet.set_selection(GridSelection::single(dr, dc));
                app.spreadsheet.sync_edit_to_selection();
            });
            rt.frame(1.0 / 60.0);
            send_cmd(&mut rt, 'v', false);
            settle(&mut rt, &format!("step {step} paste"));
        } else if kind < 116 {
            let target = rt.state.spreadsheet.active_sheet;
            let candidate = rt
                .state
                .spreadsheet
                .cells
                .iter()
                .find(|(cell, cell_value)| {
                    cell.row <= 7
                        && cell.column <= 2
                        && !matches!(cell_value.contents, rain_core::CellValue::Text(ref t) if t.is_empty())
                })
                .map(|(cell, _)| (cell.row as usize - 1, cell.column as usize - 1));
            if let Some((row, col)) = candidate {
                let down = rng.range(2) == 0;
                rt.update(move |app, _tx| {
                    if app.spreadsheet.active_sheet != target {
                        app.switch_sheet(target);
                    }
                    let selection = if down {
                        if row <= 5 {
                            GridSelection::cells(
                                GridCellPos::new(row, col),
                                GridCellPos::new((row + 1 + 1).min(7), col),
                            )
                        } else {
                            GridSelection::single((row + 1).min(7), col)
                        }
                    } else if col <= 2 {
                        GridSelection::cells(
                            GridCellPos::new(row, col),
                            GridCellPos::new(row, (col + 2).min(3)),
                        )
                    } else {
                        GridSelection::single(row, (col + 1).min(3))
                    };
                    app.spreadsheet.set_selection(selection);
                    app.spreadsheet.sync_edit_to_selection();
                });
                rt.frame(1.0 / 60.0);
                send_cmd(&mut rt, if down { 'd' } else { 'r' }, false);
                settle(&mut rt, &format!("step {step} fill"));
            }
        } else if kind < 122 {
            rt.update(|app, _tx| app.request_sheet_history(false));
            settle_history(&mut rt, &format!("step {step} undo"));
        } else if kind < 125 {
            rt.update(|app, _tx| app.request_sheet_history(true));
            settle_history(&mut rt, &format!("step {step} redo"));
        } else if kind < 135 {
            let target = rng.range(2).min(
                rt.state
                    .spreadsheet
                    .overview
                    .as_ref()
                    .map(|o| o.sheets.len())
                    .unwrap_or(1)
                    - 1,
            );
            let col = rng.range(3);
            let ascending = rng.range(2) == 0;
            rt.update(move |app, tx| {
                app.spreadsheet.filters.sheets.clear();
                app.spreadsheet.filters.panel = None;
                app.spreadsheet.filters.pending_hidden = None;
                app.spreadsheet.sort_dialog = None;
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection::single(0, col));
                app.spreadsheet.sync_edit_to_selection();
                app.open_column_heading_menu(col, [200.0, 100.0], tx);
                app.run_sheet_menu_action(
                    if ascending {
                        SheetMenuAction::SortAscending
                    } else {
                        SheetMenuAction::SortDescending
                    },
                    tx,
                );
            });
            rt.frame(1.0 / 60.0);
            let sort_open = rt.state.spreadsheet.sort_dialog.is_some();
            if sort_open {
                send_key(&mut rt, Key::Enter, Mods::default());
                let deadline = Instant::now() + Duration::from_secs(4);
                loop {
                    rt.update(|state, _tx| {
                        state.drain_messages();
                        state.pump_sheet_edits();
                    });
                    rt.frame(1.0 / 60.0);
                    let idle = rt.state.spreadsheet.edit.in_flight.is_none()
                        && rt.state.spreadsheet.edit.queue.is_empty();
                    if idle || Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            } else {
                let notice = rt.state.spreadsheet.edit.notice.clone().unwrap_or_default();
                assert!(
                    notice.contains("Select a cell or column in a table to sort or filter."),
                    "seed={seed} step={step}: sort dialog did not open and gave no clear reason; notice={notice:?}; active_sheet={:?}; steps={:?}",
                    rt.state.spreadsheet.active_sheet_name(),
                    random_steps(),
                );
                assert_eq!(
                    rt.state.spreadsheet.edit.mode,
                    rain_app::spreadsheet_edit::EditMode::Select,
                    "seed={seed} step={step}: refused sort changed edit mode; steps={:?}",
                    random_steps(),
                );
            }
            rt.update(|app, _tx| {
                app.spreadsheet.edit.notice = None;
                app.spreadsheet.sort_dialog = None;
                app.spreadsheet.edit.failed_edits.clear();
                app.spreadsheet.edit.failure = None;
                app.spreadsheet.edit.failed_path = None;
            });
            settle(&mut rt, &format!("step {step} sort"));
        } else {
            let target = rng.range(2).min(
                rt.state
                    .spreadsheet
                    .overview
                    .as_ref()
                    .map(|o| o.sheets.len())
                    .unwrap_or(1)
                    - 1,
            );
            let col = rng.range(2);
            rt.update(move |app, tx| {
                if app.spreadsheet.active_sheet != target {
                    app.switch_sheet(target);
                }
                app.spreadsheet.set_selection(GridSelection::single(0, col));
                app.spreadsheet.sync_edit_to_selection();
                app.open_column_heading_menu(col, [200.0, 100.0], tx);
                app.run_sheet_menu_action(SheetMenuAction::FilterColumn, tx);
            });
            rt.frame(1.0 / 60.0);
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                rt.update(|state, _tx| {
                    state.drain_messages();
                    state.pump_sheet_edits();
                });
                rt.frame(1.0 / 60.0);
                let panel_ready = rt
                    .state
                    .spreadsheet
                    .filters
                    .panel
                    .as_ref()
                    .is_some_and(|panel| panel.selection_initialized);
                let no_panel = rt.state.spreadsheet.filters.panel.is_none();
                if panel_ready || no_panel || Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let panel_open = rt.state.spreadsheet.filters.panel.is_some();
            if panel_open {
                rt.update(|app, _tx| {
                    if let Some(panel) = app.spreadsheet.filters.panel.as_mut() {
                        let key = app
                            .spreadsheet
                            .filters
                            .sheets
                            .get(&panel.sheet)
                            .and_then(|entry| entry.caches.get(&panel.column))
                            .and_then(|cache| cache.distinct.first())
                            .map(|(key, _)| key.clone());
                        panel.set_all(false);
                        if let Some(key) = key {
                            panel.selected_keys.insert(key);
                        }
                    }
                });
                rt.frame(1.0 / 60.0);
                let apply = rt
                    .elements()
                    .into_iter()
                    .find(|e| {
                        !e.exiting && e.key.as_deref() == Some("sheet-filter-apply")
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "seed={seed} step={step}: filter panel is open but Apply is missing; panel={:?}; notice={:?}; steps={:?}",
                            rt.state.spreadsheet.filters.panel.as_ref().map(|p| (
                                p.sheet.clone(),
                                p.column,
                                p.tab.clone(),
                                p.selection_initialized,
                                p.visible_indices.len(),
                            )),
                            rt.state.spreadsheet.edit.notice,
                            random_steps(),
                        )
                    });
                if apply.disabled {
                    let reason = rt
                        .elements()
                        .into_iter()
                        .find(|e| {
                            !e.exiting && e.key.as_deref() == Some("sheet-filter-apply-reason")
                        })
                        .and_then(|e| e.text.or(e.label))
                        .unwrap_or_default();
                    assert!(
                        !reason.is_empty(),
                        "seed={seed} step={step}: Apply is disabled without a reason; panel={:?}; steps={:?}",
                        rt.state.spreadsheet.filters.panel.as_ref().map(|p| (
                            p.sheet.clone(),
                            p.column,
                            p.selection_initialized,
                            p.selected_all,
                            p.selected_keys.clone(),
                        )),
                        random_steps(),
                    );
                } else {
                    if let Err(err) = rt.try_click("sheet-filter-apply") {
                        panic!(
                            "seed={seed} step={step}: {err}; panel={:?}; notice={:?}; steps={:?}",
                            rt.state.spreadsheet.filters.panel.as_ref().map(|p| (
                                p.sheet.clone(),
                                p.column,
                                p.tab.clone(),
                                p.selection_initialized,
                                p.selected_all,
                                p.selected_keys.clone(),
                            )),
                            rt.state.spreadsheet.edit.notice,
                            random_steps(),
                        );
                    }
                    rt.frame(1.0 / 60.0);
                    assert!(
                        rt.state.spreadsheet.filters.panel.is_none(),
                        "seed={seed} step={step}: Apply did not close the filter panel; steps={:?}",
                        random_steps(),
                    );
                }
            } else {
                let notice = rt.state.spreadsheet.edit.notice.clone().unwrap_or_default();
                assert!(
                    notice.contains("Select a cell or column in a table to sort or filter."),
                    "seed={seed} step={step}: filter panel did not open and gave no clear reason; notice={notice:?}; active_sheet={:?}; steps={:?}",
                    rt.state.spreadsheet.active_sheet_name(),
                    random_steps(),
                );
            }
            rt.update(|app, _tx| {
                app.spreadsheet.filters.panel = None;
                app.spreadsheet.edit.notice = None;
            });
            settle(&mut rt, &format!("step {step} filter"));
        }
    }
    rt.update(|app, _tx| {
        app.spreadsheet.filters.sheets.clear();
        app.spreadsheet.filters.panel = None;
        app.spreadsheet.filters.pending_hidden = None;
        app.spreadsheet.sort_dialog = None;
        app.spreadsheet.normalize_selection_for_filter();
    });
    rt.frame(1.0 / 60.0);

    record_random_step(format!(
        "END STEPS mode={:?} selected? sheet={:?} notice={:?} undo_len={:?}",
        rt.state.spreadsheet.edit.mode,
        rt.state.spreadsheet.active_sheet_name(),
        rt.state.spreadsheet.edit.notice,
        rt.state
            .spreadsheet
            .edit
            .histories
            .get(&path)
            .map(|h| h.undo.len()),
    ));
    let end_steps = random_steps();
    // Undo everything left; the file must equal the original bytes.
    let mut undos = 0;
    loop {
        let undo_len = rt
            .state
            .spreadsheet
            .edit
            .histories
            .get(&path)
            .map(|history| history.undo.len())
            .unwrap_or(0);
        if undo_len == 0 {
            break;
        }
        undos += 1;
        assert!(
            undos < 200,
            "seed={seed} undo loop did not finish after {undos}: undo_len={undo_len} mode={:?} notice={:?} failure={:?} failed={} queue={} inflight={} rev={:?} overview_rev={:?} panel={} sort={} pending_hidden={} steps={:?}",
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state.spreadsheet.edit.failed_edits.len(),
            rt.state.spreadsheet.edit.queue.len(),
            rt.state.spreadsheet.edit.in_flight.is_some(),
            rt.state.spreadsheet.rev,
            rt.state.spreadsheet.overview.as_ref().map(|o| o.rev),
            rt.state.spreadsheet.filters.panel.is_some(),
            rt.state.spreadsheet.sort_dialog.is_some(),
            rt.state.spreadsheet.filters.pending_hidden.is_some(),
            end_steps,
        );
        rt.update(|app, _tx| app.request_sheet_history(false));
        settle(&mut rt, &format!("final undo {undos}"));
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("Random.sheet")).unwrap(),
        original,
        "seed={seed} end_steps={end_steps:?}"
    );

    // Every cell the app shows matches what the server returns for that Sheet.
    let sheets: Vec<String> = rt
        .state
        .spreadsheet
        .overview
        .as_ref()
        .unwrap()
        .sheets
        .iter()
        .map(|sheet| sheet.name.clone())
        .collect();
    let range = rain_core::CellRange::parse_a1("A1:J30").unwrap();
    for (index, name) in sheets.into_iter().enumerate() {
        rt.update(move |app, _tx| {
            if app.spreadsheet.active_sheet != index {
                app.switch_sheet(index);
            }
        });
        rt.frame(1.0 / 60.0);
        let server_cells = tokio_rt
            .block_on(client.read_spreadsheet_cells(&path, Some(&name), Some(range), None, None))
            .unwrap();
        let expected: std::collections::HashMap<CellRef, String> = server_cells
            .cells
            .iter()
            .map(|cell| (cell.cell, cell.displayed.clone()))
            .collect();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            rt.update(|app, _tx| {
                app.drain_messages();
            });
            rt.frame(1.0 / 60.0);
            let app = &rt.state;
            let mut ok = app.spreadsheet.active_sheet_name() == Some(name.as_str());
            if ok {
                for (cell, displayed) in &expected {
                    if let Some(shown) = app.spreadsheet.cells.get(cell) {
                        if shown.displayed != *displayed {
                            ok = false;
                            break;
                        }
                    } else if !displayed.is_empty() {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                for cell in app.spreadsheet.cells.keys() {
                    if cell.row <= 30 && cell.column <= 10 {
                        let want = expected.get(cell).map(String::as_str).unwrap_or("");
                        let got = app
                            .spreadsheet
                            .cells
                            .get(cell)
                            .map(|c| c.displayed.as_str())
                            .unwrap_or("");
                        if got != want {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if ok {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "app cells did not match server on sheet {name}: expected={expected:?} app={:?}",
                rt.state.spreadsheet.cells
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    stop(rt, &tokio_rt);
}

#[test]
fn frozen_panes_widths_formatting_selection_and_scroll_stay_right_after_structure_edits() {
    use rain_app::sheet_actions::SheetMenuAction;
    let mut initial = String::from(
        "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=96 C=80\n@frozen rows=2 columns=2\n@format A1:C2 bold\n@rows 1\n",
    );
    for row in 1..=40 {
        initial.push_str(&format!("r{row}a\tr{row}b\tr{row}c\n"));
    }
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial.as_str())]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Insert above row 2 (inside the frozen rows): frozen count, formatting and selection follow.
    select_rows(&mut rt, 1, 1);
    right_click_key(&mut rt, "sheet-grid-rowhead-1");
    rt.click("sheet-menu-row-insert-above");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "frozen row inserted");
    let after = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(after.contains("@frozen rows=3 columns=2"), "{after}");
    assert!(after.contains("@format A1:C3 bold"), "{after}");
    assert!(after.contains("@columns A=130 B=96 C=80"), "{after}");
    assert_eq!(rt.state.spreadsheet.frozen().rows, 3);
    assert_eq!(rt.state.spreadsheet.frozen().columns, 2);
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 2);
    assert_eq!(rt.state.spreadsheet.selection.kind, GridSelectionKind::Rows);

    // Insert columns left of column B (inside frozen columns): widths and format move right.
    select_cols(&mut rt, 1, 1);
    right_click_key(&mut rt, "sheet-grid-colhead-1");
    rt.click("sheet-menu-col-insert-left");
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "frozen column inserted");
    let after_col = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_col.contains("@frozen rows=3 columns=3"),
        "{after_col}"
    );
    assert!(
        after_col.contains("@columns A=130 C=96 D=80"),
        "{after_col}"
    );
    assert!(after_col.contains("@format A1:D3 bold"), "{after_col}");
    assert_eq!(rt.state.spreadsheet.frozen().columns, 3);
    assert_eq!(rt.state.spreadsheet.selection.anchor.col, 2);
    assert_eq!(
        rt.state.spreadsheet.selection.kind,
        GridSelectionKind::Columns
    );

    // Scroll down and insert above a visible row: scroll stays near the same place and selection follows.
    rt.update(|_app, tx| {
        tx.scroll_to_instant_f64(
            rain_app::ui::grid::viewport_key(rain_app::spreadsheet::SHEET_GRID_KEY),
            0.0,
            300.0,
        );
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.update(|app, tx| {
        app.spreadsheet.set_selection(GridSelection::single(12, 1));
        app.spreadsheet.sync_edit_to_selection();
        app.open_row_heading_menu(12, [300.0, 400.0], tx);
        app.run_sheet_menu_action(SheetMenuAction::InsertRowsAbove, tx);
    });
    wait_idle(&mut rt, "scrolled row inserted");
    let (_, scroll_y) = rt.state.spreadsheet.grid.scroll_offset();
    assert!(scroll_y > 100.0, "scroll reset to {scroll_y}");
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 13);
    let after_scroll = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        after_scroll.contains("@frozen rows=3 columns=3"),
        "{after_scroll}"
    );

    // Undoing all three returns the exact original file and frozen panes.
    for _ in 0..3 {
        send_cmd(&mut rt, 'z', false);
        wait_idle(&mut rt, "structure undo");
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    pump_until(&mut rt, "frozen panes restored in overview", |app| {
        app.spreadsheet
            .active_sheet_overview()
            .is_some_and(|sheet| sheet.frozen.rows == 2 && sheet.frozen.columns == 2)
    });
    assert_eq!(rt.state.spreadsheet.frozen().rows, 2);
    assert_eq!(rt.state.spreadsheet.frozen().columns, 2);
    stop(rt, &tokio_rt);
}

#[test]
fn keyboard_reaches_grid_and_sheet_menus_and_actions() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nr1\tr1b\nr2\tr2b\n\n@sheet Second\n@rows 1\ns1\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, _tx| app.spreadsheet.set_selection(GridSelection::single(0, 0)));
    rt.update(|_app, tx| tx.focus(rain_app::spreadsheet::SHEET_GRID_KEY, false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Context menu on the grid opens the selection menu; Enter runs the focused action.
    send_key(&mut rt, Key::ContextMenu, Mods::default());
    assert!(rt.state.spreadsheet.chrome.menu.is_some());
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Insert 1 row above".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Insert 1 column left".to_owned()),
        "{labels:?}"
    );
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "keyboard row insert", |app| {
        fs::read_to_string(tmp.path().join("S.sheet"))
            .is_ok_and(|text| text.contains("@rows 2\nr1\tr1b\nr2\tr2b\n"))
            && app.spreadsheet.edit.in_flight.is_none()
    });
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "keyboard insert undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Shift+F10 also opens the grid menu.
    send_key(&mut rt, Key::Function(10), Mods::SHIFT);
    assert!(rt.state.spreadsheet.chrome.menu.is_some());
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.spreadsheet.chrome.menu.is_none());

    // Focusing a Sheet tab and pressing the Context Menu key opens the Sheet menu;
    // keyboard arrows and Return move it left.
    rt.update(|_app, tx| tx.focus("sheet-tab-1", false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.spreadsheet.chrome.focused_tab, Some(1));
    send_key(&mut rt, Key::ContextMenu, Mods::default());
    let menu_target = rt
        .state
        .spreadsheet
        .chrome
        .menu
        .as_ref()
        .map(|m| m.target.clone());
    assert!(
        matches!(
            menu_target,
            Some(rain_app::sheet_actions::SheetMenuTarget::Sheet { index: 1, .. })
        ),
        "{menu_target:?}"
    );
    let labels = menu_labels(&rt);
    assert!(labels.contains(&"Rename Sheet".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Move Sheet Left".to_owned()), "{labels:?}");
    send_key(&mut rt, Key::Down, Mods::default());
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "keyboard sheet move left", |app| {
        std::fs::read_to_string(tmp.path().join("S.sheet"))
            .is_ok_and(|text| text.starts_with("# rain-spreadsheet 1\n\n@sheet Second"))
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "keyboard sheet move undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Keyboard can rename from the Sheet menu too: Escape cancels and restores focus.
    rt.update(|_app, tx| tx.focus("sheet-tab-1", false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::ContextMenu, Mods::default());
    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.spreadsheet.chrome.rename.is_some());
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.spreadsheet.chrome.rename.is_none());

    // The + button is a keyboard stop that adds a Sheet with Return.
    rt.update(|_app, tx| tx.focus("sheet-tab-add", false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "keyboard add sheet", |app| {
        app.spreadsheet
            .overview
            .as_ref()
            .is_some_and(|overview| overview.sheets.len() == 3)
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.chrome.pending_open_sheet.is_none()
    });
    stop(rt, &tokio_rt);
}

#[test]
fn keyboard_on_sheet_tab_switches_sheet_with_return() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na\n\n@sheet Second\n@rows 1\nb\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|_app, tx| tx.focus("sheet-tab-1", false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.spreadsheet.chrome.focused_tab, Some(1));
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "tab return switches sheet", |app| {
        app.spreadsheet.active_sheet_name() == Some("Second")
    });
    stop(rt, &tokio_rt);
}

fn layout_tabs_fixture() -> String {
    "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\na\n\n@sheet Second\n@rows 1\nb\n\n@sheet Third\n@rows 1\nc\n\n@sheet Fourth\n@rows 1\nd\n".to_owned()
}

fn many_tabs_fixture() -> String {
    let names = [
        "Quarterly Budget 2026",
        "Projected Spending",
        "Annual Summary 2026",
        "Cash Flow Forecast",
        "Savings Tracker",
        "Travel Budget",
        "Home Renovation",
        "Grocery Planning",
        "Subscriptions List",
        "Income by Month",
        "Tax Estimate 2026",
        "Notes and Assumptions",
    ];
    let mut text = String::from("# rain-spreadsheet 1\n");
    for (index, name) in names.iter().enumerate() {
        text.push_str(&format!("\n@sheet {name}\n@rows 1\ncell {}\n", index + 1));
    }
    text
}

fn tab_is_fully_visible(rt: &Runtime<RainApp>, index: usize) -> bool {
    let tab_key = format!("sheet-tab-{index}");
    let Some(tab) = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(tab_key.as_str()))
    else {
        return false;
    };
    let Some(strip) = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-tabs-scroll"))
    else {
        return false;
    };
    tab.rect[0] >= strip.rect[0] - 0.75
        && tab.rect[0] + tab.rect[2] <= strip.rect[0] + strip.rect[2] + 0.75
}

#[test]
fn sheet_tab_menu_sits_directly_above_its_tab_and_stays_in_window() {
    let initial = layout_tabs_fixture();
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial.as_str())]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let assert_above = |rt: &Runtime<RainApp>, tab_index: usize, label: &str| {
        let tab = element_rect(rt, &format!("sheet-tab-{tab_index}"));
        let menu = element_rect(rt, "sheet-context-menu");
        let gap = tab[1] - (menu[1] + menu[3]);
        assert!(
            (gap - 4.0).abs() <= 2.0,
            "{label}: menu gap above tab {gap}; menu={menu:?} tab={tab:?}"
        );
        assert!(
            (menu[0] - tab[0]).abs() <= 2.0,
            "{label}: menu left {:?} vs tab left {:?}",
            menu[0],
            tab[0]
        );
        assert!(menu[1] >= 7.0, "{label}: menu above window {menu:?}");
    };

    right_click_key(&mut rt, "sheet-tab-1");
    assert_above(&rt, 1, "mouse");
    send_key(&mut rt, Key::Escape, Mods::default());

    rt.update(|_app, tx| tx.focus("sheet-tab-1", false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::ContextMenu, Mods::default());
    assert_above(&rt, 1, "keyboard");
    send_key(&mut rt, Key::Escape, Mods::default());
    stop(rt, &tokio_rt);

    // Near the right edge in a small window the menu stays inside the window.
    let (_tmp, tokio_rt, _client, mut rt) =
        start_app_with_size(&[("S.sheet", initial.as_str())], (520.0, 420.0));
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, _tx| app.set_sidebar_open(false));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|app, tx| {
        app.open_sheet_menu(3, [505.0, 395.0], tx);
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let menu = element_rect(&rt, "sheet-context-menu");
    let tab = element_rect(&rt, "sheet-tab-3");
    assert!(
        menu[0] >= 7.0 && menu[0] + menu[2] <= 520.0 - 7.0,
        "small window right edge: menu={menu:?}"
    );
    assert!(
        menu[1] >= 7.0 && menu[1] + menu[3] <= 420.0 - 7.0,
        "small window bottom edge: menu={menu:?}"
    );
    let gap = tab[1] - (menu[1] + menu[3]);
    assert!(
        (0.0..=12.0).contains(&gap),
        "small window menu should sit above tab: gap={gap} menu={menu:?} tab={tab:?}"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn heading_menus_use_real_size_flip_up_at_bottom_and_stay_in_window() {
    let initial = layout_tabs_fixture();
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial.as_str())]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let _ = tmp;
    // Plenty of room below: opens below the point with a small gap.
    rt.update(|app, tx| app.open_row_heading_menu(0, [420.0, 220.0], tx));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let menu = element_rect(&rt, "sheet-context-menu");
    assert!(
        (menu[1] - 224.0).abs() <= 2.0,
        "menu should open 4pt below point: menu={menu:?}"
    );
    assert!(
        (menu[0] - 420.0).abs() <= 2.0,
        "menu left misaligned: {menu:?}"
    );
    send_key(&mut rt, Key::Escape, Mods::default());

    // Near the bottom right, there is no room below: open upwards and clamp horizontally.
    rt.update(|app, tx| app.open_column_heading_menu(1, [750.0, 805.0], tx));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let menu = element_rect(&rt, "sheet-context-menu");
    let bottom_gap = 805.0 - (menu[1] + menu[3]);
    assert!(
        (bottom_gap - 4.0).abs() <= 2.0,
        "menu should flip directly above point: gap={bottom_gap} menu={menu:?}"
    );
    assert!(
        menu[0] >= 0.0 && menu[0] + menu[2] <= 1280.0 + 0.5,
        "menu overflows window: {menu:?}"
    );
    assert!(
        menu[1] >= 0.0 && menu[1] + menu[3] <= 820.0 + 0.5,
        "menu outside window: {menu:?}"
    );
    send_key(&mut rt, Key::Escape, Mods::default());

    // Small window: real height must still sit within the visible window.
    let (_tmp2, tokio_rt2, _client2, mut rt2) =
        start_app_with_size(&[("S.sheet", initial.as_str())], (520.0, 420.0));
    let path2 = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt2, &path2);
    for _ in 0..3 {
        rt2.frame(1.0 / 60.0);
    }
    rt2.update(|app, tx| app.open_row_heading_menu(0, [500.0, 400.0], tx));
    for _ in 0..3 {
        rt2.frame(1.0 / 60.0);
    }
    let menu = element_rect(&rt2, "sheet-context-menu");
    assert!(
        menu[1] >= 7.0 && menu[1] + menu[3] <= 420.0 - 7.0,
        "small window menu outside vertically: {menu:?}"
    );
    assert!(
        menu[0] >= 7.0 && menu[0] + menu[2] <= 520.0 - 7.0,
        "small window menu outside horizontally: {menu:?}"
    );
    stop(rt2, &tokio_rt2);
    stop(rt, &tokio_rt);
}

#[test]
fn active_tab_scrolls_into_view_on_every_change_and_user_scroll_sticks() {
    let fixture = many_tabs_fixture();
    let (tmp, tokio_rt, _client, mut rt) =
        start_app_with_size(&[("Many.sheet", fixture.as_str())], (760.0, 560.0));
    let path = SpreadsheetPath::new("Many.sheet").unwrap();
    open_sheet(&mut rt, &path);
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        tab_is_fully_visible(&rt, 0),
        "initial active tab not visible"
    );

    // Programmatic switch (same path as click and keyboard).
    rt.update(|app, _tx| app.switch_sheet(10));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        tab_is_fully_visible(&rt, 10),
        "switched active tab 10 not visible: {:?}",
        element_rect(&rt, "sheet-tab-10")
    );

    // A person scrolls the strip themselves: the app must not pull it back.
    rt.update(|_app, tx| tx.scroll_to_x("sheet-tabs-scroll", 0.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let tab0 = element_rect(&rt, "sheet-tab-0");
    assert!(
        tab_is_fully_visible(&rt, 0),
        "user scroll did not move strip: {tab0:?}"
    );
    assert!(!tab_is_fully_visible(&rt, 10));
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        tab_is_fully_visible(&rt, 0),
        "unrelated refresh fought the user's scroll: {:?}",
        element_rect(&rt, "sheet-tab-0")
    );
    assert!(!tab_is_fully_visible(&rt, 10));

    // Add a Sheet: the new last tab opens and becomes visible.
    rt.update(|app, tx| app.add_sheet(tx));
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
            app.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        let active = rt.state.spreadsheet.active_sheet;
        if rt
            .state
            .spreadsheet
            .overview
            .as_ref()
            .is_some_and(|overview| overview.sheets.len() == 13)
            && tab_is_fully_visible(&rt, active)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "new Sheet's tab did not become visible"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let active = rt.state.spreadsheet.active_sheet;
    let new_name = rt.state.spreadsheet.active_sheet_name().unwrap().to_owned();

    // Rename the active tab to a long name; whole tab stays visible, text truncates with a tooltip.
    let long_name = "Final extremely long sheet 12".to_owned();
    assert!(long_name.len() <= 31, "{}", long_name.len());
    rt.update(|app, tx| {
        let name = app.spreadsheet.active_sheet_name().unwrap().to_owned();
        app.start_sheet_rename_named(&name, tx);
        if let Some(rename) = app.spreadsheet.chrome.rename.as_mut() {
            rename.edit.replace_text(long_name.clone());
        }
        app.submit_sheet_rename(tx);
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
            app.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.spreadsheet.active_sheet_name() == Some(long_name.as_str())
            && tab_is_fully_visible(&rt, active)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "renamed active tab did not become visible"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let label_key = format!("sheet-tab-label-{active}");
    let label = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(label_key.as_str()))
        .expect("tab label");
    assert!(label.truncate, "tab label should truncate");
    assert!(label.text_cut, "long tab label should be cut with ellipsis");
    let button = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(format!("sheet-tab-{active}").as_str()))
        .expect("tab button");
    assert_eq!(button.help.as_deref(), Some(long_name.as_str()));

    // Delete the active Sheet, then undo: the restored active tab is visible again.
    rt.update(|app, tx| {
        app.open_sheet_menu(active, [700.0, 520.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::DeleteSheet, tx);
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
            app.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.spreadsheet.active_sheet_name() != Some(long_name.as_str())
            && rt
                .state
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|o| o.sheets.len() == 12)
        {
            break;
        }
        assert!(Instant::now() < deadline, "active sheet delete timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    send_cmd(&mut rt, 'z', false);
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
            app.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.spreadsheet.active_sheet_name() == Some(long_name.as_str()) {
            break;
        }
        assert!(Instant::now() < deadline, "undo delete timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(
        tab_is_fully_visible(&rt, active),
        "undo did not reveal restored active tab"
    );

    // Opening a link to a different Sheet reveals that Sheet's tab.
    rt.update(|app, _tx| {
        app.open_spreadsheet_at(
            path.clone(),
            Some("Travel Budget"),
            Some(CellRef::parse_a1("A1").unwrap()),
        );
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.spreadsheet.active_sheet_name() == Some("Travel Budget")
            && tab_is_fully_visible(&rt, 5)
        {
            break;
        }
        assert!(Instant::now() < deadline, "link target tab not visible");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Opening the file again reveals its first tab.
    rt.update(|app, _tx| app.open_spreadsheet(path.clone()));
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.spreadsheet.active_sheet_name() == Some("Quarterly Budget 2026")
            && tab_is_fully_visible(&rt, 0)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reopened file did not reveal first tab"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = (tmp, new_name);
    stop(rt, &tokio_rt);
}

#[test]
fn tab_wider_than_narrow_strip_truncates_with_ellipsis_and_tooltip() {
    let long_name = "A very long single sheet name";
    assert!(long_name.len() <= 31);
    let fixture = format!("# rain-spreadsheet 1\n\n@sheet {long_name}\n@rows 1\nx\n");
    let (_tmp, tokio_rt, _client, mut rt) =
        start_app_with_size(&[("Narrow.sheet", fixture.as_str())], (320.0, 420.0));
    rt.update(|app, _tx| app.set_sidebar_open(false));
    let path = SpreadsheetPath::new("Narrow.sheet").unwrap();
    open_sheet(&mut rt, &path);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    let strip = element_rect(&rt, "sheet-tabs-scroll");
    let tab = element_rect(&rt, "sheet-tab-0");
    assert!(
        tab[2] <= strip[2] + 0.75,
        "tab {tab:?} wider than strip {strip:?}"
    );
    assert!(
        tab[0] >= strip[0] - 0.75 && tab[0] + tab[2] <= strip[0] + strip[2] + 0.75,
        "tab outside strip: tab={tab:?} strip={strip:?}"
    );
    let label = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-tab-label-0"))
        .expect("label");
    assert!(
        label.truncate && label.text_cut,
        "label not truncated: {label:?}"
    );
    let button = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-tab-0"))
        .expect("button");
    assert_eq!(button.help.as_deref(), Some(long_name));
    stop(rt, &tokio_rt);
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn parse_random_seed(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).map_err(|err| format!("invalid hex seed {raw:?}: {err}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|err| format!("invalid seed {raw:?}: {err}"))
    }
}

#[test]
fn random_menu_typing_undo_redo_restores_bytes_and_matches_server() {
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
        .unwrap_or_else(|| if configured_seed.is_some() { 1 } else { 3 })
        .max(1);
    let base_seed = configured_seed.unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut seeds = Vec::with_capacity(runs);
    let mut mix_state = base_seed;
    for index in 0..runs {
        if index == 0 {
            seeds.push(base_seed);
        } else {
            seeds.push(splitmix64(&mut mix_state));
        }
    }
    for seed in seeds {
        run_random_round(seed);
    }
}

fn settle_second_writer(rt: &mut Runtime<RainApp>, label: &str, target_rev: Option<u64>) -> bool {
    record_random_step(format!("second-writer settle {label}"));
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut reported = false;
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        if let Some(notice) = rt.state.spreadsheet.edit.notice.clone() {
            assert!(
                !notice.starts_with("Could not ") && !notice.to_lowercase().contains("failed"),
                "unexpected failure during {label}: {notice:?}; steps={:?}",
                random_steps()
            );
            record_random_step(format!("reported during {label}: {notice}"));
            rt.state.spreadsheet.edit.notice = None;
            reported = true;
            continue;
        }
        if !rt.state.spreadsheet.edit.conflicts.is_empty() {
            reported = true;
            let ids: Vec<u64> = rt
                .state
                .spreadsheet
                .edit
                .conflicts
                .iter()
                .map(|conflict| conflict.id)
                .collect();
            for id in ids {
                rt.update(|app, tx| app.resolve_sheet_conflict_theirs(id, tx));
            }
            rt.frame(1.0 / 60.0);
            continue;
        }
        if rt.state.spreadsheet.chrome.result_refusal.is_some() {
            reported = true;
            if let Err(err) = rt.try_click("sheet-refusal-cancel") {
                panic!(
                    "second-writer result refusal cancel failed: {err}; steps={:?}",
                    random_steps()
                );
            }
            rt.frame(1.0 / 60.0);
            continue;
        }
        if let Some(pending) = rt.state.spreadsheet.filters.pending_hidden.as_ref() {
            let _ = pending;
            reported = true;
            if let Err(err) = rt.try_click("sheet-hidden-confirm") {
                panic!(
                    "second-writer hidden confirm failed: {err}; steps={:?}",
                    random_steps()
                );
            }
            rt.frame(1.0 / 60.0);
            continue;
        }
        let idle = {
            let app = &rt.state;
            let spread = &app.spreadsheet;
            spread.edit.mode == rain_app::spreadsheet_edit::EditMode::Select
                && spread.edit.in_flight.is_none()
                && spread.edit.queue.is_empty()
                && spread.edit.failed_edits.is_empty()
                && spread.edit.conflicts.is_empty()
                && spread.edit.notice.is_none()
                && spread.chrome.result_refusal.is_none()
                && spread.filters.pending_hidden.is_none()
                && target_rev.is_none_or(|target| spread.rev.is_some_and(|rev| rev.0 >= target))
        };
        if idle {
            rt.frame(1.0 / 60.0);
            for _ in 0..2 {
                rt.update(|state, _tx| {
                    state.drain_messages();
                    state.pump_sheet_edits();
                });
                rt.frame(1.0 / 60.0);
            }
            return reported;
        }
        assert!(
            Instant::now() < deadline,
            "second-writer settle timed out for {label}: mode={:?} notice={:?} failure={:?} conflicts={} failed={} queue={} inflight={} rev={:?} overview={:?} steps={:?}",
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state.spreadsheet.edit.conflicts.len(),
            rt.state.spreadsheet.edit.failed_edits.len(),
            rt.state.spreadsheet.edit.queue.len(),
            rt.state.spreadsheet.edit.in_flight.is_some(),
            rt.state.spreadsheet.rev,
            rt.state.spreadsheet.overview.as_ref().map(|o| o.rev),
            random_steps(),
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct OtherToken {
    value: String,
    rev: u64,
}

#[allow(clippy::too_many_arguments)]
fn other_writer_action(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &mut SpreadsheetPath,
    rng: &mut Rng,
    sequence: &mut u64,
    tokens: &mut Vec<OtherToken>,
    idle: bool,
    avoid: Option<(String, CellRef)>,
) -> String {
    use rain_core::{
        CellAssignment, CellAssignments, CellFormat, CellRange, CellRef, ColorChoice, ColumnWidth,
        EditBatch, EditOp, FormatRange, NamedColor,
    };
    *sequence += 1;
    let current = match tokio_rt.block_on(client.read_spreadsheet(path)) {
        Ok(overview) => overview.rev,
        Err(_) => return "not found".to_owned(),
    };
    let mut ops = Vec::new();
    let choice = rng.range(7);
    let mut label = String::new();
    let mut new_path = None;
    match choice {
        0 | 1 => {
            let sheet = if rng.range(2) == 0 { "Data" } else { "Other" };
            let row = rng.range(7) as u32 + 1;
            let mut col = rng.range(4) as u32 + 1;
            if avoid
                .as_ref()
                .is_some_and(|(s, cell)| s == sheet && cell.row == row && cell.column == col)
            {
                col = col % 4 + 1;
            }
            let value = format!("ox{sequence}");
            ops.push(EditOp::SetCells {
                sheet: sheet.into(),
                cells: CellAssignments(vec![CellAssignment {
                    cell: CellRef::new(row, col),
                    value: value.clone().into(),
                    kept: None,
                }]),
            });
            label = format!(
                "other set {sheet}!{}={value}",
                CellRef::new(row, col).to_a1()
            );
            // remember pending token after the edit succeeds
            match tokio_rt.block_on(client.edit_spreadsheet(
                path,
                &EditBatch {
                    base_rev: current,
                    ops,
                    allow_changed_results: true,
                    origin: Some("other-window".into()),
                },
            )) {
                Ok(reply) => {
                    tokens.push(OtherToken {
                        value,
                        rev: reply.rev.0,
                    });
                    return label;
                }
                Err(_) => return format!("other set conflicted {label}"),
            }
        }
        2 => {
            let row = rng.range(6) as u32 + 1;
            ops.push(EditOp::InsertRows {
                sheet: "Data".into(),
                row,
                count: 1,
                restore: None,
            });
            label = format!("other insert row {row}");
        }
        3 if !idle => {
            let column = rng.range(4) as u32 + 1;
            ops.push(EditOp::SetColumnWidths {
                sheet: "Data".into(),
                widths: vec![ColumnWidth {
                    column,
                    width: Some(70 + rng.range(120) as u32),
                }],
                restore: None,
            });
            label = format!("other width col {column}");
        }
        3 => {
            // Avoid deleting rows holding an app change token.
            let sheet = SpreadsheetPath::new(path.as_str()).unwrap();
            let _ = sheet;
            let row = rng.range(5) as u32 + 1;
            let range = rain_core::CellRange::parse_a1(&format!("A{row}:D{row}")).unwrap();
            let Ok(cells) = tokio_rt.block_on(client.read_spreadsheet_cells(
                path,
                Some("Data"),
                Some(range),
                None,
                Some(10),
            )) else {
                return "other skipped delete".to_owned();
            };
            if cells
                .cells
                .iter()
                .any(|cell| cell.displayed.starts_with("ap"))
            {
                return "other skipped delete".to_owned();
            }
            ops.push(EditOp::DeleteRows {
                sheet: "Data".into(),
                row,
                count: 1,
                restore: None,
            });
            label = format!("other delete row {row}");
        }
        4 => {
            let row = rng.range(7) as u32 + 1;
            let col = rng.range(4) as u32 + 1;
            ops.push(EditOp::Format {
                sheet: "Data".into(),
                range: FormatRange::Cells(CellRange::single(CellRef::new(row, col))),
                format: CellFormat {
                    fill: Some(ColorChoice::Named(if rng.range(2) == 0 {
                        NamedColor::Blue
                    } else {
                        NamedColor::Rose
                    })),
                    ..CellFormat::default()
                },
                restore: None,
            });
            label = format!("other format {row}:{col}");
        }
        5 => {
            let column = rng.range(4) as u32 + 1;
            ops.push(EditOp::SetColumnWidths {
                sheet: "Data".into(),
                widths: vec![ColumnWidth {
                    column,
                    width: Some(60 + rng.range(150) as u32),
                }],
                restore: None,
            });
            label = format!("other width col {column}");
        }
        _ => {
            let sequence = *sequence;
            let _ = sequence;
            let to = SpreadsheetPath::new(format!("Moved-{sequence}.sheet"))
                .unwrap_or_else(|_| path.clone());
            if to != *path {
                new_path = Some(to);
            }
        }
    }
    if let Some(to) = new_path {
        return match tokio_rt.block_on(client.rename_spreadsheet(path, &to, None)) {
            Ok(_) => {
                let from = path.clone();
                *path = to.clone();
                format!("other rename {} -> {}", from.as_str(), to.as_str())
            }
            Err(_) => "other rename failed".to_owned(),
        };
    }
    match tokio_rt.block_on(client.edit_spreadsheet(
        path,
        &EditBatch {
            base_rev: current,
            ops,
            allow_changed_results: true,
            origin: Some("other-window".into()),
        },
    )) {
        Ok(reply) => {
            let _ = reply;
            label
        }
        Err(_) => format!("conflicted {label}"),
    }
}

fn run_second_writer_round(seed: u64) {
    record_random_step(format!("second-writer seed {seed}"));
    let raw = "# rain-spreadsheet 1\n\n@sheet Data\n@columns A=130 B=96\n@frozen rows=1\n@format A1:B1 bold\n@rows 1\nh1\th2\n1\t2\n3\t4\n5\t6\n\n@sheet Other\n@rows 1\nhello\tworld\n";
    let original = rain_core::Spreadsheet::parse(raw).unwrap().to_text();
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("Random.sheet", original.as_str())]);
    let mut path = SpreadsheetPath::new("Random.sheet").unwrap();
    open_sheet(&mut rt, &path);
    let mut rng = Rng(seed);
    let mut other_tokens: Vec<OtherToken> = Vec::new();
    let mut allowed_missing: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut sequence = 0u64;
    let mut app_tokens: Vec<String> = Vec::new();
    let mut app_token_seq = 0u64;

    let file_text = |path: &SpreadsheetPath| {
        fs::read_to_string(tmp.path().join(path.as_str())).unwrap_or_default()
    };

    for step in 0..14usize {
        record_random_step(format!("second-writer step {step} seed {seed}"));
        let choice = rng.range(10);
        let mut app_overwrites = false;
        let mut app_token: Option<String> = None;
        let mut reported = false;
        let mut external_target_rev: Option<u64> = None;
        let mut ran_external_concurrently = false;
        let action_label = if choice < 6 {
            "typing"
        } else if choice < 8 {
            "structural op"
        } else if choice == 8 {
            "undo"
        } else {
            "width"
        };

        let seen_before = rt
            .state
            .spreadsheet
            .edit
            .seen_revs
            .get(&path)
            .map(|rev| rev.0)
            .unwrap_or(0);
        if choice < 6 {
            let sheet_index = rng.range(2);
            let row = rng.range(8);
            let col = rng.range(4);
            rt.update(move |app, _tx| {
                if app.spreadsheet.active_sheet != sheet_index {
                    app.switch_sheet(sheet_index);
                }
                app.spreadsheet
                    .set_selection(GridSelection::single(row, col));
                app.spreadsheet.sync_edit_to_selection();
            });
            rt.frame(1.0 / 60.0);
            let sheet = rt.state.spreadsheet.active_sheet_name().unwrap().to_owned();
            let cell = CellRef::new(row as u32 + 1, col as u32 + 1);
            app_token_seq += 1;
            let token = format!("ap{seed}_{app_token_seq}");
            app_token = Some(token.clone());
            start_typing(&mut rt, &token);
            if rt.state.spreadsheet.edit.mode != rain_app::spreadsheet_edit::EditMode::Select {
                commit_edit(&mut rt);
            }
            record_random_step(format!("app typed {sheet}!{}={token}", cell.to_a1()));
            app_overwrites = true;
            // Sometimes let the other writer act while this edit is still in flight.
            if rng.range(2) == 0 {
                let outcome = other_writer_action(
                    &client,
                    &tokio_rt,
                    &mut path,
                    &mut rng,
                    &mut sequence,
                    &mut other_tokens,
                    false,
                    Some((sheet.clone(), cell)),
                );
                record_random_step(&outcome);
                ran_external_concurrently = true;
                if outcome.starts_with("other rename") {
                    let deadline = Instant::now() + Duration::from_secs(4);
                    loop {
                        rt.update(|state, _tx| {
                            state.drain_messages();
                            state.pump_sheet_edits();
                        });
                        rt.frame(1.0 / 60.0);
                        if rt.state.spreadsheet.path.as_ref() == Some(&path)
                            && rt.state.spreadsheet.edit.in_flight.is_none()
                        {
                            break;
                        }
                        assert!(
                            Instant::now() < deadline,
                            "app did not follow rename; steps={:?}",
                            random_steps()
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
            if ran_external_concurrently {
                external_target_rev = tokio_rt
                    .block_on(client.read_spreadsheet(&path))
                    .ok()
                    .map(|overview| overview.rev.0);
            }
            reported |= settle_second_writer(
                &mut rt,
                &format!("app typing step {step}"),
                external_target_rev,
            );
        } else if choice < 8 {
            let op = if choice == 6 {
                rain_core::EditOp::Format {
                    sheet: "Data".into(),
                    range: rain_core::FormatRange::Cells(rain_core::CellRange::single(
                        CellRef::new(rng.range(7) as u32 + 1, rng.range(4) as u32 + 1),
                    )),
                    format: rain_core::CellFormat {
                        italic: Some(rng.range(2) == 0),
                        ..rain_core::CellFormat::default()
                    },
                    restore: None,
                }
            } else {
                rain_core::EditOp::InsertRows {
                    sheet: "Data".into(),
                    row: rng.range(6) as u32 + 1,
                    count: 1,
                    restore: None,
                }
            };
            let path_for_op = path.clone();
            rt.update(move |app, _tx| app.enqueue_sheet_ops(path_for_op, vec![op]));
            let outcome = other_writer_action(
                &client,
                &tokio_rt,
                &mut path,
                &mut rng,
                &mut sequence,
                &mut other_tokens,
                false,
                None,
            );
            record_random_step(outcome);
            reported |= settle_second_writer(&mut rt, &format!("app op step {step}"), None);
        } else if choice == 8 {
            rt.update(|app, _tx| app.request_sheet_history(false));
            reported |= settle_second_writer(&mut rt, &format!("app undo step {step}"), None);
        } else {
            let op = rain_core::EditOp::SetColumnWidths {
                sheet: "Data".into(),
                widths: vec![rain_core::ColumnWidth {
                    column: rng.range(4) as u32 + 1,
                    width: Some(70 + rng.range(80) as u32),
                }],
                restore: None,
            };
            let path_for_op = path.clone();
            rt.update(move |app, _tx| app.enqueue_sheet_ops(path_for_op, vec![op]));
            reported |= settle_second_writer(&mut rt, &format!("app width step {step}"), None);
        }

        let text = file_text(&path);
        if let Some(token) = &app_token {
            if reported {
                record_random_step(format!("app change {token} reported"));
            } else {
                assert!(
                    text.contains(token.as_str()),
                    "seed={seed} step={step}: app change {token} neither in file nor reported; steps={:?}",
                    random_steps()
                );
                app_tokens.push(token.clone());
            }
        }
        // Other writer's changes must still be visible unless this app action could overwrite them.
        let mut missing: Vec<String> = Vec::new();
        for item in &other_tokens {
            if !text.contains(item.value.as_str()) {
                missing.push(item.value.clone());
            }
        }
        if !missing.is_empty() {
            let unseen = other_tokens
                .iter()
                .filter(|item| missing.contains(&item.value) && item.rev > seen_before)
                .map(|item| item.value.clone())
                .collect::<Vec<_>>();
            assert!(
                unseen.is_empty(),
                "seed={seed} step={step}: other writer changes {unseen:?} changed during app {action_label} before the app saw them (reported={reported}); steps={:?}",
                random_steps()
            );
            assert!(
                app_overwrites || action_label == "structural op",
                "seed={seed} step={step}: other writer changes {missing:?} disappeared during app {action_label} (reported={reported}); steps={:?}",
                random_steps()
            );
            for token in missing {
                allowed_missing.insert(token.clone());
                other_tokens.retain(|item| item.value != token);
            }
        }

        // Act again on the other side when it did not act while the app was busy.
        if choice >= 6 || rng.range(2) == 1 {
            let idle = rt.state.spreadsheet.edit.in_flight.is_none()
                && rt.state.spreadsheet.edit.queue.is_empty();
            let outcome = other_writer_action(
                &client,
                &tokio_rt,
                &mut path,
                &mut rng,
                &mut sequence,
                &mut other_tokens,
                idle,
                None,
            );
            record_random_step(outcome.clone());
            let renamed = outcome.starts_with("other rename");
            if renamed {
                let deadline = Instant::now() + Duration::from_secs(4);
                loop {
                    rt.update(|state, _tx| {
                        state.drain_messages();
                        state.pump_sheet_edits();
                    });
                    rt.frame(1.0 / 60.0);
                    if rt.state.spreadsheet.path.as_ref() == Some(&path) {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "app did not follow other rename; steps={:?}",
                        random_steps()
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let target = tokio_rt
                .block_on(client.read_spreadsheet(&path))
                .ok()
                .map(|overview| overview.rev.0);
            settle_second_writer(&mut rt, &format!("other action step {step}"), target);
            let text = file_text(&path);
            // The other writer may overwrite or delete its own earlier tokens intentionally.
            if outcome.contains("delete row") || outcome.starts_with("other set") {
                other_tokens.retain(|item| text.contains(item.value.as_str()));
            } else {
                let missing: Vec<&OtherToken> = other_tokens
                    .iter()
                    .filter(|item| {
                        !allowed_missing.contains(&item.value)
                            && !text.contains(item.value.as_str())
                    })
                    .collect();
                // A DeleteRows can remove a token even though the action label was not accepted? it is accepted only if outcome starts "other delete".
                if outcome.contains("delete row") {
                    for item in missing {
                        allowed_missing.insert(item.value.clone());
                    }
                    other_tokens.retain(|item| !allowed_missing.contains(&item.value));
                } else {
                    assert!(
                        missing.is_empty(),
                        "seed={seed} step={step}: other writer changes {:?} disappeared after {}; file={text:?}; steps={:?}",
                        missing
                            .iter()
                            .map(|item| item.value.clone())
                            .collect::<Vec<_>>(),
                        outcome,
                        random_steps()
                    );
                }
            }
        }
        // Check the other writer's newest accepted cell tokens survived.
        let text = file_text(&path);
        for item in &other_tokens {
            if !allowed_missing.contains(&item.value) {
                assert!(
                    text.contains(item.value.as_str()),
                    "seed={seed} step={step}: other writer change {} (rev {}) lost; steps={:?}",
                    item.value,
                    item.rev,
                    random_steps()
                );
            }
        }
    }

    settle_second_writer(&mut rt, "final settle", None);
    assert!(rt.state.spreadsheet.edit.queue.is_empty());
    assert!(rt.state.spreadsheet.edit.in_flight.is_none());
    assert!(rt.state.spreadsheet.edit.failed_edits.is_empty());
    assert!(rt.state.spreadsheet.edit.conflicts.is_empty());
    let final_text = file_text(&path);
    for item in &other_tokens {
        if !allowed_missing.contains(&item.value) {
            assert!(
                final_text.contains(item.value.as_str()),
                "seed={seed}: final file lost other writer change {}; steps={:?}",
                item.value,
                random_steps()
            );
        }
    }
    let _ = app_tokens;
    let name = path.as_str();
    assert!(tmp.path().join(name).is_file());
}

#[test]
fn random_menu_with_a_second_writer_never_loses_changes_or_stalls() {
    let seed_env = std::env::var("RAIN_SHEET_SECOND_WRITER_SEED").ok();
    let runs_env = std::env::var("RAIN_SHEET_SECOND_WRITER_RUNS").ok();
    let parsed_seed = seed_env
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| parse_random_seed(raw).unwrap_or_else(|err| panic!("{err}")));
    let runs = runs_env
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            raw.parse::<usize>().unwrap_or_else(|err| {
                panic!("invalid RAIN_SHEET_SECOND_WRITER_RUNS {raw:?}: {err}")
            })
        })
        .unwrap_or_else(|| if parsed_seed.is_some() { 1 } else { 2 })
        .max(1);
    let base_seed = parsed_seed.unwrap_or(0x51a7_3c0d_9e37_79b9);
    let mut mix_state = base_seed;
    for index in 0..runs {
        let seed = if index == 0 {
            base_seed
        } else {
            splitmix64(&mut mix_state)
        };
        run_second_writer_round(seed);
    }
}
