//! Authoritative HTTP REST, WebSocket, Streamable HTTP MCP, and Tailscale pairing server for Rain.
#![recursion_limit = "256"]

pub mod auth;
pub mod calendar;
pub mod clip;
pub mod mcp;
pub mod pairing;
pub mod protocol;
mod routes;
mod spreadsheet_ops;

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use axum::routing::{delete, get, post, put};
use rain_core::sheet_index::{SpreadsheetIndexHold, SpreadsheetIndexer};
use rain_core::{Vault, VaultError, VaultEvent, VaultWatchEvent, VaultWatcher};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::auth::{DeviceStore, load_or_create_local_token, sha256_hex, write_secret_atomic};
use crate::calendar::{CalendarManager, CalendarProvider, default_provider};
use crate::pairing::PairingStore;
use crate::protocol::ServerDiscoveryInfo;

/// Optional fault-injection flags used strictly by `rain-tear` planted-bug verification.
#[derive(Clone, Copy, Debug, Default)]
pub struct FaultInjection {
    /// When `true`, skips optimistic `base_rev` checking on page updates/appends/renames/toggles.
    pub skip_rev_check: bool,
    /// When `true`, allows a single-use pairing code to be claimed more than once.
    pub reuse_pairing_code: bool,
    /// When `true`, disables incoming wikilink rewriting during `POST /v1/folders/{*path}/rename`.
    pub skip_folder_link_rewrite: bool,
    /// When true, ignores Spreadsheet base_rev conflicts.
    pub skip_spreadsheet_conflict: bool,
    /// When true, ignores external .sheet watcher resyncs.
    pub skip_spreadsheet_outside_resync: bool,
    /// When true, clears conditional formatting rules on structural Spreadsheet edits.
    pub drop_spreadsheet_condfmt_on_structure: bool,
}

/// Configuration for launching a [`RainServer`].
#[derive(Clone)]
pub struct ServerConfig {
    /// Vault directory path.
    pub vault_path: PathBuf,
    /// Address to bind (`127.0.0.1:7426` default, `127.0.0.1:0` for ephemeral).
    pub bind_addr: SocketAddr,
    /// Seed starter pages when opening a brand-new empty vault.
    pub seed_if_empty: bool,
    /// Optional explicit hostname/IP advertised in pairing URIs.
    pub advertise_host: Option<String>,
    /// Lifetime for newly minted single-use pairing codes (default 120 s).
    pub pairing_ttl: Duration,
    /// Whether to start the FSEvents watcher for external `.md` edits.
    pub enable_watcher: bool,
    /// Whether to enable macOS EventKit calendar syncing (defaults `false` to avoid TCC dialogs in tests).
    pub enable_calendar: bool,
    /// Optional injected calendar provider (overrides the platform default, used by tests).
    pub calendar_provider: Option<Arc<dyn CalendarProvider>>,
    /// Per-minute rate limit for `POST /v1/pair/claim`.
    pub claim_rate_limit_per_min: usize,
    /// Time limit for one Spreadsheet calculation (default 10 s).
    pub spreadsheet_calculation_timeout: Duration,
    /// IANA time zone for `NOW`/`TODAY`; `None` detects the server's own zone.
    pub spreadsheet_timezone: Option<String>,
    /// Optional fault-injection hooks (disabled by default).
    pub fault_injection: FaultInjection,
    /// Optional hook that lets tests pause background Spreadsheet indexing.
    pub spreadsheet_index_hold: Option<SpreadsheetIndexHold>,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("vault_path", &self.vault_path)
            .field("bind_addr", &self.bind_addr)
            .field("seed_if_empty", &self.seed_if_empty)
            .field("advertise_host", &self.advertise_host)
            .field("pairing_ttl", &self.pairing_ttl)
            .field("enable_watcher", &self.enable_watcher)
            .field("enable_calendar", &self.enable_calendar)
            .field("has_calendar_provider", &self.calendar_provider.is_some())
            .field("claim_rate_limit_per_min", &self.claim_rate_limit_per_min)
            .field(
                "spreadsheet_calculation_timeout",
                &self.spreadsheet_calculation_timeout,
            )
            .field("spreadsheet_timezone", &self.spreadsheet_timezone)
            .field("fault_injection", &self.fault_injection)
            .field("spreadsheet_index_hold", &self.spreadsheet_index_hold)
            .finish()
    }
}

