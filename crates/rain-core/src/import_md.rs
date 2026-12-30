//! Pure-Rust Markdown and Obsidian folder importer.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic;
use crate::domain::{AttachmentPath, FolderPath, MAX_ATTACHMENT_BYTES, PagePath};
use crate::vault::{Vault, VaultError};

/// How to handle a destination Page path that already exists in the vault.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkdownImportConflictPolicy {
    /// Import under a unique suffixed name such as `Name (2).md`.
    #[default]
    Rename,
    /// Leave the existing Page untouched and skip the incoming Page.
    Skip,
}

/// Options controlling a Markdown folder import.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImportOptions {
    /// Optional destination folder prefix inside the vault.
    #[serde(default)]
    pub dest_folder: Option<String>,
    /// Conflict behavior for existing destination Pages.
    #[serde(default)]
    pub on_conflict: MarkdownImportConflictPolicy,
}

/// One planned Markdown Page import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedMarkdownPage {
    /// Source path relative to the source folder, using forward slashes.
    pub source_rel: String,
    /// Destination vault-relative Page path.
    pub dest_path: PagePath,
    /// Whether the destination collided with an existing Page.
    pub had_conflict: bool,
    /// Whether the Page will be skipped under the `Skip` conflict policy.
    pub skipped: bool,
    /// Number of Obsidian embeds converted in this Page.
    pub converted_embeds: usize,
}

/// One planned attachment copy into the vault's `attachments/` folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedAttachment {
    /// Source path relative to the source folder, using forward slashes.
    pub source_rel: String,
    /// Destination vault-relative attachment path.
    pub dest_path: AttachmentPath,
}

/// Dry-run plan produced by [`plan_markdown_import`] without touching the vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImportPlan {
    /// Source folder passed to the planner.
    pub source_root: PathBuf,
    /// Planned Page imports in deterministic source order.
    pub pages: Vec<PlannedMarkdownPage>,
    /// Referenced attachments to copy.
    pub attachments: Vec<PlannedAttachment>,
    /// Total converted Obsidian embeds across imported Pages.
    pub converted_embeds: usize,
    /// Number of Pages skipped due to conflicts.
    pub skipped_conflicts: usize,
    /// Number of Pages renamed due to conflicts.
    pub renamed_conflicts: usize,
    /// Non-fatal warnings collected while planning.
    pub warnings: Vec<String>,
}

/// Summary returned after executing a Markdown folder import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImportResult {
    /// Vault-relative paths of imported Pages.
    pub imported_pages: Vec<PagePath>,
    /// Vault-relative paths of copied attachments.
    pub imported_attachments: Vec<AttachmentPath>,
    /// Total converted Obsidian embeds across imported Pages.
    pub converted_embeds: usize,
    /// Number of Pages skipped due to conflicts.
    pub skipped_conflicts: usize,
    /// Number of Pages renamed due to conflicts.
    pub renamed_conflicts: usize,
    /// Non-fatal warnings collected while importing.
    pub warnings: Vec<String>,
}

/// Rewrites Obsidian Markdown embeds and callout headers while preserving YAML frontmatter
/// and fenced code blocks verbatim.
///
/// `resolve_attachment` maps an Obsidian embed target (for example `hero.png` or
/// `assets/pic.jpg`) to a vault-relative attachment path, or `None` to leave the embed
/// untouched. Every converted embed increments the returned count.
pub fn rewrite_obsidian_markdown(
    raw: &str,
    resolve_attachment: &mut impl FnMut(&str) -> Option<String>,
) -> (String, usize) {
    let segments: Vec<&str> = raw.split_inclusive('\n').collect();
    let mut out = String::with_capacity(raw.len());
    let mut converted = 0usize;
    let mut index = 0usize;

    if let Some(first) = segments.first() {
        let first_line = first.trim_end_matches(['\n', '\r']);
        let first_line = first_line.strip_prefix('\u{feff}').unwrap_or(first_line);
        if first_line == "---" {
            let mut close = None;
            for (candidate, seg) in segments.iter().enumerate().skip(1) {
                let line = seg.trim_end_matches(['\n', '\r']);
                if line == "---" || line == "..." {
                    close = Some(candidate);
                    break;
                }
            }
            if let Some(close) = close {
                for seg in &segments[..=close] {
                    out.push_str(seg);
                }
                index = close + 1;
            }
        }
    }

    let mut fence: Option<(char, usize)> = None;
    while index < segments.len() {
        let seg = segments[index];
        let (line, ending) = split_line_ending(seg);
        if let Some((fence_char, fence_len)) = fence {
            if is_fence_close(line, fence_char, fence_len) {
                fence = None;
            }
            out.push_str(seg);
            index += 1;
            continue;
        }
        if let Some(open) = parse_fence_open(line) {
            fence = Some(open);
            out.push_str(seg);
            index += 1;
            continue;
        }
        let normalized = normalize_callout_line(line);
        let rewritten = rewrite_embeds_in_line(&normalized, resolve_attachment, &mut converted);
        out.push_str(&rewritten);
        out.push_str(ending);
        index += 1;
    }

    (out, converted)
}

