//! Atomic Markdown vault storage with optimistic revision concurrency and advisory locking.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::domain::{
    Backlink, Block, BlockKind, DomainError, Frontmatter, OutgoingLink, Page, PagePath,
    PageRevision, SearchHit, TodoItem, VaultEvent,
};
use crate::index::{PageSummary, SyncReport, TodoFilter, VaultIndex};
use crate::markdown::{parse_frontmatter, parse_markdown, serialize_markdown};
use crate::seed;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const SELF_WRITE_TTL: Duration = Duration::from_secs(5);

/// Errors returned by vault storage and indexing operations.
#[derive(Debug, Error)]
pub enum VaultError {
    /// Domain validation error (for example an invalid [`PagePath`]).
    #[error(transparent)]
    Domain(#[from] DomainError),
    /// Filesystem I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite index error.
    #[error("index error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// JSON serialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Requested page could not be found.
    #[error("page not found: {0}")]
    NotFound(String),
    /// Attempted to create or rename onto an existing page path.
    #[error("page already exists: {0}")]
    AlreadyExists(PagePath),
    /// Optimistic concurrency check failed because `base_rev` was stale.
    #[error("revision conflict: current revision is {current_rev}")]
    Conflict {
        /// Latest revision persisted in the vault.
        current_rev: PageRevision,
        /// Latest parsed page contents.
        current_page: Box<Page>,
    },
    /// Block index was out of range for the target page.
    #[error("block index {block_index} out of range in {path}")]
    InvalidBlockIndex {
        /// Target page path.
        path: PagePath,
        /// Requested zero-based block index.
        block_index: usize,
    },
    /// Referenced block is not a todo item.
    #[error("block index {block_index} in {path} is not a todo")]
    NotATodo {
        /// Target page path.
        path: PagePath,
        /// Requested zero-based block index.
        block_index: usize,
    },
}

/// Short-lived cache of SHA-256 content hashes written by Rain itself so the
/// filesystem watcher suppresses echo events from Rain's own writes/deletes.
#[derive(Default)]
pub struct SelfWriteCache {
    entries: HashMap<PagePath, (Option<[u8; 32]>, Instant)>,
}

impl SelfWriteCache {
    /// Creates an empty [`SelfWriteCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a write of `bytes` to `path`.
    pub fn record_write(&mut self, path: &PagePath, bytes: &[u8]) {
        self.prune_expired();
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        self.entries
            .insert(path.clone(), (Some(digest), Instant::now()));
    }

    /// Records a deletion of `path`.
    pub fn record_delete(&mut self, path: &PagePath) {
        self.prune_expired();
        self.entries.insert(path.clone(), (None, Instant::now()));
    }

    /// Returns `true` when the current on-disk state of `path` matches a recent self-write/delete.
    pub fn matches_file(&mut self, vault_root: &Path, path: &PagePath) -> bool {
        self.prune_expired();
        let Some((expected, _)) = self.entries.get(path) else {
            return false;
        };
        let abs = vault_root.join(path.to_relative_path());
        match expected {
            Some(expected_hash) => match fs::read(&abs) {
                Ok(bytes) => {
                    let actual: [u8; 32] = Sha256::digest(&bytes).into();
                    &actual == expected_hash
                }
                Err(_) => false,
            },
            None => !abs.exists(),
        }
    }

    fn prune_expired(&mut self) {
        let now = Instant::now();
        self.entries
            .retain(|_, (_, ts)| now.saturating_duration_since(*ts) <= SELF_WRITE_TTL);
    }
}

struct VaultLockGuard {
    file: File,
}

impl Drop for VaultLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Authoritative owner of a Markdown vault directory and its derived SQLite index.
pub struct Vault {
    root: PathBuf,
    index: VaultIndex,
    self_writes: Arc<Mutex<SelfWriteCache>>,
}

impl Vault {
    /// Opens an existing or empty vault directory, creating `.rain/` and syncing `.rain/index.db`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, VaultError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        let rain_dir = root.join(".rain");
        fs::create_dir_all(&rain_dir)?;

        let db_path = rain_dir.join("index.db");
        let (mut index, _rebuilt) = VaultIndex::open(&db_path)?;
        index.sync_vault(&root)?;

        Ok(Self {
            root,
            index,
            self_writes: Arc::new(Mutex::new(SelfWriteCache::new())),
        })
    }

