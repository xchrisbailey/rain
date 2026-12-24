use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};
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
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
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
            "timed out waiting for {label}: rev={:?} notice={:?} failure={:?} sort={:?} panel={:?}",
            rt.state.spreadsheet.rev,
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state
                .spreadsheet
                .sort_dialog
                .as_ref()
                .map(|d| d.error.clone()),
            rt.state
                .spreadsheet
                .filters
                .panel
                .as_ref()
                .map(|p| p.error.clone()),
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
    pump_until(rt, "blocks", |app| {
        app.spreadsheet.cells.contains_key(&CellRef::new(1, 1))
    });
    rt.frame(1.0 / 60.0);
}

fn wait_idle(rt: &mut Runtime<RainApp>, label: &str) {
    pump_until(rt, label, |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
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

const TABLE: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:C1 bold\n@rows 1\nName\tAmount\tDouble\nBeta\t20\t=B2*2\nAlpha\t5\t=B3*2\nGamma\t10\t=B4*2\n";

#[test]
fn sort_menu_dialog_outline_applies_and_undoes_with_formulas() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", TABLE)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    right_click_key(&mut rt, "sheet-grid-colhead-1");
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Sort smallest first".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Sort largest first".to_owned()),
        "{labels:?}"
    );
    rt.click("sheet-menu-col-sort-asc");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.sort_dialog.is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-sort-outline"))
    );
    // Return applies the preselected sort.
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "sorted");
    let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        text.contains("Name\tAmount\tDouble\nAlpha\t5\t=B2*2\nGamma\t10\t=B3*2\nBeta\t20\t=B4*2"),
        "{text}"
    );
    // Undo restores the exact bytes.
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    wait_idle(&mut rt, "undo sort");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        TABLE
    );
    stop(rt, &tokio_rt);
}

fn send_key(rt: &mut Runtime<RainApp>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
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

fn filter_open_and_load(rt: &mut Runtime<RainApp>, col0: usize) {
    let key = format!("sheet-grid-colhead-{col0}");
    right_click_key(rt, &key);
    rt.click("sheet-menu-col-filter");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.filters.panel.is_some());
    pump_until(rt, "filter values loaded", |app| {
        app.spreadsheet
            .filters
            .panel
            .as_ref()
            .is_some_and(|p| p.selection_initialized)
    });
    rt.frame(1.0 / 60.0);
}

fn filter_apply_panel(rt: &mut Runtime<RainApp>, label: &str) {
    click_key(rt, "sheet-filter-apply");
    pump_until(rt, label, |app| app.spreadsheet.has_active_filter());
    rt.frame(1.0 / 60.0);
}

#[test]
fn filter_panel_list_hides_rows_and_clears_in_one_step() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", TABLE)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    right_click_key(&mut rt, "sheet-grid-colhead-1");
    rt.click("sheet-menu-col-filter");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.filters.panel.is_some());
    pump_until(&mut rt, "filter values", |app| {
        app.spreadsheet
            .filters
            .panel
            .as_ref()
            .is_some_and(|p| p.selection_initialized)
    });
    rt.frame(1.0 / 60.0);
    // Values sorted: 5 (index 0), 10 (1), 20 (2). Toggle None then 5.
    click_key(&mut rt, "sheet-filter-none");
    click_key(&mut rt, "sheet-filter-value-0");
    click_key(&mut rt, "sheet-filter-apply");
    pump_until(&mut rt, "filter applied", |app| {
        app.spreadsheet.has_active_filter()
    });
    rt.frame(1.0 / 60.0);
    let filter = rt.state.spreadsheet.active_sheet_filter().unwrap();
    assert_eq!(filter.shown_table_rows(), 1);
    assert_eq!(filter.total_table_rows(), 3);
    assert_eq!(
        rt.state.spreadsheet.display_row_count(),
        rain_core::MAX_ROWS as usize - 2
    );
    // Status bar signs and one clear action.
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-filter-status")
                && e.text
                    .as_deref()
                    .is_some_and(|t| t.contains("Filtered: 1 of 3 rows"))),
        "{:?}",
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref() == Some("sheet-filter-status"))
            .map(|e| e.text)
            .collect::<Vec<_>>()
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-grid-col-badge-1"))
    );
    // File unchanged and rev unchanged.
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        TABLE
    );
    // Grid row 1 displays Alpha (real row 3) and row 2 displays Gamma (real row 4), row 3 Beta.
    let grid_text = |row: usize| -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(format!("sheet-grid-cell-{row}-0").as_str()))
            .and_then(|e| e.label)
            .unwrap_or_default()
    };
    assert!(grid_text(1).contains("Alpha"), "{}", grid_text(1));
    assert!(!grid_text(1).contains("A2"), "{}", grid_text(1));
    // Hidden rows are skipped, so displayed row 2 is the real Sheet row 5.
    assert!(grid_text(2).contains("A5"), "{}", grid_text(2));
    // Row heading of displayed row 1 shows the real row number 3.
    let row_heading = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-rowhead-1"))
        .and_then(|e| e.label.or(e.text))
        .unwrap_or_default();
    assert_eq!(row_heading, "3", "{row_heading}");
    // Jumping to hidden row 2 says why it cannot show.
    rt.update(|app, _tx| {
        app.open_spreadsheet_at(path.clone(), Some("Data"), Some(CellRef::new(2, 1)));
    });
    pump_until(&mut rt, "hidden jump notice", |app| {
        app.spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("hidden by the filter"))
    });
    // Clear all filters in one action.
    click_key(&mut rt, "sheet-filter-clear-all");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state.spreadsheet.has_active_filter(),
        "filter still {:?} notice={:?} elements={:?}",
        rt.state
            .spreadsheet
            .filters
            .sheets
            .get("Data")
            .map(|f| f.columns.keys().collect::<Vec<_>>()),
        rt.state.spreadsheet.edit.notice,
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref() == Some("sheet-filter-clear-all"))
            .map(|e| (e.rect, e.visible))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        rt.state.spreadsheet.display_row_count(),
        rain_core::MAX_ROWS as usize
    );
    stop(rt, &tokio_rt);
}

const TYPES: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\tWhen\tStatus\na\t5\t2026-01-01\t=1/0\nb\t15\t2026-02-01\tok\nc\t5\t2026-03-01\tok\n";

