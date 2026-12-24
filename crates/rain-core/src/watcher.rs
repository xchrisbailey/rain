//! Debounced filesystem watcher (`notify` v9 + macOS FSEvents) filtering internal noise.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::domain::{PagePath, SpreadsheetPath};
use crate::vault::{SelfWriteCache, VaultError};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(100);
const POLL_SLICE: Duration = Duration::from_millis(25);

/// Events emitted by [`VaultWatcher`] after debouncing and noise filtering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultWatchEvent {
    /// One or more `.md` pages changed, were created, or were deleted externally.
    PagesChanged(Vec<PagePath>),
    /// One or more `.sheet` Spreadsheets changed, were created, or were deleted externally.
    SpreadsheetsChanged(Vec<SpreadsheetPath>),
    /// Watcher requested a full incremental rescan (for example after a rescan flag).
    FullRescan,
}

/// Active FSEvents watcher bound to a vault root directory.
///
/// Dropping this handle stops watching and shuts down the debounce thread.
pub struct VaultWatcher {
    _watcher: RecommendedWatcher,
    raw_tx: Option<mpsc::Sender<RawWatchMsg>>,
    debounce_thread: Option<JoinHandle<()>>,
}

enum RawWatchMsg {
    Paths(Vec<PathBuf>),
    FullRescan,
    Stop,
}

impl VaultWatcher {
    /// Starts watching `vault_root` recursively with zero FSEvents latency and a 100 ms debounce.
    pub fn start(
        vault_root: PathBuf,
        self_writes: Arc<Mutex<SelfWriteCache>>,
    ) -> Result<(Self, mpsc::Receiver<VaultWatchEvent>), VaultError> {
        let canonical_root = fs::canonicalize(&vault_root).unwrap_or(vault_root);
        let (raw_tx, raw_rx) = mpsc::channel::<RawWatchMsg>();
        let (out_tx, out_rx) = mpsc::channel::<VaultWatchEvent>();

        let cb_tx = raw_tx.clone();
        let config = Config::default().with_fsevent_latency(Duration::ZERO);
        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| match res {
                Ok(ev) => {
                    if ev.need_rescan() {
                        let _ = cb_tx.send(RawWatchMsg::FullRescan);
                    } else if !ev.paths.is_empty() {
                        let _ = cb_tx.send(RawWatchMsg::Paths(ev.paths));
                    }
                }
                Err(_) => {
                    let _ = cb_tx.send(RawWatchMsg::FullRescan);
                }
            },
            config,
        )
        .map_err(|e| std::io::Error::other(e.to_string()))?;

        watcher
            .watch(&canonical_root, RecursiveMode::Recursive)
            .map_err(|e| std::io::Error::other(e.to_string()))?;

        let root_for_thread = canonical_root;
        let debounce_thread = thread::Builder::new()
            .name("rain-vault-watcher".to_owned())
            .spawn(move || run_debounce_loop(raw_rx, out_tx, root_for_thread, self_writes))?;

        Ok((
            Self {
                _watcher: watcher,
                raw_tx: Some(raw_tx),
                debounce_thread: Some(debounce_thread),
            },
            out_rx,
        ))
    }
}

impl Drop for VaultWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.raw_tx.take() {
            let _ = tx.send(RawWatchMsg::Stop);
        }
        if let Some(handle) = self.debounce_thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_debounce_loop(
    raw_rx: mpsc::Receiver<RawWatchMsg>,
    out_tx: mpsc::Sender<VaultWatchEvent>,
    vault_root: PathBuf,
    self_writes: Arc<Mutex<SelfWriteCache>>,
) {
    let mut pending_paths: BTreeSet<PagePath> = BTreeSet::new();
    let mut pending_sheets: BTreeSet<SpreadsheetPath> = BTreeSet::new();
    let mut pending_rescan = false;
    let mut deadline: Option<Instant> = None;

    loop {
        let timeout = match deadline {
            Some(dl) => dl.saturating_duration_since(Instant::now()),
            None => POLL_SLICE,
        };

        match raw_rx.recv_timeout(timeout) {
            Ok(RawWatchMsg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(RawWatchMsg::FullRescan) => {
                pending_rescan = true;
                deadline = Some(Instant::now() + DEBOUNCE_WINDOW);
            }
            Ok(RawWatchMsg::Paths(paths)) => {
                let mut added = false;
                for raw in paths {
                    if let Some(page_path) = filter_to_page_path(&vault_root, &raw) {
                        pending_paths.insert(page_path);
                        added = true;
                    } else if let Some(sheet_path) = filter_to_spreadsheet_path(&vault_root, &raw) {
                        pending_sheets.insert(sheet_path);
                        added = true;
                    }
                }
                if added {
                    deadline = Some(Instant::now() + DEBOUNCE_WINDOW);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            deadline = None;
            if pending_rescan {
                pending_rescan = false;
                pending_paths.clear();
                pending_sheets.clear();
                if out_tx.send(VaultWatchEvent::FullRescan).is_err() {
                    break;
                }
                continue;
            }

            if !pending_paths.is_empty() {
                let drained: Vec<PagePath> = std::mem::take(&mut pending_paths)
                    .into_iter()
                    .filter(|p| {
                        let is_self = self_writes
                            .lock()
                            .map(|mut cache| cache.matches_file(&vault_root, p))
                            .unwrap_or(false);
                        !is_self
                    })
                    .collect();

                if !drained.is_empty()
                    && out_tx.send(VaultWatchEvent::PagesChanged(drained)).is_err()
                {
                    break;
                }
            }

            if !pending_sheets.is_empty() {
                let drained: Vec<SpreadsheetPath> = std::mem::take(&mut pending_sheets)
                    .into_iter()
                    .filter(|p| {
                        let is_self = self_writes
                            .lock()
                            .map(|mut cache| cache.matches_spreadsheet_file(&vault_root, p))
                            .unwrap_or(false);
                        !is_self
                    })
                    .collect();

                if !drained.is_empty()
                    && out_tx
                        .send(VaultWatchEvent::SpreadsheetsChanged(drained))
                        .is_err()
                {
                    break;
                }
            }
        }
    }
}

fn relative_components(vault_root: &Path, raw: &Path) -> Option<String> {
    let normalized = canonicalize_best_effort(raw);
    let rel = normalized
        .strip_prefix(vault_root)
        .or_else(|_| raw.strip_prefix(vault_root))
        .ok()?;

    let mut components = Vec::new();
    for comp in rel.components() {
        let s = comp.as_os_str().to_string_lossy();
        if s.eq_ignore_ascii_case(".rain") || s == ".git" || s.starts_with(".rain-tmp-") {
            return None;
        }
        components.push(s.into_owned());
    }
    Some(components.join("/"))
}

fn filter_to_page_path(vault_root: &Path, raw: &Path) -> Option<PagePath> {
    let joined = relative_components(vault_root, raw)?;
    if !joined.ends_with(".md") {
        return None;
    }
    PagePath::new(joined).ok()
}

fn filter_to_spreadsheet_path(vault_root: &Path, raw: &Path) -> Option<SpreadsheetPath> {
    let joined = relative_components(vault_root, raw)?;
    if !joined.ends_with(".sheet") {
        return None;
    }
    SpreadsheetPath::new(joined).ok()
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}