    /// Seeds the starter 3-page vault if `root` contains no `.md` files, then opens it.
    pub fn open_or_seed(root: impl AsRef<Path>) -> Result<Self, VaultError> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        seed::seed_starter_vault(root)?;
        Self::open(root)
    }

    /// Returns the vault root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the shared self-write cache handle for wiring into [`crate::VaultWatcher`].
    #[must_use]
    pub fn self_write_cache(&self) -> Arc<Mutex<SelfWriteCache>> {
        Arc::clone(&self.self_writes)
    }

    /// Lists indexed pages, optionally filtered to a vault-relative folder.
    pub fn list_pages(&self, folder: Option<&str>) -> Result<Vec<PageSummary>, VaultError> {
        self.index.list_pages(folder)
    }

    /// Reads a page by exact path, path without `.md`, title, or filename stem without modifying disk.
    pub fn read_page(&self, target: &str) -> Result<Page, VaultError> {
        let Some(path) = self.resolve_wikilink(target)? else {
            return Err(VaultError::NotFound(target.to_owned()));
        };
        self.read_page_by_path(&path)
    }

    /// Reads a page by validated [`PagePath`] without rewriting frontmatter-free external files.
    pub fn read_page_by_path(&self, path: &PagePath) -> Result<Page, VaultError> {
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        let content = fs::read_to_string(&abs)?;
        let rev = self.index.get_rev(path)?.unwrap_or(PageRevision::new(1));
        Ok(parse_markdown(path.clone(), rev, &content))
    }

    /// Creates a new page atomically with minimal frontmatter (unless raw frontmatter is supplied).
    pub fn create_page(
        &mut self,
        path: PagePath,
        title: Option<String>,
        body_markdown: Option<String>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.abs_path(&path);
        if abs.exists() {
            return Err(VaultError::AlreadyExists(path));
        }

        let body_raw = body_markdown.unwrap_or_default();
        let (existing_fm, body_part) = parse_frontmatter(&body_raw);
        let markdown = if !existing_fm.is_empty() {
            let mut fm = existing_fm;
            if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                fm.title = Some(t);
            }
            let parsed = parse_markdown(path.clone(), PageRevision::new(1), body_part);
            serialize_markdown(&fm, &parsed.blocks)
        } else {
            let now = Utc::now().to_rfc3339();
            let derived_title = title
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| path.file_stem().to_owned());
            let fm = Frontmatter {
                id: Some(generate_id()?),
                title: Some(derived_title),
                created: Some(now.clone()),
                updated: Some(now),
                extra: Default::default(),
            };
            let parsed = parse_markdown(path.clone(), PageRevision::new(1), &body_raw);
            serialize_markdown(&fm, &parsed.blocks)
        };

        self.write_atomic(&path, markdown.as_bytes())?;
        self.index
            .reindex_file(&self.root, &path, Some(PageRevision::new(1)))
    }

    /// Writes structured frontmatter and blocks to an existing or new page.
    ///
    /// When `base_rev` is supplied and differs from the stored revision, returns
    /// [`VaultError::Conflict`] without touching the file on disk.
    pub fn write_page(
        &mut self,
        path: &PagePath,
        mut frontmatter: Frontmatter,
        blocks: Vec<Block>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev(path, base_rev)?;
        if !frontmatter.is_empty() {
            frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let markdown = serialize_markdown(&frontmatter, &blocks);
        self.write_atomic(path, markdown.as_bytes())?;
        self.index.reindex_file(&self.root, path, Some(next_rev))
    }

    /// Writes raw Markdown verbatim to `path` with optional optimistic concurrency check.
    pub fn write_raw_markdown(
        &mut self,
        path: &PagePath,
        markdown: &str,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev(path, base_rev)?;
        self.write_atomic(path, markdown.as_bytes())?;
        self.index.reindex_file(&self.root, path, Some(next_rev))
    }

    /// Appends blocks to an existing page with optional optimistic concurrency check.
    pub fn append_blocks(
        &mut self,
        path: &PagePath,
        new_blocks: Vec<Block>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev_existing(path, base_rev)?;
        let mut page = self.read_page_by_path(path)?;
        page.blocks.extend(new_blocks);
        if !page.frontmatter.is_empty() {
            page.frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let markdown = serialize_markdown(&page.frontmatter, &page.blocks);
        self.write_atomic(path, markdown.as_bytes())?;
        self.index.reindex_file(&self.root, path, Some(next_rev))
    }

    /// Toggles (or explicitly sets) a todo block in `path`.
    pub fn toggle_todo(
        &mut self,
        path: &PagePath,
        block_index: usize,
        checked: Option<bool>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let next_rev = self.check_base_rev_existing(path, base_rev)?;
        let mut page = self.read_page_by_path(path)?;
        let Some(block) = page.blocks.get_mut(block_index) else {
            return Err(VaultError::InvalidBlockIndex {
                path: path.clone(),
                block_index,
            });
        };
        match &mut block.kind {
            BlockKind::Todo {
                checked: current, ..
            } => {
                *current = checked.unwrap_or(!*current);
            }
            _ => {
                return Err(VaultError::NotATodo {
                    path: path.clone(),
                    block_index,
                });
            }
        }
        if !page.frontmatter.is_empty() {
            page.frontmatter.updated = Some(Utc::now().to_rfc3339());
        }
        let markdown = serialize_markdown(&page.frontmatter, &page.blocks);
        self.write_atomic(path, markdown.as_bytes())?;
        self.index.reindex_file(&self.root, path, Some(next_rev))
    }

    /// Adds a new unchecked todo to `page`, defaulting to `Inbox.md` (if present) or `inbox.md`.
    ///
    /// Returns the updated page and zero-based block index of the added todo.
    pub fn add_todo(
        &mut self,
        text: String,
        page: Option<PagePath>,
    ) -> Result<(Page, usize), VaultError> {
        let target_path = match page {
            Some(p) => p,
            None => self
                .resolve_wikilink("Inbox")?
                .unwrap_or(PagePath::new("inbox.md")?),
        };

        if !self.abs_path(&target_path).exists() {
            let title = target_path.file_stem().to_owned();
            let created = self.create_page(target_path.clone(), Some(title), None)?;
            let block_idx = created.blocks.len();
            let updated = self.append_blocks(
                &target_path,
                vec![Block {
                    id: format!("b{block_idx}"),
                    indent: 0,
                    kind: BlockKind::Todo {
                        checked: false,
                        text,
                    },
                }],
                Some(created.rev),
            )?;
            let idx = updated.blocks.len().saturating_sub(1);
            return Ok((updated, idx));
        }

        let current = self.read_page_by_path(&target_path)?;
        let block_idx = current.blocks.len();
        let updated = self.append_blocks(
            &target_path,
            vec![Block {
                id: format!("b{block_idx}"),
                indent: 0,
                kind: BlockKind::Todo {
                    checked: false,
                    text,
                },
            }],
            Some(current.rev),
        )?;
        let idx = updated.blocks.len().saturating_sub(1);
        Ok((updated, idx))
    }

    /// Deletes a page. Moves to `.rain/trash/<timestamp>-<name>.md` by default;
    /// unlinks permanently when `permanent` is `true`.
    pub fn delete_page(&mut self, path: &PagePath, permanent: bool) -> Result<(), VaultError> {
        let _lock = self.acquire_lock()?;
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }

        self.record_self_delete(path);
        if permanent {
            fs::remove_file(&abs)?;
        } else {
            let trash_dir = self.root.join(".rain").join("trash");
            fs::create_dir_all(&trash_dir)?;
            let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let flat = path.as_str().replace('/', "__");
            let mut dest = trash_dir.join(format!("{stamp}-{flat}"));
            let mut n = 1usize;
            while dest.exists() {
                let stem = flat.strip_suffix(".md").unwrap_or(&flat);
                dest = trash_dir.join(format!("{stamp}-{stem}-{n}.md"));
                n += 1;
            }
            fs::rename(&abs, &dest)?;
        }

        self.index.remove_page(path)?;
        Ok(())
    }

    /// Renames or moves a page, optionally rewriting incoming wikilinks in referencing pages.
    pub fn rename_page(
        &mut self,
        from: &PagePath,
        to: &PagePath,
        update_links: bool,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, VaultError> {
        let _lock = self.acquire_lock()?;
        let from_abs = self.abs_path(from);
        let to_abs = self.abs_path(to);
        if !from_abs.exists() {
            return Err(VaultError::NotFound(from.to_string()));
        }
        if to_abs.exists() && from != to {
            return Err(VaultError::AlreadyExists(to.clone()));
        }
        let next_rev = self.check_base_rev_existing(from, base_rev)?;

        let incoming_sources: HashSet<PagePath> = if update_links {
            self.index
                .backlinks(from)?
                .into_iter()
                .map(|b| b.source_path)
                .collect()
        } else {
            HashSet::new()
        };

        let raw_bytes = fs::read(&from_abs)?;
        self.record_self_delete(from);
        self.write_atomic(to, &raw_bytes)?;
        fs::remove_file(&from_abs)?;

        self.index.remove_page(from)?;
        let renamed_page = self.index.reindex_file(&self.root, to, Some(next_rev))?;

        if update_links {
            let new_target = preferred_wikilink_target(to);
            for mut src_path in incoming_sources {
                if src_path == *from {
                    src_path = to.clone();
                }
                let src_abs = self.abs_path(&src_path);
                if !src_abs.exists() {
                    continue;
                }
                let content = fs::read_to_string(&src_abs)?;
                let rewritten = rewrite_wikilinks_in_markdown(&content, from, &new_target);
                if rewritten != content {
                    self.write_atomic(&src_path, rewritten.as_bytes())?;
                    self.index.reindex_file(&self.root, &src_path, None)?;
                }
            }
        }

        Ok(renamed_page)
    }

    /// Resolves a wikilink target string to a [`PagePath`].
    pub fn resolve_wikilink(&self, target: &str) -> Result<Option<PagePath>, VaultError> {
        self.index.resolve_target(target)
    }

    /// Searches indexed pages using SQLite FTS5.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, VaultError> {
        self.index.search(query, limit)
    }

    /// Lists todos across the vault.
    pub fn list_todos(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
    ) -> Result<Vec<TodoItem>, VaultError> {
        self.index.list_todos(filter, page)
    }

    /// Lists incoming backlinks pointing to `target`.
    pub fn backlinks(&self, target: &PagePath) -> Result<Vec<Backlink>, VaultError> {
        self.index.backlinks(target)
    }

    /// Lists outgoing wikilinks from `source`.
    pub fn outgoing_links(&self, source: &PagePath) -> Result<Vec<OutgoingLink>, VaultError> {
        self.index.outgoing_links(source)
    }

    /// Resyncs specific paths reported by the filesystem watcher, skipping self-writes.
    pub fn resync_paths(&mut self, paths: &[PagePath]) -> Result<Vec<VaultEvent>, VaultError> {
        let mut events = Vec::new();
        for path in paths {
            let is_self = self
                .self_writes
                .lock()
                .map(|mut cache| cache.matches_file(&self.root, path))
                .unwrap_or(false);
            if is_self {
                continue;
            }

            let abs = self.abs_path(path);
            let existed_in_index = self.index.get_rev(path)?.is_some();
            if abs.exists() {
                let page = self.index.reindex_file(&self.root, path, None)?;
                if existed_in_index {
                    events.push(VaultEvent::PageUpdated {
                        path: path.clone(),
                        rev: page.rev,
                    });
                } else {
                    events.push(VaultEvent::PageCreated {
                        path: path.clone(),
                        rev: page.rev,
                    });
                }
            } else if existed_in_index {
                self.index.remove_page(path)?;
                events.push(VaultEvent::PageDeleted { path: path.clone() });
            }
        }
        Ok(events)
    }

    /// Forces a full incremental sync of the vault against the SQLite index.
    pub fn resync_all(&mut self) -> Result<SyncReport, VaultError> {
        self.index.sync_vault(&self.root)
    }

    fn abs_path(&self, path: &PagePath) -> PathBuf {
        self.root.join(path.to_relative_path())
    }

    fn acquire_lock(&self) -> Result<VaultLockGuard, VaultError> {
        let lock_path = self.root.join(".rain").join("vault.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock()?;
        Ok(VaultLockGuard { file })
    }

    fn check_base_rev(
        &self,
        path: &PagePath,
        base_rev: Option<PageRevision>,
    ) -> Result<PageRevision, VaultError> {
        let abs = self.abs_path(path);
        let current_rev = if abs.exists() {
            self.index.get_rev(path)?.unwrap_or(PageRevision::new(1))
        } else {
            return match base_rev {
                None | Some(PageRevision(0)) => Ok(PageRevision::new(1)),
                Some(_) => Err(VaultError::NotFound(path.to_string())),
            };
        };

        if let Some(expected) = base_rev
            && expected != current_rev
        {
            let content = fs::read_to_string(&abs)?;
            let current_page = parse_markdown(path.clone(), current_rev, &content);
            return Err(VaultError::Conflict {
                current_rev,
                current_page: Box::new(current_page),
            });
        }
        Ok(current_rev.next())
    }

    fn check_base_rev_existing(
        &self,
        path: &PagePath,
        base_rev: Option<PageRevision>,
    ) -> Result<PageRevision, VaultError> {
        let abs = self.abs_path(path);
        if !abs.exists() {
            return Err(VaultError::NotFound(path.to_string()));
        }
        self.check_base_rev(path, base_rev)
    }

    fn write_atomic(&self, path: &PagePath, bytes: &[u8]) -> Result<(), VaultError> {
        let abs = self.abs_path(path);
        let parent = abs.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent)?;

        if let Ok(mut cache) = self.self_writes.lock() {
            cache.record_write(path, bytes);
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".rain-tmp-{}-{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &abs)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result?;
        Ok(())
    }

    fn record_self_delete(&self, path: &PagePath) {
        if let Ok(mut cache) = self.self_writes.lock() {
            cache.record_delete(path);
        }
    }
}

fn generate_id() -> Result<String, VaultError> {
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(hex::encode(buf))
}

fn preferred_wikilink_target(path: &PagePath) -> String {
    if path.folder().is_some() {
        path.as_str()
            .strip_suffix(".md")
            .unwrap_or(path.as_str())
            .to_owned()
    } else {
        path.file_stem().to_owned()
    }
}

fn rewrite_wikilinks_in_markdown(input: &str, old_path: &PagePath, new_target: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut fence: Option<(u8, usize)> = None;

    for chunk in input.split_inclusive('\n') {
        let (line, ending) = match chunk.strip_suffix("\r\n") {
            Some(l) => (l, "\r\n"),
            None => match chunk.strip_suffix('\n') {
                Some(l) => (l, "\n"),
                None => (chunk, ""),
            },
        };

        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = fence {
            let count = trimmed
                .as_bytes()
                .iter()
                .take_while(|&&b| b == fence_ch)
                .count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            out.push_str(line);
            out.push_str(ending);
            continue;
        }

        if let Some((ch, len)) = detect_fence_open(trimmed) {
            fence = Some((ch, len));
            out.push_str(line);
            out.push_str(ending);
            continue;
        }

        rewrite_line_wikilinks(line, old_path, new_target, &mut out);
        out.push_str(ending);
    }

    out
}

fn detect_fence_open(trimmed: &str) -> Option<(u8, usize)> {
    let bytes = trimmed.as_bytes();
    let ch = *bytes.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == ch).count();
    if count >= 3 {
        if ch == b'`' && trimmed[count..].contains('`') {
            return None;
        }
        Some((ch, count))
    } else {
        None
    }
}