#[test]
fn conditions_on_several_columns_and_value_lists_show_dates_and_errors() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", TYPES)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);

    // Date column value list shows displayed ISO dates.
    filter_open_and_load(&mut rt, 2);
    let labels: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("sheet-filter-value-"))
        })
        .filter_map(|e| e.label)
        .collect();
    assert!(
        labels.iter().any(|l| l.contains("2026-01-01")),
        "{labels:?}"
    );
    send_key(&mut rt, Key::Escape, Mods::default());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.filters.panel.is_none());

    // Status column value list shows the displayed error text.
    filter_open_and_load(&mut rt, 3);
    let labels: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("sheet-filter-value-"))
        })
        .filter_map(|e| e.label)
        .collect();
    assert!(labels.iter().any(|l| l.contains("#DIV/0!")), "{labels:?}");
    send_key(&mut rt, Key::Escape, Mods::default());
    rt.frame(1.0 / 60.0);

    // Number column condition between 4 and 6 on Amount.
    filter_open_and_load(&mut rt, 1);
    click_key(&mut rt, "sheet-filter-tab-conditions");
    click_key(&mut rt, "sheet-filter-cond-between");
    rt.update(|app, _tx| {
        let panel = app.spreadsheet.filters.panel.as_mut().unwrap();
        panel.condition_a.replace_text("4".to_owned());
        panel.condition_b.replace_text("6".to_owned());
    });
    rt.frame(1.0 / 60.0);
    filter_apply_panel(&mut rt, "amount between");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        2
    );

    // Add a text condition on Name: starts with "c" leaves only row c.
    filter_open_and_load(&mut rt, 0);
    // The existing filter is absent on Name, so the panel starts in Values; switch to Conditions.
    click_key(&mut rt, "sheet-filter-tab-conditions");
    click_key(&mut rt, "sheet-filter-cond-starts");
    rt.update(|app, _tx| {
        let panel = app.spreadsheet.filters.panel.as_mut().unwrap();
        panel.condition_a.replace_text("c".to_owned());
    });
    rt.frame(1.0 / 60.0);
    filter_apply_panel(&mut rt, "name condition");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        1
    );
    let file = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        file.contains("c\t5\t2026-03-01\tok"),
        "file changed: {file}"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn filtered_stats_use_only_shown_rows_and_say_so() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Filter Amount > 15 (hides row 2 with 10).
    filter_open_and_load(&mut rt, 1);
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
    filter_apply_panel(&mut rt, "amount more");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        2
    );

    // Select B2:B4 in Sheet coordinates across the hidden row 2.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 1),
                rain_app::ui::grid::GridCellPos::new(3, 1),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "filtered stats", |app| {
        app.spreadsheet.stats.as_ref().is_some_and(|s| s.count == 2)
    });
    let stats = rt.state.spreadsheet.stats.as_ref().unwrap();
    assert_eq!(stats.sum, 50.0, "{stats:?}");
    assert_eq!(stats.average, Some(25.0), "{stats:?}");
    assert_eq!(stats.count, 2, "{stats:?}");
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(texts.iter().any(|t| t == "Sum (shown) 50"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "Count (shown) 2"), "{texts:?}");
    assert!(
        texts.iter().any(|t| t.contains("Filtered: 2 of 3 rows")),
        "{texts:?}"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn selecting_across_hidden_rows_warns_before_delete_format_and_delete_rows() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Filter hides row 2 (A/10).
    filter_open_and_load(&mut rt, 1);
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
    filter_apply_panel(&mut rt, "amount more");

    // Clear across hidden row 2.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 0),
                rain_app::ui::grid::GridCellPos::new(3, 0),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Delete, Mods::default());
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-hidden-warning"))
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    rt.click("sheet-hidden-cancel");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_none());
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    send_key(&mut rt, Key::Delete, Mods::default());
    rt.click("sheet-hidden-confirm");
    wait_idle(&mut rt, "clear including hidden");
    let cleared = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(!cleared.contains("A\t10"), "{cleared}");
    assert!(!cleared.contains("B\t20"), "{cleared}");
    assert!(!cleared.contains("C\t30"), "{cleared}");

    // Undo restores the cleared cells.
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "clear undo");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );

    // Formatting across hidden rows warns first.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 0),
                rain_app::ui::grid::GridCellPos::new(3, 0),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'b', false);
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    rt.click("sheet-hidden-confirm");
    wait_idle(&mut rt, "format including hidden");
    let formatted = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&formatted).unwrap();
    let sheet = parsed.sheet("Data").unwrap();
    assert!(
        sheet.cell_format(CellRef::parse_a1("A2").unwrap()).bold,
        "{formatted}"
    );
    assert!(
        sheet.cell_format(CellRef::parse_a1("A4").unwrap()).bold,
        "{formatted}"
    );

    // Deleting rows across the hidden row warns first.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection {
                anchor: rain_app::ui::grid::GridCellPos::new(1, 0),
                focus: rain_app::ui::grid::GridCellPos::new(3, 0),
                kind: rain_app::ui::grid::GridSelectionKind::Rows,
            });
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, tx| {
        app.open_row_heading_menu(1, [200.0, 200.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::DeleteRows, tx);
    });
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    let before_delete = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    rt.click("sheet-hidden-confirm");
    wait_idle(&mut rt, "delete rows including hidden");
    let deleted = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert_ne!(deleted, before_delete);
    assert!(!deleted.contains("A\t10"), "{deleted}");
    assert!(!deleted.contains("B\t20"), "{deleted}");
    assert!(!deleted.contains("C\t30"), "{deleted}");
    stop(rt, &tokio_rt);
}

#[test]
fn sort_is_refused_while_a_filter_is_on_and_server_refusals_show_plain_reasons() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    filter_open_and_load(&mut rt, 1);
    click_key(&mut rt, "sheet-filter-none");
    click_key(&mut rt, "sheet-filter-value-0");
    filter_apply_panel(&mut rt, "filter on");
    rt.update(|app, tx| {
        app.open_column_heading_menu(0, [200.0, 100.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortAscending, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.sort_dialog.is_some());
    send_key(&mut rt, Key::Enter, Mods::default());
    let error = rt
        .state
        .spreadsheet
        .sort_dialog
        .as_ref()
        .and_then(|d| d.error.clone())
        .unwrap_or_default();
    assert!(error.contains("Clear the filter"), "{error}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    send_key(&mut rt, Key::Escape, Mods::default());
    click_key(&mut rt, "sheet-filter-clear-all");
    rt.frame(1.0 / 60.0);

    stop(rt, &tokio_rt);
}

#[test]
fn server_sort_refusal_shows_plain_reason() {
    let bad =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\tCalc\nb\t2\t=A3\na\t1\t=1\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", bad)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 100.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortAscending, tx);
    });
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Enter, Mods::default());
    pump_until(&mut rt, "server sort refusal", |app| {
        app.spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("Cannot sort") && n.contains("another row"))
    });
    assert_eq!(fs::read_to_string(tmp.path().join("S.sheet")).unwrap(), bad);
    stop(rt, &tokio_rt);
}

const LIST: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:B1 bold\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\nD\t40\n";

fn attach_memory(rt: &mut Runtime<RainApp>) -> rune::clipboard::MemoryClipboard {
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    clipboard
}

