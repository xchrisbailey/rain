//! Calculation worker pool and caching for Spreadsheets.
//!
//! Calculations run on worker threads with a large stack and a time limit so
//! they never hold the vault lock or block other requests. At most a small
//! fixed number of workers run at once, and identical Spreadsheet contents
//! never start a second worker.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::domain::SpreadsheetPath;

use super::edit::EditOp;
use super::engine::{
    ChangedCell, ReferenceMove, RestoredCheck, ResultCheckFailure, check_structural_results,
    diff_engines,
};
use super::sort::{SortPlan, collect_sort_inputs, plan_sort};
use super::structure::RewriteRecord;
use super::{
    CellPage, CellRange, CellRef, CellValue, ChangedRange, ChangedResult, ClipboardBlock,
    EdgeDirection, EditBatch, EditSpreadsheetResponse, Engine, EngineError, MAX_CHANGED_RESULTS,
    NewCellError, Sheet, SheetCellRef, Spreadsheet, SpreadsheetCells, SpreadsheetEdge,
    SpreadsheetStats, StructureChange, append_changed_ranges, build_sheet_cell,
    calculated_used_range, compact_changed_ranges, formula_sheet_ranges, panic_message,
    read_cells_with_engine, read_edge_with_engine, read_stats_with_engine, uncalculated_cells,
    unknown_changed_ranges,
};
use crate::domain::SpreadsheetRevision;
use crate::index::IndexedDisplayUpdate;

/// Small fixed number of calculations that may run across the server.
const MAX_CALC_WORKERS: usize = 3;
/// Default time limit for one calculation.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Large stack so even 8,192-character formulas cannot overflow in debug builds.
const CALC_STACK_BYTES: usize = 128 * 1024 * 1024;
/// Number of completed calculations kept loaded.
const MAX_CACHED_CALCULATIONS: usize = 8;
/// Exact wording reported when a calculation exceeds its limit.
const TIMEOUT_REASON: &str = "Spreadsheet took too long to calculate";
/// Reported when every worker slot is occupied.
const BUSY_REASON: &str = "Too many Spreadsheets are calculating; try again";
/// Reported when an in-flight calculation was superseded or cancelled.
pub const CANCELLATION_REASON: &str = "Spreadsheet calculation cancelled";

/// Cooperative cancellation token for one Spreadsheet calculation.
#[derive(Clone, Debug, Default)]
pub struct CalcCancelToken(Arc<AtomicBool>);

impl CalcCancelToken {
    /// Creates a token that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Marks the calculation as cancelled.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Returns true once cancel has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
struct TestWorkerGate {
    remaining: std::sync::atomic::AtomicUsize,
    entered: Mutex<usize>,
    entered_cv: Condvar,
    released: Mutex<bool>,
    release_cv: Condvar,
}

#[cfg(test)]
impl TestWorkerGate {
    fn new(blocked: usize) -> Arc<Self> {
        Arc::new(Self {
            remaining: std::sync::atomic::AtomicUsize::new(blocked),
            entered: Mutex::new(0),
            entered_cv: Condvar::new(),
            released: Mutex::new(false),
            release_cv: Condvar::new(),
        })
    }

    fn wait_if_armed(&self) {
        if self
            .remaining
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            *self
                .entered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
            self.entered_cv.notify_all();
            let mut released = self
                .released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*released {
                released = self
                    .release_cv
                    .wait(released)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }

    fn wait_entered(&self, count: usize) {
        let mut entered = self
            .entered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *entered < count {
            entered = self
                .entered_cv
                .wait(entered)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn release(&self) {
        *self
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.release_cv.notify_all();
    }
}

#[cfg(test)]
fn wait_on_worker_gate(inner: &Arc<Inner>) {
    let gate = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .worker_gate
        .clone();
    if let Some(gate) = gate {
        gate.wait_if_armed();
    }
}

pub(crate) type Digest = [u8; 32];
pub(crate) type Validator = Arc<dyn Fn() -> Option<Digest> + Send + Sync>;

pub(crate) fn file_validator(path: std::path::PathBuf) -> Validator {
    Arc::new(move || {
        std::fs::read(&path)
            .ok()
            .map(|bytes| Sha256::digest(&bytes).into())
    })
}

use sha2::{Digest as _, Sha256};

struct Inner {
    state: Mutex<PoolState>,
    ready: Condvar,
}

struct PoolState {
    timeout: Duration,
    timezone: String,
    entries: HashMap<Digest, CachedEntry>,
    running_workers: usize,
    active_jobs: HashSet<u64>,
    job_tokens: HashMap<u64, CalcCancelToken>,
    path_jobs: HashMap<SpreadsheetPath, Vec<u64>>,
    next_job: u64,
    tick: u64,
    #[cfg(test)]
    spawned_workers: usize,
    #[cfg(test)]
    worker_gate: Option<Arc<TestWorkerGate>>,
}

struct CachedEntry {
    last_used: u64,
    state: CalcState,
    edit_changes: Vec<ChangedCell>,
    edit_results_known: bool,
}

enum CalcState {
    Running { job: u64 },
    Ready(Box<Engine>),
    Failed(String),
    Stale,
}

pub(crate) enum CalcReadOutcome {
    Cells(SpreadsheetCells),
    Stats(Box<SpreadsheetStats>),
    Edge(Box<SpreadsheetEdge>),
    Errors(Box<super::SpreadsheetErrors>),
    Clipboard(Result<ClipboardBlock, String>),
    FileChanged,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum CalcQuery {
    Cells {
        range: Option<CellRange>,
        from: Option<CellRef>,
        limit: usize,
    },
    Stats {
        range: CellRange,
    },
    Edge {
        from: CellRef,
        direction: EdgeDirection,
    },
    Errors {
        limit: usize,
    },
    Clipboard {
        range: CellRange,
    },
}

/// Shared, cached calculation coordinator owned by a vault/server.
pub(crate) struct SpreadsheetCalculations {
    inner: Arc<Inner>,
}

impl Default for SpreadsheetCalculations {
    fn default() -> Self {
        Self::new(DEFAULT_TIMEOUT, local_timezone())
    }
}

impl SpreadsheetCalculations {
    pub(crate) fn new(timeout: Duration, timezone: String) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(PoolState {
                    timeout,
                    timezone,
                    entries: HashMap::new(),
                    running_workers: 0,
                    active_jobs: HashSet::new(),
                    job_tokens: HashMap::new(),
                    path_jobs: HashMap::new(),
                    next_job: 0,
                    tick: 0,
                    #[cfg(test)]
                    spawned_workers: 0,
                    #[cfg(test)]
                    worker_gate: None,
                }),
                ready: Condvar::new(),
            }),
        }
    }

    /// Creates an independent pool with the same timeout and timezone for background indexing.
    pub(crate) fn fork(&self) -> Self {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::new(state.timeout, state.timezone.clone())
    }

    pub(crate) fn set_timeout(&self, timeout: Duration) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.timeout = timeout;
    }

    pub(crate) fn set_timezone(&self, timezone: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.timezone = timezone.to_owned();
        state.entries.clear();
    }

