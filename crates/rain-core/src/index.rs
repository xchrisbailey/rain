//! Disposable SQLite WAL + FTS5 derived index stored at `.rain/index.db`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::domain::{
    Backlink, BlockKind, CalendarEvent, CalendarEventStatus, CalendarProviderKind, CalendarSource,
    OutgoingLink, Page, PagePath, PageRevision, SearchHit, TodoItem,
};
use crate::markdown::{extract_wikilinks_from_blocks, inline_to_plain, parse_markdown};
use crate::vault::VaultError;

/// Schema version stored in SQLite `PRAGMA user_version`.
pub const INDEX_USER_VERSION: u32 = 2;

const SCHEMA_SQL: &str = "
CREATE TABLE pages (
    path       TEXT PRIMARY KEY,
    title      TEXT NOT NULL,
    rev        INTEGER NOT NULL DEFAULT 1,
    mtime_ns   INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    body_plain TEXT NOT NULL,
    updated_at TEXT
);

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

CREATE TABLE links (
    source_path TEXT NOT NULL REFERENCES pages(path) ON DELETE CASCADE,
    block_index INTEGER NOT NULL,
    target_raw  TEXT NOT NULL,
    alias       TEXT,
    target_path TEXT,
    snippet     TEXT NOT NULL
);
CREATE INDEX idx_links_target_path ON links(target_path);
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

        let to_remove: Vec<String> = indexed_meta
            .keys()
            .filter(|p| PagePath::new(p.as_str()).map_or(true, |pp| !disk_files.contains_key(&pp)))
            .cloned()
            .collect();

        if !to_remove.is_empty() {
            any_changed = true;
            let tx = self.conn.transaction()?;
            for path in &to_remove {
                tx.execute("DELETE FROM pages WHERE path = ?1", params![path])?;
                tx.execute("DELETE FROM pages_fts WHERE path = ?1", params![path])?;
                report.removed += 1;
            }
            tx.commit()?;
        }

        for (page_path, (mtime_ns, size_bytes)) in &disk_files {
            if let Some(&(old_mtime, old_size, _old_rev)) = indexed_meta.get(page_path.as_str())
                && old_mtime == *mtime_ns
                && old_size == *size_bytes
            {
                report.unchanged += 1;
                continue;
            }

            let abs = vault_root.join(page_path.to_relative_path());
            let content = match fs::read_to_string(&abs) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let next_rev = indexed_meta
                .get(page_path.as_str())
                .map_or(PageRevision::new(1), |&(_, _, rev)| {
                    PageRevision::new(rev).next()
                });
            let page = parse_markdown(page_path.clone(), next_rev, &content);
            self.upsert_parsed_page(&page, *mtime_ns, *size_bytes)?;
            report.indexed += 1;
            any_changed = true;
        }

        if any_changed {
            self.resolve_all_links()?;
        }

        Ok(report)
    }

    /// Re-parses and indexes a single file on disk in one SQLite transaction.
    pub fn reindex_file(
        &mut self,
        vault_root: &Path,
        path: &PagePath,
        explicit_rev: Option<PageRevision>,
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

        let page = parse_markdown(path.clone(), rev, &content);
        self.upsert_parsed_page(&page, mtime_ns, size_bytes)?;
        self.resolve_links_for_source(path)?;
        self.resolve_incoming_links_targeting(path)?;
        Ok(page)
    }

    /// Removes a page and cascades its todos/links from the index.
    pub fn remove_page(&mut self, path: &PagePath) -> Result<(), VaultError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM pages WHERE path = ?1", params![path.as_str()])?;
        tx.execute(
            "DELETE FROM pages_fts WHERE path = ?1",
            params![path.as_str()],
        )?;
        tx.execute(
            "UPDATE links SET target_path = NULL WHERE target_path = ?1",
            params![path.as_str()],
        )?;
        tx.commit()?;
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
        let folder_prefix = folder.and_then(|f| {
            let trimmed = f.trim().trim_matches('/');
            (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
        });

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

    /// Resolves a wikilink target string (exact path, path without `.md`, title, or stem)
    /// to an indexed [`PagePath`].
    pub fn resolve_target(&self, target: &str) -> Result<Option<PagePath>, VaultError> {
        let trimmed = target.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(None);
        }

        let candidates = self.load_page_identities()?;
        Ok(resolve_against_candidates(&candidates, &trimmed))
    }

    /// Searches indexed pages using FTS5 prefix matching and BM25 ranking.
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
                    hits.push(SearchHit {
                        path,
                        title,
                        snippet: truncate_snippet(&body, 140),
                        score: 0.0,
                    });
                }
            }
            return Ok(hits);
        }

        let Some(fts_query) = build_fts_query(trimmed) else {
            return Ok(Vec::new());
        };

        let mut stmt = self.conn.prepare(
            "SELECT path, title, snippet(pages_fts, 2, '[', ']', '...', 16), -bm25(pages_fts, 0.0, 5.0, 1.0) AS score
             FROM pages_fts
             WHERE pages_fts MATCH ?1
             ORDER BY score DESC, path ASC
             LIMIT ?2",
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
                hits.push(SearchHit {
                    path,
                    title,
                    snippet,
                    score,
                });
            }
        }
        Ok(hits)
    }

    /// Lists todos across the vault filtered by completion state and optional page.
    pub fn list_todos(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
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

        let mut out = Vec::with_capacity(collected.len());
        for (page_path, page_title, block_index, indent, checked, text) in collected {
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

    /// Returns incoming backlinks pointing to `target`.
    pub fn backlinks(&self, target: &PagePath) -> Result<Vec<Backlink>, VaultError> {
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
            let resolved_path = target_path.and_then(|s| PagePath::new(s).ok());
            out.push(OutgoingLink {
                target_raw,
                alias,
                resolved_path,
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

    fn upsert_parsed_page(
        &mut self,
        page: &Page,
        mtime_ns: i64,
        size_bytes: i64,
    ) -> Result<(), VaultError> {
        let body_plain = page_body_plain(page);
        let wikilinks = extract_wikilinks_from_blocks(&page.blocks);
        let updated_at = page.frontmatter.updated.as_deref();

        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO pages (path, title, rev, mtime_ns, size_bytes, body_plain, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
                title = excluded.title,
                rev = excluded.rev,
                mtime_ns = excluded.mtime_ns,
                size_bytes = excluded.size_bytes,
                body_plain = excluded.body_plain,
                updated_at = excluded.updated_at",
            params![
                page.path.as_str(),
                page.title,
                page.rev.value() as i64,
                mtime_ns,
                size_bytes,
                body_plain,
                updated_at,
            ],
        )?;

        tx.execute(
            "DELETE FROM pages_fts WHERE path = ?1",
            params![page.path.as_str()],
        )?;
        tx.execute(
            "INSERT INTO pages_fts (path, title, body) VALUES (?1, ?2, ?3)",
            params![page.path.as_str(), page.title, body_plain],
        )?;

        tx.execute(
            "DELETE FROM todos WHERE page_path = ?1",
            params![page.path.as_str()],
        )?;
        for (idx, block) in page.blocks.iter().enumerate() {
            if let BlockKind::Todo { checked, text } = &block.kind {
                tx.execute(
                    "INSERT INTO todos (page_path, block_index, indent, checked, text)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        page.path.as_str(),
                        idx as i64,
                        block.indent as i64,
                        i64::from(*checked),
                        text,
                    ],
                )?;
            }
        }

        tx.execute(
            "DELETE FROM links WHERE source_path = ?1",
            params![page.path.as_str()],
        )?;
        for (block_idx, link) in wikilinks {
            let snippet = block_plain_snippet(page, block_idx);
            tx.execute(
                "INSERT INTO links (source_path, block_index, target_raw, alias, target_path, snippet)
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                params![
                    page.path.as_str(),
                    block_idx as i64,
                    link.target,
                    link.alias,
                    snippet,
                ],
            )?;
        }

        tx.execute(
            "DELETE FROM calendar_links WHERE page_path = ?1",
            params![page.path.as_str()],
        )?;
        if let Some(uid) = page
            .frontmatter
            .extra
            .get("calendar_event_uid")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            tx.execute(
                "INSERT OR REPLACE INTO calendar_links (event_uid, page_path) VALUES (?1, ?2)",
                params![uid, page.path.as_str()],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Replaces the disposable calendar sources and events cache in one transaction.
    pub fn replace_calendar_cache(
        &mut self,
        sources: &[CalendarSource],
        events: &[CalendarEvent],
    ) -> Result<(), VaultError> {
        let valid_cals: HashSet<&str> = sources.iter().map(|s| s.id.as_str()).collect();
        let tx = self.conn.transaction()?;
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

    fn resolve_all_links(&mut self) -> Result<(), VaultError> {
        let candidates = self.load_page_identities()?;
        let rows: Vec<(String, i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT rowid, target_raw FROM links")
                .map_err(VaultError::from)?;
            stmt.query_map([], |row| {
                Ok((
                    String::new(),
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let tx = self.conn.transaction()?;
        {
            let mut update = tx.prepare("UPDATE links SET target_path = ?1 WHERE rowid = ?2")?;
            for (_, rowid, target_raw) in rows {
                let resolved = resolve_against_candidates(&candidates, &target_raw);
                update.execute(params![resolved.as_ref().map(PagePath::as_str), rowid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn resolve_links_for_source(&mut self, source: &PagePath) -> Result<(), VaultError> {
        let candidates = self.load_page_identities()?;
        let rows: Vec<(i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT rowid, target_raw FROM links WHERE source_path = ?1")?;
            stmt.query_map(params![source.as_str()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let tx = self.conn.transaction()?;
        {
            let mut update = tx.prepare("UPDATE links SET target_path = ?1 WHERE rowid = ?2")?;
            for (rowid, target_raw) in rows {
                let resolved = resolve_against_candidates(&candidates, &target_raw);
                update.execute(params![resolved.as_ref().map(PagePath::as_str), rowid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn resolve_incoming_links_targeting(&mut self, target: &PagePath) -> Result<(), VaultError> {
        let candidates = self.load_page_identities()?;
        let rows: Vec<(i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT rowid, target_raw FROM links WHERE target_path IS NULL")?;
            stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let tx = self.conn.transaction()?;
        {
            let mut update = tx.prepare("UPDATE links SET target_path = ?1 WHERE rowid = ?2")?;
            for (rowid, target_raw) in rows {
                if let Some(resolved) = resolve_against_candidates(&candidates, &target_raw)
                    && resolved == *target
                {
                    update.execute(params![resolved.as_str(), rowid])?;
                }
            }
        }
        tx.commit()?;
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
    for table in ["pages", "pages_fts", "todos", "links"] {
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

fn configure_pragmas(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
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

fn resolve_against_candidates(candidates: &[(PagePath, String)], raw: &str) -> Option<PagePath> {
    let target = raw.trim().replace('\\', "/");
    if target.is_empty() {
        return None;
    }
    let with_md = if target.ends_with(".md") {
        target.clone()
    } else {
        format!("{target}.md")
    };
    let target_lower = target.to_ascii_lowercase();
    let with_md_lower = with_md.to_ascii_lowercase();

    // 1. Exact path
    if let Some((p, _)) = candidates.iter().find(|(p, _)| p.as_str() == target) {
        return Some(p.clone());
    }
    // 2. Case-insensitive path
    if let Some((p, _)) = candidates
        .iter()
        .find(|(p, _)| p.as_str().eq_ignore_ascii_case(&target))
    {
        return Some(p.clone());
    }
    // 3. Exact <target>.md
    if let Some((p, _)) = candidates.iter().find(|(p, _)| p.as_str() == with_md) {
        return Some(p.clone());
    }
    // 4. Case-insensitive <target>.md
    if let Some((p, _)) = candidates
        .iter()
        .find(|(p, _)| p.as_str().eq_ignore_ascii_case(&with_md_lower))
    {
        return Some(p.clone());
    }
    // 5. Case-insensitive title match (deterministic shortest path then alpha)
    let mut title_matches: Vec<&PagePath> = candidates
        .iter()
        .filter(|(_, title)| title.to_ascii_lowercase() == target_lower)
        .map(|(p, _)| p)
        .collect();
    title_matches.sort_by(|a, b| {
        a.as_str()
            .len()
            .cmp(&b.as_str().len())
            .then_with(|| a.as_str().cmp(b.as_str()))
    });
    if let Some(best) = title_matches.first() {
        return Some((*best).clone());
    }
    // 6. Case-insensitive filename stem match
    let mut stem_matches: Vec<&PagePath> = candidates
        .iter()
        .filter(|(p, _)| p.file_stem().eq_ignore_ascii_case(&target))
        .map(|(p, _)| p)
        .collect();
    stem_matches.sort_by(|a, b| {
        a.as_str()
            .len()
            .cmp(&b.as_str().len())
            .then_with(|| a.as_str().cmp(b.as_str()))
    });
    stem_matches.first().map(|p| (*p).clone())
}

fn build_fts_query(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    for part in raw.split_whitespace() {
        let cleaned: String = part
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !cleaned.is_empty() {
            terms.push(format!("\"{cleaned}\"*"));
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" AND "))
    }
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
