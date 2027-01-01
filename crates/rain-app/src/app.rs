//! Core `RainApp` state, background Tokio/WebSocket bridge, connection modes, and Rune `AppSpec`.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use rain_client::{BacklinksBundle, ClientError, DeviceInfo, PairStartInfo, RainClient};
use rain_core::{
    ActivityEntry, AppSettings, AttachmentInfo, AttachmentPath, Block, BlockKind, CalendarEvent,
    CalendarPermission, CalendarPreferences, CalendarSource, CalendarSyncStatus, CellRange,
    ConnectionMode, CreateSpreadsheetResponse, DailyNotesPreferences, ExportedSpreadsheet,
    FolderPath, FolderSummary, Frontmatter, GitCommitResult, GitStatus, GitSyncResult, ImportPlan,
    Page, PageExportFormat, PageHistoryDiff, PagePath, PageQueryRow, PageRevision,
    PageSnapshotSummary, PageSummary, ProseFont, ProseSize, RestoreOutcome, RollupOp, SavedView,
    SavedViewLayout, SearchHit, SpreadsheetCells, SpreadsheetOverview, SpreadsheetPath,
    SpreadsheetRevision, SpreadsheetStats, SpreadsheetSummary, TagSummary, TemplatePreferences,
    TemplateSummary, ThemeMode, ThemePreset, TodoFilter, TodoItem, TrashItem, VaultEvent,
    VaultGraph, VaultItemPath, column_letters, compute_rollups, default_settings_path,
    extract_tags, normalize_tag, parse_markdown, parse_rain_query_spec, parse_rain_sheet_spec,
    resolve_attachment_path, resolve_vault_path_from_env,
};
use rain_server::protocol::ServerDiscoveryInfo;
use rain_server::{RainServer, ServerConfig, ServerHandle};
use rune::{
    AppHandle, AppSpec, ClipboardContent, Color, Cx, El, ImageCache, Key, KeyEvent, TextEdit,
    Titlebar, Tracked, Tx, Waker, col, el, row,
};

/// Unified custom titlebar height in points across macOS chrome bands.
pub const TITLEBAR_HEIGHT: f32 = 38.0;

/// How long a code block's Copy button keeps its "Copied" feedback.
pub const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

/// Window chrome metrics read from Rune's `Cx` during view construction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowChrome {
    pub bar_height: f32,
    pub leading_inset: f32,
    pub top_inset: f32,
    pub content_top_pad: f32,
}

impl Default for WindowChrome {
    fn default() -> Self {
        Self {
            bar_height: TITLEBAR_HEIGHT,
            leading_inset: 0.0,
            top_inset: 0.0,
            content_top_pad: 0.0,
        }
    }
}

/// Custom Rune [`Titlebar`] configuration for Rain.
#[must_use]
pub const fn app_titlebar() -> Titlebar {
    Titlebar::new(TITLEBAR_HEIGHT)
}

/// Dynamic [`Titlebar`] matching the active theme preset and sidebar state.
///
/// On floating-sidebar themes (`Sunshower`, `Cloudberry`, `Greenhouse`), shifts the macOS traffic
/// lights inside the floating glass sidebar card so they stay concentrically padded and level with
/// the sidebar collapse button and main topbar.
#[must_use]
pub fn titlebar_for_state(state: &RainApp, env_dark: bool) -> Titlebar {
    let palette =
        ThemePalette::for_theme(state.settings.theme_preset, state.settings.theme, env_dark);
    if palette.floating_sidebar && state.sidebar_open {
        let inset = palette.sidebar_inset;
        Titlebar::new(TITLEBAR_HEIGHT + inset).traffic_lights(inset + 16.0, inset + 13.0)
    } else {
        app_titlebar()
    }
}
use tokio::runtime::{Builder, Runtime};

use crate::deep_link::{RainDeepLink, parse_deep_link};
use crate::editor::find::{
    FindReplaceState, recompute_matches, replace_all, replace_current, step_match,
};
use crate::editor::highlight::apply_code_highlights;
use crate::editor::inline::{
    WIKILINK_PILL_PREFIX, link_at_caret_or_selection, markdown_to_text_edit, sanitize_external_url,
};
use crate::editor::model::{
    CODE_LANGUAGES, CodeLangPickerState, ConflictBanner, EditorBlock, EditorBlockKind, EditorDoc,
    LinkPopoverState,
};
use crate::editor::ops::{
    apply_inline_link, copy_selected_blocks_markdown, delete_selected_blocks,
    indent_selected_blocks, paste_markdown_blocks, paste_tsv_into_table, redo_doc,
    remove_inline_link, select_all_blocks, set_code_block_language, undo_doc,
};
use crate::editor::properties::{add_page_tag, set_page_property};
use crate::graph::compute_graph_layout;
use crate::history::{NavHistory, NavLocation};
use crate::organize::PendingSheetTarget;
use crate::persistence::Persistence;
use crate::recent;
use crate::sheet_files::FileTransferState;
use crate::spreadsheet::{BlockRequest, SpreadsheetState, StatsRequest};
use crate::spreadsheet_edit::{EditMode, SheetRegion};
use crate::tabs::{SplitContent, SplitPaneState, TabTarget, WorkspaceTabs};
use crate::ui::backlinks::BacklinksState;
use crate::ui::clip_modal::ClipModalState;
use crate::ui::delete_modal::{DeleteModalState, DeleteTarget};
use crate::ui::folder_modal::{FolderModalState, MovePageModalState};
use crate::ui::graph_view::{GRAPH_MAX_ZOOM, GRAPH_MIN_ZOOM, GraphViewState};
use crate::ui::home_view::{self, CaptureKind, HomeViewState};
use crate::ui::import_md_modal::ImportMdModalState;
use crate::ui::pair_modal::PairModalState;
use crate::ui::palette::PaletteState;
use crate::ui::quit_modal::QuitConfirmState;
use crate::ui::template_modal::TemplateModalState;
use crate::ui::theme::{ThemePalette, color_scheme_of};
use crate::updater::{
    AvailableUpdate, CURRENT_VERSION, RELEASES_API_URL, UpdateInstallPhase,
    detect_running_app_bundle, download_and_stage_update, fetch_latest_update,
};

/// What a deferred close, quit or server switch is waiting for.
#[derive(Clone, Debug)]
pub enum LeaveIntent {
    Switch {
        url: String,
        token: String,
        device_id: Option<String>,
    },
    Close,
    Quit,
}

impl LeaveIntent {
    fn saving_message(&self) -> &'static str {
        match self {
            Self::Switch { .. } => "Saving changes before switching servers…",
            Self::Close => "Saving Spreadsheet edits before closing…",
            Self::Quit => "Saving Spreadsheet edits before quitting…",
        }
    }
}

/// A close, quit or server switch waiting on background saves.
#[derive(Clone, Debug)]
pub struct PendingLeave {
    pub intent: LeaveIntent,
    pub started: Instant,
    pub started_flush: bool,
}
pub use crate::ui::capture_modal::{CaptureDestination, CaptureModalState};
use crate::ui::database_view::DatabaseViewState;
pub use crate::ui::history_modal::{HistoryModalState, HistoryModalTab};
use crate::ui::sidebar_tree::SidebarTreeCache;
use crate::ui::todos_view::TodosViewState;
use crate::ui::trash_view::{TrashConfirm, TrashConflict, TrashViewState};
use crate::ui::{
    backlinks, calendar_modal, calendar_view, capture_modal, clip_modal, database_view,
    delete_modal, editor_view, file_transfer, folder_modal, graph_view, history_modal,
    import_md_modal, pair_modal, palette, quit_modal, settings_modal, sidebar, split_view,
    spreadsheet_view, tabs_bar, template_modal, todos_view, trash_view,
};

/// Sidebar drag-and-drop destination target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropTarget {
    Root,
    Folder(FolderPath),
}

/// Primary content surface shown beside the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActiveView {
    #[default]
    Home,
    Editor,
    Todos,
    Calendar,
    Trash,
    Graph,
    Views,
    Spreadsheet,
}

/// Cached calendar state displayed on Home, Calendar agenda view, and Calendar modal.
#[derive(Clone, Debug)]
pub struct CalendarAppState {
    pub status: CalendarSyncStatus,
    pub preferences: CalendarPreferences,
    pub sources: Vec<CalendarSource>,
    pub events: Vec<CalendarEvent>,
    pub syncing: bool,
    pub modal_open: bool,
    pub events_folder_edit: TextEdit,
    pub search: TextEdit,
}

impl Default for CalendarAppState {
    fn default() -> Self {
        let preferences = CalendarPreferences::default();
        let events_folder_edit = TextEdit::new(&preferences.events_folder);
        Self {
            status: CalendarSyncStatus::default(),
            preferences,
            sources: Vec::new(),
            events: Vec::new(),
            syncing: false,
            modal_open: false,
            events_folder_edit,
            search: TextEdit::new(""),
        }
    }
}

/// Tabs of the unified Settings modal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Vault,
    Folders,
    Appearance,
    Connection,
}

/// Git backup and snapshot state for the Settings modal Vault tab.
#[derive(Debug)]
pub struct GitSettingsState {
    pub status: Option<GitStatus>,
    pub busy: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    pub commit_msg: TextEdit,
}

impl Default for GitSettingsState {
    fn default() -> Self {
        Self {
            status: None,
            busy: false,
            message: None,
            error: None,
            commit_msg: TextEdit::new(""),
        }
    }
}

/// Editable state for the Settings modal (`Cmd+,`).
#[derive(Debug)]
pub struct SettingsModalState {
    pub active_tab: SettingsTab,
    pub vault_path_input: TextEdit,
    pub inbox_input: TextEdit,
    pub daily_folder_input: TextEdit,
    pub calendar_folder_input: TextEdit,
    pub templates_folder_input: TextEdit,
    pub daily_template_input: TextEdit,
    pub event_template_input: TextEdit,
    pub status_msg: Option<String>,
    pub error_msg: Option<String>,
    pub saving: bool,
    pub switching_vault: bool,
    pub loading_prefs: bool,
    pub prefs_generation: u64,
    pub git: GitSettingsState,
}

impl SettingsModalState {
    fn new(
        vault_path: &Path,
        settings: &AppSettings,
        calendar_preferences: &CalendarPreferences,
        template_preferences: &TemplatePreferences,
    ) -> Self {
        let inbox = settings
            .inbox_page
            .clone()
            .unwrap_or_else(|| AppSettings::DEFAULT_INBOX_PAGE.to_owned());
        Self {
            active_tab: SettingsTab::Vault,
            vault_path_input: TextEdit::new(vault_path.to_string_lossy()),
            inbox_input: TextEdit::new(inbox),
            daily_folder_input: TextEdit::new("Daily"),
            calendar_folder_input: TextEdit::new(&calendar_preferences.events_folder),
            templates_folder_input: TextEdit::new(&template_preferences.folder),
            daily_template_input: TextEdit::new(
                template_preferences.daily_template.as_deref().unwrap_or(""),
            ),
            event_template_input: TextEdit::new(
                template_preferences.event_template.as_deref().unwrap_or(""),
            ),
            status_msg: None,
            error_msg: None,
            saving: false,
            switching_vault: false,
            loading_prefs: true,
            prefs_generation: 0,
            git: GitSettingsState::default(),
        }
    }
}

/// Folder preferences returned after saving the Folders tab.
#[derive(Clone, Debug)]
pub struct SavedFolderPreferences {
    pub daily: DailyNotesPreferences,
    pub calendar: CalendarPreferences,
    pub templates: TemplatePreferences,
}

/// Active connection metadata (plus embedded server handle when running in-process).
pub struct ConnectionInfo {
    pub mode: ConnectionMode,
    pub server_url: String,
    pub ws_connected: bool,
    pub embedded_server: Option<ServerHandle>,
}

/// Captured unsaved page state flushed against the outgoing server during a vault switch.
struct DirtyPageSnapshot {
    path: PagePath,
    expected_rev: Option<PageRevision>,
    frontmatter: Frontmatter,
    blocks: Vec<Block>,
}

/// Cached load state for an image attachment rendered inside the editor.
#[derive(Clone)]
pub enum AttachmentImageState {
    /// Bytes are being fetched from the server.
    Loading,
    /// Decoded image handle owned by Rune's image cache.
    Ready(rune::Image),
    /// Fetch or decode failed with a user-readable message.
    Error(String),
}

/// Cached load state for a live ```rain-sheet embedded block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SheetEmbedState {
    /// Cells are being fetched from the server.
    Loading,
    /// Cells evaluated from the target Spreadsheet range.
    Loaded {
        spreadsheet_path: SpreadsheetPath,
        sheet_name: String,
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// Spec parsing or fetching failed.
    Error(String),
}

/// Cached load state for a live ```rain-query embedded block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryEmbedState {
    /// Query results are being fetched from the server.
    Loading,
    /// Matching Pages with the requested frontmatter columns and summary rollups.
    Loaded {
        columns: Vec<String>,
        rows: Vec<PageQueryRow>,
        rollups: BTreeMap<String, String>,
        rollup_ops: BTreeMap<String, RollupOp>,
    },
    /// Spec parsing or querying failed.
    Error(String),
}

/// Payload returned by a background `rain-sheet` embed fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSheetEmbed {
    pub spreadsheet_path: SpreadsheetPath,
    pub sheet_name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Payload returned by a background `rain-query` embed fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedQueryEmbed {
    pub columns: Vec<String>,
    pub rows: Vec<PageQueryRow>,
    pub rollups: BTreeMap<String, String>,
    pub rollup_ops: BTreeMap<String, RollupOp>,
}

/// In-app GitHub Releases update-checker state.
#[derive(Clone, Debug)]
pub struct UpdateCheckState {
    pub checking: bool,
    pub available: Option<AvailableUpdate>,
    pub last_checked_status: Option<String>,
    /// Automated runs and tests never phone home unless this is explicitly cleared.
    pub suppress_update_check: bool,
    /// Endpoint queried by the update checker; overridable for deterministic tests.
    pub update_endpoint: String,
    /// Whether the in-flight check was explicitly requested by the person.
    pub manual_check: bool,
    /// Live progress of the verified DMG self-updater.
    pub install_phase: UpdateInstallPhase,
    /// Allows loopback HTTP update URLs for deterministic tests and smoke runs.
    pub allow_local_update_urls: bool,
    /// Skips hdiutil/codesign/swap when tests exercise download and checksum verification.
    pub skip_os_install: bool,
    /// Optional temp directory root for update downloads (tests keep this inside a TempDir).
    pub update_temp_root: Option<PathBuf>,
}

impl Default for UpdateCheckState {
    fn default() -> Self {
        Self {
            checking: false,
            available: None,
            last_checked_status: None,
            suppress_update_check: true,
            update_endpoint: RELEASES_API_URL.to_owned(),
            manual_check: false,
            install_phase: UpdateInstallPhase::Idle,
            allow_local_update_urls: false,
            skip_os_install: false,
            update_temp_root: None,
        }
    }
}

/// Async messages sent from background Tokio tasks to the Rune UI thread.
pub enum AppMsg {
    PagesLoaded {
        request_id: u64,
        mutation_epoch: u64,
        pages: Vec<PageSummary>,
    },
    SpreadsheetsLoaded {
        request_id: u64,
        mutation_epoch: u64,
        list: Vec<SpreadsheetSummary>,
    },
    SpreadsheetCreated {
        path: SpreadsheetPath,
    },
    SpreadsheetRenamed {
        from: SpreadsheetPath,
        to: SpreadsheetPath,
        rev: SpreadsheetRevision,
    },
    SpreadsheetDeleted(SpreadsheetPath),
    SpreadsheetOverview {
        path: SpreadsheetPath,
        epoch: u64,
        result: Result<SpreadsheetOverview, ClientError>,
    },
    SpreadsheetBlock {
        request: BlockRequest,
        result: Result<SpreadsheetCells, ClientError>,
    },
    SpreadsheetStats {
        request: StatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    },
    SpreadsheetFilterValues {
        request: crate::sheet_filter::FilterValuesRequest,
        result: Result<crate::sheet_filter::FilterValueTable, String>,
    },
    SpreadsheetFilteredStats {
        request: crate::sheet_filter::FilteredStatsRequest,
        result: Result<SpreadsheetStats, ClientError>,
    },
    SpreadsheetEdge {
        request: crate::spreadsheet::EdgeRequest,
        result: Result<rain_core::SpreadsheetEdge, ClientError>,
    },
    SpreadsheetEditReply {
        path: SpreadsheetPath,
        id: u64,
        result: Result<rain_core::EditSpreadsheetResponse, ClientError>,
    },
    SpreadsheetConflictChecked(crate::spreadsheet_edit::SheetConflictCheck),
    SpreadsheetFitColumns {
        path: SpreadsheetPath,
        epoch: u64,
        sheet: String,
        widths: Result<Vec<(u32, u32)>, ClientError>,
    },
    SheetClipboardCopied {
        request_id: u64,
        path: SpreadsheetPath,
        sheet: String,
        range: rain_core::CellRange,
        cut: bool,
        result: Result<(rain_core::ClipboardBlock, String), ClientError>,
    },
    SheetFillToData {
        request_id: u64,
        path: SpreadsheetPath,
        sheet: String,
        source: rain_core::CellRange,
        result: Result<Option<u32>, ClientError>,
    },
    FoldersLoaded {
        request_id: u64,
        folders: Vec<FolderSummary>,
    },
    FolderMutated(FolderSummary),
    FolderRenamed {
        from: FolderPath,
        to: FolderPath,
    },
    FolderDeleted(FolderPath),
    PageLoaded {
        request: u64,
        page: Page,
    },
    PageReloaded(Page),
    PageSaved(Page),
    PageConflict {
        path: PagePath,
        current_rev: PageRevision,
        current_page: Box<Page>,
    },
    PageCreated(Page),
    PageDeleted(PagePath),
    PageRenamed {
        from: PagePath,
        page: Page,
    },
    WsEvent(VaultEvent),
    WsStatus(bool),
    SearchResults {
        query: String,
        generation: u64,
        hits: Vec<SearchHit>,
        indexing: bool,
    },
    SearchFailed {
        generation: u64,
    },
    DeleteFailed {
        target: DeleteTarget,
        message: String,
    },
    ViewsLoaded(Result<Vec<SavedView>, String>),
    ViewRowsLoaded {
        request: u64,
        result: Result<Vec<PageQueryRow>, String>,
    },
    ViewSaved(Result<SavedView, String>),
    ViewDeleted {
        id: String,
        result: Result<bool, String>,
    },
    ViewPropertySaved(Result<Page, String>),
    TodosLoaded(Vec<TodoItem>),
    HomeTodosLoaded(Vec<TodoItem>),
    TagsLoaded(Vec<TagSummary>),
    TagPagesLoaded {
        tag: String,
        pages: Vec<PageSummary>,
    },
    InboxCaptured {
        page: Page,
        summary: String,
    },
    TodoMutated(Page),
    CalendarLoaded {
        status: CalendarSyncStatus,
        preferences: CalendarPreferences,
        sources: Vec<CalendarSource>,
        events: Vec<CalendarEvent>,
    },
    EventNoteOpened(Page),
    DailyNoteOpened {
        request: u64,
        page: Page,
        created: bool,
    },
    TemplatesLoaded {
        templates: Vec<TemplateSummary>,
        preferences: TemplatePreferences,
    },
    TemplatesLoadFailed(String),
    StarterTemplateCreated(Page),
    TemplateApplied(Page),
    QuickCaptured(Result<PagePath, String>),
    ActivityLoaded(Result<Vec<ActivityEntry>, String>),
    PageHistoryLoaded {
        path: PagePath,
        result: Result<Vec<PageSnapshotSummary>, String>,
    },
    PageHistoryDiffLoaded {
        path: PagePath,
        snapshot_id: String,
        result: Result<PageHistoryDiff, String>,
    },
    PageSnapshotRestored {
        path: PagePath,
        snapshot_id: String,
        result: Result<Page, String>,
    },
    TrashLoaded(Vec<TrashItem>),
    TrashRestored(RestoreOutcome),
    TrashRestoreConflict {
        id: String,
        message: String,
    },
    TrashDeleted(String),
    TrashEmptied(usize),
    TrashError(String),
    BacklinksLoaded {
        item: VaultItemPath,
        bundle: BacklinksBundle,
    },
    GraphLoaded(VaultGraph),
    GraphLoadFailed(String),
    PairStarted(PairStartInfo),
    DevicesLoaded(Vec<DeviceInfo>),
    DeviceRevoked(String),
    RemoteConnected {
        url: String,
        token: String,
        device_id: Option<String>,
    },
    RemoteConnectedApply {
        url: String,
        token: String,
        device_id: Option<String>,
    },
    VaultSwitched {
        target_path: PathBuf,
        server_handle: Box<ServerHandle>,
        client: Box<RainClient>,
        url: String,
        settings: Box<AppSettings>,
    },
    VaultSwitchFailed {
        error: String,
        restored_server: Option<Box<ServerHandle>>,
    },
    PairError(String),
    ImportPlanned {
        task: u64,
        source_name: String,
        result: Result<ImportPlan, String>,
    },
    ImportSaved {
        task: u64,
        target: SpreadsheetPath,
        result: Result<CreateSpreadsheetResponse, String>,
    },
    ExportFinished {
        task: u64,
        dest: PathBuf,
        sheet: Option<String>,
        result: Result<ExportedSpreadsheet, String>,
    },
    PageExported(Result<(PathBuf, PageExportFormat, usize), String>),
    AttachmentUploaded {
        page_path: PagePath,
        anchor_block_id: Option<String>,
        attachment: AttachmentInfo,
        default_alt: Option<String>,
    },
    AttachmentBytesLoaded {
        key: String,
        bytes: Vec<u8>,
    },
    AttachmentLoadFailed {
        key: String,
        message: String,
    },
    SheetEmbedLoaded {
        generation: u64,
        block_id: String,
        result: Result<LoadedSheetEmbed, String>,
    },
    QueryEmbedLoaded {
        generation: u64,
        block_id: String,
        result: Result<LoadedQueryEmbed, String>,
    },
    SettingsPrefsLoaded {
        generation: u64,
        daily_folder: Option<String>,
        calendar_folder: Option<String>,
        templates_folder: Option<String>,
        daily_template: Option<String>,
        event_template: Option<String>,
        error: Option<String>,
    },
    SettingsFoldersSaved {
        result: Result<SavedFolderPreferences, String>,
    },
    GitStatusLoaded(Result<GitStatus, String>),
    GitCommitted(Result<GitCommitResult, String>),
    GitSynced(Result<GitSyncResult, String>),
    UpdateCheckFinished(Result<Option<AvailableUpdate>, String>),
    UpdateInstallProgress(UpdateInstallPhase),
    SplitPaneLoaded {
        generation: u64,
        target: TabTarget,
        content: SplitContent,
    },
    PageClipped(Result<Page, String>),
    MarkdownImportPlanned(Result<rain_core::MarkdownImportPlan, String>),
    MarkdownImportFinished(Result<rain_core::MarkdownImportResult, String>),
    Notice(String),
}

/// Active tab in the collapsible right-hand inspector panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RightPanelTab {
    #[default]
    Backlinks,
    Outline,
}

/// Top-level Rune application state for Rain desktop.
pub struct RainApp {
    pub rt: Arc<Runtime>,
    pub client: RainClient,
    pub connection: ConnectionInfo,
    pub settings: AppSettings,
    pub settings_path: PathBuf,
    pub update_state: UpdateCheckState,
    // `Tracked` fields feed `sidebar_tree`, which flattens again only after one is written.
    pub pages: Tracked<Vec<PageSummary>>,
    pub spreadsheets: Tracked<Vec<SpreadsheetSummary>>,
    pub folders: Tracked<Vec<FolderSummary>>,
    pub tags: Vec<TagSummary>,
    pub active_tag_filter: Tracked<Option<String>>,
    pub todos_tag_filter: Option<String>,
    pub tag_filtered_pages: Tracked<Vec<PageSummary>>,
    pub doc: Option<EditorDoc>,
    pub find: Box<FindReplaceState>,
    pub code_lang_picker: Option<CodeLangPickerState>,
    pub link_popover: Option<LinkPopoverState>,
    pub last_opened_external_url: Option<String>,
    /// Suppresses spawning the OS browser when tests or smoke runs exercise link opening.
    pub suppress_external_open: bool,
    pub copied_code_block: Option<(String, Instant)>,
    /// Last host system dark-mode value observed while rendering.
    pub observed_env_dark: Cell<bool>,
    pub image_cache: Option<ImageCache>,
    pub loaded_images: HashMap<String, AttachmentImageState>,
    pub sheet_embeds: BTreeMap<String, SheetEmbedState>,
    pub query_embeds: BTreeMap<String, QueryEmbedState>,
    pub(crate) sheet_embed_generation: u64,
    pub(crate) query_embed_generation: u64,
    pub active_view: ActiveView,
    pub workspace_tabs: WorkspaceTabs,
    pub split_pane: SplitPaneState,
    pub(crate) split_request: u64,
    pub nav_history: NavHistory,
    pub nav_suppress_record: bool,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub sidebar_resize_start_width: Option<f32>,
    pub backlinks_open: bool,
    pub right_panel_tab: RightPanelTab,
    pub palette_open: bool,
    pub pair_modal_open: bool,
    pub clip_modal: Option<Box<ClipModalState>>,
    pub import_md_modal: Option<Box<ImportMdModalState>>,
    pub folder_modal: Option<FolderModalState>,
    pub move_modal: Option<MovePageModalState>,
    pub(crate) persistence: Persistence,
    pub delete_modal: Option<DeleteModalState>,
    pub quit_confirm: Option<QuitConfirmState>,
    pub pending_leave: Option<PendingLeave>,
    pub vault_switch_in_flight: bool,
    pub persistence_flush: Option<mpsc::Receiver<()>>,
    pub quit_discarding_sheets: bool,
    pub drag_over_target: Option<DropTarget>,
    pub file_transfer: Box<FileTransferState>,
    pub palette: Box<PaletteState>,
    pub templates: Vec<TemplateSummary>,
    pub template_preferences: TemplatePreferences,
    pub template_modal: Option<Box<TemplateModalState>>,
    pub capture_modal: Option<Box<CaptureModalState>>,
    pub home: Box<HomeViewState>,
    pub todos: Box<TodosViewState>,
    pub views: Box<DatabaseViewState>,
    pub(crate) views_rows_request: u64,
    pub spreadsheet: Box<SpreadsheetState>,
    pub sheet_region: SheetRegion,
    pub calendar: Box<CalendarAppState>,
    pub trash: Box<TrashViewState>,
    pub graph: Box<GraphViewState>,
    pub backlinks: BacklinksState,
    pub pair_modal: Box<PairModalState>,
    pub settings_modal: Option<Box<SettingsModalState>>,
    pub history_modal: Option<Box<HistoryModalState>>,
    pub pending_focus_block: Option<usize>,
    /// Number of the newest request to open a Page; replies to older ones are ignored.
    pub page_request: u64,
    pub collapsed_folders: Tracked<BTreeSet<String>>,
    pub sidebar_tree: SidebarTreeCache,
    pub sidebar_menu: Option<crate::ui::sidebar::SidebarMenuState>,
    pub sidebar_tags_expanded: bool,
    pub sidebar_workspace_expanded: bool,
    pub pinned_pages: Vec<String>,
    pub recent_items: Tracked<Vec<String>>,
    pub renaming_item: Option<(VaultItemPath, TextEdit)>,
    pub pending_sheet_target: Option<PendingSheetTarget>,
    pub status_notice: Option<String>,
    /// A `rain://` link passed on the command line, handled on the first poll.
    pub pending_startup_deep_link: Option<String>,
    /// `--capture` passed on the command line; opens Quick Capture on the first poll.
    pub pending_startup_capture: bool,
    pub msg_tx: mpsc::Sender<AppMsg>,
    pub msg_rx: mpsc::Receiver<AppMsg>,
    pub waker: Option<Waker>,
    pub app_handle: Option<AppHandle<RainApp>>,
    pub ws_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) new_page_seq: u64,
    pub(crate) pages_list_next_request: u64,
    pub(crate) pages_list_applied_request: u64,
    pub(crate) pages_mutation_epoch: u64,
    pub(crate) spreadsheets_list_next_request: u64,
    pub(crate) spreadsheets_list_applied_request: u64,
    pub(crate) spreadsheets_mutation_epoch: u64,
    pub(crate) folders_list_next_request: u64,
    pub(crate) folders_list_applied_request: u64,
}

impl RainApp {
    /// Connects to a remote/running `rain-server` or automatically embeds one locally on `127.0.0.1:0`.
    pub fn connect_or_embed(
        vault_override: Option<&Path>,
        server_override: Option<&str>,
        token_override: Option<&str>,
        seed_if_empty: bool,
    ) -> Result<Self, String> {
        let rt = Arc::new(
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| format!("failed to build Tokio runtime: {e}"))?,
        );
        let settings_path = default_settings_path();
        let settings = AppSettings::load(&settings_path).unwrap_or_default();
        let vault_path = resolve_vault_path_from_env(vault_override);

        let (client, connection) = if let Some(url) = server_override {
            let tok = resolve_remote_token(&vault_path, token_override, &settings)?;
            (
                RainClient::new(url, tok),
                ConnectionInfo {
                    mode: ConnectionMode::Remote,
                    server_url: url.trim_end_matches('/').to_owned(),
                    ws_connected: false,
                    embedded_server: None,
                },
            )
        } else if settings.connection_mode == ConnectionMode::Remote
            && let (Some(url), Some(tok)) = (&settings.remote_url, &settings.remote_token)
        {
            (
                RainClient::new(url, tok),
                ConnectionInfo {
                    mode: ConnectionMode::Remote,
                    server_url: url.trim_end_matches('/').to_owned(),
                    ws_connected: false,
                    embedded_server: None,
                },
            )
        } else if let Some(existing) = rt.block_on(try_discover_local(&vault_path, token_override))
        {
            let url = existing.base_url().to_owned();
            (
                existing,
                ConnectionInfo {
                    mode: ConnectionMode::Local,
                    server_url: url,
                    ws_connected: false,
                    embedded_server: None,
                },
            )
        } else {
            let mut cfg = ServerConfig::new(vault_path);
            cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
            cfg.seed_if_empty = seed_if_empty;
            cfg.enable_calendar = true;
            let handle = rt
                .block_on(RainServer::start(cfg))
                .map_err(|e| format!("failed to embed local rain-server: {e}"))?;
            let client = RainClient::new(handle.base_url(), handle.local_token());
            let url = handle.base_url().to_owned();
            (
                client,
                ConnectionInfo {
                    mode: ConnectionMode::Local,
                    server_url: url,
                    ws_connected: false,
                    embedded_server: Some(handle),
                },
            )
        };

