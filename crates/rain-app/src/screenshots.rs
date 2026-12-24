//! Headless Spreadsheet screenshots for visual review in light and dark themes.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_client::RainClient;
use rain_core::{AppSettings, CellRef, ConnectionMode, SpreadsheetPath, ThemeMode, ThemePreset};
use rain_server::{RainServer, ServerConfig};
use rune::tooling::{HeadlessStepper, HeadlessStepperConfig};
use rune::{App, Env};
use tempfile::TempDir;
use tokio::runtime::Builder;

use crate::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use crate::ui::grid::GridSelection;

const SIZE: (f32, f32) = (1280.0, 820.0);

/// Captures Spreadsheet screenshots into `dir` (light and dark, open and damaged).
pub fn run_sheet_shots(dir: &str) -> Result<(), String> {
    let out = Path::new(dir);
    fs::create_dir_all(out).map_err(|e| format!("create screenshot dir: {e}"))?;
    for (mode, label) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        capture(
            out,
            mode,
            label,
            "Budget.sheet",
            "budget",
            |app| {
                app.spreadsheet.set_selection(GridSelection::single(1, 4));
            },
            |app| {
                app.active_view == ActiveView::Spreadsheet
                    && app.spreadsheet.active_sheet_name() == Some("Budget")
                    && app
                        .spreadsheet
                        .cells
                        .contains_key(&CellRef::parse_a1("A1").unwrap())
                    && app.spreadsheet.stats.is_some()
            },
        )
        .map_err(|e| format!("budget-{label}: {e}"))?;
        capture(
            out,
            mode,
            label,
            "Damaged.sheet",
            "damaged",
            |_| {},
            |app| {
                app.active_view == ActiveView::Spreadsheet
                    && app.spreadsheet.damaged_problem.is_some()
            },
        )
        .map_err(|e| format!("damaged-{label}: {e}"))?;
    }
    Ok(())
}

fn capture(
    out: &Path,
    mode: ThemeMode,
    label: &str,
    file: &str,
    name: &str,
    prepare: impl FnOnce(&mut RainApp),
    ready: impl Fn(&RainApp) -> bool,
) -> Result<(), String> {
    let tmp = TempDir::new().map_err(|e| format!("temp vault: {e}"))?;
    crate::smoke::write_spreadsheet_fixtures(tmp.path())?;
    let tokio_rt = Arc::new(
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime: {e}"))?,
    );
    let mut cfg = ServerConfig::new(tmp.path().to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = true;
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
    let settings = AppSettings {
        theme: mode,
        theme_preset: ThemePreset::Atelier,
        ..AppSettings::default()
    };
    let settings_path = tmp.path().join(".rain/settings.json");
    let app_state =
        RainApp::from_existing_client(Arc::clone(&tokio_rt), client, conn, settings, settings_path)
            .map_err(|e| format!("app: {e}"))?;
    let app = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar());
    let mut stepper: HeadlessStepper<RainApp> = app
        .headless_stepper(HeadlessStepperConfig {
            size: Some(SIZE),
            scale: 2.0,
            dark: matches!(mode, ThemeMode::Dark),
            ..HeadlessStepperConfig::default()
        })
        .map_err(|e| format!("headless stepper: {e}"))?;
    let _ = Env::new(matches!(mode, ThemeMode::Dark), 2.0);
    let path = SpreadsheetPath::new(file).map_err(|e| e.to_string())?;
    stepper.update(|app, _tx| app.open_spreadsheet(path));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
        if ready(stepper.state()) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {name}"));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if name == "budget" {
        stepper.update(|app, _tx| {
            prepare(app);
        });
        let stats_deadline = Instant::now() + Duration::from_secs(4);
        loop {
            stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
            if stepper.state().spreadsheet.stats.is_some() {
                break;
            }
            if Instant::now() >= stats_deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    for _ in 0..3 {
        stepper.step_frame().map_err(|e| format!("frame: {e}"))?;
    }
    let frame = stepper
        .read_rgba_buffer()
        .map_err(|e| format!("read pixels: {e}"))?;
    let png = rune::encode_png_rgba8(frame.width, frame.height, &frame.bytes)
        .map_err(|e| format!("encode png: {e}"))?;
    let path = out.join(format!("{name}-{label}.png"));
    fs::write(&path, png).map_err(|e| format!("write {}: {e}", path.display()))?;
    if let Some(task) = stepper.state_mut().ws_task.take() {
        task.abort();
    }
    let server = stepper.state_mut().connection.embedded_server.take();
    drop(stepper);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
    println!("wrote {}", path.display());
    Ok(())
}
