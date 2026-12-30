//! Wire-compatible protocol types for [`crate::RainClient`].

use std::collections::BTreeSet;

use rain_core::{
    ActivityEntry, AttachmentInfo, Backlink, Block, CalendarEvent, CalendarPreferences,
    CalendarSource, CalendarSyncStatus, FolderPath, FolderSummary, Frontmatter,
    MarkdownImportOptions, OutgoingLink, Page, PagePath, PageQueryRow, PageRevision,
    PageSnapshotSummary, PageSummary, ResultChange, SavedView, SearchHit, SheetCellRef,
    SpreadsheetPath, SpreadsheetRevision, SpreadsheetSummary, TagSummary, TemplatePreferences,
    TemplateSummary, TodoItem, TrashItem,
};
use serde::{Deserialize, Serialize};

/// Response for `GET /v1/health`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthInfo {
    /// Service status string (`"ok"`).
    pub status: String,
    /// Server version.
    pub version: String,
}

/// Response for `GET /v1/vault`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultInfo {
    /// Server vault path.
    pub vault_path: String,
    /// Indexed page count.
    pub page_count: usize,
    /// Spreadsheet file count.
    #[serde(default)]
    pub spreadsheet_count: usize,
    /// Open todo count.
    pub open_todos: usize,
    /// Total todo count.
    pub total_todos: usize,
    /// Bound socket address.
    pub bind_addr: String,
    /// Detected or advertised Tailscale host, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_host: Option<String>,
}

/// Response for `POST /v1/todos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddTodoResult {
    /// Updated owning page.
    pub page: Page,
    /// Zero-based block index of the added todo.
    pub block_index: usize,
}

/// Response for `GET /v1/backlinks/{*path}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinksBundle {
    /// Incoming backlinks pointing to the page.
    pub backlinks: Vec<Backlink>,
    /// Outgoing wikilinks from the page.
    pub outgoing: Vec<OutgoingLink>,
}

/// Response for `POST /v1/pair/start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStartInfo {
    /// Single-use 128-bit hex pairing code.
    pub code: String,
    /// RFC 3339 expiration timestamp.
    pub expires_at: String,
    /// Time-to-live in seconds.
    pub ttl_seconds: u64,
    /// `rain://pair?url=http://<host>:<port>&code=<code>` URI.
    pub uri: String,
    /// QR module matrix (`true` = dark module).
    pub qr_modules: Vec<Vec<bool>>,
    /// Base HTTP URL encoded in the pairing URI.
    pub server_url: String,
}

/// Response for `POST /v1/pair/claim`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairClaimInfo {
    /// Registered device identifier.
    pub device_id: String,
    /// Newly issued bearer token.
    pub token: String,
    /// Server base HTTP URL.
    pub server_url: String,
}

/// Public metadata for a paired device.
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

#[derive(Deserialize)]
pub(crate) struct PageListEnvelope {
    pub(crate) pages: Vec<PageSummary>,
    #[serde(default)]
    pub(crate) spreadsheets: Vec<SpreadsheetSummary>,
}

#[derive(Deserialize)]
pub(crate) struct AttachmentListEnvelope {
    pub(crate) attachments: Vec<AttachmentInfo>,
}

#[derive(Deserialize)]
pub(crate) struct ActivityListEnvelope {
    pub(crate) entries: Vec<ActivityEntry>,
}

#[derive(Deserialize)]
pub(crate) struct PageHistoryEnvelope {
    pub(crate) snapshots: Vec<PageSnapshotSummary>,
}

#[derive(Deserialize)]
pub(crate) struct SpreadsheetListEnvelope {
    pub(crate) spreadsheets: Vec<SpreadsheetSummary>,
}

#[derive(Deserialize)]
pub(crate) struct ResultChangeEnvelope {
    pub(crate) error: String,
    pub(crate) changes: Vec<ResultChange>,
    pub(crate) total: usize,
}

#[derive(Deserialize)]
pub(crate) struct SpreadsheetConflictEnvelope {
    pub(crate) current_rev: SpreadsheetRevision,
    pub(crate) cells: Vec<SheetCellRef>,
    #[serde(default)]
    pub(crate) reason: String,
}

#[derive(Serialize)]
pub(crate) struct CreateSpreadsheetBody<'a> {
    pub(crate) path: &'a SpreadsheetPath,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sheet_name: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct ImportSpreadsheetBody<'a> {
    pub(crate) text: &'a str,
}

#[derive(Serialize)]
pub(crate) struct RenameSpreadsheetBody<'a> {
    pub(crate) to: &'a SpreadsheetPath,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<SpreadsheetRevision>,
}

#[derive(Deserialize)]
pub(crate) struct FolderListEnvelope {
    pub(crate) folders: Vec<FolderSummary>,
}

#[derive(Serialize)]
pub(crate) struct CreateFolderBody<'a> {
    pub(crate) path: &'a FolderPath,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) icon: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct UpdateFolderMetaBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) icon: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) color: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct RenameFolderBody<'a> {
    pub(crate) to: &'a FolderPath,
    pub(crate) update_links: bool,
}

#[derive(Deserialize)]
pub(crate) struct TodoListEnvelope {
    pub(crate) todos: Vec<TodoItem>,
}

#[derive(Deserialize)]
pub(crate) struct TrashListEnvelope {
    pub(crate) items: Vec<TrashItem>,
}

#[derive(Serialize)]
pub(crate) struct RestoreTrashBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dest: Option<&'a str>,
    pub(crate) rename_on_conflict: bool,
}

