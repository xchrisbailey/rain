//! Background Spreadsheet indexing and displayed-result updates.
//!
//! Runs on its own thread and its own SQLite connection so parsing, calculating
//! and indexing large Spreadsheets never holds the vault lock, blocks an async
//! thread, or delays edits.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use sha2::{Digest as _, Sha256};

use crate::domain::SpreadsheetPath;
use crate::index::{
    IndexedDisplayUpdate, SpreadsheetFileStamp, VaultIndex, index_sheets_from_spreadsheet,
};
use crate::spreadsheet::{
    CalcDigest, CellRange, CellRef, ChangedRange, ChangedResult, IndexCalcMode, IndexCalcOutcome,
    SheetCellRef, Spreadsheet, SpreadsheetCalculations, SpreadsheetDisplaySnapshot, file_validator,
};
use crate::vault::VaultError;

/// How long quick edits are combined before one displayed-result calculation starts.
const EDIT_DEBOUNCE: Duration = Duration::from_millis(20);

/// Displayed-result work attached to a committed edit.
pub enum EditDisplayUpdate {
    /// Calculation failed or found no affected cells; owed results are still retried.
    None,
    /// Small edits already calculated by the server response.
    Direct {
        /// New displayed values for changed cells.
        updates: Vec<ChangedResult>,
        /// Ranges affected by the edit.
        ranges: Vec<ChangedRange>,
    },
    /// Larger or unknown-result edits recalculate these ranges off the reply path.
    Ranges(Vec<ChangedRange>),
}

struct EditIndex {
    snapshot: SpreadsheetDisplaySnapshot,
    touched: Vec<SheetCellRef>,
    display: EditDisplayUpdate,
    full_reindex: bool,
}

enum IndexJob {
    Full(SpreadsheetPath),
    Reindex(SpreadsheetPath),
    Edit(EditIndex),
    ApplyDisplays {
        path: SpreadsheetPath,
        digest: String,
        updates: Vec<IndexedDisplayUpdate>,
        mark_complete: bool,
        tracked: bool,
    },
    OwedCalcDone {
        path: SpreadsheetPath,
        generation: u64,
        digest: String,
        outcome: IndexCalcOutcome,
    },
    Stop,
}

struct Pending {
    count: AtomicUsize,
}