fn apply_more_filter(rt: &mut Runtime<RainApp>, col0: usize, threshold: &str) {
    filter_open_and_load(rt, col0);
    click_key(rt, "sheet-filter-tab-conditions");
    click_key(rt, "sheet-filter-cond-more");
    let threshold = threshold.to_owned();
    rt.update(move |app, _tx| {
        app.spreadsheet
            .filters
            .panel
            .as_mut()
            .unwrap()
            .condition_a
            .replace_text(threshold);
    });
    rt.frame(1.0 / 60.0);
    filter_apply_panel(rt, "more filter");
}

#[test]
fn copy_filtered_selection_copies_only_shown_rows_and_cut_is_refused() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", LIST)]);
    let clipboard = attach_memory(&mut rt);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Hide rows 2 and 3 (Amount 10 and 20); shown rows are C 30 and D 40.
    apply_more_filter(&mut rt, 1, "20");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        2
    );
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 0),
                rain_app::ui::grid::GridCellPos::new(4, 1),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "filtered copy", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("C\t30\nD\t40"),
        "filtered copy must include only shown rows"
    );
    // Cutting the filtered selection is refused.
    send_cmd(&mut rt, 'x', false);
    rt.frame(1.0 / 60.0);
    let notice = rt.state.spreadsheet.edit.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("Cannot cut while rows are hidden"),
        "{notice}"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        LIST
    );
    stop(rt, &tokio_rt);
}

#[test]
fn pasting_into_hidden_rows_warns_first_and_fill_skips_hidden_rows() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", LIST)]);
    let _clipboard = attach_memory(&mut rt);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    apply_more_filter(&mut rt, 1, "20");
    // Copy one visible cell (C30).
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(3, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'c', false);
    pump_until(&mut rt, "copy one cell", |app| {
        app.spreadsheet.clipboard.pending_write.is_none()
            && app.spreadsheet.clipboard.active.is_some()
    });
    // Select A2:A5 in Sheet coordinates, which covers hidden rows 2 and 3.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 0),
                rain_app::ui::grid::GridCellPos::new(4, 0),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'v', false);
    pump_until(&mut rt, "paste warning", |app| {
        app.spreadsheet.filters.pending_hidden.is_some() || app.spreadsheet.edit.notice.is_some()
    });
    assert!(
        rt.state.spreadsheet.filters.pending_hidden.is_some(),
        "notice: {:?}",
        rt.state.spreadsheet.edit.notice
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sheet-hidden-warning"))
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        LIST
    );
    rt.click("sheet-hidden-confirm");
    wait_idle(&mut rt, "paste including hidden");
    let pasted = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&pasted).unwrap();
    let sheet = parsed.sheet("Data").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A2").unwrap()),
        Some(&rain_core::CellValue::Text("C".into())),
        "{pasted}"
    );

    // Fill skips hidden rows: hide row 4 with the Flag column, then fill A2 down.
    let fill_sheet = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nNum\tFlag\n5\tkeep\n6\tkeep\n99\thide\n7\tkeep\n8\tkeep\n";
    fs::write(tmp.path().join("Fill.sheet"), fill_sheet).unwrap();
    let fill_path = SpreadsheetPath::new("Fill.sheet").unwrap();
    open_sheet(&mut rt, &fill_path);
    filter_open_and_load(&mut rt, 1);
    // Values sorted: hide (0), keep (1); keep only.
    click_key(&mut rt, "sheet-filter-none");
    click_key(&mut rt, "sheet-filter-value-1");
    filter_apply_panel(&mut rt, "flag keep");
    // Row 4 (99) is hidden.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 0),
                rain_app::ui::grid::GridCellPos::new(5, 0),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_cmd(&mut rt, 'd', false);
    wait_idle(&mut rt, "fill skip hidden");
    let filled = fs::read_to_string(tmp.path().join("Fill.sheet")).unwrap();
    let parsed = rain_core::Spreadsheet::parse(&filled).unwrap();
    let sheet = parsed.sheet("Data").unwrap();
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A3").unwrap()),
        Some(&rain_core::CellValue::Number(5.0)),
        "{filled}"
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A4").unwrap()),
        Some(&rain_core::CellValue::Number(99.0)),
        "{filled}"
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A5").unwrap()),
        Some(&rain_core::CellValue::Number(5.0)),
        "{filled}"
    );
    assert_eq!(
        sheet.cells.get(&CellRef::parse_a1("A6").unwrap()),
        Some(&rain_core::CellValue::Number(5.0)),
        "{filled}"
    );
    stop(rt, &tokio_rt);
}

#[test]
fn deleting_filtered_column_clears_filter_switching_sheets_keeps_each_and_others_edits_refresh() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n\n@sheet Other\n@rows 1\nName\tAmount\nX\t1\nY\t100\n";
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    apply_more_filter(&mut rt, 1, "15");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        2
    );

    // Filter Other too, then switch back and forth; each Sheet keeps its own filter.
    rt.update(|app, _tx| app.switch_sheet(1));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "other open", |app| {
        app.spreadsheet.active_sheet_name() == Some("Other")
    });
    apply_more_filter(&mut rt, 1, "50");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        1
    );
    rt.update(|app, _tx| app.switch_sheet(0));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "data again", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
    });
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        2
    );
    rt.update(|app, _tx| app.switch_sheet(1));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "other again", |app| {
        app.spreadsheet.active_sheet_name() == Some("Other")
    });
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        1
    );

    // An edit by another window while a filter is on updates the view.
    rt.update(|app, _tx| app.switch_sheet(0));
    rt.frame(1.0 / 60.0);
    pump_until(&mut rt, "data for external edit", |app| {
        app.spreadsheet.active_sheet_name() == Some("Data")
    });
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    let batch = rain_core::EditBatch {
        base_rev: overview.rev,
        ops: vec![rain_core::EditOp::SetCells {
            sheet: "Data".into(),
            cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                cell: CellRef::parse_a1("B2").unwrap(),
                value: rain_core::CellInput::from("25"),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .unwrap();
    pump_until(&mut rt, "external edit shown", |app| {
        app.spreadsheet
            .active_sheet_filter()
            .is_some_and(|f| f.shown_table_rows() == 3)
    });
    pump_until(&mut rt, "overview refreshed", |app| {
        !app.spreadsheet.loading_overview
            && app
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| app.spreadsheet.rev == Some(overview.rev))
    });

    // Deleting the filtered column clears its filter.
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 100.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::DeleteColumns, tx);
    });
    wait_idle(&mut rt, "filtered column deleted");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        !rt.state.spreadsheet.has_active_filter(),
        "still filtered: {:?} notice={:?} file={disk}",
        rt.state
            .spreadsheet
            .filters
            .sheets
            .get("Data")
            .map(|f| f.columns.keys().collect::<Vec<_>>()),
        rt.state.spreadsheet.edit.notice
    );
    assert!(disk.contains("Name\nA\nB\nC"), "{disk}");
    stop(rt, &tokio_rt);
}