#[derive(Deserialize)]
pub(crate) struct EmptyTrashEnvelope {
    pub(crate) deleted: usize,
}

#[derive(Deserialize)]
pub(crate) struct QueryResponseEnvelope {
    pub(crate) rows: Vec<PageQueryRow>,
}

#[derive(Deserialize)]
pub(crate) struct TagListEnvelope {
    pub(crate) tags: Vec<TagSummary>,
}

#[derive(Deserialize)]
pub(crate) struct ViewListEnvelope {
    pub(crate) views: Vec<SavedView>,
}

#[derive(Deserialize)]
pub(crate) struct DeleteViewEnvelope {
    pub(crate) deleted: bool,
}

#[derive(Serialize)]
pub(crate) struct SetPagePropertyBody<'a> {
    pub(crate) key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) value: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct GitCommitBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) message: Option<&'a str>,
}

/// Search hits plus whether more Spreadsheet indexing is still in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchResults {
    /// Ranked full-text search hits returned now.
    pub hits: Vec<SearchHit>,
    /// True while one or more Spreadsheets are still being indexed or calculated.
    pub indexing: bool,
}

#[derive(Deserialize)]
pub(crate) struct SearchEnvelope {
    pub(crate) hits: Vec<SearchHit>,
    #[serde(default)]
    pub(crate) indexing: bool,
}

#[derive(Deserialize)]
pub(crate) struct DeviceListEnvelope {
    pub(crate) devices: Vec<DeviceInfo>,
}

#[derive(Deserialize)]
pub(crate) struct ConflictEnvelope {
    pub(crate) current_rev: PageRevision,
    pub(crate) current_page: Page,
}

#[derive(Deserialize)]
pub(crate) struct ErrorEnvelope {
    pub(crate) error: String,
}

#[derive(Serialize)]
pub(crate) struct ClipUrlBody<'a> {
    pub(crate) url: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<&'a str>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    pub(crate) tags: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) html: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct MarkdownImportBody<'a> {
    pub(crate) source_dir: &'a str,
    pub(crate) options: &'a MarkdownImportOptions,
}

#[derive(Serialize)]
pub(crate) struct CreatePageBody<'a> {
    pub(crate) path: &'a PagePath,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) body: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct UpdateBlocksBody<'a> {
    pub(crate) frontmatter: &'a Frontmatter,
    pub(crate) blocks: &'a [Block],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<PageRevision>,
}

#[derive(Serialize)]
pub(crate) struct UpdateMarkdownBody<'a> {
    pub(crate) markdown: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<PageRevision>,
}

#[derive(Serialize)]
pub(crate) struct AppendBlocksBody<'a> {
    pub(crate) blocks: &'a [Block],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<PageRevision>,
}

#[derive(Serialize)]
pub(crate) struct AppendMarkdownBody<'a> {
    pub(crate) markdown: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<PageRevision>,
}

#[derive(Serialize)]
pub(crate) struct RenamePageBody<'a> {
    pub(crate) to: &'a PagePath,
    pub(crate) update_links: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<PageRevision>,
}

#[derive(Serialize)]
pub(crate) struct AddTodoBody<'a> {
    pub(crate) text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) page: Option<&'a PagePath>,
}

#[derive(Serialize)]
pub(crate) struct ToggleTodoBody<'a> {
    pub(crate) page: &'a PagePath,
    pub(crate) block_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) base_rev: Option<PageRevision>,
}

#[derive(Serialize)]
pub(crate) struct PairStartBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) host: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct PairClaimBody<'a> {
    pub(crate) code: &'a str,
    pub(crate) device_name: &'a str,
}

/// Response for `GET /v1/calendar/status`, `PUT /v1/calendar/preferences`, `POST /v1/calendar/request-access`, `POST /v1/calendar/sync`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarStatusBundle {
    /// Current calendar provider and sync status.
    pub status: CalendarSyncStatus,
    /// Persisted calendar preferences.
    pub preferences: CalendarPreferences,
}

/// Response for `GET /v1/calendar/events`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEventsBundle {
    /// Matching cached event occurrences.
    pub events: Vec<CalendarEvent>,
    /// Current sync status.
    pub status: CalendarSyncStatus,
}

#[derive(Deserialize)]
pub(crate) struct CalendarSourcesEnvelope {
    pub(crate) calendars: Vec<CalendarSource>,
}

#[derive(Serialize)]
pub(crate) struct UpdateCalendarPreferencesBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) disabled_calendar_ids: Option<&'a BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) events_folder: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct CreateEventNoteBody<'a> {
    pub(crate) event_uid: &'a str,
}

/// Response for `POST /v1/daily`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyNoteResponse {
    /// Opened or newly created Daily Note page.
    pub page: Page,
    /// `true` when the page was created by this request.
    pub created: bool,
}

#[derive(Serialize)]
pub(crate) struct OpenDailyNoteBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) date: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct UpdateDailyPreferencesBody<'a> {
    pub(crate) folder: &'a str,
}

/// Response for `GET /v1/templates`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatesBundle {
    /// Templates discovered under the configured templates folder.
    pub templates: Vec<TemplateSummary>,
    /// Persisted template preferences.
    pub preferences: TemplatePreferences,
}

#[derive(Serialize)]
pub(crate) struct ApplyTemplateBody<'a> {
    pub(crate) template: &'a PagePath,
    pub(crate) path: &'a PagePath,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<&'a str>,
}