impl Pending {
    fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
        }
    }

    fn inc(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }

    fn done(&self) {
        self.done_tokens(1);
    }

    fn done_tokens(&self, tokens: usize) {
        if tokens == 0 {
            return;
        }
        let mut current = self.count.load(Ordering::SeqCst);
        loop {
            let next = current.saturating_sub(tokens);
            match self.count.compare_exchange_weak(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    fn is_idle(&self) -> bool {
        self.count.load(Ordering::SeqCst) == 0
    }
}

/// Test hook that stops the indexer at its next job with a SQLite write transaction open.
///
/// Tests use it to overlap requests with indexing without depending on how long indexing takes.
#[derive(Clone, Debug, Default)]
pub struct SpreadsheetIndexHold {
    shared: Arc<(Mutex<HoldState>, Condvar)>,
}

#[derive(Debug, Default)]
struct HoldState {
    requested: bool,
    reached: bool,
}

impl SpreadsheetIndexHold {
    /// Stops the indexer at its next job until [`Self::release`].
    pub fn hold(&self) {
        self.lock().requested = true;
    }

    /// Lets a held indexer continue.
    pub fn release(&self) {
        *self.lock() = HoldState::default();
        self.shared.1.notify_all();
    }

    /// Blocks until the indexer is held. Returns false after `timeout`.
    #[must_use]
    pub fn wait_until_held(&self, timeout: Duration) -> bool {
        let (state, _) = self
            .shared
            .1
            .wait_timeout_while(self.lock(), timeout, |state| !state.reached)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.reached
    }

    fn lock(&self) -> MutexGuard<'_, HoldState> {
        self.shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn block_if_requested(
        &self,
        db: &mut VaultIndex,
        cancel: &AtomicBool,
    ) -> Result<(), VaultError> {
        if !self.lock().requested {
            return Ok(());
        }
        db.with_write_lock(|| {
            let mut state = self.lock();
            state.reached = true;
            self.shared.1.notify_all();
            // Wakes up regularly because stopping the server does not release the hold.
            while state.requested && !cancel.load(Ordering::SeqCst) {
                state = self
                    .shared
                    .1
                    .wait_timeout(state, Duration::from_millis(20))
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        })
    }
}

/// Background indexer for Spreadsheet stored contents and calculated results.
pub struct SpreadsheetIndexer {
    tx: Option<mpsc::Sender<IndexJob>>,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
    interrupt: rusqlite::InterruptHandle,
    /// Disconnects once the worker has closed its SQLite connection.
    closed: Mutex<mpsc::Receiver<()>>,
}

impl SpreadsheetIndexer {
    /// Starts the indexer and queues any pending Spreadsheets.
    pub(crate) fn start(
        root: PathBuf,
        db_path: PathBuf,
        calculations: Arc<SpreadsheetCalculations>,
        pending_paths: Vec<SpreadsheetPath>,
        hold: Option<SpreadsheetIndexHold>,
    ) -> Result<Self, VaultError> {
        let db = VaultIndex::open_secondary(&db_path)?;
        let interrupt = db.interrupt_handle();
        let (closed_tx, closed) = mpsc::channel::<()>();
        let (tx, rx) = mpsc::channel::<IndexJob>();
        let pending = Arc::new(Pending::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let tx_worker = tx.clone();
        let pending_worker = Arc::clone(&pending);
        let cancel_worker = Arc::clone(&cancel);
        let calcs_worker = Arc::clone(&calculations);
        let _ = thread::Builder::new()
            .name("rain-sheet-index".to_owned())
            .spawn(move || {
                worker_loop(
                    db,
                    root,
                    rx,
                    tx_worker,
                    calcs_worker,
                    pending_worker,
                    cancel_worker,
                    hold,
                );
                drop(closed_tx);
            })?;
        let indexer = Self {
            tx: Some(tx),
            pending,
            cancel,
            interrupt,
            closed: Mutex::new(closed),
        };
        for path in pending_paths {
            indexer.schedule_reindex(path);
        }
        Ok(indexer)
    }

    /// Queues a full stored-content index plus a displayed-result calculation.
    pub fn schedule_full(&self, path: SpreadsheetPath) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.pending.inc();
        if tx.send(IndexJob::Full(path)).is_err() {
            self.pending.done();
        }
    }

    /// Rewrites one Spreadsheet's stored index from the current file.
    ///
    /// Used when an edit was superseded while calculating, so its touched cells
    /// were not indexed by a later incremental edit.
    pub fn schedule_reindex(&self, path: SpreadsheetPath) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.pending.inc();
        if tx.send(IndexJob::Reindex(path)).is_err() {
            self.pending.done();
        }
    }

    /// Queues stored-content plus displayed-result indexing for one committed edit.
    ///
    /// The caller never waits for this; searches report `indexing` instead.
    pub fn schedule_edit_update(
        &self,
        snapshot: SpreadsheetDisplaySnapshot,
        touched: Vec<SheetCellRef>,
        display: EditDisplayUpdate,
        full_reindex: bool,
    ) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.pending.inc();
        if tx
            .send(IndexJob::Edit(EditIndex {
                snapshot,
                touched,
                display,
                full_reindex,
            }))
            .is_err()
        {
            self.pending.done();
        }
    }

    /// Cancels queued work and waits up to `timeout` for the worker to close its database.
    ///
    /// Without this a server restarted on the same vault can meet the old worker still
    /// writing to the index. Work cut short here is found again by the next start.
    /// Returns false if the worker is still busy.
    pub fn stop(&self, timeout: Duration) -> bool {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(tx) = &self.tx {
            let _ = tx.send(IndexJob::Stop);
        }
        self.interrupt.interrupt();
        let closed = self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(
            closed.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }

    /// True while stored indexing or displayed calculations are still pending.
    pub fn is_indexing(&self) -> bool {
        !self.pending.is_idle()
    }
}

impl Drop for SpreadsheetIndexer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(IndexJob::Stop);
        }
    }
}