#[test]
fn keyboard_typing_cmd_arrows_and_frozen_rows_skip_hidden_rows() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@frozen rows=1\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\nD\t40\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    apply_more_filter(&mut rt, 1, "15");
    // Display rows: 0->sheet 0 (heading), 1->sheet 2 (B/20), 2->sheet 3 (C/30), 3->sheet 4 (D/40).
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(0, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    // Plain Down skips the hidden row.
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 2);
    // Shift+Down selects across the hidden row.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(0, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_key(
        &mut rt,
        Key::Down,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    let range = rt.state.spreadsheet.selection_range().unwrap();
    assert_eq!(range.start.row, 1);
    assert_eq!(range.end.row, 3);
    assert!(rt.state.spreadsheet.row_is_hidden(1));
    // Cmd+Down walks visible filled rows and lands on D40 (real row 5).
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(0, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.spreadsheet.selection.anchor.row, 4,
        "selection {:?}",
        rt.state.spreadsheet.selection
    );
    // Typing in a visible cell and Return moves to the next visible row.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(2, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.update(|app, tx| {
        app.handle_sheet_key_preview(
            &KeyEvent {
                key: Key::Text("5".into()),
                mods: Mods::default(),
            },
            tx,
        );
    });
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "typed with filter");
    let disk = fs::read_to_string(_tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("5\t20"), "{disk}");
    assert_eq!(rt.state.spreadsheet.selection.anchor.row, 3);
    // Scrolling with a frozen heading row keeps real row labels.
    for _ in 0..6 {
        rt.wheel(640.0, 420.0, -220.0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.spreadsheet.frozen().rows, 1);
    let row_heading = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-grid-rowhead-0"))
        .and_then(|e| e.label.or(e.text))
        .unwrap_or_default();
    assert_eq!(row_heading, "1");
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    stop(rt, &tokio_rt);
}

#[test]
fn a_row_being_edited_does_not_vanish_when_it_stops_matching() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    // Filter Name is C: only row 4 is shown.
    filter_open_and_load(&mut rt, 0);
    click_key(&mut rt, "sheet-filter-tab-conditions");
    click_key(&mut rt, "sheet-filter-cond-is");
    rt.update(|app, _tx| {
        app.spreadsheet
            .filters
            .panel
            .as_mut()
            .unwrap()
            .condition_a
            .replace_text("C".to_owned());
    });
    rt.frame(1.0 / 60.0);
    filter_apply_panel(&mut rt, "name is C");
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        1
    );
    // Start editing A4.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(3, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Enter, Mods::default());
    assert_ne!(
        rt.state.spreadsheet.edit.mode,
        rain_app::spreadsheet_edit::EditMode::Select
    );
    // Another window changes A4 so it no longer matches; the edited row stays shown.
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    let batch = rain_core::EditBatch {
        base_rev: overview.rev,
        ops: vec![rain_core::EditOp::SetCells {
            sheet: "Data".into(),
            cells: rain_core::CellAssignments(vec![rain_core::CellAssignment {
                cell: CellRef::parse_a1("A4").unwrap(),
                value: rain_core::CellInput::from("Z"),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    };
    tokio_rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .unwrap();
    pump_until(&mut rt, "edited row stays", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::new(4, 1))
            .is_some_and(|cell| cell.displayed == "Z")
            && app
                .spreadsheet
                .active_sheet_filter()
                .is_some_and(|f| f.pinned.contains(&3))
    });
    assert!(!rt.state.spreadsheet.row_is_hidden(3));
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        1
    );
    // Leaving the edit lets the row disappear.
    send_key(&mut rt, Key::Escape, Mods::default());
    pump_until(&mut rt, "row leaves after edit", |app| {
        app.spreadsheet.row_is_hidden(3)
    });
    assert_eq!(
        rt.state
            .spreadsheet
            .active_sheet_filter()
            .unwrap()
            .shown_table_rows(),
        0
    );
    stop(rt, &tokio_rt);
}

#[test]
fn sort_dialog_keyboard_path_toggles_heading_and_cancels() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", TABLE)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 100.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortMultiple, tx);
    });
    rt.frame(1.0 / 60.0);
    let focused_key = |rt: &Runtime<RainApp>| {
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
    };
    assert_eq!(focused_key(&rt).as_deref(), Some("sheet-sort-apply"));
    // Walk backwards to the heading checkbox and toggle it with Space.
    for _ in 0..4 {
        send_key(&mut rt, Key::Tab, Mods::SHIFT);
    }
    assert_eq!(focused_key(&rt).as_deref(), Some("sheet-sort-heading"));
    send_key(&mut rt, Key::Text(" ".into()), Mods::default());
    assert!(
        !rt.state
            .spreadsheet
            .sort_dialog
            .as_ref()
            .unwrap()
            .heading_row
    );
    assert_eq!(text_by_key(&rt, "sheet-sort-title"), "Sort 4 rows");
    // Escape closes without sorting.
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.spreadsheet.sort_dialog.is_none());
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        TABLE
    );
    stop(rt, &tokio_rt);
}

const RICH_TABLE: &str = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:D1 bold\n@rows 1\nName\tAmount\tWhen\tDouble\nBeta\t20\t2026-02-01\t=B2*2\nAlpha\t5\t2026-01-01\t=B3*2\nGamma\t10\t2026-03-01\t=B4*2\n";

fn open_rich(rt: &mut Runtime<RainApp>, path: &SpreadsheetPath) {
    open_sheet(rt, path);
    pump_until(rt, "calculated results loaded", |app| {
        app.spreadsheet
            .cells
            .get(&CellRef::parse_a1("D2").unwrap())
            .is_some_and(|cell| cell.displayed == "40")
    });
    rt.frame(1.0 / 60.0);
}