    pub(crate) fn cancel_path(&self, path: &SpreadsheetPath) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(jobs) = state.path_jobs.remove(path) {
            for job in jobs {
                if let Some(token) = state.job_tokens.remove(&job) {
                    token.cancel();
                }
                retire_job_locked(&mut state, job);
            }
        }
        self.inner.ready.notify_all();
    }

    #[cfg(test)]
    fn install_worker_gate(&self, blocked: usize) -> Arc<TestWorkerGate> {
        let gate = TestWorkerGate::new(blocked);
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .worker_gate = Some(Arc::clone(&gate));
        gate
    }

    pub(crate) fn export_settings(&self) -> (Duration, String) {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.timeout, state.timezone.clone())
    }

    #[cfg(test)]
    pub(crate) fn spawned_workers(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .spawned_workers
    }

    #[cfg(test)]
    pub(crate) fn failed_entry(&self, digest: Digest) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(&digest)
            .is_some_and(|entry| matches!(entry.state, CalcState::Failed(_)))
    }

    #[cfg(test)]
    pub(crate) fn entry_is_running(&self, digest: Digest) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(&digest)
            .is_some_and(|entry| matches!(entry.state, CalcState::Running { .. }))
    }

    #[cfg(test)]
    pub(crate) fn entry_is_ready(&self, digest: Digest) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(&digest)
            .is_some_and(|entry| matches!(entry.state, CalcState::Ready(_)))
    }

    #[cfg(test)]
    pub(crate) fn timeout(&self) -> Duration {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timeout
    }

    fn read(&self, request: CalcRequest) -> CalcReadOutcome {
        let CalcRequest {
            path,
            digest,
            spreadsheet,
            sheet_index,
            query,
            validator,
        } = request;
        let timeout = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timeout;
        let deadline = Instant::now() + timeout;
        let mut triggered_recalc = false;

        loop {
            if validator().as_ref() != Some(&digest) {
                return CalcReadOutcome::FileChanged;
            }
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            let tick = state.tick.wrapping_add(1);
            state.tick = tick;
            if let Some(entry) = state.entries.get_mut(&digest) {
                entry.last_used = tick;
            }

            let current = state.entries.get(&digest).map(|entry| &entry.state);
            match current {
                None => {
                    if state.running_workers >= MAX_CALC_WORKERS {
                        drop(state);
                        return failure(
                            &path,
                            &spreadsheet,
                            sheet_index,
                            query,
                            BUSY_REASON.to_owned(),
                        );
                    }
                    let job = state.next_job;
                    state.next_job = state.next_job.wrapping_add(1);
                    state.running_workers += 1;
                    register_job_locked(&mut state, Some(&path), job, false);
                    state.tick = state.tick.wrapping_add(1);
                    let tick = state.tick;
                    let timezone = state.timezone.clone();
                    state.entries.insert(
                        digest,
                        CachedEntry {
                            last_used: tick,
                            state: CalcState::Running { job },
                            edit_changes: Vec::new(),
                            edit_results_known: false,
                        },
                    );
                    #[cfg(test)]
                    {
                        state.spawned_workers += 1;
                    }
                    drop(state);
                    Self::spawn_build_worker(
                        Arc::clone(&self.inner),
                        digest,
                        job,
                        Arc::clone(&spreadsheet),
                        timezone,
                        Arc::clone(&validator),
                    );
                    continue;
                }
                Some(CalcState::Stale) => {
                    state.entries.remove(&digest);
                    drop(state);
                    continue;
                }
                Some(CalcState::Failed(reason)) => {
                    let reason = reason.clone();
                    drop(state);
                    return failure(&path, &spreadsheet, sheet_index, query, reason);
                }
                Some(CalcState::Running { job }) => {
                    let cancelled = state
                        .job_tokens
                        .get(job)
                        .is_some_and(CalcCancelToken::is_cancelled);
                    if cancelled {
                        let job = *job;
                        retire_job_locked(&mut state, job);
                        drop(state);
                        return failure(
                            &path,
                            &spreadsheet,
                            sheet_index,
                            query,
                            CANCELLATION_REASON.to_owned(),
                        );
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        drop(state);
                        return failure(
                            &path,
                            &spreadsheet,
                            sheet_index,
                            query,
                            TIMEOUT_REASON.to_owned(),
                        );
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    let slice = remaining.min(Duration::from_millis(20));
                    let (guard, _wait) = self
                        .inner
                        .ready
                        .wait_timeout(state, slice)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(guard);
                    continue;
                }
                Some(CalcState::Ready(engine)) => {
                    let volatile = engine.has_volatile();
                    if volatile && !triggered_recalc {
                        if state.running_workers >= MAX_CALC_WORKERS {
                            drop(state);
                            return failure(
                                &path,
                                &spreadsheet,
                                sheet_index,
                                query,
                                BUSY_REASON.to_owned(),
                            );
                        }
                        let Some(entry) = state.entries.remove(&digest) else {
                            continue;
                        };
                        let CalcState::Ready(engine) = entry.state else {
                            continue;
                        };
                        let job = state.next_job;
                        state.next_job = state.next_job.wrapping_add(1);
                        state.running_workers += 1;
                        register_job_locked(&mut state, Some(&path), job, false);
                        state.tick = state.tick.wrapping_add(1);
                        let tick = state.tick;
                        state.entries.insert(
                            digest,
                            CachedEntry {
                                last_used: tick,
                                state: CalcState::Running { job },
                                edit_changes: Vec::new(),
                                edit_results_known: false,
                            },
                        );
                        #[cfg(test)]
                        {
                            state.spawned_workers += 1;
                        }
                        triggered_recalc = true;
                        drop(state);
                        Self::spawn_recalc_worker(
                            Arc::clone(&self.inner),
                            digest,
                            job,
                            engine,
                            Arc::clone(&spreadsheet),
                            Arc::clone(&validator),
                        );
                        continue;
                    }

                    let Some(sheet) = spreadsheet.sheets.get(sheet_index as usize) else {
                        drop(state);
                        return failure(
                            &path,
                            &spreadsheet,
                            sheet_index,
                            query,
                            format!("sheet index {sheet_index} not found"),
                        );
                    };
                    let outcome = match query {
                        CalcQuery::Cells { range, from, limit } => {
                            read_ready(engine, sheet, sheet_index, range, from, limit).map(
                                |(chosen_range, page)| {
                                    CalcReadOutcome::Cells(SpreadsheetCells {
                                        path: path.clone(),
                                        sheet: sheet.name.clone(),
                                        range: chosen_range,
                                        cells: page.cells,
                                        next: page.next,
                                        problem: None,
                                        text: None,
                                        calculation_problem: None,
                                    })
                                },
                            )
                        }
                        CalcQuery::Stats { range } => {
                            read_stats_with_engine(sheet, engine, sheet_index, range).map(
                                |(sum, average, count, numeric_count)| {
                                    CalcReadOutcome::Stats(Box::new(SpreadsheetStats {
                                        path: path.clone(),
                                        sheet: sheet.name.clone(),
                                        range,
                                        sum,
                                        average,
                                        count,
                                        numeric_count,
                                        problem: None,
                                        text: None,
                                        calculation_problem: None,
                                    }))
                                },
                            )
                        }
                        CalcQuery::Edge { from, direction } => {
                            read_edge_with_engine(sheet, engine, sheet_index, from, direction).map(
                                |target| {
                                    CalcReadOutcome::Edge(Box::new(SpreadsheetEdge {
                                        path: path.clone(),
                                        sheet: sheet.name.clone(),
                                        from,
                                        direction,
                                        target,
                                        problem: None,
                                        text: None,
                                        calculation_problem: None,
                                    }))
                                },
                            )
                        }
                        CalcQuery::Errors { limit } => {
                            super::read_errors_with_engine(sheet, engine, sheet_index, limit).map(
                                |cells| {
                                    CalcReadOutcome::Errors(Box::new(super::SpreadsheetErrors {
                                        path: path.clone(),
                                        sheet: sheet.name.clone(),
                                        cells,
                                        problem: None,
                                        text: None,
                                        calculation_problem: None,
                                    }))
                                },
                            )
                        }
                        CalcQuery::Clipboard { range } => super::clipboard::copy_block_with_engine(
                            &spreadsheet,
                            sheet,
                            sheet_index,
                            range,
                            engine,
                        )
                        .map_err(EngineError::Failed)
                        .map(|block| CalcReadOutcome::Clipboard(Ok(block))),
                    };
                    match outcome {
                        Ok(outcome) => {
                            if validator().as_ref() != Some(&digest) {
                                return CalcReadOutcome::FileChanged;
                            }
                            drop(state);
                            return outcome;
                        }
                        Err(error) => {
                            let reason = error.message();
                            if let Some(entry) = state.entries.get_mut(&digest) {
                                entry.state = CalcState::Failed(reason.clone());
                            }
                            drop(state);
                            self.inner.ready.notify_all();
                            return failure(&path, &spreadsheet, sheet_index, query, reason);
                        }
                    }
                }
            }
        }
    }

    fn spawn_build_worker(
        inner: Arc<Inner>,
        digest: Digest,
        job: u64,
        spreadsheet: Arc<Spreadsheet>,
        timezone: String,
        validator: Validator,
    ) {
        let worker_inner = Arc::clone(&inner);
        let spawned = std::thread::Builder::new()
            .name("rain-sheet-calc".to_owned())
            .stack_size(CALC_STACK_BYTES)
            .spawn(move || {
                #[cfg(test)]
                wait_on_worker_gate(&worker_inner);
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    Engine::new(Arc::clone(&spreadsheet), &timezone)
                }))
                .unwrap_or_else(|payload| Err(EngineError::Panicked(panic_message(&*payload))));
                let current = validator();
                let next = match outcome {
                    Ok(engine) if current.as_ref() == Some(&digest) => {
                        Some(CalcState::Ready(Box::new(engine)))
                    }
                    Ok(_) => Some(CalcState::Stale),
                    Err(error) if current.as_ref() == Some(&digest) => {
                        Some(CalcState::Failed(error.message()))
                    }
                    Err(_) => Some(CalcState::Stale),
                };
                complete_job(&worker_inner, digest, job, next, None);
            });
        if spawned.is_err() {
            complete_job(
                &inner,
                digest,
                job,
                Some(CalcState::Failed(
                    "Could not start Spreadsheet calculation worker".to_owned(),
                )),
                None,
            );
        }
    }

    fn spawn_recalc_worker(
        inner: Arc<Inner>,
        digest: Digest,
        job: u64,
        engine: Box<Engine>,
        spreadsheet: Arc<Spreadsheet>,
        validator: Validator,
    ) {
        let worker_inner = Arc::clone(&inner);
        let spawned = std::thread::Builder::new()
            .name("rain-sheet-calc".to_owned())
            .stack_size(CALC_STACK_BYTES)
            .spawn(move || {
                #[cfg(test)]
                wait_on_worker_gate(&worker_inner);
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let mut engine = engine;
                    match engine.recalculate(&spreadsheet) {
                        Ok(_) => Ok(engine),
                        Err(error) => Err(error),
                    }
                }))
                .unwrap_or_else(|payload| Err(EngineError::Panicked(panic_message(&*payload))));
                let current = validator();
                let next = match outcome {
                    Ok(engine) if current.as_ref() == Some(&digest) => {
                        Some(CalcState::Ready(engine))
                    }
                    Ok(_) => Some(CalcState::Stale),
                    Err(error) if current.as_ref() == Some(&digest) => {
                        Some(CalcState::Failed(error.message()))
                    }
                    Err(_) => Some(CalcState::Stale),
                };
                complete_job(&worker_inner, digest, job, next, None);
            });
        if spawned.is_err() {
            complete_job(
                &inner,
                digest,
                job,
                Some(CalcState::Failed(
                    "Could not start Spreadsheet calculation worker".to_owned(),
                )),
                None,
            );
        }
    }
}

/// Immutable Spreadsheet snapshot used by the background indexer to read displayed results.
#[derive(Clone)]
pub struct SpreadsheetDisplaySnapshot {
    pub(crate) path: SpreadsheetPath,
    pub(crate) digest: Digest,
    pub(crate) spreadsheet: Arc<Spreadsheet>,
    pub(crate) validator: Validator,
}

/// Which cells the background indexer should calculate displayed values for.
pub(crate) enum IndexCalcMode {
    /// Every stored, kept or spilled cell in every Sheet.
    All,
    /// Only cells inside these changed ranges.
    Ranges(Vec<ChangedRange>),
}

/// Outcome of calculating displayed values for indexing.
pub(crate) enum IndexCalcOutcome {
    /// Displayed updates ready to apply to the index.
    Cells(Vec<IndexedDisplayUpdate>),
    /// The file changed before/during calculation; everything is dropped.
    FileChanged,
    /// Calculation failed, timed out or was busy; stored contents stay indexed.
    Failed,
}

/// A Spreadsheet edit that has already been written atomically to disk.
///
/// `calculate` runs off the vault lock and returns the edit reply, including
/// changed results and a failure reason when calculation times out.
pub struct CommittedSpreadsheetEdit {
    pub(crate) path: SpreadsheetPath,
    pub(crate) rev: SpreadsheetRevision,
    pub(crate) reverse: EditBatch,
    structure: Option<StructureChange>,
    structure_ranges: Vec<ChangedRange>,
    results_compared: bool,
    comparison_problem: Option<String>,
    full_reindex: bool,
    touched: Vec<SheetCellRef>,
    formula_ranges: Vec<ChangedRange>,
    calculations: Arc<SpreadsheetCalculations>,
    request: EditCalculationRequest,
}

impl CommittedSpreadsheetEdit {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        path: SpreadsheetPath,
        rev: SpreadsheetRevision,
        reverse: EditBatch,
        structure: Option<StructureChange>,
        structure_ranges: Vec<ChangedRange>,
        results_compared: bool,
        comparison_problem: Option<String>,
        full_reindex: bool,
        calculations: Arc<SpreadsheetCalculations>,
        request: EditCalculationRequest,
    ) -> Self {
        let touched = request.touched.clone();
        let formula_ranges = formula_sheet_ranges(&request.new_spreadsheet);
        Self {
            path,
            rev,
            reverse,
            structure,
            structure_ranges,
            results_compared,
            comparison_problem,
            full_reindex,
            touched,
            formula_ranges,
            calculations,
            request,
        }
    }

    /// Structural changes of this commit, when any.
    #[must_use]
    pub fn structure(&self) -> Option<&StructureChange> {
        self.structure.as_ref()
    }

    /// Path of the committed Spreadsheet.
    #[must_use]
    pub fn path(&self) -> &SpreadsheetPath {
        &self.path
    }

    /// Revision assigned to the commit.
    #[must_use]
    pub fn rev(&self) -> SpreadsheetRevision {
        self.rev
    }

    /// Compact ranges of the cells edited by the commit itself.
    #[must_use]
    pub fn touched_ranges(&self) -> Vec<ChangedRange> {
        append_changed_ranges(
            compact_changed_ranges(&self.touched),
            &self.structure_ranges,
        )
    }

    /// Cells whose stored contents were touched by this commit.
    #[must_use]
    pub fn touched_cells(&self) -> &[SheetCellRef] {
        &self.touched
    }

    /// True when the batch used operations that require a full background re-index.
    #[must_use]
    pub fn requires_full_reindex(&self) -> bool {
        self.full_reindex
    }

    /// Snapshot of the committed Spreadsheet for the background displayed-result indexer.
    #[must_use]
    pub fn display_index_snapshot(&self) -> SpreadsheetDisplaySnapshot {
        SpreadsheetDisplaySnapshot {
            path: self.path.clone(),
            digest: self.request.new_digest,
            spreadsheet: Arc::clone(&self.request.new_spreadsheet),
            validator: Arc::clone(&self.request.validator),
        }
    }

    /// Calculates results with the configured time limit and builds the reply.
    #[must_use]
    pub fn calculate(self) -> EditSpreadsheetResponse {
        let outcome = self.calculations.calculate_edit(self.request);
        let changed_ranges = if outcome.changed_results_known {
            compact_changed_ranges(&outcome.changed_coords)
        } else {
            unknown_changed_ranges(&outcome.changed_coords, &self.formula_ranges)
        };
        let changed_ranges = append_changed_ranges(changed_ranges, &self.structure_ranges);
        EditSpreadsheetResponse {
            path: self.path,
            rev: self.rev,
            calculated: outcome.calculated,
            changed_results_known: outcome.changed_results_known,
            calculation_problem: outcome.problem,
            changed: outcome.changed,
            changed_total: outcome.changed_total,
            new_errors: outcome.new_errors,
            reverse: self.reverse,
            changed_ranges,
            structure: self.structure,
            results_compared: self.results_compared,
            comparison_problem: self.comparison_problem,
        }
    }
}

