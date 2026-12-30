//! Shared HTTP REST, WebSocket, and pairing protocol DTOs for `rain-server`.

use std::collections::BTreeSet;

use rain_core::{
    ActivityEntry, AttachmentInfo, Backlink, Block, CalendarEvent, CalendarPreferences,
    CalendarSource, CalendarSyncStatus, FolderPath, FolderSummary, Frontmatter,
    MarkdownImportOptions, OutgoingLink, Page, PagePath, PageQueryRow, PageRevision,
    PageSnapshotSummary, PageSummary, RestoreOutcome, ResultChange, SavedView, SearchHit,
    SheetCellRef, SpreadsheetPath, SpreadsheetRevision, SpreadsheetSummary, TagSummary,
    TemplatePreferences, TemplateSummary, TodoItem, TrashItem,
};
use serde::{Deserialize, Serialize};

/// Response for `GET /v1/health`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Service status string (`"ok"`).
    pub status: String,
    /// Server crate version.
    pub version: String,
}

/// Response for `GET /v1/vault`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultInfoResponse {
    /// Absolute path to the vault directory on the server host.
    pub vault_path: String,
    /// Number of indexed pages.
    pub page_count: usize,
    /// Number of Spreadsheet files in the vault.
    #[serde(default)]
    pub spreadsheet_count: usize,
    /// Total open (unchecked) todos across the vault.
    pub open_todos: usize,
    /// Total todos across the vault.
    pub total_todos: usize,
    /// Bound socket address.
    pub bind_addr: String,
    /// Advertised or detected Tailscale host/IP, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_host: Option<String>,
}

/// Response for `GET /v1/attachments`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentListResponse {
    /// Stored attachments sorted by vault-relative path.
    pub attachments: Vec<AttachmentInfo>,
}

/// Response for `GET /v1/pages`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageListResponse {
    /// Indexed page summaries.
    pub pages: Vec<PageSummary>,
    /// Spreadsheet summaries in the same folder scope.
    #[serde(default)]
    pub spreadsheets: Vec<SpreadsheetSummary>,
}

/// Response for `POST /v1/query`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryResponse {
    /// Matching Pages projected with requested properties.
    pub rows: Vec<PageQueryRow>,
}

/// Response for `GET /v1/views`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewListResponse {
    /// Saved database views.
    pub views: Vec<SavedView>,
}

/// Response for `DELETE /v1/views/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteViewResponse {
    /// Whether a saved view with the requested id was removed.
    pub deleted: bool,
}

/// Response for `GET /v1/activity`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityListResponse {
    /// Newest activity entries first.
    pub entries: Vec<ActivityEntry>,
}

/// Response for `GET /v1/pages/{*path}/history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageHistoryResponse {
    /// Newest Page snapshots first.
    pub snapshots: Vec<PageSnapshotSummary>,
}

/// Request body for `PATCH /v1/pages/{*path}/property`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetPagePropertyRequest {
    /// Custom frontmatter property key.
    pub key: String,
    /// New trimmed value, or `None` / empty to remove the property.
    #[serde(default)]
    pub value: Option<String>,
}

/// Response for `GET /v1/tags`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagListResponse {
    /// Tags with Page counts.
    pub tags: Vec<TagSummary>,
}

/// Response for `GET /v1/spreadsheets`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpreadsheetListResponse {
    /// Spreadsheet file summaries.
    pub spreadsheets: Vec<SpreadsheetSummary>,
}

/// Request body for `POST /v1/spreadsheets`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSpreadsheetRequest {
    /// Target vault-relative spreadsheet path.
    pub path: SpreadsheetPath,
    /// Optional name for the initial Sheet (defaults to `Sheet1`).
    #[serde(default, alias = "sheet")]
    pub sheet_name: Option<String>,
}

/// Request body for `POST /v1/spreadsheets/{*path}/import`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSpreadsheetRequest {
    /// Canonical `.sheet` text produced by the importer.
    pub text: String,
}

/// Conflict response for applying an Edit Batch (`409 Conflict`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpreadsheetConflictResponse {
    /// Human-readable conflict message.
    pub error: String,
    /// Current Spreadsheet revision.
    pub current_rev: SpreadsheetRevision,
    /// Cells in the batch that changed since `base_rev`.
    pub cells: Vec<SheetCellRef>,
    /// Why the batch was refused (cells changed, rows or columns moved, Sheets changed).
    #[serde(default)]
    pub reason: String,
}