        let mut app = Self::from_existing_client(rt, client, connection, settings, settings_path)?;
        app.update_state.suppress_update_check = false;
        Ok(app)
    }

    /// Constructs a [`RainApp`] connected to an already-started server via `client`.
    pub fn from_existing_client(
        rt: Arc<Runtime>,
        client: RainClient,
        connection: ConnectionInfo,
        settings: AppSettings,
        settings_path: PathBuf,
    ) -> Result<Self, String> {
        let (msg_tx, msg_rx) = mpsc::channel();
        let pages = rt.block_on(client.list_pages(None)).unwrap_or_default();
        let spreadsheets = rt.block_on(client.list_spreadsheets()).unwrap_or_default();
        let folders = rt.block_on(client.list_folders()).unwrap_or_default();
        let trash_items = rt.block_on(client.list_trash()).unwrap_or_default();
        let tags = rt.block_on(client.list_tags()).unwrap_or_default();
        let (templates, template_preferences) = match rt.block_on(client.list_templates()) {
            Ok(bundle) => (bundle.templates, bundle.preferences),
            Err(_) => (Vec::new(), TemplatePreferences::default()),
        };
        let open_todos = rt
            .block_on(client.list_todos(TodoFilter::Open, None))
            .unwrap_or_default();
        let cal_status_bundle = rt.block_on(client.calendar_status()).ok();
        let cal_sources = rt.block_on(client.list_calendars()).unwrap_or_default();
        let cal_events = rt
            .block_on(client.list_calendar_events(None, None, false))
            .map(|b| b.events)
            .unwrap_or_default();
        let calendar = if let Some(bundle) = cal_status_bundle {
            let events_folder_edit = TextEdit::new(&bundle.preferences.events_folder);
            CalendarAppState {
                status: bundle.status,
                preferences: bundle.preferences,
                sources: cal_sources,
                events: cal_events,
                syncing: false,
                modal_open: false,
                events_folder_edit,
                search: TextEdit::new(""),
            }
        } else {
            CalendarAppState {
                sources: cal_sources,
                events: cal_events,
                ..CalendarAppState::default()
            }
        };

        let restored_item = settings
            .last_open_page
            .as_deref()
            .and_then(VaultItemPath::parse)
            .filter(|item| match item {
                VaultItemPath::Page(path) => pages.iter().any(|p| p.path == *path),
                VaultItemPath::Spreadsheet(path) => spreadsheets.iter().any(|s| s.path == *path),
            });
        let fallback_target = pages
            .iter()
            .find(|p| p.path.as_str().eq_ignore_ascii_case("welcome.md"))
            .or_else(|| pages.first())
            .map(|p| p.path.as_str().to_owned());
        let initial_page_target = match &restored_item {
            Some(VaultItemPath::Page(path)) => Some(path.as_str().to_owned()),
            Some(VaultItemPath::Spreadsheet(_)) => None,
            None => fallback_target,
        };
        let doc = initial_page_target.and_then(|target| {
            rt.block_on(client.read_page(&target))
                .ok()
                .map(EditorDoc::from_page)
        });
        let initial_view = if matches!(restored_item, Some(VaultItemPath::Page(_))) {
            ActiveView::Editor
        } else {
            ActiveView::Home
        };
        let restored_sheet = restored_item
            .as_ref()
            .and_then(VaultItemPath::as_spreadsheet)
            .cloned();
        let initial_location = if initial_view == ActiveView::Editor {
            doc.as_ref()
                .map_or(NavLocation::Home, |d| NavLocation::Page(d.path.clone()))
        } else if let Some(path) = restored_sheet.as_ref() {
            NavLocation::Spreadsheet(path.clone())
        } else {
            NavLocation::Home
        };
        let mut nav_history = NavHistory::new();
        nav_history.push(initial_location);

        let sidebar_open = settings.sidebar_open;
        let sidebar_width = settings
            .sidebar_width
            .map_or(sidebar::DEFAULT_SIDEBAR_WIDTH, |w| {
                f32::from(w).clamp(sidebar::MIN_SIDEBAR_WIDTH, sidebar::MAX_SIDEBAR_WIDTH)
            });
        let backlinks_open = settings.backlinks_open;
        let collapsed_folders = settings.collapsed_folders.clone();
        let recent_items = recent::load_recent(&settings_path);
        let mut pinned_pages = Vec::new();
        for p in &settings.pinned_pages {
            if !pinned_pages.contains(p) {
                pinned_pages.push(p.clone());
            }
        }
        let home = HomeViewState {
            open_todos,
            ..HomeViewState::default()
        };

        let mut app = Self {
            rt,
            client,
            connection,
            settings,
            settings_path,
            update_state: UpdateCheckState::default(),
            pages: pages.into(),
            spreadsheets: spreadsheets.into(),
            folders: folders.into(),
            tags,
            active_tag_filter: None.into(),
            todos_tag_filter: None,
            tag_filtered_pages: Vec::new().into(),
            doc,
            find: Box::new(FindReplaceState::default()),
            code_lang_picker: None,
            link_popover: None,
            last_opened_external_url: None,
            suppress_external_open: false,
            copied_code_block: None,
            observed_env_dark: Cell::new(false),
            image_cache: None,
            loaded_images: HashMap::new(),
            sheet_embeds: BTreeMap::new(),
            query_embeds: BTreeMap::new(),
            sheet_embed_generation: 0,
            query_embed_generation: 0,
            active_view: initial_view,
            workspace_tabs: WorkspaceTabs::default(),
            split_pane: SplitPaneState::default(),
            split_request: 0,
            nav_history,
            nav_suppress_record: false,
            sidebar_open,
            sidebar_width,
            sidebar_resize_start_width: None,
            backlinks_open,
            right_panel_tab: RightPanelTab::Backlinks,
            palette_open: false,
            pair_modal_open: false,
            clip_modal: None,
            import_md_modal: None,
            folder_modal: None,
            move_modal: None,
            persistence: Persistence::new(),
            delete_modal: None,
            quit_confirm: None,
            pending_leave: None,
            vault_switch_in_flight: false,
            persistence_flush: None,
            quit_discarding_sheets: false,
            drag_over_target: None,
            file_transfer: Box::new(FileTransferState::default()),
            palette: Box::new(PaletteState::default()),
            templates,
            template_preferences,
            template_modal: None,
            capture_modal: None,
            home: Box::new(home),
            todos: Box::new(TodosViewState::default()),
            views: Box::new(DatabaseViewState::default()),
            views_rows_request: 0,
            spreadsheet: Box::new(SpreadsheetState::default()),
            sheet_region: SheetRegion::from_system(),
            calendar: Box::new(calendar),
            trash: Box::new(TrashViewState {
                items: trash_items,
                loaded: true,
                ..TrashViewState::default()
            }),
            graph: Box::new(GraphViewState::default()),
            backlinks: BacklinksState::default(),
            pair_modal: Box::new(PairModalState::default()),
            settings_modal: None,
            history_modal: None,
            pending_focus_block: None,
            page_request: 0,
            collapsed_folders: collapsed_folders.into(),
            sidebar_tree: SidebarTreeCache::default(),
            sidebar_menu: None,
            sidebar_tags_expanded: false,
            sidebar_workspace_expanded: true,
            pinned_pages,
            recent_items: recent_items.into(),
            renaming_item: None,
            pending_sheet_target: None,
            status_notice: None,
            pending_startup_deep_link: None,
            pending_startup_capture: false,
            msg_tx,
            msg_rx,
            waker: None,
            app_handle: None,
            ws_task: None,
            new_page_seq: 1,
            pages_list_next_request: 0,
            pages_list_applied_request: 0,
            pages_mutation_epoch: 0,
            spreadsheets_list_next_request: 0,
            spreadsheets_list_applied_request: 0,
            spreadsheets_mutation_epoch: 0,
            folders_list_next_request: 0,
            folders_list_applied_request: 0,
        };
        if let Some(path) = app.doc.as_ref().map(|doc| doc.path.clone()) {
            app.workspace_tabs.open(TabTarget::Page(path));
        }
        if let Some(path) = restored_sheet {
            app.open_spreadsheet(path);
        }
        if app.backlinks_open && app.active_view == ActiveView::Editor {
            app.refresh_backlinks();
        }
        app.start_ws_forwarder();
        app.refresh_tags();
        app.refresh_live_embeds();
        Ok(app)
    }

    /// Starts (or restarts) the background WebSocket `/v1/events` forwarder task.
    pub fn start_ws_forwarder(&mut self) {
        if let Some(prev) = self.ws_task.take() {
            prev.abort();
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let _guard = self.rt.enter();
        if let Ok(mut sub) = client.subscribe_events() {
            let task = self.rt.spawn(async move {
                let mut last_connected = false;
                // Report the initial connection even before the first event arrives.
                if sub.wait_connected(Duration::from_secs(5)).await {
                    last_connected = true;
                    let _ = tx.send(AppMsg::WsStatus(true));
                    if let Some(ref w) = waker {
                        w();
                    }
                }
                while let Some(ev) = sub.recv().await {
                    let now_connected = sub.is_connected();
                    if now_connected != last_connected {
                        last_connected = now_connected;
                        let _ = tx.send(AppMsg::WsStatus(now_connected));
                    }
                    let _ = tx.send(AppMsg::WsEvent(ev));
                    if let Some(ref w) = waker {
                        w();
                    }
                }
                let _ = tx.send(AppMsg::WsStatus(false));
            });
            self.ws_task = Some(task);
        }
    }

    /// Re-attaches the Rune waker (called from `AppSpec::setup`).
    pub fn attach_waker(&mut self, waker: Waker) {
        self.image_cache = Some(ImageCache::new(waker.clone()));
        self.waker = Some(waker);
    }

    /// Loads attachment bytes into Rune's image cache and stores the ready handle.
    fn store_attachment_image(&mut self, key: String, bytes: Vec<u8>) {
        if self.image_cache.is_none() {
            let noop: Waker = Arc::new(|| {});
            self.image_cache = Some(ImageCache::new(noop));
        }
        if let Some(cache) = self.image_cache.as_ref() {
            let image = cache.load(bytes);
            self.loaded_images
                .insert(key, AttachmentImageState::Ready(image));
        }
    }

    /// Starts a background fetch of one attachment image keyed by its vault-relative path.
    fn start_attachment_fetch(&mut self, key: String, path: AttachmentPath) {
        self.loaded_images
            .insert(key.clone(), AttachmentImageState::Loading);
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.fetch_attachment(&path).await {
                Ok((bytes, _content_type)) => {
                    let _ = tx.send(AppMsg::AttachmentBytesLoaded { key, bytes });
                }
                Err(error) => {
                    let _ = tx.send(AppMsg::AttachmentLoadFailed {
                        key,
                        message: error.to_string(),
                    });
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Refreshes every live embedded block on the active Page.
    pub fn refresh_live_embeds(&mut self) {
        self.refresh_sheet_embeds();
        self.refresh_query_embeds();
    }

    /// Re-fetches all live `rain-sheet` embedded blocks on the active Page.
    pub fn refresh_sheet_embeds(&mut self) {
        self.sheet_embed_generation = self.sheet_embed_generation.wrapping_add(1);
        let generation = self.sheet_embed_generation;
        let blocks: Vec<(String, String)> = self
            .doc
            .as_ref()
            .map(|doc| {
                doc.blocks
                    .iter()
                    .filter_map(|block| match &block.kind {
                        EditorBlockKind::RawExtension { kind, body, .. }
                            if kind == "rain-sheet" =>
                        {
                            Some((block.id.clone(), body.clone()))
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.sheet_embeds.clear();
        for (block_id, body) in blocks {
            match parse_rain_sheet_spec(&body) {
                Ok(spec) => {
                    self.sheet_embeds
                        .insert(block_id.clone(), SheetEmbedState::Loading);
                    let client = self.client.clone();
                    let tx = self.msg_tx.clone();
                    let waker = self.waker.clone();
                    self.rt.spawn(async move {
                        let range = spec
                            .range
                            .as_deref()
                            .and_then(|raw| CellRange::parse_a1(raw).ok());
                        let result = match client
                            .read_spreadsheet_range(&spec.path, spec.sheet.as_deref(), range)
                            .await
                        {
                            Ok(cells) => match cells.problem {
                                Some(problem) => Err(format!("{}: {}", spec.path, problem.message)),
                                None => Ok(sheet_embed_from_cells(cells)),
                            },
                            Err(error) => Err(error.to_string()),
                        };
                        let _ = tx.send(AppMsg::SheetEmbedLoaded {
                            generation,
                            block_id,
                            result,
                        });
                        if let Some(w) = waker {
                            w();
                        }
                    });
                }
                Err(message) => {
                    self.sheet_embeds
                        .insert(block_id, SheetEmbedState::Error(message));
                }
            }
        }
    }

    /// Re-fetches all live `rain-query` embedded blocks on the active Page.
    pub fn refresh_query_embeds(&mut self) {
        self.query_embed_generation = self.query_embed_generation.wrapping_add(1);
        let generation = self.query_embed_generation;
        let blocks: Vec<(String, String)> = self
            .doc
            .as_ref()
            .map(|doc| {
                doc.blocks
                    .iter()
                    .filter_map(|block| match &block.kind {
                        EditorBlockKind::RawExtension { kind, body, .. }
                            if kind == "rain-query" =>
                        {
                            Some((block.id.clone(), body.clone()))
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.query_embeds.clear();
        for (block_id, body) in blocks {
            match parse_rain_query_spec(&body) {
                Ok(query) => {
                    self.query_embeds
                        .insert(block_id.clone(), QueryEmbedState::Loading);
                    let columns = query.columns.clone();
                    let rollup_ops = query.rollups.clone();
                    let client = self.client.clone();
                    let tx = self.msg_tx.clone();
                    let waker = self.waker.clone();
                    self.rt.spawn(async move {
                        let result = match client.query_pages(&query).await {
                            Ok(rows) => {
                                let rollups = compute_rollups(&rows, &rollup_ops);
                                Ok(LoadedQueryEmbed {
                                    columns,
                                    rows,
                                    rollups,
                                    rollup_ops,
                                })
                            }
                            Err(error) => Err(error.to_string()),
                        };
                        let _ = tx.send(AppMsg::QueryEmbedLoaded {
                            generation,
                            block_id,
                            result,
                        });
                        if let Some(w) = waker {
                            w();
                        }
                    });
                }
                Err(message) => {
                    self.query_embeds
                        .insert(block_id, QueryEmbedState::Error(message));
                }
            }
        }
    }

    /// Ensures every image block in the active Page has a cached or in-flight image load.
    pub fn ensure_doc_images_loaded(&mut self) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        let mut to_fetch: Vec<(String, AttachmentPath)> = Vec::new();
        for block in &doc.blocks {
            if let EditorBlockKind::Image { url, .. } = &block.kind
                && let Some(path) = resolve_attachment_path(&doc.path, url)
            {
                let key = path.as_str().to_owned();
                if !self.loaded_images.contains_key(&key) {
                    to_fetch.push((key, path));
                }
            }
        }
        let any = !to_fetch.is_empty();
        for (key, path) in to_fetch {
            self.start_attachment_fetch(key, path);
        }
        any
    }

    /// Uploads dropped files as attachments and inserts them after the focused block.
    pub fn attach_dropped_files_to_page(&mut self, files: &[PathBuf]) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let page_path = doc.path.clone();
        let anchor = doc.blocks.get(doc.focused_block).map(|b| b.id.clone());
        self.spawn_file_uploads(page_path, anchor, files.to_vec());
    }

    fn spawn_file_uploads(
        &mut self,
        page_path: PagePath,
        anchor_block_id: Option<String>,
        files: Vec<PathBuf>,
    ) {
        for file in files {
            let Some(name) = file.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            let default_alt = file.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
            let client = self.client.clone();
            let tx = self.msg_tx.clone();
            let waker = self.waker.clone();
            let page_path = page_path.clone();
            let anchor = anchor_block_id.clone();
            self.rt.spawn(async move {
                let result = match std::fs::read(&file) {
                    Ok(bytes) => client
                        .upload_attachment(&name, bytes)
                        .await
                        .map_err(|e| e.to_string()),
                    Err(error) => Err(format!("failed to read {}: {error}", file.display())),
                };
                match result {
                    Ok(attachment) => {
                        let _ = tx.send(AppMsg::AttachmentUploaded {
                            page_path,
                            anchor_block_id: anchor,
                            attachment,
                            default_alt,
                        });
                    }
                    Err(message) => {
                        let _ = tx.send(AppMsg::Notice(format!("attachment failed: {message}")));
                    }
                }
                if let Some(w) = waker {
                    w();
                }
            });
        }
    }

    fn spawn_pasted_image_upload(&mut self, anchor_block_id: Option<String>, png_bytes: Vec<u8>) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let page_path = doc.path.clone();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .upload_attachment("pasted-image.png", png_bytes)
                .await
            {
                Ok(attachment) => {
                    let _ = tx.send(AppMsg::AttachmentUploaded {
                        page_path,
                        anchor_block_id,
                        attachment,
                        default_alt: Some("pasted-image".to_owned()),
                    });
                }
                Err(error) => {
                    let _ = tx.send(AppMsg::Notice(format!(
                        "pasted image upload failed: {error}"
                    )));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Handles clipboard paste on an editor block; returns `false` to keep default text paste.
    pub fn handle_editor_paste(
        &mut self,
        block_id: &str,
        content: &ClipboardContent,
        tx: &mut Tx,
    ) -> bool {
        if let Some(image) = content.image() {
            self.spawn_pasted_image_upload(Some(block_id.to_owned()), image.png().to_vec());
            return true;
        }
        if !content.files().is_empty() {
            let Some(doc) = self.doc.as_ref() else {
                return false;
            };
            let page_path = doc.path.clone();
            let files = content.files().to_vec();
            self.spawn_file_uploads(page_path, Some(block_id.to_owned()), files);
            return true;
        }
        if content.image().is_none()
            && content.files().is_empty()
            && let Some(url) = sanitize_external_url(content.text())
            && let Some(doc) = self.doc.as_mut()
            && let Some(idx) = doc.blocks.iter().position(|b| b.id == block_id)
            && !matches!(doc.blocks[idx].kind, EditorBlockKind::Code { .. })
        {
            let (start, end) = doc.blocks[idx].edit.range();
            if end > start {
                let label = doc.blocks[idx].edit.text[start..end].to_owned();
                return apply_inline_link(doc, idx, start, end, &label, &url);
            }
        }
        let pasted = self.doc.as_mut().and_then(|doc| {
            let idx = doc.blocks.iter().position(|b| b.id == block_id)?;
            paste_markdown_blocks(doc, idx, content.text())
        });
        if let Some(focus_idx) = pasted {
            self.refresh_code_highlights();
            self.sync_find_matches_after_edit();
            if let Some(block) = self.doc.as_ref().and_then(|doc| doc.blocks.get(focus_idx)) {
                let key = if matches!(block.kind, EditorBlockKind::Table(_)) {
                    format!("table-hdr-{}-0", block.id)
                } else {
                    EditorDoc::block_key(&block.id)
                };
                tx.focus(key, false);
            }
            return true;
        }
        false
    }

    /// Handles a multi-cell TSV/CSV paste into a table cell; returns `false` to keep default paste.
    pub fn handle_table_cell_paste(
        &mut self,
        block_id: &str,
        is_header: bool,
        row: Option<usize>,
        col: usize,
        content: &ClipboardContent,
    ) -> bool {
        let raw = content.text();
        if raw.is_empty() {
            return false;
        }
        let row_idx = row.unwrap_or(0);
        let pasted = self.doc.as_mut().and_then(|doc| {
            let idx = doc.blocks.iter().position(|b| b.id == block_id)?;
            paste_tsv_into_table(doc, idx, is_header, row_idx, col, raw).then_some(())
        });
        if pasted.is_some() {
            self.sync_find_matches_after_edit();
            return true;
        }
        false
    }

    /// Deletes the active cross-block selection and focuses the remaining block.
    pub fn delete_selected_editor_blocks(&mut self, tx: &mut Tx) -> bool {
        let Some(focus_idx) = self.doc.as_mut().and_then(delete_selected_blocks) else {
            return false;
        };
        self.refresh_code_highlights();
        self.sync_find_matches_after_edit();
        if let Some(block) = self.doc.as_ref().and_then(|doc| doc.blocks.get(focus_idx)) {
            let key = if matches!(block.kind, EditorBlockKind::Table(_)) {
                format!("table-hdr-{}-0", block.id)
            } else {
                EditorDoc::block_key(&block.id)
            };
            tx.focus(key, false);
        }
        true
    }

    /// Copies the selected block range as canonical GFM Markdown to the clipboard.
    pub fn copy_selected_editor_blocks(&mut self, tx: &mut Tx) -> bool {
        let Some(markdown) = self.doc.as_ref().and_then(copy_selected_blocks_markdown) else {
            return false;
        };
        tx.copy(markdown);
        true
    }

    /// Indents or outdents every block in the active cross-block selection.
    pub fn indent_selected_editor_blocks(&mut self, delta: i8) -> bool {
        let changed = self
            .doc
            .as_mut()
            .is_some_and(|doc| indent_selected_blocks(doc, delta));
        if changed {
            self.sync_find_matches_after_edit();
        }
        changed
    }

    /// Effective light/dark appearance for the active theme mode.
    #[must_use]
    pub fn effective_is_dark(&self) -> bool {
        match self.settings.theme {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => self.observed_env_dark.get(),
        }
    }

    /// Recomputes code block syntax marks for the current light/dark scheme.
    pub fn refresh_code_highlights(&mut self) {
        let is_dark = self.effective_is_dark();
        if let Some(doc) = self.doc.as_mut() {
            apply_code_highlights(doc, is_dark);
        }
    }

    /// Opens, switches, or closes the language picker for a Code block.
    pub fn toggle_code_lang_picker(&mut self, block_id: &str) -> bool {
        if self
            .code_lang_picker
            .as_ref()
            .is_some_and(|picker| picker.block_id == block_id)
        {
            self.code_lang_picker = None;
            return false;
        }
        let Some(block) = self
            .doc
            .as_ref()
            .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
        else {
            self.code_lang_picker = None;
            return false;
        };
        let EditorBlockKind::Code { language } = &block.kind else {
            self.code_lang_picker = None;
            return false;
        };
        let selected = language
            .as_deref()
            .and_then(|lang| {
                CODE_LANGUAGES
                    .iter()
                    .position(|choice| choice.eq_ignore_ascii_case(lang))
            })
            .unwrap_or(0);
        self.code_lang_picker = Some(CodeLangPickerState {
            block_id: block_id.to_owned(),
            input: TextEdit::new(""),
            selected,
        });
        true
    }

    /// Changes a Code block's fence language, refreshes marks, and flushes the save.
    pub fn set_code_block_language(&mut self, block_id: &str, raw: &str) -> bool {
        let is_dark = self.effective_is_dark();
        let mut changed = false;
        if let Some(doc) = self.doc.as_mut()
            && let Some(idx) = doc.blocks.iter().position(|b| b.id == block_id)
        {
            changed = set_code_block_language(doc, idx, raw);
            apply_code_highlights(doc, is_dark);
        }
        self.code_lang_picker = None;
        if changed {
            self.flush_save(false);
        }
        changed
    }

    /// Opens the link popover for the focused prose block, prefilled from an existing link or selection.
    pub fn open_link_popover(&mut self, tx: &mut Tx) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            self.link_popover = None;
            return false;
        };
        let Some(block) = doc.blocks.get(doc.focused_block) else {
            self.link_popover = None;
            return false;
        };
        if !matches!(
            block.kind,
            EditorBlockKind::Paragraph
                | EditorBlockKind::Heading { .. }
                | EditorBlockKind::Todo { .. }
                | EditorBlockKind::Bullet
                | EditorBlockKind::Numbered
                | EditorBlockKind::Quote
        ) {
            self.link_popover = None;
            return false;
        }
        let (sel_start, sel_end) = block.edit.range();
        let (start, end, label, url, editing_existing) =
            if let Some((start, end, label, url)) = link_at_caret_or_selection(&block.edit) {
                (start, end, label, url, true)
            } else if sel_end > sel_start {
                let selected = block.edit.text[sel_start..sel_end].to_owned();
                let prefilled_url = sanitize_external_url(&selected).unwrap_or_default();
                (sel_start, sel_end, selected, prefilled_url, false)
            } else {
                (sel_start, sel_end, String::new(), String::new(), false)
            };
        let focus_key = if label.trim().is_empty() {
            "editor-link-label-input"
        } else {
            "editor-link-url-input"
        };
        self.link_popover = Some(LinkPopoverState {
            block_id: block.id.clone(),
            range: (start, end),
            label: TextEdit::new(label),
            url: TextEdit::new(url),
            editing_existing,
            error: None,
        });
        tx.focus(focus_key, false);
        true
    }

    /// Validates and applies the link popover edit, closing it and refocusing the block on success.
    pub fn apply_link_popover(&mut self, tx: &mut Tx) -> bool {
        let Some(popover) = self.link_popover.as_ref() else {
            return false;
        };
        let raw_url = popover.url.text.clone();
        let Some(safe_url) = sanitize_external_url(&raw_url) else {
            let message = if raw_url.trim().is_empty() {
                "Enter an http:// or https:// URL"
            } else if raw_url.contains("://") {
                "Enter a valid http:// or https:// URL"
            } else {
                "Links must start with http:// or https://"
            };
            if let Some(popover) = self.link_popover.as_mut() {
                popover.error = Some(message.to_owned());
            }
            return false;
        };
        let block_id = popover.block_id.clone();
        let range = popover.range;
        let label = popover.label.text.clone();
        let applied = if let Some(doc) = self.doc.as_mut() {
            doc.blocks
                .iter()
                .position(|b| b.id == block_id)
                .is_some_and(|idx| apply_inline_link(doc, idx, range.0, range.1, &label, &safe_url))
        } else {
            false
        };
        if applied {
            self.link_popover = None;
            tx.focus(EditorDoc::block_key(&block_id), false);
            true
        } else {
            if let Some(popover) = self.link_popover.as_mut() {
                popover.error = Some("Could not apply this link here".to_owned());
            }
            false
        }
    }

    /// Removes the link over the popover range while keeping text, then closes and refocuses.
    pub fn remove_link_popover(&mut self, tx: &mut Tx) -> bool {
        let Some(popover) = self.link_popover.clone() else {
            return false;
        };
        let removed = if let Some(doc) = self.doc.as_mut() {
            doc.blocks
                .iter()
                .position(|b| b.id == popover.block_id)
                .is_some_and(|idx| remove_inline_link(doc, idx, popover.range.0, popover.range.1))
        } else {
            false
        };
        if removed {
            self.link_popover = None;
            tx.focus(EditorDoc::block_key(&popover.block_id), false);
            true
        } else {
            if let Some(popover) = self.link_popover.as_mut() {
                popover.error = Some("No link found to remove".to_owned());
            }
            false
        }
    }

    /// Closes the link popover without modifying the document and refocuses its block.
    pub fn cancel_link_popover(&mut self, tx: &mut Tx) {
        if let Some(popover) = self.link_popover.take() {
            tx.focus(EditorDoc::block_key(&popover.block_id), false);
        }
    }

    /// Starts a background check against GitHub Releases unless automatic checks are disabled.
    pub fn check_for_updates(&mut self, manual: bool) {
        if !manual && (!self.settings.check_for_updates || self.update_state.suppress_update_check)
        {
            return;
        }
        if self.update_state.checking {
            return;
        }
        self.update_state.checking = true;
        self.update_state.manual_check = manual;
        self.update_state.last_checked_status = Some("Checking for updates…".to_owned());
        let endpoint = self.update_state.update_endpoint.clone();
        let current_version = CURRENT_VERSION.to_owned();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = fetch_latest_update(&endpoint, &current_version).await;
            let _ = tx.send(AppMsg::UpdateCheckFinished(result));
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    /// Dismisses the banner for the available version until a newer version is published.
    pub fn dismiss_available_update(&mut self) {
        let Some(update) = self.update_state.available.take() else {
            return;
        };
        self.settings.dismissed_update_version = Some(update.version);
        self.persist_settings();
    }

    /// Toggles automatic update checks on launch and persists the choice.
    pub fn toggle_check_for_updates(&mut self) {
        self.settings.check_for_updates = !self.settings.check_for_updates;
        self.persist_settings();
    }

    /// Starts the verified DMG self-updater for the available release.
    pub fn install_available_update(&mut self) {
        if self.update_state.install_phase.is_in_progress() {
            return;
        }
        let Some(update) = self.update_state.available.clone() else {
            return;
        };
        self.flush_save_if_dirty();
        self.flush_sheet_edits_async();
        let allow_local_test_urls = self.update_state.allow_local_update_urls;
        let skip_os_install = self.update_state.skip_os_install;
        let suppress_open = self.suppress_external_open || skip_os_install;
        let running_bundle = if skip_os_install {
            None
        } else {
            std::env::current_exe()
                .ok()
                .as_deref()
                .and_then(detect_running_app_bundle)
        };
        let temp_root = self.update_state.update_temp_root.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.update_state.install_phase = UpdateInstallPhase::Downloading {
            downloaded_bytes: 0,
            total_bytes: None,
        };
        self.rt.spawn(async move {
            download_and_stage_update(
                update,
                allow_local_test_urls,
                running_bundle,
                skip_os_install,
                suppress_open,
                temp_root,
                move |phase| {
                    let _ = tx.send(AppMsg::UpdateInstallProgress(phase));
                    if let Some(waker) = &waker {
                        waker();
                    }
                },
            )
            .await;
        });
    }

    /// Flushes pending saves and performs a clean application quit for an installed update.
    pub fn request_quit_for_update(&mut self) {
        if self.update_state.skip_os_install || self.suppress_external_open {
            return;
        }
        self.flush_save_if_dirty();
        self.flush_sheet_edits_async();
        let page_busy = self
            .doc
            .as_ref()
            .is_some_and(|doc| doc.dirty || doc.save_in_flight);
        if self.has_unsaved_sheet_edits() || page_busy || !self.persistence.is_idle() {
            self.begin_leave(LeaveIntent::Quit);
            return;
        }
        if let Some(handle) = self.app_handle.as_ref() {
            handle.quit();
        }
    }

    /// Opens the validated DMG download URL for the available update (or its release page).
    pub fn open_update_download(&mut self) {
        let Some(update) = self.update_state.available.as_ref() else {
            return;
        };
        let dmg_url = update.dmg_url.clone();
        let release_url = update.release_url.clone();
        if let Some(dmg_url) = dmg_url
            && self.open_external_url(&dmg_url)
        {
            return;
        }
        self.open_external_url(&release_url);
    }

    /// Opens the validated GitHub Release page for the available update.
    pub fn open_update_release(&mut self) {
        let Some(update) = self.update_state.available.as_ref() else {
            return;
        };
        let release_url = update.release_url.clone();
        self.open_external_url(&release_url);
    }

    /// Opens a sanitized external URL in the OS browser, recording it for headless tests.
    pub fn open_external_url(&mut self, raw_url: &str) -> bool {
        let Some(safe_url) = sanitize_external_url(raw_url) else {
            self.status_notice = Some(format!("blocked unsafe link: {}", raw_url.trim()));
            return false;
        };
        self.last_opened_external_url = Some(safe_url.clone());
        if !self.suppress_external_open && !cfg!(test) {
            let spawned = if cfg!(target_os = "macos") {
                std::process::Command::new("open").arg(&safe_url).spawn()
            } else if cfg!(target_os = "windows") {
                std::process::Command::new("cmd")
                    .args(["/C", "start", ""])
                    .arg(&safe_url)
                    .spawn()
            } else {
                std::process::Command::new("xdg-open")
                    .arg(&safe_url)
                    .spawn()
            };
            if let Err(error) = spawned {
                self.status_notice = Some(format!("cannot open link: {error}"));
            }
        }
        true
    }

    /// Opens a clicked inline link: safe http(s) URLs dispatch to the OS browser, vault-relative
    /// attachment paths open as attachments, and unsafe schemes are rejected with a notice.
    pub fn open_editor_link(&mut self, raw_url: &str) {
        if sanitize_external_url(raw_url).is_some() {
            self.open_external_url(raw_url);
            return;
        }
        if has_uri_scheme(raw_url) {
            self.status_notice = Some(format!("blocked unsafe link: {}", raw_url.trim()));
            return;
        }
        let Some(path) = self
            .doc
            .as_ref()
            .and_then(|doc| resolve_attachment_path(&doc.path, raw_url))
        else {
            self.status_notice = Some(format!("cannot open link: {}", raw_url.trim()));
            return;
        };
        self.open_attachment(path);
    }

    /// Copies a Code block's raw body (without fences) and arms the "Copied" feedback.
    pub fn copy_code_block(&mut self, block_id: &str, tx: &mut Tx) -> bool {
        let Some(code) = self
            .doc
            .as_ref()
            .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
            .filter(|b| matches!(b.kind, EditorBlockKind::Code { .. }))
            .map(|b| b.edit.text.clone())
        else {
            return false;
        };
        tx.copy(code);
        self.copied_code_block = Some((block_id.to_owned(), Instant::now()));
        true
    }

    /// Removes an image block (or any block) by its in-memory ID and flushes the save.
    pub fn remove_image_block(&mut self, block_id: &str) {
        let removed = {
            let Some(doc) = self.doc.as_mut() else {
                return;
            };
            let Some(pos) = doc.blocks.iter().position(|b| b.id == block_id) else {
                return;
            };
            let snap = doc.snapshot();
            doc.undo.push_before_edit(snap);
            doc.blocks.remove(pos);
            if doc.blocks.is_empty() {
                let new_id = doc.fresh_block_id();
                doc.blocks.push(EditorBlock {
                    id: new_id,
                    indent: 0,
                    kind: EditorBlockKind::Paragraph,
                    edit: TextEdit::new("").rich(),
                });
            }
            doc.focused_block = pos.min(doc.blocks.len().saturating_sub(1));
            doc.slash_menu = None;
            doc.wikilink_menu = None;
            doc.mark_dirty();
            true
        };
        if removed {
            self.flush_save(false);
        }
    }

    /// Opens a vault attachment link in the OS default handler after fetching its bytes.
    pub fn open_attachment_link(&mut self, raw_url: &str) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let Some(path) = resolve_attachment_path(&doc.path, raw_url) else {
            return;
        };
        self.open_attachment(path);
    }

    /// Fetches an attachment into a temp file and opens it with the platform handler.
    pub fn open_attachment(&mut self, path: AttachmentPath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.fetch_attachment(&path).await {
                Ok((bytes, _content_type)) => {
                    let dir = std::env::temp_dir().join("rain-attachments");
                    if let Err(error) = std::fs::create_dir_all(&dir) {
                        let _ = tx.send(AppMsg::Notice(format!("cannot open attachment: {error}")));
                    } else {
                        let dest = dir.join(path.file_name());
                        if let Err(error) = std::fs::write(&dest, &bytes) {
                            let _ =
                                tx.send(AppMsg::Notice(format!("cannot open attachment: {error}")));
                        } else {
                            let mut command = if cfg!(target_os = "macos") {
                                let mut c = std::process::Command::new("open");
                                c.arg(&dest);
                                c
                            } else if cfg!(target_os = "windows") {
                                let mut c = std::process::Command::new("cmd");
                                c.args(["/C", "start", ""]).arg(&dest);
                                c
                            } else {
                                let mut c = std::process::Command::new("xdg-open");
                                c.arg(&dest);
                                c
                            };
                            if let Err(error) = command.spawn() {
                                let _ = tx.send(AppMsg::Notice(format!(
                                    "cannot open attachment: {error}"
                                )));
                            }
                        }
                    }
                }
                Err(error) => {
                    let _ = tx.send(AppMsg::Notice(format!("cannot open attachment: {error}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Total open todo count aggregated across the cached page summaries.
    #[must_use]
    pub fn open_todo_count(&self) -> usize {
        self.pages.iter().map(|p| p.open_todos).sum()
    }

    /// Requests loading a page by path or title.
    pub fn open_page(&mut self, target: &str) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Editor;
        self.page_request += 1;
        let request = self.page_request;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let tgt = target.to_owned();
        self.rt.spawn(async move {
            match client.read_page(&tgt).await {
                Ok(page) => {
                    let _ = tx.send(AppMsg::PageLoaded { request, page });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("open failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// The primary Vault Item currently open in the active workspace view.
    #[must_use]
    pub fn active_primary_target(&self) -> Option<TabTarget> {
        match self.active_view {
            ActiveView::Editor => self
                .doc
                .as_ref()
                .map(|doc| TabTarget::Page(doc.path.clone())),
            ActiveView::Spreadsheet => self.spreadsheet.path.clone().map(TabTarget::Spreadsheet),
            _ => self.workspace_tabs.active_target(),
        }
    }

    fn default_split_target(&self) -> Option<TabTarget> {
        let active = self.active_primary_target();
        if let Some(other) = self
            .workspace_tabs
            .tabs
            .iter()
            .find(|tab| Some(*tab) != active.as_ref())
        {
            return Some(other.clone());
        }
        if let Some(active) = active.as_ref() {
            if let Some(page) = self
                .pages
                .iter()
                .find(|page| &TabTarget::Page(page.path.clone()) != active)
            {
                return Some(TabTarget::Page(page.path.clone()));
            }
            if let Some(sheet) = self
                .spreadsheets
                .iter()
                .find(|sheet| &TabTarget::Spreadsheet(sheet.path.clone()) != active)
            {
                return Some(TabTarget::Spreadsheet(sheet.path.clone()));
            }
        } else if let Some(page) = self.pages.first() {
            return Some(TabTarget::Page(page.path.clone()));
        } else if let Some(sheet) = self.spreadsheets.first() {
            return Some(TabTarget::Spreadsheet(sheet.path.clone()));
        }
        active
    }

    /// Switches the primary pane to the tab at `index`.
    pub fn select_tab(&mut self, index: usize) {
        let Some(target) = self.workspace_tabs.select(index) else {
            return;
        };
        self.activate_tab_target(target);
    }

    /// Opens or focuses a target as the primary workspace item.
    pub fn activate_tab_target(&mut self, target: TabTarget) {
        self.workspace_tabs.open(target.clone());
        match target {
            TabTarget::Page(path) => {
                if self.active_view == ActiveView::Editor
                    && self.doc.as_ref().is_some_and(|doc| doc.path == path)
                {
                    return;
                }
                if self.active_view == ActiveView::Spreadsheet
                    && self.spreadsheet.edit.mode != EditMode::Select
                {
                    self.commit_sheet_edit_no_sync();
                }
                self.open_page(path.as_str());
            }
            TabTarget::Spreadsheet(path) => {
                if self.active_view == ActiveView::Spreadsheet
                    && self.spreadsheet.path.as_ref() == Some(&path)
                {
                    return;
                }
                self.open_spreadsheet(path);
            }
        }
    }

    /// Closes the tab at `index`, navigating to its neighbor when it was active.
    pub fn close_tab(&mut self, index: usize) {
        let Some(target) = self.workspace_tabs.tabs.get(index).cloned() else {
            return;
        };
        let was_active = self.workspace_tabs.active == Some(index);
        if self.active_view == ActiveView::Editor
            && let TabTarget::Page(path) = &target
            && self.doc.as_ref().is_some_and(|doc| doc.path == *path)
        {
            self.flush_save_if_dirty();
        }
        if self.active_view == ActiveView::Spreadsheet
            && let TabTarget::Spreadsheet(path) = &target
            && self.spreadsheet.path.as_ref() == Some(path)
            && self.spreadsheet.edit.mode != EditMode::Select
        {
            self.commit_sheet_edit_no_sync();
        }
        let neighbor = self.workspace_tabs.close(index);
        if was_active {
            match neighbor {
                Some(next) => self.activate_tab_target(next),
                None => {
                    self.close_split_view();
                    self.open_home_view();
                }
            }
        }
    }

    /// Closes the active tab when the Editor or Spreadsheet view is focused.
    pub fn close_active_tab(&mut self) {
        if !matches!(
            self.active_view,
            ActiveView::Editor | ActiveView::Spreadsheet
        ) {
            return;
        }
        let index = self.workspace_tabs.active.or_else(|| {
            let target = self.active_primary_target()?;
            self.workspace_tabs
                .tabs
                .iter()
                .position(|tab| *tab == target)
        });
        if let Some(index) = index {
            self.close_tab(index);
        }
    }

    /// Toggles the secondary Split View pane.
    pub fn toggle_split_view(&mut self) {
        if self.split_pane.open {
            self.close_split_view();
            return;
        }
        let target = match self.split_pane.target.clone() {
            Some(target) => target,
            None => match self.default_split_target() {
                Some(target) => target,
                None => return,
            },
        };
        self.open_in_split(target);
    }

    /// Closes the secondary Split View pane.
    pub fn close_split_view(&mut self) {
        self.split_pane.open = false;
        self.split_pane.focused = false;
        self.split_request = self.split_request.wrapping_add(1);
    }

    /// Opens `target` in the secondary Split View pane and fetches its live content.
    pub fn open_in_split(&mut self, target: TabTarget) {
        self.split_pane.open = true;
        self.split_pane.target = Some(target.clone());
        self.split_pane.content = Some(SplitContent::Loading(target.clone()));
        self.split_pane.focused = false;
        self.fetch_split_content(target);
    }

    /// Re-fetches the current secondary Split pane target.
    pub fn refresh_split_content(&mut self) {
        if !self.split_pane.open {
            return;
        }
        let Some(target) = self.split_pane.target.clone() else {
            return;
        };
        self.split_pane.content = Some(SplitContent::Loading(target.clone()));
        self.fetch_split_content(target);
    }

    fn fetch_split_content(&mut self, target: TabTarget) {
        self.split_request = self.split_request.wrapping_add(1);
        let generation = self.split_request;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let content = match target.clone() {
                TabTarget::Page(path) => match client.read_page(path.as_str()).await {
                    Ok(page) => SplitContent::Page(Box::new(page)),
                    Err(error) => SplitContent::Error {
                        target: target.clone(),
                        message: error.to_string(),
                    },
                },
                TabTarget::Spreadsheet(path) => {
                    let range = CellRange::parse_a1("A1:H25").ok();
                    match client.read_spreadsheet_range(&path, None, range).await {
                        Ok(cells) => match cells.problem {
                            Some(problem) => SplitContent::Error {
                                target: target.clone(),
                                message: problem.message,
                            },
                            None => {
                                let data = sheet_embed_from_cells(cells);
                                SplitContent::Spreadsheet {
                                    path: data.spreadsheet_path,
                                    sheet_name: data.sheet_name,
                                    columns: data.columns,
                                    rows: data.rows,
                                }
                            }
                        },
                        Err(error) => SplitContent::Error {
                            target: target.clone(),
                            message: error.to_string(),
                        },
                    }
                }
            };
            let _ = tx.send(AppMsg::SplitPaneLoaded {
                generation,
                target,
                content,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Swaps the primary workspace target with the secondary Split pane target.
    pub fn swap_split_pane(&mut self) {
        if !self.split_pane.open {
            return;
        }
        let Some(secondary) = self.split_pane.target.clone() else {
            return;
        };
        let Some(primary) = self.active_primary_target() else {
            return;
        };
        if primary == secondary {
            return;
        }
        self.split_pane.target = Some(primary.clone());
        self.split_pane.content = Some(SplitContent::Loading(primary.clone()));
        self.fetch_split_content(primary);
        self.activate_tab_target(secondary);
    }

    /// Promotes the secondary Split pane target into the primary workspace pane.
    pub fn promote_split_pane(&mut self) {
        let Some(target) = self.split_pane.target.clone() else {
            return;
        };
        self.activate_tab_target(target);
    }

    fn clear_split_pane(&mut self) {
        self.split_pane = SplitPaneState::default();
        self.split_request = self.split_request.wrapping_add(1);
    }

    pub(crate) fn remap_split_page(&mut self, from: &PagePath, to: &PagePath) {
        let matches = matches!(
            self.split_pane.target.as_ref(),
            Some(TabTarget::Page(path)) if path == from
        );
        if matches {
            self.split_pane.target = Some(TabTarget::Page(to.clone()));
            if self.split_pane.open {
                self.refresh_split_content();
            }
        }
    }

    pub(crate) fn remap_split_spreadsheet(&mut self, from: &SpreadsheetPath, to: &SpreadsheetPath) {
        let matches = matches!(
            self.split_pane.target.as_ref(),
            Some(TabTarget::Spreadsheet(path)) if path == from
        );
        if matches {
            self.split_pane.target = Some(TabTarget::Spreadsheet(to.clone()));
            if self.split_pane.open {
                self.refresh_split_content();
            }
        }
    }

    pub(crate) fn remap_split_folder(&mut self, from: &FolderPath, to: &FolderPath) {
        let from_prefix = format!("{}/", from.as_str());
        let to_prefix = format!("{}/", to.as_str());
        let mapped = match self.split_pane.target.clone() {
            Some(TabTarget::Page(path)) => path
                .as_str()
                .strip_prefix(&from_prefix)
                .and_then(|rest| PagePath::new(format!("{to_prefix}{rest}")).ok())
                .map(TabTarget::Page),
            Some(TabTarget::Spreadsheet(path)) => path
                .as_str()
                .strip_prefix(&from_prefix)
                .and_then(|rest| SpreadsheetPath::new(format!("{to_prefix}{rest}")).ok())
                .map(TabTarget::Spreadsheet),
            None => None,
        };
        if let Some(mapped) = mapped
            && self.split_pane.target.as_ref() != Some(&mapped)
        {
            self.split_pane.target = Some(mapped);
            if self.split_pane.open {
                self.refresh_split_content();
            }
        }
    }

    /// Opens a wikilink target in the secondary Split pane when it exists, else creates it.
    pub fn open_wikilink_in_split(&mut self, target: &str) {
        let trimmed = target.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.ends_with(".sheet") {
            if let Some(found) = self
                .spreadsheets
                .iter()
                .find(|sheet| sheet.path.as_str().eq_ignore_ascii_case(&trimmed))
            {
                self.open_in_split(TabTarget::Spreadsheet(found.path.clone()));
                return;
            }
        } else if let Some(found) = self.pages.iter().find(|page| {
            page.path.as_str().eq_ignore_ascii_case(&trimmed)
                || page
                    .path
                    .as_str()
                    .eq_ignore_ascii_case(&format!("{trimmed}.md"))
                || page.title.eq_ignore_ascii_case(&trimmed)
                || page.path.file_stem().eq_ignore_ascii_case(&trimmed)
        }) {
            self.open_in_split(TabTarget::Page(found.path.clone()));
            return;
        } else if let Some(found) = self.spreadsheets.iter().find(|sheet| {
            sheet.path.as_str().eq_ignore_ascii_case(&trimmed)
                || sheet
                    .path
                    .as_str()
                    .eq_ignore_ascii_case(&format!("{trimmed}.sheet"))
                || sheet.path.file_stem().eq_ignore_ascii_case(&trimmed)
        }) {
            self.open_in_split(TabTarget::Spreadsheet(found.path.clone()));
            return;
        }
        self.open_or_create_wikilink(target);
    }

    /// Background reload triggered by a WebSocket event; never overwrites dirty/in-flight edits.
    pub(crate) fn reload_page_if_clean(&self, target: &str) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let tgt = target.to_owned();
        self.rt.spawn(async move {
            if let Ok(page) = client.read_page(&tgt).await {
                let _ = tx.send(AppMsg::PageReloaded(page));
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Opens the compact rename modal for a Page or Spreadsheet without shifting the sidebar tree.
    pub fn start_rename_item(&mut self, item: VaultItemPath, tx: &mut Tx) {
        self.sidebar_menu = None;
        let initial = item.as_str().to_owned();
        self.renaming_item = Some((item, TextEdit::new(initial)));
        tx.focus_when_shown("sidebar-rename-input", false);
    }

    /// Opens root `Inbox.md` when present, otherwise opens or creates `Inbox`.
    pub fn open_inbox_page(&mut self) {
        if let Some(found) = self
            .pages
            .iter()
            .find(|p| p.path.folder().is_none() && p.path.as_str().eq_ignore_ascii_case("inbox.md"))
        {
            let path = found.path.as_str().to_owned();
            self.open_page(&path);
            return;
        }
        self.open_or_create_wikilink("Inbox");
    }

    /// Opens an existing Page or Spreadsheet matching `target`, or creates one when missing.
    pub fn open_or_create_wikilink(&mut self, target: &str) {
        let trimmed = target.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.ends_with(".sheet") {
            if let Some(found) = self
                .spreadsheets
                .iter()
                .find(|s| s.path.as_str().eq_ignore_ascii_case(&trimmed))
            {
                self.open_spreadsheet(found.path.clone());
            } else if let Ok(path) = SpreadsheetPath::new(&trimmed) {
                self.create_spreadsheet(path);
            }
            return;
        }
        let with_md = if lower.ends_with(".md") {
            lower.clone()
        } else {
            format!("{lower}.md")
        };
        if let Some(found) = self.pages.iter().find(|p| {
            p.path.as_str().eq_ignore_ascii_case(&trimmed)
                || p.path.as_str().eq_ignore_ascii_case(&with_md)
                || p.title.to_ascii_lowercase() == lower
                || p.path.file_stem().eq_ignore_ascii_case(&trimmed)
        }) {
            let path = found.path.as_str().to_owned();
            self.open_page(&path);
            return;
        }
        if !lower.ends_with(".md")
            && let Some(found) = self.spreadsheets.iter().find(|s| {
                s.path.as_str().eq_ignore_ascii_case(&trimmed)
                    || s.path
                        .as_str()
                        .eq_ignore_ascii_case(&format!("{trimmed}.sheet"))
                    || s.path.file_stem().eq_ignore_ascii_case(&trimmed)
            })
        {
            self.open_spreadsheet(found.path.clone());
            return;
        }
        if let Ok(path) = PagePath::normalize_with_extension(&trimmed) {
            self.create_page(path, Some(trimmed.to_owned()), None);
        }
    }

    /// Creates a new untitled page inside the current item's folder (or vault root) and opens it.
    pub fn create_untitled_page(&mut self) {
        let folder = self.context_folder();
        self.create_untitled_page_in_folder(folder.as_ref());
    }

    /// Creates a new untitled page inside `folder` (or vault root when `None`).
    pub fn create_untitled_page_in_folder(&mut self, folder: Option<&FolderPath>) {
        let make_path = |seq: u64| match folder {
            Some(f) => format!("{}/Untitled {seq}.md", f.as_str()),
            None => format!("Untitled {seq}.md"),
        };
        let mut candidate = make_path(self.new_page_seq);
        self.new_page_seq += 1;
        while self
            .pages
            .iter()
            .any(|p| p.path.as_str().eq_ignore_ascii_case(&candidate))
            || self.spreadsheets.iter().any(|s| {
                s.path.file_stem().eq_ignore_ascii_case(
                    candidate
                        .rsplit('/')
                        .next()
                        .unwrap_or(&candidate)
                        .trim_end_matches(".md"),
                )
            })
        {
            candidate = make_path(self.new_page_seq);
            self.new_page_seq += 1;
        }
        if let Ok(path) = PagePath::new(&candidate) {
            let title = path.file_stem().to_owned();
            if let Some(f) = folder {
                self.collapsed_folders.remove(f.as_str());
            }
            self.create_page(path, Some(title), None);
        }
    }

    /// Triggers an async refresh of vault folders and their icon/color metadata.
    pub fn refresh_folders(&mut self) {
        let request_id = self.begin_folders_list_request();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(folders) = client.list_folders().await {
                let _ = tx.send(AppMsg::FoldersLoaded {
                    request_id,
                    folders,
                });
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Toggles a folder's collapsed state in the sidebar and persists it to settings.
    pub fn toggle_folder_collapsed(&mut self, folder_path: &str) {
        if !self.collapsed_folders.remove(folder_path) {
            self.collapsed_folders.insert(folder_path.to_owned());
        }
        self.settings.collapsed_folders = (*self.collapsed_folders).clone();
        self.persist_settings();
    }

    /// Opens the Create Folder modal (optionally nested inside `parent`).
    pub fn open_create_folder_modal(&mut self, parent: Option<FolderPath>) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.import_md_modal = None;
        self.move_modal = None;
        self.capture_modal = None;
        self.folder_modal = Some(FolderModalState::create(parent));
    }

    /// Opens the Edit Folder modal for customizing icon, color, name, or deleting a folder.
    pub fn open_edit_folder_modal(&mut self, folder: &FolderSummary) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.move_modal = None;
        self.capture_modal = None;
        self.folder_modal = Some(FolderModalState::edit(
            folder.path.clone(),
            folder.icon.clone(),
            folder.color.clone(),
        ));
    }

    /// Opens the Move picker modal for a Page.
    pub fn open_move_page_modal(&mut self, page: PagePath) {
        self.open_move_item_modal(VaultItemPath::Page(page));
    }

    /// Creates a real vault folder with optional icon/color metadata.
    pub fn create_folder(&mut self, path: FolderPath, icon: Option<String>, color: Option<String>) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .create_folder(&path, icon.as_deref(), color.as_deref())
                .await
            {
                Ok(summary) => {
                    let _ = tx.send(AppMsg::FolderMutated(summary));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("create folder failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Updates optional icon/color metadata for an existing folder.
    pub fn update_folder_meta(
        &mut self,
        path: FolderPath,
        icon: Option<String>,
        color: Option<String>,
    ) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .update_folder_meta(&path, icon.as_deref(), color.as_deref())
                .await
            {
                Ok(summary) => {
                    let _ = tx.send(AppMsg::FolderMutated(summary));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("update folder failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Renames or moves a folder and rewrites incoming wikilinks for pages inside it.
    pub fn rename_folder(&mut self, from: FolderPath, to: FolderPath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.rename_folder(&from, &to, true).await {
                Ok(_) => {
                    let _ = tx.send(AppMsg::FolderRenamed { from, to });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("rename folder failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Safely deletes a folder, moving contained pages into `.rain/trash/`.
    pub fn delete_folder(&mut self, path: FolderPath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.delete_folder(&path, false).await {
                Ok(()) => {
                    let _ = tx.send(AppMsg::FolderDeleted(path));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::DeleteFailed {
                        target: DeleteTarget::Folder(path),
                        message: e.to_string(),
                    });
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Moves a page into `dest_folder` (or back to vault root when `None`).
    pub fn move_page_to_folder(&mut self, from: PagePath, dest_folder: Option<&FolderPath>) {
        self.move_item_to_folder(VaultItemPath::Page(from), dest_folder);
    }

    /// Creates a page on the server and switches focus to it.
    pub fn create_page(&mut self, path: PagePath, title: Option<String>, body: Option<String>) {
        self.flush_save_if_dirty();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .create_page(&path, title.as_deref(), body.as_deref())
                .await
            {
                Ok(page) => {
                    let _ = tx.send(AppMsg::PageCreated(page));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("create failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Deletes a page (moves to `.rain/trash/`).
    pub fn delete_page(&mut self, path: PagePath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.delete_page(&path, false).await {
                Ok(()) => {
                    let _ = tx.send(AppMsg::PageDeleted(path));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::DeleteFailed {
                        target: DeleteTarget::Page(path),
                        message: e.to_string(),
                    });
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Renames a page and rewrites incoming wikilinks.
    pub fn rename_page(&mut self, from: PagePath, to: PagePath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.rename_page(&from, &to, true, None).await {
                Ok(page) => {
                    let _ = tx.send(AppMsg::PageRenamed { from, page });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("rename failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Flushes dirty edits to the server via `PUT /v1/pages/{*path}`.
    pub fn flush_save(&mut self, force_overwrite: bool) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        if doc.save_in_flight && !force_overwrite {
            return;
        }
        let path = doc.path.clone();
        let fm = doc.build_frontmatter();
        let blocks = doc.to_core_blocks();
        let base_rev = (!force_overwrite).then_some(doc.rev);
        doc.dirty = false;
        doc.dirty_since = None;
        doc.save_in_flight = true;

        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .update_page_blocks(&path, &fm, &blocks, base_rev)
                .await
            {
                Ok(page) => {
                    let _ = tx.send(AppMsg::PageSaved(page));
                }
                Err(ClientError::Conflict {
                    current_rev,
                    current_page,
                }) => {
                    let _ = tx.send(AppMsg::PageConflict {
                        path,
                        current_rev,
                        current_page,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("save failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Flushes if the active document has unsaved edits.
    pub fn flush_save_if_dirty(&mut self) {
        if self.doc.as_ref().is_some_and(|d| d.dirty) {
            self.flush_save(false);
        }
    }

    /// Reloads the latest server revision from an active conflict banner.
    pub fn resolve_conflict_reload(&mut self) {
        if let Some(banner) = self.doc.as_mut().and_then(|d| d.conflict.take()) {
            self.install_page_doc(banner.current_page);
        }
    }

    /// Forces overwriting the server with the local editor state.
    pub fn resolve_conflict_overwrite(&mut self) {
        if let Some(doc) = self.doc.as_mut() {
            doc.conflict = None;
        }
        self.flush_save(true);
    }

    /// Saves the local conflicting version to a sibling `*-conflict.md` copy and reloads latest.
    pub fn resolve_conflict_save_copy(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let Some(banner) = doc.conflict.clone() else {
            return;
        };
        let stem = doc.path.file_stem();
        let copy_str = match doc.path.folder() {
            Some(f) => format!("{f}/{stem}-conflict.md"),
            None => format!("{stem}-conflict.md"),
        };
        if let Ok(copy_path) = PagePath::new(copy_str) {
            let body =
                rain_core::serialize_markdown(&doc.build_frontmatter(), &doc.to_core_blocks());
            let title = format!("{} (Copy)", doc.title_edit.text);
            self.create_page(copy_path, Some(title), Some(body));
        }
        self.install_page_doc(banner.current_page);
    }

    /// Triggers an async refresh of the sidebar page summaries.
    pub fn refresh_pages(&mut self) {
        let (request_id, mutation_epoch) = self.begin_pages_list_request();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(pages) = client.list_pages(None).await {
                let _ = tx.send(AppMsg::PagesLoaded {
                    request_id,
                    mutation_epoch,
                    pages,
                });
                if let Some(w) = waker {
                    w();
                }
            }
        });
        self.refresh_tag_filtered_pages();
    }

    /// Triggers an async refresh of all vault tags and their page counts.
    pub fn refresh_tags(&mut self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(tags) = client.list_tags().await {
                let _ = tx.send(AppMsg::TagsLoaded(tags));
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Refreshes the pages matching the active sidebar tag filter.
    pub fn refresh_tag_filtered_pages(&mut self) {
        let Some(tag) = self.active_tag_filter.as_ref().cloned() else {
            // Runs after every save, so leave an empty list unwritten.
            if !self.tag_filtered_pages.is_empty() {
                self.tag_filtered_pages.clear();
            }
            return;
        };
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(pages) = client.list_pages_by_tag(None, Some(&tag)).await {
                let _ = tx.send(AppMsg::TagPagesLoaded { tag, pages });
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Sets or clears the sidebar tag filter and reloads matching pages.
    pub fn set_tag_filter(&mut self, tag: Option<String>) {
        *self.active_tag_filter = tag;
        self.refresh_tag_filtered_pages();
    }

    /// Toggles the sidebar tag filter for `tag`.
    pub fn toggle_tag_filter(&mut self, tag: &str) {
        if self.active_tag_filter.as_deref() == Some(tag) {
            self.set_tag_filter(None);
        } else {
            self.set_tag_filter(Some(tag.to_owned()));
        }
    }

    /// Clears the sidebar tag filter.
    pub fn clear_tag_filter(&mut self) {
        self.set_tag_filter(None);
    }

    /// Sets or clears the Todos view tag filter and reloads todos.
    pub fn set_todos_tag_filter(&mut self, tag: Option<String>) {
        self.todos_tag_filter = tag;
        self.refresh_todos();
    }

    /// Opens the `Cmd+K` Quick Switcher and kicks off an FTS5 search refresh.
    pub fn open_palette(&mut self) {
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.import_md_modal = None;
        self.template_modal = None;
        self.capture_modal = None;
        self.settings_modal = None;
        self.palette_open = true;
        self.palette.query.clear();
        self.palette.hits.clear();
        self.palette.selected = 0;
        self.palette.indexing = false;
        self.palette.search_pending = false;
        self.palette.next_refresh = None;
        self.refresh_palette_search();
    }

    /// Queries server FTS5 for the current palette query string.
    pub fn refresh_palette_search(&mut self) {
        let query = self.palette.query.text.trim().to_owned();
        self.palette.search_generation = self.palette.search_generation.wrapping_add(1);
        let generation = self.palette.search_generation;
        self.palette.search_pending = true;
        self.palette.next_refresh = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.search_results(&query, 15).await {
                Ok(results) => {
                    let _ = tx.send(AppMsg::SearchResults {
                        query,
                        generation,
                        hits: results.hits,
                        indexing: results.indexing,
                    });
                }
                Err(_) => {
                    let _ = tx.send(AppMsg::SearchFailed { generation });
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Records a newly visited location unless a Back/Forward step is replaying.
    pub(crate) fn record_nav(&mut self, loc: NavLocation) {
        if !self.nav_suppress_record {
            self.nav_history.push(loc);
        }
    }

    /// Returns whether a navigation target still exists in the known Vault listings.
    fn nav_location_available(&self, loc: &NavLocation) -> bool {
        match loc {
            NavLocation::Page(path) => self.pages.iter().any(|p| &p.path == path),
            NavLocation::Spreadsheet(path) => self.spreadsheets.iter().any(|s| &s.path == path),
            NavLocation::Home
            | NavLocation::Todos
            | NavLocation::Calendar
            | NavLocation::Trash
            | NavLocation::Graph
            | NavLocation::Views => true,
        }
    }

    fn remove_nav_location(&mut self, loc: &NavLocation) {
        match loc {
            NavLocation::Page(path) => self.nav_history.remove_page(path),
            NavLocation::Spreadsheet(path) => self.nav_history.remove_spreadsheet(path),
            _ => {}
        }
    }

    fn activate_nav_location(&mut self, loc: NavLocation) {
        self.nav_suppress_record = true;
        match loc {
            NavLocation::Home => self.open_home_view(),
            NavLocation::Page(path) => self.open_page(path.as_str()),
            NavLocation::Spreadsheet(path) => self.open_spreadsheet(path),
            NavLocation::Todos => self.open_todos_view(),
            NavLocation::Calendar => self.open_calendar_view(),
            NavLocation::Trash => self.open_trash_view(),
            NavLocation::Graph => self.open_graph_view(false),
            NavLocation::Views => self.open_database_views(),
        }
        self.nav_suppress_record = false;
    }

    /// Steps back through navigation history, skipping locations that no longer exist.
    pub fn navigate_back(&mut self) -> bool {
        let origin = self.nav_history.current().cloned();
        let Some(mut target) = self.nav_history.go_back() else {
            return false;
        };
        loop {
            if self.nav_location_available(&target) {
                self.activate_nav_location(target);
                return true;
            }
            self.remove_nav_location(&target);
            let Some(current) = self.nav_history.current().cloned() else {
                return false;
            };
            // Deletion snaps the cursor to the nearest predecessor, which is this step's target.
            if Some(&current) == origin.as_ref() {
                return false;
            }
            target = current;
        }
    }

    /// Steps forward through navigation history, skipping locations that no longer exist.
    pub fn navigate_forward(&mut self) -> bool {
        let Some(mut target) = self.nav_history.go_forward() else {
            return false;
        };
        loop {
            if self.nav_location_available(&target) {
                self.activate_nav_location(target);
                return true;
            }
            self.remove_nav_location(&target);
            let Some(next) = self.nav_history.go_forward() else {
                return false;
            };
            target = next;
        }
    }

    /// Switches to the Home landing dashboard (`Cmd+0`) and refreshes summaries.
    pub fn open_home_view(&mut self) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Home;
        self.record_nav(NavLocation::Home);
        self.refresh_pages();
        self.refresh_folders();
        self.refresh_home_todos();
    }

    /// Fetches open cross-page todos for the Home dashboard card.
    pub fn refresh_home_todos(&self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(items) = client.list_todos(TodoFilter::Open, None).await {
                let _ = tx.send(AppMsg::HomeTodosLoaded(items));
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Returns `true` when `path` is pinned to the Home dashboard.
    #[must_use]
    pub fn is_page_pinned(&self, path: &PagePath) -> bool {
        self.is_item_path_pinned(path.as_str())
    }

    /// Toggles whether `path` is pinned to the Home dashboard and persists it to settings.
    pub fn toggle_pin_page(&mut self, path: &PagePath) {
        self.toggle_pin_item(&VaultItemPath::Page(path.clone()));
    }

    /// Opens a folder from the Home dashboard: uncollapses it in the sidebar and opens its most
    /// recently updated Page, else its first Spreadsheet, else creates an untitled Page.
    pub fn open_folder_from_home(&mut self, folder: &FolderPath) {
        self.collapsed_folders.remove(folder.as_str());
        self.settings.collapsed_folders = (*self.collapsed_folders).clone();
        self.persist_settings();

        let prefix = format!("{}/", folder.as_str());
        let target = self
            .pages
            .iter()
            .filter(|p| p.path.as_str().starts_with(&prefix))
            .max_by(|a, b| {
                a.updated_at
                    .as_deref()
                    .cmp(&b.updated_at.as_deref())
                    .then_with(|| b.path.cmp(&a.path))
            })
            .map(|p| p.path.as_str().to_owned());

        if let Some(page_path) = target {
            self.open_page(&page_path);
            return;
        }
        if let Some(sheet) = self
            .spreadsheets
            .iter()
            .filter(|s| s.path.as_str().starts_with(&prefix))
            .min_by(|a, b| a.path.cmp(&b.path))
            .map(|s| s.path.clone())
        {
            self.open_spreadsheet(sheet);
            return;
        }
        self.create_untitled_page_in_folder(Some(folder));
    }

    /// Captures a note or todo straight into `Inbox.md` from the Home dashboard.
    pub fn quick_capture_to_inbox(&mut self) {
        let text = self.home.capture_input.text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let kind = self.home.capture_kind;
        self.home.capture_input.clear();
        self.home.capture_feedback = None;

        let inbox_path = self.settings.inbox_page_path().unwrap_or_else(|_| {
            PagePath::normalize_with_extension(AppSettings::DEFAULT_INBOX_PAGE)
                .expect("default inbox path is valid")
        });

        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let todo_inbox = inbox_path.clone();
        self.rt.spawn(async move {
            match kind {
                CaptureKind::Todo => match client.add_todo(&text, Some(&todo_inbox)).await {
                    Ok(res) => {
                        let _ = tx.send(AppMsg::InboxCaptured {
                            page: res.page,
                            summary: "Added task to Inbox".to_owned(),
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::Notice(format!("capture failed: {e}")));
                    }
                },
                CaptureKind::Note => {
                    let path = inbox_path;
                    let res = match client.append_markdown(&path, &text, None).await {
                        Ok(page) => Ok(page),
                        Err(ClientError::NotFound(_)) => {
                            client.create_page(&path, Some("Inbox"), Some(&text)).await
                        }
                        Err(e) => Err(e),
                    };
                    match res {
                        Ok(page) => {
                            let _ = tx.send(AppMsg::InboxCaptured {
                                page,
                                summary: "Captured note to Inbox".to_owned(),
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(AppMsg::Notice(format!("capture failed: {e}")));
                        }
                    }
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Switches to the Aggregated Todos view (`Cmd+2`) and refreshes todos.
    pub fn open_todos_view(&mut self) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Todos;
        self.record_nav(NavLocation::Todos);
        self.refresh_todos();
    }

    /// Count of today's visible calendar events (used in sidebar and Home badges).
    #[must_use]
    pub fn today_calendar_event_count(&self) -> usize {
        if self.calendar.status.permission != CalendarPermission::Authorized {
            return 0;
        }
        let today = chrono::Local::now().date_naive();
        self.calendar
            .events
            .iter()
            .filter(|ev| calendar_view::event_local_date(ev) == today)
            .count()
    }

    /// Switches to the Calendar agenda view (`Cmd+3`) and refreshes events.
    pub fn open_calendar_view(&mut self) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Calendar;
        self.record_nav(NavLocation::Calendar);
        self.refresh_calendar();
    }

    /// Switches to the Trash view (`Cmd+4`) and refreshes trash items.
    pub fn open_trash_view(&mut self) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Trash;
        self.trash.error = None;
        self.record_nav(NavLocation::Trash);
        self.refresh_trash();
    }

    /// Switches to the Knowledge Graph view, optionally scoping to the active Page's local neighborhood.
    pub fn open_graph_view(&mut self, local_for_current: bool) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Graph;
        self.record_nav(NavLocation::Graph);
        if local_for_current {
            self.graph.filter.local_center = self.graph_local_center();
        } else {
            self.graph.filter.local_center = None;
        }
        self.graph.selected_node = None;
        self.graph.hovered_node = None;
        self.recompute_graph_layout();
        self.refresh_graph();
    }

    /// Returns the Page used as the local-graph center: the open Page or selected resolved node.
    fn graph_local_center(&self) -> Option<PagePath> {
        self.doc.as_ref().map(|doc| doc.path.clone()).or_else(|| {
            self.graph
                .selected_node
                .as_deref()
                .and_then(|id| PagePath::new(id).ok())
        })
    }

    /// Fetches the current vault knowledge graph from the server.
    pub fn refresh_graph(&mut self) {
        self.graph.loading = true;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.get_graph().await {
                Ok(graph) => {
                    let _ = tx.send(AppMsg::GraphLoaded(graph));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::GraphLoadFailed(e.to_string()));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Recomputes the deterministic force layout from the cached graph and active filters.
    pub fn recompute_graph_layout(&mut self) {
        self.graph.layout = compute_graph_layout(&self.graph.graph, &self.graph.filter);
        let selected_missing = self.graph.selected_node.as_ref().is_some_and(|id| {
            !self
                .graph
                .layout
                .nodes
                .iter()
                .any(|node| &node.node.id == id)
        });
        if selected_missing {
            self.graph.selected_node = None;
        }
        let hovered_missing = self.graph.hovered_node.as_ref().is_some_and(|id| {
            !self
                .graph
                .layout
                .nodes
                .iter()
                .any(|node| &node.node.id == id)
        });
        if hovered_missing {
            self.graph.hovered_node = None;
        }
    }

    /// Syncs the graph search TextEdit into the filter; returns true when the layout was recomputed.
    pub fn sync_graph_filter(&mut self) -> bool {
        let query = self.graph.search_edit.text.trim().to_owned();
        if self.graph.filter.query == query {
            return false;
        }
        self.graph.filter.query = query;
        self.recompute_graph_layout();
        true
    }

    /// Shows the global graph.
    pub fn set_graph_global(&mut self) {
        self.graph.filter.local_center = None;
        self.recompute_graph_layout();
    }

    /// Scopes the graph to the active Page's neighborhood.
    pub fn set_graph_local(&mut self) {
        let Some(center) = self.graph_local_center() else {
            return;
        };
        self.graph.filter.local_center = Some(center);
        self.recompute_graph_layout();
    }

    /// Sets the local-graph BFS hop depth (1 or 2).
    pub fn set_graph_local_depth(&mut self, depth: u8) {
        self.graph.filter.local_depth = depth.clamp(1, 2);
        self.recompute_graph_layout();
    }

    /// Adjusts canvas zoom, clamped to the supported range.
    pub fn zoom_graph_by(&mut self, delta: f32) {
        self.graph.zoom = (self.graph.zoom + delta).clamp(GRAPH_MIN_ZOOM, GRAPH_MAX_ZOOM);
    }

    /// Resets canvas zoom and pan.
    pub fn reset_graph_zoom(&mut self) {
        self.graph.zoom = 1.0;
        self.graph.pan = [0.0, 0.0];
    }

    /// Cycles the graph tag filter through All and each tag present in the graph.
    pub fn cycle_graph_tag_filter(&mut self) {
        let mut tags = BTreeSet::new();
        for node in &self.graph.graph.nodes {
            for tag in &node.tags {
                tags.insert(tag.clone());
            }
        }
        let options: Vec<Option<String>> = std::iter::once(None)
            .chain(tags.into_iter().map(Some))
            .collect();
        let current = self.graph.filter.tag.clone();
        let index = options.iter().position(|opt| *opt == current).unwrap_or(0);
        let next = options.get((index + 1) % options.len()).cloned().flatten();
        self.graph.filter.tag = next;
        self.recompute_graph_layout();
    }

    /// Cycles the graph folder filter through All and each folder present in the graph.
    pub fn cycle_graph_folder_filter(&mut self) {
        let mut folders = BTreeSet::new();
        for node in &self.graph.graph.nodes {
            if let Some(folder) = &node.folder {
                folders.insert(folder.clone());
            }
        }
        let options: Vec<Option<String>> = std::iter::once(None)
            .chain(folders.into_iter().map(Some))
            .collect();
        let current = self.graph.filter.folder.clone();
        let index = options.iter().position(|opt| *opt == current).unwrap_or(0);
        let next = options.get((index + 1) % options.len()).cloned().flatten();
        self.graph.filter.folder = next;
        self.recompute_graph_layout();
    }

    /// Toggles unresolved wikilink targets in the graph.
    pub fn toggle_graph_unresolved(&mut self) {
        self.graph.filter.show_unresolved = !self.graph.filter.show_unresolved;
        self.recompute_graph_layout();
    }

    /// Selects a node in the graph inspector.
    pub fn select_graph_node(&mut self, id: String) {
        self.graph.selected_node = Some(id);
        self.graph.hovered_node = None;
    }

    /// Opens the selected graph node's Page (creating a new Page for unresolved targets).
    pub fn open_selected_graph_node(&mut self) {
        let Some(id) = self.graph.selected_node.clone() else {
            return;
        };
        let Some(node) = self
            .graph
            .graph
            .nodes
            .iter()
            .find(|node| node.id == id)
            .cloned()
        else {
            return;
        };
        if let Some(path) = node.path {
            self.open_page(path.as_str());
        } else if node.unresolved {
            self.open_or_create_wikilink(&node.title);
        }
    }

    /// Switches to the Database Views workspace (`Cmd+Shift+V`) and loads saved views and rows.
    pub fn open_database_views(&mut self) {
        self.flush_save_if_dirty();
        self.active_view = ActiveView::Views;
        self.record_nav(NavLocation::Views);
        self.views.editing_cell = None;
        self.views.creating = false;
        self.views.error = None;
        if let Some(id) = self.views.active_view_id.clone()
            && let Some(view) = self
                .views
                .saved_views
                .iter()
                .find(|view| view.id == id)
                .cloned()
        {
            self.views.active_spec = view;
        }
        self.refresh_views();
        self.refresh_view_rows();
    }

    /// Fetches persisted saved views from `.rain/views.json` via the server.
    pub fn refresh_views(&self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.list_views().await.map_err(|e| e.to_string());
            let _ = tx.send(AppMsg::ViewsLoaded(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Runs the active saved view query and loads its rows asynchronously.
    pub fn refresh_view_rows(&mut self) {
        self.views.loading = true;
        self.views_rows_request = self.views_rows_request.wrapping_add(1);
        let request = self.views_rows_request;
        let query = self.views.active_spec.to_page_query();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.query_pages(&query).await.map_err(|e| e.to_string());
            let _ = tx.send(AppMsg::ViewRowsLoaded { request, result });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Selects a saved view (or the default All Pages view when `id` is `None`).
    pub fn select_saved_view(&mut self, id: Option<String>) {
        self.views.editing_cell = None;
        self.views.error = None;
        if let Some(view) = id
            .as_deref()
            .and_then(|id| self.views.saved_views.iter().find(|v| v.id == id))
            .cloned()
        {
            self.views.active_view_id = Some(view.id.clone());
            self.views.active_spec = view;
        } else {
            self.views.active_view_id = None;
            self.views.active_spec = database_view::default_saved_view();
        }
        self.refresh_view_rows();
    }

    /// Switches the active view between Table and Board layouts, persisting saved views.
    pub fn set_views_layout(&mut self, layout: SavedViewLayout) {
        self.views.active_spec.layout = layout;
        self.views.editing_cell = None;
        self.persist_active_view();
    }

    /// Deletes the currently selected saved view (the default All Pages view is not deletable).
    pub fn delete_active_view(&mut self) {
        let Some(id) = self.views.active_view_id.clone() else {
            return;
        };
        self.views.error = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.delete_view(&id).await.map_err(|e| e.to_string());
            let _ = tx.send(AppMsg::ViewDeleted { id, result });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens the inline quick-create form for a new saved view.
    pub fn open_new_view_form(&mut self) {
        self.views.creating = true;
        self.views.error = None;
        let columns = self.views.active_spec.columns.join(", ");
        let folder = self.views.active_spec.folder.clone().unwrap_or_default();
        let tag = self.views.active_spec.tag.clone().unwrap_or_default();
        let group_by = if self.views.active_spec.group_by.trim().is_empty() {
            "status".to_owned()
        } else {
            self.views.active_spec.group_by.clone()
        };
        self.views.name_input.replace_text("");
        self.views.folder_input.replace_text(&folder);
        self.views.tag_input.replace_text(&tag);
        self.views.columns_input.replace_text(&columns);
        self.views.group_by_input.replace_text(&group_by);
    }

    /// Closes the quick-create form without saving.
    pub fn cancel_new_view_form(&mut self) {
        self.views.creating = false;
        self.views.error = None;
    }

    /// Validates the quick-create form and upserts the new saved view asynchronously.
    pub fn submit_new_view_form(&mut self) {
        let name = self.views.name_input.text.trim().to_owned();
        if name.is_empty() {
            self.views.error = Some("View name cannot be empty".to_owned());
            return;
        }
        let id = database_view::slugify(&name);
        if id.is_empty() {
            self.views.error = Some("View name must include letters or digits".to_owned());
            return;
        }
        let folder = match self.views.folder_input.text.trim() {
            "" => None,
            raw => match FolderPath::new(raw) {
                Ok(folder) => Some(folder.as_str().to_owned()),
                Err(e) => {
                    self.views.error = Some(format!("Invalid folder: {e}"));
                    return;
                }
            },
        };
        let tag = match self.views.tag_input.text.trim() {
            "" => None,
            raw => match normalize_tag(raw.trim_start_matches('#')) {
                Some(tag) => Some(tag),
                None => {
                    self.views.error = Some("Invalid tag filter".to_owned());
                    return;
                }
            },
        };
        let mut columns: Vec<String> = Vec::new();
        let columns_raw = self.views.columns_input.text.trim();
        for part in columns_raw.split(|ch: char| ch == ',' || ch.is_whitespace()) {
            let column = part.trim();
            if !column.is_empty()
                && !columns
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(column))
            {
                columns.push(column.to_owned());
            }
        }
        let group_by = match self.views.group_by_input.text.trim() {
            "" => "status".to_owned(),
            raw => raw.to_owned(),
        };
        let existing = self
            .views
            .saved_views
            .iter()
            .find(|view| view.id == id)
            .cloned();
        let view = SavedView {
            id: id.clone(),
            name,
            layout: existing
                .as_ref()
                .map_or(SavedViewLayout::Table, |v| v.layout),
            folder,
            tag,
            columns,
            group_by,
            sort_by: existing.as_ref().and_then(|v| v.sort_by.clone()),
            sort_desc: false,
            rollups: existing.map(|v| v.rollups).unwrap_or_default(),
        };
        self.views.creating = false;
        self.views.error = None;
        self.views.active_view_id = Some(id.clone());
        self.views.active_spec = view.clone();
        if let Some(existing) = self
            .views
            .saved_views
            .iter_mut()
            .find(|existing| existing.id == id)
        {
            *existing = view.clone();
        } else {
            self.views.saved_views.push(view.clone());
        }
        self.refresh_view_rows();
        self.spawn_upsert_view(view);
    }

    fn spawn_upsert_view(&self, view: SavedView) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.upsert_view(&view).await.map_err(|e| e.to_string());
            let _ = tx.send(AppMsg::ViewSaved(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    fn persist_active_view(&mut self) {
        let Some(id) = self.views.active_view_id.clone() else {
            return;
        };
        if self.views.active_spec.id != id {
            self.views.active_spec.id = id;
        }
        let view = self.views.active_spec.clone();
        if let Some(existing) = self
            .views
            .saved_views
            .iter_mut()
            .find(|existing| existing.id == view.id)
        {
            *existing = view.clone();
        }
        self.spawn_upsert_view(view);
    }

    /// Cycles the summary rollup for a property column on the active Database View.
    pub fn cycle_view_rollup(&mut self, column: &str) {
        let column = column.trim();
        if column.is_empty() {
            return;
        }
        let current_key = self
            .views
            .active_spec
            .rollups
            .keys()
            .find(|key| key.eq_ignore_ascii_case(column))
            .cloned();
        let current = current_key
            .as_ref()
            .and_then(|key| self.views.active_spec.rollups.get(key))
            .copied();
        if let Some(key) = current_key {
            self.views.active_spec.rollups.remove(&key);
        }
        if let Some(next) = RollupOp::next(current) {
            self.views
                .active_spec
                .rollups
                .insert(column.to_owned(), next);
        }
        if self.views.active_view_id.is_some() {
            self.persist_active_view();
        }
    }

    /// Sets a folder filter on the active view and reloads its rows.
    pub fn set_view_folder_filter(&mut self, folder: Option<String>) {
        self.views.active_spec.folder = folder;
        self.views.editing_cell = None;
        self.persist_active_view();
        self.refresh_view_rows();
    }

    /// Sets a tag filter on the active view and reloads its rows.
    pub fn set_view_tag_filter(&mut self, tag: Option<String>) {
        self.views.active_spec.tag = tag;
        self.views.editing_cell = None;
        self.persist_active_view();
        self.refresh_view_rows();
    }

    /// Toggles sorting on a Table column (ascending first, then descending).
    pub fn toggle_view_sort(&mut self, column: &str) {
        let column = column.trim();
        if column.is_empty() {
            return;
        }
        let is_current = self
            .views
            .active_spec
            .sort_by
            .as_deref()
            .is_some_and(|current| current.eq_ignore_ascii_case(column));
        if is_current {
            self.views.active_spec.sort_desc = !self.views.active_spec.sort_desc;
        } else {
            self.views.active_spec.sort_by = Some(column.to_owned());
            self.views.active_spec.sort_desc = false;
        }
        self.persist_active_view();
        self.refresh_view_rows();
    }

    /// Commits the inline Table cell edit by saving the frontmatter property via the server.
    pub fn commit_views_cell_edit(&mut self) {
        let Some((path, key, edit)) = self.views.editing_cell.take() else {
            return;
        };
        let value = edit.text.trim().to_owned();
        let value = (!value.is_empty()).then_some(value);
        self.apply_page_property(path, key, value);
    }

    /// Moves a Board card to a different group column by updating its `group_by` property.
    pub fn move_view_card(&mut self, row_idx: usize, target: Option<String>) {
        let Some(row) = self.views.rows.get(row_idx) else {
            return;
        };
        let path = row.path.clone();
        let key = self.views.active_spec.group_by.clone();
        let value = target
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty());
        self.set_view_cell_property(path, key, value);
    }

    /// Sets one page frontmatter cell from the Views workspace (Table edit, Board move or drop).
    ///
    /// Skips the round-trip when the value already matches the row so a drop onto the card's
    /// current column stays a no-op.
    pub fn set_view_cell_property(&mut self, path: PagePath, key: String, value: Option<String>) {
        self.views.dragging_card = None;
        self.views.drag_over_column = None;
        let key = if key.trim().is_empty() {
            "status".to_owned()
        } else {
            key
        };
        let target = value
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty());
        if let Some(row) = self.views.rows.iter().find(|row| row.path == path) {
            let current = row
                .properties
                .get(&key)
                .or_else(|| {
                    row.properties
                        .iter()
                        .find(|(existing, _)| existing.eq_ignore_ascii_case(&key))
                        .map(|(_, value)| value)
                })
                .map(|raw| raw.trim().to_owned())
                .filter(|raw| !raw.is_empty());
            let same = match (&current, &target) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => false,
            };
            if same {
                return;
            }
        }
        self.apply_page_property(path, key, target);
    }

    /// Saves one frontmatter property through the server and refreshes view rows.
    pub fn apply_page_property(&mut self, path: PagePath, key: String, value: Option<String>) {
        if let Some(row) = self.views.rows.iter_mut().find(|row| row.path == path) {
            match &value {
                Some(new_value) if !new_value.is_empty() => {
                    row.properties.insert(key.clone(), new_value.clone());
                }
                _ => {
                    row.properties.remove(&key);
                }
            }
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .set_page_property(&path, &key, value.as_deref())
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppMsg::ViewPropertySaved(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Fetches the current Trash list from the server.
    pub fn refresh_trash(&self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.list_trash().await {
                Ok(items) => {
                    let _ = tx.send(AppMsg::TrashLoaded(items));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::TrashError(format!("trash refresh failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Restores one Trash item, optionally choosing a ` (restored)` name on collision.
    pub fn restore_trash_item(&mut self, id: &str, rename_on_conflict: bool) {
        self.trash.error = None;
        if !rename_on_conflict {
            self.trash.conflict = None;
        }
        self.trash.busy_id = Some(id.to_owned());
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let id_owned = id.to_owned();
        self.rt.spawn(async move {
            match client
                .restore_trash_item(&id_owned, None, rename_on_conflict)
                .await
            {
                Ok(outcome) => {
                    let _ = tx.send(AppMsg::TrashRestored(outcome));
                }
                Err(e) if trash_restore_conflict(&e) => {
                    let _ = tx.send(AppMsg::TrashRestoreConflict {
                        id: id_owned,
                        message: e.to_string(),
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::TrashError(format!("restore failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens the explicit confirmation modal for permanently deleting one Trash item.
    pub fn request_delete_trash_confirm(&mut self, id: &str, title: &str) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.trash.confirm_error = None;
        self.trash.confirm_busy = false;
        self.trash.pending_confirm = Some(TrashConfirm::DeleteItem {
            id: id.to_owned(),
            title: title.to_owned(),
        });
    }

    /// Opens the explicit confirmation modal for permanently emptying Trash.
    pub fn request_empty_trash_confirm(&mut self) {
        if self.trash.items.is_empty() {
            return;
        }
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.trash.confirm_error = None;
        self.trash.confirm_busy = false;
        self.trash.pending_confirm = Some(TrashConfirm::Empty {
            count: self.trash.items.len(),
        });
    }

    /// Dismisses the Trash confirmation modal.
    pub fn cancel_trash_confirm(&mut self) {
        if self.trash.confirm_busy {
            return;
        }
        self.trash.pending_confirm = None;
        self.trash.confirm_error = None;
    }

    /// Confirms the pending permanent-delete action in the Trash modal.
    pub fn confirm_trash_action(&mut self) {
        let Some(confirm) = self.trash.pending_confirm.clone() else {
            return;
        };
        if self.trash.confirm_busy {
            return;
        }
        self.trash.confirm_busy = true;
        self.trash.confirm_error = None;
        match confirm {
            TrashConfirm::DeleteItem { id, .. } => self.spawn_delete_trash_item(id),
            TrashConfirm::Empty { .. } => self.spawn_empty_trash(),
        }
    }

    fn spawn_delete_trash_item(&mut self, id: String) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.delete_trash_item(&id).await {
                Ok(()) => {
                    let _ = tx.send(AppMsg::TrashDeleted(id));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::TrashError(format!("permanent delete failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    fn spawn_empty_trash(&mut self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.empty_trash().await {
                Ok(deleted) => {
                    let _ = tx.send(AppMsg::TrashEmptied(deleted));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::TrashError(format!("empty trash failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens the Activity & Version History modal on `tab`.
    pub fn open_history_modal(&mut self, tab: HistoryModalTab) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.capture_modal = None;
        self.settings_modal = None;
        self.calendar.modal_open = false;
        self.history_modal = Some(Box::new(HistoryModalState::new(tab)));
        self.refresh_history_data(true);
    }

    /// Closes the Activity & Version History modal.
    pub fn close_history_modal(&mut self) {
        self.history_modal = None;
    }

    /// Switches the History modal tab, fetching Page history on demand.
    pub fn switch_history_tab(&mut self, tab: HistoryModalTab) {
        let mut fetch_path = None;
        if let Some(modal) = self.history_modal.as_mut() {
            if modal.active_tab == tab {
                return;
            }
            modal.active_tab = tab;
            modal.error = None;
            if tab == HistoryModalTab::PageHistory && modal.snapshots.is_empty() {
                modal.loading = true;
                fetch_path = self.doc.as_ref().map(|doc| doc.path.clone());
            }
        }
        if let Some(path) = fetch_path {
            self.spawn_page_history_fetch(path);
        }
    }

    /// Selects a snapshot and fetches its diff from the server.
    pub fn select_history_snapshot(&mut self, snapshot_id: &str) {
        let Some(path) = self.doc.as_ref().map(|doc| doc.path.clone()) else {
            return;
        };
        let Some(modal) = self.history_modal.as_mut() else {
            return;
        };
        if modal.selected_snapshot.as_deref() == Some(snapshot_id) && modal.diff.is_some() {
            return;
        }
        modal.selected_snapshot = Some(snapshot_id.to_owned());
        modal.diff = None;
        modal.error = None;
        modal.status = None;
        modal.loading = true;
        self.spawn_page_diff_fetch(path, snapshot_id.to_owned());
    }

    /// Restores the snapshot currently selected in the Page History tab.
    pub fn restore_history_snapshot(&mut self) {
        let Some(snapshot_id) = self
            .history_modal
            .as_ref()
            .and_then(|modal| modal.selected_snapshot.clone())
        else {
            return;
        };
        if self
            .history_modal
            .as_ref()
            .is_some_and(|modal| modal.restoring)
        {
            return;
        }
        let Some(path) = self.doc.as_ref().map(|doc| doc.path.clone()) else {
            return;
        };
        if let Some(modal) = self.history_modal.as_mut() {
            modal.restoring = true;
            modal.error = None;
            modal.status = None;
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .restore_page_snapshot(&path, &snapshot_id)
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(AppMsg::PageSnapshotRestored {
                path,
                snapshot_id,
                result,
            });
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    /// Closes the History modal and opens the Page (or Spreadsheet) named by an activity row.
    pub fn open_history_target(&mut self, target: &str) {
        self.history_modal = None;
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.ends_with(".sheet")
            && let Ok(path) = SpreadsheetPath::new(trimmed)
        {
            self.open_spreadsheet(path);
            return;
        }
        self.open_page(trimmed);
    }

    fn refresh_history_data(&mut self, reset_selection: bool) {
        if let Some(modal) = self.history_modal.as_mut() {
            modal.loading = true;
            if reset_selection {
                modal.selected_snapshot = None;
                modal.diff = None;
            }
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .list_activity(Some(100))
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(AppMsg::ActivityLoaded(result));
            if let Some(waker) = waker {
                waker();
            }
        });
        if let Some(path) = self.doc.as_ref().map(|doc| doc.path.clone()) {
            self.spawn_page_history_fetch(path);
        }
    }

    fn spawn_page_history_fetch(&self, path: PagePath) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .list_page_history(&path)
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(AppMsg::PageHistoryLoaded { path, result });
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    fn spawn_page_diff_fetch(&self, path: PagePath, snapshot_id: String) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .diff_page_snapshot(&path, &snapshot_id)
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(AppMsg::PageHistoryDiffLoaded {
                path,
                snapshot_id,
                result,
            });
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    /// Opens the Calendar Settings modal.
    pub fn open_calendar_modal(&mut self) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.capture_modal = None;
        self.settings_modal = None;
        self.import_md_modal = None;
        self.calendar.events_folder_edit = TextEdit::new(&self.calendar.preferences.events_folder);
        self.calendar.modal_open = true;
        self.refresh_calendar();
    }

    /// Opens the Clip Web Page modal (`Cmd+Shift+U`).
    pub fn open_clip_modal(&mut self) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.import_md_modal = None;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.settings_modal = None;
        self.clip_modal = Some(Box::new(ClipModalState::new()));
    }

    /// Closes the Clip Web Page modal.
    pub fn close_clip_modal(&mut self) {
        self.clip_modal = None;
    }

    /// Opens the Import Markdown / Obsidian Folder modal.
    pub fn open_import_md_modal(&mut self) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.settings_modal = None;
        self.history_modal = None;
        self.import_md_modal = Some(Box::new(ImportMdModalState::new()));
    }

    /// Closes the Import Markdown / Obsidian Folder modal.
    pub fn close_import_md_modal(&mut self) {
        self.import_md_modal = None;
    }

    fn import_md_options(&self) -> Result<(String, rain_core::MarkdownImportOptions), String> {
        let Some(modal) = self.import_md_modal.as_ref() else {
            return Err("Import modal is not open".to_owned());
        };
        let source = modal.source_input.text.trim().to_owned();
        if source.is_empty() {
            return Err("Choose a source folder to import".to_owned());
        }
        let dest_raw = modal
            .dest_folder_input
            .text
            .trim()
            .trim_matches('/')
            .to_owned();
        let dest_folder = if dest_raw.is_empty() {
            None
        } else {
            FolderPath::new(&dest_raw).map_err(|err| format!("Destination folder: {err}"))?;
            Some(dest_raw)
        };
        Ok((
            source,
            rain_core::MarkdownImportOptions {
                dest_folder,
                on_conflict: modal.on_conflict,
            },
        ))
    }

    /// Previews the pending Markdown folder import asynchronously without writing to the vault.
    pub fn preview_markdown_import(&mut self) {
        let Some(modal) = self.import_md_modal.as_ref() else {
            return;
        };
        if modal.busy {
            return;
        }
        let (source, options) = match self.import_md_options() {
            Ok(value) => value,
            Err(message) => {
                if let Some(modal) = self.import_md_modal.as_mut() {
                    modal.error = Some(message);
                    modal.plan = None;
                }
                return;
            }
        };
        if let Some(modal) = self.import_md_modal.as_mut() {
            modal.busy = true;
            modal.error = None;
            modal.plan = None;
            modal.result = None;
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .plan_markdown_import(&source, &options)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::MarkdownImportPlanned(result));
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    /// Runs the pending Markdown folder import asynchronously and refreshes vault lists.
    pub fn run_markdown_import(&mut self) {
        let Some(modal) = self.import_md_modal.as_ref() else {
            return;
        };
        if modal.busy {
            return;
        }
        let (source, options) = match self.import_md_options() {
            Ok(value) => value,
            Err(message) => {
                if let Some(modal) = self.import_md_modal.as_mut() {
                    modal.error = Some(message);
                    modal.result = None;
                }
                return;
            }
        };
        if let Some(modal) = self.import_md_modal.as_mut() {
            modal.busy = true;
            modal.error = None;
            modal.plan = None;
            modal.result = None;
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .execute_markdown_import(&source, &options)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::MarkdownImportFinished(result));
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    /// Validates and submits the Clip Web Page modal, optionally using supplied HTML.
    pub fn submit_clip_modal(&mut self, html_override: Option<String>) {
        let Some(modal) = self.clip_modal.as_ref() else {
            return;
        };
        if modal.clipping {
            return;
        }
        let url = modal.url_input.text.trim().to_owned();
        if url.is_empty() {
            if let Some(modal) = self.clip_modal.as_mut() {
                modal.error = Some("Enter a URL to clip".to_owned());
            }
            return;
        }
        if let Err(err) = rain_core::validate_clip_url(&url, html_override.is_some()) {
            if let Some(modal) = self.clip_modal.as_mut() {
                modal.error = Some(err);
            }
            return;
        }
        let path_raw = modal.path_input.text.trim().to_owned();
        let path = if path_raw.is_empty() {
            None
        } else {
            match PagePath::normalize_with_extension(&path_raw) {
                Ok(path) => Some(path),
                Err(err) => {
                    if let Some(modal) = self.clip_modal.as_mut() {
                        modal.error = Some(err.to_string());
                    }
                    return;
                }
            }
        };
        let tags: Vec<String> = modal
            .tags_input
            .text
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(modal) = self.clip_modal.as_mut() {
            modal.clipping = true;
            modal.error = None;
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .clip_url(&url, path.as_ref(), &tags, html_override.as_deref())
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::PageClipped(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Refreshes calendar status, preferences, sources, and cached events asynchronously.
    pub fn refresh_calendar(&self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let Ok(bundle) = client.calendar_status().await else {
                return;
            };
            let sources = client.list_calendars().await.unwrap_or_default();
            let events = client
                .list_calendar_events(None, None, false)
                .await
                .map(|b| b.events)
                .unwrap_or_default();
            let _ = tx.send(AppMsg::CalendarLoaded {
                status: bundle.status,
                preferences: bundle.preferences,
                sources,
                events,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Prompts macOS EventKit for calendar access and immediately syncs when granted.
    pub fn request_calendar_access(&mut self) {
        self.calendar.syncing = true;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.request_calendar_access().await {
                Ok(bundle) => {
                    let sources = client.list_calendars().await.unwrap_or_default();
                    let events = client
                        .list_calendar_events(None, None, false)
                        .await
                        .map(|b| b.events)
                        .unwrap_or_default();
                    let _ = tx.send(AppMsg::CalendarLoaded {
                        status: bundle.status,
                        preferences: bundle.preferences,
                        sources,
                        events,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("calendar access failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Triggers an immediate sync against the server's calendar provider.
    pub fn sync_calendar(&mut self) {
        self.calendar.syncing = true;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.sync_calendar().await {
                Ok(bundle) => {
                    let sources = client.list_calendars().await.unwrap_or_default();
                    let events = client
                        .list_calendar_events(None, None, false)
                        .await
                        .map(|b| b.events)
                        .unwrap_or_default();
                    let _ = tx.send(AppMsg::CalendarLoaded {
                        status: bundle.status,
                        preferences: bundle.preferences,
                        sources,
                        events,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("calendar sync failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Toggles visibility of a single calendar source and persists preferences to the server.
    pub fn toggle_calendar_enabled(&mut self, calendar_id: &str) {
        let mut next_disabled = self.calendar.preferences.disabled_calendar_ids.clone();
        if !next_disabled.remove(calendar_id) {
            next_disabled.insert(calendar_id.to_owned());
        }
        self.calendar.preferences.disabled_calendar_ids = next_disabled.clone();
        if let Some(src) = self
            .calendar
            .sources
            .iter_mut()
            .find(|s| s.id == calendar_id)
        {
            src.enabled = !next_disabled.contains(calendar_id);
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .update_calendar_preferences(None, Some(&next_disabled), None)
                .await
            {
                Ok(bundle) => {
                    let sources = client.list_calendars().await.unwrap_or_default();
                    let events = client
                        .list_calendar_events(None, None, false)
                        .await
                        .map(|b| b.events)
                        .unwrap_or_default();
                    let _ = tx.send(AppMsg::CalendarLoaded {
                        status: bundle.status,
                        preferences: bundle.preferences,
                        sources,
                        events,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("calendar pref failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Persists the configured events folder to `.rain/calendar.json` via the server.
    pub fn save_events_folder(&mut self) {
        let folder = self
            .calendar
            .events_folder_edit
            .text
            .trim()
            .trim_matches('/')
            .to_owned();
        self.calendar.preferences.events_folder = folder.clone();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .update_calendar_preferences(None, None, Some(&folder))
                .await
            {
                Ok(bundle) => {
                    let sources = client.list_calendars().await.unwrap_or_default();
                    let events = client
                        .list_calendar_events(None, None, false)
                        .await
                        .map(|b| b.events)
                        .unwrap_or_default();
                    let _ = tx.send(AppMsg::CalendarLoaded {
                        status: bundle.status,
                        preferences: bundle.preferences,
                        sources,
                        events,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("save events folder failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens an existing event note or idempotently creates one for `event_uid`.
    pub fn open_or_create_event_note(&mut self, event_uid: &str) {
        self.flush_save_if_dirty();
        let uid = event_uid.to_owned();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.create_event_note(&uid).await {
                Ok(page) => {
                    let _ = tx.send(AppMsg::EventNoteOpened(page));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("event note failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens or creates the Daily Note for `date` (or today) through the thin client.
    pub fn open_daily_note(&mut self, date: Option<NaiveDate>) {
        self.flush_save_if_dirty();
        self.page_request += 1;
        let request = self.page_request;
        let date = date.map(|d| d.format("%Y-%m-%d").to_string());
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.open_or_create_daily_note(date.as_deref()).await {
                Ok(resp) => {
                    let _ = tx.send(AppMsg::DailyNoteOpened {
                        request,
                        page: resp.page,
                        created: resp.created,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("daily note failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Queues Quick Capture to open on the first poll when launched with `--capture`.
    pub fn queue_startup_capture(&mut self) {
        self.pending_startup_capture = true;
    }

    /// Opens the Quick Capture modal with an empty note.
    pub fn open_capture_modal(&mut self) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.settings_modal = None;
        self.history_modal = None;
        self.capture_modal = Some(Box::new(CaptureModalState::default()));
    }

    /// Opens Quick Capture pre-filled from a `rain://capture?...` deep link.
    pub fn open_capture_prefilled(
        &mut self,
        text: Option<String>,
        target: Option<String>,
        todo: bool,
        tags: Vec<String>,
    ) {
        self.open_capture_modal();
        let mut modal = CaptureModalState::with_target(target.as_deref());
        if let Some(text) = text {
            modal.text_input.replace_text(text);
        }
        modal.is_todo = todo;
        if !tags.is_empty() {
            let joined = tags
                .iter()
                .map(|tag| format!("#{tag}"))
                .collect::<Vec<_>>()
                .join(" ");
            modal.tags_input.replace_text(joined);
        }
        self.capture_modal = Some(Box::new(modal));
    }

    /// Closes the Quick Capture modal.
    pub fn close_capture_modal(&mut self) {
        self.capture_modal = None;
    }

    /// Validates and asynchronously appends the captured note or todo to its destination.
    pub fn submit_capture_modal(&mut self) {
        let Some(modal) = self.capture_modal.as_ref() else {
            return;
        };
        if modal.saving {
            return;
        }
        let raw_text = modal.text_input.text.trim().to_owned();
        let raw_tags = modal.tags_input.text.clone();
        let is_todo = modal.is_todo;
        let destination = modal.destination;
        let custom_raw = modal.custom_path.text.clone();

        if raw_text.is_empty() {
            if let Some(modal) = self.capture_modal.as_mut() {
                modal.error = Some("Write a note or todo first".to_owned());
            }
            return;
        }
        let tags = match parse_capture_query_tags(&raw_tags) {
            Ok(tags) => tags,
            Err(err) => {
                if let Some(modal) = self.capture_modal.as_mut() {
                    modal.error = Some(err);
                }
                return;
            }
        };
        let custom_path = match destination {
            CaptureDestination::CustomPage => {
                let raw = custom_raw.trim();
                if raw.is_empty() {
                    if let Some(modal) = self.capture_modal.as_mut() {
                        modal.error = Some("Enter a page path or name".to_owned());
                    }
                    return;
                }
                match PagePath::normalize_with_extension(raw) {
                    Ok(path) => Some(path),
                    Err(e) => {
                        if let Some(modal) = self.capture_modal.as_mut() {
                            modal.error = Some(e.to_string());
                        }
                        return;
                    }
                }
            }
            CaptureDestination::Today | CaptureDestination::Inbox => None,
        };
        let inbox_path = match destination {
            CaptureDestination::Inbox => match self.settings.inbox_page_path() {
                Ok(path) => Some(path),
                Err(e) => {
                    if let Some(modal) = self.capture_modal.as_mut() {
                        modal.error = Some(e.to_string());
                    }
                    return;
                }
            },
            CaptureDestination::Today | CaptureDestination::CustomPage => None,
        };
        let blocks = build_capture_blocks(&raw_text, is_todo, &tags);
        if blocks.is_empty() {
            if let Some(modal) = self.capture_modal.as_mut() {
                modal.error = Some("Write a note or todo first".to_owned());
            }
            return;
        }
        if let Some(modal) = self.capture_modal.as_mut() {
            modal.saving = true;
            modal.error = None;
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result =
                append_captured_blocks(&client, destination, inbox_path, custom_path, &blocks)
                    .await;
            let _ = tx.send(AppMsg::QuickCaptured(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens the New Page from Template modal and refreshes available templates.
    pub fn open_template_modal(&mut self) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.import_md_modal = None;
        self.folder_modal = None;
        self.move_modal = None;
        self.delete_modal = None;
        self.capture_modal = None;
        self.calendar.modal_open = false;
        self.settings_modal = None;
        self.template_modal = Some(Box::new(TemplateModalState::new(&self.templates)));
        self.refresh_templates();
    }

    /// Fetches available templates and preferences from the server.
    pub fn refresh_templates(&mut self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.list_templates().await {
                Ok(bundle) => {
                    let _ = tx.send(AppMsg::TemplatesLoaded {
                        templates: bundle.templates,
                        preferences: bundle.preferences,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::TemplatesLoadFailed(e.to_string()));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Selects a template in the modal and fills the default destination name.
    pub fn select_template(&mut self, index: usize) {
        let Some(template) = self.templates.get(index).cloned() else {
            return;
        };
        if let Some(modal) = self.template_modal.as_mut() {
            modal.selected = index;
            modal
                .dest
                .replace_text(template_modal::default_template_dest(&template));
            modal.error = None;
        }
    }

    /// Creates a page from a template on the server, then opens it.
    pub fn create_page_from_template(
        &mut self,
        dest: PagePath,
        template: PagePath,
        title: Option<String>,
    ) {
        self.flush_save_if_dirty();
        self.template_modal = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .create_page_from_template(&dest, &template, title.as_deref())
                .await
            {
                Ok(page) => {
                    let _ = tx.send(AppMsg::TemplateApplied(page));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("create from template failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Creates the starter Meeting Note template inside the configured templates folder.
    pub fn create_starter_template(&mut self) {
        let folder = self
            .template_preferences
            .folder
            .trim()
            .trim_matches('/')
            .to_owned();
        let folder_name = if folder.is_empty() {
            "Templates".to_owned()
        } else {
            folder
        };
        let Ok(template_path) = PagePath::new(format!("{folder_name}/Meeting Note.md")) else {
            if let Some(modal) = self.template_modal.as_mut() {
                modal.error = Some("Invalid templates folder".to_owned());
            }
            return;
        };
        if let Some(modal) = self.template_modal.as_mut() {
            modal.loading = true;
            modal.error = None;
        }
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(folder_path) = FolderPath::new(&folder_name) {
                let _ = client.create_folder(&folder_path, None, None).await;
            }
            let body = template_modal::STARTER_TEMPLATE_BODY;
            match client
                .create_page(&template_path, Some("Meeting Note"), Some(body))
                .await
            {
                Ok(page) => {
                    let _ = tx.send(AppMsg::StarterTemplateCreated(page));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::TemplatesLoadFailed(format!(
                        "create starter template failed: {e}"
                    )));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens macOS System Settings directly to the Calendars privacy pane.
    pub fn open_calendar_privacy_settings(&self) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Calendars")
                .spawn();
        }
    }

    /// Fetches cross-page todos matching the active filter and tag.
    pub fn refresh_todos(&self) {
        let filter = self.todos.filter;
        let tag = self.todos_tag_filter.clone();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(items) = client.list_todos_by_tag(filter, None, tag.as_deref()).await {
                let _ = tx.send(AppMsg::TodosLoaded(items));
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Quick-captures a new todo into Inbox from the Aggregated Todos view.
    pub fn quick_add_todo(&mut self) {
        let text = self.todos.quick_add.text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.todos.quick_add.clear();
        let inbox = self.settings.inbox_page_path().ok();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.add_todo(&text, inbox.as_ref()).await {
                Ok(res) => {
                    let _ = tx.send(AppMsg::TodoMutated(res.page));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("add todo failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Toggles a todo directly from the Aggregated Todos view.
    pub fn toggle_aggregated_todo(&mut self, page: PagePath, block_index: usize, checked: bool) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client
                .toggle_todo(&page, block_index, Some(checked), None)
                .await
            {
                Ok(updated) => {
                    let _ = tx.send(AppMsg::TodoMutated(updated));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Notice(format!("toggle todo failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens a page and focuses a specific block index once loaded.
    pub fn open_page_at_block(&mut self, target: &str, block_index: usize) {
        self.pending_focus_block = Some(block_index);
        self.open_page(target);
    }

    /// Toggles the collapsible right-hand Backlinks panel (`Cmd+Shift+B`).
    pub fn toggle_backlinks(&mut self) {
        let next = !self.backlinks_open;
        self.set_backlinks_open(next);
        if next {
            self.refresh_backlinks();
        }
    }

    /// Opens the right-hand inspector directly on the Page Outline tab.
    pub fn open_outline_panel(&mut self) {
        self.set_backlinks_open(true);
        self.right_panel_tab = RightPanelTab::Outline;
    }

    /// Fetches incoming backlinks and outgoing links for the active Page or Spreadsheet.
    pub fn refresh_backlinks(&self) {
        let item = match self.active_view {
            ActiveView::Editor => self
                .doc
                .as_ref()
                .map(|d| VaultItemPath::Page(d.path.clone())),
            ActiveView::Spreadsheet => self
                .spreadsheet
                .path
                .clone()
                .map(VaultItemPath::Spreadsheet),
            _ => None,
        };
        let Some(item) = item else {
            return;
        };
        let target = item.clone();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(bundle) = client.backlinks(target.as_str()).await {
                let _ = tx.send(AppMsg::BacklinksLoaded { item, bundle });
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Queues a `rain://` link from the command line to be handled on the first poll.
    pub fn queue_startup_deep_link(&mut self, raw_url: &str) {
        let trimmed = raw_url.trim();
        if !trimmed.is_empty() {
            self.pending_startup_deep_link = Some(trimmed.to_owned());
        }
    }

    /// Handles an incoming `rain://` deep link. Pairing never claims a code or switches
    /// servers without the person explicitly confirming in the Connect Device modal.
    pub fn handle_deep_link(&mut self, raw_url: &str, _tx: &mut Tx) -> bool {
        match parse_deep_link(raw_url) {
            Err(reason) => {
                self.status_notice = Some(format!("invalid rain:// link: {reason}"));
                false
            }
            Ok(RainDeepLink::Page(path)) => {
                self.status_notice = None;
                self.close_overlays();
                self.open_page(path.as_str());
                true
            }
            Ok(RainDeepLink::Spreadsheet(path)) => {
                self.close_overlays();
                self.open_spreadsheet(path);
                true
            }
            Ok(RainDeepLink::Daily { date }) => {
                self.status_notice = None;
                self.close_overlays();
                self.open_daily_note(date);
                true
            }
            Ok(RainDeepLink::Capture {
                text,
                target,
                todo,
                tags,
            }) => {
                self.status_notice = None;
                self.close_overlays();
                self.open_capture_prefilled(text, target, todo, tags);
                true
            }
            Ok(RainDeepLink::Pair {
                raw_uri,
                server_url,
                ..
            }) => {
                self.status_notice = None;
                self.close_overlays();
                self.open_pair_modal();
                self.pair_modal.connect_tab = true;
                self.pair_modal.remote_uri_input.replace_text(&raw_uri);
                self.pair_modal.status_msg = Some(format!(
                    "Confirm pairing with {server_url} before connecting."
                ));
                true
            }
        }
    }

    /// Returns the active vault directory path (embedded server, settings fallback, or default).
    #[must_use]
    pub fn current_vault_path(&self) -> PathBuf {
        self.connection
            .embedded_server
            .as_ref()
            .map(|handle| handle.vault_path().clone())
            .or_else(|| self.settings.vault_path.clone())
            .unwrap_or_else(|| resolve_vault_path_from_env(None))
    }

    /// Opens the unified Settings modal (`Cmd+,`) on the Vault tab.
    pub fn open_settings_modal(&mut self) {
        self.open_settings_modal_tab(SettingsTab::Vault);
    }

    /// Opens the unified Settings modal on a specific tab and refreshes preferences.
    pub fn open_settings_modal_tab(&mut self, tab: SettingsTab) {
        self.palette_open = false;
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.import_md_modal = None;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.capture_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.sidebar_menu = None;
        let vault_path = self.current_vault_path();
        let mut state = SettingsModalState::new(
            &vault_path,
            &self.settings,
            &self.calendar.preferences,
            &self.template_preferences,
        );
        state.active_tab = tab;
        self.settings_modal = Some(Box::new(state));
        self.load_settings_preferences();
        self.refresh_git_status();
    }

    /// Closes the Settings modal.
    pub fn close_settings_modal(&mut self) {
        self.settings_modal = None;
    }

    fn load_settings_preferences(&mut self) {
        let Some(modal) = self.settings_modal.as_mut() else {
            return;
        };
        modal.prefs_generation = modal.prefs_generation.wrapping_add(1);
        let generation = modal.prefs_generation;
        modal.loading_prefs = true;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let mut error = None;
            let daily_folder = match client.daily_preferences().await {
                Ok(prefs) => Some(prefs.folder),
                Err(err) => {
                    error.get_or_insert_with(|| format!("daily preferences: {err}"));
                    None
                }
            };
            let calendar_folder = match client.calendar_status().await {
                Ok(bundle) => Some(bundle.preferences.events_folder),
                Err(err) => {
                    error.get_or_insert_with(|| format!("calendar preferences: {err}"));
                    None
                }
            };
            let templates = match client.list_templates().await {
                Ok(bundle) => Some(bundle.preferences),
                Err(err) => {
                    error.get_or_insert_with(|| format!("template preferences: {err}"));
                    None
                }
            };
            let (templates_folder, daily_template, event_template) = match templates {
                Some(prefs) => (
                    Some(prefs.folder),
                    prefs.daily_template,
                    prefs.event_template,
                ),
                None => (None, None, None),
            };
            let _ = tx.send(AppMsg::SettingsPrefsLoaded {
                generation,
                daily_folder,
                calendar_folder,
                templates_folder,
                daily_template,
                event_template,
                error,
            });
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Refreshes Vault Git backup status from the active server in the background.
    pub fn refresh_git_status(&mut self) {
        let Some(modal) = self.settings_modal.as_mut() else {
            return;
        };
        modal.git.busy = true;
        modal.git.error = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.git_status().await.map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::GitStatusLoaded(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Initializes a Git repository, ignore rules, and local author for the Vault.
    pub fn init_vault_git(&mut self) {
        let Some(modal) = self.settings_modal.as_mut() else {
            return;
        };
        modal.git.busy = true;
        modal.git.error = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.git_init().await.map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::GitStatusLoaded(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Commits the current Vault state as a snapshot using the optional message field.
    pub fn commit_vault_snapshot(&mut self) {
        let Some(modal) = self.settings_modal.as_mut() else {
            return;
        };
        let message = {
            let trimmed = modal.git.commit_msg.text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        modal.git.busy = true;
        modal.git.error = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client
                .git_commit(message.as_deref())
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::GitCommitted(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Snapshots, pulls, and pushes the Vault Git repository through the active server.
    pub fn sync_vault_git(&mut self) {
        let Some(modal) = self.settings_modal.as_mut() else {
            return;
        };
        modal.git.busy = true;
        modal.git.error = None;
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let result = client.git_sync().await.map_err(|err| err.to_string());
            let _ = tx.send(AppMsg::GitSynced(result));
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Sets an inline error on the Settings modal, if open.
    pub fn set_settings_error(&mut self, message: String) {
        if let Some(modal) = self.settings_modal.as_mut() {
            modal.error_msg = Some(message);
            modal.status_msg = None;
        }
    }

    /// Attempts to switch to the vault path typed into the Settings Vault tab.
    pub fn submit_vault_path_input(&mut self) {
        let raw = self
            .settings_modal
            .as_ref()
            .map(|modal| modal.vault_path_input.text.trim().to_owned())
            .unwrap_or_default();
        if raw.is_empty() {
            self.set_settings_error("Enter a vault folder path".to_owned());
            return;
        }
        let target = expand_tilde_path(&raw);
        let _ = self.switch_vault(target);
    }

    /// Switches to a local vault directory, creating it if necessary.
    ///
    /// Only fast in-memory checks run here; path validation, dirty-page flush, server
    /// shutdown/startup, and settings persistence run on the Tokio runtime and report back
    /// through [`AppMsg::VaultSwitched`] / [`AppMsg::VaultSwitchFailed`].
    pub fn switch_vault(&mut self, target_path: PathBuf) -> Result<(), String> {
        if target_path.as_os_str().is_empty() {
            let err = "Vault folder path cannot be empty".to_owned();
            self.set_settings_error(err.clone());
            return Err(err);
        }
        if self.has_unsaved_sheet_edits() {
            let err = "Save Spreadsheet edits before switching vaults".to_owned();
            self.set_settings_error(err.clone());
            return Err(err);
        }
        if self.vault_switch_in_flight {
            let err = "A vault switch is already in progress".to_owned();
            self.set_settings_error(err.clone());
            return Err(err);
        }

        // Persist the active page before tearing down the old server so no edits are lost.
        let dirty_page = self.doc.as_ref().and_then(|doc| {
            (doc.dirty || doc.save_in_flight).then(|| DirtyPageSnapshot {
                path: doc.path.clone(),
                expected_rev: if doc.save_in_flight {
                    None
                } else {
                    Some(doc.rev)
                },
                frontmatter: doc.build_frontmatter(),
                blocks: doc.to_core_blocks(),
            })
        });
        let old_vault = self.current_vault_path();
        let old_client = self.client.clone();
        let old_server = self.connection.embedded_server.take();
        if let Some(task) = self.ws_task.take() {
            task.abort();
        }
        let settings = self.settings.clone();
        let settings_path = self.settings_path.clone();
        let persistence_flush = self.persistence.flush_receiver();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();

        self.vault_switch_in_flight = true;
        if let Some(modal) = self.settings_modal.as_mut() {
            modal.switching_vault = true;
            modal.error_msg = None;
            modal.status_msg = None;
        }

        self.rt.spawn(async move {
            let fail = |error: String, restored_server: Option<ServerHandle>| {
                let _ = tx.send(AppMsg::VaultSwitchFailed {
                    error,
                    restored_server: restored_server.map(Box::new),
                });
                if let Some(ref w) = waker {
                    w();
                }
            };
            let mut restored_server = old_server;

            let path_check = target_path.clone();
            let validated = tokio::task::spawn_blocking(move || {
                if path_check.exists() && !path_check.is_dir() {
                    return Err(format!("{} is not a folder", path_check.display()));
                }
                fs::create_dir_all(&path_check).map_err(|err| {
                    format!(
                        "Could not create vault folder {}: {err}",
                        path_check.display()
                    )
                })
            })
            .await;
            match validated {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    fail(error, restored_server);
                    return;
                }
                Err(err) => {
                    fail(
                        format!("Could not prepare vault folder: {err}"),
                        restored_server,
                    );
                    return;
                }
            }

            if let Some(dirty) = dirty_page {
                let saved = old_client
                    .update_page_blocks(
                        &dirty.path,
                        &dirty.frontmatter,
                        &dirty.blocks,
                        dirty.expected_rev,
                    )
                    .await;
                if let Err(err) = saved {
                    fail(
                        format!(
                            "Could not save {} before switching vaults: {err}",
                            dirty.path.as_str()
                        ),
                        restored_server,
                    );
                    return;
                }
            }

            if let Some(server) = restored_server.take() {
                server.shutdown().await;
            }

            let mut cfg = ServerConfig::new(target_path.clone());
            cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
            cfg.seed_if_empty = true;
            cfg.enable_watcher = true;
            cfg.enable_calendar = true;
            let server_handle = match RainServer::start(cfg).await {
                Ok(handle) => handle,
                Err(err) => {
                    fail(
                        format!("Could not open vault {}: {err}", target_path.display()),
                        None,
                    );
                    return;
                }
            };
            let url = server_handle.base_url().to_owned();
            let client = RainClient::new(&url, server_handle.local_token());

            if tokio::task::spawn_blocking(move || {
                let _ = persistence_flush.recv();
            })
            .await
            .is_err()
            {
                let _ = server_handle.shutdown().await;
                fail("Could not flush pending settings".to_owned(), None);
                return;
            }

            let mut settings = settings;
            settings.vault_path = Some(target_path.clone());
            settings.connection_mode = ConnectionMode::Local;
            settings.last_open_page = None;
            settings.record_recent_vault(old_vault);
            settings.record_recent_vault(target_path.clone());
            let save_settings = settings.clone();
            let save_path = settings_path.clone();
            let save_result =
                tokio::task::spawn_blocking(move || AppSettings::save(&save_settings, &save_path))
                    .await;
            match save_result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let _ = server_handle.shutdown().await;
                    fail(format!("Could not save settings: {err}"), None);
                    return;
                }
                Err(err) => {
                    let _ = server_handle.shutdown().await;
                    fail(format!("Could not save settings: {err}"), None);
                    return;
                }
            }

            let _ = tx.send(AppMsg::VaultSwitched {
                target_path,
                server_handle: Box::new(server_handle),
                client: Box::new(client),
                url,
                settings: Box::new(settings),
            });
            if let Some(ref w) = waker {
                w();
            }
        });
        Ok(())
    }

    fn apply_vault_switched(
        &mut self,
        target_path: PathBuf,
        server_handle: ServerHandle,
        client: RainClient,
        url: String,
        settings: AppSettings,
    ) {
        let (new_tx, new_rx) = mpsc::channel();
        self.msg_tx = new_tx;
        self.msg_rx = new_rx;
        self.client = client;
        self.connection = ConnectionInfo {
            mode: ConnectionMode::Local,
            server_url: url,
            ws_connected: false,
            embedded_server: Some(server_handle),
        };
        self.settings = settings;

        self.pages.clear();
        self.spreadsheets.clear();
        self.folders.clear();
        self.tags.clear();
        self.tag_filtered_pages.clear();
        *self.active_tag_filter = None;
        self.todos_tag_filter = None;
        self.doc = None;
        self.workspace_tabs.clear();
        self.clear_split_pane();
        *self.spreadsheet = SpreadsheetState::default();
        *self.find = FindReplaceState::default();
        self.code_lang_picker = None;
        self.link_popover = None;
        self.loaded_images.clear();
        self.pending_sheet_target = None;
        self.pending_focus_block = None;
        self.renaming_item = None;
        *self.palette = PaletteState::default();
        self.palette_open = false;
        *self.pair_modal = PairModalState::default();
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.import_md_modal = None;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.capture_modal = None;
        self.delete_modal = None;
        self.quit_confirm = None;
        self.pending_leave = None;
        self.persistence_flush = None;
        *self.calendar = CalendarAppState::default();
        *self.home = HomeViewState::default();
        *self.todos = TodosViewState::default();
        *self.views = DatabaseViewState::default();
        self.views_rows_request = 0;
        self.templates.clear();
        self.template_preferences = TemplatePreferences::default();
        *self.trash = TrashViewState::default();
        *self.graph = GraphViewState::default();
        self.backlinks = BacklinksState::default();
        self.reset_file_transfer_for_switch();
        self.status_notice = None;
        self.copied_code_block = None;
        self.nav_history = NavHistory::default();
        self.nav_history.push(NavLocation::Home);
        self.nav_suppress_record = false;
        self.active_view = ActiveView::Home;
        self.page_request = 0;
        self.pages_list_next_request = 0;
        self.pages_list_applied_request = 0;
        self.pages_mutation_epoch = 0;
        self.spreadsheets_list_next_request = 0;
        self.spreadsheets_list_applied_request = 0;
        self.spreadsheets_mutation_epoch = 0;
        self.folders_list_next_request = 0;
        self.folders_list_applied_request = 0;
        self.vault_switch_in_flight = false;

        if let Some(modal) = self.settings_modal.as_mut() {
            modal.switching_vault = false;
            modal.error_msg = None;
            modal.status_msg = Some(format!("Switched to {}", target_path.display()));
            modal
                .vault_path_input
                .replace_text(target_path.to_string_lossy().into_owned());
        }

        self.start_ws_forwarder();
        self.refresh_all();
        self.load_settings_preferences();
    }

    fn apply_vault_switch_failed(&mut self, error: String, restored_server: Option<ServerHandle>) {
        if let Some(server) = restored_server {
            self.connection.embedded_server = Some(server);
        }
        self.vault_switch_in_flight = false;
        if let Some(modal) = self.settings_modal.as_mut() {
            modal.switching_vault = false;
            modal.error_msg = Some(error);
            modal.status_msg = None;
        }
        self.start_ws_forwarder();
    }

    /// Returns from a remote server to a local embedded vault.
    pub fn switch_to_local_vault(&mut self) {
        let target = self
            .settings
            .vault_path
            .clone()
            .or_else(|| self.settings.recent_vaults.first().cloned())
            .unwrap_or_else(|| resolve_vault_path_from_env(None));
        let _ = self.switch_vault(target);
    }

    /// Refreshes every vault-scoped list and summary from the active server.
    pub fn refresh_all(&mut self) {
        self.refresh_pages();
        self.refresh_folders();
        self.refresh_spreadsheets();
        self.refresh_tags();
        self.refresh_home_todos();
        self.refresh_calendar();
        self.refresh_templates();
        self.refresh_trash();
        self.refresh_todos();
        if self.backlinks_open {
            self.refresh_backlinks();
        }
    }

    /// Validates and persists the Settings Folders tab to settings and `.rain/*.json`.
    pub fn save_folder_settings(&mut self) {
        let (
            inbox_raw,
            daily_raw,
            calendar_raw,
            templates_raw,
            daily_template_raw,
            event_template_raw,
        ) = {
            let Some(modal) = self.settings_modal.as_ref() else {
                return;
            };
            (
                modal.inbox_input.text.trim().to_owned(),
                modal.daily_folder_input.text.trim().to_owned(),
                modal.calendar_folder_input.text.trim().to_owned(),
                modal.templates_folder_input.text.trim().to_owned(),
                modal.daily_template_input.text.trim().to_owned(),
                modal.event_template_input.text.trim().to_owned(),
            )
        };

        let inbox = if inbox_raw.is_empty() {
            None
        } else {
            match PagePath::normalize_with_extension(&inbox_raw) {
                Ok(path) => Some(path.as_str().to_owned()),
                Err(err) => {
                    self.set_settings_error(format!("Inbox page: {err}"));
                    return;
                }
            }
        };
        let daily_prefs = match (DailyNotesPreferences {
            folder: daily_raw.trim_matches('/').to_owned(),
        })
        .normalized()
        {
            Ok(prefs) => prefs,
            Err(err) => {
                self.set_settings_error(format!("Daily Notes folder: {err}"));
                return;
            }
        };
        let calendar_folder = calendar_raw.trim_matches('/').to_owned();
        if !calendar_folder.is_empty()
            && let Err(err) = FolderPath::new(&calendar_folder)
        {
            self.set_settings_error(format!("Calendar events folder: {err}"));
            return;
        }
        let templates_prefs = match (TemplatePreferences {
            folder: templates_raw.trim_matches('/').to_owned(),
            daily_template: (!daily_template_raw.is_empty()).then_some(daily_template_raw),
            event_template: (!event_template_raw.is_empty()).then_some(event_template_raw),
        })
        .normalized()
        {
            Ok(prefs) => prefs,
            Err(err) => {
                self.set_settings_error(format!("Templates folder: {err}"));
                return;
            }
        };

        self.settings.inbox_page = inbox.clone();
        self.persist_settings();
        if let Some(modal) = self.settings_modal.as_mut() {
            modal.saving = true;
            modal.error_msg = None;
            modal.status_msg = None;
            modal
                .inbox_input
                .replace_text(inbox.as_deref().unwrap_or(AppSettings::DEFAULT_INBOX_PAGE));
            modal.daily_folder_input.replace_text(&daily_prefs.folder);
            modal.calendar_folder_input.replace_text(&calendar_folder);
            modal
                .templates_folder_input
                .replace_text(&templates_prefs.folder);
            modal
                .daily_template_input
                .replace_text(templates_prefs.daily_template.as_deref().unwrap_or(""));
            modal
                .event_template_input
                .replace_text(templates_prefs.event_template.as_deref().unwrap_or(""));
        }

        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        let daily_folder = daily_prefs.folder.clone();
        let calendar_events_folder = calendar_folder;
        let templates_for_task = templates_prefs;
        self.rt.spawn(async move {
            let result: Result<SavedFolderPreferences, String> = async {
                let daily = client
                    .update_daily_preferences(&daily_folder)
                    .await
                    .map_err(|err| format!("Daily Notes folder: {err}"))?;
                let calendar = client
                    .update_calendar_preferences(None, None, Some(&calendar_events_folder))
                    .await
                    .map_err(|err| format!("Calendar events folder: {err}"))?
                    .preferences;
                let templates = client
                    .update_template_preferences(&templates_for_task)
                    .await
                    .map_err(|err| format!("Templates folder: {err}"))?;
                Ok(SavedFolderPreferences {
                    daily,
                    calendar,
                    templates,
                })
            }
            .await;
            let _ = tx.send(AppMsg::SettingsFoldersSaved { result });
            if let Some(w) = waker {
                w();
            }
        });
    }
    /// Opens the Connect Device QR pairing modal (`Cmd+Shift+P`).
    pub fn open_pair_modal(&mut self) {
        self.settings_modal = None;
        self.clip_modal = None;
        self.capture_modal = None;
        self.import_md_modal = None;
        self.palette_open = false;
        self.pair_modal_open = true;
        self.pair_modal.status_msg = None;
        self.refresh_devices();
        self.start_pairing();
    }

    /// Requests a new single-use QR pairing code from the server.
    pub fn start_pairing(&mut self) {
        let host_raw = self.pair_modal.host_override.text.trim().to_owned();
        let host = (!host_raw.is_empty()).then_some(host_raw);
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.pair_start(host.as_deref()).await {
                Ok(info) => {
                    let _ = tx.send(AppMsg::PairStarted(info));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PairError(format!("pair start failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Fetches the list of paired devices from the server.
    pub fn refresh_devices(&self) {
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            if let Ok(devices) = client.list_devices().await {
                let _ = tx.send(AppMsg::DevicesLoaded(devices));
                if let Some(w) = waker {
                    w();
                }
            }
        });
    }

    /// Revokes a paired device immediately.
    pub fn revoke_paired_device(&mut self, id: &str) {
        let device_id = id.to_owned();
        let client = self.client.clone();
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match client.revoke_device(&device_id).await {
                Ok(()) => {
                    let _ = tx.send(AppMsg::DeviceRevoked(device_id));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PairError(format!("revoke failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Claims a `rain://pair?...` URI and switches this app into remote mode.
    pub fn connect_remote_via_uri(&mut self, uri: &str) {
        let uri_owned = uri.trim().to_owned();
        if uri_owned.is_empty() {
            self.pair_modal.status_msg = Some("Enter a rain://pair?... URI".to_owned());
            return;
        }
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            match RainClient::pair_claim(&uri_owned, "Rain Desktop").await {
                Ok((_c, info)) => {
                    let _ = tx.send(AppMsg::RemoteConnected {
                        url: info.server_url,
                        token: info.token,
                        device_id: Some(info.device_id),
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PairError(format!("pairing failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Connects directly to a remote server URL + bearer token.
    pub fn connect_remote_direct(&mut self, url: &str, token: &str) {
        let url_owned = url.trim().trim_end_matches('/').to_owned();
        let tok_owned = token.trim().to_owned();
        if url_owned.is_empty() || tok_owned.is_empty() {
            self.pair_modal.status_msg = Some("Enter both server URL and token".to_owned());
            return;
        }
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        self.rt.spawn(async move {
            let client = RainClient::new(&url_owned, &tok_owned);
            match client.list_pages(None).await {
                Ok(_) => {
                    let _ = tx.send(AppMsg::RemoteConnected {
                        url: url_owned,
                        token: tok_owned,
                        device_id: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::PairError(format!("connect failed: {e}")));
                }
            }
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Opens the active local vault directory in Finder (macOS).
    pub fn reveal_vault_in_finder(&self) {
        let vault_path = self
            .connection
            .embedded_server
            .as_ref()
            .map(|h| h.vault_path().clone())
            .unwrap_or_else(|| resolve_vault_path_from_env(None));
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(vault_path).spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = vault_path;
        }
    }

    /// Selects a color theme mode, updates window chrome, and persists it to settings.
    pub fn set_theme(&mut self, mode: ThemeMode) {
        self.settings.theme = mode;
        if let Some(ref handle) = self.app_handle {
            handle.set_color_scheme(color_scheme_of(mode));
        }
        self.refresh_code_highlights();
        self.persist_settings();
    }

    /// Cycles theme preference (`System -> Light -> Dark -> System`).
    pub fn cycle_theme(&mut self) {
        let next = match self.settings.theme {
            ThemeMode::System => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::System,
        };
        self.set_theme(next);
    }

    /// Selects an aesthetic theme preset and persists it to settings.
    pub fn set_theme_preset(&mut self, preset: ThemePreset) {
        self.settings.theme_preset = preset;
        self.refresh_code_highlights();
        self.persist_settings();
    }

    /// Cycles through all built-in aesthetic theme presets (`Atelier -> Sunshower -> Cloudberry -> Greenhouse`).
    pub fn cycle_theme_preset(&mut self) {
        self.set_theme_preset(self.settings.theme_preset.next());
    }

    /// Selects the persisted prose font family for reading views.
    pub fn set_prose_font(&mut self, font: ProseFont) {
        self.settings.prose_font = font;
        self.persist_settings();
    }

    /// Selects the persisted prose text size for reading views.
    pub fn set_prose_size(&mut self, size: ProseSize) {
        self.settings.prose_size = size;
        self.persist_settings();
    }

    /// Toggles the collapsible Page Properties inspector on the active page.
    pub fn toggle_properties_inspector(&mut self) {
        if let Some(doc) = self.doc.as_mut() {
            doc.properties.expanded = !doc.properties.expanded;
            doc.properties.error = None;
            if doc.properties.expanded {
                let extra = doc.frontmatter.extra.clone();
                doc.properties.sync_editors_from(&extra);
            }
        }
    }

    /// Validates and commits the inline "Add property" form.
    pub fn submit_new_property(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let key = doc.properties.new_key.text.clone();
        let value = doc.properties.new_value.text.clone();
        match set_page_property(doc, &key, &value) {
            Ok(()) => {
                doc.properties.new_key.clear();
                doc.properties.new_value.clear();
                doc.properties.adding = false;
                doc.properties.error = None;
            }
            Err(err) => {
                doc.properties.error = Some(err);
            }
        }
    }

    /// Validates and adds the tag typed in the Properties inspector.
    pub fn submit_new_tag(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let raw = doc.properties.tag_input.text.clone();
        match add_page_tag(doc, &raw) {
            Ok(()) => {
                doc.properties.tag_input.clear();
                doc.properties.error = None;
            }
            Err(err) => {
                doc.properties.error = Some(err);
            }
        }
    }

    fn install_page_doc(&mut self, page: Page) {
        self.workspace_tabs.open(TabTarget::Page(page.path.clone()));
        self.link_popover = None;
        self.doc = Some(EditorDoc::from_page(page));
        if self.find.open {
            self.find.current = 0;
            self.recompute_find_matches();
        } else {
            self.find.matches.clear();
            self.find.current = 0;
        }
        self.refresh_live_embeds();
    }

    /// Recomputes in-page find matches for the active document.
    pub fn recompute_find_matches(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            self.find.matches.clear();
            self.find.current = 0;
            return;
        };
        recompute_matches(doc, &mut self.find);
    }

    /// Keeps find matches in sync after a block edit without disturbing the block selection.
    pub fn sync_find_matches_after_edit(&mut self) {
        if self.find.open {
            self.recompute_find_matches();
        }
    }

    /// Opens the in-page find bar (optionally with the replace row) and focuses its query field.
    pub fn open_find_bar(&mut self, replace_open: bool, tx: &mut Tx) {
        if self.active_view != ActiveView::Editor || self.doc.is_none() {
            return;
        }
        self.find.open = true;
        self.find.replace_open = replace_open;
        if !replace_open {
            let selection = self.doc.as_ref().and_then(|doc| {
                let block = doc.blocks.get(doc.focused_block)?;
                let (start, end) = block.edit.range();
                (end > start)
                    .then(|| block.edit.text[start..end].to_owned())
                    .filter(|text| !text.contains('\n'))
            });
            if let Some(selection) = selection {
                self.find.query.replace_text(selection);
                self.find.current = 0;
            }
        }
        self.recompute_find_matches();
        self.select_active_find_match(tx);
        tx.focus("editor-find-input", true);
    }

    /// Recomputes matches after the find query changed, selects the first match, and keeps focus.
    pub fn on_find_query_changed(&mut self, tx: &mut Tx) {
        self.find.current = 0;
        self.recompute_find_matches();
        self.select_active_find_match(tx);
    }

    /// Toggles case-sensitive matching and reselects from the first match.
    pub fn toggle_find_case(&mut self, tx: &mut Tx) {
        self.find.case_sensitive = !self.find.case_sensitive;
        self.find.current = 0;
        self.recompute_find_matches();
        self.select_active_find_match(tx);
    }

    /// Steps to the next/previous find match and highlights it in its block.
    pub fn step_find(&mut self, delta: isize, tx: &mut Tx) {
        if step_match(&mut self.find, delta).is_some() {
            self.select_active_find_match(tx);
        }
    }

    /// Focuses and selects the active match in its editor block and reveals it in the pane.
    pub fn select_active_find_match(&mut self, tx: &mut Tx) {
        let Some(m) = self.find.matches.get(self.find.current).copied() else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let block_id = {
            let Some(block) = doc.blocks.get_mut(m.block_idx) else {
                return;
            };
            if !block.is_text_editable()
                || m.end > block.edit.text.len()
                || !block.edit.text.is_char_boundary(m.start)
                || !block.edit.text.is_char_boundary(m.end)
            {
                return;
            }
            block.edit.set_selection(m.start, m.end);
            block.id.clone()
        };
        doc.focused_block = m.block_idx;
        tx.scroll_into_view_in("editor-pane", EditorDoc::block_key(&block_id));
    }

    /// Closes the find bar and returns keyboard focus to the active editor block.
    pub fn close_find_bar(&mut self, tx: &mut Tx) {
        self.find.open = false;
        self.find.replace_open = false;
        let target = if self.active_view == ActiveView::Editor {
            self.doc.as_ref().and_then(|doc| {
                doc.blocks
                    .get(doc.focused_block)
                    .map(|block| block.id.clone())
            })
        } else {
            None
        };
        if let Some(id) = target {
            tx.focus(EditorDoc::block_key(&id), false);
        }
    }

    /// Undoes the last page-level edit and keeps open find matches in sync.
    pub fn undo_active_doc(&mut self) -> bool {
        let undone = if let Some(doc) = self.doc.as_mut() {
            undo_doc(doc)
        } else {
            false
        };
        if undone {
            self.refresh_code_highlights();
            if self.find.open {
                self.recompute_find_matches();
            }
        }
        undone
    }

    /// Redoes the last undone page-level edit and keeps open find matches in sync.
    pub fn redo_active_doc(&mut self) -> bool {
        let redone = if let Some(doc) = self.doc.as_mut() {
            redo_doc(doc)
        } else {
            false
        };
        if redone {
            self.refresh_code_highlights();
            if self.find.open {
                self.recompute_find_matches();
            }
        }
        redone
    }

    /// Handles keys inside the find query or replace fields.
    pub fn handle_find_key(&mut self, ev: &KeyEvent, tx: &mut Tx, replace_input: bool) -> bool {
        match ev.key {
            Key::Escape => {
                self.close_find_bar(tx);
                true
            }
            Key::Enter => {
                if replace_input {
                    self.replace_find_current(tx);
                } else {
                    let delta = if ev.mods.shift { -1 } else { 1 };
                    self.step_find(delta, tx);
                }
                true
            }
            Key::Command('z') => {
                if ev.mods.shift {
                    self.redo_active_doc()
                } else {
                    self.undo_active_doc()
                }
            }
            _ => false,
        }
    }

    /// Replaces the active match, leaving one undo step, and highlights the next match.
    pub fn replace_find_current(&mut self, tx: &mut Tx) -> bool {
        let replaced = if let Some(doc) = self.doc.as_mut() {
            replace_current(doc, &mut self.find)
        } else {
            false
        };
        if replaced {
            self.select_active_find_match(tx);
        }
        replaced
    }

    /// Replaces every match across the page in one undo step and returns the count.
    pub fn replace_find_all(&mut self, tx: &mut Tx) -> usize {
        let count = if let Some(doc) = self.doc.as_mut() {
            replace_all(doc, &mut self.find)
        } else {
            0
        };
        if count > 0 {
            self.select_active_find_match(tx);
        }
        count
    }

    fn has_modal_overlay(&self) -> bool {
        self.palette_open
            || self.pair_modal_open
            || self.clip_modal.is_some()
            || self.import_md_modal.is_some()
            || self.folder_modal.is_some()
            || self.move_modal.is_some()
            || self.template_modal.is_some()
            || self.capture_modal.is_some()
            || self.delete_modal.is_some()
            || self.calendar.modal_open
            || self.settings_modal.is_some()
            || self.history_modal.is_some()
            || self.renaming_item.is_some()
    }

    /// Closes transient menus and overlays.
    pub fn close_overlays(&mut self) {
        self.palette_open = false;
        self.code_lang_picker = None;
        self.link_popover = None;
        self.pair_modal_open = false;
        self.clip_modal = None;
        self.import_md_modal = None;
        self.folder_modal = None;
        self.move_modal = None;
        self.template_modal = None;
        self.capture_modal = None;
        self.delete_modal = None;
        self.calendar.modal_open = false;
        self.settings_modal = None;
        self.history_modal = None;
        if !self.trash.confirm_busy {
            self.trash.pending_confirm = None;
            self.trash.confirm_error = None;
        }
        self.drag_over_target = None;
        self.dismiss_file_overlays();
        self.sidebar_menu = None;
        self.renaming_item = None;
        self.spreadsheet.chrome.menu = None;
        self.spreadsheet.chrome.rename = None;
        self.spreadsheet.toolbar.menu = None;
        if let Some(doc) = self.doc.as_mut() {
            doc.slash_menu = None;
            doc.wikilink_menu = None;
        }
    }

    /// Drains all queued background messages, returning `true` if any visible state changed.
    pub fn drain_messages(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.msg_rx.try_recv() {
            changed = true;
            match msg {
                AppMsg::PagesLoaded {
                    request_id,
                    mutation_epoch,
                    pages,
                } => {
                    self.apply_pages_loaded(request_id, mutation_epoch, pages);
                }
                AppMsg::SpreadsheetsLoaded {
                    request_id,
                    mutation_epoch,
                    list,
                } => {
                    self.apply_spreadsheets_loaded(request_id, mutation_epoch, list);
                }
                AppMsg::SpreadsheetCreated { path } => {
                    self.bump_spreadsheets_mutation();
                    self.refresh_spreadsheets();
                    self.record_recent(path.as_str());
                    self.open_spreadsheet(path);
                    self.refresh_home_todos();
                }
                AppMsg::SpreadsheetRenamed { from, to, rev } => {
                    self.bump_spreadsheets_mutation();
                    self.refresh_spreadsheets();
                    self.apply_spreadsheet_renamed(from, to, rev);
                    self.refresh_home_todos();
                }
                AppMsg::SpreadsheetDeleted(path) => {
                    self.bump_spreadsheets_mutation();
                    self.spreadsheets.retain(|s| s.path != path);
                    self.apply_spreadsheet_deleted(&path);
                    self.refresh_spreadsheets();
                    self.refresh_home_todos();
                }
                AppMsg::DeleteFailed { target, message } => {
                    self.apply_delete_failed(target, message);
                }
                AppMsg::SpreadsheetOverview {
                    path,
                    epoch,
                    result,
                } => {
                    self.apply_spreadsheet_overview(path, epoch, result);
                }
                AppMsg::SpreadsheetBlock { request, result } => {
                    self.apply_spreadsheet_block(request, result);
                }
                AppMsg::SpreadsheetStats { request, result } => {
                    self.apply_spreadsheet_stats(request, result);
                }
                AppMsg::SpreadsheetFilterValues { request, result } => {
                    changed |= self.spreadsheet.apply_filter_values(&request, result);
                }
                AppMsg::SpreadsheetFilteredStats { request, result } => {
                    changed |= self.spreadsheet.apply_filtered_stats(&request, result);
                }
                AppMsg::ImportPlanned {
                    task,
                    source_name,
                    result,
                } => {
                    self.apply_import_planned(task, &source_name, result);
                }
                AppMsg::ImportSaved {
                    task,
                    target,
                    result,
                } => {
                    self.apply_import_saved(task, target, result);
                }
                AppMsg::ExportFinished {
                    task,
                    dest,
                    sheet,
                    result,
                } => {
                    self.apply_export_finished(task, dest, sheet, result);
                }
                AppMsg::PageExported(result) => {
                    self.apply_page_exported(result);
                }
                AppMsg::SpreadsheetEdge { request, result } => {
                    self.apply_spreadsheet_edge(request, result);
                }
                AppMsg::SpreadsheetEditReply { path, id, result } => {
                    self.apply_sheet_edit_reply(path, id, result);
                }
                AppMsg::SpreadsheetConflictChecked(check) => {
                    self.apply_sheet_conflict_checked(check);
                }
                AppMsg::SpreadsheetFitColumns {
                    path,
                    epoch,
                    sheet,
                    widths,
                } => {
                    self.apply_spreadsheet_fit(path, epoch, sheet, widths);
                }
                AppMsg::SheetClipboardCopied {
                    request_id,
                    path,
                    sheet,
                    range,
                    cut,
                    result,
                } => {
                    changed |= self
                        .apply_sheet_clipboard_copied(request_id, path, sheet, range, cut, result);
                }
                AppMsg::SheetFillToData {
                    request_id,
                    path,
                    sheet,
                    source,
                    result,
                } => {
                    changed |=
                        self.apply_sheet_fill_to_data(request_id, path, sheet, source, result);
                }
                AppMsg::FoldersLoaded {
                    request_id,
                    folders,
                } => {
                    self.apply_folders_loaded(request_id, folders);
                }
                AppMsg::FolderMutated(summary) => {
                    if let Some(existing) = self.folders.iter_mut().find(|f| f.path == summary.path)
                    {
                        *existing = summary;
                    } else {
                        self.folders.push(summary);
                        self.folders.sort_by(|a, b| a.path.cmp(&b.path));
                    }
                    self.refresh_folders();
                }
                AppMsg::FolderRenamed { from, to } => {
                    self.bump_folder_mutation();
                    self.nav_history.remap_folder(&from, &to);
                    self.workspace_tabs.remap_folder(&from, &to);
                    self.remap_split_folder(&from, &to);
                    let prefix = format!("{}/", from.as_str());
                    if let Some(cur) = self.doc.as_ref().map(|d| d.path.clone())
                        && let Some(rel) = cur.as_str().strip_prefix(&prefix)
                        && let Ok(next_path) = PagePath::new(format!("{}/{rel}", to.as_str()))
                    {
                        self.open_page(next_path.as_str());
                    }
                    self.collapsed_folders = self
                        .collapsed_folders
                        .iter()
                        .map(|k| {
                            if k == from.as_str() {
                                to.as_str().to_owned()
                            } else if let Some(rel) = k.strip_prefix(&prefix) {
                                format!("{}/{rel}", to.as_str())
                            } else {
                                k.clone()
                            }
                        })
                        .collect();
                    self.follow_folder_renamed(&from, &to);
                    self.settings.collapsed_folders = (*self.collapsed_folders).clone();
                    self.persist_settings();
                    if let Some(modal) = self.delete_modal.as_ref()
                        && modal.target == DeleteTarget::Folder(from.clone())
                    {
                        self.delete_modal = None;
                    }
                    self.refresh_folders();
                    self.refresh_pages();
                    self.refresh_spreadsheets();
                    self.refresh_home_todos();
                }
                AppMsg::FolderDeleted(path) => {
                    self.bump_folder_mutation();
                    let prefix = format!("{}/", path.as_str());
                    let removed: Vec<TabTarget> = self
                        .workspace_tabs
                        .tabs
                        .iter()
                        .filter(|tab| tab.as_vault_item().as_str().starts_with(&prefix))
                        .cloned()
                        .collect();
                    for tab in removed {
                        match tab {
                            TabTarget::Page(page) => {
                                self.workspace_tabs.remove_page(&page);
                            }
                            TabTarget::Spreadsheet(sheet) => {
                                self.workspace_tabs.remove_spreadsheet(&sheet);
                            }
                        }
                    }
                    if self
                        .split_pane
                        .target
                        .as_ref()
                        .is_some_and(|target| target.as_vault_item().as_str().starts_with(&prefix))
                    {
                        self.clear_split_pane();
                    }
                    self.folders
                        .retain(|f| f.path != path && !f.path.as_str().starts_with(&prefix));
                    self.pages.retain(|p| !p.path.as_str().starts_with(&prefix));
                    self.collapsed_folders
                        .retain(|k| k != path.as_str() && !k.starts_with(&prefix));
                    self.follow_folder_deleted(&path);
                    self.settings.collapsed_folders = (*self.collapsed_folders).clone();
                    self.persist_settings();
                    if self
                        .doc
                        .as_ref()
                        .is_some_and(|d| d.path.as_str().starts_with(&prefix))
                    {
                        self.doc = None;
                        if let Some(next) = self.pages.first().map(|p| p.path.as_str().to_owned()) {
                            self.open_page(&next);
                        }
                    }
                    if let Some(modal) = self.delete_modal.as_ref()
                        && modal.target == DeleteTarget::Folder(path)
                    {
                        self.delete_modal = None;
                    }
                    self.refresh_folders();
                    self.refresh_pages();
                    self.refresh_home_todos();
                }
                // Something else was opened while this Page loaded; showing it now would put
                // the next keystrokes in the wrong document.
                AppMsg::PageLoaded { request, .. }
                    if request != self.page_request || self.active_view != ActiveView::Editor => {}
                AppMsg::PageLoaded { page, .. } => {
                    self.pending_sheet_target = None;
                    self.set_last_open(page.path.as_str());
                    self.record_recent(page.path.as_str());
                    let nav_path = page.path.clone();
                    self.install_page_doc(page);
                    self.active_view = ActiveView::Editor;
                    self.record_nav(NavLocation::Page(nav_path));
                    if self.backlinks_open {
                        self.refresh_backlinks();
                    }
                }
                AppMsg::PageReloaded(page) => {
                    if let Some(doc) = self.doc.as_ref()
                        && !doc.dirty
                        && !doc.save_in_flight
                        && (doc.path != page.path || page.rev > doc.rev)
                    {
                        let renamed = doc.path != page.path;
                        let old_path = doc.path.as_str().to_owned();
                        self.set_last_open(page.path.as_str());
                        if renamed {
                            self.remap_pins_exact(&old_path, page.path.as_str());
                            self.remap_recent_exact(&old_path, page.path.as_str());
                            if let Ok(from_path) = PagePath::new(&old_path) {
                                self.nav_history.remap_page(&from_path, &page.path);
                                self.workspace_tabs.remap_page(&from_path, &page.path);
                                self.remap_split_page(&from_path, &page.path);
                            }
                        }
                        self.install_page_doc(page);
                        if self.backlinks_open {
                            self.refresh_backlinks();
                        }
                    }
                }
                AppMsg::PageCreated(page) => {
                    self.bump_pages_mutation();
                    self.pending_sheet_target = None;
                    self.set_last_open(page.path.as_str());
                    self.record_recent(page.path.as_str());
                    let nav_path = page.path.clone();
                    self.install_page_doc(page);
                    self.active_view = ActiveView::Editor;
                    self.record_nav(NavLocation::Page(nav_path));
                    self.refresh_pages();
                    self.refresh_tags();
                    self.refresh_home_todos();
                    if self.backlinks_open {
                        self.refresh_backlinks();
                    }
                }
                AppMsg::PageSaved(page) => {
                    if let Some(doc) = self.doc.as_mut()
                        && doc.path == page.path
                    {
                        doc.rev = page.rev;
                        doc.save_in_flight = false;
                        doc.conflict = None;
                        let old_initial = doc.initial_title.clone();
                        doc.initial_title = page.title.clone();
                        if doc.title_edit.text == old_initial && page.title != old_initial {
                            doc.title_edit.replace_text(page.title.clone());
                        }
                        if !doc.dirty || doc.frontmatter.is_empty() {
                            doc.frontmatter = page.frontmatter.clone();
                            doc.properties.sync_editors_from(&doc.frontmatter.extra);
                        }
                    }
                    self.refresh_pages();
                    self.refresh_tags();
                    self.refresh_home_todos();
                    if self.active_view == ActiveView::Todos {
                        self.refresh_todos();
                    }
                    if self.backlinks_open {
                        self.refresh_backlinks();
                    }
                    self.refresh_query_embeds();
                    if self.split_pane.open
                        && matches!(
                            self.split_pane.target.as_ref(),
                            Some(TabTarget::Page(path)) if *path == page.path
                        )
                    {
                        self.refresh_split_content();
                    }
                }
                AppMsg::PageConflict {
                    path,
                    current_rev,
                    current_page,
                } => {
                    if let Some(doc) = self.doc.as_mut()
                        && doc.path == path
                    {
                        doc.save_in_flight = false;
                        doc.conflict = Some(ConflictBanner {
                            current_rev,
                            current_page: *current_page,
                        });
                    }
                }
                AppMsg::PageDeleted(path) => {
                    self.bump_pages_mutation();
                    self.nav_history.remove_page(&path);
                    self.workspace_tabs.remove_page(&path);
                    if matches!(
                        self.split_pane.target.as_ref(),
                        Some(TabTarget::Page(target)) if *target == path
                    ) {
                        self.clear_split_pane();
                    }
                    self.refresh_pages();
                    self.refresh_tags();
                    self.pages.retain(|p| p.path != path);
                    self.remove_pin_exact(path.as_str());
                    self.remove_recent_exact(path.as_str());
                    if let Some(modal) = self.delete_modal.as_ref()
                        && modal.target == DeleteTarget::Page(path.clone())
                    {
                        self.delete_modal = None;
                    }
                    if self.doc.as_ref().is_some_and(|d| d.path == path) {
                        let neighbor = self.workspace_tabs.active_target();
                        let next = self.pages.first().map(|p| p.path.as_str().to_owned());
                        self.doc = None;
                        if let Some(target) = neighbor {
                            self.activate_tab_target(target);
                        } else if let Some(target) = next {
                            self.open_page(&target);
                        } else {
                            self.open_home_view();
                        }
                    } else if self.settings.last_open_page.as_deref() == Some(path.as_str()) {
                        self.settings.last_open_page = None;
                        self.persist_settings();
                    }
                    self.refresh_home_todos();
                }
                AppMsg::PageRenamed { from, page } => {
                    self.bump_pages_mutation();
                    self.refresh_pages();
                    self.refresh_tags();
                    self.remap_pins_exact(from.as_str(), page.path.as_str());
                    self.remap_recent_exact(from.as_str(), page.path.as_str());
                    self.nav_history.remap_page(&from, &page.path);
                    self.workspace_tabs.remap_page(&from, &page.path);
                    self.remap_split_page(&from, &page.path);
                    if self.doc.as_ref().is_some_and(|d| d.path == from) {
                        self.set_last_open(page.path.as_str());
                        self.install_page_doc(page);
                    }
                    self.refresh_pages();
                    self.refresh_home_todos();
                }
                AppMsg::WsEvent(ev) => {
                    let refresh_sheets = matches!(
                        &ev,
                        VaultEvent::SpreadsheetCreated { .. }
                            | VaultEvent::SpreadsheetUpdated { .. }
                            | VaultEvent::SpreadsheetDeleted { .. }
                            | VaultEvent::SpreadsheetRenamed { .. }
                            | VaultEvent::VaultRescanned
                    );
                    let refresh_queries = matches!(
                        &ev,
                        VaultEvent::PageCreated { .. }
                            | VaultEvent::PageUpdated { .. }
                            | VaultEvent::PageDeleted { .. }
                            | VaultEvent::PageRenamed { .. }
                            | VaultEvent::VaultRescanned
                    );
                    match &ev {
                        VaultEvent::PageCreated { .. }
                        | VaultEvent::PageDeleted { .. }
                        | VaultEvent::PageRenamed { .. } => self.bump_pages_mutation(),
                        VaultEvent::SpreadsheetCreated { .. }
                        | VaultEvent::SpreadsheetDeleted { .. }
                        | VaultEvent::SpreadsheetRenamed { .. } => {
                            self.bump_spreadsheets_mutation()
                        }
                        VaultEvent::VaultRescanned => self.bump_folder_mutation(),
                        _ => {}
                    }
                    self.refresh_pages();
                    self.refresh_tags();
                    self.refresh_home_todos();
                    if self.active_view == ActiveView::Todos {
                        self.refresh_todos();
                    }
                    if self.active_view == ActiveView::Graph && refresh_queries {
                        self.refresh_graph();
                    }
                    if self.active_view == ActiveView::Views && refresh_queries {
                        self.refresh_view_rows();
                    }
                    if self.backlinks_open {
                        self.refresh_backlinks();
                    }
                    let active_path = self
                        .doc
                        .as_ref()
                        .map(|d| (d.path.clone(), d.dirty, d.save_in_flight, d.rev));
                    match ev {
                        VaultEvent::PageUpdated { path, rev }
                        | VaultEvent::PageCreated { path, rev } => {
                            let split_matches = self.split_pane.open
                                && matches!(
                                    self.split_pane.target.as_ref(),
                                    Some(TabTarget::Page(target)) if *target == path
                                );
                            if let Some((cur, dirty, in_flight, cur_rev)) = active_path
                                && cur == path
                                && !dirty
                                && !in_flight
                                && rev > cur_rev
                            {
                                self.reload_page_if_clean(path.as_str());
                            }
                            if split_matches {
                                self.refresh_split_content();
                            }
                        }
                        VaultEvent::PageDeleted { path } => {
                            self.remove_pin_exact(path.as_str());
                            self.remove_recent_exact(path.as_str());
                            self.nav_history.remove_page(&path);
                            self.workspace_tabs.remove_page(&path);
                            if matches!(
                                self.split_pane.target.as_ref(),
                                Some(TabTarget::Page(target)) if *target == path
                            ) {
                                self.clear_split_pane();
                            }
                            if let Some(modal) = self.delete_modal.as_ref()
                                && modal.target == DeleteTarget::Page(path.clone())
                            {
                                self.delete_modal = None;
                            }
                            if let Some((cur, _, _, _)) = active_path
                                && cur == path
                            {
                                self.doc = None;
                                if let Some(next) = self.workspace_tabs.active_target() {
                                    self.activate_tab_target(next);
                                } else {
                                    self.open_home_view();
                                }
                            }
                        }
                        VaultEvent::PageRenamed { from, to, .. } => {
                            self.remap_pins_exact(from.as_str(), to.as_str());
                            self.remap_recent_exact(from.as_str(), to.as_str());
                            self.nav_history.remap_page(&from, &to);
                            self.workspace_tabs.remap_page(&from, &to);
                            self.remap_split_page(&from, &to);
                            if let Some((cur, dirty, in_flight, _)) = active_path
                                && cur == from
                                && !dirty
                                && !in_flight
                            {
                                self.reload_page_if_clean(to.as_str());
                            }
                        }
                        VaultEvent::VaultRescanned => {
                            self.refresh_folders();
                            self.spreadsheet.edit.set_events_connected(true);
                            self.handle_spreadsheet_rescan();
                            if let Some((cur, dirty, in_flight, _)) = active_path
                                && !dirty
                                && !in_flight
                            {
                                self.reload_page_if_clean(cur.as_str());
                            }
                            if self.palette_open && !self.palette.query.text.trim().is_empty() {
                                self.refresh_palette_search();
                            }
                        }
                        VaultEvent::FoldersChanged => {
                            self.refresh_folders();
                        }
                        VaultEvent::CalendarChanged => {
                            self.refresh_calendar();
                        }
                        VaultEvent::SpreadsheetCreated { path, rev } => {
                            self.refresh_spreadsheets();
                            self.handle_spreadsheet_created(path, rev);
                            if self.palette_open && !self.palette.query.text.trim().is_empty() {
                                self.refresh_palette_search();
                            }
                        }
                        VaultEvent::SpreadsheetUpdated {
                            path,
                            rev,
                            changed_ranges,
                            structure,
                        } => {
                            let split_matches = self.split_pane.open
                                && matches!(
                                    self.split_pane.target.as_ref(),
                                    Some(TabTarget::Spreadsheet(target)) if *target == path
                                );
                            self.handle_spreadsheet_updated(path, rev, changed_ranges, structure);
                            if split_matches {
                                self.refresh_split_content();
                            }
                            if self.palette_open && !self.palette.query.text.trim().is_empty() {
                                self.refresh_palette_search();
                            }
                        }
                        VaultEvent::SpreadsheetDeleted { path } => {
                            self.refresh_spreadsheets();
                            self.apply_spreadsheet_deleted(&path);
                            self.refresh_home_todos();
                            if let Some(modal) = self.delete_modal.as_ref()
                                && modal.target == DeleteTarget::Spreadsheet(path.clone())
                            {
                                self.delete_modal = None;
                            }
                            if self.palette_open && !self.palette.query.text.trim().is_empty() {
                                self.refresh_palette_search();
                            }
                        }
                        VaultEvent::SpreadsheetRenamed { from, to, rev } => {
                            self.refresh_spreadsheets();
                            self.apply_spreadsheet_renamed(from, to, rev);
                            self.refresh_home_todos();
                            if self.palette_open && !self.palette.query.text.trim().is_empty() {
                                self.refresh_palette_search();
                            }
                        }
                        VaultEvent::TrashChanged => {
                            self.refresh_trash();
                        }
                    }
                    if refresh_sheets {
                        self.refresh_sheet_embeds();
                    }
                    if refresh_queries {
                        self.refresh_query_embeds();
                    }
                }
                AppMsg::WsStatus(connected) => {
                    let was_connected = self.connection.ws_connected;
                    self.connection.ws_connected = connected;
                    self.spreadsheet.edit.set_events_connected(connected);
                    if connected && !was_connected {
                        self.retry_all_failed_sheet_edits();
                        self.handle_spreadsheet_reconnect();
                    }
                }
                AppMsg::SearchResults {
                    query,
                    generation,
                    hits,
                    indexing,
                } => {
                    self.apply_search_results(query, generation, hits, indexing);
                }
                AppMsg::SearchFailed { generation } => {
                    self.apply_search_failed(generation);
                }
                AppMsg::ViewsLoaded(result) => match result {
                    Ok(views) => {
                        let was_empty = self.views.saved_views.is_empty();
                        self.views.saved_views = views;
                        if let Some(id) = self.views.active_view_id.clone() {
                            if let Some(view) = self
                                .views
                                .saved_views
                                .iter()
                                .find(|view| view.id == id)
                                .cloned()
                            {
                                self.views.active_spec = view;
                            } else if let Some(first) = self.views.saved_views.first().cloned() {
                                self.views.active_view_id = Some(first.id.clone());
                                self.views.active_spec = first;
                            } else {
                                self.views.active_view_id = None;
                                self.views.active_spec = database_view::default_saved_view();
                            }
                        } else if was_empty
                            && let Some(first) = self.views.saved_views.first().cloned()
                        {
                            self.views.active_view_id = Some(first.id.clone());
                            self.views.active_spec = first;
                        }
                        if self.active_view == ActiveView::Views {
                            self.refresh_view_rows();
                        }
                    }
                    Err(message) => {
                        self.views.error = Some(format!("Could not load views: {message}"));
                    }
                },
                AppMsg::ViewRowsLoaded { request, result } => {
                    if request == self.views_rows_request {
                        self.views.loading = false;
                        match result {
                            Ok(rows) => {
                                self.views.rows = rows;
                                self.views.error = None;
                            }
                            Err(message) => {
                                self.views.rows.clear();
                                self.views.error =
                                    Some(format!("Could not query view rows: {message}"));
                            }
                        }
                    }
                }
                AppMsg::ViewSaved(result) => match result {
                    Ok(saved) => {
                        if let Some(existing) = self
                            .views
                            .saved_views
                            .iter_mut()
                            .find(|view| view.id == saved.id)
                        {
                            *existing = saved;
                        } else {
                            self.views.saved_views.push(saved);
                        }
                    }
                    Err(message) => {
                        self.views.error = Some(format!("Could not save view: {message}"));
                    }
                },
                AppMsg::ViewDeleted { id, result } => match result {
                    Ok(_) => {
                        self.views.saved_views.retain(|view| view.id != id);
                        if self.views.active_view_id.as_deref() == Some(id.as_str()) {
                            self.views.editing_cell = None;
                            if let Some(first) = self.views.saved_views.first().cloned() {
                                self.views.active_view_id = Some(first.id.clone());
                                self.views.active_spec = first;
                            } else {
                                self.views.active_view_id = None;
                                self.views.active_spec = database_view::default_saved_view();
                            }
                            self.refresh_view_rows();
                        }
                    }
                    Err(message) => {
                        self.views.error = Some(format!("Could not delete view: {message}"));
                    }
                },
                AppMsg::ViewPropertySaved(result) => match result {
                    Ok(page) => {
                        let reload_doc = self.doc.as_ref().is_some_and(|doc| {
                            doc.path == page.path && !doc.dirty && !doc.save_in_flight
                        });
                        if reload_doc {
                            self.install_page_doc(page);
                        }
                        if self.active_view == ActiveView::Views {
                            self.refresh_view_rows();
                        }
                    }
                    Err(message) => {
                        self.views.error = Some(format!("Could not update property: {message}"));
                        if self.active_view == ActiveView::Views {
                            self.refresh_view_rows();
                        }
                    }
                },
                AppMsg::TodosLoaded(items) => {
                    self.todos.items = items;
                }
                AppMsg::HomeTodosLoaded(items) => {
                    self.home.open_todos = items;
                }
                AppMsg::TagsLoaded(tags) => {
                    self.tags = tags;
                }
                AppMsg::TagPagesLoaded { tag, pages } => {
                    if self.active_tag_filter.as_deref() == Some(tag.as_str()) {
                        Tracked::set(&mut self.tag_filtered_pages, pages);
                    }
                }
                AppMsg::InboxCaptured { page, summary } => {
                    self.bump_pages_mutation();
                    if let Some(doc) = self.doc.as_mut()
                        && doc.path == page.path
                        && !doc.dirty
                    {
                        self.install_page_doc(page);
                    }
                    self.home.capture_feedback = Some(summary);
                    self.refresh_pages();
                    self.refresh_home_todos();
                    if self.active_view == ActiveView::Todos {
                        self.refresh_todos();
                    }
                }
                AppMsg::TodoMutated(updated) => {
                    if let Some(doc) = self.doc.as_mut()
                        && doc.path == updated.path
                        && !doc.dirty
                    {
                        self.install_page_doc(updated);
                    }
                    self.refresh_pages();
                    self.refresh_tags();
                    self.refresh_todos();
                    self.refresh_home_todos();
                }
                AppMsg::CalendarLoaded {
                    status,
                    preferences,
                    sources,
                    events,
                } => {
                    self.calendar.status = status;
                    self.calendar.preferences = preferences;
                    self.calendar.sources = sources;
                    self.calendar.events = events;
                    self.calendar.syncing = false;
                }
                AppMsg::EventNoteOpened(page) => {
                    self.bump_pages_mutation();
                    self.set_last_open(page.path.as_str());
                    self.record_recent(page.path.as_str());
                    let nav_path = page.path.clone();
                    self.install_page_doc(page);
                    self.active_view = ActiveView::Editor;
                    self.record_nav(NavLocation::Page(nav_path));
                    self.refresh_pages();
                    self.refresh_folders();
                    self.refresh_calendar();
                }
                AppMsg::DailyNoteOpened {
                    request,
                    page,
                    created,
                } => {
                    if created {
                        self.bump_pages_mutation();
                        self.refresh_pages();
                        self.refresh_tags();
                        self.refresh_folders();
                    } else {
                        self.refresh_tags();
                    }
                    if request != self.page_request {
                        continue;
                    }
                    self.pending_sheet_target = None;
                    self.set_last_open(page.path.as_str());
                    self.record_recent(page.path.as_str());
                    let nav_path = page.path.clone();
                    self.install_page_doc(page);
                    self.active_view = ActiveView::Editor;
                    self.record_nav(NavLocation::Page(nav_path));
                    self.refresh_home_todos();
                    if self.backlinks_open {
                        self.refresh_backlinks();
                    }
                }
                AppMsg::TemplatesLoaded {
                    templates,
                    preferences,
                } => {
                    self.templates = templates;
                    self.template_preferences = preferences;
                    let mut pending_select = None;
                    if let Some(modal) = self.template_modal.as_mut() {
                        modal.loading = false;
                        modal.error = None;
                        if modal.selected >= self.templates.len() {
                            modal.selected = 0;
                        }
                        pending_select = modal.pending_select.take();
                    }
                    if let Some(pending) = pending_select {
                        if let Some(idx) = self.templates.iter().position(|t| t.path == pending)
                            && let Some(template) = self.templates.get(idx).cloned()
                            && let Some(modal) = self.template_modal.as_mut()
                        {
                            modal.selected = idx;
                            modal
                                .dest
                                .replace_text(template_modal::default_template_dest(&template));
                        }
                    } else if let Some(modal) = self.template_modal.as_mut()
                        && modal.dest.text.trim().is_empty()
                        && let Some(template) = self.templates.get(modal.selected)
                    {
                        modal
                            .dest
                            .replace_text(template_modal::default_template_dest(template));
                    }
                }
                AppMsg::TemplatesLoadFailed(message) => {
                    if let Some(modal) = self.template_modal.as_mut() {
                        modal.loading = false;
                        modal.error = Some(message);
                    }
                }
                AppMsg::StarterTemplateCreated(page) => {
                    if let Some(modal) = self.template_modal.as_mut() {
                        modal.pending_select = Some(page.path.clone());
                        modal.loading = true;
                        modal.error = None;
                    }
                    self.refresh_pages();
                    self.refresh_folders();
                    self.refresh_templates();
                }
                AppMsg::TemplateApplied(page) => {
                    self.bump_pages_mutation();
                    self.pending_sheet_target = None;
                    self.set_last_open(page.path.as_str());
                    self.record_recent(page.path.as_str());
                    self.install_page_doc(page);
                    self.active_view = ActiveView::Editor;
                    self.refresh_pages();
                    self.refresh_folders();
                    self.refresh_tags();
                    self.refresh_home_todos();
                    if self.backlinks_open {
                        self.refresh_backlinks();
                    }
                }
                AppMsg::QuickCaptured(result) => match result {
                    Ok(path) => {
                        self.capture_modal = None;
                        self.status_notice = Some(format!("Captured to {}", path.as_str()));
                        self.bump_pages_mutation();
                        self.refresh_pages();
                        self.refresh_folders();
                        self.refresh_tags();
                        self.refresh_todos();
                        self.refresh_home_todos();
                        let reload_open = self.doc.as_ref().is_some_and(|doc| {
                            doc.path == path && !doc.dirty && !doc.save_in_flight
                        });
                        if reload_open {
                            self.reload_page_if_clean(path.as_str());
                        }
                    }
                    Err(message) => {
                        if let Some(modal) = self.capture_modal.as_mut() {
                            modal.saving = false;
                            modal.error = Some(message);
                        } else {
                            self.status_notice = Some(format!("capture failed: {message}"));
                        }
                    }
                },
                AppMsg::TrashLoaded(items) => {
                    self.trash.items = items;
                    self.trash.loaded = true;
                    if let Some(conflict) = &self.trash.conflict
                        && !self.trash.items.iter().any(|item| item.id == conflict.id)
                    {
                        self.trash.conflict = None;
                    }
                }
                AppMsg::TrashRestored(outcome) => {
                    self.trash.busy_id = None;
                    self.trash.conflict = None;
                    self.trash.error = None;
                    self.trash.pending_confirm = None;
                    self.trash.confirm_busy = false;
                    self.trash.confirm_error = None;
                    if outcome.page.is_some() {
                        self.bump_pages_mutation();
                    } else if outcome.spreadsheet.is_some() {
                        self.bump_spreadsheets_mutation();
                    }
                    self.refresh_trash();
                    self.refresh_pages();
                    self.refresh_tags();
                    self.refresh_spreadsheets();
                    self.refresh_folders();
                    self.refresh_home_todos();
                    if let Some(page) = outcome.page {
                        self.page_request += 1;
                        self.pending_sheet_target = None;
                        self.set_last_open(page.path.as_str());
                        self.record_recent(page.path.as_str());
                        let nav_path = page.path.clone();
                        self.install_page_doc(page);
                        self.active_view = ActiveView::Editor;
                        self.record_nav(NavLocation::Page(nav_path));
                        if self.backlinks_open {
                            self.refresh_backlinks();
                        }
                    } else if let Some(summary) = outcome.spreadsheet {
                        self.open_spreadsheet(summary.path);
                    }
                }
                AppMsg::TrashRestoreConflict { id, message } => {
                    self.trash.busy_id = None;
                    self.trash.conflict = Some(TrashConflict { id, message });
                }
                AppMsg::TrashDeleted(id) => {
                    self.trash.items.retain(|item| item.id != id);
                    if self
                        .trash
                        .conflict
                        .as_ref()
                        .is_some_and(|conflict| conflict.id == id)
                    {
                        self.trash.conflict = None;
                    }
                    self.trash.pending_confirm = None;
                    self.trash.confirm_busy = false;
                    self.trash.confirm_error = None;
                    self.refresh_trash();
                }
                AppMsg::TrashEmptied(_deleted) => {
                    self.trash.items.clear();
                    self.trash.conflict = None;
                    self.trash.pending_confirm = None;
                    self.trash.confirm_busy = false;
                    self.trash.confirm_error = None;
                    self.refresh_trash();
                }
                AppMsg::TrashError(message) => {
                    self.trash.busy_id = None;
                    if self.trash.pending_confirm.is_some() {
                        self.trash.confirm_busy = false;
                        self.trash.confirm_error = Some(message);
                    } else {
                        self.trash.error = Some(message);
                    }
                }
                AppMsg::GraphLoaded(graph) => {
                    self.graph.graph = graph;
                    self.graph.loading = false;
                    self.recompute_graph_layout();
                }
                AppMsg::GraphLoadFailed(_message) => {
                    self.graph.loading = false;
                }
                AppMsg::BacklinksLoaded { item, bundle } => {
                    let matches = match &item {
                        VaultItemPath::Page(path) => {
                            self.active_view == ActiveView::Editor
                                && self.doc.as_ref().is_some_and(|d| d.path == *path)
                        }
                        VaultItemPath::Spreadsheet(path) => {
                            self.active_view == ActiveView::Spreadsheet
                                && self.spreadsheet.path.as_ref() == Some(path)
                        }
                    };
                    if matches {
                        self.backlinks.for_path = item.as_page().cloned();
                        self.backlinks.for_item = Some(item);
                        self.backlinks.backlinks = bundle.backlinks;
                        self.backlinks.outgoing = bundle.outgoing;
                    }
                }
                AppMsg::PairStarted(info) => {
                    self.pair_modal.active_pair = Some(info);
                    self.pair_modal.pair_started_at = Some(Instant::now());
                    if !self.pair_modal.connect_tab {
                        self.pair_modal.status_msg = None;
                    }
                }
                AppMsg::DevicesLoaded(devices) => {
                    self.pair_modal.devices = devices;
                }
                AppMsg::DeviceRevoked(id) => {
                    if let Some(dev) = self.pair_modal.devices.iter_mut().find(|d| d.id == id) {
                        dev.revoked = true;
                    }
                    self.refresh_devices();
                }
                AppMsg::RemoteConnected {
                    url,
                    token,
                    device_id,
                } => {
                    self.start_remote_switch(url, token, device_id);
                }
                AppMsg::RemoteConnectedApply {
                    url,
                    token,
                    device_id,
                } => {
                    self.apply_remote_switch(url, token, device_id);
                }
                AppMsg::VaultSwitched {
                    target_path,
                    server_handle,
                    client,
                    url,
                    settings,
                } => {
                    self.apply_vault_switched(target_path, *server_handle, *client, url, *settings);
                }
                AppMsg::VaultSwitchFailed {
                    error,
                    restored_server,
                } => {
                    self.apply_vault_switch_failed(error, restored_server.map(|server| *server));
                }
                AppMsg::PairError(msg) => {
                    self.pair_modal.status_msg = Some(msg);
                }
                AppMsg::AttachmentUploaded {
                    page_path,
                    anchor_block_id,
                    attachment,
                    default_alt,
                } => {
                    let mut inserted = false;
                    if let Some(doc) = self.doc.as_mut()
                        && doc.path == page_path
                    {
                        let insert_idx = anchor_block_id
                            .as_ref()
                            .and_then(|id| doc.blocks.iter().position(|b| b.id == *id))
                            .map_or(doc.blocks.len(), |pos| pos + 1);
                        let alt = default_alt
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| attachment.path.file_stem().to_owned());
                        let block = if attachment.is_image {
                            EditorBlock {
                                id: doc.fresh_block_id(),
                                indent: 0,
                                kind: EditorBlockKind::Image {
                                    alt: alt.clone(),
                                    url: attachment.path.as_str().to_owned(),
                                },
                                edit: TextEdit::new(alt).rich(),
                            }
                        } else {
                            let snippet = attachment.markdown_snippet();
                            EditorBlock {
                                id: doc.fresh_block_id(),
                                indent: 0,
                                kind: EditorBlockKind::Paragraph,
                                edit: markdown_to_text_edit(&snippet),
                            }
                        };
                        doc.blocks.insert(insert_idx, block);
                        doc.focused_block = insert_idx.min(doc.blocks.len().saturating_sub(1));
                        doc.slash_menu = None;
                        doc.wikilink_menu = None;
                        doc.mark_dirty();
                        inserted = true;
                    }
                    if inserted {
                        self.flush_save(false);
                        self.ensure_doc_images_loaded();
                    }
                }
                AppMsg::AttachmentBytesLoaded { key, bytes } => {
                    self.store_attachment_image(key, bytes);
                }
                AppMsg::AttachmentLoadFailed { key, message } => {
                    self.loaded_images
                        .insert(key, AttachmentImageState::Error(message));
                }
                AppMsg::SheetEmbedLoaded {
                    generation,
                    block_id,
                    result,
                } => {
                    let still_present = generation == self.sheet_embed_generation
                        && self.doc.as_ref().is_some_and(|doc| {
                            doc.blocks.iter().any(|block| {
                                block.id == block_id
                                    && matches!(
                                        &block.kind,
                                        EditorBlockKind::RawExtension { kind, .. }
                                            if kind == "rain-sheet"
                                    )
                            })
                        });
                    if still_present {
                        let state = match result {
                            Ok(data) => SheetEmbedState::Loaded {
                                spreadsheet_path: data.spreadsheet_path,
                                sheet_name: data.sheet_name,
                                columns: data.columns,
                                rows: data.rows,
                            },
                            Err(message) => SheetEmbedState::Error(message),
                        };
                        self.sheet_embeds.insert(block_id, state);
                    }
                }
                AppMsg::QueryEmbedLoaded {
                    generation,
                    block_id,
                    result,
                } => {
                    let still_present = generation == self.query_embed_generation
                        && self.doc.as_ref().is_some_and(|doc| {
                            doc.blocks.iter().any(|block| {
                                block.id == block_id
                                    && matches!(
                                        &block.kind,
                                        EditorBlockKind::RawExtension { kind, .. }
                                            if kind == "rain-query"
                                    )
                            })
                        });
                    if still_present {
                        let state = match result {
                            Ok(data) => QueryEmbedState::Loaded {
                                columns: data.columns,
                                rows: data.rows,
                                rollups: data.rollups,
                                rollup_ops: data.rollup_ops,
                            },
                            Err(message) => QueryEmbedState::Error(message),
                        };
                        self.query_embeds.insert(block_id, state);
                    }
                }
                AppMsg::SettingsPrefsLoaded {
                    generation,
                    daily_folder,
                    calendar_folder,
                    templates_folder,
                    daily_template,
                    event_template,
                    error,
                } => {
                    if let Some(modal) = self.settings_modal.as_mut()
                        && modal.prefs_generation == generation
                    {
                        modal.loading_prefs = false;
                        if let Some(folder) = daily_folder {
                            modal.daily_folder_input.replace_text(&folder);
                        }
                        if let Some(folder) = calendar_folder {
                            modal.calendar_folder_input.replace_text(&folder);
                            self.calendar.preferences.events_folder = folder.clone();
                            self.calendar.events_folder_edit.replace_text(&folder);
                        }
                        if let Some(folder) = templates_folder {
                            modal.templates_folder_input.replace_text(&folder);
                            self.template_preferences.folder = folder;
                            self.template_preferences.daily_template = daily_template.clone();
                            self.template_preferences.event_template = event_template.clone();
                            modal
                                .daily_template_input
                                .replace_text(daily_template.as_deref().unwrap_or(""));
                            modal
                                .event_template_input
                                .replace_text(event_template.as_deref().unwrap_or(""));
                        }
                        if let Some(err) = error
                            && modal.error_msg.is_none()
                            && modal.status_msg.is_none()
                        {
                            modal.error_msg =
                                Some(format!("Could not load folder settings: {err}"));
                        }
                    }
                }
                AppMsg::SettingsFoldersSaved { result } => match result {
                    Ok(saved) => {
                        let SavedFolderPreferences {
                            daily,
                            calendar,
                            templates,
                        } = saved;
                        self.calendar.preferences = calendar.clone();
                        self.calendar
                            .events_folder_edit
                            .replace_text(&calendar.events_folder);
                        self.template_preferences = templates.clone();
                        if let Some(modal) = self.settings_modal.as_mut() {
                            modal.saving = false;
                            modal.error_msg = None;
                            modal.status_msg = Some("Settings saved".to_owned());
                            modal.daily_folder_input.replace_text(&daily.folder);
                            modal
                                .calendar_folder_input
                                .replace_text(&calendar.events_folder);
                            modal.templates_folder_input.replace_text(&templates.folder);
                            modal
                                .daily_template_input
                                .replace_text(templates.daily_template.as_deref().unwrap_or(""));
                            modal
                                .event_template_input
                                .replace_text(templates.event_template.as_deref().unwrap_or(""));
                        }
                    }
                    Err(message) => {
                        if let Some(modal) = self.settings_modal.as_mut() {
                            modal.saving = false;
                            modal.status_msg = None;
                            modal.error_msg = Some(format!("Could not save folders: {message}"));
                        }
                    }
                },
                AppMsg::GitStatusLoaded(result) => {
                    if let Some(modal) = self.settings_modal.as_mut() {
                        modal.git.busy = false;
                        match result {
                            Ok(status) => {
                                modal.git.status = Some(status);
                                modal.git.error = None;
                            }
                            Err(message) => {
                                modal.git.message = None;
                                modal.git.error = Some(message);
                            }
                        }
                    }
                }
                AppMsg::GitCommitted(result) => {
                    let mut refresh_status = false;
                    if let Some(modal) = self.settings_modal.as_mut() {
                        modal.git.busy = false;
                        match result {
                            Ok(committed) => {
                                modal.git.error = None;
                                modal.git.message = Some(committed.summary.clone());
                                modal.git.commit_msg.replace_text("");
                                if let Some(commit) = committed.commit
                                    && let Some(status) = modal.git.status.as_mut()
                                {
                                    status.recent_commits.insert(0, commit);
                                    status.recent_commits.truncate(10);
                                    status.modified_count = 0;
                                    status.untracked_count = 0;
                                    refresh_status = true;
                                }
                            }
                            Err(message) => {
                                modal.git.message = None;
                                modal.git.error = Some(message);
                            }
                        }
                    }
                    if refresh_status {
                        self.refresh_git_status();
                    }
                }
                AppMsg::GitSynced(result) => {
                    let mut refresh_vault = false;
                    if let Some(modal) = self.settings_modal.as_mut() {
                        modal.git.busy = false;
                        match result {
                            Ok(synced) => {
                                modal.git.error = None;
                                modal.git.message = Some(synced.summary);
                                modal.git.status = Some(synced.status);
                                refresh_vault = true;
                            }
                            Err(message) => {
                                modal.git.message = None;
                                modal.git.error = Some(message);
                            }
                        }
                    }
                    if refresh_vault {
                        self.refresh_all();
                    }
                }
                AppMsg::UpdateCheckFinished(result) => {
                    self.update_state.checking = false;
                    let manual = self.update_state.manual_check;
                    self.update_state.manual_check = false;
                    match result {
                        Ok(Some(update)) => {
                            self.update_state.last_checked_status =
                                Some(format!("Update available: v{}", update.version));
                            let dismissed = self
                                .settings
                                .dismissed_update_version
                                .as_deref()
                                .is_some_and(|version| version == update.version);
                            if manual || !dismissed {
                                self.update_state.available = Some(update);
                            }
                        }
                        Ok(None) => {
                            self.update_state.available = None;
                            self.update_state.last_checked_status =
                                Some(format!("Up to date (v{CURRENT_VERSION})"));
                        }
                        Err(error) => {
                            self.update_state.last_checked_status =
                                Some(format!("Update check failed: {error}"));
                        }
                    }
                }
                AppMsg::UpdateInstallProgress(phase) => {
                    let ready = matches!(phase, UpdateInstallPhase::ReadyToRelaunch { .. });
                    if let UpdateInstallPhase::ReadyToRelaunch { summary } = &phase {
                        self.update_state.last_checked_status = Some(summary.clone());
                    }
                    self.update_state.install_phase = phase;
                    if ready {
                        self.request_quit_for_update();
                    }
                }
                AppMsg::SplitPaneLoaded {
                    generation,
                    target,
                    content,
                } => {
                    if generation == self.split_request
                        && self.split_pane.open
                        && self.split_pane.target.as_ref() == Some(&target)
                    {
                        self.split_pane.content = Some(content);
                    }
                }
                AppMsg::ActivityLoaded(result) => {
                    if let Some(modal) = self.history_modal.as_mut() {
                        modal.loading = false;
                        match result {
                            Ok(entries) => {
                                modal.entries = entries;
                                modal.error = None;
                            }
                            Err(message) => {
                                modal.error = Some(message);
                            }
                        }
                    }
                }
                AppMsg::PageHistoryLoaded { path, result } => {
                    let active = self.doc.as_ref().is_some_and(|doc| doc.path == path);
                    let mut fetch_diff = None;
                    if active && let Some(modal) = self.history_modal.as_mut() {
                        modal.loading = false;
                        match result {
                            Ok(snapshots) => {
                                modal.snapshots = snapshots;
                                modal.error = None;
                                let keep = modal
                                    .selected_snapshot
                                    .as_ref()
                                    .is_some_and(|id| modal.snapshots.iter().any(|s| &s.id == id));
                                if !keep {
                                    modal.selected_snapshot =
                                        modal.snapshots.first().map(|s| s.id.clone());
                                    modal.diff = None;
                                }
                                if let Some(id) = modal.selected_snapshot.clone() {
                                    fetch_diff = Some((path.clone(), id));
                                }
                            }
                            Err(message) => {
                                modal.snapshots.clear();
                                modal.selected_snapshot = None;
                                modal.diff = None;
                                modal.error = Some(message);
                            }
                        }
                    }
                    if let Some((path, id)) = fetch_diff {
                        self.spawn_page_diff_fetch(path, id);
                    }
                }
                AppMsg::PageHistoryDiffLoaded {
                    path,
                    snapshot_id,
                    result,
                } => {
                    let active = self.doc.as_ref().is_some_and(|doc| doc.path == path);
                    if active
                        && let Some(modal) = self.history_modal.as_mut()
                        && modal.selected_snapshot.as_deref() == Some(snapshot_id.as_str())
                    {
                        modal.loading = false;
                        match result {
                            Ok(diff) => {
                                modal.diff = Some(diff);
                                modal.error = None;
                            }
                            Err(message) => {
                                modal.diff = None;
                                modal.error = Some(message);
                            }
                        }
                    }
                }
                AppMsg::PageSnapshotRestored { result, .. } => match result {
                    Ok(page) => {
                        if let Some(modal) = self.history_modal.as_mut() {
                            modal.restoring = false;
                            modal.error = None;
                            modal.status = Some("Restored snapshot".to_owned());
                            modal.selected_snapshot = None;
                            modal.diff = None;
                        }
                        self.bump_pages_mutation();
                        self.page_request += 1;
                        self.pending_sheet_target = None;
                        self.set_last_open(page.path.as_str());
                        self.record_recent(page.path.as_str());
                        let nav_path = page.path.clone();
                        self.install_page_doc(page);
                        self.active_view = ActiveView::Editor;
                        self.record_nav(NavLocation::Page(nav_path));
                        self.refresh_pages();
                        self.refresh_tags();
                        self.refresh_home_todos();
                        if self.backlinks_open {
                            self.refresh_backlinks();
                        }
                        if self.history_modal.is_some() {
                            if let Some(modal) = self.history_modal.as_mut() {
                                modal.loading = true;
                            }
                            if let Some(modal_path) = self.doc.as_ref().map(|doc| doc.path.clone())
                            {
                                self.spawn_page_history_fetch(modal_path);
                            }
                            let client = self.client.clone();
                            let tx = self.msg_tx.clone();
                            let waker = self.waker.clone();
                            self.rt.spawn(async move {
                                let result = client
                                    .list_activity(Some(100))
                                    .await
                                    .map_err(|error| error.to_string());
                                let _ = tx.send(AppMsg::ActivityLoaded(result));
                                if let Some(waker) = waker {
                                    waker();
                                }
                            });
                        }
                    }
                    Err(message) => {
                        if let Some(modal) = self.history_modal.as_mut() {
                            modal.restoring = false;
                            modal.error = Some(message);
                        }
                    }
                },
                AppMsg::PageClipped(result) => match result {
                    Ok(page) => {
                        self.clip_modal = None;
                        self.bump_pages_mutation();
                        self.pending_sheet_target = None;
                        let title = page.title.clone();
                        self.set_last_open(page.path.as_str());
                        self.record_recent(page.path.as_str());
                        let nav_path = page.path.clone();
                        self.install_page_doc(page);
                        self.active_view = ActiveView::Editor;
                        self.record_nav(NavLocation::Page(nav_path));
                        self.refresh_pages();
                        self.refresh_folders();
                        self.refresh_tags();
                        self.refresh_home_todos();
                        if self.backlinks_open {
                            self.refresh_backlinks();
                        }
                        self.status_notice = Some(format!("Clipped {title}"));
                    }
                    Err(message) => {
                        if let Some(modal) = self.clip_modal.as_mut() {
                            modal.clipping = false;
                            modal.error = Some(message);
                        }
                    }
                },
                AppMsg::MarkdownImportPlanned(result) => {
                    if let Some(modal) = self.import_md_modal.as_mut() {
                        modal.busy = false;
                        match result {
                            Ok(plan) => {
                                modal.plan = Some(plan);
                                modal.error = None;
                            }
                            Err(message) => {
                                modal.plan = None;
                                modal.error = Some(message);
                            }
                        }
                    }
                }
                AppMsg::MarkdownImportFinished(result) => match result {
                    Ok(summary) => {
                        let page_count = summary.imported_pages.len();
                        let attachment_count = summary.imported_attachments.len();
                        if let Some(modal) = self.import_md_modal.as_mut() {
                            modal.busy = false;
                            modal.error = None;
                            modal.plan = None;
                            modal.result = Some(summary);
                        }
                        self.bump_pages_mutation();
                        self.refresh_pages();
                        self.refresh_folders();
                        self.refresh_tags();
                        self.refresh_home_todos();
                        if self.backlinks_open {
                            self.refresh_backlinks();
                        }
                        self.status_notice = Some(format!(
                            "Imported {page_count} pages and {attachment_count} attachments"
                        ));
                    }
                    Err(message) => {
                        if let Some(modal) = self.import_md_modal.as_mut() {
                            modal.busy = false;
                            modal.error = Some(message);
                        }
                    }
                },
                AppMsg::Notice(msg) => {
                    if let Some(doc) = self.doc.as_mut() {
                        doc.save_in_flight = false;
                        if msg.starts_with("save failed:") {
                            doc.dirty = true;
                        }
                    }
                    self.status_notice = Some(msg);
                }
            }
        }
        if self.advance_pending_sheet_load() {
            changed = true;
        }
        if self.ensure_doc_images_loaded() {
            changed = true;
        }
        changed
    }

    /// Global key shortcut handler.
    pub fn handle_global_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.renaming_item.is_some() && ev.key == Key::Enter {
            sidebar::submit_rename_bar(self);
            return true;
        }
        if ev.key == Key::Escape {
            if self.sidebar_menu.is_some() {
                self.sidebar_menu = None;
                return true;
            }
            if self.capture_modal.is_some() {
                self.close_capture_modal();
                return true;
            }
            if self.history_modal.is_some() {
                self.close_history_modal();
                return true;
            }
            if self.settings_modal.is_some() {
                self.close_settings_modal();
                return true;
            }
            if self.active_view == ActiveView::Editor
                && self
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.selected_blocks.is_some())
            {
                if let Some(doc) = self.doc.as_mut() {
                    doc.clear_block_selection();
                }
                return true;
            }
            if self.link_popover.is_some() && self.active_view == ActiveView::Editor {
                self.cancel_link_popover(tx);
            } else if self.find.open
                && self.active_view == ActiveView::Editor
                && !self.has_modal_overlay()
            {
                self.close_find_bar(tx);
            } else {
                self.close_overlays();
            }
            return true;
        }
        if self.active_view == ActiveView::Editor
            && !self.has_modal_overlay()
            && !ev.mods.cmd
            && !ev.mods.alt
            && !ev.mods.ctrl
            && self
                .doc
                .as_ref()
                .is_some_and(|doc| doc.selected_blocks.is_some())
        {
            if ev.key == Key::Tab {
                let delta = if ev.mods.shift { -1 } else { 1 };
                self.indent_selected_editor_blocks(delta);
                return true;
            }
            if matches!(ev.key, Key::Backspace | Key::Delete) {
                return self.delete_selected_editor_blocks(tx);
            }
        }
        let ch = match &ev.key {
            Key::Command(c) => Some(c.to_ascii_lowercase()),
            Key::Text(t) if ev.mods.cmd && t.chars().count() == 1 => {
                t.chars().next().map(|c| c.to_ascii_lowercase())
            }
            _ => None,
        };
        let Some(c) = ch else {
            return false;
        };
        if self.active_view == ActiveView::Editor
            && !self.has_modal_overlay()
            && !ev.mods.alt
            && !ev.mods.ctrl
            && c == 'a'
            && ev.mods.shift
        {
            return self.doc.as_mut().is_some_and(select_all_blocks);
        }
        if self.active_view == ActiveView::Editor
            && !self.has_modal_overlay()
            && !ev.mods.alt
            && !ev.mods.ctrl
            && self
                .doc
                .as_ref()
                .is_some_and(|doc| doc.selected_blocks.is_some())
        {
            if c == 'c' && !ev.mods.shift {
                return self.copy_selected_editor_blocks(tx);
            }
            if c == 'x' && !ev.mods.shift {
                self.copy_selected_editor_blocks(tx);
                return self.delete_selected_editor_blocks(tx);
            }
        }
        if c == 'f'
            && !ev.mods.shift
            && self.active_view == ActiveView::Editor
            && self.doc.is_some()
        {
            self.open_find_bar(ev.mods.alt, tx);
            return true;
        }
        if c == 'g' && self.find.open && self.active_view == ActiveView::Editor {
            let delta = if ev.mods.shift { -1 } else { 1 };
            self.step_find(delta, tx);
            return true;
        }
        if c == 'l' && !ev.mods.shift && self.active_view == ActiveView::Editor {
            return self.open_link_popover(tx);
        }
        if !self.has_modal_overlay()
            && !ev.mods.alt
            && !ev.mods.ctrl
            && !ev.mods.shift
            && let Some(digit) = c.to_digit(10)
            && (1..=9).contains(&digit)
        {
            let index = digit as usize - 1;
            if index < self.workspace_tabs.tabs.len() {
                self.select_tab(index);
                return true;
            }
        }
        match (c, ev.mods.shift) {
            ('n', false) => {
                self.create_untitled_page();
                true
            }
            ('n', true) => {
                if self.capture_modal.is_none() {
                    self.open_capture_modal();
                }
                true
            }
            ('s', false) => {
                self.flush_save(false);
                true
            }
            ('\\', false) => {
                if !self.has_modal_overlay()
                    && matches!(
                        self.active_view,
                        ActiveView::Editor | ActiveView::Spreadsheet
                    )
                {
                    self.toggle_split_view();
                } else {
                    let next = !self.sidebar_open;
                    self.set_sidebar_open(next);
                }
                true
            }
            ('w', false) => {
                if !self.has_modal_overlay()
                    && matches!(
                        self.active_view,
                        ActiveView::Editor | ActiveView::Spreadsheet
                    )
                {
                    self.close_active_tab();
                    true
                } else {
                    false
                }
            }
            ('z', false) => {
                if self.active_view == ActiveView::Spreadsheet {
                    return true;
                }
                self.undo_active_doc()
            }
            ('z', true) => {
                if self.active_view == ActiveView::Spreadsheet {
                    return true;
                }
                self.redo_active_doc()
            }
            ('k', false) => {
                if self.palette_open {
                    self.palette_open = false;
                } else {
                    self.open_palette();
                }
                true
            }
            (',', false) => {
                if self.settings_modal.is_some() {
                    self.close_settings_modal();
                } else {
                    self.open_settings_modal();
                }
                true
            }
            ('b', true) => {
                self.toggle_backlinks();
                true
            }
            ('g', true) => {
                self.open_graph_view(false);
                true
            }
            ('0', false) => {
                self.open_home_view();
                true
            }
            ('[', false) => {
                self.navigate_back();
                true
            }
            (']', false) => {
                self.navigate_forward();
                true
            }
            ('d', false) => {
                self.open_daily_note(None);
                true
            }
            ('1', false) => {
                self.active_view = ActiveView::Editor;
                true
            }
            ('2', false) => {
                self.open_todos_view();
                true
            }
            ('3', false) => {
                self.open_calendar_view();
                true
            }
            ('4', false) => {
                self.open_trash_view();
                true
            }
            ('v', true) => {
                self.open_database_views();
                true
            }
            ('h', true) => {
                self.open_history_modal(HistoryModalTab::Activity);
                true
            }
            ('p', true) => {
                if self.pair_modal_open {
                    self.pair_modal_open = false;
                } else {
                    self.open_pair_modal();
                }
                true
            }
            ('u', true) => {
                self.open_clip_modal();
                true
            }
            ('i', true) => {
                self.request_import();
                true
            }
            ('e', true) => {
                if self.export_applicable() {
                    self.request_export();
                }
                true
            }
            ('t', true) => {
                self.cycle_theme_preset();
                true
            }
            _ => false,
        }
    }

    /// Extracts wikilink target from a Rune pill ID (`"wikilink:<target>"`).
    #[must_use]
    pub fn wikilink_target_of_pill(pill_id: &str) -> Option<&str> {
        pill_id.strip_prefix(WIKILINK_PILL_PREFIX)
    }
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return std::env::var_os("HOME").map_or_else(|| PathBuf::from(trimmed), PathBuf::from);
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn has_uri_scheme(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((scheme, _)) = trimmed.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn trash_restore_conflict(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Server { status: 409, .. }
            | ClientError::Conflict { .. }
            | ClientError::SpreadsheetConflict { .. }
    ) || error.to_string().contains("already exists")
}

fn resolve_remote_token(
    vault_path: &Path,
    token_override: Option<&str>,
    settings: &AppSettings,
) -> Result<String, String> {
    if let Some(t) = token_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(t.to_owned());
    }
    if let Ok(env) = std::env::var("RAIN_TOKEN")
        && !env.trim().is_empty()
    {
        return Ok(env.trim().to_owned());
    }
    if let Ok(raw) = fs::read_to_string(vault_path.join(".rain").join("local.token"))
        && !raw.trim().is_empty()
    {
        return Ok(raw.trim().to_owned());
    }
    if let Some(t) = settings
        .remote_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(t.to_owned());
    }
    Err("missing bearer token for remote server".to_owned())
}

async fn try_discover_local(vault_path: &Path, token_override: Option<&str>) -> Option<RainClient> {
    let raw = fs::read_to_string(vault_path.join(".rain").join("server.json")).ok()?;
    let info: ServerDiscoveryInfo = serde_json::from_str(&raw).ok()?;
    let token = token_override.map(str::to_owned).or_else(|| {
        fs::read_to_string(vault_path.join(".rain").join("local.token"))
            .ok()
            .map(|s| s.trim().to_owned())
    })?;
    let client = RainClient::new(info.url, token);
    tokio::time::timeout(Duration::from_millis(400), client.health())
        .await
        .ok()?
        .ok()?;
    Some(client)
}

fn parse_capture_query_tags(raw: &str) -> Result<Vec<String>, String> {
    let mut tags = Vec::new();
    for token in raw.split(|ch: char| ch == ',' || ch.is_whitespace()) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let Some(tag) = normalize_tag(token) else {
            return Err(format!("Invalid tag '{token}'"));
        };
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    Ok(tags)
}

fn append_capture_tags(text: &str, tags: &[String]) -> String {
    if tags.is_empty() {
        return text.to_owned();
    }
    let existing = extract_tags(text);
    let mut suffix = String::new();
    for tag in tags {
        if existing.contains(tag) {
            continue;
        }
        if !suffix.is_empty() {
            suffix.push(' ');
        }
        suffix.push('#');
        suffix.push_str(tag);
    }
    if suffix.is_empty() {
        return text.to_owned();
    }
    if text.is_empty() {
        suffix
    } else {
        format!("{text} {suffix}")
    }
}

fn build_capture_blocks(raw_text: &str, is_todo: bool, tags: &[String]) -> Vec<Block> {
    if is_todo {
        let mut blocks = Vec::new();
        for line in raw_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let text = append_capture_tags(line, tags);
            let id = format!("capture-{}", blocks.len());
            blocks.push(Block {
                id,
                indent: 0,
                kind: BlockKind::Todo {
                    checked: false,
                    text,
                },
            });
        }
        return blocks;
    }
    let text = append_capture_tags(raw_text, tags);
    let path = PagePath::new("capture.md").expect("static capture path is valid");
    let page = parse_markdown(path, PageRevision::new(1), &text);
    page.blocks
        .into_iter()
        .enumerate()
        .map(|(index, mut block)| {
            block.id = format!("capture-{index}");
            block
        })
        .collect()
}

async fn append_captured_blocks(
    client: &RainClient,
    destination: CaptureDestination,
    inbox_path: Option<PagePath>,
    custom_path: Option<PagePath>,
    blocks: &[Block],
) -> Result<PagePath, String> {
    match destination {
        CaptureDestination::Today => {
            let response = client
                .open_or_create_daily_note(None)
                .await
                .map_err(|e| e.to_string())?;
            let path = response.page.path;
            client
                .append_blocks(&path, blocks, None)
                .await
                .map_err(|e| e.to_string())?;
            Ok(path)
        }
        CaptureDestination::Inbox | CaptureDestination::CustomPage => {
            let path = match destination {
                CaptureDestination::Inbox => {
                    inbox_path.ok_or_else(|| "missing Inbox destination path".to_owned())?
                }
                CaptureDestination::CustomPage => {
                    custom_path.ok_or_else(|| "missing custom destination path".to_owned())?
                }
                CaptureDestination::Today => unreachable!("matched non-Today destination"),
            };
            match client.append_blocks(&path, blocks, None).await {
                Ok(_) => Ok(path),
                Err(ClientError::NotFound(_)) => {
                    client
                        .create_page(&path, None, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    client
                        .append_blocks(&path, blocks, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(path)
                }
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

fn setup(app: &mut RainApp, waker: Waker) {
    static WARMED: std::sync::Once = std::sync::Once::new();
    WARMED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("rain-downloads-dir".to_owned())
            .spawn(crate::sheet_files::warm_downloads_dir);
    });
    app.attach_waker(waker);
    app.start_ws_forwarder();
    app.check_for_updates(false);
}

fn poll(app: &mut RainApp, _now_s: f64, tx: &mut Tx) -> bool {
    if app.spreadsheet.sheet_region != app.sheet_region {
        app.spreadsheet.sheet_region = app.sheet_region;
        if app.spreadsheet.path.is_some()
            && app.spreadsheet.edit.mode == crate::spreadsheet_edit::EditMode::Select
        {
            app.spreadsheet.sync_edit_to_selection();
        }
    }
    let mut changed = false;
    if app.pending_startup_capture {
        app.pending_startup_capture = false;
        app.open_capture_modal();
        changed = true;
    }
    if let Some(raw_url) = app.pending_startup_deep_link.take() {
        app.handle_deep_link(&raw_url, tx);
        changed = true;
    }
    if app.drain_messages() {
        changed = true;
    }
    if app.sync_graph_filter() {
        changed = true;
    }
    if (app.active_view != ActiveView::Editor || app.doc.is_none())
        && (app.find.open || !app.find.matches.is_empty())
    {
        *app.find = FindReplaceState::default();
        changed = true;
    }
    let is_dark = app.effective_is_dark();
    if app
        .doc
        .as_ref()
        .is_some_and(|doc| doc.highlight_dark != Some(is_dark))
    {
        app.refresh_code_highlights();
        changed = true;
    }
    if app
        .copied_code_block
        .as_ref()
        .is_some_and(|(_, at)| at.elapsed() >= COPY_FEEDBACK_DURATION)
    {
        app.copied_code_block = None;
        changed = true;
    }
    if app.code_lang_picker.as_ref().is_some_and(|picker| {
        !app.doc.as_ref().is_some_and(|doc| {
            doc.blocks
                .iter()
                .any(|b| b.id == picker.block_id && matches!(b.kind, EditorBlockKind::Code { .. }))
        })
    }) {
        app.code_lang_picker = None;
        changed = true;
    }
    if app.link_popover.as_ref().is_some_and(|popover| {
        !app.doc.as_ref().is_some_and(|doc| {
            doc.blocks.iter().any(|b| {
                b.id == popover.block_id
                    && matches!(
                        b.kind,
                        EditorBlockKind::Paragraph
                            | EditorBlockKind::Heading { .. }
                            | EditorBlockKind::Todo { .. }
                            | EditorBlockKind::Bullet
                            | EditorBlockKind::Numbered
                            | EditorBlockKind::Quote
                    )
            })
        })
    }) {
        app.link_popover = None;
        changed = true;
    }
    if app.ensure_doc_images_loaded() {
        changed = true;
    }
    app.pump_sheet_edits();
    if app.tick_file_transfer(tx) {
        changed = true;
    }
    if app.resolve_pending_spreadsheet_target() {
        changed = true;
    }
    if app.tick_palette() {
        changed = true;
    }
    if app.tick_spreadsheet(tx) {
        changed = true;
    }
    if app.tick_pending_leave(tx) {
        changed = true;
    }
    if let Some(target_idx) = app.pending_focus_block
        && let Some(doc) = app.doc.as_mut()
    {
        let idx = target_idx.min(doc.blocks.len().saturating_sub(1));
        if let Some(block) = doc.blocks.get(idx) {
            let id = block.id.clone();
            doc.focused_block = idx;
            tx.focus(EditorDoc::block_key(&id), false);
            app.pending_focus_block = None;
            changed = true;
        }
    }
    if let Some(doc) = app.doc.as_ref()
        && doc.dirty
        && !doc.save_in_flight
        && doc
            .dirty_since
            .is_some_and(|ts| ts.elapsed() >= Duration::from_millis(200))
    {
        app.flush_save(false);
        changed = true;
    }
    changed
}

fn on_key(app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    app.handle_global_key(ev, tx)
}

fn view(state: &RainApp, cx: &mut Cx<RainApp>) -> El {
    state.observed_env_dark.set(cx.env().system_dark);
    let palette = ThemePalette::for_theme(
        state.settings.theme_preset,
        state.settings.theme,
        cx.env().system_dark,
    );
    let titlebar = titlebar_for_state(state, cx.env().system_dark);
    cx.set_titlebar(titlebar);
    let backdrop = palette.backdrop_layer();
    let insets = cx.chrome_insets();
    let content_top_pad = if palette.floating_sidebar && state.sidebar_open {
        palette.sidebar_inset
    } else {
        0.0
    };
    let chrome = WindowChrome {
        bar_height: if insets.height > 0.0 {
            insets.height
        } else {
            titlebar.height()
        },
        leading_inset: cx.titlebar_inset().max(insets.leading),
        top_inset: insets.top,
        content_top_pad,
    };
    let mut layout = row()
        .key("layout")
        .w_full()
        .h_full()
        .pt(chrome.top_inset)
        .fill(if backdrop.is_some() {
            Color::TRANSPARENT
        } else {
            palette.bg
        });

    if state.sidebar_open {
        layout = layout
            .child(sidebar::view(state, &palette, chrome))
            .child(sidebar::resize_handle(state, &palette));
    }

    let main_pane = match state.active_view {
        ActiveView::Home => home_view::view(state, &palette, chrome),
        ActiveView::Editor => editor_view::view(state, &palette, chrome),
        ActiveView::Todos => todos_view::view(state, &palette, chrome),
        ActiveView::Calendar => calendar_view::view(state, &palette, chrome),
        ActiveView::Trash => trash_view::view(state, &palette, chrome),
        ActiveView::Graph => graph_view::view(state, &palette, chrome),
        ActiveView::Views => database_view::view(state, &palette, chrome),
        ActiveView::Spreadsheet => spreadsheet_view::view(state, &palette, chrome),
    };
    let main_pane = if state.split_pane.open
        && matches!(
            state.active_view,
            ActiveView::Editor | ActiveView::Spreadsheet
        ) {
        split_view::view(state, &palette, chrome, main_pane)
    } else {
        main_pane
    };
    let mut workspace = col()
        .key("workspace-column")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full();
    if state.workspace_tabs.tabs.len() > 1 || state.split_pane.open {
        workspace = workspace.child(tabs_bar::view(state, &palette, chrome));
        workspace = workspace.child(
            el().key("workspace-tab-divider")
                .w_full()
                .h(1.0)
                .fill(palette.border),
        );
    }
    workspace = workspace.child(main_pane);
    layout = layout.child(workspace);

    let show_backlinks = state.backlinks_open
        && match state.active_view {
            ActiveView::Editor => true,
            ActiveView::Spreadsheet => {
                let active_item = state
                    .spreadsheet
                    .path
                    .clone()
                    .map(VaultItemPath::Spreadsheet);
                active_item.is_some()
                    && state.backlinks.for_item == active_item
                    && !state.backlinks.backlinks.is_empty()
            }
            _ => false,
        };
    if show_backlinks {
        if !palette.floating_sidebar {
            layout = layout.child(el().w(1.0).h_full().fill(palette.border));
        }
        layout = layout.child(backlinks::view(state, &palette, chrome));
    }

    let mut root = el().key("root").w_full().h_full();
    if let Some(bg) = backdrop {
        root = root.child(bg);
    }
    root = root.child(layout);

    if state.sidebar_open
        && let Some(panel) = sidebar::menu_overlay(state, &palette)
    {
        root = root
            .child(
                el().key("sidebar-menu-backdrop")
                    .role("presentation")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.sidebar_menu = None;
                    }),
            )
            .child(panel);
    }

    if let Some(pending) = state.pending_leave.as_ref() {
        root = root.child(quit_modal::saving_view(
            pending.intent.saving_message(),
            &palette,
        ));
    } else if state.quit_confirm.is_some() {
        root = root.child(quit_modal::view(state, &palette));
    } else if state.palette_open {
        root = root.child(palette::view(state, &palette));
    } else if state.pair_modal_open {
        root = root.child(pair_modal::view(state, &palette));
    } else if state.clip_modal.is_some() {
        root = root.child(clip_modal::view(state, &palette));
    } else if state.import_md_modal.is_some() {
        root = root.child(import_md_modal::view(state, &palette));
    } else if state.folder_modal.is_some() {
        root = root.child(folder_modal::view_folder_modal(state, &palette));
    } else if state.move_modal.is_some() {
        root = root.child(folder_modal::view_move_modal(state, &palette));
    } else if state.renaming_item.is_some() {
        root = root.child(folder_modal::view_rename_modal(state, &palette));
    } else if state.template_modal.is_some() {
        root = root.child(template_modal::view(state, &palette));
    } else if state.capture_modal.is_some() {
        root = root.child(capture_modal::view(state, &palette));
    } else if state.delete_modal.is_some() {
        root = root.child(delete_modal::view(state, &palette));
    } else if state.trash.pending_confirm.is_some() {
        root = root.child(trash_view::confirm_view(state, &palette));
    } else if state.calendar.modal_open {
        root = root.child(calendar_modal::view(state, &palette));
    } else if state.history_modal.is_some() {
        root = root.child(history_modal::view(state, &palette));
    } else if state.settings_modal.is_some() {
        root = root.child(settings_modal::view(state, &palette));
    } else if state.file_transfer.modal.is_some() {
        root = root.child(file_transfer::view(state, &palette));
    }

    let _ = Color::TRANSPARENT;
    root
}

/// Builds the Rune [`AppSpec`] for `RainApp`.
pub fn app_spec(init: fn() -> RainApp) -> AppSpec<RainApp> {
    AppSpec {
        min_size: Some((760.0, 520.0)),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Rain", (1280.0, 820.0), init, view)
    }
}

fn sheet_embed_from_cells(cells: SpreadsheetCells) -> LoadedSheetEmbed {
    let range = cells.range;
    let mut grid: BTreeMap<(u32, u32), String> = BTreeMap::new();
    let mut max_row = range.start.row;
    let mut max_col = range.start.column;
    for cell in &cells.cells {
        if !range.contains(cell.cell) {
            continue;
        }
        max_row = max_row.max(cell.cell.row);
        max_col = max_col.max(cell.cell.column);
        let displayed = if let Some(error) = &cell.error
            && cell.displayed.is_empty()
        {
            format!("#{error}")
        } else {
            cell.displayed.clone()
        };
        if !displayed.is_empty() {
            grid.insert((cell.cell.row, cell.cell.column), displayed);
        }
    }
    if grid.is_empty() {
        return LoadedSheetEmbed {
            spreadsheet_path: cells.path,
            sheet_name: cells.sheet,
            columns: Vec::new(),
            rows: Vec::new(),
        };
    }
    let columns: Vec<String> = (range.start.column..=max_col).map(column_letters).collect();
    let mut rows = Vec::new();
    for row_idx in range.start.row..=max_row {
        let mut row = Vec::with_capacity(columns.len());
        for col_idx in range.start.column..=max_col {
            row.push(grid.get(&(row_idx, col_idx)).cloned().unwrap_or_default());
        }
        rows.push(row);
    }
    LoadedSheetEmbed {
        spreadsheet_path: cells.path,
        sheet_name: cells.sheet,
        columns,
        rows,
    }
}