fn effective_spill_number_format(sheet: &Sheet, cell: CellRef, anchor: CellRef) -> Option<String> {
    sheet
        .cell_format(cell)
        .number_format
        .or_else(|| sheet.cell_format(anchor).number_format)
}

fn affected_number_format_cells(
    old: &Spreadsheet,
    new: &Spreadsheet,
    ranges: &[ChangedRange],
) -> Vec<(String, CellRef)> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for sheet in &new.sheets {
        let sheet_ranges: Vec<CellRange> = ranges
            .iter()
            .filter(|change| change.sheet.eq_ignore_ascii_case(&sheet.name))
            .map(|change| change.range)
            .collect();
        if sheet_ranges.is_empty() {
            continue;
        }
        let old_sheet = old
            .sheets
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(&sheet.name));
        let mut coords: BTreeSet<CellRef> = BTreeSet::new();
        for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
            if sheet_ranges.iter().any(|range| range.contains(*cell)) {
                coords.insert(*cell);
            }
        }
        for cell in coords {
            let new_format = sheet.cell_format(cell).number_format;
            let old_format = old_sheet.and_then(|s| s.cell_format(cell).number_format);
            if old_format != new_format {
                out.push((sheet.name.clone(), cell));
            }
        }
    }
    out
}

/// One resolved cell change applied to the calculation engine.
pub(crate) struct EditCellChange {
    pub(crate) sheet: String,
    pub(crate) cell: CellRef,
    pub(crate) value: Option<CellValue>,
}

/// An after engine produced by the structural result check, handed to the reply.
pub(crate) struct PrecomputedStructural {
    pub(crate) after_engine: Box<Engine>,
    pub(crate) changed: Vec<ChangedCell>,
}

/// Input for calculating an edit and listing changed results.
pub(crate) struct EditCalculationRequest {
    pub(crate) path: SpreadsheetPath,
    pub(crate) old_digest: Digest,
    pub(crate) new_digest: Digest,
    pub(crate) old_spreadsheet: Arc<Spreadsheet>,
    pub(crate) new_spreadsheet: Arc<Spreadsheet>,
    pub(crate) touched: Vec<SheetCellRef>,
    pub(crate) changes: Vec<EditCellChange>,
    pub(crate) validator: Validator,
    pub(crate) structural: bool,
    pub(crate) precomputed: Option<PrecomputedStructural>,
    pub(crate) skip_calculation_reason: Option<String>,
    pub(crate) style_only: bool,
    pub(crate) number_format_ranges: Vec<ChangedRange>,
}

/// Outcome of the structural result comparison check.
pub(crate) struct StructuralCheckOutcome {
    pub(crate) compared: bool,
    pub(crate) problem: Option<String>,
    pub(crate) refusal: Option<ResultCheckFailure>,
    pub(crate) after_engine: Option<Box<Engine>>,
    pub(crate) changed: Option<Vec<ChangedCell>>,
}

enum CheckWorkerError {
    Engine(EngineError),
    Refuse(ResultCheckFailure),
}

impl From<EngineError> for CheckWorkerError {
    fn from(error: EngineError) -> Self {
        Self::Engine(error)
    }
}

fn retire_job_locked(state: &mut PoolState, job: u64) {
    if state.active_jobs.remove(&job) {
        state.running_workers = state.running_workers.saturating_sub(1);
    }
    state.job_tokens.remove(&job);
    for jobs in state.path_jobs.values_mut() {
        jobs.retain(|mapped| *mapped != job);
    }
    state.path_jobs.retain(|_, jobs| !jobs.is_empty());
    for entry in state.entries.values_mut() {
        if matches!(entry.state, CalcState::Running { job: running } if running == job) {
            entry.state = CalcState::Stale;
        }
    }
}

fn register_job_locked(
    state: &mut PoolState,
    path: Option<&SpreadsheetPath>,
    job: u64,
    supersede: bool,
) -> CalcCancelToken {
    let token = CalcCancelToken::new();
    if let Some(path) = path {
        if supersede && let Some(previous_jobs) = state.path_jobs.remove(path) {
            for previous_job in previous_jobs {
                if let Some(previous_token) = state.job_tokens.remove(&previous_job) {
                    previous_token.cancel();
                }
                retire_job_locked(state, previous_job);
            }
        }
        state.path_jobs.entry(path.clone()).or_default().push(job);
    }
    state.active_jobs.insert(job);
    state.job_tokens.insert(job, token.clone());
    token
}

fn finish_check_worker(inner: &Arc<Inner>) {
    let mut state = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.running_workers = state.running_workers.saturating_sub(1);
    inner.ready.notify_all();
}

/// Calculated outcome of an edit (or why results are unavailable).
pub(crate) struct EditCalculationOutcome {
    pub(crate) calculated: bool,
    pub(crate) changed_results_known: bool,
    pub(crate) problem: Option<String>,
    pub(crate) changed: Vec<ChangedResult>,
    pub(crate) changed_total: usize,
    pub(crate) new_errors: Vec<NewCellError>,
    pub(crate) changed_coords: Vec<SheetCellRef>,
}

fn edit_failure(touched: Vec<SheetCellRef>, reason: String) -> EditCalculationOutcome {
    EditCalculationOutcome {
        calculated: false,
        changed_results_known: false,
        problem: Some(reason),
        changed: Vec::new(),
        changed_total: 0,
        new_errors: Vec::new(),
        changed_coords: touched,
    }
}

fn collect_edit_outcome(
    spreadsheet: &Spreadsheet,
    engine: &Engine,
    touched: &[SheetCellRef],
    engine_changes: &[ChangedCell],
    baseline_known: bool,
) -> EditCalculationOutcome {
    let sheet_indices: HashMap<&str, usize> = spreadsheet
        .sheets
        .iter()
        .enumerate()
        .map(|(index, sheet)| (sheet.name.as_str(), index))
        .collect();
    let mut coords: Vec<(usize, CellRef)> =
        Vec::with_capacity(touched.len() + engine_changes.len());
    let mut errors: HashMap<(usize, CellRef), String> = HashMap::new();
    for item in touched {
        if let Some(&index) = sheet_indices.get(item.sheet.as_str()) {
            coords.push((index, item.cell));
        }
    }
    for change in engine_changes {
        let Some(&index) = sheet_indices.get(change.sheet.as_str()) else {
            continue;
        };
        coords.push((index, change.cell));
        if let Some(error) = &change.result.error {
            errors.insert((index, change.cell), error.clone());
        }
    }
    coords.sort_unstable();
    coords.dedup();
    let mut changed = Vec::new();
    let mut new_errors = Vec::new();
    let mut changed_coords = Vec::with_capacity(coords.len());
    for (index, cell) in coords {
        let Some(sheet) = spreadsheet.sheets.get(index) else {
            continue;
        };
        changed_coords.push(SheetCellRef {
            sheet: sheet.name.clone(),
            cell,
        });
        if changed.len() < MAX_CHANGED_RESULTS {
            let Ok(sheet_cell) = build_sheet_cell(sheet, engine, index as u32, cell) else {
                continue;
            };
            if let Some(error) = &sheet_cell.error
                && new_errors.len() < MAX_CHANGED_RESULTS
            {
                new_errors.push(NewCellError {
                    sheet: sheet.name.clone(),
                    cell,
                    error: error.clone(),
                });
            }
            changed.push(ChangedResult {
                sheet: sheet.name.clone(),
                cell,
                contents: sheet_cell.contents,
                displayed: sheet_cell.displayed,
                value_type: sheet_cell.value_type,
                error: sheet_cell.error,
                error_origin: sheet_cell.error_origin,
                error_detail: sheet_cell.error_detail,
                live: sheet_cell.live,
                calculated: sheet_cell.calculated,
                spilled: sheet_cell.spilled,
            });
        } else if new_errors.len() < MAX_CHANGED_RESULTS
            && let Some(error) = errors.get(&(index, cell))
        {
            new_errors.push(NewCellError {
                sheet: sheet.name.clone(),
                cell,
                error: error.clone(),
            });
        }
    }
    EditCalculationOutcome {
        calculated: true,
        changed_results_known: baseline_known,
        problem: None,
        changed_total: changed_coords.len(),
        changed,
        new_errors,
        changed_coords,
    }
}

