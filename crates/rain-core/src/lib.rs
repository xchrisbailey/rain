//! Core domain types, Markdown <-> Block codec, atomic vault storage,
//! derived SQLite WAL + FTS5 index, and FSEvents watcher for Rain.

pub mod config;
pub mod domain;
pub mod index;
pub mod markdown;
pub mod paths;
pub mod seed;
pub mod spreadsheet;
pub mod vault;
pub mod watcher;

pub use config::{AppSettings, ConnectionMode, ThemeMode, ThemePreset};
pub use domain::{
    Backlink, Block, BlockKind, CalendarEvent, CalendarEventStatus, CalendarPermission,
    CalendarPreferences, CalendarProviderKind, CalendarSource, CalendarSyncStatus, DomainError,
    FolderMeta, FolderPath, FolderSummary, Frontmatter, OutgoingLink, Page, PagePath, PageRevision,
    SearchHit, SpreadsheetPath, TodoItem, VaultEvent, Wikilink,
};
pub use index::{PageSummary, SyncReport, TodoFilter, VaultIndex};
pub use markdown::{
    extract_wikilinks, extract_wikilinks_from_blocks, inline_to_plain, parse_frontmatter,
    parse_markdown, serialize_markdown, serialize_page,
};
pub use paths::{
    default_config_dir, default_settings_path, default_vault_dir, resolve_vault_path,
    resolve_vault_path_from_env,
};
pub use seed::seed_starter_vault;
pub use spreadsheet::{
    Alignment, CellFormat, CellPage, CellRange, CellRef, CellValue, CellValueType, ColorChoice,
    FormatRange, FormatRule, FrozenPanes, MAX_COLUMNS, MAX_READ_CELLS, MAX_ROWS, NamedColor,
    PreparedSpreadsheetRead, PreparedSpreadsheetReadOutcome, ResolvedCellFormat, Sheet, SheetCell,
    SheetOverview, Spreadsheet, SpreadsheetCells, SpreadsheetDate, SpreadsheetOverview,
    SpreadsheetParseError, SpreadsheetSummary,
};
pub use vault::{SelfWriteCache, Vault, VaultError};
pub use watcher::{VaultWatchEvent, VaultWatcher};