fn split_line_ending(segment: &str) -> (&str, &str) {
    if let Some(line) = segment.strip_suffix("\r\n") {
        (line, &segment[line.len()..])
    } else if let Some(line) = segment.strip_suffix('\n') {
        (line, &segment[line.len()..])
    } else if let Some(line) = segment.strip_suffix('\r') {
        (line, &segment[line.len()..])
    } else {
        (segment, "")
    }
}

fn trim_fence_indent(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut count = 0usize;
    while count < bytes.len() && bytes[count] == b' ' {
        count += 1;
    }
    if count > 3 {
        return None;
    }
    Some(&line[count..])
}

fn parse_fence_open(line: &str) -> Option<(char, usize)> {
    let rest = trim_fence_indent(line)?;
    let ch = rest.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = rest.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    if ch == '`' && rest[len..].contains('`') {
        return None;
    }
    Some((ch, len))
}

fn is_fence_close(line: &str, ch: char, min_len: usize) -> bool {
    let Some(rest) = trim_fence_indent(line) else {
        return false;
    };
    let len = rest.chars().take_while(|&c| c == ch).count();
    if len < min_len {
        return false;
    }
    rest[len..].chars().all(|c| c == ' ' || c == '\t')
}

fn normalize_callout_line(line: &str) -> String {
    let Some(kind) = callout_kind_range(line) else {
        return line.to_owned();
    };
    let (start, end, raw_kind) = kind;
    let mut out = String::with_capacity(line.len());
    out.push_str(&line[..start]);
    out.push_str(&raw_kind.to_ascii_lowercase());
    out.push_str(&line[end..]);
    out
}

fn callout_kind_range(line: &str) -> Option<(usize, usize, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    let mut saw_quote = false;
    while i < bytes.len() && bytes[i] == b'>' {
        saw_quote = true;
        i += 1;
        if i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
    }
    if !saw_quote {
        return None;
    }
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    let rest = line[i..].strip_prefix("[!")?;
    let kind_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if kind_len == 0 || !rest[kind_len..].starts_with(']') {
        return None;
    }
    let kind = &rest[..kind_len];
    if !matches!(
        kind.to_ascii_lowercase().as_str(),
        "note" | "warning" | "tip" | "important" | "caution"
    ) {
        return None;
    }
    let start = i + 2;
    Some((start, start + kind_len, kind))
}

fn rewrite_embeds_in_line(
    line: &str,
    resolve_attachment: &mut impl FnMut(&str) -> Option<String>,
    converted: &mut usize,
) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run_start = i;
            let mut run = 0usize;
            while i + run < bytes.len() && bytes[i + run] == b'`' {
                run += 1;
            }
            let mut j = run_start + run;
            let mut closing = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let mut close_len = 0usize;
                    while j + close_len < bytes.len() && bytes[j + close_len] == b'`' {
                        close_len += 1;
                    }
                    if close_len == run {
                        closing = Some(j + close_len);
                        break;
                    }
                    j += close_len;
                } else {
                    j += 1;
                }
            }
            if let Some(end) = closing {
                out.push_str(&line[seg_start..end]);
                i = end;
                seg_start = end;
                continue;
            }
            i = run_start + run;
            continue;
        }
        if bytes[i] == b'!'
            && line[i..].starts_with("![[")
            && let Some(close_rel) = line[i + 3..].find("]]")
        {
            let inside = &line[i + 3..i + 3 + close_rel];
            if let Some(replacement) = render_embed(inside, resolve_attachment) {
                out.push_str(&line[seg_start..i]);
                out.push_str(&replacement);
                *converted += 1;
                i = i + 3 + close_rel + 2;
                seg_start = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&line[seg_start..]);
    out
}

fn render_embed(
    inside: &str,
    resolve_attachment: &mut impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let mut parts = inside.split('|');
    let target = parts.next().unwrap_or("").trim();
    if target.is_empty() {
        return None;
    }
    let dest = resolve_attachment(target)?;
    let mut alt = None;
    for part in parts {
        let candidate = part.trim();
        if candidate.is_empty() || is_size_alias(candidate) {
            continue;
        }
        alt = Some(candidate.to_owned());
        break;
    }
    let alt = alt.unwrap_or_else(|| target.rsplit('/').next().unwrap_or(target).to_owned());
    Some(format!("![{alt}]({dest})"))
}