impl SpreadsheetCalculations {
    /// Builds the after engine and compares results for a structural edit in
    /// the calculation worker with its time limit and large stack. It reuses the
    /// loaded old engine when available and returns the after engine for the reply.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_structural_edit(
        &self,
        old_digest: Option<Digest>,
        old_spreadsheet: Arc<Spreadsheet>,
        new_spreadsheet: Arc<Spreadsheet>,
        movement: ReferenceMove,
        rewrites: Vec<RewriteRecord>,
        restored_formulas: BTreeSet<(String, CellRef, bool)>,
        restored_cells: BTreeSet<(String, CellRef)>,
    ) -> StructuralCheckOutcome {
        let (old_engine, timezone, timeout) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.running_workers >= MAX_CALC_WORKERS {
                return StructuralCheckOutcome {
                    compared: false,
                    problem: Some(BUSY_REASON.to_owned()),
                    refusal: None,
                    after_engine: None,
                    changed: None,
                };
            }
            let old_engine = old_digest.and_then(|digest| {
                let ready = state
                    .entries
                    .get(&digest)
                    .is_some_and(|entry| matches!(entry.state, CalcState::Ready(_)));
                if ready {
                    match state.entries.remove(&digest).map(|entry| entry.state) {
                        Some(CalcState::Ready(engine)) => Some(engine),
                        _ => None,
                    }
                } else {
                    None
                }
            });
            state.running_workers += 1;
            #[cfg(test)]
            {
                state.spawned_workers += 1;
            }
            (old_engine, state.timezone.clone(), state.timeout)
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = Arc::clone(&self.inner);
        let spawned = std::thread::Builder::new()
            .name("rain-sheet-calc".to_owned())
            .stack_size(CALC_STACK_BYTES)
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let new_engine =
                        Box::new(Engine::new(Arc::clone(&new_spreadsheet), &timezone)?);
                    let old_engine = match old_engine {
                        Some(engine) => engine,
                        None => Box::new(Engine::new(Arc::clone(&old_spreadsheet), &timezone)?),
                    };
                    let changed =
                        diff_engines(&old_engine, &new_engine).map_err(EngineError::Failed)?;
                    match check_structural_results(
                        &old_engine,
                        &new_engine,
                        &old_spreadsheet,
                        &new_spreadsheet,
                        &movement,
                        &rewrites,
                        RestoredCheck {
                            formulas: &restored_formulas,
                            cells: &restored_cells,
                        },
                    ) {
                        Ok(()) => Ok((new_engine, changed)),
                        Err(failure) => Err(CheckWorkerError::Refuse(failure)),
                    }
                }))
                .unwrap_or_else(|payload| {
                    Err(CheckWorkerError::Engine(EngineError::Panicked(
                        panic_message(&*payload),
                    )))
                });
                finish_check_worker(&inner);
                let _ = tx.send(outcome);
            });
        if spawned.is_err() {
            finish_check_worker(&self.inner);
            return StructuralCheckOutcome {
                compared: false,
                problem: Some("Could not start Spreadsheet calculation worker".to_owned()),
                refusal: None,
                after_engine: None,
                changed: None,
            };
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok((after_engine, changed))) => StructuralCheckOutcome {
                compared: true,
                problem: None,
                refusal: None,
                after_engine: Some(after_engine),
                changed: Some(changed),
            },
            Ok(Err(CheckWorkerError::Refuse(failure))) => StructuralCheckOutcome {
                compared: true,
                problem: None,
                refusal: Some(failure),
                after_engine: None,
                changed: None,
            },
            Ok(Err(CheckWorkerError::Engine(error))) => StructuralCheckOutcome {
                compared: false,
                problem: Some(error.message()),
                refusal: None,
                after_engine: None,
                changed: None,
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => StructuralCheckOutcome {
                compared: false,
                problem: Some(TIMEOUT_REASON.to_owned()),
                refusal: None,
                after_engine: None,
                changed: None,
            },
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => StructuralCheckOutcome {
                compared: false,
                problem: Some("Spreadsheet calculation worker stopped".to_owned()),
                refusal: None,
                after_engine: None,
                changed: None,
            },
        }
    }

    /// Plans a sort from calculated results in a worker with the configured
    /// time limit. Refuses when results are not available.
    pub(crate) fn plan_sort_with_timeout(
        &self,
        spreadsheet: &Spreadsheet,
        op: &EditOp,
    ) -> Result<SortPlan, super::EditError> {
        let EditOp::Sort {
            sheet,
            range,
            columns,
            heading_row,
            restore: None,
            ..
        } = op
        else {
            return Err(super::EditError(
                "sort needs calculated results from the same revision".to_owned(),
            ));
        };
        let sheet_index = spreadsheet
            .sheets
            .iter()
            .position(|entry| entry.name == *sheet)
            .ok_or_else(|| super::EditError(format!("sheet '{sheet}' not found")))?
            as u32;
        let (timezone, timeout) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.running_workers >= MAX_CALC_WORKERS {
                return Err(super::EditError(format!(
                    "Cannot sort: calculated results are not available right now ({BUSY_REASON})."
                )));
            }
            state.running_workers += 1;
            (state.timezone.clone(), state.timeout)
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = Arc::clone(&self.inner);
        let spreadsheet = Arc::new(spreadsheet.clone());
        let sheet = sheet.clone();
        let columns = columns.clone();
        let range = *range;
        let heading_row = *heading_row;
        let spawned = std::thread::Builder::new()
            .name("rain-sheet-sort".to_owned())
            .stack_size(CALC_STACK_BYTES)
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let engine = Engine::new(Arc::clone(&spreadsheet), &timezone)
                        .map_err(|error| error.message())?;
                    let inputs = collect_sort_inputs(
                        &spreadsheet,
                        &engine,
                        sheet_index,
                        &sheet,
                        range,
                        heading_row,
                        &columns,
                    )
                    .map_err(|error| error.0)?;
                    plan_sort(&spreadsheet, &sheet, range, &columns, heading_row, &inputs)
                        .map_err(|error| error.0)
                }));
                finish_check_worker(&inner);
                let _ = tx.send(outcome);
            });
        if spawned.is_err() {
            finish_check_worker(&self.inner);
            return Err(super::EditError(
                "Cannot sort: could not start the Spreadsheet calculation worker.".to_owned(),
            ));
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(Ok(plan))) => Ok(plan),
            Ok(Ok(Err(reason))) => Err(super::EditError(reason)),
            Ok(Err(payload)) => Err(super::EditError(format!(
                "Cannot sort: calculated results are not available ({})",
                panic_message(&*payload)
            ))),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(super::EditError(format!(
                "Cannot sort: calculated results were not available in time ({TIMEOUT_REASON})."
            ))),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(super::EditError(
                "Cannot sort: the Spreadsheet calculation worker stopped before results were available."
                    .to_owned(),
            )),
        }
    }

    /// Applies resolved cell changes to the cached engine (or builds one when
    /// none is loaded) and recalculates off the caller's lock with a time limit.
    pub(crate) fn calculate_edit(&self, request: EditCalculationRequest) -> EditCalculationOutcome {
        let EditCalculationRequest {
            path,
            old_digest,
            new_digest,
            old_spreadsheet,
            new_spreadsheet,
            touched,
            changes,
            validator,
            structural,
            precomputed,
            skip_calculation_reason,
            style_only,
            number_format_ranges,
        } = request;
        if validator().as_ref() != Some(&new_digest) {
            return edit_failure(
                touched,
                "Spreadsheet changed before it could be calculated".to_owned(),
            );
        }
        if let Some(reason) = skip_calculation_reason {
            return edit_failure(touched, reason);
        }
        if style_only {
            return self.calculate_style_only(
                old_digest,
                new_digest,
                &old_spreadsheet,
                &new_spreadsheet,
                &number_format_ranges,
            );
        }
        if let Some(precomputed) = precomputed {
            let PrecomputedStructural {
                after_engine,
                changed,
            } = precomputed;
            let outcome =
                collect_edit_outcome(&new_spreadsheet, &after_engine, &touched, &changed, true);
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if old_digest != new_digest {
                state.entries.remove(&old_digest);
            }
            let tick = state.tick.wrapping_add(1);
            state.tick = tick;
            state.entries.insert(
                new_digest,
                CachedEntry {
                    last_used: tick,
                    state: CalcState::Ready(after_engine),
                    edit_changes: Vec::new(),
                    edit_results_known: true,
                },
            );
            return outcome;
        }
        let timeout = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timeout;
        let deadline = Instant::now() + timeout;
        let baseline_budget = (timeout >= Duration::from_millis(200))
            .then(|| (timeout / 2).min(Duration::from_millis(250)));
        let (job, old_engine, timezone, baseline_budget, cancel_token) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.running_workers >= MAX_CALC_WORKERS {
                drop(state);
                return edit_failure(touched, BUSY_REASON.to_owned());
            }
            let old_entry = state.entries.remove(&old_digest);
            let (old_engine, old_unusable) = match old_entry {
                Some(CachedEntry {
                    state: CalcState::Ready(engine),
                    ..
                }) => (Some(engine), false),
                Some(_) => (None, true),
                None => (None, false),
            };
            let baseline_budget = if old_unusable { None } else { baseline_budget };
            if old_digest != new_digest {
                state.entries.remove(&new_digest);
            }
            let job = state.next_job;
            state.next_job = state.next_job.wrapping_add(1);
            state.running_workers += 1;
            let cancel_token = register_job_locked(&mut state, Some(&path), job, true);
            let tick = state.tick.wrapping_add(1);
            state.tick = tick;
            let timezone = state.timezone.clone();
            state.entries.insert(
                new_digest,
                CachedEntry {
                    last_used: tick,
                    state: CalcState::Running { job },
                    edit_changes: Vec::new(),
                    edit_results_known: false,
                },
            );
            #[cfg(test)]
            {
                state.spawned_workers += 1;
            }
            (job, old_engine, timezone, baseline_budget, cancel_token)
        };
        Self::spawn_edit_worker(
            Arc::clone(&self.inner),
            new_digest,
            job,
            old_engine,
            old_spreadsheet,
            Arc::clone(&new_spreadsheet),
            changes,
            timezone,
            baseline_budget,
            Arc::clone(&validator),
            structural,
            number_format_ranges,
        );
        loop {
            if cancel_token.is_cancelled() {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                retire_job_locked(&mut state, job);
                drop(state);
                self.inner.ready.notify_all();
                return edit_failure(touched, CANCELLATION_REASON.to_owned());
            }
            if validator().as_ref() != Some(&new_digest) {
                return edit_failure(
                    touched,
                    "Spreadsheet changed while calculating results".to_owned(),
                );
            }
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let status = match state.entries.get(&new_digest) {
                Some(entry) => match &entry.state {
                    CalcState::Running { job: running } if *running == job => 0u8,
                    CalcState::Running { .. } => 3,
                    CalcState::Failed(reason) => {
                        let reason = reason.clone();
                        drop(state);
                        return edit_failure(touched, reason);
                    }
                    CalcState::Ready(_) => 1,
                    CalcState::Stale => 4,
                },
                None => 4,
            };
            match status {
                1 => {
                    let entry = state
                        .entries
                        .get_mut(&new_digest)
                        .expect("ready entry present");
                    let engine_changes = std::mem::take(&mut entry.edit_changes);
                    let known = entry.edit_results_known;
                    let outcome = match &entry.state {
                        CalcState::Ready(engine) => collect_edit_outcome(
                            &new_spreadsheet,
                            engine,
                            &touched,
                            &engine_changes,
                            known,
                        ),
                        _ => unreachable!(),
                    };
                    drop(state);
                    return outcome;
                }
                0 => {
                    let now = Instant::now();
                    if now >= deadline {
                        drop(state);
                        return edit_failure(touched, TIMEOUT_REASON.to_owned());
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    let slice = remaining.min(Duration::from_millis(20));
                    let (guard, _wait) = self
                        .inner
                        .ready
                        .wait_timeout(state, slice)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(guard);
                }
                _ => {
                    drop(state);
                    return edit_failure(
                        touched,
                        "Spreadsheet calculation result is no longer available".to_owned(),
                    );
                }
            }
        }
    }

    /// Handles formatting, column width and frozen-pane batches without evaluating formulas.
    /// Only cells whose resolved number format actually changed are read back.
    fn calculate_style_only(
        &self,
        old_digest: Digest,
        new_digest: Digest,
        old_spreadsheet: &Arc<Spreadsheet>,
        new_spreadsheet: &Arc<Spreadsheet>,
        ranges: &[ChangedRange],
    ) -> EditCalculationOutcome {
        let mut affected = affected_number_format_cells(old_spreadsheet, new_spreadsheet, ranges);
        let old_engine = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let old = state.entries.remove(&old_digest);
            if old_digest != new_digest {
                state.entries.remove(&new_digest);
            }
            match old {
                Some(CachedEntry {
                    state: CalcState::Ready(engine),
                    ..
                }) => Some(engine),
                _ => None,
            }
        };
        if let Some(engine) = &old_engine
            && let Ok(spilled) = engine.spilled_cells()
        {
            for (sheet_index, cell, anchor) in spilled {
                let Some(sheet_name) = engine.sheet_name(sheet_index) else {
                    continue;
                };
                let old_sheet = old_spreadsheet
                    .sheets
                    .iter()
                    .find(|sheet| sheet.name.eq_ignore_ascii_case(sheet_name));
                let new_sheet = new_spreadsheet
                    .sheets
                    .iter()
                    .find(|sheet| sheet.name.eq_ignore_ascii_case(sheet_name));
                let old_format =
                    old_sheet.and_then(|sheet| effective_spill_number_format(sheet, cell, anchor));
                let new_format =
                    new_sheet.and_then(|sheet| effective_spill_number_format(sheet, cell, anchor));
                if old_format != new_format {
                    affected.push((sheet_name.to_owned(), cell));
                }
            }
        }
        affected.sort_by(|a, b| {
            (a.0.as_str(), a.1.row, a.1.column).cmp(&(b.0.as_str(), b.1.row, b.1.column))
        });
        affected.dedup();
        if affected.is_empty() {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(engine) = old_engine {
                let tick = state.tick.wrapping_add(1);
                state.tick = tick;
                state.entries.insert(
                    new_digest,
                    CachedEntry {
                        last_used: tick,
                        state: CalcState::Ready(engine),
                        edit_changes: Vec::new(),
                        edit_results_known: true,
                    },
                );
            }
            return EditCalculationOutcome {
                calculated: true,
                changed_results_known: true,
                problem: None,
                changed: Vec::new(),
                changed_total: 0,
                new_errors: Vec::new(),
                changed_coords: Vec::new(),
            };
        }
        let touched: Vec<SheetCellRef> = affected
            .iter()
            .map(|(sheet, cell)| SheetCellRef {
                sheet: sheet.clone(),
                cell: *cell,
            })
            .collect();
        let Some(mut engine) = old_engine else {
            return EditCalculationOutcome {
                calculated: true,
                changed_results_known: false,
                problem: None,
                changed: Vec::new(),
                changed_total: touched.len(),
                new_errors: Vec::new(),
                changed_coords: touched,
            };
        };
        if let Err(error) = engine.apply_format_styles(new_spreadsheet, ranges) {
            return edit_failure(touched, error.message());
        }
        if let Err(error) = engine.sync_spill_formats(new_spreadsheet) {
            return edit_failure(touched, EngineError::Failed(error).message());
        }
        for (sheet, cell) in &affected {
            if let Err(error) = engine.refresh_baseline_at(sheet, *cell) {
                return edit_failure(touched, error.message());
            }
        }
        let outcome = collect_edit_outcome(new_spreadsheet, &engine, &touched, &[], true);
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tick = state.tick.wrapping_add(1);
        state.tick = tick;
        state.entries.insert(
            new_digest,
            CachedEntry {
                last_used: tick,
                state: CalcState::Ready(engine),
                edit_changes: Vec::new(),
                edit_results_known: true,
            },
        );
        outcome
    }

    /// Calculates displayed values for the background search index without
    /// triggering volatile recalculation or blocking on the vault lock.
    pub(crate) fn calculate_index_cells(
        &self,
        snapshot: &SpreadsheetDisplaySnapshot,
        mode: &IndexCalcMode,
    ) -> IndexCalcOutcome {
        self.calculate_index_cells_with_limit(snapshot, mode, None)
    }

    /// Same as [`Self::calculate_index_cells`] with an optional smaller wait budget.
    pub(crate) fn calculate_index_cells_with_limit(
        &self,
        snapshot: &SpreadsheetDisplaySnapshot,
        mode: &IndexCalcMode,
        limit: Option<Duration>,
    ) -> IndexCalcOutcome {
        let digest = snapshot.digest;
        let validator = &snapshot.validator;
        if validator().as_ref() != Some(&digest) {
            return IndexCalcOutcome::FileChanged;
        }
        let configured = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .timeout;
        let timeout = limit.map_or(configured, |limit| limit.min(configured));
        let deadline = Instant::now() + timeout;
        loop {
            if validator().as_ref() != Some(&digest) {
                return IndexCalcOutcome::FileChanged;
            }
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tick = state.tick.wrapping_add(1);
            state.tick = tick;
            if let Some(entry) = state.entries.get_mut(&digest) {
                entry.last_used = tick;
            }
            let current = state.entries.get(&digest).map(|entry| &entry.state);
            match current {
                None => {
                    if state.running_workers >= MAX_CALC_WORKERS {
                        return IndexCalcOutcome::Failed;
                    }
                    let job = state.next_job;
                    state.next_job = state.next_job.wrapping_add(1);
                    state.running_workers += 1;
                    register_job_locked(&mut state, Some(&snapshot.path), job, false);
                    state.tick = state.tick.wrapping_add(1);
                    let tick = state.tick;
                    let timezone = state.timezone.clone();
                    state.entries.insert(
                        digest,
                        CachedEntry {
                            last_used: tick,
                            state: CalcState::Running { job },
                            edit_changes: Vec::new(),
                            edit_results_known: false,
                        },
                    );
                    #[cfg(test)]
                    {
                        state.spawned_workers += 1;
                    }
                    drop(state);
                    Self::spawn_build_worker(
                        Arc::clone(&self.inner),
                        digest,
                        job,
                        Arc::clone(&snapshot.spreadsheet),
                        timezone,
                        Arc::clone(&snapshot.validator),
                    );
                    continue;
                }
                Some(CalcState::Stale) => {
                    state.entries.remove(&digest);
                    continue;
                }
                Some(CalcState::Failed(_reason)) => {
                    return IndexCalcOutcome::Failed;
                }
                Some(CalcState::Running { job }) => {
                    let cancelled = state
                        .job_tokens
                        .get(job)
                        .is_some_and(CalcCancelToken::is_cancelled);
                    if cancelled {
                        let job = *job;
                        retire_job_locked(&mut state, job);
                        return IndexCalcOutcome::Failed;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return IndexCalcOutcome::Failed;
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    let slice = remaining.min(Duration::from_millis(20));
                    let (guard, _wait) = self
                        .inner
                        .ready
                        .wait_timeout(state, slice)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    drop(guard);
                    continue;
                }
                Some(CalcState::Ready(engine)) => {
                    let collected = collect_index_updates(&snapshot.spreadsheet, engine, mode);
                    if validator().as_ref() != Some(&digest) {
                        return IndexCalcOutcome::FileChanged;
                    }
                    drop(state);
                    return match collected {
                        Ok(updates) => IndexCalcOutcome::Cells(updates),
                        Err(_error) => IndexCalcOutcome::Failed,
                    };
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_edit_worker(
        inner: Arc<Inner>,
        digest: Digest,
        job: u64,
        old_engine: Option<Box<Engine>>,
        old_spreadsheet: Arc<Spreadsheet>,
        new_spreadsheet: Arc<Spreadsheet>,
        changes: Vec<EditCellChange>,
        timezone: String,
        baseline_budget: Option<Duration>,
        validator: Validator,
        structural: bool,
        number_format_ranges: Vec<ChangedRange>,
    ) {
        let worker_inner = Arc::clone(&inner);
        let spawned = std::thread::Builder::new()
            .name("rain-sheet-calc".to_owned())
            .stack_size(CALC_STACK_BYTES)
            .spawn(move || {
                #[cfg(test)]
                wait_on_worker_gate(&worker_inner);
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    if structural {
                        let new_engine =
                            Box::new(Engine::new(Arc::clone(&new_spreadsheet), &timezone)?);
                        let old_engine_box = match old_engine {
                            Some(engine) => engine,
                            None => Box::new(Engine::new(Arc::clone(&old_spreadsheet), &timezone)?),
                        };
                        let changed = diff_engines(&old_engine_box, &new_engine)
                            .map_err(EngineError::Failed)?;
                        return Ok((new_engine, changed, true));
                    }
                    if let Some(mut engine) = old_engine {
                        if !number_format_ranges.is_empty() {
                            engine.apply_format_styles(&new_spreadsheet, &number_format_ranges)?;
                        }
                        for change in &changes {
                            match &change.value {
                                Some(value) => {
                                    engine.set_cell(&change.sheet, change.cell, value)?
                                }
                                None => engine.clear_cell(&change.sheet, change.cell)?,
                            }
                            let style = ChangedRange {
                                sheet: change.sheet.clone(),
                                range: CellRange {
                                    start: change.cell,
                                    end: change.cell,
                                },
                            };
                            engine.apply_format_styles(&new_spreadsheet, &[style])?;
                        }
                        let changed = engine.recalculate(&new_spreadsheet)?;
                        return Ok((engine, changed, true));
                    }
                    if let Some(budget) = baseline_budget {
                        // No engine was loaded for the previous revision; try to
                        // build its baseline briefly so formula results that
                        // changed can be reported without risking a slow repair.
                        let (tx, rx) = std::sync::mpsc::channel();
                        let old_for_thread = Arc::clone(&old_spreadsheet);
                        let timezone_for_thread = timezone.clone();
                        if std::thread::Builder::new()
                            .name("rain-sheet-calc".to_owned())
                            .stack_size(CALC_STACK_BYTES)
                            .spawn(move || {
                                let _ = tx.send(Engine::new(old_for_thread, &timezone_for_thread));
                            })
                            .is_ok()
                            && let Ok(Ok(mut engine)) = rx.recv_timeout(budget)
                        {
                            if !number_format_ranges.is_empty() {
                                engine
                                    .apply_format_styles(&new_spreadsheet, &number_format_ranges)?;
                            }
                            for change in &changes {
                                match &change.value {
                                    Some(value) => {
                                        engine.set_cell(&change.sheet, change.cell, value)?
                                    }
                                    None => engine.clear_cell(&change.sheet, change.cell)?,
                                }
                                let style = ChangedRange {
                                    sheet: change.sheet.clone(),
                                    range: CellRange {
                                        start: change.cell,
                                        end: change.cell,
                                    },
                                };
                                engine.apply_format_styles(&new_spreadsheet, &[style])?;
                            }
                            let changed = engine.recalculate(&new_spreadsheet)?;
                            return Ok((Box::new(engine), changed, true));
                        }
                    }
                    let engine = Engine::new(Arc::clone(&new_spreadsheet), &timezone)?;
                    Ok((Box::new(engine), Vec::new(), false))
                }))
                .unwrap_or_else(|payload| Err(EngineError::Panicked(panic_message(&*payload))));
                let current = validator();
                let (next, edit_changes) = match outcome {
                    Ok((engine, changed, known)) if current.as_ref() == Some(&digest) => {
                        (Some(CalcState::Ready(engine)), Some((changed, known)))
                    }
                    Ok(_) => (Some(CalcState::Stale), None),
                    Err(error) if current.as_ref() == Some(&digest) => {
                        (Some(CalcState::Failed(error.message())), None)
                    }
                    Err(_) => (Some(CalcState::Stale), None),
                };
                complete_job(&worker_inner, digest, job, next, edit_changes);
            });
        if spawned.is_err() {
            complete_job(
                &inner,
                digest,
                job,
                Some(CalcState::Failed(
                    "Could not start Spreadsheet calculation worker".to_owned(),
                )),
                None,
            );
        }
    }
}

fn collect_index_updates(
    spreadsheet: &Spreadsheet,
    engine: &Engine,
    mode: &IndexCalcMode,
) -> Result<Vec<IndexedDisplayUpdate>, EngineError> {
    let mut updates = Vec::new();
    match mode {
        IndexCalcMode::All => {
            for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
                let mut coords: BTreeSet<CellRef> = sheet.cells.keys().copied().collect();
                coords.extend(sheet.kept_values.keys().copied());
                let occupied = engine
                    .all_occupied_cells(index as u32)
                    .map_err(EngineError::Failed)?;
                coords.extend(occupied);
                for cell in coords {
                    let built = build_sheet_cell(sheet, engine, index as u32, cell)
                        .map_err(EngineError::Failed)?;
                    updates.push(IndexedDisplayUpdate {
                        sheet: sheet.name.clone(),
                        cell,
                        displayed: built.displayed,
                    });
                }
            }
        }
        IndexCalcMode::Ranges(ranges) => {
            for (index, sheet) in spreadsheet.sheets.iter().enumerate() {
                let sheet_ranges: Vec<CellRange> = ranges
                    .iter()
                    .filter(|range| range.sheet == sheet.name)
                    .map(|range| range.range)
                    .collect();
                if sheet_ranges.is_empty() {
                    continue;
                }
                let mut coords: BTreeSet<CellRef> = BTreeSet::new();
                for cell in sheet.cells.keys().chain(sheet.kept_values.keys()) {
                    if sheet_ranges.iter().any(|range| range.contains(*cell)) {
                        coords.insert(*cell);
                    }
                }
                for range in &sheet_ranges {
                    let occupied = engine
                        .occupied_cells(index as u32, *range)
                        .map_err(EngineError::Failed)?;
                    coords.extend(occupied);
                }
                for cell in coords {
                    let built = build_sheet_cell(sheet, engine, index as u32, cell)
                        .map_err(EngineError::Failed)?;
                    updates.push(IndexedDisplayUpdate {
                        sheet: sheet.name.clone(),
                        cell,
                        displayed: built.displayed,
                    });
                }
            }
        }
    }
    Ok(updates)
}