fn element_by_key(rt: &Runtime<RainApp>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn text_by_key(rt: &Runtime<RainApp>, key: &str) -> String {
    let e = element_by_key(rt, key);
    e.text.or(e.label).unwrap_or_default()
}

#[test]
fn sort_dialog_has_ordered_levels_heading_checkbox_names_and_moving_outline() {
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", RICH_TABLE)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_rich(&mut rt, &path);
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 100.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortMultiple, tx);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(text_by_key(&rt, "sheet-sort-title"), "Sort 3 rows");
    assert_eq!(
        text_by_key(&rt, "sheet-sort-subtitle"),
        "The outlined rows will move."
    );
    let heading = element_by_key(&rt, "sheet-sort-heading");
    assert_eq!(heading.role, "checkbox", "{heading:?}");
    assert!(
        heading
            .label
            .as_deref()
            .unwrap_or_default()
            .contains("First row is a heading"),
        "{:?}",
        heading.label
    );
    let outline = element_by_key(&rt, "sheet-sort-outline");
    assert!(
        outline
            .label
            .as_deref()
            .unwrap_or_default()
            .contains("A2:D4"),
        "outline label should cover only moving rows: {:?}",
        outline.label
    );
    let col0 = element_by_key(&rt, "sheet-sort-col-0");
    let col0_label = col0.label.unwrap_or_default();
    assert!(col0_label.contains("Amount"), "{col0_label}");
    assert!(col0_label.contains("Column B"), "{col0_label}");
    let dir0 = element_by_key(&rt, "sheet-sort-dir-0");
    assert!(
        dir0.label
            .as_deref()
            .unwrap_or_default()
            .contains("Smallest first"),
        "{:?}",
        dir0.label
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Sort by")),
        "missing Sort by label"
    );
    assert!(
        !rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Then by")),
        "Then by should only show after adding a level"
    );

    // Adding a second level names it by its heading and offers A to Z.
    click_key(&mut rt, "sheet-sort-add");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .spreadsheet
            .sort_dialog
            .as_ref()
            .unwrap()
            .order
            .len(),
        2
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Then by")),
        "missing Then by label"
    );
    let col1 = element_by_key(&rt, "sheet-sort-col-1");
    let col1_label = col1.label.unwrap_or_default();
    assert!(col1_label.contains("Name"), "{col1_label}");
    assert!(col1_label.contains("Column A"), "{col1_label}");
    let dir1 = element_by_key(&rt, "sheet-sort-dir-1");
    assert!(
        dir1.label.as_deref().unwrap_or_default().contains("A to Z"),
        "{:?}",
        dir1.label
    );

    // Turning the heading off includes row 1 in the move and drops heading names.
    click_key(&mut rt, "sheet-sort-heading");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .spreadsheet
            .sort_dialog
            .as_ref()
            .unwrap()
            .heading_row
    );
    assert_eq!(text_by_key(&rt, "sheet-sort-title"), "Sort 4 rows");
    let outline = element_by_key(&rt, "sheet-sort-outline");
    assert!(
        outline
            .label
            .as_deref()
            .unwrap_or_default()
            .contains("A1:D4"),
        "{:?}",
        outline.label
    );
    let col0 = element_by_key(&rt, "sheet-sort-col-0");
    let col0_label = col0.label.unwrap_or_default();
    assert!(col0_label.contains("Column B"), "{col0_label}");
    assert!(!col0_label.contains("Amount"), "{col0_label}");
    let col1 = element_by_key(&rt, "sheet-sort-col-1");
    assert!(
        col1.label
            .as_deref()
            .unwrap_or_default()
            .contains("Column A"),
        "{:?}",
        col1.label
    );
    // Turning it back on restores heading names and the smaller outline.
    click_key(&mut rt, "sheet-sort-heading");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .spreadsheet
            .sort_dialog
            .as_ref()
            .unwrap()
            .heading_row
    );
    assert_eq!(text_by_key(&rt, "sheet-sort-title"), "Sort 3 rows");
    assert!(
        element_by_key(&rt, "sheet-sort-outline")
            .label
            .as_deref()
            .unwrap_or_default()
            .contains("A2:D4")
    );
    // Removing a level uses the visible remove control.
    click_key(&mut rt, "sheet-sort-remove-1");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state
            .spreadsheet
            .sort_dialog
            .as_ref()
            .unwrap()
            .order
            .len(),
        1
    );
    stop(rt, &tokio_rt);
}

#[test]
fn sort_directions_follow_calculated_results_and_menu_labels_say_sort() {
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", RICH_TABLE)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_rich(&mut rt, &path);

    let dialog_direction = |rt: &mut Runtime<RainApp>, col0: usize| -> String {
        rt.update(|app, tx| {
            app.open_column_heading_menu(col0, [200.0, 100.0], tx);
            app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortMultiple, tx);
        });
        rt.frame(1.0 / 60.0);
        let label = element_by_key(rt, "sheet-sort-dir-0")
            .label
            .unwrap_or_default();
        send_key(rt, Key::Escape, Mods::default());
        label
    };
    // Column D holds formulas whose calculated results are numbers.
    assert!(
        dialog_direction(&mut rt, 3).contains("Smallest first"),
        "formula column should offer number words"
    );
    assert!(
        dialog_direction(&mut rt, 2).contains("Oldest first"),
        "date column should offer date words"
    );
    assert!(
        dialog_direction(&mut rt, 0).contains("A to Z"),
        "text column should offer text words"
    );

    right_click_key(&mut rt, "sheet-grid-colhead-3");
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Sort smallest first".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Sort largest first".to_owned()),
        "{labels:?}"
    );
    assert!(
        rt.elements()
            .iter()
            .filter(|e| e
                .key
                .as_deref()
                .is_some_and(|k| k.starts_with("sheet-menu-separator")))
            .count()
            >= 2,
        "column menu needs thin separators"
    );
    send_key(&mut rt, Key::Escape, Mods::default());

    right_click_key(&mut rt, "sheet-grid-colhead-2");
    let labels = menu_labels(&rt);
    assert!(
        labels.contains(&"Sort oldest first".to_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Sort newest first".to_owned()),
        "{labels:?}"
    );
    send_key(&mut rt, Key::Escape, Mods::default());

    right_click_key(&mut rt, "sheet-grid-colhead-0");
    let labels = menu_labels(&rt);
    assert!(labels.contains(&"Sort A to Z".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Sort Z to A".to_owned()), "{labels:?}");
    stop(rt, &tokio_rt);
}

#[test]
fn filter_dialog_uses_heading_name_placeholder_checkboxes_short_height_empty_and_disabled_apply() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@format A1:B1 bold\n@rows 1\nItem\tAmount\nA\t10\nB\t20\nC\t40\nD\t\n";
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    filter_open_and_load(&mut rt, 1);
    assert_eq!(text_by_key(&rt, "sheet-filter-title"), "Filter Amount");
    let search = element_by_key(&rt, "sheet-filter-search");
    assert_eq!(search.label.as_deref(), Some("Search values"));
    let rows: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("sheet-filter-value-"))
        })
        .collect();
    assert_eq!(rows.len(), 4, "{rows:?}");
    for row in &rows {
        assert_eq!(row.role, "checkbox", "{row:?}");
        let label = row.label.clone().unwrap_or_default();
        assert!(!label.contains('☑') && !label.contains('☐'), "{label}");
    }
    let labels: Vec<String> = rows.iter().filter_map(|r| r.label.clone()).collect();
    assert!(labels.iter().any(|l| l.contains("(Empty)")), "{labels:?}");
    assert!(labels.iter().any(|l| l.starts_with("10 ")), "{labels:?}");
    let wrap = element_by_key(&rt, "sheet-filter-values-wrap");
    assert!(
        wrap.rect[3] < 140.0,
        "short list height should shrink, got {}",
        wrap.rect[3]
    );

    click_key(&mut rt, "sheet-filter-none");
    rt.frame(1.0 / 60.0);
    let apply = element_by_key(&rt, "sheet-filter-apply");
    assert!(apply.disabled, "apply must be disabled with nothing ticked");
    let reason = text_by_key(&rt, "sheet-filter-apply-reason");
    assert!(reason.contains("value"), "{reason}");
    click_key(&mut rt, "sheet-filter-apply");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.spreadsheet.has_active_filter());

    click_key(&mut rt, "sheet-filter-value-0");
    rt.frame(1.0 / 60.0);
    let apply = element_by_key(&rt, "sheet-filter-apply");
    assert!(
        !apply.disabled,
        "apply should enable once a value is ticked"
    );
    click_key(&mut rt, "sheet-filter-apply");
    pump_until(&mut rt, "filter applied after tick", |app| {
        app.spreadsheet.has_active_filter()
    });
    stop(rt, &tokio_rt);
}

