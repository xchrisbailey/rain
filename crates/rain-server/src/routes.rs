//! Axum HTTP REST, WebSocket, and Streamable HTTP MCP route handlers.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rain_core::{
    ActivitySource, AttachmentPath, CellRange, CellRef, DailyNotesPreferences, EdgeDirection,
    EditBatch, ExportFormat, ExportOptions, FolderPath, Frontmatter, MAX_EDIT_BODY_BYTES,
    MAX_IMPORT_BODY_BYTES, MAX_IMPORT_TEXT_BYTES, MAX_READ_CELLS, PagePath, PageQuery,
    PageRevision, PreparedSpreadsheetExportOutcome, SavedView, SpreadsheetPath,
    TemplatePreferences, TodoFilter, TrashItemKind, VaultError, VaultEvent, VaultItemPath,
    parse_daily_date, parse_markdown,
};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;

use crate::AppState;
use crate::mcp::JsonRpcRequest;
use crate::pairing::{PairingClaimError, detect_tailscale_host};
use crate::protocol::{
    ActivityListResponse, AddTodoRequest, AddTodoResponse, AppendPageRequest, ApplyTemplateRequest,
    AttachmentListResponse, BacklinksResponse, CalendarEventsResponse, CalendarSourcesResponse,
    CalendarStatusResponse, ClipRequest, ConflictResponse, CreateEventNoteRequest,
    CreateFolderRequest, CreatePageRequest, CreateSpreadsheetRequest, DailyNoteResponse,
    DeleteFolderResponse, DeletePageResponse, DeleteSpreadsheetResponse, DeleteTrashItemResponse,
    DeleteViewResponse, DeviceListResponse, EmptyTrashResponse, ErrorResponse, FolderListResponse,
    GitCommitRequest, HealthResponse, ImportSpreadsheetRequest, MarkdownImportRequest,
    OpenDailyNoteRequest, PageHistoryResponse, PageListResponse, PairClaimRequest,
    PairClaimResponse, PairStartRequest, QueryResponse, RenameFolderRequest, RenamePageRequest,
    RenameSpreadsheetRequest, RestoreTrashRequest, ResultChangeResponse, RevokeDeviceResponse,
    SearchResponse, SetPagePropertyRequest, SpreadsheetConflictResponse, SpreadsheetListResponse,
    TagListResponse, TemplateListResponse, TodoListResponse, ToggleTodoRequest, TrashListResponse,
    UpdateCalendarPreferencesRequest, UpdateDailyPreferencesRequest, UpdateFolderMetaRequest,
    UpdatePageRequest, VaultInfoResponse, ViewListResponse,
};

fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn request_source(headers: &HeaderMap) -> ActivitySource {
    headers
        .get("x-rain-source")
        .and_then(|value| value.to_str().ok())
        .and_then(ActivitySource::from_header)
        .unwrap_or(ActivitySource::Unknown)
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorResponse { error: msg.into() })).into_response()
}

fn map_vault_error(err: VaultError) -> Response {
    match err {
        VaultError::Conflict {
            current_rev,
            current_page,
        } => (
            StatusCode::CONFLICT,
            Json(ConflictResponse {
                error: format!("revision conflict: current revision is {current_rev}"),
                current_rev,
                current_page: *current_page,
            }),
        )
            .into_response(),
        VaultError::NotFound(msg) => json_error(StatusCode::NOT_FOUND, msg),
        VaultError::AlreadyExists(path) => {
            json_error(StatusCode::CONFLICT, format!("page already exists: {path}"))
        }
        VaultError::SpreadsheetAlreadyExists(path) => json_error(
            StatusCode::CONFLICT,
            format!("spreadsheet already exists: {path}"),
        ),
        VaultError::SpreadsheetConflict {
            path: _,
            current_rev,
            cells,
            reason,
        } => (
            StatusCode::CONFLICT,
            Json(SpreadsheetConflictResponse {
                error: format!("revision conflict: current revision is {current_rev}: {reason}"),
                current_rev,
                cells,
                reason,
            }),
        )
            .into_response(),
        VaultError::SpreadsheetResultChange {
            path: _,
            message,
            changes,
            total,
        } => (
            StatusCode::BAD_REQUEST,
            Json(ResultChangeResponse {
                error: message,
                changes,
                total,
            }),
        )
            .into_response(),
        VaultError::SpreadsheetDamaged { path, message } => json_error(
            StatusCode::BAD_REQUEST,
            format!("spreadsheet {path} is damaged: {message}"),
        ),
        VaultError::InvalidEdit(message) => json_error(StatusCode::BAD_REQUEST, message),
        VaultError::FolderAlreadyExists(path) => json_error(
            StatusCode::CONFLICT,
            format!("folder already exists: {path}"),
        ),
        VaultError::InvalidFolderOp(msg) => json_error(StatusCode::BAD_REQUEST, msg),
        VaultError::InvalidTrashId(id) => {
            json_error(StatusCode::BAD_REQUEST, format!("invalid trash id: {id}"))
        }
        VaultError::Domain(e) => json_error(StatusCode::BAD_REQUEST, e.to_string()),
        VaultError::InvalidBlockIndex { path, block_index } => json_error(
            StatusCode::BAD_REQUEST,
            format!("block index {block_index} out of range in {path}"),
        ),
        VaultError::NotATodo { path, block_index } => json_error(
            StatusCode::BAD_REQUEST,
            format!("block index {block_index} in {path} is not a todo"),
        ),
        VaultError::InvalidDate(raw) => json_error(
            StatusCode::BAD_REQUEST,
            format!("invalid date '{raw}': expected YYYY-MM-DD"),
        ),
        VaultError::AttachmentTooLarge {
            size_bytes,
            max_bytes,
        } => json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "attachment too large: {size_bytes} bytes exceeds the maximum of {max_bytes} bytes"
            ),
        ),
        VaultError::InvalidAttachment(message) => json_error(StatusCode::BAD_REQUEST, message),
        VaultError::InvalidImport(message) => json_error(StatusCode::BAD_REQUEST, message),
        VaultError::Git(message) => json_error(StatusCode::BAD_REQUEST, message),
        other => json_error(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
    }
}

fn read_error_response(error: crate::spreadsheet_ops::ReadError) -> Response {
    use crate::spreadsheet_ops::ReadError;
    match error {
        ReadError::Vault(error) => map_vault_error(error),
        ReadError::Changing => json_error(
            StatusCode::CONFLICT,
            "Spreadsheet kept changing while calculating",
        ),
        ReadError::TaskFailed(message) => json_error(StatusCode::INTERNAL_SERVER_ERROR, message),
    }
}

