use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rain_app::app::{ActiveView, ConnectionInfo, RainApp, app_spec, app_titlebar};
use rain_app::spreadsheet_edit::{DateOrder, DecimalMark, SheetRegion};
use rain_client::RainClient;
use rain_core::{AppSettings, CellRange, CellRef, CellValue, ConnectionMode, SpreadsheetPath};
use rain_server::{RainServer, ServerConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Builder;

#[derive(Default)]
struct ProxyLog {
    edit_bodies: Vec<Vec<u8>>,
}

async fn slow_proxy(
    target: SocketAddr,
    delay: Duration,
    log: Arc<std::sync::Mutex<ProxyLog>>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while !stop.load(Ordering::Relaxed) {
            let Ok((client, _)) = listener.accept().await else {
                break;
            };
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let _ = handle_proxy_conn(client, target, delay, log).await;
            });
        }
    });
    Ok(addr)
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
    delay: Duration,
    log: Arc<std::sync::Mutex<ProxyLog>>,
) -> std::io::Result<()> {
    let (request, headers, upgrade) = read_request(&mut client).await?;
    let first_line = headers.lines().next().unwrap_or("");
    let is_edit = first_line.starts_with("POST ") && first_line.contains("/edit");
    if is_edit {
        let body_start = find_bytes(&request, b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(0);
        if let Ok(mut log) = log.lock() {
            log.edit_bodies.push(request[body_start..].to_vec());
        }
        tokio::time::sleep(delay).await;
    }
    let mut server = TcpStream::connect(target).await?;
    if upgrade {
        server.write_all(&request).await?;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                break pos + 4;
            }
            let n = server.read(&mut tmp).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "upgrade",
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let _ = header_end;
        client.write_all(&buf).await?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        return Ok(());
    }
    // Ask the server to close after one response so reading to EOF is exact.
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

fn pump_until(
    rt: &mut Runtime<RainApp>,
    label: &str,
    timeout: Duration,
    mut pred: impl FnMut(&RainApp) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
        });
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hundred_quick_edits_with_slow_server_save_in_order() {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Slow.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Grid\n@rows 1\nHeader\n",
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
    cfg.enable_watcher = true;
    let handle = tokio_rt.block_on(RainServer::start(cfg)).unwrap();
    let target: SocketAddr = handle
        .base_url()
        .strip_prefix("http://")
        .unwrap()
        .parse()
        .unwrap();
    let log = Arc::new(std::sync::Mutex::new(ProxyLog::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let proxy_addr = tokio_rt
        .block_on(slow_proxy(
            target,
            Duration::from_millis(20),
            Arc::clone(&log),
            Arc::clone(&stop),
        ))
        .unwrap();
    let proxy_url = format!("http://{proxy_addr}");
    let client = RainClient::new(&proxy_url, handle.local_token());
    let conn = ConnectionInfo {
        mode: ConnectionMode::Local,
        server_url: proxy_url,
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
    std::thread::sleep(Duration::from_millis(100));

    let path = SpreadsheetPath::new("Slow.sheet").unwrap();
    rt.update(|app, _tx| {
        app.sheet_region = SheetRegion::fixed(DateOrder::Mdy, DecimalMark::Dot);
        app.open_spreadsheet(path.clone());
    });
    pump_until(&mut rt, "Slow.sheet open", Duration::from_secs(4), |app| {
        app.active_view == ActiveView::Spreadsheet
            && app.spreadsheet.active_sheet_name() == Some("Grid")
            && app.spreadsheet.cell(0, 0).is_some()
    });

    rt.update(|app, _tx| {
        app.spreadsheet
            .set_selection(rain_app::ui::grid::GridSelection::single(1, 0));
    });
    rt.frame(1.0 / 60.0);

    let mut max_backlog = 0usize;
    for value in 0..100u32 {
        let text = value.to_string();
        let first = text.chars().next().unwrap().to_string();
        let rest = text[first.len()..].to_owned();
        rt.update(|app, tx| {
            let event = KeyEvent {
                key: Key::Text(first),
                mods: Mods::default(),
            };
            app.handle_sheet_key_preview(&event, tx);
            if !rest.is_empty() {
                app.spreadsheet.edit.buffer.replace_text(text.clone());
                app.handle_sheet_editor_changed_from(rain_app::spreadsheet_edit::EditOrigin::Cell);
            }
            let enter = KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            };
            app.handle_sheet_key_preview(&enter, tx);
        });
        let edit = &rt.state.spreadsheet.edit;
        let backlog = edit.queue.len()
            + usize::from(edit.in_flight.is_some())
            + usize::from(edit.failed_edit.is_some());
        max_backlog = max_backlog.max(backlog);
    }
    assert!(
        max_backlog >= 90,
        "typing should outrun the slow server, max backlog was {max_backlog}"
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        rt.update(|state, _tx| {
            state.drain_messages();
            state.pump_sheet_edits();
        });
        let edit = &rt.state.spreadsheet.edit;
        if edit.queue.is_empty()
            && edit.in_flight.is_none()
            && edit.failed_edit.is_none()
            && edit.conflicts.is_empty()
            && edit
                .overlays
                .get(&path)
                .is_none_or(|sheets| sheets.values().all(|cells| cells.is_empty()))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "all 100 edits did not save in time"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let range = CellRange::parse_a1("A2:A101").unwrap();
    let cells = tokio_rt
        .block_on(client.read_spreadsheet_cells(&path, Some("Grid"), Some(range), None, None))
        .unwrap();
    assert_eq!(cells.cells.len(), 100);
    for (index, cell) in cells.cells.iter().enumerate() {
        assert_eq!(cell.cell, CellRef::new(index as u32 + 2, 1));
        assert_eq!(cell.contents, CellValue::Number(index as f64));
    }
    let bodies = log.lock().unwrap().edit_bodies.clone();
    assert_eq!(bodies.len(), 100);
    let mut base_revs = Vec::new();
    for body in bodies {
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        base_revs.push(json["base_rev"].as_u64().expect("base_rev"));
    }
    assert!(
        base_revs.windows(2).all(|pair| pair[0] < pair[1]),
        "batches did not build on the previous revision: {base_revs:?}"
    );

    stop.store(true, Ordering::Relaxed);
    if let Some(task) = rt.state.ws_task.take() {
        task.abort();
    }
    let server = rt.state.connection.embedded_server.take();
    drop(rt);
    if let Some(server) = server {
        tokio_rt.block_on(server.shutdown());
    }
}
