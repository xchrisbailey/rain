//! Release-mode Spreadsheet edit benchmark (`rain-app --sheet-bench`).

use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::RainClient;
use rain_core::{AppSettings, ConnectionMode, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

use crate::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use crate::spreadsheet_edit::{DateOrder, DecimalMark, EditOrigin, SheetRegion};

const ROWS: usize = 1_000;
const COLS: usize = 99;
const WARMUPS: usize = 3;
const SAMPLES: usize = 12;

fn write_large_sheet(vault: &std::path::Path) -> Result<(), String> {
    let mut text = String::from("# rain-spreadsheet 1\n\n@sheet Big\n@rows 1\n");
    for row in 1..=ROWS {
        for col in 0..=COLS {
            if col > 0 {
                text.push('\t');
            }
            if col == 0 {
                let _ = write!(text, "{row}");
            } else {
                let _ = write!(text, "=ROW()+COLUMN()");
            }
        }
        text.push('\n');
    }
    fs::write(vault.join("Bench.sheet"), text).map_err(|e| format!("write bench sheet: {e}"))
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = p * (sorted.len().saturating_sub(1)) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// Runs the local 100,000-cell edit benchmark and prints key-press-to-results timings.
pub fn run_edit_bench() -> Result<(), String> {
    let tmp = TempDir::new().map_err(|e| format!("temp vault: {e}"))?;
    write_large_sheet(tmp.path())?;
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime: {e}"))?,
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    cfg.enable_watcher = false;
    let handle = tokio_rt
        .block_on(RainServer::start(cfg))
        .map_err(|e| format!("server: {e}"))?;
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
    .map_err(|e| format!("app: {e}"))?;
    let mut rt: Runtime<RainApp> =
        App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
            .with_state(app_state)
            .titlebar(app_titlebar())
            .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(1.0 / 60.0);
    let path = SpreadsheetPath::new("Bench.sheet").map_err(|e| e.to_string())?;
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        app.open_spreadsheet(path.clone());
    });
    let open_start = Instant::now();
    let deadline = open_start + Duration::from_secs(30);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if rt.state.active_view == ActiveView::Spreadsheet
            && rt.state.spreadsheet.cell(0, 0).is_some()
            && rt.state.spreadsheet.cell(0, 1).is_some()
        {
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out opening benchmark sheet".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let loaded_ms = open_start.elapsed().as_secs_f64() * 1000.0;
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(0, 0));
    });
    rt.frame(1.0 / 60.0);

    let mut samples = Vec::new();
    for step in 0..WARMUPS + SAMPLES {
        let value = 7 + step;
        rt.update(|app, _tx| {
            app.spreadsheet.edit.buffer.replace_text(value.to_string());
            app.spreadsheet
                .edit
                .formula_buffer
                .replace_text(value.to_string());
            app.handle_sheet_editor_changed_from(EditOrigin::Cell);
        });
        let start = Instant::now();
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        let mut shown = None;
        loop {
            rt.frame(1.0 / 60.0);
            let edit = &rt.state.spreadsheet.edit;
            let overlay_clear = edit
                .overlays
                .get(&path)
                .is_none_or(|sheets| sheets.values().all(|cells| cells.is_empty()));
            let displayed = rt
                .state
                .spreadsheet
                .cell(0, 0)
                .is_some_and(|cell| cell.displayed == value.to_string());
            if overlay_clear && displayed {
                shown = Some(start.elapsed().as_secs_f64() * 1000.0);
                break;
            }
            if start.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
        let Some(ms) = shown else {
            return Err(format!("edit {value} did not show results"));
        };
        if step >= WARMUPS {
            samples.push(ms);
        }
        rt.update(|app, _tx| {
            app.spreadsheet
                .set_selection(crate::ui::grid::GridSelection::single(0, 0));
        });
        rt.frame(1.0 / 60.0);
    }
    let mut sorted = samples.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = percentile(&sorted, 0.5);
    let p95 = percentile(&sorted, 0.95);
    let worst = sorted.last().copied().unwrap_or(0.0);
    println!(
        "[rain-sheet-bench] 100,000 filled cells (99,000 formulas), open {:.1} ms; edit key-press to results shown: median {:.1} ms, p95 {:.1} ms, worst {:.1} ms ({SAMPLES} edits after {WARMUPS} warmups)",
        loaded_ms, median, p95, worst
    );
    // Formula outlines for whole columns and a 100,000-cell range must not slow drawing.
    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(crate::ui::grid::GridSelection::single(0, 0));
        app.spreadsheet.sync_edit_to_selection();
        let text = "=SUM(A:A)+SUM(A1:CV1011)".to_owned();
        app.spreadsheet.edit.buffer.replace_text(text.clone());
        app.spreadsheet.edit.formula_buffer.replace_text(text);
        let len = app.spreadsheet.edit.buffer.text.len();
        app.spreadsheet.edit.buffer.set_caret(len);
        app.spreadsheet.edit.formula_buffer.set_caret(len);
        app.handle_sheet_editor_changed_from(EditOrigin::Cell);
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let outline_nodes = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key.as_deref().is_some_and(|key| {
                key.starts_with("sheet-ref-outline-") || key.starts_with("sheet-ref-badge-")
            })
        })
        .count();
    if rt
        .elements()
        .into_iter()
        .all(|e| e.key.as_deref() != Some("sheet-ref-layer"))
    {
        return Err("outline benchmark layer missing".into());
    }
    let mut frame_samples = Vec::new();
    for _ in 0..60 {
        rt.wheel_xy(640.0, 420.0, 0.0, -12.0);
        let start = Instant::now();
        let _ = rt.frame(1.0 / 60.0);
        frame_samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let mut sorted_frames = frame_samples;
    sorted_frames.sort_by(|a, b| a.total_cmp(b));
    println!(
        "[rain-sheet-bench] formula outlines (whole column A:A and 100,000-cell range A1:CV1011): median {:.2} ms, p95 {:.2} ms, worst {:.2} ms per scroll frame, {} overlay nodes",
        percentile(&sorted_frames, 0.5),
        percentile(&sorted_frames, 0.95),
        sorted_frames.last().copied().unwrap_or(0.0),
        outline_nodes,
    );
    // Formatting must not recalculate formulas: time bold on a whole column and a 100,000-cell range.
    let overview = tokio_rt
        .block_on(client.read_spreadsheet(&path))
        .map_err(|e| format!("bench overview: {e}"))?;
    let mut rev = overview.rev;
    let ranges = [
        (
            "bold whole column A",
            rain_core::FormatRange::Columns { from: 1, to: 1 },
        ),
        (
            "bold 100,000-cell range A1:CV1011",
            rain_core::FormatRange::Cells(
                rain_core::CellRange::parse_a1("A1:CV1011").map_err(|e| e.to_string())?,
            ),
        ),
    ];
    for (label, range) in ranges {
        let mut samples = Vec::new();
        for step in 0..4 {
            let bold = step % 2 == 0;
            let batch = rain_core::EditBatch {
                base_rev: rev,
                ops: vec![rain_core::EditOp::Format {
                    sheet: "Big".to_owned(),
                    range: range.clone(),
                    format: rain_core::CellFormat {
                        bold: Some(bold),
                        ..rain_core::CellFormat::default()
                    },
                    restore: None,
                }],
                allow_changed_results: false,
                own_revs: Vec::new(),
            };
            let start = Instant::now();
            let response = tokio_rt
                .block_on(client.edit_spreadsheet(&path, &batch))
                .map_err(|e| format!("bench {label}: {e}"))?;
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            if !response.calculated {
                return Err(format!(
                    "bench {label}: calculation problem {:?}",
                    response.calculation_problem
                ));
            }
            rev = response.rev;
            if step > 0 {
                samples.push(ms);
            }
        }
        let mut sorted = samples;
        sorted.sort_by(|a, b| a.total_cmp(b));
        println!(
            "[rain-sheet-bench] {label}: median {:.1} ms, worst {:.1} ms (3 server round trips after warmup)",
            percentile(&sorted, 0.5),
            sorted.last().copied().unwrap_or(0.0)
        );
    }
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    let server = rt.state.connection.embedded_server.take();
    drop(rt);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
    Ok(())
}