fn is_size_alias(alias: &str) -> bool {
    if alias.is_empty() {
        return false;
    }
    if alias.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let lower = alias.to_ascii_lowercase();
    if let Some((width, height)) = lower.split_once('x') {
        return !width.is_empty()
            && !height.is_empty()
            && width.chars().all(|c| c.is_ascii_digit())
            && height.chars().all(|c| c.is_ascii_digit());
    }
    false
}

struct SourceTree {
    root_canon: PathBuf,
    md_files: Vec<String>,
    attachment_set: BTreeSet<String>,
    by_name: BTreeMap<String, Vec<String>>,
    by_rel_lower: BTreeMap<String, String>,
}

fn scan_source_tree(source_dir: &Path) -> Result<SourceTree, VaultError> {
    let meta = match fs::metadata(source_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(VaultError::InvalidImport(format!(
                "source folder does not exist: {}",
                source_dir.display()
            )));
        }
        Err(err) => return Err(VaultError::Io(err)),
    };
    if !meta.is_dir() {
        return Err(VaultError::InvalidImport(format!(
            "source path is not a directory: {}",
            source_dir.display()
        )));
    }
    let root_canon = fs::canonicalize(source_dir)?;
    let mut visited_dirs = BTreeSet::new();
    visited_dirs.insert(root_canon.clone());
    let mut stack: Vec<(PathBuf, String)> = vec![(source_dir.to_path_buf(), String::new())];
    let mut md_files = Vec::new();
    let mut attachments = Vec::new();

    while let Some((dir, rel_prefix)) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            let path = entry.path();
            let file_type = entry.file_type()?;
            let resolved = if file_type.is_symlink() {
                let Ok(target) = fs::canonicalize(&path) else {
                    continue;
                };
                if !target.starts_with(&root_canon) {
                    return Err(VaultError::InvalidImport(format!(
                        "refusing symlink pointing outside source folder: {rel}"
                    )));
                }
                target
            } else {
                path.clone()
            };
            let meta = fs::metadata(&resolved)?;
            if meta.is_dir() {
                let canon = fs::canonicalize(&resolved)?;
                if !canon.starts_with(&root_canon) {
                    return Err(VaultError::InvalidImport(format!(
                        "refusing symlink pointing outside source folder: {rel}"
                    )));
                }
                if visited_dirs.insert(canon) {
                    stack.push((path, rel));
                }
            } else if meta.is_file() {
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".md") {
                    md_files.push(rel);
                } else if lower.ends_with(".sheet") {
                    continue;
                } else {
                    attachments.push(rel);
                }
            }
        }
    }

    md_files.sort();
    attachments.sort();
    let mut attachment_set = BTreeSet::new();
    let mut by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_rel_lower = BTreeMap::new();
    for rel in &attachments {
        attachment_set.insert(rel.clone());
        let base = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
        by_name.entry(base).or_default().push(rel.clone());
        by_rel_lower
            .entry(rel.to_ascii_lowercase())
            .or_insert_with(|| rel.clone());
    }

    Ok(SourceTree {
        root_canon,
        md_files,
        attachment_set,
        by_name,
        by_rel_lower,
    })
}

fn normalize_candidate_rel(base_dir: &str, raw: &str) -> Option<String> {
    let mut segs: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in raw.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                segs.pop()?;
            }
            s => {
                if s.starts_with('.')
                    || s.eq_ignore_ascii_case(".rain")
                    || s.eq_ignore_ascii_case(".git")
                {
                    return None;
                }
                segs.push(s);
            }
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join("/"))
    }
}

fn lookup_attachment_source(tree: &SourceTree, target: &str, note_rel: &str) -> Option<String> {
    let cleaned = target.trim().trim_start_matches('/');
    if cleaned.is_empty() || cleaned.contains('\0') {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".sheet") {
        return None;
    }
    let note_dir = note_rel.rsplit_once('/').map_or("", |(dir, _)| dir);
    if let Some(rel) = normalize_candidate_rel(note_dir, cleaned)
        && tree.attachment_set.contains(&rel)
    {
        return Some(rel);
    }
    if let Some(rel) = normalize_candidate_rel("", cleaned)
        && tree.attachment_set.contains(&rel)
    {
        return Some(rel);
    }
    let lower_clean = cleaned.to_ascii_lowercase();
    if let Some(rel) = tree.by_rel_lower.get(&lower_clean)
        && tree.attachment_set.contains(rel)
    {
        return Some(rel.clone());
    }
    let base = cleaned
        .rsplit('/')
        .next()
        .unwrap_or(cleaned)
        .to_ascii_lowercase();
    if let Some(matches) = tree.by_name.get(&base)
        && let Some(first) = matches.first()
        && tree.attachment_set.contains(first)
    {
        return Some(first.clone());
    }
    None
}

