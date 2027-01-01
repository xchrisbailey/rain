//! Disposable SQLite WAL + FTS5 derived index stored at `.rain/index.db`.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::domain::{
    Backlink, BlockKind, CalendarEvent, CalendarEventStatus, CalendarProviderKind, CalendarSource,
    OutgoingLink, Page, PagePath, PageRevision, PageSearchHit, SearchHit, SpreadsheetPath,
    SpreadsheetSearchHit, TagSummary, TodoItem, VaultItemPath,
};
use crate::graph::{GraphEdge, GraphNode, VaultGraph};
use crate::markdown::{
    extract_page_tags, extract_tags, extract_wikilinks_from_blocks, inline_to_plain, normalize_tag,
    parse_markdown,
};
use crate::spreadsheet::{CellRef, CellValue, ChangedRange, Sheet, SheetCellRef, Spreadsheet};
use crate::vault::VaultError;

/// Schema version stored in SQLite `PRAGMA user_version`.
pub const INDEX_USER_VERSION: u32 = 7;

/// Maximum hits returned for one Spreadsheet so its many rows cannot crowd out Pages.
pub const MAX_HITS_PER_SPREADSHEET: usize = 5;
/// Maximum displayed-cells row preview length returned in a Spreadsheet search hit.
const ROW_PREVIEW_CHARS: usize = 160;

/// Above this many links, loading every name once is cheaper than querying per link.
const MAX_LINKS_BY_QUERY: usize = 100;

/// Pages written per transaction during a full sync: few commits, short write locks.
const SYNC_BATCH_PAGES: usize = 256;

const SCHEMA_SQL: &str = "
CREATE TABLE pages (
    id         INTEGER PRIMARY KEY,
    path       TEXT NOT NULL UNIQUE,
    title      TEXT NOT NULL,
    stem_lower TEXT NOT NULL,
    rev        INTEGER NOT NULL DEFAULT 1,
    mtime_ns   INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    body_plain TEXT NOT NULL,
    updated_at TEXT
);
CREATE INDEX idx_pages_path_lower ON pages(lower(path));
CREATE INDEX idx_pages_title_lower ON pages(lower(title));
CREATE INDEX idx_pages_stem_lower ON pages(stem_lower);

CREATE VIRTUAL TABLE pages_fts USING fts5(
    path UNINDEXED,
    title,
    body,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE todos (
    page_path   TEXT NOT NULL REFERENCES pages(path) ON DELETE CASCADE,
    block_index INTEGER NOT NULL,
    indent      INTEGER NOT NULL,
    checked     INTEGER NOT NULL,
    text        TEXT NOT NULL,
    PRIMARY KEY (page_path, block_index)
);
CREATE INDEX idx_todos_checked ON todos(checked);

CREATE TABLE page_tags (
    page_path TEXT NOT NULL REFERENCES pages(path) ON DELETE CASCADE,
    tag       TEXT NOT NULL,
    PRIMARY KEY (page_path, tag)
);
CREATE INDEX idx_page_tags_tag ON page_tags(tag);

CREATE TABLE links (
    source_path TEXT NOT NULL REFERENCES pages(path) ON DELETE CASCADE,
    block_index INTEGER NOT NULL,
    target_raw  TEXT NOT NULL,
    alias       TEXT,
    target_norm TEXT NOT NULL DEFAULT '',
    target_path TEXT,
    snippet     TEXT NOT NULL
);
CREATE INDEX idx_links_target_path ON links(target_path);
CREATE INDEX idx_links_target_path_lower ON links(lower(target_path));
CREATE INDEX idx_links_target_norm ON links(target_norm);
CREATE INDEX idx_links_source_path ON links(source_path);

CREATE TABLE calendars (
    id        TEXT PRIMARY KEY,
    provider  TEXT NOT NULL,
    account   TEXT NOT NULL,
    title     TEXT NOT NULL,
    color_hex TEXT,
    read_only INTEGER NOT NULL
);

CREATE TABLE calendar_events (
    uid         TEXT PRIMARY KEY,
    event_id    TEXT NOT NULL,
    calendar_id TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    title       TEXT NOT NULL,
    start_at    TEXT NOT NULL,
    end_at      TEXT NOT NULL,
    all_day     INTEGER NOT NULL,
    location    TEXT,
    url         TEXT,
    notes       TEXT,
    status      TEXT NOT NULL
);
CREATE INDEX idx_calendar_events_range ON calendar_events(start_at, end_at);

CREATE TABLE calendar_links (
    event_uid TEXT PRIMARY KEY,
    page_path TEXT NOT NULL REFERENCES pages(path) ON DELETE CASCADE
);

CREATE TABLE spreadsheets (
    path              TEXT PRIMARY KEY,
    title             TEXT NOT NULL,
    digest            TEXT NOT NULL DEFAULT '',
    mtime_ns          INTEGER NOT NULL DEFAULT 0,
    size_bytes        INTEGER NOT NULL DEFAULT 0,
    stored_indexed    INTEGER NOT NULL DEFAULT 0,
    displayed_indexed INTEGER NOT NULL DEFAULT 0,
    file_fts_rowid    INTEGER
);

CREATE TABLE spreadsheet_sheets (
    path       TEXT NOT NULL,
    sheet      TEXT NOT NULL,
    position   INTEGER NOT NULL DEFAULT 0,
    fts_rowid  INTEGER NOT NULL,
    PRIMARY KEY (path, sheet)
);
CREATE INDEX idx_spreadsheet_sheets_fts ON spreadsheet_sheets(fts_rowid);

CREATE TABLE spreadsheet_rows (
    path      TEXT NOT NULL,
    sheet     TEXT NOT NULL,
    row_num   INTEGER NOT NULL,
    cells     TEXT NOT NULL,
    fts_rowid INTEGER NOT NULL,
    PRIMARY KEY (path, sheet, row_num)
);
CREATE INDEX idx_spreadsheet_rows_fts ON spreadsheet_rows(fts_rowid);

CREATE VIRTUAL TABLE spreadsheet_fts USING fts5(
    content,
    displayed,
    stored,
    tokenize = 'unicode61 remove_diacritics 2'
);
";

/// Lightweight page metadata returned by listing endpoints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSummary {
    /// Vault-relative path.
    pub path: PagePath,
    /// Derived display title.
    pub title: String,
    /// Monotonic page revision.
    pub rev: PageRevision,
    /// Optional updated timestamp from frontmatter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Number of unchecked todos on this page.
    pub open_todos: usize,
    /// Total number of todos on this page.
    pub total_todos: usize,
}

/// Filter applied to cross-page todo queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoFilter {
    /// Only unchecked todos.
    #[default]
    Open,
    /// Only checked todos.
    Done,
    /// Both checked and unchecked todos.
    All,
}

/// Summary of an incremental vault index sync.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    /// Files newly parsed and indexed.
    pub indexed: usize,
    /// Stale index entries removed because their `.md` files disappeared.
    pub removed: usize,
    /// Files skipped because `(mtime_ns, size_bytes)` matched.
    pub unchanged: usize,
}

/// Derived SQLite WAL + FTS5 index over a Markdown vault.
pub struct VaultIndex {
    conn: Connection,
}

impl VaultIndex {
    /// Opens the index at `db_path`, rebuilding cleanly if missing, corrupt,
    /// or at a mismatched `PRAGMA user_version`.
    ///
    /// Returns `(index, rebuilt)`.
    pub fn open(db_path: &Path) -> Result<(Self, bool), VaultError> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let existed = db_path.exists();
        if existed && let Ok(conn) = try_open_and_verify(db_path) {
            return Ok((Self { conn }, false));
        }

