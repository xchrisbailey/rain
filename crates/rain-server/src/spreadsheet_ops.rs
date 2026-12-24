//! Shared asynchronous Spreadsheet operations for REST and MCP routes.
//!
//! Calculations and checks run outside the server's vault lock in
//! `spawn_blocking`, matching the REST edit pipeline from check through commit,
//! events and index scheduling.

use std::sync::Arc;

use rain_core::sheet_index::EditDisplayUpdate;
use rain_core::spreadsheet::SpreadsheetErrors;
use rain_core::{
    CellRange, CellRef, EditBatch, EditSpreadsheetResponse, MAX_CHANGED_RESULTS,
    PreparedSpreadsheetReadOutcome, SpreadsheetCells, SpreadsheetPath, VaultError, VaultEvent,
};

use crate::AppState;

/// Failure applying an Edit Batch through the server.
pub(crate) enum EditError {
    /// Check, validation, conflict or damaged-file refusal.
    Vault(VaultError),
    /// A blocking worker task failed to join.
    TaskFailed(&'static str),
}

/// Failure preparing or reading Spreadsheet cells or errors.
pub(crate) enum ReadError {
    /// Vault validation, lookup or damaged-file refusal.
    Vault(VaultError),
    /// The file changed repeatedly during preparation.
    Changing,
    /// A blocking worker task failed to join.
    TaskFailed(&'static str),
}

/// Runs the authoritative edit pipeline shared by REST and MCP HTTP.
pub(crate) async fn edit_spreadsheet(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    batch: Arc<EditBatch>,
) -> Result<EditSpreadsheetResponse, EditError> {
    const MAX_ATTEMPTS: usize = 5;
    let mut attempts = 0;
    let (committed, snapshot, touched, full_reindex) = loop {
        let snapshot = {
            let mut vault = state.vault.lock().await;
            match vault.begin_spreadsheet_edit(&path, &batch) {
                Ok(snapshot) => snapshot,
                Err(error) => return Err(EditError::Vault(error)),
            }
        };
        let batch_for_check = Arc::clone(&batch);
        let checked =
            match tokio::task::spawn_blocking(move || snapshot.prepare_and_check(&batch_for_check))
                .await
            {
                Ok(Ok(checked)) => checked,
                Ok(Err(error)) => return Err(EditError::Vault(error)),
                Err(_) => {
                    return Err(EditError::TaskFailed("Spreadsheet check task failed"));
                }
            };
        let mut vault = state.vault.lock().await;
        match vault.commit_prepared_spreadsheet_edit(checked) {
            Ok(Some(committed)) => {
                let snapshot = committed.display_index_snapshot();
                let touched = committed.touched_cells().to_vec();
                let full_reindex = committed.requires_full_reindex();
                // Publish the edited cells immediately, under the lock, in commit order.
                let _ = state.events_tx.send(VaultEvent::SpreadsheetUpdated {
                    path: committed.path().clone(),
                    rev: committed.rev(),
                    changed_ranges: committed.touched_ranges(),
                    structure: committed.structure().cloned(),
                });
                break (committed, snapshot, touched, full_reindex);
            }
            Ok(None) => {
                attempts += 1;
                if attempts >= MAX_ATTEMPTS {
                    return Err(EditError::Vault(VaultError::InvalidEdit(
                        "Spreadsheet changed repeatedly while checking the edit; try again"
                            .to_owned(),
                    )));
                }
                drop(vault);
            }
            Err(error) => return Err(EditError::Vault(error)),
        }
    };
    let state_for_task = Arc::clone(&state);
    let task = tokio::spawn(async move {
        let outcome = match tokio::task::spawn_blocking(move || committed.calculate()).await {
            Ok(outcome) => outcome,
            Err(_) => return None,
        };
        let vault = state_for_task.vault.lock().await;
        let is_current = vault.spreadsheet_rev_is_current(&outcome.path, outcome.rev);
        if is_current {
            let _ = state_for_task
                .events_tx
                .send(VaultEvent::SpreadsheetUpdated {
                    path: outcome.path.clone(),
                    rev: outcome.rev,
                    changed_ranges: outcome.changed_ranges.clone(),
                    structure: outcome.structure.clone(),
                });
        }
        drop(vault);
        Some((outcome, is_current))
    });
    match task.await {
        Ok(Some((outcome, is_current))) => {
            if is_current {
                let display = if outcome.calculated
                    && outcome.changed_results_known
                    && outcome.changed_total <= MAX_CHANGED_RESULTS
                {
                    EditDisplayUpdate::Direct {
                        updates: outcome.changed.clone(),
                        ranges: outcome.changed_ranges.clone(),
                    }
                } else if outcome.changed_ranges.is_empty() {
                    EditDisplayUpdate::None
                } else {
                    EditDisplayUpdate::Ranges(outcome.changed_ranges.clone())
                };
                state.spreadsheet_indexer.schedule_edit_update(
                    snapshot,
                    touched,
                    display,
                    full_reindex,
                );
            } else {
                // A later edit already superseded this revision; index its current
                // contents rather than dropping this edit's cells from search.
                state
                    .spreadsheet_indexer
                    .schedule_reindex(outcome.path.clone());
            }
            Ok(outcome)
        }
        _ => Err(EditError::TaskFailed("Spreadsheet calculation task failed")),
    }
}

/// Reads cells after preparing under the vault lock and calculating outside it.
pub(crate) async fn read_spreadsheet_cells(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: Option<String>,
    range: Option<CellRange>,
    from: Option<CellRef>,
    limit: usize,
) -> Result<SpreadsheetCells, ReadError> {
    for _ in 0..4 {
        let prepared = {
            let vault = state.vault.lock().await;
            vault
                .prepare_spreadsheet_read(&path, sheet_name.as_deref(), range, from, limit)
                .map_err(ReadError::Vault)?
        };
        let outcome = match tokio::task::spawn_blocking(move || prepared.read()).await {
            Ok(outcome) => outcome,
            Err(_) => {
                return Err(ReadError::TaskFailed("Spreadsheet calculation task failed"));
            }
        };
        match outcome {
            PreparedSpreadsheetReadOutcome::Cells(cells) => return Ok(cells),
            PreparedSpreadsheetReadOutcome::Stats(_)
            | PreparedSpreadsheetReadOutcome::Edge(_)
            | PreparedSpreadsheetReadOutcome::Errors(_)
            | PreparedSpreadsheetReadOutcome::Clipboard(_) => {
                return Err(ReadError::TaskFailed("unexpected reply for cell read"));
            }
            PreparedSpreadsheetReadOutcome::FileChanged => {}
        }
    }
    Err(ReadError::Changing)
}

/// Finds formula errors after preparing under the vault lock and calculating outside it.
pub(crate) async fn read_spreadsheet_errors(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: Option<String>,
    limit: usize,
) -> Result<SpreadsheetErrors, ReadError> {
    for _ in 0..4 {
        let prepared = {
            let vault = state.vault.lock().await;
            vault
                .prepare_spreadsheet_errors(&path, sheet_name.as_deref(), limit)
                .map_err(ReadError::Vault)?
        };
        let outcome = match tokio::task::spawn_blocking(move || prepared.read()).await {
            Ok(outcome) => outcome,
            Err(_) => {
                return Err(ReadError::TaskFailed("Spreadsheet calculation task failed"));
            }
        };
        match outcome {
            PreparedSpreadsheetReadOutcome::Errors(errors) => return Ok(errors),
            PreparedSpreadsheetReadOutcome::Cells(_)
            | PreparedSpreadsheetReadOutcome::Stats(_)
            | PreparedSpreadsheetReadOutcome::Edge(_)
            | PreparedSpreadsheetReadOutcome::Clipboard(_) => {
                return Err(ReadError::TaskFailed("unexpected reply for error read"));
            }
            PreparedSpreadsheetReadOutcome::FileChanged => {}
        }
    }
    Err(ReadError::Changing)
}