fn looks_like_attachment(target: &str) -> bool {
    let base = target.rsplit('/').next().unwrap_or(target);
    if base.starts_with('.') {
        return false;
    }
    match base.rsplit_once('.') {
        Some((stem, ext)) => !stem.is_empty() && !ext.is_empty(),
        None => false,
    }
}

struct PlanContext<'a> {
    source_dir: &'a Path,
    root_canon: &'a Path,
    vault_root: &'a Path,
    tree: &'a SourceTree,
    attachments: BTreeMap<String, AttachmentPath>,
    attachment_dests_lower: BTreeSet<String>,
    planned_attachments: Vec<PlannedAttachment>,
    warnings: Vec<String>,
    warned: BTreeSet<String>,
    fatal: Option<VaultError>,
}

impl PlanContext<'_> {
    fn warn(&mut self, message: String) {
        if self.warned.insert(message.clone()) {
            self.warnings.push(message);
        }
    }

    fn resolve_target(&mut self, target: &str, note_rel: &str) -> Option<AttachmentPath> {
        let cleaned = target.trim().trim_start_matches('/');
        let lower = cleaned.to_ascii_lowercase();
        if cleaned.is_empty() || lower.ends_with(".md") || lower.ends_with(".sheet") {
            return None;
        }
        let Some(source_rel) = lookup_attachment_source(self.tree, cleaned, note_rel) else {
            if looks_like_attachment(cleaned) {
                self.warn(format!("attachment not found: {cleaned}"));
            }
            return None;
        };
        if let Some(dest) = self.attachments.get(&source_rel) {
            return Some(dest.clone());
        }
        let abs = self.source_dir.join(&source_rel);
        let Ok(canon) = fs::canonicalize(&abs) else {
            return None;
        };
        if !canon.starts_with(self.root_canon) {
            return None;
        }
        let Ok(meta) = fs::metadata(&canon) else {
            return None;
        };
        if !meta.is_file() {
            return None;
        }
        if meta.len() == 0 {
            self.warn(format!("skipping empty attachment: {source_rel}"));
            return None;
        }
        if meta.len() > MAX_ATTACHMENT_BYTES as u64 {
            self.warn(format!(
                "attachment too large to import (max {} MiB): {source_rel}",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            ));
            return None;
        }
        match self.allocate_attachment(&source_rel) {
            Ok(dest) => Some(dest),
            Err(err) => {
                self.fatal = Some(err);
                None
            }
        }
    }

    fn allocate_attachment(&mut self, source_rel: &str) -> Result<AttachmentPath, VaultError> {
        let file_name = source_rel.rsplit('/').next().unwrap_or(source_rel);
        let safe = sanitize_attachment_file_name(file_name);
        let (stem, ext) = match safe.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
            _ => (safe.as_str(), None),
        };
        for counter in 1usize..10_000 {
            let candidate_name = if counter == 1 {
                match ext {
                    Some(ext) => format!("{stem}.{ext}"),
                    None => stem.to_owned(),
                }
            } else {
                match ext {
                    Some(ext) => format!("{stem}-{counter}.{ext}"),
                    None => format!("{stem}-{counter}"),
                }
            };
            let rel = format!("attachments/{candidate_name}");
            let lower = rel.to_ascii_lowercase();
            if self.attachment_dests_lower.contains(&lower) || self.vault_root.join(&rel).exists() {
                continue;
            }
            let Ok(dest) = AttachmentPath::new(&rel) else {
                continue;
            };
            self.attachment_dests_lower.insert(lower);
            self.attachments.insert(source_rel.to_owned(), dest.clone());
            self.planned_attachments.push(PlannedAttachment {
                source_rel: source_rel.to_owned(),
                dest_path: dest.clone(),
            });
            return Ok(dest);
        }
        Err(VaultError::InvalidAttachment(format!(
            "could not find a free attachment name for {source_rel}"
        )))
    }
}

fn sanitize_attachment_file_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|ch| {
            if ch == '/' || ch == '\\' || ch == ':' || ch.is_control() {
                '_'
            } else {
                ch
            }
        })
        .collect();
    out = out
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned();
    if out.is_empty() || out == "." || out == ".." {
        out = "attachment".to_owned();
    }
    let lower = out.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".sheet") {
        out.push_str(".bin");
    }
    out
}

fn normalize_dest_folder(raw: Option<&str>) -> Result<Option<FolderPath>, VaultError> {
    let Some(trimmed) = raw
        .map(str::trim)
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    Ok(Some(FolderPath::new(trimmed)?))
}

