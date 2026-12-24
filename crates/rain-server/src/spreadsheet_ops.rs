//! Shared asynchronous Spreadsheet operations for REST and MCP routes.
//!
//! Calculations and checks run outside the server's vault lock in
//! `spawn_blocking`, matching the REST edit pipeline from check through commit,
//! events and index scheduling.

use std::sync::Arc;

use rain_core::sheet_index::EditDisplayUpdate;
use rain_core::spreadsheet::SpreadsheetErrors;
use rain_core::{
    CellRange, CellRef, ClipboardBlock, EdgeDirection, EditBatch, EditSpreadsheetResponse,
    MAX_CHANGED_RESULTS, PREPARED_READ_ATTEMPTS, PreparedReadSelection,
    PreparedSpreadsheetReadOutcome, SpreadsheetCells, SpreadsheetEdge, SpreadsheetPath,
    SpreadsheetStats, VaultError, VaultEvent,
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

#[derive(Clone, Copy)]
enum ReadQuery {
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

async fn read_expecting<T>(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: Option<String>,
    query: ReadQuery,
    unexpected: &'static str,
    mut select: impl FnMut(PreparedSpreadsheetReadOutcome) -> PreparedReadSelection<T>,
) -> Result<T, ReadError> {
    for _ in 0..PREPARED_READ_ATTEMPTS {
        let prepared = {
            let vault = state.vault.lock().await;
            match query {
                ReadQuery::Cells { range, from, limit } => {
                    vault.prepare_spreadsheet_read(&path, sheet_name.as_deref(), range, from, limit)
                }
                ReadQuery::Stats { range } => {
                    vault.prepare_spreadsheet_stats(&path, sheet_name.as_deref(), range)
                }
                ReadQuery::Edge { from, direction } => {
                    vault.prepare_spreadsheet_edge(&path, sheet_name.as_deref(), from, direction)
                }
                ReadQuery::Errors { limit } => {
                    vault.prepare_spreadsheet_errors(&path, sheet_name.as_deref(), limit)
                }
                ReadQuery::Clipboard { range } => {
                    vault.prepare_spreadsheet_clipboard(&path, sheet_name.as_deref(), range)
                }
            }
        }
        .map_err(ReadError::Vault)?;
        let outcome = match tokio::task::spawn_blocking(move || prepared.read()).await {
            Ok(outcome) => outcome,
            Err(_) => {
                return Err(ReadError::TaskFailed("Spreadsheet calculation task failed"));
            }
        };
        let selection = match outcome {
            PreparedSpreadsheetReadOutcome::FileChanged => continue,
            outcome => select(outcome),
        };
        match selection {
            PreparedReadSelection::Value(value) => return Ok(value),
            PreparedReadSelection::Retry => {}
            PreparedReadSelection::Unexpected => return Err(ReadError::TaskFailed(unexpected)),
        }
    }
    Err(ReadError::Changing)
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
    read_expecting(
        state,
        path,
        sheet_name,
        ReadQuery::Cells { range, from, limit },
        "unexpected reply for cell read",
        |outcome| match outcome {
            PreparedSpreadsheetReadOutcome::Cells(cells) => PreparedReadSelection::Value(cells),
            _ => PreparedReadSelection::Unexpected,
        },
    )
    .await
}

/// Finds formula errors after preparing under the vault lock and calculating outside it.
pub(crate) async fn read_spreadsheet_errors(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: Option<String>,
    limit: usize,
) -> Result<SpreadsheetErrors, ReadError> {
    read_expecting(
        state,
        path,
        sheet_name,
        ReadQuery::Errors { limit },
        "unexpected reply for error read",
        |outcome| match outcome {
            PreparedSpreadsheetReadOutcome::Errors(errors) => PreparedReadSelection::Value(errors),
            _ => PreparedReadSelection::Unexpected,
        },
    )
    .await
}

/// Reads selection stats after preparing under the vault lock and calculating outside it.
pub(crate) async fn read_spreadsheet_stats(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: Option<String>,
    range: CellRange,
) -> Result<SpreadsheetStats, ReadError> {
    read_expecting(
        state,
        path,
        sheet_name,
        ReadQuery::Stats { range },
        "unexpected cell reply for stats",
        |outcome| match outcome {
            PreparedSpreadsheetReadOutcome::Stats(stats) => PreparedReadSelection::Value(stats),
            _ => PreparedReadSelection::Unexpected,
        },
    )
    .await
}

/// Finds a data edge after preparing under the vault lock and calculating outside it.
pub(crate) async fn read_spreadsheet_edge(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: Option<String>,
    from: CellRef,
    direction: EdgeDirection,
) -> Result<SpreadsheetEdge, ReadError> {
    read_expecting(
        state,
        path,
        sheet_name,
        ReadQuery::Edge { from, direction },
        "unexpected reply for edge read",
        |outcome| match outcome {
            PreparedSpreadsheetReadOutcome::Edge(edge) => PreparedReadSelection::Value(edge),
            _ => PreparedReadSelection::Unexpected,
        },
    )
    .await
}

/// Copies a block after preparing under the vault lock and calculating outside it.
pub(crate) async fn read_spreadsheet_clipboard(
    state: Arc<AppState>,
    path: SpreadsheetPath,
    sheet_name: String,
    range: CellRange,
) -> Result<ClipboardBlock, ReadError> {
    let copied = read_expecting(
        Arc::clone(&state),
        path.clone(),
        Some(sheet_name),
        ReadQuery::Clipboard { range },
        "unexpected reply for clipboard read",
        |outcome| match outcome {
            PreparedSpreadsheetReadOutcome::Clipboard(result) => {
                PreparedReadSelection::Value(result)
            }
            _ => PreparedReadSelection::Unexpected,
        },
    )
    .await?;
    match copied {
        Ok(mut block) => {
            if let Some(source) = &mut block.source {
                source.path = Some(path.to_string());
            }
            Ok(block)
        }
        Err(reason) => Err(ReadError::Vault(VaultError::InvalidEdit(format!(
            "cannot copy because the spilled results were not calculated: {reason}"
        )))),
    }
}