fn rewrite_line_wikilinks(line: &str, old_path: &PagePath, new_target: &str, out: &mut String) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + ticks;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let close_ticks = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    if close_ticks == ticks {
                        i = j + close_ticks;
                        closed = true;
                        break;
                    }
                    j += close_ticks;
                } else {
                    j += 1;
                }
            }
            if !closed {
                i += ticks;
            }
            continue;
        }

        if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let content_start = i + 2;
            let mut j = content_start;
            let mut invalid = false;
            let mut end_idx = None;
            while j < bytes.len() {
                if bytes[j] == b']' && j + 1 < bytes.len() && bytes[j + 1] == b']' {
                    end_idx = Some(j);
                    break;
                }
                if bytes[j] == b'[' || bytes[j] == b']' {
                    invalid = true;
                    break;
                }
                j += 1;
            }
            if !invalid && let Some(end) = end_idx {
                let inner = &line[content_start..end];
                let (raw_target, alias_opt) = match inner.split_once('|') {
                    Some((t, a)) => (t.trim(), Some(a)),
                    None => (inner.trim(), None),
                };
                if target_matches_page_path(raw_target, old_path) {
                    out.push_str(&line[last..i]);
                    out.push_str("[[");
                    out.push_str(new_target);
                    if let Some(alias) = alias_opt {
                        out.push('|');
                        out.push_str(alias);
                    }
                    out.push_str("]]");
                    i = end + 2;
                    last = i;
                    continue;
                }
                i = end + 2;
                continue;
            }
        }

        i += 1;
    }

    out.push_str(&line[last..]);
}

fn target_matches_page_path(target: &str, path: &PagePath) -> bool {
    let norm = target.replace('\\', "/");
    let without_md = path.as_str().strip_suffix(".md").unwrap_or(path.as_str());
    norm.eq_ignore_ascii_case(path.as_str())
        || norm.eq_ignore_ascii_case(without_md)
        || norm.eq_ignore_ascii_case(path.file_stem())
}
