use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};
use rain_app::ui::grid::GridSelection;
use rain_client::RainClient;
use rain_core::{
    AppSettings, CellRange, CellRef, CellValue, ClipboardBlock, ClipboardCell, SpreadsheetPath,
};
use rain_server::{RainServer, ServerConfig};
use rune::{App, ClipboardContent, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

fn run_paste(rows: u32, cols: u32) -> (f64, f64) {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("Bench.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n1\n",
    )
    .unwrap();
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
    cfg.enable_watcher = false;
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
    let mut rt: Runtime<RainApp> = App::new(app_spec(|| unreachable!()))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        app.open_spreadsheet(SpreadsheetPath::new("Bench.sheet").unwrap());
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        rt.update(|app, _tx| {
            app.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.active_view == ActiveView::Spreadsheet
            && rt.state.spreadsheet.overview.is_some()
        {
            break;
        }
        assert!(Instant::now() < deadline, "open timeout");
    }
    let cells: Vec<ClipboardCell> = (0..rows)
        .flat_map(|r| (0..cols).map(move |c| (r, c)))
        .map(|(r, c)| ClipboardCell {
            row: r,
            column: c,
            value: Some(CellValue::Number(f64::from(r * cols + c + 1))),
            kept: None,
            spilled: false,
        })
        .collect();
    let block = ClipboardBlock {
        rows,
        columns: cols,
        cells,
        formats: Vec::new(),
        source: None,
        carries_formats: false,
        partial_spill: false,
    };
    rt.update(|app, _tx| {
        app.spreadsheet.set_selection(GridSelection::single(0, 0));
        app.spreadsheet.sync_edit_to_selection();
    });
    rt.frame(1.0 / 60.0);
    let json = serde_json::to_vec(&block).unwrap();
    clipboard.set_content(
        ClipboardContent::new("").with_type("application/x-rain-sheet-clipboard", json),
    );
    let start = Instant::now();
    rt.key(KeyEvent {
        key: Key::Command('v'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    let rev_before = rt.state.spreadsheet.rev;
    let mut max_frame_ms = 0.0f64;
    let mut started = false;
    loop {
        let frame_start = Instant::now();
        rt.update(|app, _tx| {
            app.drain_messages();
            app.pump_sheet_edits();
        });
        rt.frame(1.0 / 60.0);
        let ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        max_frame_ms = max_frame_ms.max(ms);
        let app = &rt.state;
        started |= app.spreadsheet.edit.in_flight.is_some()
            || !app.spreadsheet.edit.queue.is_empty()
            || app.spreadsheet.edit.notice.is_some()
            || app.spreadsheet.rev != rev_before;
        let done = started
            && app.spreadsheet.edit.in_flight.is_none()
            && app.spreadsheet.edit.queue.is_empty();
        if done {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "paste timeout: {:?}",
            app.spreadsheet.edit.notice
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let total_ms = start.elapsed().as_secs_f64() * 1000.0;
    let path = SpreadsheetPath::new("Bench.sheet").unwrap();
    let range = CellRange::new(CellRef::new(1, 1), CellRef::new(rows, cols)).unwrap();
    let read = tokio_rt
        .block_on(client.read_spreadsheet_cells(
            &path,
            Some("S"),
            Some(CellRange::single(CellRef::new(rows, cols))),
            None,
            None,
        ))
        .unwrap();
    assert_eq!(
        read.cells.first().map(|c| c.displayed.clone()),
        Some((rows * cols).to_string()),
        "last cell; range {range}"
    );
    stop_rt(rt, &tokio_rt);
    (total_ms, max_frame_ms)
}

fn stop_rt(mut rt: Runtime<RainApp>, tokio_rt: &Arc<tokio::runtime::Runtime>) {
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    let server = rt.state.connection.embedded_server.take();
    drop(rt);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
}

#[test]
#[ignore]
fn paste_10k_and_50k_cells_release_bench() {
    for (rows, cols) in [(100u32, 100u32), (500, 100)] {
        let (total, max_frame) = run_paste(rows, cols);
        println!(
            "[paste-bench] {} cells: total {:.1} ms, worst frame {:.1} ms",
            rows * cols,
            total,
            max_frame
        );
    }
}

#[test]
#[ignore]
fn fill_100k_formulas_release_bench() {
    let tmp = TempDir::new().unwrap();
    let path = SpreadsheetPath::new("Fill.sheet").unwrap();
    std::fs::write(
        tmp.path().join("Fill.sheet"),
        "# rain-spreadsheet 1\n\n@sheet S\n@rows 1\n=ROW()\n",
    )
    .unwrap();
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
    cfg.enable_watcher = false;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let client = RainClient::new(handle.base_url(), handle.local_token());
    let overview = tokio_rt.block_on(client.read_spreadsheet(&path)).unwrap();
    let batch = rain_core::EditBatch {
        base_rev: overview.rev,
        ops: vec![rain_core::EditOp::Fill {
            sheet: "S".into(),
            source: CellRange::parse_a1("A1").unwrap(),
            target: CellRange::parse_a1("A2:A100001").unwrap(),
            skip_rows: Vec::new(),
        }],
        allow_changed_results: false,
        own_revs: Vec::new(),
    };
    let _guard = tokio_rt.enter();
    let mut events = client.subscribe_events().unwrap();
    assert!(tokio_rt.block_on(events.wait_connected(Duration::from_secs(2))));
    let start = Instant::now();
    let reply = tokio_rt
        .block_on(client.edit_spreadsheet(&path, &batch))
        .unwrap();
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let reply_len = serde_json::to_vec(&reply).unwrap().len();
    let event_ranges = tokio_rt.block_on(async {
        let mut ranges = Vec::new();
        for _ in 0..2 {
            if let Ok(Some(rain_core::VaultEvent::SpreadsheetUpdated { changed_ranges, .. })) =
                tokio::time::timeout(Duration::from_secs(2), events.recv()).await
            {
                ranges.push(changed_ranges.len());
            }
        }
        ranges
    });
    println!(
        "[fill-bench] 100000 formulas: {:.1} ms, changed {} (total {}), ranges {}, event ranges {:?}, reverse json {} bytes, reply json {} bytes",
        elapsed,
        reply.changed.len(),
        reply.changed_total,
        reply.changed_ranges.len(),
        event_ranges,
        serde_json::to_vec(&reply.reverse).unwrap().len(),
        reply_len,
    );
    assert!(reply.changed.len() <= 200);
    assert!(reply.changed_ranges.len() <= 4);
    let last = tokio_rt
        .block_on(client.read_spreadsheet_cells(
            &path,
            Some("S"),
            Some(CellRange::single(CellRef::parse_a1("A100001").unwrap())),
            None,
            None,
        ))
        .unwrap();
    assert_eq!(last.cells[0].displayed, "100001");
    tokio_rt.block_on(handle.shutdown());
}