impl ServerConfig {
    /// Creates a standard local configuration for `vault_path`.
    #[must_use]
    pub fn new(vault_path: PathBuf) -> Self {
        Self {
            vault_path,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7426),
            seed_if_empty: false,
            advertise_host: None,
            pairing_ttl: Duration::from_secs(120),
            enable_watcher: true,
            enable_calendar: false,
            calendar_provider: None,
            claim_rate_limit_per_min: 60,
            spreadsheet_calculation_timeout: Duration::from_secs(10),
            spreadsheet_timezone: None,
            fault_injection: FaultInjection::default(),
            spreadsheet_index_hold: None,
        }
    }
}

/// Errors produced while starting or running [`RainServer`].
#[derive(Debug, Error)]
pub enum ServerError {
    /// Underlying vault error.
    #[error(transparent)]
    Vault(#[from] VaultError),
    /// Filesystem or networking I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Internal server error.
    #[error("{0}")]
    Internal(String),
}

pub(crate) struct AppState {
    pub(crate) vault: Mutex<Vault>,
    pub(crate) events_tx: broadcast::Sender<VaultEvent>,
    pub(crate) spreadsheet_indexer: Arc<SpreadsheetIndexer>,
    pub(crate) local_token_sha256: String,
    pub(crate) devices: Mutex<DeviceStore>,
    pub(crate) pairing: Mutex<PairingStore>,
    pub(crate) calendar: CalendarManager,
    pub(crate) bind_addr: SocketAddr,
    pub(crate) advertise_host: Option<String>,
    pub(crate) pairing_ttl: Duration,
    pub(crate) fault_injection: FaultInjection,
}

/// Longest shutdown waits for Spreadsheet indexing; only parsing one huge file gets near it.
const INDEXER_STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Handle to a running [`RainServer`] instance.
pub struct ServerHandle {
    addr: SocketAddr,
    base_url: String,
    local_token: String,
    vault_path: PathBuf,
    discovery_path: PathBuf,
    events_tx: broadcast::Sender<VaultEvent>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<JoinHandle<()>>,
    watcher_task: Option<JoinHandle<()>>,
    calendar_task: Option<JoinHandle<()>>,
    spreadsheet_indexer: Arc<SpreadsheetIndexer>,
    _watcher: Option<VaultWatcher>,
}

impl ServerHandle {
    /// Returns the actual bound socket address.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the HTTP base URL (`http://<ip>:<port>`).
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns the loopback bearer token stored in `.rain/local.token`.
    #[must_use]
    pub fn local_token(&self) -> &str {
        &self.local_token
    }

    /// Returns the vault directory path.
    #[must_use]
    pub fn vault_path(&self) -> &PathBuf {
        &self.vault_path
    }

    /// Subscribes directly to in-process live [`VaultEvent`] notifications.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<VaultEvent> {
        self.events_tx.subscribe()
    }

    /// Gracefully stops the server, watcher, and cleans up `.rain/server.json`.
    pub async fn shutdown(mut self) {
        self.cleanup_discovery();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self._watcher.take();
        if let Some(task) = self.watcher_task.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = self.calendar_task.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = self.server_task.take() {
            let _ = task.await;
        }
        // The next server on this vault must not meet this one's indexer in the database.
        let indexer = Arc::clone(&self.spreadsheet_indexer);
        let _ = tokio::task::spawn_blocking(move || indexer.stop(INDEXER_STOP_TIMEOUT)).await;
    }

