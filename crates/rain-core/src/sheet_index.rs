//! Background Spreadsheet indexing and displayed-result updates.
//!
//! Runs on its own thread and its own SQLite connection so parsing, calculating
//! and indexing large Spreadsheets never holds the vault lock or delays edits.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use sha2::{Digest as _, Sha256};

use crate::domain::SpreadsheetPath;
use crate::index::{
    IndexedDisplayUpdate, SpreadsheetFileStamp, VaultIndex, index_sheets_from_spreadsheet,
};
use crate::spreadsheet::{
    CalcDigest, ChangedRange, ChangedResult, IndexCalcMode, IndexCalcOutcome, SheetCellRef,
    Spreadsheet, SpreadsheetCalculations, SpreadsheetDisplaySnapshot, file_validator,
};
use crate::vault::VaultError;

/// Displayed-result work attached to a committed edit.
pub enum EditDisplayUpdate {
    /// Calculation failed; only stored contents are indexed.
    None,
    /// Small edits already calculated by the server response.
    Direct(Vec<ChangedResult>),
    /// Larger edits recalculate only these changed ranges off the reply path.
    Ranges(Vec<ChangedRange>),
}

enum IndexJob {
    Full(SpreadsheetPath),
    Edit {
        snapshot: SpreadsheetDisplaySnapshot,
        touched: Vec<SheetCellRef>,
        display: EditDisplayUpdate,
    },
    ApplyDisplays {
        path: SpreadsheetPath,
        digest: String,
        updates: Vec<IndexedDisplayUpdate>,
        mark_complete: bool,
        tracked: bool,
    },
    Stop,
}

struct Pending {
    count: Mutex<usize>,
    ready: Condvar,
}

impl Pending {
    fn new() -> Self {
        Self {
            count: Mutex::new(0),
            ready: Condvar::new(),
        }
    }

    fn inc(&self) {
        let mut count = self
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count += 1;
    }

    fn done(&self) {
        let mut count = self
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count = count.saturating_sub(1);
        self.ready.notify_all();
    }

    fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut count = self
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *count > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self
                .ready
                .wait_timeout(count, deadline.saturating_duration_since(now))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            count = guard;
        }
        true
    }
}

/// Background indexer for Spreadsheet stored contents and calculated results.
pub struct SpreadsheetIndexer {
    tx: Option<mpsc::Sender<IndexJob>>,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
    calculations: Arc<SpreadsheetCalculations>,
    thread: Option<JoinHandle<()>>,
}

impl SpreadsheetIndexer {
    /// Starts the indexer and queues any pending Spreadsheets.
    pub(crate) fn start(
        root: PathBuf,
        db_path: PathBuf,
        calculations: Arc<SpreadsheetCalculations>,
        pending_paths: Vec<SpreadsheetPath>,
    ) -> Result<Self, VaultError> {
        let db = VaultIndex::open_secondary(&db_path)?;
        let (tx, rx) = mpsc::channel::<IndexJob>();
        let pending = Arc::new(Pending::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let tx_worker = tx.clone();
        let pending_worker = Arc::clone(&pending);
        let cancel_worker = Arc::clone(&cancel);
        let calcs_worker = Arc::clone(&calculations);
        let has_large_pending = pending_paths.iter().any(|path| {
            std::fs::metadata(root.join(path.to_relative_path()))
                .map(|meta| meta.len() > 64 * 1024)
                .unwrap_or(false)
        });
        let handle = thread::Builder::new()
            .name("rain-sheet-index".to_owned())
            .spawn(move || {
                if has_large_pending {
                    // Yield briefly so interactive Page opens and edits right after
                    // startup are not starved by bulk indexing of large files.
                    thread::sleep(Duration::from_millis(400));
                }
                worker_loop(
                    db,
                    root,
                    rx,
                    tx_worker,
                    calcs_worker,
                    pending_worker,
                    cancel_worker,
                );
            })?;
        let indexer = Self {
            tx: Some(tx),
            pending,
            cancel,
            calculations,
            thread: Some(handle),
        };
        for path in pending_paths {
            indexer.schedule_full(path);
        }
        Ok(indexer)
    }

    /// Queues a full stored-content index plus a displayed-result calculation.
    pub fn schedule_full(&self, path: SpreadsheetPath) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.pending.inc();
        if tx.send(IndexJob::Full(path.clone())).is_err() {
            self.pending.done();
        }
    }

