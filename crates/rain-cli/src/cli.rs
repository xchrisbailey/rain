//! Command-line argument definitions for the `rain` binary.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use rain_core::{MarkdownImportConflictPolicy, PageExportFormat};

#[derive(Parser, Debug)]
#[command(name = "rain", version, about = "Local-first Markdown second brain")]
pub struct Cli {
    /// Vault directory override (precedence: --vault > RAIN_VAULT > settings.json > ~/Documents/Rain).
    #[arg(long, global = true)]
    pub vault: Option<PathBuf>,

    /// Explicit rain-server base URL (e.g. http://127.0.0.1:7426).
    #[arg(long, global = true)]
    pub server: Option<String>,

    /// Bearer token override for authenticating with rain-server.
    #[arg(long, global = true)]
    pub token: Option<String>,

    /// Emit stable JSON envelopes ({ "ok": true, "data": ... } / { "ok": false, "error": ... }).
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the authoritative rain-server HTTP, WebSocket, and Streamable HTTP MCP daemon.
    Serve {
        /// Address to bind.
        #[arg(long, default_value = "127.0.0.1:7426")]
        bind: String,
        /// Detect Tailscale host and expose the server on 0.0.0.0 when using the default loopback bind.
        #[arg(long)]
        tailscale: bool,
    },
    /// Mint a single-use pairing code and display a terminal QR code.
    Pair {
        /// Optional hostname or IP override for the pairing URI.
        #[arg(long)]
        host: Option<String>,
    },
    /// List or revoke paired devices.
    Devices {
        #[command(subcommand)]
        cmd: DevicesCmd,
    },
    /// Inspect vault metadata and counts.
    Vault {
        #[command(subcommand)]
        cmd: VaultCmd,
    },
    /// Read, create, write, append, rename, delete, or list pages.
    Page {
        #[command(subcommand)]
        cmd: PageCmd,
    },
    /// Export a Page as standalone HTML or a pure-Rust PDF.
    Export {
        /// Target page path, path without .md, or title.
        page: String,
        /// Output format (html or pdf); inferred from the output extension when omitted.
        #[arg(long, value_enum)]
        format: Option<PageExportFormatArg>,
        /// Output file path (.html or .pdf).
        #[arg(long)]
        output: PathBuf,
        /// Include frontmatter properties in the export.
        #[arg(long)]
        frontmatter: bool,
    },
    /// Clip a web page to a clean GFM Markdown Page.
    Clip {
        /// Public http(s) URL to clip (or the source URL when --html-file is used).
        url: String,
        /// Optional custom destination Page path (or a trailing-slash folder).
        #[arg(long)]
        path: Option<String>,
        /// Extra tag to add alongside `clipped` (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Read HTML from a local file instead of fetching the URL.
        #[arg(long = "html-file")]
        html_file: Option<PathBuf>,
    },
    /// Import a Markdown or Obsidian folder into the vault as plain GFM Pages.
    ImportVault {
        /// Source folder containing Markdown files and attachments.
        source_dir: PathBuf,
        /// Optional destination folder inside the vault.
        #[arg(long)]
        dest_folder: Option<String>,
        /// How to handle Pages that already exist at the destination path.
        #[arg(long, value_enum, default_value = "rename")]
        on_conflict: ImportConflictArg,
        /// Show the import plan without writing anything to the vault.
        #[arg(long)]
        dry_run: bool,
    },
    /// List, create, update icon/color, rename, or delete vault folders.
    Folder {
        #[command(subcommand)]
        cmd: FolderCmd,
    },
    /// List, show an overview of, or read cells from spreadsheet .sheet files.
    Sheet {
        #[command(subcommand)]
        cmd: SheetCmd,
    },
    /// List, add, or toggle todos across the vault.
    Todo {
        #[command(subcommand)]
        cmd: TodoCmd,
    },
    /// List, restore, delete, or empty items in Trash (.rain/trash/).
    Trash {
        #[command(subcommand)]
        cmd: TrashCmd,
    },
    /// List tags across the vault.
    Tag {
        #[command(subcommand)]
        cmd: TagCmd,
    },
    /// Full-text search across the vault via SQLite FTS5.
    Search {
        /// Search query string.
        query: String,
        /// Maximum number of results to return.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// List incoming backlinks and outgoing wikilinks for a page.
    Backlinks {
        /// Target page path, path without .md, or title.
        target: String,
    },
    /// Inspect, sync, and open event notes for macOS EventKit calendars.
    Cal {
        #[command(subcommand)]
        cmd: CalCmd,
    },
    /// List or add vault attachments under attachments/.
    Attachment {
        #[command(subcommand)]
        cmd: AttachmentCmd,
    },
    /// Open or create a Daily Note, or show/update Daily Notes preferences.
    Daily(DailyArgs),
    /// List, apply, or configure plain Markdown Page templates.
    Template {
        #[command(subcommand)]
        cmd: TemplateCmd,
    },
    /// Inspect, initialize, snapshot, and sync the vault with Git.
    Git {
        #[command(subcommand)]
        cmd: GitCmd,
    },
    /// Run the stdio JSON-RPC 2.0 MCP server bridge.
    Mcp,
}

#[derive(Subcommand, Debug)]
pub enum DevicesCmd {
    /// List paired devices.
    List,
    /// Revoke a paired device by ID.
    Revoke {
        /// Device ID to revoke.
        id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum VaultCmd {
    /// Show vault path, page count, and todo totals.
    Info,
}

#[derive(Subcommand, Debug)]
pub enum GitCmd {
    /// Show Git repository, branch, remote, dirty state, and recent snapshots.
    Status,
    /// Initialize a Git repository and Rain .gitignore for the vault.
    Init,
    /// Commit local vault changes as a snapshot.
    Commit {
        /// Optional snapshot message (defaults to a timestamped Rain snapshot message).
        #[arg(long)]
        message: Option<String>,
    },
    /// Snapshot local changes, pull remote commits, and push the vault.
    Sync,
}

#[derive(Subcommand, Debug)]
pub enum PageCmd {
    /// List pages in the vault.
    List {
        /// Optional vault-relative folder prefix.
        #[arg(long)]
        folder: Option<String>,
        /// Optional tag filter (matches nested tags like work/rain).
        #[arg(long)]
        tag: Option<String>,
    },
    /// Read a page by path, path without .md, or title.
    Read {
        /// Target page path, stem, or title.
        target: String,
        /// Show structured blocks instead of Markdown text.
        #[arg(long)]
        blocks: bool,
    },
    /// Create a new page.
    Create {
        /// Vault-relative path (appends .md if omitted).
        path: String,
        /// Optional explicit page title.
        #[arg(long)]
        title: Option<String>,
        /// Optional initial Markdown body.
        #[arg(long)]
        body: Option<String>,
        /// Read initial body from stdin.
        #[arg(long)]
        stdin: bool,
    },
    /// Overwrite an existing or new page with raw Markdown.
    Write {
        /// Vault-relative path (appends .md if omitted).
        path: String,
        /// Markdown body text.
        #[arg(long)]
        body: Option<String>,
        /// Read Markdown body from stdin.
        #[arg(long)]
        stdin: bool,
    },
    /// Append text or a todo block to an existing page.
    Append {
        /// Vault-relative path (appends .md if omitted).
        path: String,
        /// Markdown text to append.
        #[arg(long)]
        text: Option<String>,
        /// Todo item text to append (`- [ ] <todo>`).
        #[arg(long)]
        todo: Option<String>,
        /// Read Markdown text to append from stdin.
        #[arg(long)]
        stdin: bool,
    },
    /// Delete a page (moves to .rain/trash/ by default).
    Delete {
        /// Vault-relative path (appends .md if omitted).
        path: String,
        /// Permanently unlink the .md file instead of moving to trash.
        #[arg(long)]
        permanent: bool,
    },
    /// Rename or move a page.
    Rename {
        /// Existing vault-relative path.
        from: String,
        /// Destination vault-relative path.
        to: String,
        /// Rewrite incoming [[wikilinks]] in referencing pages.
        #[arg(long)]
        update_links: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum FolderCmd {
    /// List all folders (including empty folders) with icon/color metadata.
    List,
    /// Create a new folder in the vault.
    Create {
        /// Vault-relative folder path (e.g. Work/Projects).
        path: String,
        /// Optional icon slug (e.g. briefcase, book, sparkles).
        #[arg(long)]
        icon: Option<String>,
        /// Optional color swatch slug (e.g. blue, teal, amber).
        #[arg(long)]
        color: Option<String>,
    },
    /// Update a folder's icon or color metadata.
    Update {
        /// Vault-relative folder path.
        path: String,
        /// Optional icon slug.
        #[arg(long)]
        icon: Option<String>,
        /// Optional color swatch slug.
        #[arg(long)]
        color: Option<String>,
    },
    /// Rename or move a folder.
    Rename {
        /// Existing vault-relative folder path.
        from: String,
        /// Destination vault-relative folder path.
        to: String,
        /// Rewrite incoming [[wikilinks]] for pages inside the folder.
        #[arg(long)]
        update_links: bool,
    },
    /// Delete a folder (moves contained pages to .rain/trash/ by default).
    Delete {
        /// Vault-relative folder path.
        path: String,
        /// Permanently delete the folder and its contents instead of moving pages to trash.
        #[arg(long)]
        permanent: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum SheetCmd {
    /// List spreadsheet files in the vault.
    List {
        /// Optional vault-relative folder prefix.
        #[arg(long)]
        folder: Option<String>,
    },
    /// Show a spreadsheet overview, or its problem line and plain text when invalid.
    Info {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
    },
    /// Create a new Spreadsheet with one empty Sheet.
    Create {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
        /// Name for the initial Sheet (defaults to Sheet1).
        #[arg(long)]
        sheet: Option<String>,
    },
    /// Set cells in a Sheet (CELL=VALUE pairs) and optionally clear cells.
    Set {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
        /// Sheet name.
        sheet: String,
        /// CELL=VALUE assignments such as A1=Rent or B2==SUM(B1:B1).
        #[arg(value_name = "CELL=VALUE")]
        cells: Vec<String>,
        /// Cell address to clear (repeatable).
        #[arg(long = "clear", value_name = "CELL")]
        clear: Vec<String>,
        /// Base revision to check (defaults to the current revision).
        #[arg(long)]
        base_rev: Option<u64>,
    },
    /// Apply an Edit Batch read as JSON from standard input.
    #[command(long_about = r#"Apply an Edit Batch read as JSON from standard input.

Examples:
  {"ops": [{"op": "format", "sheet": "Sheet1", "range": "B2:C5", "format": {"bold": true, "fill": "blue", "align": "right"}}]}
  {"ops": [{"op": "format", "sheet": "Sheet1", "range": "A:C", "format": {"fill": "none"}}]}
  {"ops": [{"op": "format", "sheet": "Sheet1", "range": "2:4", "format": {"strike": true}}]}
  {"ops": [{"op": "format", "sheet": "Sheet1", "range": "*", "format": {"italic": true}}]}
  {"ops": [{"op": "set_column_widths", "sheet": "Sheet1", "widths": {"B": 90, "D": null}}]}
  {"ops": [{"op": "set_frozen", "sheet": "Sheet1", "frozen": {"rows": 1, "columns": 1}}]}
  {"ops": [{"op": "sort", "sheet": "Sheet1", "range": "A1:C10", "columns": [{"column": 2, "direction": "asc"}], "heading_row": true}]}
  {"ops": [{"op": "fill", "sheet": "Sheet1", "source": "B2", "target": "B3:B500"}]}

Colours: rose, amber, green, blue, violet, grey, none, auto. Align: auto, left, center, right. fill copies formulas and series from an adjacent source into target (short ranges such as B2 and B3:B500)."#)]
    Edit {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
        /// Base revision override for the batch read from standard input.
        #[arg(long)]
        base_rev: Option<u64>,
        /// Accept result-check (b) changes; reference check (a) still runs.
        #[arg(long)]
        allow_changed_results: bool,
    },
    /// Import an .xlsx or CSV file into a new Spreadsheet.
    Import {
        /// Source .xlsx or .csv file (opened read-only).
        source: PathBuf,
        /// Destination vault-relative path (appends .sheet if omitted).
        #[arg(long)]
        to: Option<String>,
        /// Save without asking for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Keep every CSV cell as text (no number, date or boolean conversion).
        #[arg(long)]
        all_text: bool,
    },
    /// Export a Spreadsheet to a new .xlsx file, or one Sheet to CSV.
    Export {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
        /// Output .xlsx or .csv path.
        output: Option<PathBuf>,
        /// Output path (same as the positional output).
        #[arg(long = "to", value_name = "PATH")]
        to: Option<PathBuf>,
        /// Sheet to export as CSV (required when the Spreadsheet has several Sheets).
        #[arg(long)]
        sheet: Option<String>,
        /// Overwrite the output file if it already exists.
        #[arg(long, short = 'f', visible_alias = "overwrite")]
        force: bool,
        /// Prefix CSV text cells that could be run as formulas with an apostrophe.
        #[arg(
            long,
            visible_aliases = ["protect-formulas", "excel-safe", "apostrophe"]
        )]
        escape_formulas: bool,
    },
    /// Rename or move a Spreadsheet.
    Rename {
        /// Existing vault-relative path (appends .sheet if omitted).
        target: String,
        /// Destination vault-relative path (appends .sheet if omitted).
        to: String,
        /// Optional base revision to check.
        #[arg(long)]
        base_rev: Option<u64>,
    },
    /// Delete a Spreadsheet (moves to .rain/trash/ by default).
    Delete {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
        /// Permanently remove the .sheet file instead of moving it to trash.
        #[arg(long)]
        permanent: bool,
    },
    /// Read cells from a Sheet range (at most 2,000 cells per call).
    Read {
        /// Vault-relative path (appends .sheet if omitted).
        target: String,
        /// Sheet name (defaults to the first sheet).
        #[arg(long)]
        sheet: Option<String>,
        /// A1 range such as A1:C10 (defaults to the sheet's used range).
        #[arg(long)]
        range: Option<String>,
        /// Continuation cell from a previous read's `next` field.
        #[arg(long)]
        from: Option<String>,
        /// Maximum cells to return (clamped to 2,000).
        #[arg(long, default_value_t = 2000)]
        limit: usize,
        /// Show calculated results, stored formulas/contents, or both.
        #[arg(long, value_enum)]
        show: Option<SheetReadView>,
        /// Show formulas and contents instead of calculated results.
        #[arg(long, conflicts_with = "show")]
        formulas: bool,
        /// Show both contents and calculated results.
        #[arg(long, conflicts_with_all = ["show", "formulas"])]
        both: bool,
    },
}

/// CLI value for `rain export --format`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PageExportFormatArg {
    /// Standalone HTML5 document.
    Html,
    /// Pure-Rust PDF 1.4 document.
    Pdf,
}

/// CLI value for `rain import-vault --on-conflict`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ImportConflictArg {
    /// Import conflicts under a unique suffixed name such as `Name (2).md`.
    #[default]
    Rename,
    /// Leave existing Pages untouched and skip incoming conflicts.
    Skip,
}

impl From<ImportConflictArg> for MarkdownImportConflictPolicy {
    fn from(value: ImportConflictArg) -> Self {
        match value {
            ImportConflictArg::Rename => Self::Rename,
            ImportConflictArg::Skip => Self::Skip,
        }
    }
}

impl From<PageExportFormatArg> for PageExportFormat {
    fn from(value: PageExportFormatArg) -> Self {
        match value {
            PageExportFormatArg::Html => Self::Html,
            PageExportFormatArg::Pdf => Self::Pdf,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SheetReadView {
    /// Calculated values as displayed with saved number formats.
    Results,
    /// Stored cell contents with formulas as typed.
    Formulas,
    /// Stored contents and calculated results together.
    Both,
}

#[derive(Subcommand, Debug)]
pub enum TodoCmd {
    /// List todos across the vault.
    List {
        /// Show only open (unchecked) todos.
        #[arg(long)]
        open: bool,
        /// Show only done (checked) todos.
        #[arg(long)]
        done: bool,
        /// Show both open and done todos.
        #[arg(long)]
        all: bool,
        /// Restrict results to a single page path.
        #[arg(long)]
        page: Option<String>,
        /// Restrict results to a tag (tagged pages or todo text).
        #[arg(long)]
        tag: Option<String>,
    },
    /// Add a new unchecked todo (defaults to Inbox).
    Add {
        /// Todo text.
        text: String,
        /// Optional target page path.
        #[arg(long)]
        page: Option<String>,
    },
    /// Toggle or explicitly set a todo checkbox.
    Toggle {
        /// Owning page path.
        page: String,
        /// Zero-based block index of the todo.
        block_index: usize,
        /// Explicit checked state (`true` or `false`); toggles when omitted.
        #[arg(long)]
        checked: Option<bool>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TagCmd {
    /// List all tags with page counts.
    List,
}

/// Arguments for `rain daily`.
#[derive(Args, Debug)]
#[command(
    args_conflicts_with_subcommands = true,
    subcommand_precedence_over_arg = true
)]
pub struct DailyArgs {
    /// Optional YYYY-MM-DD date (defaults to today).
    #[arg(value_name = "DATE")]
    pub date: Option<String>,
    /// Vault-relative folder to save as the Daily Notes folder before opening.
    #[arg(long)]
    pub folder: Option<String>,
    /// Show or update the configured Daily Notes folder.
    #[command(subcommand)]
    pub cmd: Option<DailyCmd>,
}

#[derive(Subcommand, Debug)]
pub enum DailyCmd {
    /// Show or update the configured Daily Notes folder.
    Config {
        /// Vault-relative folder (`""` for vault root); omit to show the current folder.
        #[arg(long)]
        folder: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TemplateCmd {
    /// List templates in the configured templates folder.
    List,
    /// Create a new page from a template.
    Apply {
        /// Template path, name, or filename stem.
        template: String,
        /// Destination vault-relative page path (appends .md if omitted).
        dest: String,
        /// Optional explicit page title.
        #[arg(long)]
        title: Option<String>,
    },
    /// Show or update template preferences.
    Config {
        /// Vault-relative templates folder (use "none" or "" to disable).
        #[arg(long)]
        folder: Option<String>,
        /// Template path for new Daily Notes (use "none" to clear).
        #[arg(long)]
        daily: Option<String>,
        /// Template path for new Calendar Event notes (use "none" to clear).
        #[arg(long)]
        event: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TrashCmd {
    /// List deleted Pages and Spreadsheets in Trash, newest first.
    List,
    /// Restore a Trash item to its original path (or --to).
    Restore {
        /// Trash item id (plain filename from `rain trash list`).
        id: String,
        /// Optional destination vault-relative path.
        #[arg(long)]
        to: Option<String>,
        /// Use a ` (restored)` name when the destination already exists.
        #[arg(long)]
        rename_on_conflict: bool,
    },
    /// Permanently delete one Trash item.
    Delete {
        /// Trash item id (plain filename from `rain trash list`).
        id: String,
    },
    /// Permanently delete every item in Trash.
    Empty {
        /// Confirm permanent deletion of all Trash items.
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum AttachmentCmd {
    /// List stored attachments under attachments/.
    List,
    /// Upload a local file as an attachment.
    Add {
        /// Local file to copy into the vault's attachments/ directory.
        file: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
pub enum CalCmd {
    /// Show calendar permission and sync status.
    Status,
    /// List cached calendars (iCloud, Gmail, etc.).
    Sources,
    /// Show today's calendar events.
    Today,
    /// Show calendar events for the next 7 days.
    Week,
    /// Trigger an immediate EventKit sync against a running rain-server.
    Sync,
    /// Open or create a Markdown event note for a calendar event UID.
    Note {
        /// Calendar event occurrence UID.
        event_uid: String,
    },
}