/// Bearer token auth middleware accepting `.rain/local.token` or non-revoked device tokens.
/// Also accepts `?token=<token>` on WebSocket upgrade requests.
pub(crate) async fn require_auth(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let bearer_from_header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .map(str::to_owned);

    let token = bearer_from_header.or_else(|| {
        let query = req.uri().query()?;
        extract_query_param(query, "token")
    });

    let Some(token) = token else {
        return json_error(StatusCode::UNAUTHORIZED, "missing bearer token");
    };

    let valid = {
        let devices = state.devices.lock().await;
        devices.verify_token(&state.local_token_sha256, &token)
    };
    if !valid {
        return json_error(StatusCode::UNAUTHORIZED, "invalid or revoked token");
    }

    next.run(req).await
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}

pub(crate) async fn health() -> impl IntoResponse {
    Json(HealthResponse {
        status: "ok".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

pub(crate) async fn vault_info(State(state): State<Arc<AppState>>) -> Response {
    let (vault_path, page_count, spreadsheet_count, open_todos, total_todos) = {
        let vault = state.vault.lock().await;
        let pages = match vault.list_pages(None) {
            Ok(p) => p,
            Err(e) => return map_vault_error(e),
        };
        let spreadsheet_count = match vault.count_spreadsheets() {
            Ok(count) => count,
            Err(e) => return map_vault_error(e),
        };
        let open: usize = pages.iter().map(|p| p.open_todos).sum();
        let total: usize = pages.iter().map(|p| p.total_todos).sum();
        (
            vault.root().to_string_lossy().into_owned(),
            pages.len(),
            spreadsheet_count,
            open,
            total,
        )
    };

    let tailscale_host = match state.advertise_host.clone() {
        Some(h) => Some(h),
        None => tokio::task::spawn_blocking(detect_tailscale_host)
            .await
            .ok()
            .flatten(),
    };

    Json(VaultInfoResponse {
        vault_path,
        page_count,
        spreadsheet_count,
        open_todos,
        total_todos,
        bind_addr: state.bind_addr.to_string(),
        tailscale_host,
    })
    .into_response()
}

#[derive(Deserialize)]
pub(crate) struct ListPagesQuery {
    folder: Option<String>,
    tag: Option<String>,
}

pub(crate) async fn query_pages(
    State(state): State<Arc<AppState>>,
    Json(query): Json<PageQuery>,
) -> Response {
    let vault = state.vault.lock().await;
    match vault.query_pages(&query) {
        Ok(rows) => Json(QueryResponse { rows }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn list_views(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    Json(ViewListResponse {
        views: vault.list_views(),
    })
    .into_response()
}

pub(crate) async fn upsert_view(
    State(state): State<Arc<AppState>>,
    Json(view): Json<SavedView>,
) -> Response {
    let vault = state.vault.lock().await;
    match vault.upsert_view(view) {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn delete_view(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let vault = state.vault.lock().await;
    match vault.delete_view(&id) {
        Ok(deleted) => Json(DeleteViewResponse { deleted }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn list_pages(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListPagesQuery>,
) -> Response {
    let vault = state.vault.lock().await;
    let pages = match vault.list_pages_filtered(query.folder.as_deref(), query.tag.as_deref()) {
        Ok(pages) => pages,
        Err(e) => return map_vault_error(e),
    };
    let spreadsheets = match vault.list_spreadsheets_in(query.folder.as_deref()) {
        Ok(spreadsheets) => spreadsheets,
        Err(e) => return map_vault_error(e),
    };
    Json(PageListResponse {
        pages,
        spreadsheets,
    })
    .into_response()
}

pub(crate) async fn list_spreadsheets(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListPagesQuery>,
) -> Response {
    let vault = state.vault.lock().await;
    match vault.list_spreadsheets_in(query.folder.as_deref()) {
        Ok(spreadsheets) => Json(SpreadsheetListResponse { spreadsheets }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

#[derive(Deserialize)]
pub(crate) struct SpreadsheetReadQuery {
    sheet: Option<String>,
    range: Option<String>,
    from: Option<String>,
    limit: Option<usize>,
    cell: Option<String>,
    direction: Option<String>,
    format: Option<String>,
    escape_formulas: Option<String>,
}

pub(crate) async fn get_spreadsheet(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    Query(query): Query<SpreadsheetReadQuery>,
) -> Response {
    if let Some(raw) = raw_path.strip_suffix("/export") {
        let path = match SpreadsheetPath::new(raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let format = match query.format.as_deref() {
            Some("xlsx") => ExportFormat::Xlsx,
            Some("csv") => ExportFormat::Csv,
            _ => return json_error(StatusCode::BAD_REQUEST, "format must be xlsx or csv"),
        };
        let options = ExportOptions {
            csv_escape_formulas: query
                .escape_formulas
                .as_deref()
                .is_some_and(|value| matches!(value.trim(), "1" | "true" | "TRUE" | "True")),
        };
        for _ in 0..8 {
            let prepared = {
                let vault = state.vault.lock().await;
                match vault.prepare_spreadsheet_export(&path) {
                    Ok(prepared) => prepared,
                    Err(e) => return map_vault_error(e),
                }
            };
            let sheet = query.sheet.clone();
            let outcome = match tokio::task::spawn_blocking(move || {
                prepared.export_with_options(format, sheet.as_deref(), &options, None)
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    return json_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Spreadsheet export task failed",
                    );
                }
            };
            match outcome {
                Ok(PreparedSpreadsheetExportOutcome::Exported(output)) => {
                    let content_type = match format {
                        ExportFormat::Xlsx => {
                            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                        }
                        ExportFormat::Csv => "text/csv; charset=utf-8",
                    };
                    let report_json = match serde_json::to_string(&output.report) {
                        Ok(text) => text,
                        Err(e) => {
                            return json_error(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                format!("cannot encode export report: {e}"),
                            );
                        }
                    };
                    let mut builder = Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, content_type)
                        .header(
                            "x-rain-export-report",
                            percent_encode(report_json.as_bytes()),
                        );
                    if let Some(rev) = output.rev {
                        builder = builder.header("x-rain-export-rev", rev.to_string());
                    }
                    return builder.body(Body::from(output.bytes)).unwrap_or_else(|_| {
                        json_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "cannot build export response",
                        )
                    });
                }
                Ok(PreparedSpreadsheetExportOutcome::FileChanged) => {}
                Err(e) => return map_vault_error(e),
            }
        }
        return json_error(
            StatusCode::CONFLICT,
            "Spreadsheet kept changing while calculating",
        );
    }

    if let Some(raw) = raw_path.strip_suffix("/edge") {
        let path = match SpreadsheetPath::new(raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let Some(cell) = query.cell.as_deref() else {
            return json_error(StatusCode::BAD_REQUEST, "missing cell");
        };
        let from = match CellRef::parse_a1(cell) {
            Ok(cell) => cell,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
        };
        let direction = match query.direction.as_deref() {
            Some("up") => EdgeDirection::Up,
            Some("down") => EdgeDirection::Down,
            Some("left") => EdgeDirection::Left,
            Some("right") => EdgeDirection::Right,
            _ => return json_error(StatusCode::BAD_REQUEST, "invalid direction"),
        };
        return match crate::spreadsheet_ops::read_spreadsheet_edge(
            Arc::clone(&state),
            path,
            query.sheet.clone(),
            from,
            direction,
        )
        .await
        {
            Ok(edge) => Json(edge).into_response(),
            Err(error) => read_error_response(error),
        };
    }

    if let Some(raw) = raw_path.strip_suffix("/stats") {
        let path = match SpreadsheetPath::new(raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let Some(range) = query.range.as_deref() else {
            return json_error(StatusCode::BAD_REQUEST, "missing range");
        };
        let range = match CellRange::parse_a1(range) {
            Ok(r) => r,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
        };
        return match crate::spreadsheet_ops::read_spreadsheet_stats(
            Arc::clone(&state),
            path,
            query.sheet.clone(),
            range,
        )
        .await
        {
            Ok(stats) => Json(stats).into_response(),
            Err(error) => read_error_response(error),
        };
    }

    if let Some(raw) = raw_path.strip_suffix("/clipboard") {
        let path = match SpreadsheetPath::new(raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let Some(sheet) = query.sheet.as_deref() else {
            return json_error(StatusCode::BAD_REQUEST, "missing sheet");
        };
        let Some(range) = query.range.as_deref() else {
            return json_error(StatusCode::BAD_REQUEST, "missing range");
        };
        let range = match CellRange::parse_a1(range) {
            Ok(range) => range,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
        };
        let sheet = sheet.to_owned();
        return match crate::spreadsheet_ops::read_spreadsheet_clipboard(
            Arc::clone(&state),
            path,
            sheet,
            range,
        )
        .await
        {
            Ok(block) => Json(block).into_response(),
            Err(error) => read_error_response(error),
        };
    }

    if let Some(raw) = raw_path.strip_suffix("/read") {
        let path = match SpreadsheetPath::new(raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let range = match query.range.as_deref() {
            Some(raw) => match CellRange::parse_a1(raw) {
                Ok(r) => Some(r),
                Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
            },
            None => None,
        };
        let from = match query.from.as_deref() {
            Some(raw) => match CellRef::parse_a1(raw) {
                Ok(c) => Some(c),
                Err(e) => return json_error(StatusCode::BAD_REQUEST, e),
            },
            None => None,
        };
        let limit = query.limit.unwrap_or(MAX_READ_CELLS).min(MAX_READ_CELLS);
        return match crate::spreadsheet_ops::read_spreadsheet_cells(
            Arc::clone(&state),
            path,
            query.sheet.clone(),
            range,
            from,
            limit,
        )
        .await
        {
            Ok(cells) => Json(cells).into_response(),
            Err(error) => read_error_response(error),
        };
    }

    let path = match SpreadsheetPath::new(&raw_path) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let vault = state.vault.lock().await;
    match vault.read_spreadsheet_overview(&path) {
        Ok(overview) => Json(overview).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn create_spreadsheet(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateSpreadsheetRequest>,
) -> Response {
    let mut vault = state.vault.lock().await;
    match vault.create_spreadsheet(&req.path, req.sheet_name.as_deref()) {
        Ok(created) => {
            state
                .spreadsheet_indexer
                .schedule_full(created.path.clone());
            let _ = state.events_tx.send(VaultEvent::SpreadsheetCreated {
                path: created.path.clone(),
                rev: created.rev,
            });
            (StatusCode::CREATED, Json(created)).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

async fn apply_spreadsheet_edit(state: Arc<AppState>, raw_path: &str, body: Bytes) -> Response {
    let path_str = raw_path.strip_suffix("/edit").unwrap_or(raw_path);
    let path = match SpreadsheetPath::new(path_str) {
        Ok(path) => path,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    if body.len() > MAX_EDIT_BODY_BYTES {
        return json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "edit batch body is {} bytes; maximum is {MAX_EDIT_BODY_BYTES}",
                body.len()
            ),
        );
    }
    let batch = match serde_json::from_slice::<EditBatch>(&body) {
        Ok(batch) => Arc::new(batch),
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid edit batch: {e}")),
    };
    match crate::spreadsheet_ops::edit_spreadsheet(Arc::clone(&state), path, batch).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(crate::spreadsheet_ops::EditError::Vault(error)) => map_vault_error(error),
        Err(crate::spreadsheet_ops::EditError::TaskFailed(message)) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, message)
        }
    }
}

pub(crate) async fn delete_spreadsheet(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    let path = match SpreadsheetPath::new(&raw_path) {
        Ok(path) => path,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let permanent = query.permanent.unwrap_or(false);
    let mut vault = state.vault.lock().await;
    match vault.delete_spreadsheet(&path, permanent) {
        Ok(()) => {
            let _ = state
                .events_tx
                .send(VaultEvent::SpreadsheetDeleted { path: path.clone() });
            if !permanent {
                let _ = state.events_tx.send(VaultEvent::TrashChanged);
            }
            Json(DeleteSpreadsheetResponse { deleted: path }).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn post_spreadsheet_action(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    request: Request,
) -> Response {
    let is_edit = raw_path.ends_with("/edit");
    let is_import = raw_path.ends_with("/import");
    let limit = if is_import {
        MAX_IMPORT_BODY_BYTES
    } else {
        MAX_EDIT_BODY_BYTES
    };
    let body = match axum::body::to_bytes(request.into_body(), limit).await {
        Ok(body) => body,
        Err(error) => {
            if is_edit {
                return json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "edit batch body exceeds maximum of {MAX_EDIT_BODY_BYTES} bytes: {error}"
                    ),
                );
            }
            if is_import {
                return json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "import request body exceeds maximum of {MAX_IMPORT_BODY_BYTES} bytes; imported text limit is {MAX_IMPORT_TEXT_BYTES} bytes: {error}"
                    ),
                );
            }
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("request body exceeds maximum of {MAX_EDIT_BODY_BYTES} bytes: {error}"),
            );
        }
    };
    if is_edit {
        return apply_spreadsheet_edit(state, &raw_path, body).await;
    }
    if let Some(sheet_raw) = raw_path.strip_suffix("/import") {
        let req: ImportSpreadsheetRequest = match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        if req.text.len() > MAX_IMPORT_TEXT_BYTES {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "imported text is {} bytes; the import limit is {MAX_IMPORT_TEXT_BYTES} bytes",
                    req.text.len()
                ),
            );
        }
        let path = match SpreadsheetPath::new(sheet_raw) {
            Ok(path) => path,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let mut vault = state.vault.lock().await;
        return match vault.import_spreadsheet(&path, &req.text) {
            Ok(created) => {
                state
                    .spreadsheet_indexer
                    .schedule_full(created.path.clone());
                let _ = state.events_tx.send(VaultEvent::SpreadsheetCreated {
                    path: created.path.clone(),
                    rev: created.rev,
                });
                (StatusCode::CREATED, Json(created)).into_response()
            }
            Err(e) => map_vault_error(e),
        };
    }
    if let Some(sheet_raw) = raw_path.strip_suffix("/rename") {
        let req: RenameSpreadsheetRequest = match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let from = match SpreadsheetPath::new(sheet_raw) {
            Ok(path) => path,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let base_rev = if state.fault_injection.skip_rev_check {
            None
        } else {
            req.base_rev
        };
        let mut vault = state.vault.lock().await;
        return match vault.rename_spreadsheet(&from, &req.to, base_rev) {
            Ok(summary) => {
                let to = req.to.clone();
                let moved = from != to;
                let _ = state.events_tx.send(VaultEvent::SpreadsheetRenamed {
                    from,
                    to: to.clone(),
                    rev: summary.rev,
                });
                if moved {
                    // Edits committed just before the rename may still be waiting
                    // to index under the old path; reindex the new path so they
                    // are not lost from search.
                    state.spreadsheet_indexer.schedule_reindex(to);
                }
                Json(summary).into_response()
            }
            Err(e) => map_vault_error(e),
        };
    }
    json_error(
        StatusCode::NOT_FOUND,
        format!("unknown Spreadsheet action: {raw_path}"),
    )
}

#[derive(Deserialize)]
pub(crate) struct UploadAttachmentQuery {
    name: Option<String>,
}

pub(crate) async fn list_attachments(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    match vault.list_attachments() {
        Ok(attachments) => Json(AttachmentListResponse { attachments }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn upload_attachment(
    State(state): State<Arc<AppState>>,
    Query(query): Query<UploadAttachmentQuery>,
    body: Bytes,
) -> Response {
    let name = query.name.unwrap_or_else(|| "attachment".to_owned());
    let mut vault = state.vault.lock().await;
    match vault.save_attachment(&name, &body) {
        Ok(info) => (StatusCode::CREATED, Json(info)).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn get_attachment(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
) -> Response {
    let attachment_path = match AttachmentPath::new(&raw_path) {
        Ok(path) => path,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let vault = state.vault.lock().await;
    let (bytes, info) = match vault.read_attachment(&attachment_path) {
        Ok(result) => result,
        Err(e) => return map_vault_error(e),
    };
    let content_type = axum::http::HeaderValue::from_str(&info.mime_type)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("application/octet-stream"));
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    response
}
#[derive(Deserialize)]
pub(crate) struct ActivityQuery {
    limit: Option<usize>,
}

pub(crate) async fn get_activity(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ActivityQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(100);
    let vault = state.vault.lock().await;
    Json(ActivityListResponse {
        entries: vault.list_activity(limit),
    })
    .into_response()
}

pub(crate) async fn get_page(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
) -> Response {
    if let Some(page_raw) = raw_path.strip_suffix("/history") {
        let path = match PagePath::new(page_raw) {
            Ok(path) => path,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let vault = state.vault.lock().await;
        return Json(PageHistoryResponse {
            snapshots: vault.list_page_history(&path),
        })
        .into_response();
    }
    if let Some(prefix) = raw_path.strip_suffix("/diff")
        && let Some((page_raw, snapshot_id)) = prefix.rsplit_once("/history/")
    {
        let path = match PagePath::new(page_raw) {
            Ok(path) => path,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let vault = state.vault.lock().await;
        return match vault.diff_page_snapshot(&path, snapshot_id) {
            Ok(diff) => Json(diff).into_response(),
            Err(e) => map_vault_error(e),
        };
    }
    let vault = state.vault.lock().await;
    match vault.read_page(&raw_path) {
        Ok(page) => Json(page).into_response(),
        Err(e) => map_vault_error(e),
    }
}

fn fetch_clip_error_response(err: crate::clip::ClipFetchError) -> Response {
    use crate::clip::ClipFetchError;
    match err {
        ClipFetchError::InvalidUrl(message) => json_error(StatusCode::BAD_REQUEST, message),
        ClipFetchError::TooLarge(_) => json_error(StatusCode::PAYLOAD_TOO_LARGE, err.to_string()),
        ClipFetchError::Upstream(message) | ClipFetchError::Network(message) => {
            json_error(StatusCode::BAD_GATEWAY, message)
        }
    }
}

fn unique_clip_path(vault: &rain_core::Vault, base: PagePath) -> PagePath {
    if !vault.root().join(base.to_relative_path()).exists() {
        return base;
    }
    let stem = base.file_stem();
    let folder = base.folder();
    for suffix in 2usize..10_000 {
        let candidate = match folder {
            Some(dir) => format!("{dir}/{stem} {suffix}.md"),
            None => format!("{stem} {suffix}.md"),
        };
        if let Ok(path) = PagePath::new(&candidate)
            && !vault.root().join(path.to_relative_path()).exists()
        {
            return path;
        }
    }
    base
}

pub(crate) async fn clip_url(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ClipRequest>,
) -> Response {
    let url = req.url.trim().to_owned();
    let html = match req.html {
        Some(html) => {
            if let Err(err) = rain_core::validate_clip_url(&url, true) {
                return json_error(StatusCode::BAD_REQUEST, err);
            }
            html
        }
        None => {
            if let Err(err) = rain_core::validate_clip_url(&url, false) {
                return json_error(StatusCode::BAD_REQUEST, err);
            }
            match crate::clip::fetch_clip_html(&url).await {
                Ok(html) => html,
                Err(err) => return fetch_clip_error_response(err),
            }
        }
    };
    let article = rain_core::html_to_clipped_article(&url, &html);
    let markdown = rain_core::build_clipped_page_markdown(&article, &req.tags);
    let custom_path = req.path.as_deref().filter(|p| !p.trim().is_empty());
    let mut target = match rain_core::resolve_clip_path(&article.title, custom_path) {
        Ok(path) => path,
        Err(err) => return json_error(StatusCode::BAD_REQUEST, err),
    };

    let mut vault = state.vault.lock().await;
    if custom_path.is_none() {
        target = unique_clip_path(&vault, target);
    }
    let mut folder_created = false;
    if let Some(folder) = target.folder() {
        let dir = vault.root().join(folder);
        if !dir.is_dir() {
            let folder_path = match FolderPath::new(folder) {
                Ok(path) => path,
                Err(err) => return json_error(StatusCode::BAD_REQUEST, err.to_string()),
            };
            if let Err(err) = vault.create_folder(folder_path, None, None) {
                return map_vault_error(err);
            }
            folder_created = true;
        }
    }
    match vault.create_page(target.clone(), Some(article.title.clone()), Some(markdown)) {
        Ok(page) => {
            drop(vault);
            let _ = state.events_tx.send(VaultEvent::PageCreated {
                path: target,
                rev: page.rev,
            });
            if folder_created {
                let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            }
            (StatusCode::CREATED, Json(page)).into_response()
        }
        Err(err) => map_vault_error(err),
    }
}

pub(crate) async fn plan_markdown_import(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarkdownImportRequest>,
) -> Response {
    let source_dir = std::path::Path::new(req.source_dir.trim());
    let vault = state.vault.lock().await;
    match rain_core::plan_markdown_import(&vault, source_dir, &req.options) {
        Ok(plan) => Json(plan).into_response(),
        Err(err) => map_vault_error(err),
    }
}

pub(crate) async fn execute_markdown_import(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarkdownImportRequest>,
) -> Response {
    let source_dir = std::path::Path::new(req.source_dir.trim());
    let mut vault = state.vault.lock().await;
    match rain_core::execute_markdown_import(&mut vault, source_dir, &req.options) {
        Ok(result) => {
            drop(vault);
            let _ = state.events_tx.send(VaultEvent::VaultRescanned);
            let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            Json(result).into_response()
        }
        Err(err) => map_vault_error(err),
    }
}

pub(crate) async fn create_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreatePageRequest>,
) -> Response {
    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    match vault.create_page(req.path.clone(), req.title, req.body) {
        Ok(page) => {
            let _ = state.events_tx.send(VaultEvent::PageCreated {
                path: req.path,
                rev: page.rev,
            });
            (StatusCode::CREATED, Json(page)).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn update_page(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    headers: HeaderMap,
    Json(req): Json<UpdatePageRequest>,
) -> Response {
    let page_path = match PagePath::new(&raw_path) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };

    let base_rev = if state.fault_injection.skip_rev_check {
        None
    } else {
        req.base_rev
    };

    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    let res = if let Some(blocks) = req.blocks {
        let fm = match req.frontmatter {
            Some(fm) => fm,
            None => vault
                .read_page_by_path(&page_path)
                .map(|p| p.frontmatter)
                .unwrap_or_else(|_| Frontmatter::default()),
        };
        vault.write_page(&page_path, fm, blocks, base_rev)
    } else if let Some(md) = req.markdown {
        vault.write_raw_markdown(&page_path, &md, base_rev)
    } else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "update request must include 'blocks' or 'markdown'",
        );
    };

    match res {
        Ok(page) => {
            let _ = state.events_tx.send(VaultEvent::PageUpdated {
                path: page_path,
                rev: page.rev,
            });
            Json(page).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn patch_page_property(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    headers: HeaderMap,
    Json(req): Json<SetPagePropertyRequest>,
) -> Response {
    let Some(page_raw) = raw_path.strip_suffix("/property") else {
        return json_error(
            StatusCode::NOT_FOUND,
            format!("unknown page patch: {raw_path}"),
        );
    };
    let page_path = match PagePath::new(page_raw) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    match vault.set_page_property(&page_path, &req.key, req.value) {
        Ok(page) => {
            let _ = state.events_tx.send(VaultEvent::PageUpdated {
                path: page.path.clone(),
                rev: page.rev,
            });
            Json(page).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn delete_page(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    Query(query): Query<DeleteQuery>,
    headers: HeaderMap,
) -> Response {
    let page_path = match PagePath::new(&raw_path) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let permanent = query.permanent.unwrap_or(false);
    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    match vault.delete_page(&page_path, permanent) {
        Ok(()) => {
            let _ = state.events_tx.send(VaultEvent::PageDeleted {
                path: page_path.clone(),
            });
            if !permanent {
                let _ = state.events_tx.send(VaultEvent::TrashChanged);
            }
            Json(DeletePageResponse { deleted: page_path }).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

#[derive(Deserialize)]
pub(crate) struct DeleteQuery {
    permanent: Option<bool>,
}

/// Dispatches `POST /v1/pages/{*path}/append` and `POST /v1/pages/{*path}/rename`
/// (Axum 0.8 requires `{*path}` to be the final segment of a route pattern).
pub(crate) async fn post_page_action(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(prefix) = raw_path.strip_suffix("/restore")
        && let Some((page_raw, snapshot_id)) = prefix.rsplit_once("/history/")
    {
        let page_path = match PagePath::new(page_raw) {
            Ok(path) => path,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let source = request_source(&headers);
        let mut vault = state.vault.lock().await;
        vault.set_activity_source(source);
        return match vault.restore_page_snapshot(&page_path, snapshot_id, source) {
            Ok(page) => {
                let _ = state.events_tx.send(VaultEvent::PageUpdated {
                    path: page_path,
                    rev: page.rev,
                });
                Json(page).into_response()
            }
            Err(e) => map_vault_error(e),
        };
    }
    if let Some(page_raw) = raw_path.strip_suffix("/append") {
        let req: AppendPageRequest = match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let page_path = match PagePath::new(page_raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let blocks = if let Some(blocks) = req.blocks {
            blocks
        } else if let Some(md) = req.markdown {
            parse_markdown(page_path.clone(), PageRevision::new(1), &md).blocks
        } else {
            return json_error(
                StatusCode::BAD_REQUEST,
                "append request must include 'blocks' or 'markdown'",
            );
        };
        let base_rev = if state.fault_injection.skip_rev_check {
            None
        } else {
            req.base_rev
        };
        let mut vault = state.vault.lock().await;
        vault.set_activity_source(request_source(&headers));
        return match vault.append_blocks(&page_path, blocks, base_rev) {
            Ok(page) => {
                let _ = state.events_tx.send(VaultEvent::PageUpdated {
                    path: page_path,
                    rev: page.rev,
                });
                Json(page).into_response()
            }
            Err(e) => map_vault_error(e),
        };
    }

    if let Some(page_raw) = raw_path.strip_suffix("/rename") {
        let req: RenamePageRequest = match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let from = match PagePath::new(page_raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let base_rev = if state.fault_injection.skip_rev_check {
            None
        } else {
            req.base_rev
        };
        let mut vault = state.vault.lock().await;
        vault.set_activity_source(request_source(&headers));
        return match vault.rename_page(&from, &req.to, req.update_links.unwrap_or(true), base_rev) {
            Ok(page) => {
                let _ = state.events_tx.send(VaultEvent::PageRenamed {
                    from,
                    to: req.to,
                    rev: page.rev,
                });
                Json(page).into_response()
            }
            Err(e) => map_vault_error(e),
        };
    }

    json_error(
        StatusCode::NOT_FOUND,
        format!("unknown page action: {raw_path}"),
    )
}

pub(crate) async fn list_folders(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    match vault.list_folders() {
        Ok(folders) => Json(FolderListResponse { folders }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn create_folder(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateFolderRequest>,
) -> Response {
    let mut vault = state.vault.lock().await;
    match vault.create_folder(req.path, req.icon, req.color) {
        Ok(summary) => {
            let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            (StatusCode::CREATED, Json(summary)).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn update_folder_meta(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    Json(req): Json<UpdateFolderMetaRequest>,
) -> Response {
    let path = match FolderPath::new(&raw_path) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let mut vault = state.vault.lock().await;
    match vault.update_folder_meta(&path, req.icon, req.color) {
        Ok(summary) => {
            let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            Json(summary).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn delete_folder(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    let path = match FolderPath::new(&raw_path) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let permanent = query.permanent.unwrap_or(false);
    let mut vault = state.vault.lock().await;
    match vault.delete_folder(&path, permanent) {
        Ok(()) => {
            let _ = state.events_tx.send(VaultEvent::VaultRescanned);
            let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            if !permanent {
                let _ = state.events_tx.send(VaultEvent::TrashChanged);
            }
            Json(DeleteFolderResponse { deleted: path }).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn post_folder_action(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if let Some(folder_raw) = raw_path.strip_suffix("/rename") {
        let req: RenameFolderRequest = match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let from = match FolderPath::new(folder_raw) {
            Ok(p) => p,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        };
        let update_links = if state.fault_injection.skip_folder_link_rewrite {
            false
        } else {
            req.update_links.unwrap_or(true)
        };
        let mut vault = state.vault.lock().await;
        return match vault.rename_folder(&from, &req.to, update_links) {
            Ok(summary) => {
                let _ = state.events_tx.send(VaultEvent::VaultRescanned);
                let _ = state.events_tx.send(VaultEvent::FoldersChanged);
                Json(summary).into_response()
            }
            Err(e) => map_vault_error(e),
        };
    }

    json_error(
        StatusCode::NOT_FOUND,
        format!("unknown folder action: {raw_path}"),
    )
}

pub(crate) async fn list_trash(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    match vault.list_trash() {
        Ok(items) => Json(TrashListResponse { items }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn restore_trash_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req: RestoreTrashRequest = if body.is_empty() {
        RestoreTrashRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    format!("invalid restore request: {e}"),
                );
            }
        }
    };
    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    let folders_before: BTreeSet<String> = match vault.list_folders() {
        Ok(folders) => folders
            .into_iter()
            .map(|folder| folder.path.as_str().to_owned())
            .collect(),
        Err(e) => return map_vault_error(e),
    };
    match vault.restore_from_trash(&id, req.dest.as_deref(), req.rename_on_conflict) {
        Ok(outcome) => {
            match outcome.kind {
                TrashItemKind::Page => {
                    if let (Ok(path), Some(page)) =
                        (PagePath::new(&outcome.restored_path), outcome.page.as_ref())
                    {
                        let _ = state.events_tx.send(VaultEvent::PageCreated {
                            path,
                            rev: page.rev,
                        });
                    }
                }
                TrashItemKind::Spreadsheet => {
                    if let Ok(path) = SpreadsheetPath::new(&outcome.restored_path)
                        && let Some(summary) = outcome.spreadsheet.as_ref()
                    {
                        state.spreadsheet_indexer.schedule_full(path.clone());
                        let _ = state.events_tx.send(VaultEvent::SpreadsheetCreated {
                            path,
                            rev: summary.rev,
                        });
                    }
                }
            }
            let folder_added = match vault.list_folders() {
                Ok(folders) => folders
                    .iter()
                    .any(|folder| !folders_before.contains(folder.path.as_str())),
                Err(_) => false,
            };
            if folder_added {
                let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            }
            let _ = state.events_tx.send(VaultEvent::TrashChanged);
            Json(outcome).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn delete_trash_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let mut vault = state.vault.lock().await;
    match vault.delete_trash_item(&id) {
        Ok(()) => {
            let _ = state.events_tx.send(VaultEvent::TrashChanged);
            Json(DeleteTrashItemResponse { deleted: id }).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn empty_trash(State(state): State<Arc<AppState>>) -> Response {
    let mut vault = state.vault.lock().await;
    match vault.empty_trash() {
        Ok(deleted) => {
            let _ = state.events_tx.send(VaultEvent::TrashChanged);
            Json(EmptyTrashResponse { deleted }).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

#[derive(Deserialize)]
pub(crate) struct ListTodosQuery {
    filter: Option<String>,
    page: Option<String>,
    tag: Option<String>,
}

pub(crate) async fn list_todos(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListTodosQuery>,
) -> Response {
    let filter = match query.filter.as_deref() {
        Some("done") => TodoFilter::Done,
        Some("all") => TodoFilter::All,
        _ => TodoFilter::Open,
    };
    let page = match query.page {
        Some(raw) => match PagePath::normalize_with_extension(&raw) {
            Ok(p) => Some(p),
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        },
        None => None,
    };
    let vault = state.vault.lock().await;
    match vault.list_todos_filtered(filter, page.as_ref(), query.tag.as_deref()) {
        Ok(todos) => Json(TodoListResponse { todos }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn list_tags(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    match vault.list_tags() {
        Ok(tags) => Json(TagListResponse { tags }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn graph(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    match vault.build_graph() {
        Ok(graph) => Json(graph).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn add_todo(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AddTodoRequest>,
) -> Response {
    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    match vault.add_todo(req.text, req.page) {
        Ok((page, block_index)) => {
            let _ = state.events_tx.send(VaultEvent::PageUpdated {
                path: page.path.clone(),
                rev: page.rev,
            });
            (
                StatusCode::CREATED,
                Json(AddTodoResponse { page, block_index }),
            )
                .into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn toggle_todo(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ToggleTodoRequest>,
) -> Response {
    let base_rev = if state.fault_injection.skip_rev_check {
        None
    } else {
        req.base_rev
    };
    let mut vault = state.vault.lock().await;
    vault.set_activity_source(request_source(&headers));
    match vault.toggle_todo(&req.page, req.block_index, req.checked, base_rev) {
        Ok(page) => {
            let _ = state.events_tx.send(VaultEvent::PageUpdated {
                path: req.page,
                rev: page.rev,
            });
            Json(page).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

#[derive(Deserialize)]
pub(crate) struct SearchQuery {
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

pub(crate) async fn search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let indexing = state.spreadsheet_indexer.is_indexing();
    let vault = state.vault.lock().await;
    let hits = match vault.search(&query.q, limit) {
        Ok(hits) => hits,
        Err(e) => return map_vault_error(e),
    };
    drop(vault);
    Json(SearchResponse { hits, indexing }).into_response()
}

pub(crate) async fn backlinks(
    State(state): State<Arc<AppState>>,
    Path(raw_path): Path<String>,
) -> Response {
    let vault = state.vault.lock().await;
    let resolved = match vault.resolve_link(&raw_path) {
        Ok(Some(target)) => target,
        Ok(None) => {
            return json_error(StatusCode::NOT_FOUND, format!("page not found: {raw_path}"));
        }
        Err(e) => return map_vault_error(e),
    };
    let backlinks = match vault.backlinks_to(&resolved) {
        Ok(b) => b,
        Err(e) => return map_vault_error(e),
    };
    let outgoing = match &resolved {
        VaultItemPath::Page(page) => match vault.outgoing_links(page) {
            Ok(o) => o,
            Err(e) => return map_vault_error(e),
        },
        VaultItemPath::Spreadsheet(_) => Vec::new(),
    };
    Json(BacklinksResponse {
        backlinks,
        outgoing,
    })
    .into_response()
}

pub(crate) async fn ws_events(
    State(state): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_client(socket, state))
}

async fn handle_ws_client(mut socket: WebSocket, state: Arc<AppState>) {
    let mut rx = state.events_tx.subscribe();
    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        if let Ok(json) = serde_json::to_string(&ev)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        if let Ok(json) = serde_json::to_string(&VaultEvent::VaultRescanned)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

pub(crate) async fn pair_start(
    State(state): State<Arc<AppState>>,
    req: Option<Json<PairStartRequest>>,
) -> Response {
    let requested_host = req
        .and_then(|Json(r)| r.host)
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty());

    let host = if let Some(h) = requested_host {
        h
    } else if let Some(ref adv) = state.advertise_host {
        adv.clone()
    } else {
        tokio::task::spawn_blocking(detect_tailscale_host)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| state.bind_addr.ip().to_string())
    };

    let server_url = format!("http://{host}:{}", state.bind_addr.port());
    let mut pairing = state.pairing.lock().await;
    match pairing.start(server_url, state.pairing_ttl) {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(crate) async fn pair_claim(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PairClaimRequest>,
) -> Response {
    let server_url = {
        let mut pairing = state.pairing.lock().await;
        match pairing.claim(&req.code, state.fault_injection.reuse_pairing_code) {
            Ok(url) => url,
            Err(PairingClaimError::InvalidOrExpired) => {
                return json_error(StatusCode::UNAUTHORIZED, "invalid or expired pairing code");
            }
            Err(PairingClaimError::RateLimited) => {
                return json_error(StatusCode::TOO_MANY_REQUESTS, "too many pairing attempts");
            }
        }
    };

    let mut devices = state.devices.lock().await;
    match devices.register_device(req.device_name) {
        Ok((info, token)) => Json(PairClaimResponse {
            device_id: info.id,
            token,
            server_url,
        })
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(crate) async fn list_devices(State(state): State<Arc<AppState>>) -> Response {
    let devices = state.devices.lock().await;
    Json(DeviceListResponse {
        devices: devices.list(),
    })
    .into_response()
}

pub(crate) async fn revoke_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let mut devices = state.devices.lock().await;
    match devices.revoke(&id) {
        Ok(true) => Json(RevokeDeviceResponse { revoked: id }).into_response(),
        Ok(false) => json_error(StatusCode::NOT_FOUND, format!("device not found: {id}")),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(crate) async fn mcp_http(
    State(state): State<Arc<AppState>>,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    let (resp, events) = crate::mcp::handle_mcp_request_with_state(Arc::clone(&state), req).await;
    for ev in events {
        if let VaultEvent::SpreadsheetCreated { path, .. } = &ev {
            state.spreadsheet_indexer.schedule_full(path.clone());
        }
        let _ = state.events_tx.send(ev);
    }
    match resp {
        Some(r) => Json(r).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

pub(crate) async fn calendar_status(State(state): State<Arc<AppState>>) -> Response {
    let status = state.calendar.refresh_permission().await;
    let preferences = { state.vault.lock().await.load_calendar_preferences() };
    Json(CalendarStatusResponse {
        status,
        preferences,
    })
    .into_response()
}

pub(crate) async fn calendar_sources(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    match vault.list_calendars() {
        Ok(calendars) => Json(CalendarSourcesResponse { calendars }).into_response(),
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn update_calendar_preferences(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateCalendarPreferencesRequest>,
) -> Response {
    let next_prefs = {
        let vault = state.vault.lock().await;
        let mut prefs = vault.load_calendar_preferences();
        if let Some(enabled) = req.enabled {
            prefs.enabled = enabled;
        }
        if let Some(disabled) = req.disabled_calendar_ids {
            prefs.disabled_calendar_ids = disabled;
        }
        if let Some(folder) = req.events_folder {
            prefs.events_folder = folder.trim().trim_matches('/').to_owned();
        }
        if let Err(e) = vault.save_calendar_preferences(&prefs) {
            return map_vault_error(e);
        }
        prefs
    };
    let status = state.calendar.status().await;
    let _ = state.events_tx.send(VaultEvent::CalendarChanged);
    Json(CalendarStatusResponse {
        status,
        preferences: next_prefs,
    })
    .into_response()
}

pub(crate) async fn request_calendar_access(State(state): State<Arc<AppState>>) -> Response {
    let status = state
        .calendar
        .request_access(&state.vault, &state.events_tx)
        .await;
    let preferences = { state.vault.lock().await.load_calendar_preferences() };
    Json(CalendarStatusResponse {
        status,
        preferences,
    })
    .into_response()
}

pub(crate) async fn sync_calendar(State(state): State<Arc<AppState>>) -> Response {
    let status = state
        .calendar
        .sync_now(&state.vault, &state.events_tx)
        .await;
    let preferences = { state.vault.lock().await.load_calendar_preferences() };
    Json(CalendarStatusResponse {
        status,
        preferences,
    })
    .into_response()
}

#[derive(Deserialize)]
pub(crate) struct ListCalendarEventsQuery {
    from: Option<String>,
    to: Option<String>,
    include_disabled: Option<bool>,
}

pub(crate) async fn list_calendar_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListCalendarEventsQuery>,
) -> Response {
    let events = {
        let vault = state.vault.lock().await;
        match vault.list_calendar_events(
            query.from.as_deref(),
            query.to.as_deref(),
            query.include_disabled.unwrap_or(false),
        ) {
            Ok(evs) => evs,
            Err(e) => return map_vault_error(e),
        }
    };
    let status = state.calendar.status().await;
    Json(CalendarEventsResponse { events, status }).into_response()
}

pub(crate) async fn create_event_note(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateEventNoteRequest>,
) -> Response {
    let mut vault = state.vault.lock().await;
    match vault.create_or_open_event_note(&req.event_uid) {
        Ok(page) => {
            let _ = state.events_tx.send(VaultEvent::PageCreated {
                path: page.path.clone(),
                rev: page.rev,
            });
            let _ = state.events_tx.send(VaultEvent::CalendarChanged);
            Json(page).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn open_daily_note(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: OpenDailyNoteRequest = if body.is_empty() {
        OpenDailyNoteRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, e.to_string()),
        }
    };
    let date = match req.date.as_deref() {
        Some(raw) => match parse_daily_date(raw) {
            Ok(date) => date,
            Err(e) => return map_vault_error(e),
        },
        None => chrono::Local::now().date_naive(),
    };
    let mut vault = state.vault.lock().await;
    let folder_existed = match vault.load_daily_preferences().normalized() {
        Ok(prefs) => prefs.folder.is_empty() || vault.root().join(&prefs.folder).is_dir(),
        Err(e) => return map_vault_error(VaultError::Domain(e)),
    };
    match vault.open_or_create_daily_note(date) {
        Ok((page, created)) => {
            if created {
                let _ = state.events_tx.send(VaultEvent::PageCreated {
                    path: page.path.clone(),
                    rev: page.rev,
                });
                if !folder_existed {
                    let _ = state.events_tx.send(VaultEvent::FoldersChanged);
                }
            }
            Json(DailyNoteResponse { page, created }).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn daily_preferences(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    let prefs = vault.load_daily_preferences();
    Json(prefs).into_response()
}

pub(crate) async fn update_daily_preferences(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateDailyPreferencesRequest>,
) -> Response {
    let prefs = match (DailyNotesPreferences { folder: req.folder }).normalized() {
        Ok(prefs) => prefs,
        Err(e) => return map_vault_error(VaultError::Domain(e)),
    };
    let vault = state.vault.lock().await;
    if let Err(e) = vault.save_daily_preferences(&prefs) {
        return map_vault_error(e);
    }
    Json(prefs).into_response()
}

pub(crate) async fn list_templates(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.lock().await;
    let templates = match vault.list_templates() {
        Ok(templates) => templates,
        Err(e) => return map_vault_error(e),
    };
    let preferences = vault.load_template_preferences();
    Json(TemplateListResponse {
        templates,
        preferences,
    })
    .into_response()
}

pub(crate) async fn update_template_preferences(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TemplatePreferences>,
) -> Response {
    let prefs = match req.normalized() {
        Ok(prefs) => prefs,
        Err(e) => return map_vault_error(VaultError::Domain(e)),
    };
    let vault = state.vault.lock().await;
    if let Err(e) = vault.save_template_preferences(&prefs) {
        return map_vault_error(e);
    }
    Json(prefs).into_response()
}

pub(crate) async fn apply_template(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ApplyTemplateRequest>,
) -> Response {
    let mut vault = state.vault.lock().await;
    let folder_existed = req
        .path
        .folder()
        .is_none_or(|folder| vault.root().join(folder).is_dir());
    match vault.create_page_from_template(req.path.clone(), &req.template, req.title, None) {
        Ok(page) => {
            let _ = state.events_tx.send(VaultEvent::PageCreated {
                path: req.path.clone(),
                rev: page.rev,
            });
            if !folder_existed {
                let _ = state.events_tx.send(VaultEvent::FoldersChanged);
            }
            (StatusCode::CREATED, Json(page)).into_response()
        }
        Err(e) => map_vault_error(e),
    }
}

pub(crate) async fn git_status(State(state): State<Arc<AppState>>) -> Response {
    let root = { state.vault.lock().await.root().to_path_buf() };
    let result = tokio::task::spawn_blocking(move || rain_core::git_status(&root)).await;
    match result {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(err)) => map_vault_error(err),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "git status task failed"),
    }
}

pub(crate) async fn git_init(State(state): State<Arc<AppState>>) -> Response {
    let root = { state.vault.lock().await.root().to_path_buf() };
    let result = tokio::task::spawn_blocking(move || rain_core::git_init(&root)).await;
    match result {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(err)) => map_vault_error(err),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "git init task failed"),
    }
}

pub(crate) async fn git_commit(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: GitCommitRequest = if body.is_empty() {
        GitCommitRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(err) => return json_error(StatusCode::BAD_REQUEST, err.to_string()),
        }
    };
    let root = { state.vault.lock().await.root().to_path_buf() };
    let message = req.message;
    let result = tokio::task::spawn_blocking(move || {
        rain_core::git_commit_snapshot(&root, message.as_deref())
    })
    .await;
    match result {
        Ok(Ok(commit)) => Json(commit).into_response(),
        Ok(Err(err)) => map_vault_error(err),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "git commit task failed"),
    }
}

pub(crate) async fn git_sync(State(state): State<Arc<AppState>>) -> Response {
    let root = { state.vault.lock().await.root().to_path_buf() };
    let result = tokio::task::spawn_blocking(move || rain_core::git_sync(&root)).await;
    let sync = match result {
        Ok(Ok(sync)) => sync,
        Ok(Err(err)) => return map_vault_error(err),
        Err(_) => {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "git sync task failed");
        }
    };
    if sync.pulled {
        let mut vault = state.vault.lock().await;
        let _ = vault.resync_all();
        let mut events = vault.resync_all_spreadsheets().unwrap_or_default();
        events.push(VaultEvent::VaultRescanned);
        drop(vault);
        for event in events {
            match &event {
                VaultEvent::SpreadsheetCreated { path, .. }
                | VaultEvent::SpreadsheetUpdated { path, .. } => {
                    state.spreadsheet_indexer.schedule_full(path.clone());
                }
                _ => {}
            }
            let _ = state.events_tx.send(event);
        }
    }
    Json(sync).into_response()
}