/// Result-check refusal response for applying an Edit Batch (\`400 Bad Request\`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultChangeResponse {
    /// Human-readable explanation naming up to five cells and the total.
    pub error: String,
    /// Up to five cells whose results would change without a legitimate cause.
    pub changes: Vec<ResultChange>,
    /// Total number of cells whose results would change.
    pub total: usize,
}

/// Request body for `POST /v1/clip`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipRequest {
    /// Public HTTP(S) URL to clip.
    pub url: String,
    /// Optional custom vault-relative destination Page path (or trailing-slash folder).
    #[serde(default)]
    pub path: Option<String>,
    /// Extra tags to include alongside the default `clipped` tag.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional pre-fetched HTML override used for offline/deterministic clipping.
    #[serde(default)]
    pub html: Option<String>,
}

/// Request body for `POST /v1/import-markdown/plan` and `POST /v1/import-markdown/execute`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImportRequest {
    /// Source folder path on the server host.
    pub source_dir: String,
    /// Destination folder and conflict policy options.
    #[serde(default)]
    pub options: MarkdownImportOptions,
}

/// Request body for `POST /v1/pages`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePageRequest {
    /// Target vault-relative page path.
    pub path: PagePath,
    /// Optional explicit page title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional initial Markdown body.
    #[serde(default)]
    pub body: Option<String>,
}

/// Request body for `PUT /v1/pages/{*path}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePageRequest {
    /// Optional structured frontmatter (paired with `blocks`).
    #[serde(default)]
    pub frontmatter: Option<Frontmatter>,
    /// Optional structured block list.
    #[serde(default)]
    pub blocks: Option<Vec<Block>>,
    /// Optional raw Markdown body (takes precedence when `blocks` is omitted).
    #[serde(default)]
    pub markdown: Option<String>,
    /// Optional optimistic concurrency revision check.
    #[serde(default)]
    pub base_rev: Option<PageRevision>,
}

/// Request body for `POST /v1/pages/{*path}/append`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendPageRequest {
    /// Optional structured blocks to append.
    #[serde(default)]
    pub blocks: Option<Vec<Block>>,
    /// Optional Markdown snippet parsed into blocks and appended.
    #[serde(default)]
    pub markdown: Option<String>,
    /// Optional optimistic concurrency revision check.
    #[serde(default)]
    pub base_rev: Option<PageRevision>,
}

/// Request body for `POST /v1/pages/{*path}/rename`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamePageRequest {
    /// Destination vault-relative page path.
    pub to: PagePath,
    /// Whether to rewrite incoming wikilinks in referencing pages.
    #[serde(default)]
    pub update_links: Option<bool>,
    /// Optional optimistic concurrency revision check.
    #[serde(default)]
    pub base_rev: Option<PageRevision>,
}

/// Response for `DELETE /v1/pages/{*path}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletePageResponse {
    /// Path of the deleted page.
    pub deleted: PagePath,
}

/// Request body for `POST /v1/spreadsheets/{*path}/rename`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameSpreadsheetRequest {
    /// Destination vault-relative spreadsheet path.
    pub to: SpreadsheetPath,
    /// Optional optimistic concurrency revision check.
    #[serde(default)]
    pub base_rev: Option<SpreadsheetRevision>,
}

/// Response for `DELETE /v1/spreadsheets/{*path}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteSpreadsheetResponse {
    /// Path of the deleted Spreadsheet.
    pub deleted: SpreadsheetPath,
}

/// Response for `GET /v1/trash`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashListResponse {
    /// Deleted Pages and Spreadsheets held in Trash, newest first.
    pub items: Vec<TrashItem>,
}

/// Request body for `POST /v1/trash/{id}/restore`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTrashRequest {
    /// Optional destination vault-relative path override.
    #[serde(default)]
    pub dest: Option<String>,
    /// Choose a ` (restored)` suffix instead of failing when the destination exists.
    #[serde(default)]
    pub rename_on_conflict: bool,
}