    /// Queues a displayed-result update for ranges changed by an edit.
    pub fn schedule_display_update(
        &self,
        snapshot: SpreadsheetDisplaySnapshot,
        ranges: Vec<ChangedRange>,
    ) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.pending.inc();
        let calculations = Arc::clone(&self.calculations);
        let tx = tx.clone();
        let cancel = Arc::clone(&self.cancel);
        let pending = Arc::clone(&self.pending);
        let _ = thread::Builder::new()
            .name("rain-sheet-index-calc".to_owned())
            .spawn(move || {
                if cancel.load(Ordering::SeqCst) {
                    pending.done();
                    return;
                }
                let outcome =
                    calculations.calculate_index_cells(&snapshot, &IndexCalcMode::Ranges(ranges));
                send_display_outcome(
                    &tx,
                    &pending,
                    &snapshot.path,
                    &snapshot.digest,
                    outcome,
                    false,
                    true,
                );
            });
    }

    /// Queues stored-content plus displayed-result indexing for one committed edit.
    ///
    /// The caller never waits for this; searches wait for pending work to settle.
    pub fn schedule_edit_update(
        &self,
        snapshot: SpreadsheetDisplaySnapshot,
        touched: Vec<SheetCellRef>,
        display: EditDisplayUpdate,
    ) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.pending.inc();
        if tx
            .send(IndexJob::Edit {
                snapshot,
                touched,
                display,
            })
            .is_err()
        {
            self.pending.done();
        }
    }

    /// Waits until queued stored indexing and displayed calculations are applied.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        self.pending.wait_idle(timeout)
    }
}

fn send_display_outcome(
    tx: &mpsc::Sender<IndexJob>,
    pending: &Pending,
    path: &SpreadsheetPath,
    digest: &CalcDigest,
    outcome: IndexCalcOutcome,
    mark_complete: bool,
    tracked: bool,
) {
    let (updates, mark) = match outcome {
        IndexCalcOutcome::Cells(updates) => (updates, mark_complete),
        IndexCalcOutcome::FileChanged => (Vec::new(), false),
        IndexCalcOutcome::Failed => (Vec::new(), mark_complete),
    };
    let digest_hex = hex_encode(digest);
    if tx
        .send(IndexJob::ApplyDisplays {
            path: path.clone(),
            digest: digest_hex,
            updates,
            mark_complete: mark,
            tracked,
        })
        .is_err()
        && tracked
    {
        pending.done();
    }
}