#[test]
fn sort_dialog_can_be_driven_with_the_keyboard_alone_to_add_change_sort_and_undo() {
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", RICH_TABLE)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_rich(&mut rt, &path);
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(1, 1));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.update(|_app, tx| tx.focus(rain_app::spreadsheet::SHEET_GRID_KEY, false));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    // Open the selection menu by keyboard and move to Sort... with arrows.
    send_key(&mut rt, Key::ContextMenu, Mods::default());
    assert!(rt.state.spreadsheet.chrome.menu.is_some());
    for _ in 0..20 {
        let entries = rt.state.sheet_menu_entries();
        let focus = rt
            .state
            .spreadsheet
            .chrome
            .menu
            .as_ref()
            .map(|m| m.focus)
            .unwrap_or(0);
        if entries
            .get(focus)
            .is_some_and(|entry| entry.label == "Sort...")
        {
            break;
        }
        send_key(&mut rt, Key::Down, Mods::default());
    }
    let entries = rt.state.sheet_menu_entries();
    let focus = rt.state.spreadsheet.chrome.menu.as_ref().unwrap().focus;
    assert_eq!(entries[focus].label, "Sort...");
    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.spreadsheet.sort_dialog.is_some());
    assert_eq!(
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
            .as_deref(),
        Some("sheet-sort-apply")
    );
    // Shift+Tab to Add another column and add a level.
    send_key(&mut rt, Key::Tab, Mods::SHIFT);
    assert_eq!(
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
            .as_deref(),
        Some("sheet-sort-add")
    );
    send_key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(
        rt.state
            .spreadsheet
            .sort_dialog
            .as_ref()
            .unwrap()
            .order
            .len(),
        2
    );
    assert_eq!(
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
            .as_deref(),
        Some("sheet-sort-col-1")
    );
    // Tab to the new level's direction, open its drop-down and pick the other direction.
    send_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
            .as_deref(),
        Some("sheet-sort-dir-1")
    );
    send_key(&mut rt, Key::Enter, Mods::default());
    send_key(&mut rt, Key::Down, Mods::default());
    send_key(&mut rt, Key::Enter, Mods::default());
    let dialog = rt.state.spreadsheet.sort_dialog.as_ref().unwrap();
    assert_eq!(dialog.order.len(), 2);
    assert_eq!(dialog.order[1].direction, rain_core::SortDirection::Desc);
    // Tab through Remove and Add to Sort, then apply.
    send_key(&mut rt, Key::Tab, Mods::default());
    send_key(&mut rt, Key::Tab, Mods::default());
    send_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
            .as_deref(),
        Some("sheet-sort-apply")
    );
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "keyboard sort applied");
    let sorted = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        sorted.contains("Name\tAmount\tWhen\tDouble\nAlpha\t5\t2026-01-01\t=B2*2\nGamma\t10\t2026-03-01\t=B3*2\nBeta\t20\t2026-02-01\t=B4*2"),
        "{sorted}"
    );
    send_cmd(&mut rt, 'z', false);
    wait_idle(&mut rt, "keyboard sort undone");
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        RICH_TABLE
    );
    stop(rt, &tokio_rt);
}

#[test]
fn filter_and_sort_on_an_empty_sheet_say_why_they_cannot_open() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, tx| app.add_sheet(tx));
    pump_until(&mut rt, "new empty sheet active", |app| {
        app.spreadsheet.active_sheet_name() == Some("Sheet1")
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty()
            && app
                .spreadsheet
                .overview
                .as_ref()
                .is_some_and(|overview| app.spreadsheet.rev == Some(overview.rev))
    });
    rt.update(|app, tx| {
        app.open_column_heading_menu(0, [200.0, 100.0], tx);
    });
    rt.frame(1.0 / 60.0);
    let entries = rt.state.sheet_menu_entries();
    let filter = entries
        .iter()
        .find(|entry| entry.action == rain_app::sheet_actions::SheetMenuAction::FilterColumn)
        .expect("filter menu entry");
    assert!(filter.disabled);
    assert_eq!(
        filter.reason.as_deref(),
        Some("Select a cell or column in a table to sort or filter.")
    );
    // The reason is visible in the menu, and choosing the action directly still
    // explains why no filter dialog appears.
    assert!(
        rt.elements().iter().any(|e| {
            e.text.as_deref() == Some("Select a cell or column in a table to sort or filter.")
        }),
        "{:?}",
        rt.elements()
            .into_iter()
            .filter_map(|e| e.text)
            .collect::<Vec<_>>()
    );
    rt.update(|app, tx| {
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::FilterColumn, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.filters.panel.is_none());
    assert_eq!(
        rt.state.spreadsheet.edit.notice.as_deref(),
        Some("Select a cell or column in a table to sort or filter.")
    );
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(disk.contains("@sheet Sheet1"), "{disk}");
    assert!(disk.contains("Name\tAmount\nA\t10"), "{disk}");

    // Sorting says why too, and a refused sort does not start editing a cell.
    rt.update(|app, tx| {
        app.open_column_heading_menu(0, [200.0, 100.0], tx);
    });
    rt.frame(1.0 / 60.0);
    let entries = rt.state.sheet_menu_entries();
    let sort = entries
        .iter()
        .find(|entry| entry.action == rain_app::sheet_actions::SheetMenuAction::SortMultiple)
        .expect("sort menu entry");
    assert!(sort.disabled);
    assert_eq!(
        sort.reason.as_deref(),
        Some("Select a cell or column in a table to sort or filter.")
    );
    rt.update(|app, tx| {
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortMultiple, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.sort_dialog.is_none());
    assert_eq!(
        rt.state.spreadsheet.edit.notice.as_deref(),
        Some("Select a cell or column in a table to sort or filter.")
    );
    assert_eq!(
        rt.state.spreadsheet.edit.mode,
        rain_app::spreadsheet_edit::EditMode::Select
    );
    stop(rt, &tokio_rt);
}

#[test]
fn sort_and_filter_leave_a_total_row_directly_under_the_data_in_place() {
    let initial = "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nBeta\t20\nAlpha\t5\nGamma\t10\nTotal\t=SUM(B2:B4)\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    rt.update(|app, tx| {
        app.open_column_heading_menu(1, [200.0, 100.0], tx);
        app.run_sheet_menu_action(rain_app::sheet_actions::SheetMenuAction::SortAscending, tx);
    });
    rt.frame(1.0 / 60.0);
    let range = rt.state.spreadsheet.sort_dialog.as_ref().unwrap().range;
    assert_eq!(range.to_string(), "A1:B4");
    send_key(&mut rt, Key::Enter, Mods::default());
    wait_idle(&mut rt, "sorted without total");
    let disk = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(
        disk.contains("Name\tAmount\nAlpha\t5\nGamma\t10\nBeta\t20\nTotal\t=SUM(B2:B4)"),
        "{disk}"
    );
    // Filtering hides only data rows; the total row stays visible.
    filter_open_and_load(&mut rt, 1);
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
    filter_apply_panel(&mut rt, "filter data only");
    let filter = rt.state.spreadsheet.active_sheet_filter().unwrap();
    assert_eq!(filter.total_table_rows(), 3);
    assert_eq!(filter.shown_table_rows(), 1);
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        disk
    );
    stop(rt, &tokio_rt);
}