struct OwedDisplay {
    generation: u64,
    ranges: Vec<ChangedRange>,
    full: bool,
    snapshot: SpreadsheetDisplaySnapshot,
    running: bool,
    failed_generation: Option<u64>,
    due: Option<Instant>,
    tokens: usize,
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    mut db: VaultIndex,
    root: PathBuf,
    rx: mpsc::Receiver<IndexJob>,
    tx: mpsc::Sender<IndexJob>,
    calculations: Arc<SpreadsheetCalculations>,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
    hold: Option<SpreadsheetIndexHold>,
) {
    let mut owed: HashMap<SpreadsheetPath, OwedDisplay> = HashMap::new();
    loop {
        launch_due_owed(&mut owed, &tx, &calculations, &cancel);
        let timeout = owed
            .values()
            .filter(|state| !state.running && state.failed_generation != Some(state.generation))
            .filter_map(|state| state.due)
            .min()
            .map(|due| due.saturating_duration_since(Instant::now()));
        let job = match timeout {
            None => match rx.recv() {
                Ok(job) => job,
                Err(_) => break,
            },
            Some(remaining) if remaining.is_zero() => continue,
            Some(remaining) => match rx.recv_timeout(remaining) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };
        if matches!(&job, IndexJob::Stop) {
            break;
        }
        if let Some(hold) = &hold {
            let _ = hold.block_if_requested(&mut db, &cancel);
        }
        if cancel.load(Ordering::SeqCst) {
            match job {
                IndexJob::Full(_) | IndexJob::Reindex(_) | IndexJob::Edit(_) => pending.done(),
                IndexJob::ApplyDisplays { tracked: true, .. } => pending.done(),
                IndexJob::ApplyDisplays { tracked: false, .. }
                | IndexJob::OwedCalcDone { .. }
                | IndexJob::Stop => {}
            }
            continue;
        }
        match job {
            IndexJob::Stop => break,
            IndexJob::Full(path) => match index_stored_full(&mut db, &root, &path, false) {
                Ok(StoredOutcome::Ready(snapshot)) => spawn_display_calc(
                    tx.clone(),
                    Arc::clone(&calculations),
                    snapshot,
                    IndexCalcMode::All,
                    true,
                    Arc::clone(&pending),
                    Arc::clone(&cancel),
                ),
                Ok(StoredOutcome::Done | StoredOutcome::Stale) | Err(_) => pending.done(),
            },
            IndexJob::Reindex(path) => {
                let mut attempts = 0u32;
                let ready = loop {
                    match index_stored_full(&mut db, &root, &path, true) {
                        Ok(StoredOutcome::Ready(snapshot)) => break Some(snapshot),
                        Ok(StoredOutcome::Done) | Err(_) => break None,
                        Ok(StoredOutcome::Stale) if attempts < 20 => {
                            attempts += 1;
                            thread::sleep(Duration::from_millis(5));
                        }
                        Ok(StoredOutcome::Stale) => break None,
                    }
                };
                match ready {
                    Some(snapshot) => spawn_display_calc(
                        tx.clone(),
                        Arc::clone(&calculations),
                        snapshot,
                        IndexCalcMode::All,
                        true,
                        Arc::clone(&pending),
                        Arc::clone(&cancel),
                    ),
                    None => pending.done(),
                }
            }
            IndexJob::Edit(edit) => match process_edit(&mut db, &root, &mut owed, edit, &pending) {
                Ok(()) => {}
                Err(_) => pending.done(),
            },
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
            IndexJob::OwedCalcDone {
                path,
                generation,
                digest,
                outcome,
            } => {
                handle_owed_done(
                    &mut db, &mut owed, &path, generation, &digest, outcome, &pending,
                );
            }
        }
    }
}