fn sanitize_page_dest(raw: &str) -> Option<PagePath> {
    let joined = raw
        .split('/')
        .map(|seg| seg.replace('\\', "_"))
        .collect::<Vec<_>>()
        .join("/");
    PagePath::new(joined).ok()
}

fn unique_page_dest(
    vault_root: &Path,
    base: &PagePath,
    planned_lower: &BTreeSet<String>,
) -> Result<PagePath, VaultError> {
    let stem = base.file_stem();
    let folder = base.folder();
    for suffix in 2usize..10_000 {
        let candidate_raw = match folder {
            Some(dir) => format!("{dir}/{stem} ({suffix}).md"),
            None => format!("{stem} ({suffix}).md"),
        };
        if let Ok(candidate) = PagePath::new(&candidate_raw)
            && !planned_lower.contains(&candidate.as_str().to_ascii_lowercase())
            && !vault_root.join(candidate.to_relative_path()).exists()
        {
            return Ok(candidate);
        }
    }
    Err(VaultError::InvalidImport(format!(
        "could not find a free destination name for {base}"
    )))
}

fn plan_with_tree(
    vault: &Vault,
    source_dir: &Path,
    options: &MarkdownImportOptions,
    tree: &SourceTree,
) -> Result<MarkdownImportPlan, VaultError> {
    let dest_folder = normalize_dest_folder(options.dest_folder.as_deref())?;
    let vault_root = vault.root().to_path_buf();
    let mut ctx = PlanContext {
        source_dir,
        root_canon: &tree.root_canon,
        vault_root: &vault_root,
        tree,
        attachments: BTreeMap::new(),
        attachment_dests_lower: BTreeSet::new(),
        planned_attachments: Vec::new(),
        warnings: Vec::new(),
        warned: BTreeSet::new(),
        fatal: None,
    };
    let mut pages = Vec::new();
    let mut planned_pages_lower: BTreeSet<String> = BTreeSet::new();
    let mut converted_total = 0usize;
    let mut skipped_conflicts = 0usize;
    let mut renamed_conflicts = 0usize;

    for source_rel in &tree.md_files {
        let raw_dest = match &dest_folder {
            Some(folder) => format!("{folder}/{source_rel}"),
            None => source_rel.clone(),
        };
        let Some(base_dest) = sanitize_page_dest(&raw_dest) else {
            ctx.warn(format!(
                "skipping page with invalid destination path: {source_rel}"
            ));
            continue;
        };
        let occupied = planned_pages_lower.contains(&base_dest.as_str().to_ascii_lowercase())
            || vault_root.join(base_dest.to_relative_path()).exists();
        let (dest_path, had_conflict, skipped) = if occupied {
            match options.on_conflict {
                MarkdownImportConflictPolicy::Skip => {
                    skipped_conflicts += 1;
                    (base_dest, true, true)
                }
                MarkdownImportConflictPolicy::Rename => {
                    renamed_conflicts += 1;
                    let renamed = unique_page_dest(&vault_root, &base_dest, &planned_pages_lower)?;
                    (renamed, true, false)
                }
            }
        } else {
            (base_dest, false, false)
        };
        if skipped {
            pages.push(PlannedMarkdownPage {
                source_rel: source_rel.clone(),
                dest_path,
                had_conflict,
                skipped: true,
                converted_embeds: 0,
            });
            continue;
        }
        planned_pages_lower.insert(dest_path.as_str().to_ascii_lowercase());
        let abs = source_dir.join(source_rel);
        let raw = fs::read_to_string(&abs)?;
        let (_, count) = {
            let mut resolver = |target: &str| {
                ctx.resolve_target(target, source_rel)
                    .map(|path| path.as_str().to_owned())
            };
            rewrite_obsidian_markdown(&raw, &mut resolver)
        };
        if let Some(err) = ctx.fatal.take() {
            return Err(err);
        }
        converted_total += count;
        pages.push(PlannedMarkdownPage {
            source_rel: source_rel.clone(),
            dest_path,
            had_conflict,
            skipped: false,
            converted_embeds: count,
        });
    }

    let mut attachments = std::mem::take(&mut ctx.planned_attachments);
    attachments.sort_by(|a, b| a.source_rel.cmp(&b.source_rel));
    Ok(MarkdownImportPlan {
        source_root: source_dir.to_path_buf(),
        pages,
        attachments,
        converted_embeds: converted_total,
        skipped_conflicts,
        renamed_conflicts,
        warnings: ctx.warnings,
    })
}

/// Builds an import plan without writing anything to the vault or source folder.
pub fn plan_markdown_import(
    vault: &Vault,
    source_dir: &Path,
    options: &MarkdownImportOptions,
) -> Result<MarkdownImportPlan, VaultError> {
    let tree = scan_source_tree(source_dir)?;
    plan_with_tree(vault, source_dir, options, &tree)
}