#[test]
#[ignore]
fn filter_100k_rows_frame_times_and_time_to_apply() {
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\n");
    for row in 1..=100_000u32 {
        text.push_str(&format!("Row {row}\t{row}\n"));
    }
    let (_tmp, tokio_rt, _client, mut rt) = start_app(&[("Big.sheet", text.as_str())]);
    let path = SpreadsheetPath::new("Big.sheet").unwrap();
    let open_start = Instant::now();
    open_sheet(&mut rt, &path);
    let open_ms = open_start.elapsed().as_secs_f64() * 1000.0;
    let blocks_loaded = rt.state.spreadsheet.loaded_block_count();

    // Open the filter panel on Amount (column 1) and measure frames while values load.
    let open_start = Instant::now();
    right_click_key(&mut rt, "sheet-grid-colhead-1");
    rt.click("sheet-menu-col-filter");
    rt.frame(1.0 / 60.0);
    let panel_ms = open_start.elapsed().as_secs_f64() * 1000.0;
    let mut load_frames = Vec::new();
    let values_start = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let update_start = Instant::now();
        rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        let frame_start = Instant::now();
        rt.frame(1.0 / 60.0);
        load_frames.push(frame_start.elapsed().as_secs_f64() * 1000.0);
        let _ = update_start;
        let loaded = rt
            .state
            .spreadsheet
            .filters
            .panel
            .as_ref()
            .is_some_and(|p| p.selection_initialized);
        if loaded || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let values_ms = values_start.elapsed().as_secs_f64() * 1000.0;
    assert!(
        rt.state
            .spreadsheet
            .filters
            .panel
            .as_ref()
            .is_some_and(|p| p.selection_initialized),
        "values did not load"
    );
    for _ in 0..3 {
        let frame_start = Instant::now();
        rt.frame(1.0 / 60.0);
        load_frames.push(frame_start.elapsed().as_secs_f64() * 1000.0);
    }
    let distinct = rt
        .state
        .spreadsheet
        .filters
        .sheets
        .get("Data")
        .and_then(|entry| entry.caches.get(&1))
        .map(|cache| cache.distinct.len())
        .unwrap_or(0);

    // Set Amount more than 99900, then measure the frame that applies the filter.
    click_key(&mut rt, "sheet-filter-tab-conditions");
    click_key(&mut rt, "sheet-filter-cond-more");
    rt.update(|app, _tx| {
        app.spreadsheet
            .filters
            .panel
            .as_mut()
            .unwrap()
            .condition_a
            .replace_text("99900".to_owned());
    });
    rt.frame(1.0 / 60.0);
    let apply_start = Instant::now();
    let rect = element_rect(&rt, "sheet-filter-apply");
    let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    let frame_start = Instant::now();
    rt.frame(1.0 / 60.0);
    let apply_frame_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
    let apply_click_ms = apply_start.elapsed().as_secs_f64() * 1000.0;
    let mut apply_frames = vec![apply_frame_ms];
    let check_start = Instant::now();
    while !rt.state.spreadsheet.has_active_filter()
        && check_start.elapsed() < Duration::from_secs(5)
    {
        rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        let frame_start = Instant::now();
        rt.frame(1.0 / 60.0);
        apply_frames.push(frame_start.elapsed().as_secs_f64() * 1000.0);
        if rt.state.spreadsheet.has_active_filter() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let apply_ms = apply_start.elapsed().as_secs_f64() * 1000.0;
    for _ in 0..3 {
        let frame_start = Instant::now();
        rt.frame(1.0 / 60.0);
        apply_frames.push(frame_start.elapsed().as_secs_f64() * 1000.0);
    }
    let filter = rt
        .state
        .spreadsheet
        .active_sheet_filter()
        .expect("filter active");
    let shown = filter.shown_table_rows();
    let total = filter.total_table_rows();
    let summarize = |frames: &mut Vec<f64>| -> (f64, f64, f64) {
        frames.sort_by(|a, b| a.total_cmp(b));
        let p50 = frames[frames.len() / 2];
        let p95 = frames[(frames.len() * 95 / 100).min(frames.len() - 1)];
        let worst = *frames.last().unwrap();
        (p50, p95, worst)
    };
    let (load_p50, load_p95, load_worst) = summarize(&mut load_frames);
    let (apply_p50, apply_p95, apply_worst) = summarize(&mut apply_frames);
    println!(
        "FILTER100K open_sheet_ms={open_ms:.1} blocks={blocks_loaded} panel_open_ms={panel_ms:.1} values_ready_ms={values_ms:.1} distinct={distinct} load_frames={} load_p50_ms={load_p50:.2} load_p95_ms={load_p95:.2} load_worst_ms={load_worst:.2} apply_click_ms={apply_click_ms:.2} apply_ready_ms={apply_ms:.2} apply_frames={} apply_p50_ms={apply_p50:.2} apply_p95_ms={apply_p95:.2} apply_worst_ms={apply_worst:.2} shown={shown}/{total}",
        load_frames.len(),
        apply_frames.len(),
    );
    assert_eq!(shown, 100);
    assert_eq!(total, 100_000);
    assert!(load_p95 < 50.0, "load p95 frame {load_p95}ms");
    assert!(apply_p95 < 50.0, "apply p95 frame {apply_p95}ms");
    assert!(load_worst < 500.0, "load worst frame {load_worst}ms");
    assert!(apply_worst < 500.0, "apply worst frame {apply_worst}ms");
    stop(rt, &tokio_rt);
}

fn hide_small_rows_for_hidden_tests(rt: &mut Runtime<RainApp>) {
    filter_open_and_load(rt, 1);
    click_key(rt, "sheet-filter-tab-conditions");
    click_key(rt, "sheet-filter-cond-more");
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
    filter_apply_panel(rt, "amount more");
}

fn external_spreadsheet_set(
    client: &RainClient,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    path: &SpreadsheetPath,
    sheet: &str,
    a1: &str,
    value: &str,
) {
    use rain_core::{
        CellAssignment, CellAssignments, EditBatch, EditOp,
    };
    let overview = tokio_rt.block_on(client.read_spreadsheet(path)).unwrap();
    tokio_rt
        .block_on(client.edit_spreadsheet(
            path,
            &EditBatch {
                base_rev: overview.rev,
                ops: vec![EditOp::SetCells {
                    sheet: sheet.to_owned(),
                    cells: CellAssignments(vec![CellAssignment {
                        cell: CellRef::parse_a1(a1).unwrap(),
                        value: value.to_owned().into(),
                        kept: None,
                    }]),
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
}

fn select_a2_to_a4(rt: &mut Runtime<RainApp>) {
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::cells(
                rain_app::ui::grid::GridCellPos::new(1, 0),
                rain_app::ui::grid::GridCellPos::new(3, 0),
            ));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn hidden_clear_confirmation_keeps_its_range_after_the_selection_moves() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\tNote\nA\t10\tkeep2\nB\t20\tkeep3\nC\t30\tkeep4\nD\t40\tkeep5\nE\t50\tkeep6\nF\t60\tkeep7\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    hide_small_rows_for_hidden_tests(&mut rt);
    select_a2_to_a4(&mut rt);
    send_key(&mut rt, Key::Delete, Mods::default());
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    // Move the selection to C7 before confirming: the asked-for range is still A2:A4.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(6, 2));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    rt.click("sheet-hidden-confirm");
    wait_idle(&mut rt, "clear stored range");
    let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(!text.contains("A\t10") && !text.contains("B\t20"), "{text}");
    assert!(text.contains("E\t50"), "{text}");
    assert!(text.contains("keep7"), "{text}");
    stop(rt, &tokio_rt);
}

#[test]
fn hidden_confirmation_uses_the_revision_it_was_asked_at() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\nD\t40\n";
    let (_tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    hide_small_rows_for_hidden_tests(&mut rt);
    select_a2_to_a4(&mut rt);
    send_key(&mut rt, Key::Delete, Mods::default());
    let pending_base = rt
        .state
        .spreadsheet
        .filters
        .pending_hidden
        .as_ref()
        .unwrap()
        .base_rev;
    assert!(pending_base.is_some());
    // Another writer changes one of the target cells while the question is open.
    external_spreadsheet_set(&client, &tokio_rt, &path, "Data", "A3", "other");
    pump_until(&mut rt, "outside edit arrived", |app| {
        app.spreadsheet.edit.seen_revs.get(&path).is_some_and(|seen| {
            app.spreadsheet.rev.is_some_and(|rev| *seen >= rev)
        })
    });
    rt.click("sheet-hidden-confirm");
    pump_until(&mut rt, "hidden clear conflict", |app| {
        app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.pending_conflict_check.is_none()
            && app.spreadsheet.edit.queue.is_empty()
    });
    let text = fs::read_to_string(_tmp.path().join("S.sheet")).unwrap();
    assert!(text.contains("other"), "{text}");
    stop(rt, &tokio_rt);
}

#[test]
fn hidden_confirmation_closes_with_a_message_on_sheet_switch_or_structure_change() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n\n@sheet Other\n@rows 1\nx\n";
    let (tmp, tokio_rt, client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    open_sheet(&mut rt, &path);
    hide_small_rows_for_hidden_tests(&mut rt);
    select_a2_to_a4(&mut rt);
    send_key(&mut rt, Key::Delete, Mods::default());
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    // Switching Sheet closes the question with a message, leaving the file alone.
    rt.update(|app, _tx| app.switch_sheet(1));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_none());
    assert!(
        rt.state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("not applied")),
        "{:?}",
        rt.state.spreadsheet.edit.notice
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("S.sheet")).unwrap(),
        initial
    );
    // Ask again on Data, then a structure reply while open closes it with a message.
    rt.update(|app, _tx| app.switch_sheet(0));
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| app.spreadsheet.edit.notice = None);
    select_a2_to_a4(&mut rt);
    send_key(&mut rt, Key::Delete, Mods::default());
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    let inserted = tokio_rt
        .block_on(client.edit_spreadsheet(
            &path,
            &rain_core::EditBatch {
                base_rev: overview.rev,
                ops: vec![rain_core::EditOp::InsertRows {
                    sheet: "Data".into(),
                    row: 1,
                    count: 1,
                    restore: None,
                }],
                allow_changed_results: false,
                origin: None,
            },
        ))
        .unwrap();
    pump_until(&mut rt, "structure closes hidden warning", |app| {
        app.spreadsheet.rev.is_some_and(|rev| rev >= inserted.rev)
            && app.spreadsheet.filters.pending_hidden.is_none()
    });
    assert!(
        rt.state
            .spreadsheet
            .edit
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("not applied")),
        "{:?}",
        rt.state.spreadsheet.edit.notice
    );
    let text = fs::read_to_string(tmp.path().join("S.sheet")).unwrap();
    assert!(text.contains("A\t10"), "{text}");
    stop(rt, &tokio_rt);
}