fn worker_loop(
    mut db: VaultIndex,
    root: PathBuf,
    rx: mpsc::Receiver<IndexJob>,
    tx: mpsc::Sender<IndexJob>,
    calculations: Arc<SpreadsheetCalculations>,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
) {
    while let Ok(job) = rx.recv() {
        if matches!(&job, IndexJob::Stop) {
            break;
        }
        if cancel.load(Ordering::SeqCst) {
            match job {
                IndexJob::Full(_) | IndexJob::Edit { .. } => pending.done(),
                IndexJob::ApplyDisplays { tracked: true, .. } => pending.done(),
                IndexJob::ApplyDisplays { tracked: false, .. } | IndexJob::Stop => {}
            }
            continue;
        }
        match job {
            IndexJob::Stop => break,
            IndexJob::Edit {
                snapshot,
                touched,
                display,
            } => {
                handle_edit_job(
                    &mut db,
                    &root,
                    tx.clone(),
                    Arc::clone(&calculations),
                    Arc::clone(&pending),
                    Arc::clone(&cancel),
                    snapshot,
                    touched,
                    display,
                );
            }
            IndexJob::ApplyDisplays {
                path,
                digest,
                updates,
                mark_complete,
                tracked,
            } => {
                let _ =
                    db.apply_spreadsheet_displayed_updates(&path, &digest, &updates, mark_complete);
                if tracked {
                    pending.done();
                }
            }
            IndexJob::Full(path) => {
                let outcome = index_stored_full(&mut db, &root, &path);
                match outcome {
                    Ok(StoredOutcome::Ready(snapshot)) => {
                        spawn_display_calc(
                            tx.clone(),
                            Arc::clone(&calculations),
                            snapshot,
                            IndexCalcMode::All,
                            true,
                            Arc::clone(&pending),
                            Arc::clone(&cancel),
                        );
                    }
                    Ok(StoredOutcome::Done | StoredOutcome::Stale) | Err(_) => {
                        pending.done();
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_edit_job(
    db: &mut VaultIndex,
    root: &Path,
    tx: mpsc::Sender<IndexJob>,
    calculations: Arc<SpreadsheetCalculations>,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
    snapshot: SpreadsheetDisplaySnapshot,
    touched: Vec<SheetCellRef>,
    display: EditDisplayUpdate,
) {
    let abs = root.join(snapshot.path.to_relative_path());
    let meta = match std::fs::metadata(&abs) {
        Ok(meta) => meta,
        Err(_) => {
            pending.done();
            return;
        }
    };
    let (mtime_ns, size_bytes) = stat_tuple(&meta);
    let digest_hex = hex_encode(&snapshot.digest);
    let incremental = db
        .update_spreadsheet_stored_after_edit(
            &snapshot.path,
            &snapshot.spreadsheet,
            &touched,
            &digest_hex,
            mtime_ns,
            size_bytes,
        )
        .unwrap_or(false);
    if !incremental {
        let (sheet_names, rows) = index_sheets_from_spreadsheet(&snapshot.spreadsheet);
        let title = snapshot.path.file_stem().to_owned();
        let written = db
            .write_spreadsheet_stored_full(
                &snapshot.path,
                &title,
                &SpreadsheetFileStamp {
                    digest: digest_hex.clone(),
                    mtime_ns,
                    size_bytes,
                },
                &sheet_names,
                &rows,
            )
            .unwrap_or(false);
        if !written {
            pending.done();
            return;
        }
        match display {
            EditDisplayUpdate::None => {
                let _ =
                    db.apply_spreadsheet_displayed_updates(&snapshot.path, &digest_hex, &[], true);
                pending.done();
            }
            _ => {
                spawn_display_calc(
                    tx,
                    calculations,
                    snapshot,
                    IndexCalcMode::All,
                    true,
                    pending,
                    cancel,
                );
            }
        }
        return;
    }
    match display {
        EditDisplayUpdate::None => pending.done(),
        EditDisplayUpdate::Direct(changed) => {
            let updates: Vec<IndexedDisplayUpdate> = changed
                .iter()
                .map(|item| IndexedDisplayUpdate {
                    sheet: item.sheet.clone(),
                    cell: item.cell,
                    displayed: item.displayed.clone(),
                })
                .collect();
            let _ = db.apply_spreadsheet_displayed_updates(
                &snapshot.path,
                &digest_hex,
                &updates,
                false,
            );
            pending.done();
        }
        EditDisplayUpdate::Ranges(ranges) => {
            spawn_display_calc(
                tx,
                calculations,
                snapshot,
                IndexCalcMode::Ranges(ranges),
                false,
                pending,
                cancel,
            );
        }
    }
}

enum StoredOutcome {
    Ready(SpreadsheetDisplaySnapshot),
    Done,
    Stale,
}

fn spawn_display_calc(
    tx: mpsc::Sender<IndexJob>,
    calculations: Arc<SpreadsheetCalculations>,
    snapshot: SpreadsheetDisplaySnapshot,
    mode: IndexCalcMode,
    mark_complete: bool,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
) {
    let _ = thread::Builder::new()
        .name("rain-sheet-index-calc".to_owned())
        .spawn(move || {
            if cancel.load(Ordering::SeqCst) {
                pending.done();
                return;
            }
            let outcome = calculations.calculate_index_cells(&snapshot, &mode);
            send_display_outcome(
                &tx,
                &pending,
                &snapshot.path,
                &snapshot.digest,
                outcome,
                mark_complete,
                true,
            );
        });
}

fn index_stored_full(
    db: &mut VaultIndex,
    root: &Path,
    path: &SpreadsheetPath,
) -> Result<StoredOutcome, VaultError> {
    let abs = root.join(path.to_relative_path());
    let meta = std::fs::metadata(&abs)?;
    let (mtime_ns, size_bytes) = stat_tuple(&meta);
    let bytes = std::fs::read(&abs)?;
    let digest_bytes: CalcDigest = Sha256::digest(&bytes).into();
    let digest_hex = hex_encode(&digest_bytes);
    let existing_digest = db.spreadsheet_digest(path)?;
    let stored_indexed = db.spreadsheet_stored_indexed(path)?;
    if let Some(existing) = &existing_digest
        && !existing.is_empty()
        && *existing != digest_hex
    {
        return Ok(StoredOutcome::Stale);
    }
    let title = path.file_stem().to_owned();
    let parsed = String::from_utf8(bytes)
        .ok()
        .and_then(|text| Spreadsheet::parse(&text).ok());
    let already_stored =
        stored_indexed == Some(true) && existing_digest.as_deref() == Some(digest_hex.as_str());
    if !already_stored {
        let (sheet_names, rows) = match &parsed {
            Some(spreadsheet) => index_sheets_from_spreadsheet(spreadsheet),
            None => (Vec::new(), Vec::new()),
        };
        if !db.write_spreadsheet_stored_full(
            path,
            &title,
            &SpreadsheetFileStamp {
                digest: digest_hex.clone(),
                mtime_ns,
                size_bytes,
            },
            &sheet_names,
            &rows,
        )? {
            return Ok(StoredOutcome::Stale);
        }
    }
    let Some(spreadsheet) = parsed else {
        let _ = db.apply_spreadsheet_displayed_updates(path, &digest_hex, &[], true);
        return Ok(StoredOutcome::Done);
    };
    let validator = file_validator(abs);
    Ok(StoredOutcome::Ready(SpreadsheetDisplaySnapshot {
        path: path.clone(),
        digest: digest_bytes,
        spreadsheet: Arc::new(spreadsheet),
        validator,
    }))
}

impl Drop for SpreadsheetIndexer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(IndexJob::Stop);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn stat_tuple(meta: &std::fs::Metadata) -> (i64, i64) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64);
    let size_bytes = meta.len().min(i64::MAX as u64) as i64;
    (mtime_ns, size_bytes)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
