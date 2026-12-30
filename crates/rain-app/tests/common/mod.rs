#![allow(dead_code)] // Each integration test crate uses a different subset.
//! Shared headless app test harness: temporary vault, ephemeral server and Rune runtime.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};
use rain_client::RainClient;
use rain_core::{AppSettings, ConnectionMode, FolderPath, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig, ServerHandle};
use rune::{App, Env, Runtime};
use tempfile::TempDir;
use tokio::runtime::Builder;

/// Options for one headless app test.
#[derive(Clone, Copy, Debug)]
pub struct TestOptions {
    pub size: (f32, f32),
    pub clipboard: bool,
    pub fixed_region: bool,
    pub seed_if_empty: bool,
    pub ws_connected: bool,
    pub remote: bool,
    pub embedded_server: bool,
    pub enable_calendar: bool,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            size: (1280.0, 820.0),
            clipboard: false,
            fixed_region: false,
            seed_if_empty: false,
            ws_connected: false,
            remote: false,
            embedded_server: true,
            enable_calendar: true,
        }
    }
}

/// Running app, server and temp vault.
pub struct TestApp {
    pub tmp: TempDir,
    pub tokio_rt: Arc<tokio::runtime::Runtime>,
    pub client: RainClient,
    pub rt: Runtime<RainApp>,
    /// Only read by tests that exercise clipboard editing.
    #[allow(dead_code)]
    pub clipboard: Option<rune::clipboard::MemoryClipboard>,
    /// Server handle when the app connection does not embed it.
    #[allow(dead_code)]
    pub server: Option<ServerHandle>,
}

/// The pieces of a started app, for tests that manage their own vault folder.
pub struct StartedApp {
    pub tokio_rt: Arc<tokio::runtime::Runtime>,
    pub client: RainClient,
    pub rt: Runtime<RainApp>,
    pub clipboard: Option<rune::clipboard::MemoryClipboard>,
    pub server: Option<ServerHandle>,
}

/// Starts an app against `vault`, writing files and creating folders first.
pub fn start_at(
    vault: &Path,
    files: &[(&str, &str)],
    folders: &[&str],
    settings: AppSettings,
    options: TestOptions,
) -> StartedApp {
    fs::create_dir_all(vault).unwrap();
    for (path, contents) in files {
        let abs = vault.join(path);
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
    let mut cfg = ServerConfig::new(vault.to_path_buf());
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.advertise_host = Some("127.0.0.1".into());
    cfg.seed_if_empty = options.seed_if_empty;
    cfg.enable_watcher = true;
    cfg.enable_calendar = options.enable_calendar;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let server_url = handle.base_url().to_owned();
    let client = RainClient::new(&server_url, handle.local_token());
    for folder in folders {
        let path = FolderPath::new(*folder).unwrap();
        tokio_rt
            .block_on(client.create_folder(&path, None, None))
            .unwrap();
    }
    let mut server = None;
    let embedded_server = if options.embedded_server {
        Some(handle)
    } else {
        server = Some(handle);
        None
    };
    let conn = ConnectionInfo {
        mode: if options.remote {
            ConnectionMode::Remote
        } else {
            ConnectionMode::Local
        },
        server_url,
        ws_connected: options.ws_connected,
        embedded_server,
    };
    let mut app_state = RainApp::from_existing_client(
        Arc::clone(&tokio_rt),
        client.clone(),
        conn,
        settings,
        vault.join(".rain/settings.json"),
    )
    .unwrap();
    app_state.suppress_external_open = true;
    let mut rt = App::new(app_spec(|| unreachable!("with_state supplies RainApp")))
        .with_state(app_state)
        .titlebar(app_titlebar())
        .headless_runtime(options.size, Env::new(true, 2.0));
    let clipboard = options.clipboard.then(|| {
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        clipboard
    });
    rt.frame(1.0 / 60.0);
    std::thread::sleep(Duration::from_millis(120));
    if options.fixed_region {
        rt.update(|app, _tx| {
            app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        });
    }
    StartedApp {
        tokio_rt,
        client,
        rt,
        clipboard,
        server,
    }
}

/// Starts an app with files written into a temporary vault.
pub fn start_app_with(files: &[(&str, &str)], options: TestOptions) -> TestApp {
    let tmp = TempDir::new().unwrap();
    let started = start_at(tmp.path(), files, &[], AppSettings::default(), options);
    TestApp {
        tmp,
        tokio_rt: started.tokio_rt,
        client: started.client,
        rt: started.rt,
        clipboard: started.clipboard,
        server: started.server,
    }
}

/// Stops the app WebSocket and embedded server.
pub fn stop_app(rt: Runtime<RainApp>, tokio_rt: &Arc<tokio::runtime::Runtime>) {
    stop_with(rt, tokio_rt, None);
}

/// Stops the app WebSocket and either the embedded or separately held server.
pub fn stop_with(
    mut rt: Runtime<RainApp>,
    tokio_rt: &Arc<tokio::runtime::Runtime>,
    mut server: Option<ServerHandle>,
) {
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    let embedded = rt.state.connection.embedded_server.take();
    drop(rt);
    let server = embedded.or_else(|| server.take());
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
}

/// Pumps frames and messages until `pred` holds or the timeout passes.
pub fn pump_until_with(
    rt: &mut Runtime<RainApp>,
    label: &str,
    timeout: Duration,
    mut pred: impl FnMut(&RainApp) -> bool,
) {
    let deadline = Instant::now() + timeout;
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
            "timed out waiting for {label}: path={:?} rev={:?} mode={:?} pending_load={} kept_input={} paste_wait={} notice={:?} failure={:?} conflicts={} failed={} queue={} inflight={}",
            rt.state.spreadsheet.path,
            rt.state.spreadsheet.rev,
            rt.state.spreadsheet.edit.mode,
            rt.state.spreadsheet.edit.pending_load.is_some(),
            rt.state.spreadsheet.edit.kept_input.len(),
            rt.state.spreadsheet.edit.kept_paste_wait.is_some(),
            rt.state.spreadsheet.edit.notice,
            rt.state.spreadsheet.edit.failure,
            rt.state.spreadsheet.edit.conflicts.len(),
            rt.state.spreadsheet.edit.failed_edits.len(),
            rt.state.spreadsheet.edit.queue.len(),
            rt.state.spreadsheet.edit.in_flight.is_some(),
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Opens a Spreadsheet and waits for its overview.
pub fn open_sheet(rt: &mut Runtime<RainApp>, path: &SpreadsheetPath) {
    let p = path.clone();
    rt.update(move |app, _tx| app.open_spreadsheet(p));
    pump_until_with(rt, "sheet open", Duration::from_secs(8), |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.path.as_ref() == Some(path)
            && app.spreadsheet.overview.is_some()
            && app.spreadsheet.active_sheet_name().is_some()
    });
    pump_until_with(rt, "visible cells loaded", Duration::from_secs(8), |app| {
        app.spreadsheet.visible_cells_loaded()
    });
    rt.frame(1.0 / 60.0);
}