fn complete_job(
    inner: &Arc<Inner>,
    digest: Digest,
    job: u64,
    next_state: Option<CalcState>,
    edit_changes: Option<(Vec<ChangedCell>, bool)>,
) {
    let mut state = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tick = state.tick.wrapping_add(1);
    state.tick = tick;
    if let Some(entry) = state.entries.get_mut(&digest)
        && matches!(entry.state, CalcState::Running { job: running } if running == job)
    {
        entry.state = next_state.unwrap_or(CalcState::Stale);
        entry.last_used = tick;
        if let Some((changes, known)) = edit_changes {
            entry.edit_changes = changes;
            entry.edit_results_known = known;
        }
    }
    if state.active_jobs.remove(&job) {
        state.running_workers = state.running_workers.saturating_sub(1);
    }
    state.job_tokens.remove(&job);
    for jobs in state.path_jobs.values_mut() {
        jobs.retain(|mapped| *mapped != job);
    }
    state.path_jobs.retain(|_, jobs| !jobs.is_empty());
    while state.entries.len() > MAX_CACHED_CALCULATIONS {
        let oldest = state
            .entries
            .iter()
            .filter(|(_, entry)| !matches!(entry.state, CalcState::Running { .. }))
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(digest, _)| *digest);
        let Some(oldest) = oldest else {
            break;
        };
        state.entries.remove(&oldest);
    }
    inner.ready.notify_all();
}