fn process_edit(
    db: &mut VaultIndex,
    root: &Path,
    owed: &mut HashMap<SpreadsheetPath, OwedDisplay>,
    edit: EditIndex,
    pending: &Arc<Pending>,
) -> Result<(), VaultError> {
    let EditIndex {
        snapshot,
        touched,
        display,
        full_reindex,
    } = edit;
    let Some((digest_hex, forced_full)) =
        process_edit_stored(db, root, &snapshot, &touched, full_reindex)?
    else {
        pending.done();
        return Ok(());
    };
    let displayed_indexed = db
        .spreadsheet_displayed_indexed(&snapshot.path)?
        .unwrap_or(false);
    let existing = owed.get(&snapshot.path);
    let existing_owed = existing.is_some_and(|state| {
        state.full || !state.ranges.is_empty() || state.running || state.failed_generation.is_some()
    });
    let full_owed = forced_full || (!existing_owed && !displayed_indexed);

    match display {
        EditDisplayUpdate::Direct { updates, ranges } => {
            if !full_owed && !existing_owed {
                let updates: Vec<IndexedDisplayUpdate> = updates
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
                return Ok(());
            }
            add_owed(db, owed, &snapshot, &digest_hex, &ranges, full_owed, 1)?;
        }
        EditDisplayUpdate::Ranges(ranges) => {
            if !full_owed && !existing_owed && ranges.is_empty() {
                pending.done();
                return Ok(());
            }
            add_owed(db, owed, &snapshot, &digest_hex, &ranges, full_owed, 1)?;
        }
        EditDisplayUpdate::None => {
            if !full_owed && !existing_owed {
                pending.done();
                return Ok(());
            }
            add_owed(db, owed, &snapshot, &digest_hex, &[], full_owed, 1)?;
        }
    }
    Ok(())
}

fn add_owed(
    db: &mut VaultIndex,
    owed: &mut HashMap<SpreadsheetPath, OwedDisplay>,
    snapshot: &SpreadsheetDisplaySnapshot,
    digest_hex: &str,
    ranges: &[ChangedRange],
    full: bool,
    tokens: usize,
) -> Result<(), VaultError> {
    if !full && !ranges.is_empty() {
        let _ = db.clear_spreadsheet_displayed_ranges(&snapshot.path, digest_hex, ranges)?;
    }
    let entry = owed
        .entry(snapshot.path.clone())
        .or_insert_with(|| OwedDisplay {
            generation: 0,
            ranges: Vec::new(),
            full: false,
            snapshot: snapshot.clone(),
            running: false,
            failed_generation: None,
            due: None,
            tokens: 0,
        });
    entry.generation = entry.generation.saturating_add(1);
    entry.tokens = entry.tokens.saturating_add(tokens);
    entry.snapshot = snapshot.clone();
    entry.failed_generation = None;
    if full {
        entry.full = true;
    } else {
        merge_ranges(&mut entry.ranges, ranges);
    }
    if !entry.running {
        entry.due = Some(Instant::now() + EDIT_DEBOUNCE);
    }
    Ok(())
}

fn launch_due_owed(
    owed: &mut HashMap<SpreadsheetPath, OwedDisplay>,
    tx: &mpsc::Sender<IndexJob>,
    calculations: &Arc<SpreadsheetCalculations>,
    cancel: &Arc<AtomicBool>,
) {
    let now = Instant::now();
    let due_paths: Vec<SpreadsheetPath> = owed
        .iter()
        .filter(|(_, state)| {
            !state.running
                && state.failed_generation != Some(state.generation)
                && state.due.is_some_and(|due| due <= now)
        })
        .map(|(path, _)| path.clone())
        .collect();
    for path in due_paths {
        let Some(state) = owed.get_mut(&path) else {
            continue;
        };
        state.running = true;
        state.due = None;
        let generation = state.generation;
        let snapshot = state.snapshot.clone();
        let mode = if state.full {
            IndexCalcMode::All
        } else {
            IndexCalcMode::Ranges(state.ranges.clone())
        };
        spawn_owed_calc(
            tx.clone(),
            Arc::clone(calculations),
            path,
            generation,
            snapshot,
            mode,
            Arc::clone(cancel),
        );
    }
}

