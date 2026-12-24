//! Release-mode measurement of app frames during a 100,000-cell workbook import (`--import-bench`).

use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::RainClient;
use rain_core::{AppSettings, ConnectionMode, ExportFormat, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env};
use tempfile::TempDir;
use tokio::runtime::Builder;

use crate::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};

const WINDOW: (f32, f32) = (1280.0, 820.0);
const DT: f64 = 1.0 / 60.0;
const ROWS: usize = 1_000;
const COLS: usize = 100;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn start_server(
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    vault: &std::path::Path,
) -> Result<RainServerHandle, String> {
    let mut cfg = ServerConfig::new(vault.to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = false;
    cfg.enable_watcher = false;
    cfg.enable_calendar = false;
    let handle = tokio_rt
        .block_on(RainServer::start(cfg))
        .map_err(|e| format!("start server: {e}"))?;
    Ok(RainServerHandle {
        url: handle.base_url().to_owned(),
        token: handle.local_token().to_owned(),
        handle,
    })
}

struct RainServerHandle {
    url: String,
    token: String,
    handle: rain_server::ServerHandle,
}

impl RainServerHandle {
    fn shutdown(self, tokio_rt: &Arc<tokio::runtime::Runtime>) {
        tokio_rt.block_on(self.handle.shutdown());
    }
}

fn write_big_sheet(vault: &std::path::Path) -> Result<(), String> {
    let mut text = String::with_capacity(ROWS * COLS * 8);
    text.push_str("# rain-spreadsheet 1\n\n@sheet Big\n@rows 1\n");
    for row in 0..ROWS {
        for col in 0..COLS {
            if col > 0 {
                text.push('\t');
            }
            if row == 0 {
                let _ = write!(text, "Col{}", col + 1);
            } else if (row + col) % 10 == 0 {
                let _ = write!(text, "=A{}+{}", row, col);
            } else {
                let _ = write!(text, "{}", row * 1000 + col);
            }
        }
        text.push('\n');
    }
    fs::write(vault.join("Big.sheet"), text).map_err(|e| format!("write Big.sheet: {e}"))
}

/// Runs the 100,000-cell import measurement and prints frame times and import time.
pub fn run_import_bench() -> Result<(), String> {
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime: {e}"))?,
    );

    // Build a real 100,000-cell .xlsx workbook through Rain's own exporter.
    let generator = TempDir::new().map_err(|e| format!("gen temp: {e}"))?;
    write_big_sheet(generator.path())?;
    let gen_server = start_server(&tokio_rt, generator.path())?;
    let gen_client = RainClient::new(&gen_server.url, &gen_server.token);
    let big_path = SpreadsheetPath::new("Big.sheet").map_err(|e| e.to_string())?;
    let exported = tokio_rt
        .block_on(gen_client.export_spreadsheet(&big_path, ExportFormat::Xlsx, None))
        .map_err(|e| format!("generate xlsx: {e}"))?;
    let source_dir = TempDir::new().map_err(|e| format!("source temp: {e}"))?;
    let source = source_dir.path().join("bench-100k.xlsx");
    fs::write(&source, &exported.bytes).map_err(|e| format!("write source xlsx: {e}"))?;
    let source_bytes = exported.bytes.len();
    gen_server.shutdown(&tokio_rt);
    drop(generator);

    // Fresh vault and real server for the measured app import.
    let app_vault = TempDir::new().map_err(|e| format!("vault temp: {e}"))?;
    let server = start_server(&tokio_rt, app_vault.path())?;
    let client = RainClient::new(&server.url, &server.token);
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: server.url.clone(),
        ws_connected: false,
        embedded_server: None,
    };
    let app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client,
        conn,
        AppSettings::default(),
        app_vault.path().join(".rain/settings.json"),
    )
    .map_err(|e| format!("app state: {e}"))?;
    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime(WINDOW, Env::new(true, 2.0));
    for _ in 0..8 {
        rt.frame(DT);
    }
    let baseline_overflows = rt.overflow_warnings().len();

    let mut planning_frames: Vec<f64> = Vec::new();
    let mut save_frames: Vec<f64> = Vec::new();
    let mut total_frames: Vec<f64> = Vec::new();
    let mut log: Vec<(f64, &'static str, usize, String)> = Vec::new();
    let frame = |rt: &mut rune::Runtime<RainApp>,
                 samples: &mut Vec<f64>,
                 all: &mut Vec<f64>,
                 log: &mut Vec<(f64, &'static str, usize, String)>,
                 stage: &'static str| {
        let index = all.len() + 1;
        let t0 = Instant::now();
        rt.frame(DT);
        let elapsed = t0.elapsed();
        let ms = elapsed.as_secs_f64() * 1000.0;
        samples.push(ms);
        all.push(ms);
        let state = format!(
            "{:?} ov={} cells={} saving={}",
            rt.state.active_view,
            rt.state.spreadsheet.overview.is_some(),
            rt.state.spreadsheet.cells.len(),
            rt.state.import_modal().is_some_and(|modal| modal.saving)
        );
        log.push((ms, stage, index, state));
        let target = t0 + Duration::from_secs_f64(DT);
        if let Some(wait) = target.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    };

    let total_start = Instant::now();
    let update_start = Instant::now();
    rt.update(|app, _tx| app.begin_import_path(source.clone(), None));
    let update_ms = update_start.elapsed().as_secs_f64() * 1000.0;
    if !rt.state.import_modal().is_some_and(|modal| modal.planning) {
        return Err("import did not enter the planning state immediately".to_owned());
    }
    let mut saw_progress = false;
    let plan_start = Instant::now();
    loop {
        frame(
            &mut rt,
            &mut planning_frames,
            &mut total_frames,
            &mut log,
            "planning",
        );
        if !saw_progress
            && rt
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("import-progress-bar"))
        {
            saw_progress = true;
        }
        if rt
            .state
            .import_modal()
            .is_some_and(|modal| modal.report_ready())
        {
            break;
        }
        if let Some(message) = rt.state.file_message_modal() {
            return Err(format!("import refused in bench: {message:?}"));
        }
        if plan_start.elapsed() > Duration::from_secs(120) {
            return Err("import planning timed out".to_owned());
        }
    }
    let plan_ms = plan_start.elapsed().as_secs_f64() * 1000.0;
    if !saw_progress {
        return Err("progress sign was not shown while planning".to_owned());
    }
    let summary = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("import-summary"))
        .and_then(|e| e.text)
        .unwrap_or_default();

    // Save the imported Spreadsheet and wait for it to open.
    let save_start = Instant::now();
    rt.update(|app, _tx| app.confirm_import());
    loop {
        frame(
            &mut rt,
            &mut save_frames,
            &mut total_frames,
            &mut log,
            "save+open",
        );
        if rt.state.active_view == ActiveView::Spreadsheet
            && rt
                .state
                .spreadsheet
                .path
                .as_ref()
                .map(SpreadsheetPath::as_str)
                == Some("bench-100k.sheet")
            && rt.state.spreadsheet.overview.is_some()
            && rt
                .state
                .spreadsheet
                .cells
                .contains_key(&rain_core::CellRef::new(1, 1))
        {
            break;
        }
        if let Some(message) = rt.state.file_message_modal() {
            return Err(format!("import save failed in bench: {message:?}"));
        }
        if save_start.elapsed() > Duration::from_secs(120) {
            return Err("import save/open timed out".to_owned());
        }
    }
    let save_ms = save_start.elapsed().as_secs_f64() * 1000.0;
    let total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
    let overflows = rt.overflow_warnings().len();
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    drop(rt);
    server.shutdown(&tokio_rt);

    let slowest = log
        .iter()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .cloned()
        .unwrap_or((0.0, "none", 0, String::new()));
    planning_frames.sort_by(|a, b| a.total_cmp(b));
    save_frames.sort_by(|a, b| a.total_cmp(b));
    total_frames.sort_by(|a, b| a.total_cmp(b));
    let saved_meta = fs::metadata(app_vault.path().join("bench-100k.sheet"))
        .map_err(|e| format!("stat saved sheet: {e}"))?;
    println!(
        "[rain-import-bench] source: {source_bytes} bytes xlsx, {ROWS}x{COLS} = {} cells; imported .sheet {} bytes",
        ROWS * COLS,
        saved_meta.len()
    );
    println!(
        "[rain-import-bench] summary: {summary}; begin_import_path UI call {:.2} ms",
        update_ms
    );
    println!(
        "[rain-import-bench] planning {:.1} ms, save+open {:.1} ms, total import {:.1} ms (paced 60 Hz frames with 16.7 ms sleeps)",
        plan_ms, save_ms, total_ms
    );
    let print_stats = |label: &str, samples: &[f64]| {
        let median = percentile(samples, 0.5);
        let p95 = percentile(samples, 0.95);
        let worst = samples.last().copied().unwrap_or(0.0);
        println!(
            "[rain-import-bench] {label}: {} frames, median {:.2} ms, p95 {:.2} ms, max {:.2} ms",
            samples.len(),
            median,
            p95,
            worst
        );
    };
    print_stats("planning-phase frames", &planning_frames);
    print_stats("save+open frames", &save_frames);
    print_stats("all import frames", &total_frames);
    println!(
        "[rain-import-bench] slowest frame: {:.2} ms (#{}, {}): {}",
        slowest.0, slowest.2, slowest.1, slowest.3
    );
    for (ms, stage, index, state) in &log {
        if *ms > 10.0 {
            println!("[rain-import-bench]   frame #{index} ({stage}) {ms:.2} ms: {state}");
        }
    }
    println!(
        "[rain-import-bench] overflow warnings: baseline {baseline_overflows}, after import {overflows}; frames include UI build/layout only (headless Runtime::frame, no GPU draw/raster)"
    );
    if overflows > baseline_overflows {
        return Err(format!(
            "import introduced layout overflow warnings: {overflows}"
        ));
    }
    Ok(())
}