fn read_ready(
    engine: &Engine,
    sheet: &Sheet,
    sheet_index: u32,
    range: Option<CellRange>,
    from: Option<CellRef>,
    limit: usize,
) -> Result<(CellRange, CellPage), EngineError> {
    let chosen_range = match range {
        Some(range) => range,
        None => calculated_used_range(sheet, engine, sheet_index)?
            .unwrap_or_else(|| CellRange::single(CellRef::new(1, 1))),
    };
    let page = read_cells_with_engine(sheet, engine, sheet_index, chosen_range, from, limit)?;
    Ok((chosen_range, page))
}

fn failure(
    path: &SpreadsheetPath,
    spreadsheet: &Spreadsheet,
    sheet_index: u32,
    query: CalcQuery,
    reason: String,
) -> CalcReadOutcome {
    match query {
        CalcQuery::Stats { range } => {
            let sheet = spreadsheet
                .sheets
                .get(sheet_index as usize)
                .map(|sheet| sheet.name.clone())
                .unwrap_or_default();
            CalcReadOutcome::Stats(Box::new(SpreadsheetStats {
                path: path.clone(),
                sheet,
                range,
                sum: 0.0,
                average: None,
                count: 0,
                numeric_count: 0,
                problem: None,
                text: None,
                calculation_problem: Some(reason),
            }))
        }
        CalcQuery::Edge { from, direction } => {
            let sheet = spreadsheet
                .sheets
                .get(sheet_index as usize)
                .map(|sheet| sheet.name.clone())
                .unwrap_or_default();
            CalcReadOutcome::Edge(Box::new(SpreadsheetEdge {
                path: path.clone(),
                sheet,
                from,
                direction,
                target: from,
                problem: None,
                text: None,
                calculation_problem: Some(reason),
            }))
        }
        CalcQuery::Cells { range, from, limit } => {
            match spreadsheet.sheets.get(sheet_index as usize) {
                Some(sheet) => CalcReadOutcome::Cells(uncalculated_cells(
                    path.clone(),
                    sheet,
                    range,
                    from,
                    limit,
                    reason,
                )),
                None => CalcReadOutcome::Cells(SpreadsheetCells {
                    path: path.clone(),
                    sheet: String::new(),
                    range: range.unwrap_or(CellRange::single(CellRef::new(1, 1))),
                    cells: Vec::new(),
                    next: None,
                    problem: Some(super::SpreadsheetParseError {
                        line: 0,
                        message: reason.clone(),
                    }),
                    text: None,
                    calculation_problem: Some(reason),
                }),
            }
        }
        CalcQuery::Errors { .. } => {
            let sheet = spreadsheet
                .sheets
                .get(sheet_index as usize)
                .map(|sheet| sheet.name.clone())
                .unwrap_or_default();
            CalcReadOutcome::Errors(Box::new(super::SpreadsheetErrors {
                path: path.clone(),
                sheet,
                cells: Vec::new(),
                problem: None,
                text: None,
                calculation_problem: Some(reason),
            }))
        }
        CalcQuery::Clipboard { .. } => CalcReadOutcome::Clipboard(Err(reason)),
    }
}

/// Detects the server's own IANA time zone, falling back to UTC.
pub(crate) fn local_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim().trim_start_matches(':');
        if !tz.is_empty() {
            if let Some(name) = zone_from_path(tz) {
                return name;
            }
            return tz.to_owned();
        }
    }
    if let Ok(path) = std::fs::canonicalize("/etc/localtime")
        && let Some(name) = zone_from_path(&path.to_string_lossy())
    {
        return name;
    }
    if let Ok(tz) = std::fs::read_to_string("/etc/timezone") {
        let tz = tz.trim();
        if !tz.is_empty() {
            return tz.to_owned();
        }
    }
    "UTC".to_owned()
}

fn zone_from_path(path: &str) -> Option<String> {
    let marker = "zoneinfo/";
    let index = path.find(marker)?;
    let name = path[index + marker.len()..].trim_matches('/');
    if name.is_empty() || name.contains("..") {
        None
    } else {
        Some(name.to_owned())
    }
}

/// A Spreadsheet read prepared before calculation, so the vault lock can be released.
pub struct PreparedSpreadsheetRead {
    kind: PreparedKind,
}

enum PreparedKind {
    Immediate(Box<SpreadsheetCells>),
    ImmediateStats(Box<SpreadsheetStats>),
    ImmediateEdge(Box<SpreadsheetEdge>),
    ImmediateErrors(Box<super::SpreadsheetErrors>),
    Calculate(Box<PreparedCalculation>),
}

struct PreparedCalculation {
    calculations: Arc<SpreadsheetCalculations>,
    request: CalcRequest,
}

struct CalcRequest {
    path: SpreadsheetPath,
    digest: Digest,
    spreadsheet: Arc<Spreadsheet>,
    sheet_index: u32,
    query: CalcQuery,
    validator: Validator,
}

/// How many times a prepared read retries when the file changes during calculation.
pub const PREPARED_READ_ATTEMPTS: usize = 8;

/// What pulling the expected value out of a prepared read produced.
pub enum PreparedReadSelection<T> {
    Value(T),
    Retry,
    Unexpected,
}

/// Outcome of running a prepared Spreadsheet read.
pub enum PreparedSpreadsheetReadOutcome {
    /// Calculated cells or a calculation failure with stored contents.
    Cells(SpreadsheetCells),
    /// Selection sum, average and count over a range.
    Stats(SpreadsheetStats),
    /// Keyboard data-edge destination.
    Edge(SpreadsheetEdge),
    /// First few formula errors in a Sheet.
    Errors(super::SpreadsheetErrors),
    /// Compact copy snapshot, or why spilled results could not be calculated.
    Clipboard(Result<ClipboardBlock, String>),
    /// The file changed during calculation; discard and prepare it again.
    FileChanged,
}

pub(crate) fn calculate_cells_once(
    spreadsheet: Arc<Spreadsheet>,
    sheet_index: u32,
    range: CellRange,
    from: Option<CellRef>,
    limit: usize,
) -> Result<CellPage, super::SpreadsheetParseError> {
    let calculations = SpreadsheetCalculations::new(DEFAULT_TIMEOUT, local_timezone());
    let digest: Digest = [0; 32];
    let validator: Validator = Arc::new(move || Some(digest));
    let path = SpreadsheetPath::new("Spreadsheet.sheet")
        .map_err(|error| super::SpreadsheetParseError::calculation(error.to_string()))?;
    match calculations.read(CalcRequest {
        path,
        digest,
        spreadsheet,
        sheet_index,
        query: CalcQuery::Cells {
            range: Some(range),
            from,
            limit,
        },
        validator,
    }) {
        CalcReadOutcome::Cells(cells) => {
            if let Some(reason) = cells.calculation_problem {
                Err(super::SpreadsheetParseError::calculation(reason))
            } else {
                Ok(CellPage {
                    cells: cells.cells,
                    next: cells.next,
                })
            }
        }
        CalcReadOutcome::Stats(_)
        | CalcReadOutcome::Edge(_)
        | CalcReadOutcome::Errors(_)
        | CalcReadOutcome::Clipboard(_) => {
            unreachable!("cell read requested another query")
        }
        CalcReadOutcome::FileChanged => Err(super::SpreadsheetParseError::calculation(
            "Spreadsheet changed while calculating",
        )),
    }
}

impl PreparedSpreadsheetRead {
    /// Runs the read and pulls out the expected reply; a file change asks for a retry.
    #[must_use]
    pub fn select<T>(
        self,
        select: impl FnOnce(PreparedSpreadsheetReadOutcome) -> PreparedReadSelection<T>,
    ) -> PreparedReadSelection<T> {
        match self.read() {
            PreparedSpreadsheetReadOutcome::FileChanged => PreparedReadSelection::Retry,
            outcome => select(outcome),
        }
    }

    pub(crate) fn immediate(cells: SpreadsheetCells) -> Self {
        Self {
            kind: PreparedKind::Immediate(Box::new(cells)),
        }
    }

    pub(crate) fn immediate_stats(stats: SpreadsheetStats) -> Self {
        Self {
            kind: PreparedKind::ImmediateStats(Box::new(stats)),
        }
    }