/// Executes a Markdown folder import: copies referenced attachments, writes rewritten Pages,
/// and reindexes the vault.
pub fn execute_markdown_import(
    vault: &mut Vault,
    source_dir: &Path,
    options: &MarkdownImportOptions,
) -> Result<MarkdownImportResult, VaultError> {
    let tree = scan_source_tree(source_dir)?;
    let plan = plan_with_tree(vault, source_dir, options, &tree)?;
    let vault_root = vault.root().to_path_buf();
    let mut imported_attachments = Vec::new();
    let mut source_to_dest: BTreeMap<String, AttachmentPath> = BTreeMap::new();

    for planned in &plan.attachments {
        let src_abs = source_dir.join(&planned.source_rel);
        let canon = fs::canonicalize(&src_abs)?;
        if !canon.starts_with(&tree.root_canon) {
            return Err(VaultError::InvalidImport(format!(
                "refusing attachment outside source folder: {}",
                planned.source_rel
            )));
        }
        let meta = fs::metadata(&canon)?;
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_ATTACHMENT_BYTES as u64 {
            return Err(VaultError::AttachmentTooLarge {
                size_bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                max_bytes: MAX_ATTACHMENT_BYTES,
            });
        }
        let bytes = fs::read(&canon)?;
        if bytes.is_empty() {
            return Err(VaultError::InvalidAttachment(format!(
                "attachment cannot be empty: {}",
                planned.source_rel
            )));
        }
        let dest = ensure_free_attachment_dest(&vault_root, &planned.dest_path);
        let abs = vault_root.join(dest.to_relative_path());
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic::write_atomic(&abs, &bytes, ".rain-import-tmp", None)?;
        source_to_dest.insert(planned.source_rel.clone(), dest.clone());
        imported_attachments.push(dest);
    }

    let mut imported_pages = Vec::new();
    let mut converted_total = 0usize;
    for page in &plan.pages {
        if page.skipped {
            continue;
        }
        let src_abs = source_dir.join(&page.source_rel);
        let raw = fs::read_to_string(&src_abs)?;
        let (rewritten, count) = {
            let mut resolver = |target: &str| {
                let source_rel = lookup_attachment_source(&tree, target, &page.source_rel)?;
                source_to_dest
                    .get(&source_rel)
                    .map(|dest| dest.as_str().to_owned())
            };
            rewrite_obsidian_markdown(&raw, &mut resolver)
        };
        converted_total += count;
        vault.write_raw_markdown(&page.dest_path, &rewritten, None)?;
        imported_pages.push(page.dest_path.clone());
    }
    vault.resync_all()?;

    Ok(MarkdownImportResult {
        imported_pages,
        imported_attachments,
        converted_embeds: converted_total,
        skipped_conflicts: plan.skipped_conflicts,
        renamed_conflicts: plan.renamed_conflicts,
        warnings: plan.warnings,
    })
}