/// Response body returned by `POST /v1/trash/{id}/restore`.
pub type RestoreTrashResponse = RestoreOutcome;

/// Response for `DELETE /v1/trash/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteTrashItemResponse {
    /// Permanently deleted Trash item id.
    pub deleted: String,
}

/// Response for `DELETE /v1/trash`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmptyTrashResponse {
    /// Number of Trash items permanently removed.
    pub deleted: usize,
}

/// Response for `GET /v1/folders`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderListResponse {
    /// Vault folders (including empty folders) merged with icon/color metadata.
    pub folders: Vec<FolderSummary>,
}

/// Request body for `POST /v1/folders`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFolderRequest {
    /// Vault-relative folder path.
    pub path: FolderPath,
    /// Optional icon slug.
    #[serde(default)]
    pub icon: Option<String>,
    /// Optional color swatch slug.
    #[serde(default)]
    pub color: Option<String>,
}

/// Request body for `PUT /v1/folders/{*path}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateFolderMetaRequest {
    /// Optional icon slug (`None` or empty clears).
    #[serde(default)]
    pub icon: Option<String>,
    /// Optional color swatch slug (`None` or empty clears).
    #[serde(default)]
    pub color: Option<String>,
}

/// Request body for `POST /v1/folders/{*path}/rename`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameFolderRequest {
    /// Destination vault-relative folder path.
    pub to: FolderPath,
    /// Whether to rewrite incoming wikilinks for pages inside the folder.
    #[serde(default)]
    pub update_links: Option<bool>,
}

/// Response for `DELETE /v1/folders/{*path}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteFolderResponse {
    /// Path of the deleted folder.
    pub deleted: FolderPath,
}

/// Response body for `409 Conflict`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictResponse {
    /// Human-readable conflict message.
    pub error: String,
    /// Latest revision stored on the server.
    pub current_rev: PageRevision,
    /// Latest parsed page from the server.
    pub current_page: Page,
}

/// Response for `GET /v1/todos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoListResponse {
    /// Matching todo items across the vault.
    pub todos: Vec<TodoItem>,
}

/// Request body for `POST /v1/todos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddTodoRequest {
    /// Todo inline Markdown text.
    pub text: String,
    /// Optional target page path (defaults to Inbox).
    #[serde(default)]
    pub page: Option<PagePath>,
}

/// Response for `POST /v1/todos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddTodoResponse {
    /// Updated owning page.
    pub page: Page,
    /// Zero-based block index of the added todo.
    pub block_index: usize,
}

/// Request body for `POST /v1/todos/toggle`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggleTodoRequest {
    /// Owning page path.
    pub page: PagePath,
    /// Zero-based block index of the todo.
    pub block_index: usize,
    /// Explicit checked state; toggles when omitted.
    #[serde(default)]
    pub checked: Option<bool>,
    /// Optional optimistic concurrency revision check.
    #[serde(default)]
    pub base_rev: Option<PageRevision>,
}

/// Response for `GET /v1/search`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    /// Ranked full-text search hits.
    pub hits: Vec<SearchHit>,
    /// True while one or more Spreadsheets are still being indexed or calculated;
    /// clients can ask again until this is false.
    #[serde(default)]
    pub indexing: bool,
}

/// Response for `GET /v1/backlinks/{*path}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinksResponse {
    /// Incoming backlinks pointing to the page.
    pub backlinks: Vec<Backlink>,
    /// Outgoing wikilinks from the page.
    pub outgoing: Vec<OutgoingLink>,
}

/// Request body for `POST /v1/pair/start`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStartRequest {
    /// Optional hostname/IP override for the pairing URI.
    #[serde(default)]
    pub host: Option<String>,
}

/// Response for `POST /v1/pair/start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStartResponse {
    /// Single-use 128-bit hex pairing code.
    pub code: String,
    /// RFC 3339 expiration timestamp.
    pub expires_at: String,
    /// Time-to-live in seconds.
    pub ttl_seconds: u64,
    /// `rain://pair?url=http://<host>:<port>&code=<code>` URI.
    pub uri: String,
    /// QR code module grid (`true` = dark module).
    pub qr_modules: Vec<Vec<bool>>,
    /// Base HTTP URL embedded in the pairing URI.
    pub server_url: String,
}