    pub(crate) fn immediate_edge(edge: SpreadsheetEdge) -> Self {
        Self {
            kind: PreparedKind::ImmediateEdge(Box::new(edge)),
        }
    }

    pub(crate) fn immediate_errors(errors: super::SpreadsheetErrors) -> Self {
        Self {
            kind: PreparedKind::ImmediateErrors(Box::new(errors)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn calculation(
        calculations: Arc<SpreadsheetCalculations>,
        path: SpreadsheetPath,
        digest: Digest,
        spreadsheet: Arc<Spreadsheet>,
        sheet_index: u32,
        query: CalcQuery,
        validator: Validator,
    ) -> Self {
        Self {
            kind: PreparedKind::Calculate(Box::new(PreparedCalculation {
                calculations,
                request: CalcRequest {
                    path,
                    digest,
                    spreadsheet,
                    sheet_index,
                    query,
                    validator,
                },
            })),
        }
    }

    /// Runs the calculation with the configured time limit.
    #[must_use]
    pub fn read(self) -> PreparedSpreadsheetReadOutcome {
        match self.kind {
            PreparedKind::Immediate(cells) => PreparedSpreadsheetReadOutcome::Cells(*cells),
            PreparedKind::ImmediateStats(stats) => PreparedSpreadsheetReadOutcome::Stats(*stats),
            PreparedKind::ImmediateEdge(edge) => PreparedSpreadsheetReadOutcome::Edge(*edge),
            PreparedKind::ImmediateErrors(errors) => {
                PreparedSpreadsheetReadOutcome::Errors(*errors)
            }
            PreparedKind::Calculate(prepared) => {
                let PreparedCalculation {
                    calculations,
                    request,
                } = *prepared;
                match calculations.read(request) {
                    CalcReadOutcome::Cells(cells) => PreparedSpreadsheetReadOutcome::Cells(cells),
                    CalcReadOutcome::Stats(stats) => PreparedSpreadsheetReadOutcome::Stats(*stats),
                    CalcReadOutcome::Edge(edge) => PreparedSpreadsheetReadOutcome::Edge(*edge),
                    CalcReadOutcome::Errors(errors) => {
                        PreparedSpreadsheetReadOutcome::Errors(*errors)
                    }
                    CalcReadOutcome::Clipboard(result) => {
                        PreparedSpreadsheetReadOutcome::Clipboard(result)
                    }
                    CalcReadOutcome::FileChanged => PreparedSpreadsheetReadOutcome::FileChanged,
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::spreadsheet::{CellValue, Sheet};

    fn test_calculation(
        spreadsheet: Arc<Spreadsheet>,
        validator: Validator,
        calculations: &SpreadsheetCalculations,
        digest: Digest,
    ) -> CalcReadOutcome {
        let path = SpreadsheetPath::new("Test.sheet").expect("path");
        calculations.read(CalcRequest {
            path,
            digest,
            spreadsheet,
            sheet_index: 0,
            query: CalcQuery::Cells {
                range: None,
                from: None,
                limit: 2000,
            },
            validator,
        })
    }

    fn sheet_with_formula(formula: &str) -> Arc<Spreadsheet> {
        let mut sheet = Sheet::new("S");
        sheet.cells.insert(
            CellRef::parse_a1("A1").expect("cell"),
            CellValue::Text("plain".into()),
        );
        sheet.cells.insert(
            CellRef::parse_a1("A2").expect("cell"),
            CellValue::Number(42.0),
        );
        sheet.cells.insert(
            CellRef::parse_a1("A3").expect("cell"),
            CellValue::Formula(formula.into()),
        );
        Arc::new(Spreadsheet::new(vec![sheet]))
    }

    #[test]
    fn panicking_model_is_discarded_and_not_reused() {
        let calculations = SpreadsheetCalculations::new(DEFAULT_TIMEOUT, "UTC".into());
        let digest: Digest = [7; 32];
        let validator: Validator = Arc::new(move || Some(digest));
        let spreadsheet = sheet_with_formula("=TEXT(LAMBDA(x,x),\"0\")");
        for _ in 0..2 {
            match test_calculation(
                Arc::clone(&spreadsheet),
                Arc::clone(&validator),
                &calculations,
                digest,
            ) {
                CalcReadOutcome::Cells(cells) => {
                    assert!(cells.problem.is_none());
                    let reason = cells.calculation_problem.as_deref().expect("panic reason");
                    assert!(reason.contains("formula engine failed"), "{reason}");
                    assert_eq!(cells.cells.len(), 3);
                }
                CalcReadOutcome::Stats(_)
                | CalcReadOutcome::Edge(_)
                | CalcReadOutcome::Errors(_)
                | CalcReadOutcome::Clipboard(_) => {
                    panic!("unexpected query")
                }
                CalcReadOutcome::FileChanged => panic!("unexpected file change"),
            }
        }
        assert_eq!(calculations.spawned_workers(), 1);
        assert!(calculations.failed_entry(digest));
    }

    #[test]
    fn timeout_is_configurable_and_read_back() {
        let calculations = SpreadsheetCalculations::new(DEFAULT_TIMEOUT, "UTC".into());
        assert_eq!(calculations.timeout(), DEFAULT_TIMEOUT);
        calculations.set_timeout(Duration::from_millis(25));
        assert_eq!(calculations.timeout(), Duration::from_millis(25));
    }

    #[test]
    fn same_contents_never_starts_a_second_worker() {
        let calculations = SpreadsheetCalculations::new(Duration::from_millis(5), "UTC".into());
        let digest: Digest = [9; 32];
        let validator: Validator = Arc::new(move || Some(digest));
        let spreadsheet = sheet_with_formula(
            "=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)",
        );
        for _ in 0..2 {
            match test_calculation(
                Arc::clone(&spreadsheet),
                Arc::clone(&validator),
                &calculations,
                digest,
            ) {
                CalcReadOutcome::Cells(cells) => {
                    let reason = cells.calculation_problem.as_deref().expect("timed out");
                    assert!(reason.contains("took too long to calculate"), "{reason}");
                }
                CalcReadOutcome::Stats(_)
                | CalcReadOutcome::Edge(_)
                | CalcReadOutcome::Errors(_)
                | CalcReadOutcome::Clipboard(_) => {
                    panic!("unexpected query")
                }
                CalcReadOutcome::FileChanged => panic!("unexpected file change"),
            }
        }
        assert_eq!(calculations.spawned_workers(), 1);
    }

    #[test]
    fn limits_concurrent_workers_and_rejects_when_full() {
        let calculations = SpreadsheetCalculations::new(Duration::from_millis(1), "UTC".into());
        let spreadsheet = sheet_with_formula(
            "=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)",
        );
        for index in 0..3u8 {
            let digest: Digest = [20 + index; 32];
            let validator: Validator = Arc::new(move || Some(digest));
            match test_calculation(Arc::clone(&spreadsheet), validator, &calculations, digest) {
                CalcReadOutcome::Cells(cells) => {
                    let reason = cells.calculation_problem.as_deref().expect("timed out");
                    assert!(reason.contains("took too long"), "{reason}");
                }
                CalcReadOutcome::Stats(_)
                | CalcReadOutcome::Edge(_)
                | CalcReadOutcome::Errors(_)
                | CalcReadOutcome::Clipboard(_) => {
                    panic!("unexpected query")
                }
                CalcReadOutcome::FileChanged => panic!("unexpected file change"),
            }
        }
        assert_eq!(calculations.spawned_workers(), 3);
        let digest: Digest = [99; 32];
        let validator: Validator = Arc::new(move || Some(digest));
        match test_calculation(spreadsheet, validator, &calculations, digest) {
            CalcReadOutcome::Cells(cells) => {
                let reason = cells
                    .calculation_problem
                    .as_deref()
                    .expect("capacity reported");
                assert!(reason.contains("Too many Spreadsheets"), "{reason}");
            }
            CalcReadOutcome::Stats(_)
            | CalcReadOutcome::Edge(_)
            | CalcReadOutcome::Errors(_)
            | CalcReadOutcome::Clipboard(_) => {
                panic!("unexpected query")
            }
            CalcReadOutcome::FileChanged => panic!("unexpected file change"),
        }
        assert_eq!(calculations.spawned_workers(), 3);
    }
    #[test]
    fn changed_file_drops_the_worker_result() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let calculations = SpreadsheetCalculations::new(Duration::from_millis(5), "UTC".into());
        let digest: Digest = [3; 32];
        let other: Digest = [4; 32];
        let changed = Arc::new(AtomicBool::new(false));
        let changed_for_validator = Arc::clone(&changed);
        let validator: Validator = Arc::new(move || {
            Some(if changed_for_validator.load(Ordering::SeqCst) {
                other
            } else {
                digest
            })
        });
        let spreadsheet = sheet_with_formula(
            "=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)",
        );
        match test_calculation(
            Arc::clone(&spreadsheet),
            Arc::clone(&validator),
            &calculations,
            digest,
        ) {
            CalcReadOutcome::Cells(cells) => {
                assert!(cells.calculation_problem.is_some());
            }
            CalcReadOutcome::Stats(_)
            | CalcReadOutcome::Edge(_)
            | CalcReadOutcome::Errors(_)
            | CalcReadOutcome::Clipboard(_) => {
                panic!("unexpected query")
            }
            CalcReadOutcome::FileChanged => panic!("should have timed out first"),
        }
        changed.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(2);
        while calculations.entry_is_running(digest) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !calculations.entry_is_running(digest),
            "worker should finish"
        );
        assert!(
            !calculations.entry_is_ready(digest),
            "result for changed file must be dropped"
        );
    }

    #[test]
    fn changed_file_rejects_prepared_snapshot() {
        let calculations = SpreadsheetCalculations::new(DEFAULT_TIMEOUT, "UTC".into());
        let digest: Digest = [1; 32];
        let validator: Validator = Arc::new(|| Some([2; 32]));
        let spreadsheet = sheet_with_formula("=1+1");
        assert!(matches!(
            test_calculation(spreadsheet, validator, &calculations, digest),
            CalcReadOutcome::FileChanged
        ));
        assert_eq!(calculations.spawned_workers(), 0);
    }

    #[test]
    fn compact_changed_ranges_groups_100_000_cells_into_few_ranges() {
        use crate::spreadsheet::{SheetCellRef, compact_changed_ranges};
        let coords: Vec<SheetCellRef> = (1..=100_000u32)
            .map(|row| SheetCellRef {
                sheet: "Big".into(),
                cell: CellRef::new(row, 1),
            })
            .collect();
        let ranges = compact_changed_ranges(&coords);
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].range.to_string(), "A1:A100000");

        // A checkerboard collapses to bounded compact ranges instead of one entry per cell.
        let mut scattered = Vec::new();
        for row in 1..=90u32 {
            for column in 1..=90u32 {
                if (row + column) % 2 == 0 {
                    scattered.push(SheetCellRef {
                        sheet: "Big".into(),
                        cell: CellRef::new(row, column),
                    });
                }
            }
        }
        let ranges = compact_changed_ranges(&scattered);
        assert!(ranges.len() <= 256, "too many ranges: {}", ranges.len());
        assert!(!ranges.is_empty());
    }
    #[test]
    fn warm_and_fresh_engines_match_after_each_step_of_a_random_run() {
        use crate::SpreadsheetRevision;
        use crate::spreadsheet::{
            CellFormat, ColumnWidth, EditBatch, EditOp, FormatRange, FrozenPanes, SortColumn,
            SortDirection, engine::Engine,
        };
        use std::collections::BTreeMap;
        let mut sheet = Sheet::new("Data");
        for row in 1..=5u32 {
            sheet
                .cells
                .insert(CellRef::new(row, 1), CellValue::Number(row as f64));
        }
        let mut calc = Sheet::new("Calc");
        calc.cells.insert(
            CellRef::parse_a1("B1").unwrap(),
            CellValue::Formula("=SUM(Data!A1:A5)".into()),
        );
        calc.cells.insert(
            CellRef::parse_a1("B2").unwrap(),
            CellValue::Formula("=AVERAGE(Data!A1:A5)".into()),
        );
        calc.cells.insert(
            CellRef::parse_a1("B3").unwrap(),
            CellValue::Formula("=Data!A1+1".into()),
        );
        let mut spreadsheet = Spreadsheet::new(vec![sheet, calc]);
        let calculations = SpreadsheetCalculations::new(DEFAULT_TIMEOUT, "UTC".into());
        let current_digest = Arc::new(std::sync::Mutex::new([0u8; 32]));
        let digest_slot = Arc::clone(&current_digest);
        let validator: Validator = Arc::new(move || Some(*digest_slot.lock().expect("digest")));
        let mut digest = [0u8; 32];
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for step in 0..120u32 {
            let pick = next() % 12;
            let sheet_name = if pick < 3 { "Calc" } else { "Data" };
            let op = match pick {
                0..=3 => {
                    let row = (next() % 5) as u32 + 1;
                    let col = if sheet_name == "Calc" {
                        (next() % 3) as u32 + 2
                    } else {
                        1
                    };
                    let value: crate::CellInput = if sheet_name == "Calc" {
                        match next() % 3 {
                            0 => ((next() % 20) as f64).into(),
                            1 => "=Data!A1+2".into(),
                            _ => "=SUM(Data!A1:A3)".into(),
                        }
                    } else {
                        ((next() % 30) as f64).into()
                    };
                    EditOp::SetCells {
                        sheet: sheet_name.to_owned(),
                        cells: crate::CellAssignments(vec![crate::CellAssignment {
                            cell: CellRef::new(row, col),
                            value,
                            kept: None,
                        }]),
                    }
                }
                4 => EditOp::InsertRows {
                    sheet: "Data".into(),
                    row: (next() % 5) as u32 + 1,
                    count: 1,
                    restore: None,
                },
                5 => EditOp::DeleteRows {
                    sheet: "Data".into(),
                    row: (next() % 5) as u32 + 1,
                    count: 1,
                    restore: None,
                },
                6 => EditOp::Sort {
                    sheet: "Data".into(),
                    range: crate::CellRange::parse_a1("A1:A5").unwrap(),
                    columns: vec![SortColumn {
                        column: 1,
                        direction: if next() % 2 == 0 {
                            SortDirection::Asc
                        } else {
                            SortDirection::Desc
                        },
                    }],
                    heading_row: false,
                    restore: None,
                },
                7 => EditOp::Format {
                    sheet: "Calc".into(),
                    range: FormatRange::Cells(crate::CellRange::single(
                        CellRef::parse_a1("B1").unwrap(),
                    )),
                    format: CellFormat {
                        number_format: Some(if next() % 2 == 0 {
                            "0.00".into()
                        } else {
                            "$#,##0".into()
                        }),
                        ..CellFormat::default()
                    },
                    restore: None,
                },
                8 => EditOp::SetColumnWidths {
                    sheet: "Data".into(),
                    widths: vec![ColumnWidth {
                        column: 1,
                        width: Some(40 + (next() as u32 % 100)),
                    }],
                    restore: None,
                },
                9 => EditOp::SetFrozen {
                    sheet: "Data".into(),
                    frozen: FrozenPanes {
                        rows: (next() % 3) as u32,
                        columns: 0,
                    },
                    restore: None,
                },
                10 => EditOp::ClearCells {
                    sheet: "Calc".into(),
                    cells: crate::ClearTargets(vec![crate::ClearCell {
                        cell: CellRef::parse_a1("B2").unwrap(),
                        kept: None,
                    }]),
                },
                _ => {
                    let row = (next() % 5) as u32 + 1;
                    EditOp::SetCells {
                        sheet: "Data".into(),
                        cells: crate::CellAssignments(vec![crate::CellAssignment {
                            cell: CellRef::new(row, 2),
                            value: format!("note {step}").into(),
                            kept: None,
                        }]),
                    }
                }
            };
            let old_spreadsheet = Arc::new(spreadsheet.clone());
            let mut updated = spreadsheet.clone();
            let Ok(applied) = updated.apply_batch(&EditBatch {
                base_rev: SpreadsheetRevision::new(0),
                ops: vec![op],
                allow_changed_results: true,
                origin: None,
            }) else {
                continue;
            };
            let old_digest = digest;
            digest[0] = digest[0].wrapping_add(1);
            digest[1] = step as u8;
            *current_digest.lock().expect("digest") = digest;
            let new_spreadsheet = Arc::new(updated.clone());
            let outcome = calculations.calculate_edit(EditCalculationRequest {
                path: SpreadsheetPath::new("Warm.sheet").expect("path"),
                old_digest,
                new_digest: digest,
                old_spreadsheet,
                new_spreadsheet: Arc::clone(&new_spreadsheet),
                touched: applied.touched.clone(),
                changes: applied
                    .touched
                    .iter()
                    .map(|item| EditCellChange {
                        sheet: item.sheet.clone(),
                        cell: item.cell,
                        value: updated
                            .sheets
                            .iter()
                            .find(|sheet| sheet.name == item.sheet)
                            .and_then(|sheet| sheet.cells.get(&item.cell))
                            .cloned(),
                    })
                    .collect(),
                validator: Arc::clone(&validator),
                structural: applied.structure.is_some(),
                precomputed: None,
                skip_calculation_reason: None,
                style_only: applied.style_only,
                number_format_ranges: applied.number_format_ranges.clone(),
            });
            assert!(
                outcome.calculated && outcome.problem.is_none(),
                "step {step}: calculation failed: {:?}",
                outcome.problem
            );
            // Warm engine: read every Sheet through the cached pool.
            type CellView = (String, crate::CellValueType, Option<String>, bool);
            type CellMap = BTreeMap<(String, CellRef), CellView>;
            let mut warm: CellMap = BTreeMap::new();
            for (index, sheet) in new_spreadsheet.sheets.iter().enumerate() {
                let path = SpreadsheetPath::new("Warm.sheet").expect("path");
                let outcome = calculations.read(CalcRequest {
                    path,
                    digest,
                    spreadsheet: Arc::clone(&new_spreadsheet),
                    sheet_index: index as u32,
                    query: CalcQuery::Cells {
                        range: None,
                        from: None,
                        limit: 2000,
                    },
                    validator: Arc::clone(&validator),
                });
                let CalcReadOutcome::Cells(cells) = outcome else {
                    panic!("step {step}: unexpected warm read outcome");
                };
                assert!(cells.problem.is_none(), "step {step}: {:?}", cells.problem);
                for cell in cells.cells {
                    if cell.displayed.is_empty() && cell.error.is_none() && !cell.spilled {
                        continue;
                    }
                    warm.insert(
                        (sheet.name.clone(), cell.cell),
                        (cell.displayed, cell.value_type, cell.error, cell.spilled),
                    );
                }
            }
            // Fresh engine built from the same file contents.
            let fresh = Engine::new(Arc::clone(&new_spreadsheet), "UTC").expect("fresh engine");
            let mut fresh_cells: CellMap = BTreeMap::new();
            for (index, sheet) in new_spreadsheet.sheets.iter().enumerate() {
                for cell in fresh.all_occupied_cells(index as u32).expect("occupied") {
                    if let Some(result) = fresh.result_at(index as u32, cell).expect("result") {
                        if result.displayed.is_empty() && result.error.is_none() && !result.spilled
                        {
                            continue;
                        }
                        fresh_cells.insert(
                            (sheet.name.clone(), cell),
                            (
                                result.displayed,
                                result.value_type,
                                result.error,
                                result.spilled,
                            ),
                        );
                    }
                }
            }
            assert_eq!(
                warm, fresh_cells,
                "step {step}: warm engine differs from fresh after op #{pick}"
            );
            spreadsheet = updated;
        }
    }

    #[test]
    fn cancelling_active_calculation_returns_promptly_and_fresh_worker_succeeds() {
        let calculations = SpreadsheetCalculations::new(DEFAULT_TIMEOUT, "UTC".into());
        let gate = calculations.install_worker_gate(1);
        let path = SpreadsheetPath::new("Slow.sheet").expect("path");
        let old_spreadsheet = sheet_with_formula("=1+2");
        let mut updated = (*old_spreadsheet).clone();
        updated.sheets[0]
            .cells
            .insert(CellRef::parse_a1("B1").unwrap(), CellValue::Number(99.0));
        let new_spreadsheet = Arc::new(updated);
        let old_digest = [1; 32];
        let new_digest = [2; 32];
        let validator: Validator = Arc::new(move || Some(new_digest));

        let elapsed = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                calculations.calculate_edit(EditCalculationRequest {
                    path: path.clone(),
                    old_digest,
                    new_digest,
                    old_spreadsheet: Arc::clone(&old_spreadsheet),
                    new_spreadsheet: Arc::clone(&new_spreadsheet),
                    touched: Vec::new(),
                    changes: Vec::new(),
                    validator: Arc::clone(&validator),
                    structural: false,
                    precomputed: None,
                    skip_calculation_reason: None,
                    style_only: false,
                    number_format_ranges: Vec::new(),
                })
            });
            gate.wait_entered(1);
            let start = Instant::now();
            calculations.cancel_path(&path);
            let outcome = worker.join().expect("calculation thread");
            assert!(!outcome.calculated);
            assert_eq!(outcome.problem.as_deref(), Some(CANCELLATION_REASON));
            start.elapsed()
        });
        assert!(
            elapsed < Duration::from_millis(250),
            "cancelled calculation blocked for {elapsed:?}"
        );

        // The retired slot is free: a fresh worker calculates a new revision immediately.
        let fresh_path = SpreadsheetPath::new("Fresh.sheet").expect("path");
        let fresh_sheet = sheet_with_formula("=2*3");
        let fresh_digest = [3; 32];
        let fresh_validator: Validator = Arc::new(move || Some(fresh_digest));
        let started = Instant::now();
        let outcome = calculations.calculate_edit(EditCalculationRequest {
            path: fresh_path,
            old_digest: [4; 32],
            new_digest: fresh_digest,
            old_spreadsheet: Arc::clone(&fresh_sheet),
            new_spreadsheet: Arc::clone(&fresh_sheet),
            touched: Vec::new(),
            changes: Vec::new(),
            validator: fresh_validator,
            structural: false,
            precomputed: None,
            skip_calculation_reason: None,
            style_only: false,
            number_format_ranges: Vec::new(),
        });
        assert!(
            outcome.calculated && outcome.problem.is_none(),
            "fresh calculation failed: {:?}",
            outcome.problem
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "fresh worker took {:?}",
            started.elapsed()
        );
        assert_eq!(calculations.spawned_workers(), 2);
        gate.release();
    }
}