    fn cleanup_discovery(&self) {
        if let Ok(raw) = fs::read_to_string(&self.discovery_path)
            && let Ok(info) = serde_json::from_str::<ServerDiscoveryInfo>(&raw)
            && info.pid == std::process::id()
            && info.bind_addr == self.addr.to_string()
        {
            let _ = fs::remove_file(&self.discovery_path);
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.cleanup_discovery();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Authoritative Rain server owning a single [`Vault`].
pub struct RainServer;

impl RainServer {
    /// Starts the server on `config.bind_addr` and returns a [`ServerHandle`].
    pub async fn start(config: ServerConfig) -> Result<ServerHandle, ServerError> {
        let mut vault = if config.seed_if_empty {
            Vault::open_or_seed_deferred_spreadsheets(&config.vault_path)?
        } else {
            Vault::open_deferred_spreadsheets(&config.vault_path)?
        };
        vault.set_spreadsheet_calculation_timeout(config.spreadsheet_calculation_timeout);
        vault.set_fault_skip_spreadsheet_conflict(config.fault_injection.skip_spreadsheet_conflict);
        vault.set_fault_drop_spreadsheet_condfmt_on_structure(
            config.fault_injection.drop_spreadsheet_condfmt_on_structure,
        );
        if let Some(timezone) = &config.spreadsheet_timezone {
            vault.set_spreadsheet_timezone(timezone);
        }
        let spreadsheet_indexer =
            Arc::new(vault.start_spreadsheet_indexer(config.spreadsheet_index_hold)?);
        let vault_path = vault.root().to_path_buf();
        let self_writes = vault.self_write_cache();

        let local_token = load_or_create_local_token(&vault_path)?;
        let local_token_sha256 = sha256_hex(&local_token);
        let devices = DeviceStore::load(vault_path.join(".rain").join("devices.json"))?;

        let listener = TcpListener::bind(config.bind_addr).await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        let (events_tx, _) = broadcast::channel::<VaultEvent>(256);

        let discovery_path = vault_path.join(".rain").join("server.json");
        let discovery = ServerDiscoveryInfo {
            url: base_url.clone(),
            pid: std::process::id(),
            bind_addr: addr.to_string(),
        };
        let discovery_json = serde_json::to_vec_pretty(&discovery)?;
        let _ = write_secret_atomic(&discovery_path, &discovery_json);

        let cal_provider = config
            .calendar_provider
            .unwrap_or_else(|| default_provider(config.enable_calendar));
        let calendar = CalendarManager::new(cal_provider);

        let state = Arc::new(AppState {
            vault: Mutex::new(vault),
            events_tx: events_tx.clone(),
            spreadsheet_indexer: Arc::clone(&spreadsheet_indexer),
            local_token_sha256,
            devices: Mutex::new(devices),
            pairing: Mutex::new(PairingStore::new(config.claim_rate_limit_per_min)),
            calendar,
            bind_addr: addr,
            advertise_host: config.advertise_host,
            pairing_ttl: config.pairing_ttl,
            fault_injection: config.fault_injection,
        });

        let calendar_task = if config.enable_calendar {
            let st = Arc::clone(&state);
            Some(tokio::spawn(async move {
                // Check permission without prompting on boot; sync automatically when authorized.
                let status = st.calendar.refresh_permission().await;
                if status.permission == rain_core::CalendarPermission::Authorized {
                    let _ = st.calendar.sync_now(&st.vault, &st.events_tx).await;
                }
                let mut interval = tokio::time::interval(Duration::from_secs(300));
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let status = st.calendar.refresh_permission().await;
                    if status.permission == rain_core::CalendarPermission::Authorized {
                        let _ = st.calendar.sync_now(&st.vault, &st.events_tx).await;
                    }
                }
            }))
        } else {
            None
        };

        let (watcher, watcher_task) = if config.enable_watcher {
            let (w, std_rx) = VaultWatcher::start(vault_path.clone(), self_writes)?;
            let (tok_tx, mut tok_rx) = mpsc::unbounded_channel::<VaultWatchEvent>();
            std::thread::Builder::new()
                .name("rain-watcher-bridge".to_owned())
                .spawn(move || {
                    while let Ok(ev) = std_rx.recv() {
                        if tok_tx.send(ev).is_err() {
                            break;
                        }
                    }
                })?;

            let st = Arc::clone(&state);
            let task = tokio::spawn(async move {
                while let Some(ev) = tok_rx.recv().await {
                    let emitted = {
                        let mut vault = st.vault.lock().await;
                        match ev {
                            VaultWatchEvent::PagesChanged(paths) => {
                                vault.resync_paths(&paths).unwrap_or_default()
                            }
                            VaultWatchEvent::SpreadsheetsChanged(paths) => {
                                if st.fault_injection.skip_spreadsheet_outside_resync {
                                    Vec::new()
                                } else {
                                    vault.resync_spreadsheets(&paths).unwrap_or_default()
                                }
                            }
                            VaultWatchEvent::FullRescan => {
                                let _ = vault.resync_all();
                                let mut events =
                                    if st.fault_injection.skip_spreadsheet_outside_resync {
                                        Vec::new()
                                    } else {
                                        vault.resync_all_spreadsheets().unwrap_or_default()
                                    };
                                events.push(VaultEvent::VaultRescanned);
                                events
                            }
                        }
                    };
                    for vault_ev in &emitted {
                        match vault_ev {
                            VaultEvent::SpreadsheetCreated { path, .. }
                            | VaultEvent::SpreadsheetUpdated { path, .. } => {
                                st.spreadsheet_indexer.schedule_full(path.clone());
                            }
                            _ => {}
                        }
                        let _ = st.events_tx.send(vault_ev.clone());
                    }
                }
            });
            (Some(w), Some(task))
        } else {
            (None, None)
        };

        let protected = Router::new()
            .route("/v1/vault", get(routes::vault_info))
            .route(
                "/v1/pages",
                get(routes::list_pages).post(routes::create_page),
            )
            .route(
                "/v1/pages/{*path}",
                get(routes::get_page)
                    .put(routes::update_page)
                    .delete(routes::delete_page)
                    .post(routes::post_page_action)
                    .patch(routes::patch_page_property),
            )
            .route(
                "/v1/spreadsheets",
                get(routes::list_spreadsheets).post(routes::create_spreadsheet),
            )
            .route(
                "/v1/spreadsheets/{*path}",
                get(routes::get_spreadsheet)
                    .post(routes::post_spreadsheet_action)
                    .delete(routes::delete_spreadsheet),
            )
            .route(
                "/v1/folders",
                get(routes::list_folders).post(routes::create_folder),
            )
            .route(
                "/v1/folders/{*path}",
                put(routes::update_folder_meta)
                    .delete(routes::delete_folder)
                    .post(routes::post_folder_action),
            )
            .route(
                "/v1/trash",
                get(routes::list_trash).delete(routes::empty_trash),
            )
            .route("/v1/trash/{id}", delete(routes::delete_trash_item))
            .route("/v1/trash/{id}/restore", post(routes::restore_trash_item))
            .route("/v1/tags", get(routes::list_tags))
            .route("/v1/activity", get(routes::get_activity))
            .route("/v1/graph", get(routes::graph))
            .route("/v1/todos", get(routes::list_todos).post(routes::add_todo))
            .route("/v1/todos/toggle", post(routes::toggle_todo))
            .route("/v1/search", get(routes::search))
            .route("/v1/query", post(routes::query_pages))
            .route(
                "/v1/views",
                get(routes::list_views).put(routes::upsert_view),
            )
            .route("/v1/views/{id}", delete(routes::delete_view))
            .route("/v1/backlinks/{*path}", get(routes::backlinks))
            .route(
                "/v1/attachments",
                get(routes::list_attachments)
                    .post(routes::upload_attachment)
                    .layer(DefaultBodyLimit::max(rain_core::MAX_ATTACHMENT_BYTES)),
            )
            .route("/v1/attachments/{*path}", get(routes::get_attachment))
            .route("/v1/calendar/status", get(routes::calendar_status))
            .route("/v1/calendar/sources", get(routes::calendar_sources))
            .route(
                "/v1/calendar/preferences",
                put(routes::update_calendar_preferences),
            )
            .route(
                "/v1/calendar/request-access",
                post(routes::request_calendar_access),
            )
            .route("/v1/calendar/sync", post(routes::sync_calendar))
            .route("/v1/calendar/events", get(routes::list_calendar_events))
            .route("/v1/calendar/event-note", post(routes::create_event_note))
            .route("/v1/daily", post(routes::open_daily_note))
            .route(
                "/v1/daily/preferences",
                get(routes::daily_preferences).put(routes::update_daily_preferences),
            )
            .route("/v1/templates", get(routes::list_templates))
            .route(
                "/v1/templates/preferences",
                put(routes::update_template_preferences),
            )
            .route("/v1/templates/apply", post(routes::apply_template))
            .route("/v1/clip", post(routes::clip_url))
            .route(
                "/v1/import-markdown/plan",
                post(routes::plan_markdown_import),
            )
            .route(
                "/v1/import-markdown/execute",
                post(routes::execute_markdown_import),
            )
            .route("/v1/git/status", get(routes::git_status))
            .route("/v1/git/init", post(routes::git_init))
            .route("/v1/git/commit", post(routes::git_commit))
            .route("/v1/git/sync", post(routes::git_sync))
            .route("/v1/events", get(routes::ws_events))
            .route("/v1/pair/start", post(routes::pair_start))
            .route("/v1/devices", get(routes::list_devices))
            .route("/v1/devices/{id}", delete(routes::revoke_device))
            .route("/mcp", post(routes::mcp_http))
            .layer(from_fn_with_state(Arc::clone(&state), routes::require_auth));

        let app = Router::new()
            .route("/v1/health", get(routes::health))
            .route("/v1/pair/claim", post(routes::pair_claim))
            .merge(protected)
            .layer(DefaultBodyLimit::max(rain_core::MAX_EDIT_BODY_BYTES))
            .with_state(state);

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Ok(ServerHandle {
            addr,
            base_url,
            local_token,
            vault_path,
            discovery_path,
            events_tx,
            shutdown_tx: Some(shutdown_tx),
            server_task: Some(server_task),
            watcher_task,
            calendar_task,
            spreadsheet_indexer,
            _watcher: watcher,
        })
    }
}