fn ensure_free_attachment_dest(vault_root: &Path, planned: &AttachmentPath) -> AttachmentPath {
    if !vault_root.join(planned.to_relative_path()).exists() {
        return planned.clone();
    }
    let file_name = planned.file_name();
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (file_name, None),
    };
    for counter in 2usize..10_000 {
        let candidate_name = match ext {
            Some(ext) => format!("{stem}-{counter}.{ext}"),
            None => format!("{stem}-{counter}"),
        };
        let rel = format!("attachments/{candidate_name}");
        if !vault_root.join(&rel).exists()
            && let Ok(dest) = AttachmentPath::new(&rel)
        {
            return dest;
        }
    }
    planned.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn obsidian_fixture() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("source");
        write_file(&source.join(".obsidian/config.json"), b"{\"x\":1}");
        write_file(&source.join(".trash/Old.md"), b"old");
        write_file(&source.join("assets/hero.png"), b"\x89PNG-hero");
        write_file(
            &source.join("Guides/Welcome.md"),
            b"---\ntitle: Welcome\n# kept comment\ncustom_key: kept\ntags: [guide]\n---\n\n# Welcome\n\n![[hero.png|300]]\n\n> [!NOTE] Callout Title\n> body\n\n![[diagram.webp|Alt text]]\n",
        );
        write_file(&source.join("Guides/diagram.webp"), b"WEBP");
        (tmp, source)
    }

    fn vault_file_list(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel.starts_with(".rain") {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    stack.push(path);
                } else {
                    out.push(rel);
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn rewrite_preserves_frontmatter_and_code_and_converts_embeds_and_callouts() {
        let raw = "---\ntitle: Note\n# comment\n---\n\n```md\n![[hero.png]]\n> [!NOTE] Not a callout\n```\n\nInline `![[hero.png]]` stays.\n\n![[hero.png|300]]\n![[assets/pic.jpg|Alt text]]\n> [!WARNING] Careful\n> [!TIP]\n> [!IMPORTANT] Important\n> [!CAUTION] Danger\n";
        let mut seen = Vec::new();
        let (out, count) = rewrite_obsidian_markdown(raw, &mut |target| {
            seen.push(target.to_owned());
            match target {
                "hero.png" => Some("attachments/hero.png".to_owned()),
                "assets/pic.jpg" => Some("attachments/pic.jpg".to_owned()),
                _ => None,
            }
        });
        assert_eq!(count, 2);
        assert_eq!(seen, vec!["hero.png", "assets/pic.jpg"]);
        assert!(out.starts_with("---\ntitle: Note\n# comment\n---\n"));
        assert!(out.contains("```md\n![[hero.png]]\n> [!NOTE] Not a callout\n```"));
        assert!(out.contains("Inline `![[hero.png]]` stays."));
        assert!(out.contains("![hero.png](attachments/hero.png)"));
        assert!(out.contains("![Alt text](attachments/pic.jpg)"));
        assert!(out.contains("> [!warning] Careful"));
        assert!(out.contains("> [!tip]"));
        assert!(out.contains("> [!important] Important"));
        assert!(out.contains("> [!caution] Danger"));
        assert!(!out.contains("![[hero.png|300]]"));
    }

    #[test]
    fn rewrite_leaves_unresolved_embeds_untouched() {
        let (out, count) =
            rewrite_obsidian_markdown("![[missing.png]] and ![[Other Note]]", &mut |_| None);
        assert_eq!(count, 0);
        assert_eq!(out, "![[missing.png]] and ![[Other Note]]");
    }

    #[test]
    fn plan_obsidian_folder_skips_hidden_and_leaves_vault_untouched() {
        let (tmp, source) = obsidian_fixture();
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(&vault_dir).unwrap();
        let vault = Vault::open(&vault_dir).unwrap();
        let before = vault_file_list(&vault_dir);
        let options = MarkdownImportOptions::default();
        let plan = plan_markdown_import(&vault, &source, &options).unwrap();

        assert_eq!(plan.source_root, source);
        assert_eq!(plan.pages.len(), 1);
        let page = &plan.pages[0];
        assert_eq!(page.source_rel, "Guides/Welcome.md");
        assert_eq!(page.dest_path.as_str(), "Guides/Welcome.md");
        assert!(!page.had_conflict);
        assert!(!page.skipped);
        assert_eq!(page.converted_embeds, 2);
        assert_eq!(plan.attachments.len(), 2);
        assert_eq!(plan.converted_embeds, 2);
        assert_eq!(plan.skipped_conflicts, 0);
        assert_eq!(plan.renamed_conflicts, 0);
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        assert!(
            plan.attachments
                .iter()
                .any(|a| a.source_rel == "assets/hero.png"
                    && a.dest_path.as_str() == "attachments/hero.png")
        );
        assert_eq!(vault_file_list(&vault_dir), before);
        assert!(!vault_dir.join("Guides/Welcome.md").exists());
    }

    #[test]
    fn execute_obsidian_import_preserves_frontmatter_and_copies_attachments() {
        let (tmp, source) = obsidian_fixture();
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(&vault_dir).unwrap();
        let mut vault = Vault::open(&vault_dir).unwrap();
        let options = MarkdownImportOptions {
            dest_folder: Some("Imported".to_owned()),
            on_conflict: MarkdownImportConflictPolicy::Rename,
        };
        let result = execute_markdown_import(&mut vault, &source, &options).unwrap();
        assert_eq!(result.imported_pages.len(), 1);
        assert_eq!(
            result.imported_pages[0].as_str(),
            "Imported/Guides/Welcome.md"
        );
        assert_eq!(result.imported_attachments.len(), 2);
        assert_eq!(result.converted_embeds, 2);
        assert_eq!(result.skipped_conflicts, 0);
        assert_eq!(result.renamed_conflicts, 0);

        let disk = fs::read_to_string(vault_dir.join("Imported/Guides/Welcome.md")).unwrap();
        assert!(
            disk.starts_with(
                "---\ntitle: Welcome\n# kept comment\ncustom_key: kept\ntags: [guide]\n---\n"
            ),
            "{disk}"
        );
        assert!(disk.contains("![hero.png](attachments/hero.png)"), "{disk}");
        assert!(
            disk.contains("![Alt text](attachments/diagram.webp)"),
            "{disk}"
        );
        assert!(disk.contains("> [!note] Callout Title"), "{disk}");
        assert!(!disk.contains(".obsidian"), "{disk}");

        let attachment = fs::read(vault_dir.join("attachments/hero.png")).unwrap();
        assert_eq!(attachment, b"\x89PNG-hero");
        let webp = fs::read(vault_dir.join("attachments/diagram.webp")).unwrap();
        assert_eq!(webp, b"WEBP");

        let path = PagePath::new("Imported/Guides/Welcome.md").unwrap();
        let page = vault.read_page_by_path(&path).unwrap();
        assert_eq!(
            page.frontmatter.extra.get("custom_key").map(String::as_str),
            Some("kept")
        );
        assert!(
            vault
                .list_pages(None)
                .unwrap()
                .iter()
                .any(|p| p.path == path)
        );
        assert!(
            vault
                .resolve_link("Imported/Guides/Welcome.md")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn execute_conflict_skip_and_rename_policies() {
        let (tmp, source) = obsidian_fixture();
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(&vault_dir).unwrap();
        let mut vault = Vault::open(&vault_dir).unwrap();
        write_file(&vault_dir.join("Guides/Welcome.md"), b"existing content\n");

        let skip_options = MarkdownImportOptions {
            dest_folder: None,
            on_conflict: MarkdownImportConflictPolicy::Skip,
        };
        let plan = plan_markdown_import(&vault, &source, &skip_options).unwrap();
        assert_eq!(plan.skipped_conflicts, 1);
        assert_eq!(plan.renamed_conflicts, 0);
        assert!(plan.pages[0].skipped);
        assert!(plan.pages[0].had_conflict);
        assert_eq!(plan.converted_embeds, 0);
        assert!(plan.attachments.is_empty());
        let result = execute_markdown_import(&mut vault, &source, &skip_options).unwrap();
        assert!(result.imported_pages.is_empty());
        assert!(result.imported_attachments.is_empty());
        assert_eq!(result.skipped_conflicts, 1);
        assert_eq!(
            fs::read_to_string(vault_dir.join("Guides/Welcome.md")).unwrap(),
            "existing content\n"
        );
        assert!(!vault_dir.join("attachments/hero.png").exists());

        let rename_options = MarkdownImportOptions {
            dest_folder: None,
            on_conflict: MarkdownImportConflictPolicy::Rename,
        };
        let plan = plan_markdown_import(&vault, &source, &rename_options).unwrap();
        assert_eq!(plan.skipped_conflicts, 0);
        assert_eq!(plan.renamed_conflicts, 1);
        assert_eq!(plan.pages[0].dest_path.as_str(), "Guides/Welcome (2).md");
        assert!(!plan.pages[0].skipped);
        let result = execute_markdown_import(&mut vault, &source, &rename_options).unwrap();
        assert_eq!(result.imported_pages.len(), 1);
        assert_eq!(result.imported_pages[0].as_str(), "Guides/Welcome (2).md");
        assert_eq!(
            fs::read_to_string(vault_dir.join("Guides/Welcome.md")).unwrap(),
            "existing content\n"
        );
        assert!(vault_dir.join("Guides/Welcome (2).md").is_file());
    }

    #[test]
    fn plan_rejects_missing_or_non_directory_source_and_symlink_escape() {
        let tmp = tempfile::TempDir::new().unwrap();
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(&vault_dir).unwrap();
        let vault = Vault::open(&vault_dir).unwrap();
        let options = MarkdownImportOptions::default();

        assert!(matches!(
            plan_markdown_import(&vault, &tmp.path().join("missing"), &options),
            Err(VaultError::InvalidImport(_))
        ));
        let file = tmp.path().join("note.txt");
        fs::write(&file, "hi").unwrap();
        assert!(matches!(
            plan_markdown_import(&vault, &file, &options),
            Err(VaultError::InvalidImport(_))
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tmp.path().join("outside");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("secret.png"), b"secret").unwrap();
            let source = tmp.path().join("source-link");
            fs::create_dir_all(&source).unwrap();
            symlink(&outside, source.join("escape")).unwrap();
            assert!(matches!(
                plan_markdown_import(&vault, &source, &options),
                Err(VaultError::InvalidImport(_))
            ));
        }
    }

    #[test]
    fn plan_warns_on_missing_attachment_and_skips_unresolved_embed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("source");
        write_file(&source.join("Note.md"), b"![[missing.png]]\n");
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(&vault_dir).unwrap();
        let vault = Vault::open(&vault_dir).unwrap();
        let plan =
            plan_markdown_import(&vault, &source, &MarkdownImportOptions::default()).unwrap();
        assert_eq!(plan.pages.len(), 1);
        assert_eq!(plan.pages[0].converted_embeds, 0);
        assert!(plan.warnings.iter().any(|w| w.contains("missing.png")));
    }
}