fn spawn_owed_calc(
    tx: mpsc::Sender<IndexJob>,
    calculations: Arc<SpreadsheetCalculations>,
    path: SpreadsheetPath,
    generation: u64,
    snapshot: SpreadsheetDisplaySnapshot,
    mode: IndexCalcMode,
    cancel: Arc<AtomicBool>,
) {
    let tx_fail = tx.clone();
    let path_fail = path.clone();
    let digest_fail = hex_encode(&snapshot.digest);
    let spawned = thread::Builder::new()
        .name("rain-sheet-index-calc".to_owned())
        .spawn(move || {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let outcome = calculations.calculate_index_cells(&snapshot, &mode);
            let _ = tx.send(IndexJob::OwedCalcDone {
                path,
                generation,
                digest: hex_encode(&snapshot.digest),
                outcome,
            });
        });
    if spawned.is_err() {
        let _ = tx_fail.send(IndexJob::OwedCalcDone {
            path: path_fail,
            generation,
            digest: digest_fail,
            outcome: IndexCalcOutcome::Failed,
        });
    }
}

fn handle_owed_done(
    db: &mut VaultIndex,
    owed: &mut HashMap<SpreadsheetPath, OwedDisplay>,
    path: &SpreadsheetPath,
    generation: u64,
    digest: &str,
    outcome: IndexCalcOutcome,
    pending: &Pending,
) {
    let Some(state) = owed.get_mut(path) else {
        return;
    };
    state.running = false;
    if generation != state.generation {
        if state.failed_generation != Some(state.generation)
            && (state.full || !state.ranges.is_empty())
        {
            state.due = Some(Instant::now() + EDIT_DEBOUNCE);
        }
        return;
    }
    match outcome {
        IndexCalcOutcome::Cells(updates) => {
            let _ = db
                .apply_spreadsheet_displayed_updates(path, digest, &updates, true)
                .unwrap_or(false);
            let tokens = state.tokens;
            owed.remove(path);
            pending.done_tokens(tokens);
        }
        IndexCalcOutcome::Failed | IndexCalcOutcome::FileChanged => {
            let tokens = state.tokens;
            state.tokens = 0;
            state.failed_generation = Some(generation);
            state.due = None;
            pending.done_tokens(tokens);
        }
    }
}

fn merge_ranges(existing: &mut Vec<ChangedRange>, new_ranges: &[ChangedRange]) {
    if new_ranges.is_empty() {
        return;
    }
    existing.extend(new_ranges.iter().cloned());
    existing.sort_by(|a, b| {
        a.sheet
            .cmp(&b.sheet)
            .then_with(|| a.range.start.row.cmp(&b.range.start.row))
            .then_with(|| a.range.start.column.cmp(&b.range.start.column))
            .then_with(|| a.range.end.row.cmp(&b.range.end.row))
            .then_with(|| a.range.end.column.cmp(&b.range.end.column))
    });
    let mut merged: Vec<ChangedRange> = Vec::new();
    for range in existing.drain(..) {
        if let Some(last) = merged.last_mut()
            && last.sheet == range.sheet
            && ranges_touch(&last.range, &range.range)
        {
            let start = CellRef::new(
                last.range.start.row.min(range.range.start.row),
                last.range.start.column.min(range.range.start.column),
            );
            let end = CellRef::new(
                last.range.end.row.max(range.range.end.row),
                last.range.end.column.max(range.range.end.column),
            );
            if let Ok(combined) = CellRange::new(start, end) {
                last.range = combined;
                continue;
            }
        }
        merged.push(range);
    }
    *existing = merged;
}

