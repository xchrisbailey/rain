//! Core domain types, Markdown <-> Block codec, atomic vault storage,
//! derived SQLite WAL + FTS5 index, and FSEvents watcher for Rain.

pub mod atomic;
pub mod clipper;
pub mod config;
pub mod domain;
pub mod export;
pub mod git_sync;
pub mod graph;
pub mod history;
pub mod import_md;
pub mod index;
pub mod markdown;
pub mod mermaid;
pub mod mermaid_svg;
pub mod paths;
pub mod query;
pub mod seed;
pub mod sheet_index;
pub mod spreadsheet;
pub mod vault;
pub mod watcher;

pub use clipper::{
    ClippedArticle, build_clipped_page_markdown, html_to_clipped_article, resolve_clip_path,
    suggest_clip_path, validate_clip_url,
};
pub use config::{AppSettings, ConnectionMode, ProseFont, ProseSize, ThemeMode, ThemePreset};
pub use domain::{
    AttachmentInfo, AttachmentPath, Backlink, Block, BlockKind, CalendarEvent, CalendarEventStatus,
    CalendarPermission, CalendarPreferences, CalendarProviderKind, CalendarSource,
    CalendarSyncStatus, DailyNotesPreferences, DomainError, FolderMeta, FolderPath, FolderSummary,
    Frontmatter, MAX_ATTACHMENT_BYTES, OutgoingLink, Page, PagePath, PageRevision, PageSearchHit,
    RestoreOutcome, SearchHit, SpreadsheetPath, SpreadsheetRevision, SpreadsheetSearchHit,
    TagSummary, TemplatePreferences, TemplateSummary, TemplateVars, TodoItem, TrashItem,
    TrashItemKind, VaultEvent, VaultItemPath, Wikilink, render_template, resolve_attachment_path,
};
pub use export::{PageExportFormat, PageExportOptions, export_page_html, export_page_pdf};
pub use git_sync::{
    GitCommitResult, GitCommitSummary, GitStatus, GitSyncResult, RAIN_GITIGNORE_ENTRIES,
    git_commit_snapshot, git_init, git_status, git_sync,
};
pub use graph::{GraphEdge, GraphNode, VaultGraph};
pub use history::{
    ActivityEntry, ActivitySource, DiffLine, DiffLineKind, MAX_ACTIVITY_ENTRIES,
    MAX_SNAPSHOTS_PER_PAGE, PageHistoryDiff, PageSnapshotSummary, compute_line_diff,
};
pub use import_md::{
    MarkdownImportConflictPolicy, MarkdownImportOptions, MarkdownImportPlan, MarkdownImportResult,
    PlannedAttachment, PlannedMarkdownPage, execute_markdown_import, plan_markdown_import,
    rewrite_obsidian_markdown,
};
pub use index::{PageSummary, SyncReport, TodoFilter, VaultIndex};
pub use markdown::{
    extract_frontmatter_tags, extract_page_tags, extract_tags, extract_wikilinks,
    extract_wikilinks_from_blocks, inline_to_plain, normalize_tag, parse_frontmatter,
    parse_markdown, serialize_markdown, serialize_page,
};
pub use paths::{
    default_config_dir, default_settings_path, default_vault_dir, resolve_vault_path,
    resolve_vault_path_from_env,
};
pub use query::{
    DEFAULT_QUERY_LIMIT, FilterOp, MAX_QUERY_LIMIT, PageQuery, PageQueryRow, PropertyFilter,
    RainSheetEmbedSpec, RollupOp, SavedView, SavedViewLayout, compute_rollups,
    format_rollup_number, parse_rain_query_spec, parse_rain_sheet_spec,
};
pub use seed::seed_starter_vault;
pub use spreadsheet::export::{
    ExportError, ExportFormat, ExportNotice, ExportNoticeKind, ExportOptions, ExportReport,
    ExportResults, ExportedSpreadsheet, export_csv, export_csv_with_options, export_xlsx,
};
pub use spreadsheet::import::report_text::{
    ImportReportText, NOTHING_CHANGED_SENTENCE, ReportTextGroup, ReportTextLine,
    import_report_text, render_import_report_text,
};
pub use spreadsheet::import::{
    CsvColumnOutcome, CsvColumnSummary, ImportError, ImportFormat, ImportNotice, ImportOptions,
    ImportPlan, ImportReport, KeptValueInfo, MAX_IMPORT_BODY_BYTES, MAX_IMPORT_FILE_BYTES,
    MAX_IMPORT_TEXT_BYTES, NoticeKind, ResultDifference, SheetRename, free_import_target,
    plan_import_bytes, plan_import_bytes_with_options, plan_import_file,
    plan_import_file_with_options,
};
pub use spreadsheet::{
    Alignment, AppliedEdit, CANCELLATION_REASON, CalcCancelToken, CellAssignment, CellAssignments,
    CellEditRestore, CellFormat, CellInput, CellPage, CellRange, CellRef, CellRestoreEntry,
    CellValue, CellValueType, ChangedRange, ChangedResult, ChartKind, ClearCell, ClearTargets,
    ClipboardBlock, ClipboardCell, ClipboardFormatRule, ClipboardSource, ColorChoice, ColumnWidth,
    ColumnWidthsRestore, CommittedSpreadsheetEdit, CondFormatOp, CondFormatTone,
    ConditionalFormatRule, CreateSpreadsheetResponse, EdgeDirection, EditBatch, EditError, EditOp,
    EditSpreadsheetResponse, FORMULA_ERROR_CODES, FormatRange, FormatRule, FormatsRestore,
    FormulaReference, FrozenPanes, MAX_CHANGED_RESULTS, MAX_CHART_TITLE, MAX_CLIPBOARD_CELLS,
    MAX_COLUMN_WIDTH, MAX_COLUMNS, MAX_EDIT_BODY_BYTES, MAX_EDIT_CELLS, MAX_READ_CELLS, MAX_ROWS,
    MAX_SHEET_CHARTS, MIN_COLUMN_WIDTH, NamedColor, NewCellError, PREPARED_READ_ATTEMPTS,
    PreparedReadSelection, PreparedSpreadsheetRead, PreparedSpreadsheetReadOutcome,
    RAIN_SHEET_CLIPBOARD_MIME, ReferenceCell, ReferenceKind, ResolvedCellFormat, ResultChange,
    Sheet, SheetCell, SheetCellRef, SheetCellRestore, SheetChart, SheetOverview, SortColumn,
    SortDirection, SortRestore, Spreadsheet, SpreadsheetCells, SpreadsheetDate,
    SpreadsheetDisplaySnapshot, SpreadsheetEdge, SpreadsheetOverview, SpreadsheetParseError,
    SpreadsheetStats, SpreadsheetSummary, StructureChange, StructureMove, adjust_formula,
    apply_format_rule, block_from_tsv, column_letters, copy_block, decode_tsv, encode_tsv,
    encode_typed_cell, fill_preview_value, formula_references, move_decimal_point, new_edit_origin,
    parse_typed_cell, quote_sheet_name, resolve_format, simplify_format_rules, typed_cell_text,
    whole_sheet_target,
};
pub use vault::{
    PreparedSpreadsheetExport, PreparedSpreadsheetExportOutcome, SelfWriteCache,
    SpreadsheetEditReport, Vault, VaultError, parse_daily_date,
};
pub use watcher::{VaultWatchEvent, VaultWatcher};