#[test]
fn hidden_warning_path_follows_a_rename_of_its_spreadsheet() {
    let initial =
        "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nName\tAmount\nA\t10\nB\t20\nC\t30\n";
    let (tmp, tokio_rt, _client, mut rt) = start_app(&[("S.sheet", initial)]);
    let path = SpreadsheetPath::new("S.sheet").unwrap();
    let renamed = SpreadsheetPath::new("Moved.sheet").unwrap();
    open_sheet(&mut rt, &path);
    hide_small_rows_for_hidden_tests(&mut rt);
    select_a2_to_a4(&mut rt);
    send_key(&mut rt, Key::Delete, Mods::default());
    assert!(rt.state.spreadsheet.filters.pending_hidden.is_some());
    let to = renamed.clone();
    let from = path.clone();
    rt.update(move |app, _tx| app.rename_spreadsheet(from, to));
    pump_until(&mut rt, "renamed with warning", |app| {
        app.spreadsheet.path.as_ref() == Some(&renamed)
            && app.spreadsheet.overview.is_some()
            && app
                .spreadsheet
                .filters
                .pending_hidden
                .as_ref()
                .is_some_and(|pending| pending.path == renamed)
    });
    rt.click("sheet-hidden-confirm");
    wait_idle(&mut rt, "clear after rename");
    let text = fs::read_to_string(tmp.path().join("Moved.sheet")).unwrap();
    assert!(!text.contains("A\t10") && !text.contains("B\t20"), "{text}");
    stop(rt, &tokio_rt);
}