        remove_db_files(db_path);
        let conn = Connection::open(db_path)?;
        configure_pragmas(&conn)?;
        conn.execute_batch(SCHEMA_SQL)?;
        conn.pragma_update(None, "user_version", INDEX_USER_VERSION)?;
        Ok((Self { conn }, true))
    }

    /// Incrementally synchronizes the index against all `.md` files under `vault_root`.
    pub fn sync_vault(&mut self, vault_root: &Path) -> Result<SyncReport, VaultError> {
        let mut disk_files: HashMap<PagePath, (i64, i64)> = HashMap::new();
        collect_markdown_files(vault_root, vault_root, &mut disk_files)?;

        let mut indexed_meta: HashMap<String, (i64, i64, u64)> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT path, mtime_ns, size_bytes, rev FROM pages")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (path, mtime, size, rev) = row?;
                indexed_meta.insert(path, (mtime, size, rev.max(1) as u64));
            }
        }

        let mut report = SyncReport::default();
        let mut any_changed = false;
        self.sync_spreadsheet_metadata(vault_root)?;

        let to_remove: Vec<String> = indexed_meta
            .keys()
            .filter(|p| PagePath::new(p.as_str()).map_or(true, |pp| !disk_files.contains_key(&pp)))
            .cloned()
            .collect();

        if !to_remove.is_empty() {
            any_changed = true;
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for path in &to_remove {
                delete_page_in_tx(&tx, path)?;
                report.removed += 1;
            }
            tx.commit()?;
        }

        let changed: Vec<(&PagePath, i64, i64)> = disk_files
            .iter()
            .filter(|(path, stat)| {
                !indexed_meta
                    .get(path.as_str())
                    .is_some_and(|&(mtime, size, _)| (mtime, size) == **stat)
            })
            .map(|(path, &(mtime_ns, size_bytes))| (path, mtime_ns, size_bytes))
            .collect();
        report.unchanged = disk_files.len() - changed.len();

        for batch in changed.chunks(SYNC_BATCH_PAGES) {
            let mut pages = Vec::with_capacity(batch.len());
            for &(page_path, mtime_ns, size_bytes) in batch {
                let abs = vault_root.join(page_path.to_relative_path());
                let Ok(content) = fs::read_to_string(&abs) else {
                    continue;
                };
                let next_rev = indexed_meta
                    .get(page_path.as_str())
                    .map_or(PageRevision::new(1), |&(_, _, rev)| {
                        PageRevision::new(rev).next()
                    });
                let page = parse_markdown(page_path.clone(), next_rev, &content);
                pages.push((page, mtime_ns, size_bytes));
            }
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for (page, mtime_ns, size_bytes) in &pages {
                upsert_page_in_tx(&tx, page, *mtime_ns, *size_bytes)?;
            }
            tx.commit()?;
            report.indexed += pages.len();
            any_changed |= !pages.is_empty();
        }

        if any_changed {
            self.resolve_all_links()?;
        }

        Ok(report)
    }

    /// Synchronizes lightweight Spreadsheet metadata (path, title, stat) without parsing cells.
    pub(crate) fn sync_spreadsheet_metadata(
        &mut self,
        vault_root: &Path,
    ) -> Result<bool, VaultError> {
        let mut disk_files: HashMap<SpreadsheetPath, (i64, i64)> = HashMap::new();
        collect_spreadsheet_files(vault_root, vault_root, &mut disk_files)?;

        let mut indexed: HashMap<String, (i64, i64)> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT path, mtime_ns, size_bytes FROM spreadsheets")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (path, mtime, size) = row?;
                indexed.insert(path, (mtime, size));
            }
        }

        let mut changed = false;
        let mut removed_names = BTreeSet::new();
        let mut removed_paths = BTreeSet::new();
        let removed: Vec<String> = indexed
            .keys()
            .filter(|p| {
                SpreadsheetPath::new(p.as_str()).map_or(true, |sp| !disk_files.contains_key(&sp))
            })
            .cloned()
            .collect();
        if !removed.is_empty() {
            changed = true;
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for path in &removed {
                if let Ok(sheet_path) = SpreadsheetPath::new(path.clone()) {
                    removed_names
                        .extend(spreadsheet_link_names(&sheet_path, sheet_path.file_stem()));
                }
                removed_paths.insert(path.to_ascii_lowercase());
                delete_spreadsheet_index_in_tx(&tx, path)?;
            }
            tx.commit()?;
        }

        let mut added_names = BTreeSet::new();
        let mut added_paths = BTreeSet::new();
        for (path, (mtime_ns, size_bytes)) in &disk_files {
            if let Some(&(old_mtime, old_size)) = indexed.get(path.as_str())
                && old_mtime == *mtime_ns
                && old_size == *size_bytes
            {
                continue;
            }
            changed = true;
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if indexed.contains_key(path.as_str()) {
                delete_spreadsheet_index_in_tx(&tx, path.as_str())?;
                let title = path.file_stem().to_owned();
                removed_names.extend(spreadsheet_link_names(path, &title));
            }
            let title = path.file_stem();
            let rowid = insert_fts_content(&tx, title)?;
            tx.execute(
                "INSERT INTO spreadsheets
                 (path, title, digest, mtime_ns, size_bytes, stored_indexed, displayed_indexed, file_fts_rowid)
                 VALUES (?1, ?2, '', ?3, ?4, 0, 0, ?5)",
                params![path.as_str(), title, mtime_ns, size_bytes, rowid],
            )?;
            added_names.extend(spreadsheet_link_names(path, title));
            added_paths.insert(path.as_str().to_ascii_lowercase());
            tx.commit()?;
        }
        let mut names = removed_names;
        names.extend(added_names);
        let mut paths = removed_paths;
        paths.extend(added_paths);
        if changed {
            self.resolve_links_for_names(&names, &paths)?;
        }
        Ok(changed)
    }

    /// Inserts or refreshes lightweight metadata for one Spreadsheet if it is missing.
    pub(crate) fn ensure_spreadsheet_shell(
        &mut self,
        path: &SpreadsheetPath,
        mtime_ns: i64,
        size_bytes: i64,
    ) -> Result<(), VaultError> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let title = path.file_stem();
        let rowid = insert_fts_content(&tx, title)?;
        tx.execute(
            "INSERT INTO spreadsheets
             (path, title, digest, mtime_ns, size_bytes, stored_indexed, displayed_indexed, file_fts_rowid)
             VALUES (?1, ?2, '', ?3, ?4, 0, 0, ?5)",
            params![path.as_str(), title, mtime_ns, size_bytes, rowid],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Re-parses and indexes a single file on disk in one SQLite transaction.
    pub fn reindex_file(
        &mut self,
        vault_root: &Path,
        path: &PagePath,
        explicit_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let mut stale_links = StaleLinks::default();
        let page =
            self.reindex_file_deferring_links(vault_root, path, explicit_rev, &mut stale_links)?;
        self.resolve_stale_links(&stale_links)?;
        Ok(page)
    }

    /// Like [`Self::reindex_file`], but leaves link resolution to a later
    /// [`Self::resolve_stale_links`], which costs the same for one page as for many.
    pub(crate) fn reindex_file_deferring_links(
        &mut self,
        vault_root: &Path,
        path: &PagePath,
        explicit_rev: Option<PageRevision>,
        stale_links: &mut StaleLinks,
    ) -> Result<Page, VaultError> {
        let abs = vault_root.join(path.to_relative_path());
        let meta = fs::metadata(&abs)?;
        let (mtime_ns, size_bytes) = file_stat_tuple(&meta);
        let content = fs::read_to_string(&abs)?;

        let rev = match explicit_rev {
            Some(r) => r,
            None => self
                .get_rev(path)?
                .map_or(PageRevision::new(1), PageRevision::next),
        };

        let old_title: Option<String> = self
            .conn
            .query_row(
                "SELECT title FROM pages WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let page = parse_markdown(path.clone(), rev, &content);
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        upsert_page_in_tx(&tx, &page, mtime_ns, size_bytes)?;
        tx.commit()?;
        stale_links.sources.insert(path.as_str().to_owned());
        if old_title.as_deref() != Some(page.title.as_str()) {
            stale_links.names.extend(page_link_names(path, &page.title));
            if let Some(old_title) = old_title {
                stale_links.names.extend(page_link_names(path, &old_title));
            }
            stale_links.paths.insert(path.as_str().to_ascii_lowercase());
        }
        Ok(page)
    }

    /// Removes a page and cascades its todos/links from the index.
    pub fn remove_page(&mut self, path: &PagePath) -> Result<(), VaultError> {
        let mut stale_links = StaleLinks::default();
        self.remove_page_deferring_links(path, &mut stale_links)?;
        self.resolve_stale_links(&stale_links)
    }

    /// Like [`Self::remove_page`], but leaves link resolution to the caller.
    pub(crate) fn remove_page_deferring_links(
        &mut self,
        path: &PagePath,
        stale_links: &mut StaleLinks,
    ) -> Result<(), VaultError> {
        let old_title: Option<String> = self
            .conn
            .query_row(
                "SELECT title FROM pages WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        delete_page_in_tx(&tx, path.as_str())?;
        tx.commit()?;
        if let Some(old_title) = old_title {
            stale_links.names.extend(page_link_names(path, &old_title));
            stale_links.paths.insert(path.as_str().to_ascii_lowercase());
        }
        Ok(())
    }

    /// Returns the stored revision for `path`, if indexed.
    pub fn get_rev(&self, path: &PagePath) -> Result<Option<PageRevision>, VaultError> {
        let rev: Option<i64> = self
            .conn
            .query_row(
                "SELECT rev FROM pages WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(rev.map(|r| PageRevision::new(r.max(1) as u64)))
    }

    /// Lists indexed pages, optionally filtered to a vault-relative folder prefix.
    pub fn list_pages(&self, folder: Option<&str>) -> Result<Vec<PageSummary>, VaultError> {
        self.list_pages_filtered(folder, None)
    }

    /// Lists indexed pages filtered by optional folder prefix and tag.
    ///
    /// Matching a tag also matches nested tags such as `work/rain` for `work`.
    pub fn list_pages_filtered(
        &self,
        folder: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Vec<PageSummary>, VaultError> {
        let folder_prefix = folder.and_then(|f| {
            let trimmed = f.trim().trim_matches('/');
            (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
        });
        let tag_pages = match tag {
            Some(raw) => match normalize_tag(raw) {
                Some(normalized) => Some(self.page_paths_with_tag(&normalized)?),
                None => Some(HashSet::new()),
            },
            None => None,
        };

        let sql = "
            SELECT
                p.path,
                p.title,
                p.rev,
                p.updated_at,
                COALESCE(SUM(CASE WHEN t.checked = 0 THEN 1 ELSE 0 END), 0) AS open_todos,
                COUNT(t.block_index) AS total_todos
            FROM pages p
            LEFT JOIN todos t ON t.page_path = p.path
            GROUP BY p.path
            ORDER BY p.path ASC
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (path_str, title, rev, updated_at, open_todos, total_todos) = row?;
            if let Some(ref prefix) = folder_prefix
                && !path_str.starts_with(prefix)
            {
                continue;
            }
            if let Some(ref paths) = tag_pages
                && !paths.contains(path_str.as_str())
            {
                continue;
            }
            if let Ok(path) = PagePath::new(path_str) {
                out.push(PageSummary {
                    path,
                    title,
                    rev: PageRevision::new(rev.max(1) as u64),
                    updated_at,
                    open_todos: open_todos.max(0) as usize,
                    total_todos: total_todos.max(0) as usize,
                });
            }
        }
        Ok(out)
    }

    fn page_paths_with_tag(&self, tag: &str) -> Result<HashSet<String>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT page_path FROM page_tags
             WHERE tag = ?1
                OR (length(tag) > length(?1) AND substr(tag, 1, length(?1) + 1) = ?1 || '/')",
        )?;
        let rows = stmt.query_map(params![tag], |row| row.get::<_, String>(0))?;
        let mut out = HashSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out)
    }

    /// Lists all distinct tags with counts of Pages carrying them, ordered by count descending then tag.
    pub fn list_tags(&self) -> Result<Vec<TagSummary>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT tag, COUNT(*) AS count
             FROM page_tags
             GROUP BY tag
             ORDER BY count DESC, tag ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TagSummary {
                tag: row.get::<_, String>(0)?,
                count: row.get::<_, i64>(1)?.max(0) as usize,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Resolves a wikilink target string using the shared Page-first, then
    /// Spreadsheet rules.
    pub fn resolve_link(&self, target: &str) -> Result<Option<VaultItemPath>, VaultError> {
        let trimmed = target.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(resolve_link_with(&IndexedNames::new(self), &trimmed)?)
    }

    /// Resolves a wikilink target string to an indexed [`PagePath`] only.
    pub fn resolve_target(&self, target: &str) -> Result<Option<PagePath>, VaultError> {
        let trimmed = target.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(resolve_page_with(&IndexedNames::new(self), &trimmed)?)
    }

    /// Returns the current Page and Spreadsheet identities used for link resolution.
    pub(crate) fn load_link_candidates(&self) -> Result<LinkCandidates, VaultError> {
        Ok(LinkCandidates {
            pages: NameLookup::new(
                self.load_page_identities()?,
                PagePath::as_str,
                PagePath::file_stem,
            ),
            spreadsheets: self.load_spreadsheet_names()?,
        })
    }

    fn load_spreadsheet_names(&self) -> Result<NameLookup<SpreadsheetPath>, rusqlite::Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, title FROM spreadsheets ORDER BY path ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut spreadsheets = Vec::new();
        for row in rows {
            let (path_str, title) = row?;
            if let Ok(path) = SpreadsheetPath::new(path_str) {
                spreadsheets.push((path, title));
            }
        }
        Ok(NameLookup::new(
            spreadsheets,
            SpreadsheetPath::as_str,
            SpreadsheetPath::file_stem,
        ))
    }

    /// Searches indexed Pages and Spreadsheets using FTS5 prefix matching and BM25 ranking.
    ///
    /// Page hits keep their original shape. Spreadsheet hits are capped at
    /// [`MAX_HITS_PER_SPREADSHEET`] per file and merged by score descending.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, VaultError> {
        let limit = limit.max(1);
        let trimmed = query.trim();
        if trimmed.is_empty() {
            let mut stmt = self
                .conn
                .prepare("SELECT path, title, body_plain FROM pages ORDER BY path ASC LIMIT ?1")?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut hits = Vec::new();
            for row in rows {
                let (path_str, title, body) = row?;
                if let Ok(path) = PagePath::new(path_str) {
                    hits.push(SearchHit::Page(PageSearchHit {
                        path,
                        title,
                        snippet: truncate_snippet(&body, 140),
                        score: 0.0,
                    }));
                }
            }
            return Ok(hits);
        }

        let Some(terms) = query_terms(trimmed) else {
            return Ok(Vec::new());
        };
        let prefix_query = build_fts_from_terms(&terms, true);
        let exact_query = build_fts_from_terms(&terms, false);

        let mut hits = self.search_pages(&prefix_query, limit)?;
        hits.extend(self.search_spreadsheets(&exact_query, &prefix_query, trimmed, limit)?);
        hits.sort_by(|a, b| {
            b.score()
                .total_cmp(&a.score())
                .then_with(|| a.path_str().cmp(b.path_str()))
                .then_with(|| search_hit_tiebreak(a).cmp(&search_hit_tiebreak(b)))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    fn search_pages(&self, fts_query: &str, limit: usize) -> Result<Vec<SearchHit>, VaultError> {
        // Snippets of long pages are slow, so build them only for the hits that are returned.
        let mut stmt = self.conn.prepare_cached(
            "WITH best AS MATERIALIZED (
                 SELECT rowid AS id, path, title, -bm25(pages_fts, 0.0, 5.0, 1.0) AS score
                 FROM pages_fts
                 WHERE pages_fts MATCH ?1
                 ORDER BY score DESC, path ASC
                 LIMIT ?2
             )
             SELECT best.path, best.title, snippet(pages_fts, 2, '[', ']', '...', 16), best.score
             FROM pages_fts CROSS JOIN best ON best.id = +pages_fts.rowid
             WHERE pages_fts MATCH ?1
             ORDER BY best.score DESC, best.path ASC",
        )?;
        let rows = stmt.query_map(params![fts_query, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
            ))
        })?;

        let mut hits = Vec::new();
        for row in rows {
            let (path_str, title, snippet, score) = row?;
            if let Ok(path) = PagePath::new(path_str) {
                hits.push(SearchHit::Page(PageSearchHit {
                    path,
                    title,
                    snippet,
                    score,
                }));
            }
        }
        Ok(hits)
    }

    fn fetch_spreadsheet_matches(
        &self,
        fts_query: &str,
        limit: usize,
    ) -> Result<Vec<SpreadsheetMatchRow>, VaultError> {
        let per_path_cap = MAX_HITS_PER_SPREADSHEET * 4;
        let fetch_limit = limit
            .saturating_mul(MAX_HITS_PER_SPREADSHEET * 4)
            .max(limit);
        let mut stmt = self.conn.prepare(
            "WITH matched AS MATERIALIZED (
                 SELECT
                     COALESCE(s.path, sh.path, r.path) AS path,
                     CASE
                         WHEN s.path IS NOT NULL THEN 0
                         WHEN sh.path IS NOT NULL THEN 1
                         ELSE 2
                     END AS kind,
                     COALESCE(sh.sheet, r.sheet, '') AS sheet,
                     COALESCE(r.row_num, 0) AS row_num,
                     COALESCE(r.cells, '') AS cells,
                     spreadsheet_fts.content AS content,
                     COALESCE(p.title, '') AS title,
                     -bm25(spreadsheet_fts, 4.0, 4.0, 1.0) AS score,
                     spreadsheet_fts.rowid AS fts_rowid
                 FROM spreadsheet_fts
                 LEFT JOIN spreadsheets s ON s.file_fts_rowid = spreadsheet_fts.rowid
                 LEFT JOIN spreadsheet_sheets sh ON sh.fts_rowid = spreadsheet_fts.rowid
                 LEFT JOIN spreadsheet_rows r ON r.fts_rowid = spreadsheet_fts.rowid
                 LEFT JOIN spreadsheets p ON p.path = COALESCE(s.path, sh.path, r.path)
                 WHERE spreadsheet_fts MATCH ?1
             )
             SELECT path, kind, sheet, row_num, cells, content, title, score, fts_rowid FROM (
                 SELECT *, ROW_NUMBER() OVER (
                     PARTITION BY path ORDER BY score DESC, fts_rowid ASC
                 ) AS rn
                 FROM matched
             )
             WHERE rn <= ?2
             ORDER BY score DESC, path ASC, kind ASC, row_num ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![fts_query, per_path_cap as i64, fetch_limit as i64],
            |row| {
                Ok(SpreadsheetMatchRow {
                    rowid: row.get(8)?,
                    path: row.get(0)?,
                    kind: row.get(1)?,
                    sheet: row.get(2)?,
                    row_num: row.get(3)?,
                    cells_json: row.get(4)?,
                    content: row.get(5)?,
                    title: row.get(6)?,
                    base_score: row.get(7)?,
                })
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    fn search_spreadsheets(
        &self,
        exact_query: &str,
        prefix_query: &str,
        raw_query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, VaultError> {
        let exact_rows = self.fetch_spreadsheet_matches(exact_query, limit)?;
        let prefix_rows = self.fetch_spreadsheet_matches(prefix_query, limit)?;
        let mut candidates: HashMap<i64, (SpreadsheetMatchRow, bool)> = HashMap::new();
        for row in exact_rows {
            candidates.insert(row.rowid, (row, true));
        }
        for row in prefix_rows {
            candidates.entry(row.rowid).or_insert((row, false));
        }
        let tokens = query_tokens(raw_query);
        let mut dedup: HashMap<(SpreadsheetPath, String, String), (i64, SpreadsheetSearchHit)> =
            HashMap::new();
        for (row, exact) in candidates.into_values() {
            let Some(path_str) = row.path else {
                continue;
            };
            let Ok(path) = SpreadsheetPath::new(path_str) else {
                continue;
            };
            let (sheet, cell, row_preview, displayed_match) = match row.kind {
                0 => {
                    let first_sheet = self.first_sheet_name(&path)?;
                    let preview = self.first_row_preview(&path, &first_sheet)?;
                    (first_sheet, "A1".to_owned(), preview, true)
                }
                1 => {
                    let preview = self.first_row_preview(&path, &row.sheet)?;
                    (row.sheet, "A1".to_owned(), preview, true)
                }
                _ => {
                    let cells = parse_indexed_cells(&row.cells_json).unwrap_or_default();
                    let (cell, preview) =
                        row_hit_location(&cells, row.row_num.max(1) as u32, &tokens);
                    let displayed_match = tokens.iter().any(|token| {
                        cells
                            .iter()
                            .any(|cell| cell.d.to_lowercase().contains(token.as_str()))
                    });
                    (row.sheet, cell, preview, displayed_match)
                }
            };
            let snippet = if row_preview.is_empty() {
                truncate_snippet(&row.content, ROW_PREVIEW_CHARS)
            } else {
                row_preview.clone()
            };
            let band = match (exact, displayed_match) {
                (true, true) => 4.0,
                (false, true) => 3.0,
                (true, false) => 2.0,
                (false, false) => 1.0,
            };
            let base = row.base_score.max(0.0);
            let score = band + (base / (base + 10.0)) * 0.9;
            let hit = SpreadsheetSearchHit {
                kind: "spreadsheet".to_owned(),
                path,
                title: row.title,
                sheet,
                cell,
                row: row_preview,
                snippet,
                score,
            };
            let key = (hit.path.clone(), hit.sheet.clone(), hit.cell.clone());
            let replace = match dedup.get(&key) {
                None => true,
                Some((existing_kind, existing)) => {
                    row.kind < *existing_kind
                        || (row.kind == *existing_kind && hit.score > existing.score)
                }
            };
            if replace {
                dedup.insert(key, (row.kind, hit));
            }
        }
        let mut hits: Vec<SpreadsheetSearchHit> = dedup.into_values().map(|(_, hit)| hit).collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.sheet.cmp(&b.sheet))
                .then_with(|| a.cell.cmp(&b.cell))
        });
        let mut per_path: HashMap<SpreadsheetPath, usize> = HashMap::new();
        let mut out = Vec::new();
        for hit in hits {
            let count = per_path.entry(hit.path.clone()).or_insert(0);
            if *count >= MAX_HITS_PER_SPREADSHEET {
                continue;
            }
            *count += 1;
            out.push(SearchHit::Spreadsheet(hit));
        }
        Ok(out)
    }

    fn first_sheet_name(&self, path: &SpreadsheetPath) -> Result<String, VaultError> {
        let name: Option<String> = self
            .conn
            .query_row(
                "SELECT sheet FROM spreadsheet_sheets WHERE path = ?1 ORDER BY position ASC, sheet ASC LIMIT 1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(name.unwrap_or_default())
    }

    fn first_row_preview(&self, path: &SpreadsheetPath, sheet: &str) -> Result<String, VaultError> {
        if sheet.is_empty() {
            return Ok(String::new());
        }
        let cells_json: Option<String> = self
            .conn
            .query_row(
                "SELECT cells FROM spreadsheet_rows WHERE path = ?1 AND sheet = ?2 ORDER BY row_num ASC LIMIT 1",
                params![path.as_str(), sheet],
                |row| row.get(0),
            )
            .optional()?;
        let Some(cells_json) = cells_json else {
            return Ok(String::new());
        };
        let cells = parse_indexed_cells(&cells_json).unwrap_or_default();
        Ok(row_preview(&cells))
    }

    /// Lists todos across the vault filtered by completion state and optional page.
    pub fn list_todos(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
    ) -> Result<Vec<TodoItem>, VaultError> {
        self.list_todos_filtered(filter, page, None)
    }

    /// Lists todos filtered by completion state, optional page, and optional tag.
    ///
    /// Matches todos on Pages carrying the tag (including nested tags) as well as
    /// todos whose own text carries `#tag`.
    pub fn list_todos_filtered(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
        tag: Option<&str>,
    ) -> Result<Vec<TodoItem>, VaultError> {
        let mut sql = String::from(
            "SELECT t.page_path, p.title, t.block_index, t.indent, t.checked, t.text
             FROM todos t
             JOIN pages p ON p.path = t.page_path
             WHERE 1 = 1",
        );
        match filter {
            TodoFilter::Open => sql.push_str(" AND t.checked = 0"),
            TodoFilter::Done => sql.push_str(" AND t.checked = 1"),
            TodoFilter::All => {}
        }
        if page.is_some() {
            sql.push_str(" AND t.page_path = ?1");
        }
        sql.push_str(" ORDER BY t.page_path ASC, t.block_index ASC");

        let mut stmt = self.conn.prepare(&sql)?;
        let map_row = |row: &rusqlite::Row<'_>| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
            ))
        };

        let collected = if let Some(p) = page {
            stmt.query_map(params![p.as_str()], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        };

        let tag_filter = tag.map(normalize_tag);
        let page_tag_paths = match &tag_filter {
            Some(Some(normalized)) => Some(self.page_paths_with_tag(normalized)?),
            Some(None) => Some(HashSet::new()),
            None => None,
        };

        let mut out = Vec::with_capacity(collected.len());
        for (page_path, page_title, block_index, indent, checked, text) in collected {
            if let Some(Some(normalized)) = &tag_filter {
                let on_tagged_page = page_tag_paths
                    .as_ref()
                    .is_some_and(|paths| paths.contains(page_path.as_str()));
                let in_todo_text = extract_tags(&text)
                    .iter()
                    .any(|candidate| tag_matches(candidate, normalized));
                if !on_tagged_page && !in_todo_text {
                    continue;
                }
            } else if matches!(tag_filter, Some(None)) {
                continue;
            }
            if let Ok(path) = PagePath::new(page_path) {
                out.push(TodoItem {
                    page_path: path,
                    page_title,
                    block_index: block_index.max(0) as usize,
                    indent: indent.clamp(0, u8::MAX as i64) as u8,
                    checked: checked != 0,
                    text,
                });
            }
        }
        Ok(out)
    }

    /// Returns incoming backlinks pointing to a Page.
    pub fn backlinks(&self, target: &PagePath) -> Result<Vec<Backlink>, VaultError> {
        self.backlinks_to(&VaultItemPath::Page(target.clone()))
    }

    /// Returns incoming backlinks pointing to a Page or Spreadsheet target.
    pub fn backlinks_to(&self, target: &VaultItemPath) -> Result<Vec<Backlink>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT l.source_path, p.title, l.target_raw, l.block_index, l.snippet
             FROM links l
             JOIN pages p ON p.path = l.source_path
             WHERE l.target_path = ?1
             ORDER BY l.source_path ASC, l.block_index ASC",
        )?;
        let rows = stmt.query_map(params![target.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (source_path, source_title, target_raw, block_index, snippet) = row?;
            if let Ok(path) = PagePath::new(source_path) {
                out.push(Backlink {
                    source_path: path,
                    source_title,
                    target_raw,
                    block_index: block_index.max(0) as usize,
                    snippet,
                });
            }
        }
        Ok(out)
    }

    /// Builds the deterministic vault-wide wikilink graph from indexed pages, tags, and links.
    pub fn build_graph(&self) -> Result<VaultGraph, VaultError> {
        let pages = self.list_pages(None)?;
        let mut nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
        for page in pages {
            let id = page.path.as_str().to_owned();
            let folder = page.path.folder().map(str::to_owned);
            nodes.insert(
                id.clone(),
                GraphNode {
                    id,
                    path: Some(page.path),
                    title: page.title,
                    folder,
                    tags: Vec::new(),
                    degree: 0,
                    unresolved: false,
                },
            );
        }

        {
            let mut stmt = self
                .conn
                .prepare("SELECT page_path, tag FROM page_tags ORDER BY page_path ASC, tag ASC")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (page_path, tag) = row?;
                if let Some(node) = nodes.get_mut(&page_path) {
                    node.tags.push(tag);
                }
            }
        }

        let mut edges: BTreeMap<(String, String), bool> = BTreeMap::new();
        let mut unresolved_titles: BTreeMap<String, String> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT source_path, target_raw, target_norm, target_path
                 FROM links
                 ORDER BY source_path ASC, block_index ASC, target_raw ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows {
                let (source_path, target_raw, target_norm, target_path) = row?;
                if !nodes.contains_key(&source_path) {
                    continue;
                }
                if let Some(target_path) = target_path {
                    if target_path.ends_with(".md")
                        && target_path != source_path
                        && nodes.contains_key(&target_path)
                    {
                        edges.insert((source_path, target_path), true);
                    }
                    continue;
                }
                let key = target_norm.trim();
                let title = target_raw.trim();
                if key.is_empty() || title.is_empty() {
                    continue;
                }
                let id = format!("unresolved:{key}");
                unresolved_titles
                    .entry(id.clone())
                    .and_modify(|existing| {
                        if title < existing.as_str() {
                            *existing = title.to_owned();
                        }
                    })
                    .or_insert_with(|| title.to_owned());
                edges.insert((source_path, id), false);
            }
        }

        let mut degrees: BTreeMap<String, usize> = BTreeMap::new();
        for (source, target) in edges.keys() {
            *degrees.entry(source.clone()).or_insert(0) += 1;
            *degrees.entry(target.clone()).or_insert(0) += 1;
        }
        for (id, title) in unresolved_titles {
            let degree = degrees.get(&id).copied().unwrap_or(0);
            nodes.insert(
                id.clone(),
                GraphNode {
                    id,
                    path: None,
                    title,
                    folder: None,
                    tags: Vec::new(),
                    degree,
                    unresolved: true,
                },
            );
        }
        for node in nodes.values_mut() {
            if !node.unresolved {
                node.degree = degrees.get(&node.id).copied().unwrap_or(0);
            }
        }

        let edge_vec = edges
            .into_iter()
            .map(|((source, target), resolved)| GraphEdge {
                source,
                target,
                resolved,
            })
            .collect();
        Ok(VaultGraph {
            nodes: nodes.into_values().collect(),
            edges: edge_vec,
        })
    }

    /// Returns outgoing wikilinks extracted from `source`.
    pub fn outgoing_links(&self, source: &PagePath) -> Result<Vec<OutgoingLink>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT target_raw, alias, target_path, block_index
             FROM links
             WHERE source_path = ?1
             ORDER BY block_index ASC",
        )?;
        let rows = stmt.query_map(params![source.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (target_raw, alias, target_path, block_index) = row?;
            let resolved_path = target_path.as_deref().and_then(|s| PagePath::new(s).ok());
            let resolved_spreadsheet_path = target_path
                .as_deref()
                .and_then(|s| SpreadsheetPath::new(s).ok());
            out.push(OutgoingLink {
                target_raw,
                alias,
                resolved_path,
                resolved_spreadsheet_path,
                block_index: block_index.max(0) as usize,
            });
        }
        Ok(out)
    }

    /// Returns the set of all currently indexed page paths.
    pub fn all_paths(&self) -> Result<HashSet<PagePath>, VaultError> {
        let mut stmt = self.conn.prepare("SELECT path FROM pages")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = HashSet::new();
        for row in rows {
            if let Ok(path) = PagePath::new(row?) {
                out.insert(path);
            }
        }
        Ok(out)
    }

    /// Replaces the disposable calendar sources and events cache in one transaction.
    pub fn replace_calendar_cache(
        &mut self,
        sources: &[CalendarSource],
        events: &[CalendarEvent],
    ) -> Result<(), VaultError> {
        let valid_cals: HashSet<&str> = sources.iter().map(|s| s.id.as_str()).collect();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM calendar_events", [])?;
        tx.execute("DELETE FROM calendars", [])?;

        for src in sources {
            tx.execute(
                "INSERT OR REPLACE INTO calendars (id, provider, account, title, color_hex, read_only)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    src.id,
                    src.provider.as_str(),
                    src.account,
                    src.title,
                    src.color_hex,
                    i64::from(src.read_only),
                ],
            )?;
        }

        for ev in events {
            if !valid_cals.contains(ev.calendar_id.as_str()) {
                continue;
            }
            tx.execute(
                "INSERT OR REPLACE INTO calendar_events
                 (uid, event_id, calendar_id, title, start_at, end_at, all_day, location, url, notes, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    ev.uid,
                    ev.event_id,
                    ev.calendar_id,
                    ev.title,
                    ev.start_at,
                    ev.end_at,
                    i64::from(ev.all_day),
                    ev.location,
                    ev.url,
                    ev.notes,
                    ev.status.as_str(),
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Lists cached calendar sources ordered by account and title, with `enabled` applied.
    pub fn list_calendars(
        &self,
        disabled_ids: &BTreeSet<String>,
    ) -> Result<Vec<CalendarSource>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, provider, account, title, color_hex, read_only
             FROM calendars
             ORDER BY account ASC, title ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, provider, account, title, color_hex, read_only) = row?;
            let enabled = !disabled_ids.contains(&id);
            out.push(CalendarSource {
                id,
                provider: CalendarProviderKind::from_storage(&provider),
                account,
                title,
                color_hex,
                read_only: read_only != 0,
                enabled,
            });
        }
        Ok(out)
    }

    /// Lists cached calendar events intersecting `[from_iso, to_iso]`, joined with linked pages.
    pub fn list_calendar_events(
        &self,
        from_iso: Option<&str>,
        to_iso: Option<&str>,
        disabled_ids: &BTreeSet<String>,
        include_disabled: bool,
    ) -> Result<Vec<CalendarEvent>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT e.uid, e.event_id, e.calendar_id, c.title, c.account, c.color_hex,
                    e.title, e.start_at, e.end_at, e.all_day, e.location, e.url, e.notes,
                    e.status, l.page_path
             FROM calendar_events e
             JOIN calendars c ON c.id = e.calendar_id
             LEFT JOIN calendar_links l ON l.event_uid = e.uid
             WHERE (?1 IS NULL OR e.end_at >= ?1)
               AND (?2 IS NULL OR e.start_at <= ?2)
             ORDER BY e.start_at ASC, e.all_day DESC, e.title ASC",
        )?;
        let rows = stmt.query_map(params![from_iso, to_iso], map_calendar_event_row)?;
        let mut out = Vec::new();
        for row in rows {
            let ev = row?;
            if !include_disabled && disabled_ids.contains(&ev.calendar_id) {
                continue;
            }
            out.push(ev);
        }
        Ok(out)
    }

    /// Looks up a single cached calendar event occurrence by `uid`.
    pub fn get_calendar_event(&self, uid: &str) -> Result<Option<CalendarEvent>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT e.uid, e.event_id, e.calendar_id, c.title, c.account, c.color_hex,
                    e.title, e.start_at, e.end_at, e.all_day, e.location, e.url, e.notes,
                    e.status, l.page_path
             FROM calendar_events e
             JOIN calendars c ON c.id = e.calendar_id
             LEFT JOIN calendar_links l ON l.event_uid = e.uid
             WHERE e.uid = ?1",
        )?;
        let ev = stmt
            .query_row(params![uid], map_calendar_event_row)
            .optional()?;
        Ok(ev)
    }

    /// Returns the vault page linked to a calendar event occurrence UID, if any.
    pub fn find_page_by_calendar_event_uid(
        &self,
        uid: &str,
    ) -> Result<Option<PagePath>, VaultError> {
        let path_str: Option<String> = self
            .conn
            .query_row(
                "SELECT page_path FROM calendar_links WHERE event_uid = ?1",
                params![uid],
                |row| row.get(0),
            )
            .optional()?;
        Ok(path_str.and_then(|s| PagePath::new(s).ok()))
    }

    pub(crate) fn resolve_all_links(&mut self) -> Result<(), VaultError> {
        let candidates = self.load_link_candidates()?;
        let rows: Vec<(i64, String, Option<String>)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT rowid, target_raw, target_path FROM links")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };

        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut update = tx.prepare("UPDATE links SET target_path = ?1 WHERE rowid = ?2")?;
            for (rowid, target_raw, current) in rows {
                let resolved = resolve_link_against(&candidates, &target_raw);
                let resolved = resolved.as_ref().map(VaultItemPath::as_str);
                if resolved != current.as_deref() {
                    update.execute(params![resolved, rowid])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn resolve_links_for_names(
        &mut self,
        names: &BTreeSet<String>,
        paths: &BTreeSet<String>,
    ) -> Result<(), VaultError> {
        self.resolve_stale_links(&StaleLinks {
            sources: BTreeSet::new(),
            names: names.clone(),
            paths: paths.clone(),
        })
    }

    /// Resolves again every link that a set of file changes may have affected.
    pub(crate) fn resolve_stale_links(&mut self, stale: &StaleLinks) -> Result<(), VaultError> {
        let mut affected: BTreeMap<i64, String> = BTreeMap::new();
        {
            let mut collect = |condition: &str, values: &BTreeSet<String>| {
                let mut stmt = self.conn.prepare_cached(&format!(
                    "SELECT rowid, target_raw FROM links WHERE {condition}"
                ))?;
                for value in values {
                    let mut rows = stmt.query(params![value])?;
                    while let Some(row) = rows.next()? {
                        affected.insert(row.get(0)?, row.get(1)?);
                    }
                }
                Ok::<(), rusqlite::Error>(())
            };
            collect("source_path = ?1", &stale.sources)?;
            collect("lower(target_path) = ?1", &stale.paths)?;
            collect("target_norm = ?1", &stale.names)?;
        }
        if !stale.names.is_empty() || !stale.paths.is_empty() {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT rowid, target_raw FROM links WHERE target_path IS NULL")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                affected.insert(row.get(0)?, row.get(1)?);
            }
        }
        if affected.is_empty() {
            return Ok(());
        }
        let resolved: Vec<(i64, Option<VaultItemPath>)> = if affected.len() > MAX_LINKS_BY_QUERY {
            let candidates = self.load_link_candidates()?;
            affected
                .into_iter()
                .map(|(rowid, raw)| (rowid, resolve_link_against(&candidates, &raw)))
                .collect()
        } else {
            let names = IndexedNames::new(self);
            affected
                .into_iter()
                .map(|(rowid, raw)| Ok((rowid, resolve_link_with(&names, &raw)?)))
                .collect::<Result<_, rusqlite::Error>>()?
        };
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut update =
                tx.prepare_cached("UPDATE links SET target_path = ?1 WHERE rowid = ?2")?;
            for (rowid, target) in &resolved {
                update.execute(params![target.as_ref().map(VaultItemPath::as_str), rowid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Opens a second connection to an existing index for the background Spreadsheet indexer.
    pub(crate) fn open_secondary(db_path: &Path) -> Result<Self, VaultError> {
        let conn = Connection::open(db_path)?;
        configure_pragmas(&conn)?;
        Ok(Self { conn })
    }

    /// Lets another thread cut a running statement short; its transaction rolls back.
    pub(crate) fn interrupt_handle(&self) -> rusqlite::InterruptHandle {
        self.conn.get_interrupt_handle()
    }

    /// Returns whether stored cells for `path` are fully indexed, or `None` if unknown.
    pub(crate) fn spreadsheet_stored_indexed(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<Option<bool>, VaultError> {
        let value: Option<i64> = self
            .conn
            .query_row(
                "SELECT stored_indexed FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.map(|v| v != 0))
    }

    /// Returns the stored content digest for a Spreadsheet, if indexed.
    pub(crate) fn spreadsheet_digest(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<Option<String>, VaultError> {
        let digest: Option<String> = self
            .conn
            .query_row(
                "SELECT digest FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(digest)
    }

    /// Lists Spreadsheets whose stored rows still need a full background index.
    pub(crate) fn pending_spreadsheet_paths(&self) -> Result<Vec<SpreadsheetPath>, VaultError> {
        let mut stmt = self.conn.prepare(
            "SELECT path FROM spreadsheets WHERE stored_indexed = 0 OR displayed_indexed = 0 ORDER BY path ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            if let Ok(path) = SpreadsheetPath::new(row?) {
                out.push(path);
            }
        }
        Ok(out)
    }

    /// Writes full stored content rows for a Spreadsheet, replacing any old rows.
    ///
    /// Returns `false` when `digest` no longer matches the row (a newer edit won).
    pub(crate) fn write_spreadsheet_stored_full(
        &mut self,
        path: &SpreadsheetPath,
        title: &str,
        stamp: &SpreadsheetFileStamp,
        sheet_names: &[String],
        rows: &[IndexedSheetRows],
    ) -> Result<bool, VaultError> {
        let SpreadsheetFileStamp {
            digest,
            mtime_ns,
            size_bytes,
        } = stamp;
        let digest = digest.as_str();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<String> = tx
            .query_row(
                "SELECT digest FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        match current {
            None => {
                tx.execute(
                    "INSERT INTO spreadsheets
                     (path, title, digest, mtime_ns, size_bytes, stored_indexed, displayed_indexed, file_fts_rowid)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, NULL)",
                    params![path.as_str(), title, digest, *mtime_ns, *size_bytes],
                )?;
            }
            Some(existing) if !existing.is_empty() && existing != digest => {
                return Ok(false);
            }
            Some(_) => {
                tx.execute(
                    "UPDATE spreadsheets
                     SET title = ?1, digest = ?2, mtime_ns = ?3, size_bytes = ?4,
                         stored_indexed = 0, displayed_indexed = 0
                     WHERE path = ?5",
                    params![title, digest, *mtime_ns, *size_bytes, path.as_str()],
                )?;
            }
        }
        clear_spreadsheet_content_in_tx(&tx, path.as_str(), true)?;
        let file_rowid = insert_fts_content(&tx, title)?;
        tx.execute(
            "UPDATE spreadsheets SET file_fts_rowid = ?1 WHERE path = ?2",
            params![file_rowid, path.as_str()],
        )?;
        for (position, sheet) in sheet_names.iter().enumerate() {
            let rowid = insert_fts_content(&tx, sheet)?;
            tx.execute(
                "INSERT INTO spreadsheet_sheets (path, sheet, position, fts_rowid)
                 VALUES (?1, ?2, ?3, ?4)",
                params![path.as_str(), sheet, position as i64, rowid],
            )?;
        }
        tx.commit()?;

        let mut chunk: Vec<(&str, u32, String)> = Vec::with_capacity(512);
        for sheet_rows in rows {
            for (row_num, cells) in &sheet_rows.rows {
                let json = serde_json::to_string(cells)?;
                chunk.push((sheet_rows.sheet.as_str(), *row_num, json));
                if chunk.len() >= 512
                    && !insert_indexed_row_chunk(&mut self.conn, path, digest, &mut chunk)?
                {
                    return Ok(false);
                }
            }
        }
        if !chunk.is_empty() && !insert_indexed_row_chunk(&mut self.conn, path, digest, &mut chunk)?
        {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<String> = tx
            .query_row(
                "SELECT digest FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref() != Some(digest) {
            return Ok(false);
        }
        tx.execute(
            "UPDATE spreadsheets SET stored_indexed = 1 WHERE path = ?1",
            params![path.as_str()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Writes a newly created Spreadsheet's name and Sheet rows synchronously.
    pub(crate) fn write_spreadsheet_created_shell(
        &mut self,
        path: &SpreadsheetPath,
        title: &str,
        stamp: &SpreadsheetFileStamp,
        sheet_names: &[String],
    ) -> Result<(), VaultError> {
        let SpreadsheetFileStamp {
            digest,
            mtime_ns,
            size_bytes,
        } = stamp;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if spreadsheet_index_exists(&tx, path.as_str())? {
            clear_spreadsheet_content_in_tx(&tx, path.as_str(), true)?;
            tx.execute(
                "UPDATE spreadsheets
                 SET title = ?1, digest = ?2, mtime_ns = ?3, size_bytes = ?4,
                     stored_indexed = 0, displayed_indexed = 0, file_fts_rowid = NULL
                 WHERE path = ?5",
                params![title, digest, mtime_ns, size_bytes, path.as_str()],
            )?;
        } else {
            tx.execute(
                "INSERT INTO spreadsheets
                 (path, title, digest, mtime_ns, size_bytes, stored_indexed, displayed_indexed, file_fts_rowid)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, NULL)",
                params![
                    path.as_str(),
                    title,
                    digest,
                    mtime_ns,
                    size_bytes
                ],
            )?;
        }
        let file_rowid = insert_fts_content(&tx, title)?;
        tx.execute(
            "UPDATE spreadsheets SET file_fts_rowid = ?1 WHERE path = ?2",
            params![file_rowid, path.as_str()],
        )?;
        for (position, sheet) in sheet_names.iter().enumerate() {
            let rowid = insert_fts_content(&tx, sheet)?;
            tx.execute(
                "INSERT INTO spreadsheet_sheets (path, sheet, position, fts_rowid)
                 VALUES (?1, ?2, ?3, ?4)",
                params![path.as_str(), sheet, position as i64, rowid],
            )?;
        }
        tx.commit()?;
        let names = spreadsheet_link_names(path, title);
        let paths = BTreeSet::from([path.as_str().to_ascii_lowercase()]);
        self.resolve_links_for_names(&names, &paths)?;
        Ok(())
    }

    /// Applies incremental stored-cell updates for one committed Edit Batch.
    ///
    /// Returns `false` when the Spreadsheet is not fully stored-indexed yet and
    /// a full background index is needed.
    pub(crate) fn update_spreadsheet_stored_after_edit(
        &mut self,
        path: &SpreadsheetPath,
        spreadsheet: &Spreadsheet,
        touched: &[SheetCellRef],
        digest: &str,
        mtime_ns: i64,
        size_bytes: i64,
    ) -> Result<bool, VaultError> {
        let title = path.file_stem();
        let mut groups: BTreeMap<(String, u32), BTreeMap<u32, Option<String>>> = BTreeMap::new();
        for item in touched {
            let stored = spreadsheet
                .sheet(&item.sheet)
                .and_then(|sheet| stored_text_for_cell(sheet, item.cell));
            groups
                .entry((item.sheet.clone(), item.cell.row))
                .or_default()
                .insert(item.cell.column, stored);
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let stored_indexed: Option<i64> = tx
            .query_row(
                "SELECT stored_indexed FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(stored_indexed) = stored_indexed else {
            tx.execute(
                "INSERT INTO spreadsheets
                 (path, title, digest, mtime_ns, size_bytes, stored_indexed, displayed_indexed, file_fts_rowid)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, NULL)",
                params![path.as_str(), title, digest, mtime_ns, size_bytes],
            )?;
            tx.commit()?;
            return Ok(false);
        };
        tx.execute(
            "UPDATE spreadsheets
             SET title = ?1, digest = ?2, mtime_ns = ?3, size_bytes = ?4
             WHERE path = ?5",
            params![title, digest, mtime_ns, size_bytes, path.as_str()],
        )?;
        if stored_indexed == 0 {
            tx.commit()?;
            return Ok(false);
        }
        for ((sheet, row_num), columns) in groups {
            let sheet_exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM spreadsheet_sheets WHERE path = ?1 AND sheet = ?2",
                    params![path.as_str(), sheet.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            if sheet_exists.is_none() {
                tx.execute(
                    "UPDATE spreadsheets SET stored_indexed = 0, displayed_indexed = 0 WHERE path = ?1",
                    params![path.as_str()],
                )?;
                tx.commit()?;
                return Ok(false);
            }
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT cells, fts_rowid FROM spreadsheet_rows
                     WHERE path = ?1 AND sheet = ?2 AND row_num = ?3",
                    params![path.as_str(), sheet.as_str(), row_num as i64],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let mut cells: BTreeMap<u32, IndexedCell> = existing
                .as_ref()
                .and_then(|(json, _)| parse_indexed_cells(json).ok())
                .map(|list| list.into_iter().map(|cell| (cell.c, cell)).collect())
                .unwrap_or_default();
            let old_fts = existing.as_ref().map(|(_, rowid)| *rowid);
            for (column, stored) in columns {
                match stored {
                    Some(stored) => {
                        let entry = cells.entry(column).or_insert_with(|| IndexedCell {
                            c: column,
                            s: String::new(),
                            d: String::new(),
                        });
                        entry.s = stored;
                        entry.d.clear();
                    }
                    None => {
                        cells.remove(&column);
                    }
                }
            }
            let new_cells: Vec<IndexedCell> = cells.into_values().collect();
            if let Some(old_fts) = old_fts {
                tx.execute(
                    "DELETE FROM spreadsheet_fts WHERE rowid = ?1",
                    params![old_fts],
                )?;
            }
            if new_cells.is_empty() {
                tx.execute(
                    "DELETE FROM spreadsheet_rows WHERE path = ?1 AND sheet = ?2 AND row_num = ?3",
                    params![path.as_str(), sheet.as_str(), row_num as i64],
                )?;
            } else {
                let json = serde_json::to_string(&new_cells)?;
                let fts_rowid = insert_fts_row(&tx, &new_cells)?;
                tx.execute(
                    "INSERT INTO spreadsheet_rows (path, sheet, row_num, cells, fts_rowid)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(path, sheet, row_num) DO UPDATE SET
                        cells = excluded.cells,
                        fts_rowid = excluded.fts_rowid",
                    params![
                        path.as_str(),
                        sheet.as_str(),
                        row_num as i64,
                        json,
                        fts_rowid
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Applies displayed-result updates for a Spreadsheet after calculation.
    ///
    /// `mark_complete` marks the initial full displayed index attempt finished.
    pub(crate) fn apply_spreadsheet_displayed_updates(
        &mut self,
        path: &SpreadsheetPath,
        expected_digest: &str,
        updates: &[IndexedDisplayUpdate],
        mark_complete: bool,
    ) -> Result<bool, VaultError> {
        let mut groups: BTreeMap<(String, u32), BTreeMap<u32, String>> = BTreeMap::new();
        for update in updates {
            groups
                .entry((update.sheet.clone(), update.cell.row))
                .or_default()
                .insert(update.cell.column, update.displayed.clone());
        }
        let groups: Vec<((String, u32), BTreeMap<u32, String>)> = groups.into_iter().collect();
        for chunk in groups.chunks(512) {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: Option<String> = tx
                .query_row(
                    "SELECT digest FROM spreadsheets WHERE path = ?1",
                    params![path.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            if current.as_deref() != Some(expected_digest) {
                return Ok(false);
            }
            for ((sheet, row_num), columns) in chunk {
                let existing: Option<(String, i64)> = tx
                    .query_row(
                        "SELECT cells, fts_rowid FROM spreadsheet_rows
                         WHERE path = ?1 AND sheet = ?2 AND row_num = ?3",
                        params![path.as_str(), sheet.as_str(), *row_num as i64],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let old_fts = existing.as_ref().map(|(_, rowid)| *rowid);
                let mut cells: BTreeMap<u32, IndexedCell> = existing
                    .as_ref()
                    .and_then(|(json, _)| parse_indexed_cells(json).ok())
                    .map(|list| list.into_iter().map(|cell| (cell.c, cell)).collect())
                    .unwrap_or_default();
                for (column, displayed) in columns {
                    if let Some(entry) = cells.get_mut(column) {
                        entry.d = displayed.clone();
                        if entry.s.is_empty() && entry.d.is_empty() {
                            cells.remove(column);
                        }
                    } else if !displayed.is_empty() {
                        cells.insert(
                            *column,
                            IndexedCell {
                                c: *column,
                                s: String::new(),
                                d: displayed.clone(),
                            },
                        );
                    }
                }
                let new_cells: Vec<IndexedCell> = cells.into_values().collect();
                if existing.is_none() && new_cells.is_empty() {
                    continue;
                }
                if let Some(old_fts) = old_fts {
                    tx.execute(
                        "DELETE FROM spreadsheet_fts WHERE rowid = ?1",
                        params![old_fts],
                    )?;
                }
                if new_cells.is_empty() {
                    tx.execute(
                        "DELETE FROM spreadsheet_rows WHERE path = ?1 AND sheet = ?2 AND row_num = ?3",
                        params![path.as_str(), sheet.as_str(), *row_num as i64],
                    )?;
                } else {
                    let json = serde_json::to_string(&new_cells)?;
                    let fts_rowid = insert_fts_row(&tx, &new_cells)?;
                    tx.execute(
                        "INSERT INTO spreadsheet_rows (path, sheet, row_num, cells, fts_rowid)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(path, sheet, row_num) DO UPDATE SET
                            cells = excluded.cells,
                            fts_rowid = excluded.fts_rowid",
                        params![
                            path.as_str(),
                            sheet.as_str(),
                            *row_num as i64,
                            json,
                            fts_rowid
                        ],
                    )?;
                }
            }
            tx.commit()?;
        }
        if mark_complete {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: Option<String> = tx
                .query_row(
                    "SELECT digest FROM spreadsheets WHERE path = ?1",
                    params![path.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            if current.as_deref() != Some(expected_digest) {
                return Ok(false);
            }
            tx.execute(
                "UPDATE spreadsheets SET displayed_indexed = 1 WHERE path = ?1",
                params![path.as_str()],
            )?;
            tx.commit()?;
        }
        Ok(true)
    }

    /// Clears displayed results within ranges so stale results are never searchable as current.
    ///
    /// Marks the Spreadsheet's displayed index incomplete until a newer calculation is written.
    pub(crate) fn clear_spreadsheet_displayed_ranges(
        &mut self,
        path: &SpreadsheetPath,
        expected_digest: &str,
        ranges: &[ChangedRange],
    ) -> Result<bool, VaultError> {
        let mut by_sheet: BTreeMap<&str, Vec<ChangedRange>> = BTreeMap::new();
        for range in ranges {
            by_sheet
                .entry(range.sheet.as_str())
                .or_default()
                .push(range.clone());
        }
        let mut checked_digest = false;
        for (sheet, sheet_ranges) in by_sheet {
            for range in sheet_ranges {
                let row_start = range.range.start.row;
                let row_end = range.range.end.row;
                let col_start = range.range.start.column;
                let col_end = range.range.end.column;
                let mut cursor = row_start;
                loop {
                    let batch: Vec<(u32, String, i64)> = {
                        let mut stmt = self.conn.prepare(
                            "SELECT row_num, cells, fts_rowid FROM spreadsheet_rows
                             WHERE path = ?1 AND sheet = ?2 AND row_num >= ?3 AND row_num <= ?4
                               AND row_num >= ?5
                             ORDER BY row_num ASC LIMIT 256",
                        )?;
                        let rows = stmt.query_map(
                            params![
                                path.as_str(),
                                sheet,
                                row_start as i64,
                                row_end as i64,
                                cursor as i64
                            ],
                            |row| {
                                Ok((
                                    row.get::<_, i64>(0)? as u32,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, i64>(2)?,
                                ))
                            },
                        )?;
                        let mut out = Vec::new();
                        for row in rows {
                            let (row_num, json, fts_rowid) = row?;
                            out.push((row_num, json, fts_rowid));
                        }
                        out
                    };
                    if batch.is_empty() {
                        break;
                    }
                    let last_row = batch.last().map_or(row_end, |(row, _, _)| *row);
                    let tx = self
                        .conn
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    if !checked_digest {
                        let current: Option<String> = tx
                            .query_row(
                                "SELECT digest FROM spreadsheets WHERE path = ?1",
                                params![path.as_str()],
                                |row| row.get(0),
                            )
                            .optional()?;
                        if current.as_deref() != Some(expected_digest) {
                            return Ok(false);
                        }
                        checked_digest = true;
                    }
                    for (row_num, json, fts_rowid) in &batch {
                        let mut cells: Vec<IndexedCell> =
                            parse_indexed_cells(json).unwrap_or_default();
                        for cell in &mut cells {
                            if cell.c >= col_start
                                && cell.c <= col_end
                                && (*row_num) >= row_start
                                && (*row_num) <= row_end
                            {
                                cell.d.clear();
                            }
                        }
                        cells.retain(|cell| !(cell.s.is_empty() && cell.d.is_empty()));
                        tx.execute(
                            "DELETE FROM spreadsheet_fts WHERE rowid = ?1",
                            params![fts_rowid],
                        )?;
                        if cells.is_empty() {
                            tx.execute(
                                "DELETE FROM spreadsheet_rows WHERE path = ?1 AND sheet = ?2 AND row_num = ?3",
                                params![path.as_str(), sheet, *row_num as i64],
                            )?;
                        } else {
                            let json = serde_json::to_string(&cells)?;
                            let new_fts = insert_fts_row(&tx, &cells)?;
                            tx.execute(
                                "UPDATE spreadsheet_rows SET cells = ?1, fts_rowid = ?2
                                 WHERE path = ?3 AND sheet = ?4 AND row_num = ?5",
                                params![json, new_fts, path.as_str(), sheet, *row_num as i64],
                            )?;
                        }
                    }
                    tx.commit()?;
                    if last_row >= row_end {
                        break;
                    }
                    cursor = last_row.saturating_add(1);
                }
            }
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<String> = tx
            .query_row(
                "SELECT digest FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref() != Some(expected_digest) {
            return Ok(false);
        }
        tx.execute(
            "UPDATE spreadsheets SET displayed_indexed = 0 WHERE path = ?1",
            params![path.as_str()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Returns whether displayed results for a Spreadsheet are marked complete.
    pub(crate) fn spreadsheet_displayed_indexed(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<Option<bool>, VaultError> {
        let value: Option<i64> = self
            .conn
            .query_row(
                "SELECT displayed_indexed FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.map(|v| v != 0))
    }

    /// Removes all index rows for one Spreadsheet.
    pub(crate) fn remove_spreadsheet_index(
        &mut self,
        path: &SpreadsheetPath,
    ) -> Result<(), VaultError> {
        let old_title: Option<String> = self
            .conn
            .query_row(
                "SELECT title FROM spreadsheets WHERE path = ?1",
                params![path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        delete_spreadsheet_index_in_tx(&tx, path.as_str())?;
        tx.commit()?;
        if let Some(old_title) = old_title {
            let names = spreadsheet_link_names(path, &old_title);
            let paths = BTreeSet::from([path.as_str().to_ascii_lowercase()]);
            self.resolve_links_for_names(&names, &paths)?;
        }
        Ok(())
    }

    /// Removes all index rows for Spreadsheets under a folder prefix.
    pub(crate) fn remove_spreadsheet_index_under(
        &mut self,
        folder: &str,
    ) -> Result<(), VaultError> {
        let prefix = format!("{folder}/");
        let identities: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT path, title FROM spreadsheets WHERE path LIKE ?1 ESCAPE '\\'")?;
            let pattern = format!("{}%", escape_like(&prefix));
            stmt.query_map(params![pattern], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        if identities.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (path, _) in &identities {
            delete_spreadsheet_index_in_tx(&tx, path)?;
        }
        tx.commit()?;
        let mut names = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for (path, title) in identities {
            if let Ok(sheet_path) = SpreadsheetPath::new(path.clone()) {
                names.extend(spreadsheet_link_names(&sheet_path, &title));
            }
            paths.insert(path.to_ascii_lowercase());
        }
        self.resolve_links_for_names(&names, &paths)?;
        Ok(())
    }

    /// Moves one Spreadsheet's index rows to a new path and updates its title.
    pub(crate) fn rename_spreadsheet_index(
        &mut self,
        from: &SpreadsheetPath,
        to: &SpreadsheetPath,
        new_title: &str,
    ) -> Result<(), VaultError> {
        let old_title: Option<String> = self
            .conn
            .query_row(
                "SELECT title FROM spreadsheets WHERE path = ?1",
                params![from.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if spreadsheet_index_exists(&tx, to.as_str())? {
            delete_spreadsheet_index_in_tx(&tx, to.as_str())?;
        }
        let old_file_fts: Option<i64> = tx
            .query_row(
                "SELECT file_fts_rowid FROM spreadsheets WHERE path = ?1",
                params![from.as_str()],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(old) = old_file_fts {
            tx.execute("DELETE FROM spreadsheet_fts WHERE rowid = ?1", params![old])?;
        }
        let new_file_fts = insert_fts_content(&tx, new_title)?;
        tx.execute(
            "UPDATE spreadsheets
             SET path = ?1, title = ?2, file_fts_rowid = ?3
             WHERE path = ?4",
            params![to.as_str(), new_title, new_file_fts, from.as_str()],
        )?;
        tx.execute(
            "UPDATE spreadsheet_sheets SET path = ?1 WHERE path = ?2",
            params![to.as_str(), from.as_str()],
        )?;
        tx.execute(
            "UPDATE spreadsheet_rows SET path = ?1 WHERE path = ?2",
            params![to.as_str(), from.as_str()],
        )?;
        tx.commit()?;
        let mut names = spreadsheet_link_names(to, new_title);
        if let Some(old_title) = old_title {
            names.extend(spreadsheet_link_names(from, &old_title));
        }
        let paths = BTreeSet::from([
            from.as_str().to_ascii_lowercase(),
            to.as_str().to_ascii_lowercase(),
        ]);
        self.resolve_links_for_names(&names, &paths)?;
        Ok(())
    }

    /// Runs `during` while this connection holds the database write lock, changing nothing.
    pub(crate) fn with_write_lock(&mut self, during: impl FnOnce()) -> Result<(), VaultError> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        during();
        tx.rollback()?;
        Ok(())
    }

    /// Resets a Spreadsheet for a full background re-index after an outside change.
    pub(crate) fn reset_spreadsheet_for_reindex(
        &mut self,
        path: &SpreadsheetPath,
        digest: &str,
        mtime_ns: i64,
        size_bytes: i64,
    ) -> Result<(), VaultError> {
        let title = path.file_stem();
        let existed = {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let existed = spreadsheet_index_exists(&tx, path.as_str())?;
            if existed {
                clear_spreadsheet_content_in_tx(&tx, path.as_str(), true)?;
                tx.execute(
                    "UPDATE spreadsheets
                     SET title = ?1, digest = ?2, mtime_ns = ?3, size_bytes = ?4,
                         stored_indexed = 0, displayed_indexed = 0, file_fts_rowid = NULL
                     WHERE path = ?5",
                    params![title, digest, mtime_ns, size_bytes, path.as_str()],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO spreadsheets
                     (path, title, digest, mtime_ns, size_bytes, stored_indexed, displayed_indexed, file_fts_rowid)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, NULL)",
                    params![path.as_str(), title, digest, mtime_ns, size_bytes],
                )?;
            }
            let file_rowid = insert_fts_content(&tx, title)?;
            tx.execute(
                "UPDATE spreadsheets SET file_fts_rowid = ?1 WHERE path = ?2",
                params![file_rowid, path.as_str()],
            )?;
            tx.commit()?;
            existed
        };
        if !existed {
            let names = spreadsheet_link_names(path, title);
            let paths = BTreeSet::from([path.as_str().to_ascii_lowercase()]);
            self.resolve_links_for_names(&names, &paths)?;
        }
        Ok(())
    }

    fn load_page_identities(&self) -> Result<Vec<(PagePath, String)>, VaultError> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, title FROM pages ORDER BY path ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (path_str, title) = row?;
            if let Ok(path) = PagePath::new(path_str) {
                out.push((path, title));
            }
        }
        Ok(out)
    }
}

fn try_open_and_verify(db_path: &Path) -> Result<Connection, rusqlite::Error> {
    let conn = Connection::open(db_path)?;
    configure_pragmas(&conn)?;
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != INDEX_USER_VERSION {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let check: String = conn.pragma_query_value(None, "quick_check", |row| row.get(0))?;
    if check != "ok" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for table in [
        "pages",
        "pages_fts",
        "todos",
        "links",
        "spreadsheets",
        "spreadsheet_sheets",
        "spreadsheet_rows",
        "spreadsheet_fts",
    ] {
        let exists: Option<String> = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE name = ?1",
                params![table],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(conn)
}

fn tag_matches(candidate: &str, filter: &str) -> bool {
    candidate == filter
        || candidate
            .strip_prefix(filter)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn configure_pragmas(conn: &Connection) -> Result<(), rusqlite::Error> {
    // The default 2 MB cache re-reads the file on every listing of a large vault.
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -32768;",
    )?;
    conn.set_prepared_statement_cache_capacity(64);
    Ok(())
}

fn remove_db_files(db_path: &Path) {
    let _ = fs::remove_file(db_path);
    let wal = db_path.with_extension("db-wal");
    let shm = db_path.with_extension("db-shm");
    let _ = fs::remove_file(wal);
    let _ = fs::remove_file(shm);
}

fn collect_markdown_files(
    root: &Path,
    dir: &Path,
    out: &mut HashMap<PagePath, (i64, i64)>,
) -> Result<(), VaultError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if file_type.is_dir() {
            if name_str.eq_ignore_ascii_case(".rain") || name_str == ".git" {
                continue;
            }
            collect_markdown_files(root, &entry.path(), out)?;
        } else if file_type.is_file() {
            if name_str.starts_with(".rain-tmp-") || !name_str.ends_with(".md") {
                continue;
            }
            if let Ok(rel) = entry.path().strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if let Ok(page_path) = PagePath::new(rel_str) {
                    let meta = entry.metadata()?;
                    out.insert(page_path, file_stat_tuple(&meta));
                }
            }
        }
    }
    Ok(())
}

fn collect_spreadsheet_files(
    root: &Path,
    dir: &Path,
    out: &mut HashMap<SpreadsheetPath, (i64, i64)>,
) -> Result<(), VaultError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if file_type.is_dir() {
            if name_str.eq_ignore_ascii_case(".rain") || name_str == ".git" {
                continue;
            }
            collect_spreadsheet_files(root, &entry.path(), out)?;
        } else if file_type.is_file() {
            if name_str.starts_with(".rain-tmp-") || !name_str.ends_with(".sheet") {
                continue;
            }
            if let Ok(rel) = entry.path().strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if let Ok(path) = SpreadsheetPath::new(rel_str) {
                    let meta = entry.metadata()?;
                    out.insert(path, file_stat_tuple(&meta));
                }
            }
        }
    }
    Ok(())
}

fn file_stat_tuple(meta: &fs::Metadata) -> (i64, i64) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64);
    let size_bytes = meta.len().min(i64::MAX as u64) as i64;
    (mtime_ns, size_bytes)
}

fn page_body_plain(page: &Page) -> String {
    let mut parts: Vec<String> = Vec::new();
    for block in &page.blocks {
        let text = match &block.kind {
            BlockKind::Paragraph { text }
            | BlockKind::Heading { text, .. }
            | BlockKind::Todo { text, .. }
            | BlockKind::Bullet { text }
            | BlockKind::Numbered { text, .. }
            | BlockKind::Quote { text } => inline_to_plain(text),
            BlockKind::Code { code, .. } => code.clone(),
            BlockKind::Image { alt, .. } => alt.clone(),
            BlockKind::RawExtension { body, .. } => body.clone(),
            BlockKind::Divider => continue,
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join("\n")
}

fn block_plain_snippet(page: &Page, block_index: usize) -> String {
    let Some(block) = page.blocks.get(block_index) else {
        return String::new();
    };
    let raw = match &block.kind {
        BlockKind::Paragraph { text }
        | BlockKind::Heading { text, .. }
        | BlockKind::Todo { text, .. }
        | BlockKind::Bullet { text }
        | BlockKind::Numbered { text, .. }
        | BlockKind::Quote { text } => inline_to_plain(text),
        BlockKind::Code { code, .. } => code.clone(),
        BlockKind::Image { alt, .. } => alt.clone(),
        BlockKind::RawExtension { body, .. } => body.clone(),
        BlockKind::Divider => String::new(),
    };
    truncate_snippet(&raw, 160)
}

fn truncate_snippet(s: &str, max_chars: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut out: String = flat.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn page_link_names(path: &PagePath, title: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let path_lower = path.as_str().to_ascii_lowercase();
    names.insert(path_lower.clone());
    if let Some(without_md) = path_lower.strip_suffix(".md") {
        names.insert(without_md.to_owned());
    }
    names.insert(path.file_stem().to_ascii_lowercase());
    names.insert(title.to_ascii_lowercase());
    names
}

fn spreadsheet_link_names(path: &SpreadsheetPath, title: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let path_lower = path.as_str().to_ascii_lowercase();
    names.insert(path_lower.clone());
    if let Some(without_sheet) = path_lower.strip_suffix(".sheet") {
        names.insert(without_sheet.to_owned());
    }
    names.insert(path.file_stem().to_ascii_lowercase());
    names.insert(title.to_ascii_lowercase());
    names.insert(format!("{}.sheet", title.to_ascii_lowercase()));
    names
}

/// Links whose target may have changed since they were last resolved.
#[derive(Debug, Default)]
pub(crate) struct StaleLinks {
    /// Pages whose own links were rewritten.
    sources: BTreeSet<String>,
    /// Lowercase names that a changed file gained or lost.
    names: BTreeSet<String>,
    /// Lowercase paths of files that were added, retitled or removed.
    paths: BTreeSet<String>,
}

/// Current Page and Spreadsheet identities used by the single link resolution rule.
///
/// Resolving many links must not scan every file per link, so names are looked up in maps.
#[derive(Clone, Debug, Default)]
pub(crate) struct LinkCandidates {
    pages: NameLookup<PagePath>,
    spreadsheets: NameLookup<SpreadsheetPath>,
}

/// Maps from each name a wikilink can use to the file that wins that name.
#[derive(Clone, Debug)]
struct NameLookup<P> {
    paths: Vec<P>,
    by_path: HashMap<String, usize>,
    by_path_lower: HashMap<String, usize>,
    by_title_lower: HashMap<String, usize>,
    by_stem_lower: HashMap<String, usize>,
}

impl<P> Default for NameLookup<P> {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            by_path: HashMap::new(),
            by_path_lower: HashMap::new(),
            by_title_lower: HashMap::new(),
            by_stem_lower: HashMap::new(),
        }
    }
}

impl<P> NameLookup<P> {
    /// `files` must be sorted by path, which decides between paths differing only in case.
    fn new(files: Vec<(P, String)>, as_str: fn(&P) -> &str, stem: fn(&P) -> &str) -> Self {
        let count = files.len();
        let mut lookup = Self {
            paths: Vec::with_capacity(count),
            by_path: HashMap::with_capacity(count),
            by_path_lower: HashMap::with_capacity(count),
            by_title_lower: HashMap::with_capacity(count),
            by_stem_lower: HashMap::with_capacity(count),
        };
        let mut ranked: Vec<usize> = (0..count).collect();
        ranked.sort_by_key(|&index| {
            let path = as_str(&files[index].0);
            (path.len(), path)
        });
        // A shared title or stem goes to the shortest path, then the alphabetically first.
        for index in ranked {
            let (path, title) = &files[index];
            lookup
                .by_title_lower
                .entry(title.to_ascii_lowercase())
                .or_insert(index);
            lookup
                .by_stem_lower
                .entry(stem(path).to_ascii_lowercase())
                .or_insert(index);
        }
        for (index, (path, _)) in files.into_iter().enumerate() {
            let text = as_str(&path);
            lookup.by_path.insert(text.to_owned(), index);
            lookup
                .by_path_lower
                .entry(text.to_ascii_lowercase())
                .or_insert(index);
            lookup.paths.push(path);
        }
        lookup
    }

    /// Finds `path` exactly, then ignoring ASCII case.
    fn find_path(&self, path: &str) -> Option<&P> {
        self.by_path
            .get(path)
            .or_else(|| self.by_path_lower.get(&path.to_ascii_lowercase()))
            .map(|&index| &self.paths[index])
    }

    fn find_title(&self, lower: &str) -> Option<&P> {
        self.by_title_lower
            .get(lower)
            .map(|&index| &self.paths[index])
    }

    fn find_stem(&self, lower: &str) -> Option<&P> {
        self.by_stem_lower
            .get(lower)
            .map(|&index| &self.paths[index])
    }
}

/// Where the link resolution rule looks names up. Names ending in `_lower` are ASCII lowercase.
trait LinkNames {
    type Error;

    /// Finds a Page by path: exactly, then ignoring ASCII case.
    fn page_by_path(&self, path: &str) -> Result<Option<PagePath>, Self::Error>;
    fn page_by_title(&self, title_lower: &str) -> Result<Option<PagePath>, Self::Error>;
    fn page_by_stem(&self, stem_lower: &str) -> Result<Option<PagePath>, Self::Error>;
    fn spreadsheets(&self) -> Result<&NameLookup<SpreadsheetPath>, Self::Error>;
}

impl LinkNames for LinkCandidates {
    type Error = Infallible;

    fn page_by_path(&self, path: &str) -> Result<Option<PagePath>, Infallible> {
        Ok(self.pages.find_path(path).cloned())
    }

    fn page_by_title(&self, title_lower: &str) -> Result<Option<PagePath>, Infallible> {
        Ok(self.pages.find_title(title_lower).cloned())
    }

    fn page_by_stem(&self, stem_lower: &str) -> Result<Option<PagePath>, Infallible> {
        Ok(self.pages.find_stem(stem_lower).cloned())
    }

    fn spreadsheets(&self) -> Result<&NameLookup<SpreadsheetPath>, Infallible> {
        Ok(&self.spreadsheets)
    }
}

/// Looks Page names up in SQLite, so resolving a few links does not load every Page.
struct IndexedNames<'a> {
    index: &'a VaultIndex,
    spreadsheets: OnceCell<NameLookup<SpreadsheetPath>>,
}

impl<'a> IndexedNames<'a> {
    fn new(index: &'a VaultIndex) -> Self {
        Self {
            index,
            spreadsheets: OnceCell::new(),
        }
    }

    fn page(&self, sql: &str, name: &str) -> Result<Option<PagePath>, rusqlite::Error> {
        let path: Option<String> = self
            .index
            .conn
            .prepare_cached(sql)?
            .query_row(params![name], |row| row.get(0))
            .optional()?;
        Ok(path.and_then(|path| PagePath::new(path).ok()))
    }
}

impl LinkNames for IndexedNames<'_> {
    type Error = rusqlite::Error;

    fn page_by_path(&self, path: &str) -> Result<Option<PagePath>, rusqlite::Error> {
        let exact = self.page("SELECT path FROM pages WHERE path = ?1", path)?;
        if exact.is_some() {
            return Ok(exact);
        }
        self.page(
            "SELECT path FROM pages WHERE lower(path) = ?1 ORDER BY path LIMIT 1",
            &path.to_ascii_lowercase(),
        )
    }

    fn page_by_title(&self, title_lower: &str) -> Result<Option<PagePath>, rusqlite::Error> {
        self.page(
            "SELECT path FROM pages WHERE lower(title) = ?1
             ORDER BY octet_length(path), path LIMIT 1",
            title_lower,
        )
    }

    fn page_by_stem(&self, stem_lower: &str) -> Result<Option<PagePath>, rusqlite::Error> {
        self.page(
            "SELECT path FROM pages WHERE stem_lower = ?1
             ORDER BY octet_length(path), path LIMIT 1",
            stem_lower,
        )
    }

    fn spreadsheets(&self) -> Result<&NameLookup<SpreadsheetPath>, rusqlite::Error> {
        if let Some(names) = self.spreadsheets.get() {
            return Ok(names);
        }
        let names = self.index.load_spreadsheet_names()?;
        Ok(self.spreadsheets.get_or_init(|| names))
    }
}

/// Resolves a wikilink target against names loaded for bulk work.
pub(crate) fn resolve_link_against(
    candidates: &LinkCandidates,
    raw: &str,
) -> Option<VaultItemPath> {
    let Ok(resolved) = resolve_link_with(candidates, raw);
    resolved
}

/// Decides what a wikilink target means. Used by opening, Backlinks, search and rename.
///
/// `[[Name.sheet]]` always means a Spreadsheet. `[[Name.md]]` only a Page.
/// A plain `[[Name]]` tries every existing Page rule first, then Spreadsheets.
fn resolve_link_with<N: LinkNames>(
    names: &N,
    raw: &str,
) -> Result<Option<VaultItemPath>, N::Error> {
    let target = raw.trim().replace('\\', "/");
    if target.is_empty() {
        return Ok(None);
    }
    let lower = target.to_ascii_lowercase();
    let explicit_sheet = lower.ends_with(".sheet");
    if !explicit_sheet {
        let page = resolve_page_with(names, &target)?;
        if page.is_some() || lower.ends_with(".md") {
            return Ok(page.map(VaultItemPath::Page));
        }
    }
    let sheet = resolve_spreadsheet_against(names.spreadsheets()?, &target, explicit_sheet);
    Ok(sheet.map(VaultItemPath::Spreadsheet))
}

/// Tries the path, the path plus `.md`, the title, then the filename stem.
fn resolve_page_with<N: LinkNames>(names: &N, target: &str) -> Result<Option<PagePath>, N::Error> {
    if let Some(page) = names.page_by_path(target)? {
        return Ok(Some(page));
    }
    if !target.ends_with(".md")
        && let Some(page) = names.page_by_path(&format!("{target}.md"))?
    {
        return Ok(Some(page));
    }
    let lower = target.to_ascii_lowercase();
    if let Some(page) = names.page_by_title(&lower)? {
        return Ok(Some(page));
    }
    names.page_by_stem(&lower)
}

/// Tries the path, the path plus `.sheet`, then titles and filename stems together.
fn resolve_spreadsheet_against(
    sheets: &NameLookup<SpreadsheetPath>,
    target: &str,
    explicit: bool,
) -> Option<SpreadsheetPath> {
    let lower = target.to_ascii_lowercase();
    let stem = if explicit {
        &lower[..lower.len() - ".sheet".len()]
    } else {
        lower.as_str()
    };
    sheets
        .find_path(target)
        .or_else(|| {
            (!explicit)
                .then(|| sheets.find_path(&format!("{target}.sheet")))
                .flatten()
        })
        .or_else(|| {
            [
                sheets.find_title(&lower),
                sheets.find_title(stem),
                sheets.find_stem(stem),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|path| (path.as_str().len(), path.as_str()))
        })
        .cloned()
}
fn normalize_link_target(raw: &str) -> String {
    raw.trim().replace('\\', "/").to_ascii_lowercase()
}

fn query_terms(raw: &str) -> Option<Vec<String>> {
    let mut terms = Vec::new();
    for part in raw.split_whitespace() {
        let mut current = String::new();
        for ch in part.chars() {
            if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                current.push(ch);
            } else if !current.is_empty() {
                terms.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            terms.push(current);
        }
    }
    (!terms.is_empty()).then_some(terms)
}

fn build_fts_from_terms(terms: &[String], prefix: bool) -> String {
    terms
        .iter()
        .map(|term| {
            if prefix {
                format!("\"{term}\"*")
            } else {
                format!("\"{term}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

struct SpreadsheetMatchRow {
    rowid: i64,
    path: Option<String>,
    kind: i64,
    sheet: String,
    row_num: i64,
    cells_json: String,
    content: String,
    title: String,
    base_score: f64,
}

/// File identity digest and stat captured when a Spreadsheet was indexed.
#[derive(Clone, Debug)]
pub(crate) struct SpreadsheetFileStamp {
    /// SHA-256 hex digest of the file bytes.
    pub digest: String,
    /// Modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    /// File size in bytes.
    pub size_bytes: i64,
}

/// One indexed cell in a spreadsheet row.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct IndexedCell {
    /// 1-based column.
    #[serde(rename = "c")]
    pub c: u32,
    /// Stored contents as written in the file.
    #[serde(rename = "s")]
    pub s: String,
    /// Displayed/calculated value (empty until calculation is ready).
    #[serde(rename = "d")]
    pub d: String,
}

/// All indexed non-empty rows of one Sheet.
#[derive(Clone, Debug)]
pub(crate) struct IndexedSheetRows {
    /// Sheet name.
    pub sheet: String,
    /// Row number and cells sorted by column.
    pub rows: Vec<(u32, Vec<IndexedCell>)>,
}

/// One displayed result update produced by a calculation.
#[derive(Clone, Debug)]
pub(crate) struct IndexedDisplayUpdate {
    /// Sheet name.
    pub sheet: String,
    /// Cell address.
    pub cell: CellRef,
    /// Displayed result text.
    pub displayed: String,
}

/// Builds stored-content index rows and Sheet names from a parsed Spreadsheet.
pub(crate) fn index_sheets_from_spreadsheet(
    spreadsheet: &Spreadsheet,
) -> (Vec<String>, Vec<IndexedSheetRows>) {
    let sheet_names = spreadsheet.sheet_names();
    let mut out = Vec::with_capacity(spreadsheet.sheets.len());
    for sheet in &spreadsheet.sheets {
        let mut by_row: BTreeMap<u32, BTreeMap<u32, IndexedCell>> = BTreeMap::new();
        let mut coords: BTreeSet<CellRef> = sheet.cells.keys().copied().collect();
        coords.extend(sheet.kept_values.keys().copied());
        for cell in coords {
            let Some(stored) = stored_text_for_cell(sheet, cell) else {
                continue;
            };
            if stored.is_empty() {
                continue;
            }
            by_row.entry(cell.row).or_default().insert(
                cell.column,
                IndexedCell {
                    c: cell.column,
                    s: stored,
                    d: String::new(),
                },
            );
        }
        let rows = by_row
            .into_iter()
            .filter_map(|(row_num, cells)| {
                let cells: Vec<IndexedCell> = cells.into_values().collect();
                (!cells.is_empty()).then_some((row_num, cells))
            })
            .collect();
        out.push(IndexedSheetRows {
            sheet: sheet.name.clone(),
            rows,
        });
    }
    (sheet_names, out)
}

fn stored_text_for_cell(sheet: &Sheet, cell: CellRef) -> Option<String> {
    if let Some(formula) = sheet.kept_values.get(&cell) {
        let mut text = formula.clone();
        if let Some(value) = sheet.cells.get(&cell) {
            let rendered = cell_value_text(value);
            if !rendered.is_empty() && rendered != *formula {
                text.push(' ');
                text.push_str(&rendered);
            }
        }
        return Some(text);
    }
    sheet.cells.get(&cell).map(cell_value_text)
}

fn cell_value_text(value: &CellValue) -> String {
    match value {
        CellValue::Text(s) => s.clone(),
        CellValue::Number(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                format!("{n}")
            }
        }
        CellValue::Bool(true) => "TRUE".to_owned(),
        CellValue::Bool(false) => "FALSE".to_owned(),
        CellValue::Date(date) => date.to_iso(),
        CellValue::Formula(s) => s.clone(),
    }
}

fn indexed_row_displayed(cells: &[IndexedCell]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for cell in cells {
        if !cell.d.is_empty() {
            parts.push(cell.d.as_str());
        }
    }
    parts.join(" ")
}

fn indexed_row_stored(cells: &[IndexedCell]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for cell in cells {
        if !cell.s.is_empty() && (cell.d.is_empty() || cell.s != cell.d) {
            parts.push(cell.s.as_str());
        }
    }
    parts.join(" ")
}

fn parse_indexed_cells(json: &str) -> Result<Vec<IndexedCell>, serde_json::Error> {
    serde_json::from_str(json)
}

fn row_preview(cells: &[IndexedCell]) -> String {
    let joined: Vec<&str> = cells
        .iter()
        .map(|cell| {
            if !cell.d.is_empty() {
                cell.d.as_str()
            } else {
                cell.s.as_str()
            }
        })
        .filter(|text| !text.is_empty())
        .collect();
    truncate_snippet(&joined.join(" | "), ROW_PREVIEW_CHARS)
}

fn query_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for part in raw.split_whitespace() {
        let mut current = String::new();
        for ch in part.chars() {
            if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                current.extend(ch.to_lowercase());
            } else if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
    }
    tokens
}

fn row_hit_location(cells: &[IndexedCell], row_num: u32, tokens: &[String]) -> (String, String) {
    let mut best: Option<(usize, &IndexedCell)> = None;
    let mut best_score = 0usize;
    for cell in cells {
        let stored = cell.s.to_lowercase();
        let displayed = cell.d.to_lowercase();
        let score = tokens
            .iter()
            .filter(|token| stored.contains(token.as_str()) || displayed.contains(token.as_str()))
            .count();
        if score > best_score {
            best_score = score;
            best = Some((score, cell));
        }
    }
    let chosen = best.map(|(_, cell)| cell).or_else(|| cells.first());
    let cell_ref = chosen
        .map(|cell| CellRef::new(row_num, cell.c).to_a1())
        .unwrap_or_else(|| CellRef::new(row_num, 1).to_a1());
    (cell_ref, row_preview(cells))
}

fn search_hit_tiebreak(hit: &SearchHit) -> String {
    match hit {
        SearchHit::Page(_) => "0".to_owned(),
        SearchHit::Spreadsheet(h) => format!("1:{}:{}", h.sheet, h.cell),
    }
}

fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Writes one parsed page and everything derived from it; its links stay unresolved.
fn upsert_page_in_tx(
    conn: &Connection,
    page: &Page,
    mtime_ns: i64,
    size_bytes: i64,
) -> Result<(), rusqlite::Error> {
    let body_plain = page_body_plain(page);
    let wikilinks = extract_wikilinks_from_blocks(&page.blocks);
    let updated_at = page.frontmatter.updated.as_deref();

    let page_id: i64 = conn
        .prepare_cached(
            "INSERT INTO pages
                (path, title, stem_lower, rev, mtime_ns, size_bytes, body_plain, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
                title = excluded.title,
                rev = excluded.rev,
                mtime_ns = excluded.mtime_ns,
                size_bytes = excluded.size_bytes,
                body_plain = excluded.body_plain,
                updated_at = excluded.updated_at
             RETURNING id",
        )?
        .query_row(
            params![
                page.path.as_str(),
                page.title,
                page.path.file_stem().to_ascii_lowercase(),
                page.rev.value() as i64,
                mtime_ns,
                size_bytes,
                body_plain,
                updated_at,
            ],
            |row| row.get(0),
        )?;

    conn.prepare_cached("DELETE FROM pages_fts WHERE rowid = ?1")?
        .execute(params![page_id])?;
    conn.prepare_cached(
        "INSERT INTO pages_fts (rowid, path, title, body) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![page_id, page.path.as_str(), page.title, body_plain])?;

    conn.prepare_cached("DELETE FROM todos WHERE page_path = ?1")?
        .execute(params![page.path.as_str()])?;
    for (idx, block) in page.blocks.iter().enumerate() {
        if let BlockKind::Todo { checked, text } = &block.kind {
            conn.prepare_cached(
                "INSERT INTO todos (page_path, block_index, indent, checked, text)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                page.path.as_str(),
                idx as i64,
                block.indent as i64,
                i64::from(*checked),
                text,
            ])?;
        }
    }

    conn.prepare_cached("DELETE FROM links WHERE source_path = ?1")?
        .execute(params![page.path.as_str()])?;
    for (block_idx, link) in wikilinks {
        let snippet = block_plain_snippet(page, block_idx);
        conn.prepare_cached(
            "INSERT INTO links
                (source_path, block_index, target_raw, alias, target_norm, target_path, snippet)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
        )?
        .execute(params![
            page.path.as_str(),
            block_idx as i64,
            link.target,
            link.alias,
            normalize_link_target(&link.target),
            snippet,
        ])?;
    }

    conn.prepare_cached("DELETE FROM page_tags WHERE page_path = ?1")?
        .execute(params![page.path.as_str()])?;
    for tag in extract_page_tags(page) {
        conn.prepare_cached("INSERT OR IGNORE INTO page_tags (page_path, tag) VALUES (?1, ?2)")?
            .execute(params![page.path.as_str(), tag])?;
    }

    conn.prepare_cached("DELETE FROM calendar_links WHERE page_path = ?1")?
        .execute(params![page.path.as_str()])?;
    if let Some(uid) = page
        .frontmatter
        .extra
        .get("calendar_event_uid")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conn.prepare_cached(
            "INSERT OR REPLACE INTO calendar_links (event_uid, page_path) VALUES (?1, ?2)",
        )?
        .execute(params![uid, page.path.as_str()])?;
    }

    Ok(())
}

/// Deletes a page and its search row. `pages_fts.rowid` equals `pages.id`, because finding the
/// row by its unindexed `path` column would read the whole search table.
fn delete_page_in_tx(conn: &Connection, path: &str) -> Result<(), rusqlite::Error> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM pages WHERE path = ?1",
            params![path],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        conn.execute("DELETE FROM pages_fts WHERE rowid = ?1", params![id])?;
        conn.execute("DELETE FROM pages WHERE id = ?1", params![id])?;
    }
    Ok(())
}

fn insert_fts_content(conn: &Connection, content: &str) -> Result<i64, rusqlite::Error> {
    conn.execute(
        "INSERT INTO spreadsheet_fts (content, displayed, stored) VALUES (?1, '', '')",
        params![content],
    )?;
    Ok(conn.last_insert_rowid())
}

fn insert_fts_row(conn: &Connection, cells: &[IndexedCell]) -> Result<i64, rusqlite::Error> {
    conn.execute(
        "INSERT INTO spreadsheet_fts (content, displayed, stored) VALUES ('', ?1, ?2)",
        params![indexed_row_displayed(cells), indexed_row_stored(cells)],
    )?;
    Ok(conn.last_insert_rowid())
}

fn spreadsheet_index_exists(conn: &Connection, path: &str) -> Result<bool, rusqlite::Error> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM spreadsheets WHERE path = ?1",
            params![path],
            |row| row.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn delete_spreadsheet_index_in_tx(conn: &Connection, path: &str) -> Result<(), rusqlite::Error> {
    clear_spreadsheet_content_in_tx(conn, path, true)?;
    conn.execute("DELETE FROM spreadsheets WHERE path = ?1", params![path])?;
    Ok(())
}

fn clear_spreadsheet_content_in_tx(
    conn: &Connection,
    path: &str,
    clear_file_row: bool,
) -> Result<(), rusqlite::Error> {
    let mut rowids: Vec<i64> = Vec::new();
    if clear_file_row {
        let file_rowid: Option<Option<i64>> = conn
            .query_row(
                "SELECT file_fts_rowid FROM spreadsheets WHERE path = ?1",
                params![path],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(Some(rowid)) = file_rowid {
            rowids.push(rowid);
        }
    }
    {
        let mut stmt = conn.prepare("SELECT fts_rowid FROM spreadsheet_sheets WHERE path = ?1")?;
        let rows = stmt.query_map(params![path], |row| row.get::<_, i64>(0))?;
        for row in rows {
            rowids.push(row?);
        }
    }
    {
        let mut stmt = conn.prepare("SELECT fts_rowid FROM spreadsheet_rows WHERE path = ?1")?;
        let rows = stmt.query_map(params![path], |row| row.get::<_, i64>(0))?;
        for row in rows {
            rowids.push(row?);
        }
    }
    for rowid in rowids {
        conn.execute(
            "DELETE FROM spreadsheet_fts WHERE rowid = ?1",
            params![rowid],
        )?;
    }
    conn.execute(
        "DELETE FROM spreadsheet_sheets WHERE path = ?1",
        params![path],
    )?;
    conn.execute(
        "DELETE FROM spreadsheet_rows WHERE path = ?1",
        params![path],
    )?;
    if clear_file_row {
        conn.execute(
            "UPDATE spreadsheets SET file_fts_rowid = NULL WHERE path = ?1",
            params![path],
        )?;
    }
    Ok(())
}

fn insert_indexed_row_chunk(
    conn: &mut Connection,
    path: &SpreadsheetPath,
    digest: &str,
    chunk: &mut Vec<(&str, u32, String)>,
) -> Result<bool, VaultError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let current: Option<String> = tx
        .query_row(
            "SELECT digest FROM spreadsheets WHERE path = ?1",
            params![path.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    if current.as_deref() != Some(digest) {
        return Ok(false);
    }
    for (sheet, row_num, json) in chunk.drain(..) {
        let cells = parse_indexed_cells(&json)?;
        let fts_rowid = insert_fts_row(&tx, &cells)?;
        tx.execute(
            "INSERT INTO spreadsheet_rows (path, sheet, row_num, cells, fts_rowid)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![path.as_str(), sheet, row_num as i64, json, fts_rowid],
        )?;
    }
    tx.commit()?;
    Ok(true)
}

fn map_calendar_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CalendarEvent> {
    let linked_raw: Option<String> = row.get(14)?;
    let status_raw: String = row.get(13)?;
    Ok(CalendarEvent {
        uid: row.get(0)?,
        event_id: row.get(1)?,
        calendar_id: row.get(2)?,
        calendar_title: row.get(3)?,
        account: row.get(4)?,
        color_hex: row.get(5)?,
        title: row.get(6)?,
        start_at: row.get(7)?,
        end_at: row.get(8)?,
        all_day: row.get::<_, i64>(9)? != 0,
        location: row.get(10)?,
        url: row.get(11)?,
        notes: row.get(12)?,
        status: CalendarEventStatus::from_storage(&status_raw),
        linked_page: linked_raw.and_then(|s| PagePath::new(s).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bulk and single-link resolution look names up differently and must never disagree.
    #[test]
    fn map_and_sql_lookups_resolve_links_the_same_way() {
        let mut seed = 42_u64;
        let mut pick = |options: &[&'static str]| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            options[(seed >> 33) as usize % options.len()]
        };
        let folders = ["", "d/", "D/", "d/e/", "é/"];
        let names = [
            "a", "A", "b", "Ab", "aB", "a.md", "b.sheet", "É", "é", "x.MD", "a b",
        ];
        let suffixes = ["", "", ".md", ".sheet", ".MD", ".Sheet"];

        let mut resolved_count = 0;
        for _ in 0..200 {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(SCHEMA_SQL).unwrap();
            let index = VaultIndex { conn };
            for _ in 0..6 {
                let path = PagePath::new(format!("{}{}.md", pick(&folders), pick(&names))).unwrap();
                let mut page = parse_markdown(path, PageRevision::new(1), "");
                page.title = pick(&names).to_owned();
                upsert_page_in_tx(&index.conn, &page, 0, 0).unwrap();
            }
            for _ in 0..3 {
                let path = format!("{}{}.sheet", pick(&folders), pick(&names));
                index
                    .conn
                    .execute(
                        "INSERT OR IGNORE INTO spreadsheets (path, title) VALUES (?1, ?2)",
                        params![path, pick(&names)],
                    )
                    .unwrap();
            }
            let candidates = index.load_link_candidates().unwrap();
            for _ in 0..40 {
                let target = format!("{}{}{}", pick(&folders), pick(&names), pick(&suffixes));
                let by_map = resolve_link_against(&candidates, &target);
                assert_eq!(by_map, index.resolve_link(&target).unwrap(), "{target}");
                resolved_count += usize::from(by_map.is_some());
            }
        }
        assert!(
            resolved_count > 1_000,
            "only {resolved_count} links resolved"
        );
    }
}