/// Request body for `POST /v1/pair/claim`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairClaimRequest {
    /// Single-use pairing code scanned from the QR code.
    pub code: String,
    /// Human-readable device name.
    pub device_name: String,
}

/// Response for `POST /v1/pair/claim`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairClaimResponse {
    /// Unique identifier for the newly paired device.
    pub device_id: String,
    /// Plaintext bearer token (returned exactly once; stored hashed on the server).
    pub token: String,
    /// Base HTTP URL of the server.
    pub server_url: String,
}

/// Public metadata for a paired device (never includes token hash).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Unique device identifier.
    pub id: String,
    /// Human-readable device name.
    pub name: String,
    /// RFC 3339 pairing timestamp.
    pub created_at: String,
    /// Whether this device has been revoked.
    pub revoked: bool,
}

/// Response for `GET /v1/devices`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceListResponse {
    /// Registered paired devices.
    pub devices: Vec<DeviceInfo>,
}

/// Response for `DELETE /v1/devices/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeDeviceResponse {
    /// ID of the revoked device.
    pub revoked: String,
}

/// Generic JSON error envelope for non-conflict HTTP errors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    /// Human-readable error message.
    pub error: String,
}

/// Loopback server discovery record persisted at `.rain/server.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerDiscoveryInfo {
    /// Base HTTP URL (`http://127.0.0.1:<port>`).
    pub url: String,
    /// Server process ID.
    pub pid: u32,
    /// Bound socket address.
    pub bind_addr: String,
}

/// Response for `GET /v1/calendar/status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarStatusResponse {
    /// Current provider authorization and sync status.
    pub status: CalendarSyncStatus,
    /// Persisted calendar preferences.
    pub preferences: CalendarPreferences,
}

/// Response for `GET /v1/calendar/sources`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSourcesResponse {
    /// Cached calendar sources merged with `enabled` toggles.
    pub calendars: Vec<CalendarSource>,
}

/// Request body for `PUT /v1/calendar/preferences`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCalendarPreferencesRequest {
    /// Optional toggle for enabling/disabling calendar sync.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional replacement set of disabled calendar IDs.
    #[serde(default)]
    pub disabled_calendar_ids: Option<BTreeSet<String>>,
    /// Optional events folder override (`""` for vault root).
    #[serde(default, alias = "meetings_folder")]
    pub events_folder: Option<String>,
}

/// Response for `GET /v1/calendar/events`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEventsResponse {
    /// Matching cached event occurrences joined with linked event notes.
    pub events: Vec<CalendarEvent>,
    /// Latest sync status.
    pub status: CalendarSyncStatus,
}

/// Request body for `POST /v1/calendar/event-note`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateEventNoteRequest {
    /// Calendar event occurrence UID (`"{event_id}@{start_at}"`).
    pub event_uid: String,
}

/// Request body for `POST /v1/daily`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenDailyNoteRequest {
    /// Optional `YYYY-MM-DD` date (defaults to the server's local today).
    #[serde(default)]
    pub date: Option<String>,
}

/// Response for `POST /v1/daily`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyNoteResponse {
    /// Opened or newly created Daily Note page.
    pub page: Page,
    /// `true` when the page was created by this request.
    pub created: bool,
}

/// Request body for `PUT /v1/daily/preferences`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateDailyPreferencesRequest {
    /// Vault-relative folder for daily notes (`""` for vault root).
    pub folder: String,
}

/// Response for `GET /v1/templates`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateListResponse {
    /// Templates discovered under the configured templates folder.
    pub templates: Vec<TemplateSummary>,
    /// Persisted template preferences.
    pub preferences: TemplatePreferences,
}

/// Request body for `POST /v1/templates/apply`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyTemplateRequest {
    /// Vault-relative path of the template Page.
    pub template: PagePath,
    /// Destination vault-relative Page path.
    pub path: PagePath,
    /// Optional explicit page title.
    #[serde(default)]
    pub title: Option<String>,
}

/// Request body for `POST /v1/git/commit`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitRequest {
    /// Optional snapshot commit message; defaults to a timestamped Rain snapshot message.
    #[serde(default)]
    pub message: Option<String>,
}