fn ranges_touch(a: &CellRange, b: &CellRange) -> bool {
    a.start.row <= b.end.row.saturating_add(1)
        && b.start.row <= a.end.row.saturating_add(1)
        && a.start.column <= b.end.column.saturating_add(1)
        && b.start.column <= a.end.column.saturating_add(1)
}

fn process_edit_stored(
    db: &mut VaultIndex,
    root: &Path,
    snapshot: &SpreadsheetDisplaySnapshot,
    touched: &[SheetCellRef],
    full_reindex: bool,
) -> Result<Option<(String, bool)>, VaultError> {
    let abs = root.join(snapshot.path.to_relative_path());
    let meta = std::fs::metadata(&abs)?;
    let (mtime_ns, size_bytes) = stat_tuple(&meta);
    let digest_hex = hex_encode(&snapshot.digest);
    let title = snapshot.path.file_stem().to_owned();
    if full_reindex {
        db.reset_spreadsheet_for_reindex(&snapshot.path, &digest_hex, mtime_ns, size_bytes)?;
        let (sheet_names, rows) = index_sheets_from_spreadsheet(&snapshot.spreadsheet);
        let written = db.write_spreadsheet_stored_full(
            &snapshot.path,
            &title,
            &SpreadsheetFileStamp {
                digest: digest_hex.clone(),
                mtime_ns,
                size_bytes,
            },
            &sheet_names,
            &rows,
        )?;
        return Ok(written.then_some((digest_hex, true)));
    }
    let incremental = db.update_spreadsheet_stored_after_edit(
        &snapshot.path,
        &snapshot.spreadsheet,
        touched,
        &digest_hex,
        mtime_ns,
        size_bytes,
    )?;
    if incremental {
        return Ok(Some((digest_hex, false)));
    }
    let (sheet_names, rows) = index_sheets_from_spreadsheet(&snapshot.spreadsheet);
    let written = db.write_spreadsheet_stored_full(
        &snapshot.path,
        &title,
        &SpreadsheetFileStamp {
            digest: digest_hex.clone(),
            mtime_ns,
            size_bytes,
        },
        &sheet_names,
        &rows,
    )?;
    Ok(written.then_some((digest_hex, true)))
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

fn spawn_display_calc(
    tx: mpsc::Sender<IndexJob>,
    calculations: Arc<SpreadsheetCalculations>,
    snapshot: SpreadsheetDisplaySnapshot,
    mode: IndexCalcMode,
    mark_complete: bool,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
) {
    let pending_fail = Arc::clone(&pending);
    let spawned = thread::Builder::new()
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
    if spawned.is_err() {
        pending_fail.done();
    }
}

enum StoredOutcome {
    Ready(SpreadsheetDisplaySnapshot),
    Done,
    Stale,
}

fn index_stored_full(
    db: &mut VaultIndex,
    root: &Path,
    path: &SpreadsheetPath,
    force: bool,
) -> Result<StoredOutcome, VaultError> {
    let abs = root.join(path.to_relative_path());
    let meta = std::fs::metadata(&abs)?;
    let (mtime_ns, size_bytes) = stat_tuple(&meta);
    let bytes = std::fs::read(&abs)?;
    let digest_bytes: CalcDigest = Sha256::digest(&bytes).into();
    let digest_hex = hex_encode(&digest_bytes);
    let existing_digest = db.spreadsheet_digest(path)?;
    let stored_indexed = db.spreadsheet_stored_indexed(path)?;
    if !force
        && let Some(existing) = &existing_digest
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
    if force {
        db.reset_spreadsheet_for_reindex(path, &digest_hex, mtime_ns, size_bytes)?;
    }
    if force || !already_stored {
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
