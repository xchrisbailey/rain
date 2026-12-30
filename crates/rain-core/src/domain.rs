//! Core domain types shared across Rain's server, clients, CLI, and app.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Domain-level validation error.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    /// A vault-relative page path failed validation.
    #[error("invalid page path '{path}': {reason}")]
    InvalidPagePath {
        /// Raw path string supplied by the caller.
        path: String,
        /// Human-readable reason the path was rejected.
        reason: &'static str,
    },
    /// A vault-relative folder path failed validation.
    #[error("invalid folder path '{path}': {reason}")]
    InvalidFolderPath {
        /// Raw path string supplied by the caller.
        path: String,
        /// Human-readable reason the path was rejected.
        reason: &'static str,
    },
    /// A vault-relative spreadsheet path failed validation.
    #[error("invalid spreadsheet path '{path}': {reason}")]
    InvalidSpreadsheetPath {
        /// Raw path string supplied by the caller.
        path: String,
        /// Human-readable reason the path was rejected.
        reason: &'static str,
    },
    /// A vault-relative attachment path failed validation.
    #[error("invalid attachment path '{path}': {reason}")]
    InvalidAttachmentPath {
        /// Raw path string supplied by the caller.
        path: String,
        /// Human-readable reason the path was rejected.
        reason: &'static str,
    },
}

/// Validated vault-relative forward-slash directory path (for example `Work/Projects`).
///
/// Rejects empty paths, leading/trailing slashes, backslashes, absolute paths,
/// Windows drive prefixes, empty segments, `.` / `..` segments, `.rain`, `.git`,
/// and null bytes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FolderPath(String);

impl FolderPath {
    /// Validates and constructs a [`FolderPath`] from a vault-relative string.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let s = raw.as_ref().trim();
        let invalid = |reason: &'static str| DomainError::InvalidFolderPath {
            path: s.to_owned(),
            reason,
        };
        validate_path_base(s).map_err(invalid)?;
        validate_path_segments(s, true, false).map_err(invalid)?;
        Ok(Self(s.to_owned()))
    }

    /// Returns the validated forward-slash vault-relative folder path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the leaf folder name.
    #[must_use]
    pub fn name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Returns the parent folder, or `None` for top-level folders.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(p, _)| Self(p.to_owned()))
    }

    /// Returns zero-based nesting depth (`0` for top-level folders).
    #[must_use]
    pub fn depth(&self) -> usize {
        self.0.bytes().filter(|&b| b == b'/').count()
    }

    /// Joins a `.md` filename (or relative page name) inside this folder.
    pub fn join_page(&self, file_name: &str) -> Result<PagePath, DomainError> {
        PagePath::normalize_with_extension(&format!("{}/{}", self.0, file_name.trim()))
    }

    /// Returns this path as a relative [`Path`].
    #[must_use]
    pub fn to_relative_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for FolderPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for FolderPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FolderPath {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<FolderPath> for String {
    fn from(value: FolderPath) -> Self {
        value.0
    }
}

/// Optional presentation metadata for a vault folder stored in `.rain/folders.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderMeta {
    /// Optional icon slug (e.g. `"briefcase"`, `"book"`, `"sparkles"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Optional color swatch slug (e.g. `"blue"`, `"teal"`, `"amber"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl FolderMeta {
    /// Returns `true` when neither icon nor color is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.icon.is_none() && self.color.is_none()
    }
}

/// Folder directory entry combined with optional presentation metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSummary {
    /// Validated vault-relative folder path.
    pub path: FolderPath,
    /// Optional icon slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Optional color swatch slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Number of Pages inside this folder and its descendants.
    #[serde(default)]
    pub page_count: usize,
    /// Number of Spreadsheets inside this folder and its descendants.
    #[serde(default)]
    pub spreadsheet_count: usize,
}

/// Validated vault-relative forward-slash `.md` path (for example `projects/rain.md`).
///
/// Rejects empty paths, leading/trailing slashes, backslashes, absolute paths,
/// Windows drive prefixes, empty segments, `.` / `..` segments, anything inside `.rain/`,
/// null bytes, non-`.md` extensions, and empty file stems.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PagePath(String);

impl PagePath {
    /// Validates and constructs a [`PagePath`] from a vault-relative string.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let s = raw.as_ref();
        let invalid = |reason: &'static str| DomainError::InvalidPagePath {
            path: s.to_owned(),
            reason,
        };
        validate_path_base(s).map_err(invalid)?;
        validate_path_segments(s, false, false).map_err(invalid)?;

        if !s.ends_with(".md") {
            return Err(invalid("path must end with '.md'"));
        }

        let file_name = s.rsplit('/').next().unwrap_or(s);
        let stem = &file_name[..file_name.len() - 3];
        if stem.is_empty() {
            return Err(invalid("page filename must have a non-empty stem"));
        }

        Ok(Self(s.to_owned()))
    }

    /// Appends `.md` when missing and validates the resulting [`PagePath`].
    pub fn normalize_with_extension(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.ends_with('/') || trimmed.ends_with(".md") {
            Self::new(trimmed)
        } else {
            Self::new(format!("{trimmed}.md"))
        }
    }

    /// Returns the validated forward-slash vault-relative path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the file name including `.md`.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Returns the file stem without the trailing `.md`.
    #[must_use]
    pub fn file_stem(&self) -> &str {
        let name = self.file_name();
        &name[..name.len() - 3]
    }

    /// Returns the parent folder relative to the vault root, if any.
    #[must_use]
    pub fn folder(&self) -> Option<&str> {
        self.0.rsplit_once('/').map(|(folder, _)| folder)
    }

    /// Returns this path as a relative [`Path`].
    #[must_use]
    pub fn to_relative_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

fn validate_path_base(s: &str) -> Result<(), &'static str> {
    if s.is_empty() {
        return Err("path cannot be empty");
    }
    if s.contains('\0') {
        return Err("path cannot contain null bytes");
    }
    if s.contains('\\') {
        return Err("path must use forward slashes");
    }
    if s.starts_with('/') || Path::new(s).is_absolute() || has_windows_drive_prefix(s) {
        return Err("path must be relative to the vault");
    }
    if s.ends_with('/') {
        return Err("path cannot end with a slash");
    }
    Ok(())
}

fn validate_path_segments(
    s: &str,
    reject_git: bool,
    reject_hidden: bool,
) -> Result<(), &'static str> {
    for seg in s.split('/') {
        if seg.is_empty() {
            return Err("path cannot contain empty segments");
        }
        if seg == "." || seg == ".." {
            return Err("path cannot contain '.' or '..' segments");
        }
        if seg.eq_ignore_ascii_case(".rain") {
            return Err("path cannot reference '.rain'");
        }
        if reject_git && seg.eq_ignore_ascii_case(".git") {
            return Err("path cannot reference '.git'");
        }
        if reject_hidden && seg.starts_with('.') {
            return Err("path cannot contain hidden segments");
        }
    }
    Ok(())
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

impl fmt::Display for PagePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for PagePath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PagePath {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PagePath> for String {
    fn from(value: PagePath) -> Self {
        value.0
    }
}

/// Validated vault-relative forward-slash `.sheet` path (for example `Household/Budget.sheet`).
///
/// Runs the same safety checks as [`PagePath`] and requires a non-empty file stem ending in `.sheet`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SpreadsheetPath(String);

impl SpreadsheetPath {
    /// Validates and constructs a [`SpreadsheetPath`] from a vault-relative string.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let s = raw.as_ref();
        let invalid = |reason: &'static str| DomainError::InvalidSpreadsheetPath {
            path: s.to_owned(),
            reason,
        };
        validate_path_base(s).map_err(invalid)?;
        validate_path_segments(s, true, true).map_err(invalid)?;

        if !s.ends_with(".sheet") {
            return Err(invalid("path must end with '.sheet'"));
        }

        let file_name = s.rsplit('/').next().unwrap_or(s);
        let stem = &file_name[..file_name.len() - 6];
        if stem.is_empty() {
            return Err(invalid("spreadsheet filename must have a non-empty stem"));
        }

        Ok(Self(s.to_owned()))
    }

    /// Appends `.sheet` when missing and validates the resulting [`SpreadsheetPath`].
    pub fn normalize_with_extension(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.ends_with('/') || trimmed.ends_with(".sheet") {
            Self::new(trimmed)
        } else {
            Self::new(format!("{trimmed}.sheet"))
        }
    }

    /// Returns the validated forward-slash vault-relative path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the file name including `.sheet`.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Returns the file stem without the trailing `.sheet`.
    #[must_use]
    pub fn file_stem(&self) -> &str {
        let name = self.file_name();
        &name[..name.len() - 6]
    }

    /// Returns the parent folder relative to the vault root, if any.
    #[must_use]
    pub fn folder(&self) -> Option<&str> {
        self.0.rsplit_once('/').map(|(folder, _)| folder)
    }

    /// Returns this path as a relative [`Path`].
    #[must_use]
    pub fn to_relative_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for SpreadsheetPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SpreadsheetPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SpreadsheetPath {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<SpreadsheetPath> for String {
    fn from(value: SpreadsheetPath) -> Self {
        value.0
    }
}

/// Validated vault-relative forward-slash attachment path (for example `attachments/photo.png`).
///
/// Rejects empty paths, leading/trailing slashes, backslashes, absolute paths,
/// Windows drive prefixes, empty segments, `.` / `..` segments, `.rain`, `.git`,
/// null bytes, and `.md` / `.sheet` extensions so attachments cannot masquerade as
/// Pages or Spreadsheets.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AttachmentPath(String);

/// Maximum attachment size accepted by the vault and HTTP upload endpoint (20 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

impl AttachmentPath {
    /// Validates and constructs an [`AttachmentPath`] from a vault-relative string.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, DomainError> {
        let s = raw.as_ref();
        let invalid = |reason: &'static str| DomainError::InvalidAttachmentPath {
            path: s.to_owned(),
            reason,
        };
        validate_path_base(s).map_err(invalid)?;
        validate_path_segments(s, true, false).map_err(invalid)?;

        let lower = s.to_ascii_lowercase();
        if lower.ends_with(".md") || lower.ends_with(".sheet") {
            return Err(invalid("attachment path cannot end with '.md' or '.sheet'"));
        }
        let file_name = s.rsplit('/').next().unwrap_or(s);
        if file_name.is_empty() || file_name == "." || file_name == ".." {
            return Err(invalid("attachment filename cannot be empty"));
        }
        Ok(Self(s.to_owned()))
    }

    /// Returns the validated forward-slash vault-relative path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the file name including its extension.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Returns the file name without the final extension.
    #[must_use]
    pub fn file_stem(&self) -> &str {
        let name = self.file_name();
        match name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem,
            _ => name,
        }
    }

    /// Returns the lowercase extension without the dot, if present.
    #[must_use]
    pub fn extension(&self) -> Option<String> {
        let name = self.file_name();
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() || ext.is_empty() {
            None
        } else {
            Some(ext.to_ascii_lowercase())
        }
    }

    /// Returns `true` when the extension is a common web or bitmap image format.
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(
            self.extension().as_deref(),
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" | "heic")
        )
    }

    /// Maps the attachment extension to a standard MIME type.
    #[must_use]
    pub fn mime_type(&self) -> &'static str {
        match self.extension().as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            Some("bmp") => "image/bmp",
            Some("svg") => "image/svg+xml",
            Some("ico") => "image/x-icon",
            Some("avif") => "image/avif",
            Some("heic") => "image/heic",
            Some("pdf") => "application/pdf",
            Some("txt") => "text/plain; charset=utf-8",
            Some("json") => "application/json",
            Some("csv") => "text/csv; charset=utf-8",
            Some("mp3") => "audio/mpeg",
            Some("wav") => "audio/wav",
            Some("mp4") => "video/mp4",
            Some("mov") => "video/quicktime",
            _ => "application/octet-stream",
        }
    }

    /// Returns this path as a relative [`Path`].
    #[must_use]
    pub fn to_relative_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for AttachmentPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AttachmentPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AttachmentPath {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AttachmentPath> for String {
    fn from(value: AttachmentPath) -> Self {
        value.0
    }
}

/// Metadata for one stored attachment in the vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    /// Validated vault-relative attachment path.
    pub path: AttachmentPath,
    /// Standard MIME type derived from the extension.
    pub mime_type: String,
    /// Size of the attachment in bytes.
    pub size_bytes: u64,
    /// Whether the extension is an image format.
    pub is_image: bool,
}

impl AttachmentInfo {
    /// Builds an [`AttachmentInfo`] from a path and byte length.
    #[must_use]
    pub fn new(path: AttachmentPath, size_bytes: u64) -> Self {
        let mime_type = path.mime_type().to_owned();
        let is_image = path.is_image();
        Self {
            path,
            mime_type,
            size_bytes,
            is_image,
        }
    }

    /// Standard GFM snippet for embedding or linking this attachment in a Page.
    #[must_use]
    pub fn markdown_snippet(&self) -> String {
        if self.is_image {
            format!("![{}]({})", self.path.file_stem(), self.path.as_str())
        } else {
            format!("[{}]({})", self.path.file_name(), self.path.as_str())
        }
    }
}

/// Resolves a Markdown image or attachment target against a Page path and the vault root.
///
/// External URLs (`http://`, `https://`, `data:`, `mailto:`) are ignored. Relative target
/// paths are normalized against the Page's folder, and `attachments/...` targets also resolve
/// from the vault root. Any path escaping the vault root returns `None`.
#[must_use]
pub fn resolve_attachment_path(page_path: &PagePath, raw_url: &str) -> Option<AttachmentPath> {
    let trimmed = raw_url.trim();
    let cleaned = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(trimmed)
        .trim();
    if cleaned.is_empty() || cleaned.contains('\0') || cleaned.contains('\\') {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
        || lower.starts_with("//")
        || lower.starts_with('#')
    {
        return None;
    }
    let without_query = cleaned.split(['?', '#']).next().unwrap_or(cleaned).trim();
    if without_query.is_empty() {
        return None;
    }

    let from_root = normalized_relative_to(&[], without_query);
    let from_folder = page_path.folder().and_then(|folder| {
        normalized_relative_to(&folder.split('/').collect::<Vec<_>>(), without_query)
    });

    let prefer_root = without_query.starts_with('/') || without_query.starts_with("attachments/");

    let candidate = if prefer_root {
        from_root.or(from_folder)
    } else {
        from_folder.or(from_root)
    }?;
    AttachmentPath::new(candidate).ok()
}

fn normalized_relative_to(base: &[&str], raw: &str) -> Option<String> {
    let mut segs: Vec<String> = base.iter().map(|s| (*s).to_owned()).collect();
    for seg in raw.split('/') {
        match seg {
            "" => {
                if segs.is_empty() && raw.starts_with('/') {
                    continue;
                }
                if raw.starts_with('/') {
                    continue;
                }
                return None;
            }
            "." => continue,
            ".." => {
                segs.pop()?;
            }
            other => segs.push(other.to_owned()),
        }
    }
    if segs.is_empty() {
        return None;
    }
    Some(segs.join("/"))
}

/// Monotonic per-page revision counter used for optimistic concurrency control (`base_rev`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct PageRevision(pub u64);

impl PageRevision {
    /// Creates a new [`PageRevision`] from a raw counter value.
    #[must_use]
    pub const fn new(rev: u64) -> Self {
        Self(rev)
    }

    /// Returns the underlying revision number.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Returns the next monotonic revision number.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl From<u64> for PageRevision {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl fmt::Display for PageRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Monotonic per-Spreadsheet revision used for optimistic concurrency (`base_rev`).
///
/// The high bits carry a vault generation that changes on every restart so a
/// revision from a previous run can never collide with a current one.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SpreadsheetRevision(pub u64);

impl SpreadsheetRevision {
    /// Creates a new [`SpreadsheetRevision`] from a raw counter value.
    #[must_use]
    pub const fn new(rev: u64) -> Self {
        Self(rev)
    }

    /// Returns the underlying revision number.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl From<u64> for SpreadsheetRevision {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl fmt::Display for SpreadsheetRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Minimal optional YAML frontmatter stored at the top of a Markdown page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontmatter {
    /// Optional stable page identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Optional explicit page title overriding the first H1 or filename stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional creation timestamp string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// Optional last-updated timestamp string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
    /// Unknown frontmatter keys preserved verbatim in deterministic order.
    ///
    /// Nested lines (lists, maps, block text) follow the first line of the value as written.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
    /// The block as it was read, when the fields alone would not write it back unchanged.
    ///
    /// Saving changes only the lines of fields that differ from it, so comments, key order
    /// and quoting survive. The fields win where the two disagree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl Frontmatter {
    /// Returns `true` when no known or unknown frontmatter keys are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.id.is_none()
            && self.title.is_none()
            && self.created.is_none()
            && self.updated.is_none()
            && self.extra.is_empty()
    }
}

/// Parsed Markdown page with optional frontmatter, derived title, revision, and blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// Validated vault-relative path ending in `.md`.
    pub path: PagePath,
    /// Derived display title (`frontmatter.title` > first H1 > filename stem).
    pub title: String,
    /// Monotonic revision for optimistic concurrency checks.
    pub rev: PageRevision,
    /// Optional minimal YAML frontmatter.
    pub frontmatter: Frontmatter,
    /// Ordered structural blocks of the page body.
    pub blocks: Vec<Block>,
}

/// A structural block within a [`Page`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    /// Ephemeral in-memory identifier (never persisted as HTML comments in `.md`).
    pub id: String,
    /// List nesting depth (`0` for top-level blocks).
    pub indent: u8,
    /// Block variant and payload.
    pub kind: BlockKind,
}

/// Structural variants supported by Rain's Markdown <-> Block codec.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockKind {
    /// Plain or formatted prose paragraph.
    Paragraph {
        /// Inline Markdown text of the paragraph.
        text: String,
    },
    /// ATX heading (`H1`..=`H6`).
    Heading {
        /// Heading level (`1`..=`6`).
        level: u8,
        /// Inline Markdown text of the heading.
        text: String,
    },
    /// GFM task list item (`- [ ]` or `- [x]`).
    Todo {
        /// Whether the checkbox is checked.
        checked: bool,
        /// Inline Markdown text of the todo.
        text: String,
    },
    /// Unordered bullet list item (`- `).
    Bullet {
        /// Inline Markdown text of the bullet item.
        text: String,
    },
    /// Ordered list item (`1. `, `2. `, ...).
    Numbered {
        /// Ordinal number of the item.
        number: u64,
        /// Inline Markdown text of the numbered item.
        text: String,
    },
    /// Blockquote (`> ...`).
    Quote {
        /// Text content with one leading quote marker removed per line.
        text: String,
    },
    /// Indented or fenced code block.
    Code {
        /// Optional fence info string (language identifier).
        language: Option<String>,
        /// Raw code body without surrounding fences.
        code: String,
    },
    /// Thematic break (`---`).
    Divider,
    /// Standalone Markdown image paragraph (`![alt](url)`).
    Image {
        /// Alt text / caption.
        alt: String,
        /// Image URL or vault-relative attachment path.
        url: String,
    },
    /// Lossless preservation of unknown GFM constructs (tables, raw HTML, footnotes)
    /// and future typed extension blocks (`rain-habit`, `rain-db`, etc.).
    RawExtension {
        /// Extension or construct identifier (e.g. `"table"`, `"html"`, `"rain-habit"`).
        kind: String,
        /// Verbatim body preserved across parse/serialize cycles.
        body: String,
    },
}

/// A parsed `[[Target]]` or `[[Target|Alias]]` wikilink.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Wikilink {
    /// Raw link target inside `[[...]]`.
    pub target: String,
    /// Optional display alias after `|`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

/// A resolved vault item target for a wikilink (a Page or a Spreadsheet).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VaultItemPath {
    /// A Markdown Page.
    Page(PagePath),
    /// A Spreadsheet file.
    Spreadsheet(SpreadsheetPath),
}

impl VaultItemPath {
    /// Returns the vault-relative path string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Page(path) => path.as_str(),
            Self::Spreadsheet(path) => path.as_str(),
        }
    }

    /// Returns the Page path when this target is a Page.
    #[must_use]
    pub fn as_page(&self) -> Option<&PagePath> {
        match self {
            Self::Page(path) => Some(path),
            Self::Spreadsheet(_) => None,
        }
    }

    /// Returns the Spreadsheet path when this target is a Spreadsheet.
    #[must_use]
    pub fn as_spreadsheet(&self) -> Option<&SpreadsheetPath> {
        match self {
            Self::Page(_) => None,
            Self::Spreadsheet(path) => Some(path),
        }
    }

    /// Parses a stored vault-relative path by its suffix (Pages are `.md`, Spreadsheets `.sheet`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.ends_with(".sheet") {
            SpreadsheetPath::new(trimmed).ok().map(Self::Spreadsheet)
        } else {
            PagePath::new(trimmed).ok().map(Self::Page)
        }
    }

    /// Returns the file name including its extension.
    #[must_use]
    pub fn file_name(&self) -> &str {
        match self {
            Self::Page(path) => path.file_name(),
            Self::Spreadsheet(path) => path.file_name(),
        }
    }

    /// Returns the file stem without its extension.
    #[must_use]
    pub fn file_stem(&self) -> &str {
        match self {
            Self::Page(path) => path.file_stem(),
            Self::Spreadsheet(path) => path.file_stem(),
        }
    }

    /// Returns the parent folder relative to the vault root, if any.
    #[must_use]
    pub fn folder(&self) -> Option<&str> {
        match self {
            Self::Page(path) => path.folder(),
            Self::Spreadsheet(path) => path.folder(),
        }
    }

    /// Returns true for a Spreadsheet item.
    #[must_use]
    pub fn is_spreadsheet(&self) -> bool {
        matches!(self, Self::Spreadsheet(_))
    }
}

impl fmt::Display for VaultItemPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An outgoing wikilink extracted from a page block, with optional resolution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLink {
    /// Raw wikilink target string.
    pub target_raw: String,
    /// Optional display alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Resolved vault page path, if a matching target page exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<PagePath>,
    /// Resolved Spreadsheet path, if the link targets a Spreadsheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_spreadsheet_path: Option<SpreadsheetPath>,
    /// Zero-based index of the block containing this link.
    pub block_index: usize,
}

/// A todo item aggregated across the vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Owning page path.
    pub page_path: PagePath,
    /// Owning page title.
    pub page_title: String,
    /// Zero-based block index inside the owning page.
    pub block_index: usize,
    /// Indentation depth of the todo block.
    pub indent: u8,
    /// Whether the todo is completed.
    pub checked: bool,
    /// Inline Markdown text of the todo.
    pub text: String,
}

/// What kind of Vault Item a Trash entry holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrashItemKind {
    /// A Markdown Page.
    Page,
    /// A Spreadsheet file.
    Spreadsheet,
}

impl TrashItemKind {
    /// Stable wire/storage string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Spreadsheet => "spreadsheet",
        }
    }
}

/// One deleted Page or Spreadsheet currently held in `.rain/trash/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashItem {
    /// Plain filename inside `.rain/trash/`.
    pub id: String,
    /// Whether the trashed file is a Page or a Spreadsheet.
    pub kind: TrashItemKind,
    /// Original vault-relative path before deletion.
    pub original_path: String,
    /// Display title captured at deletion time.
    pub title: String,
    /// RFC 3339 deletion timestamp.
    pub deleted_at: String,
    /// Size of the trashed file in bytes.
    pub size_bytes: u64,
}

/// Result of restoring one item from Trash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreOutcome {
    /// Restored kind.
    pub kind: TrashItemKind,
    /// Final vault-relative path after restore (may include a conflict suffix).
    pub restored_path: String,
    /// Restored Page payload when restoring a Page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<Page>,
    /// Restored Spreadsheet summary when restoring a Spreadsheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spreadsheet: Option<crate::spreadsheet::SpreadsheetSummary>,
}

/// A tag aggregated across indexed Pages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagSummary {
    /// Normalized tag name without a leading `#`.
    pub tag: String,
    /// Number of Pages carrying this tag.
    pub count: usize,
}

/// Full-text search match returned from the derived FTS5 index.
///
/// Serializes untagged so Page hits keep their original JSON shape exactly and
/// Spreadsheet hits carry a distinct `kind` plus Sheet/cell/row details.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SearchHit {
    /// A matching Page.
    Page(PageSearchHit),
    /// A matching Spreadsheet.
    Spreadsheet(SpreadsheetSearchHit),
}

/// Full-text search match for a Page (unchanged wire shape).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageSearchHit {
    /// Matching page path.
    pub path: PagePath,
    /// Matching page title.
    pub title: String,
    /// Contextual match snippet.
    pub snippet: String,
    /// Relevance score (higher is more relevant).
    pub score: f64,
}

/// Full-text search match for a Spreadsheet row, Sheet name or file name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpreadsheetSearchHit {
    /// Discriminator marking this hit as a Spreadsheet.
    pub kind: String,
    /// Matching Spreadsheet path.
    pub path: SpreadsheetPath,
    /// Matching Spreadsheet title (file stem).
    pub title: String,
    /// Sheet containing the hit.
    pub sheet: String,
    /// Cell address (`A1` style) where the match was found or the start cell.
    pub cell: String,
    /// Displayed cells of the matching row, cut to a readable length.
    pub row: String,
    /// Contextual match snippet.
    pub snippet: String,
    /// Relevance score (higher is more relevant).
    pub score: f64,
}

impl SearchHit {
    /// Returns the matching Path string for either kind.
    #[must_use]
    pub fn path_str(&self) -> &str {
        match self {
            Self::Page(hit) => hit.path.as_str(),
            Self::Spreadsheet(hit) => hit.path.as_str(),
        }
    }

    /// Returns the matching title for either kind.
    #[must_use]
    pub fn title(&self) -> &str {
        match self {
            Self::Page(hit) => &hit.title,
            Self::Spreadsheet(hit) => &hit.title,
        }
    }

    /// Returns the contextual snippet for either kind.
    #[must_use]
    pub fn snippet(&self) -> &str {
        match self {
            Self::Page(hit) => &hit.snippet,
            Self::Spreadsheet(hit) => &hit.snippet,
        }
    }

    /// Returns the relevance score for either kind.
    #[must_use]
    pub fn score(&self) -> f64 {
        match self {
            Self::Page(hit) => hit.score,
            Self::Spreadsheet(hit) => hit.score,
        }
    }

    /// Returns true for a Spreadsheet hit.
    #[must_use]
    pub fn is_spreadsheet(&self) -> bool {
        matches!(self, Self::Spreadsheet(_))
    }
}

/// An incoming backlink pointing to a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backlink {
    /// Source page path containing the wikilink.
    pub source_path: PagePath,
    /// Source page title.
    pub source_title: String,
    /// Raw target text as written in the source wikilink.
    pub target_raw: String,
    /// Zero-based block index in the source page containing the wikilink.
    pub block_index: usize,
    /// Context snippet from the source block.
    pub snippet: String,
}

/// Live event broadcast when vault state changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VaultEvent {
    /// A new page was created.
    PageCreated {
        /// Created page path.
        path: PagePath,
        /// Initial revision.
        rev: PageRevision,
    },
    /// An existing page was updated.
    PageUpdated {
        /// Updated page path.
        path: PagePath,
        /// New revision after the update.
        rev: PageRevision,
    },
    /// A page was deleted (moved to trash or permanently removed).
    PageDeleted {
        /// Deleted page path.
        path: PagePath,
    },
    /// A page was renamed or moved.
    PageRenamed {
        /// Previous path.
        from: PagePath,
        /// New path.
        to: PagePath,
        /// Revision of the renamed page.
        rev: PageRevision,
    },
    /// A new Spreadsheet was created.
    SpreadsheetCreated {
        /// Created Spreadsheet path.
        path: SpreadsheetPath,
        /// Initial revision.
        rev: SpreadsheetRevision,
    },
    /// An existing Spreadsheet was updated (by an edit or an outside change).
    SpreadsheetUpdated {
        /// Updated Spreadsheet path.
        path: SpreadsheetPath,
        /// New revision after the update.
        rev: SpreadsheetRevision,
        /// Compact ranges covering edited cells and results that changed.
        changed_ranges: Vec<crate::spreadsheet::ChangedRange>,
        /// Structural changes, when rows, columns or Sheets changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structure: Option<crate::spreadsheet::StructureChange>,
    },
    /// A Spreadsheet was deleted (moved to trash, permanently removed, or removed outside Rain).
    SpreadsheetDeleted {
        /// Deleted Spreadsheet path.
        path: SpreadsheetPath,
    },
    /// A Spreadsheet was renamed or moved.
    SpreadsheetRenamed {
        /// Previous path.
        from: SpreadsheetPath,
        /// New path.
        to: SpreadsheetPath,
        /// Revision of the renamed Spreadsheet.
        rev: SpreadsheetRevision,
    },
    /// A full vault rescan completed.
    VaultRescanned,
    /// Folder structure or folder icon/color metadata changed.
    FoldersChanged,
    /// Cached calendar sources, events, or preferences changed.
    CalendarChanged,
    /// Trash contents changed (items deleted to Trash, restored, or permanently removed).
    TrashChanged,
}

/// Supported calendar sync provider backends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarProviderKind {
    /// macOS EventKit (`EKEventStore`), surfacing iCloud, Gmail, and other Apple Calendar accounts.
    #[default]
    AppleEventKit,
}

impl CalendarProviderKind {
    /// Stable wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppleEventKit => "apple_event_kit",
        }
    }

    /// Parses a provider string from storage.
    #[must_use]
    pub fn from_storage(raw: &str) -> Self {
        match raw {
            "apple_event_kit" => Self::AppleEventKit,
            _ => Self::AppleEventKit,
        }
    }
}

/// OS authorization state for reading calendars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarPermission {
    /// Status has not yet been queried.
    #[default]
    Unknown,
    /// User has not yet been prompted.
    NotDetermined,
    /// Full event read access is granted.
    Authorized,
    /// User denied calendar access.
    Denied,
    /// Calendar access is restricted by system policy.
    Restricted,
    /// Calendar integration is unavailable on this host/configuration.
    Unavailable,
}

/// Status of an individual calendar event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarEventStatus {
    /// Event is confirmed.
    #[default]
    Confirmed,
    /// Event is tentative.
    Tentative,
    /// Event is canceled.
    Canceled,
}

impl CalendarEventStatus {
    /// Stable wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Tentative => "tentative",
            Self::Canceled => "canceled",
        }
    }

    /// Parses an event status from storage.
    #[must_use]
    pub fn from_storage(raw: &str) -> Self {
        match raw {
            "tentative" => Self::Tentative,
            "canceled" | "cancelled" => Self::Canceled,
            _ => Self::Confirmed,
        }
    }
}

/// A calendar exposed by a provider (e.g. an iCloud or Gmail calendar in Apple Calendar).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSource {
    /// Provider-stable calendar identifier.
    pub id: String,
    /// Backing provider kind.
    pub provider: CalendarProviderKind,
    /// Account group label (e.g. `"iCloud"`, `"Gmail"`).
    pub account: String,
    /// Human-readable calendar name.
    pub title: String,
    /// Optional `#RRGGBB` calendar color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_hex: Option<String>,
    /// Whether the calendar is read-only.
    #[serde(default)]
    pub read_only: bool,
    /// Whether this calendar is enabled (not hidden via preferences).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

fn default_events_folder() -> String {
    "Events".to_owned()
}

/// A single expanded calendar event occurrence cached in `.rain/index.db`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEvent {
    /// Unique occurrence identifier (`"{event_id}@{start_at}"`).
    pub uid: String,
    /// Underlying provider event identifier.
    pub event_id: String,
    /// Owning calendar identifier.
    pub calendar_id: String,
    /// Display title of the owning calendar.
    pub calendar_title: String,
    /// Account group label (`"iCloud"`, `"Gmail"`, etc.).
    pub account: String,
    /// Optional `#RRGGBB` color inherited from the owning calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_hex: Option<String>,
    /// Event title.
    pub title: String,
    /// RFC 3339 UTC start timestamp.
    pub start_at: String,
    /// RFC 3339 UTC end timestamp.
    pub end_at: String,
    /// Whether the event spans whole day(s).
    #[serde(default)]
    pub all_day: bool,
    /// Optional location string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Optional meeting URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional event notes/description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Confirmation status.
    #[serde(default)]
    pub status: CalendarEventStatus,
    /// Linked Markdown event note path in the vault, if one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_page: Option<PagePath>,
}

/// Current sync state reported by the server's calendar manager.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSyncStatus {
    /// Active provider kind.
    pub provider: CalendarProviderKind,
    /// Current authorization state.
    pub permission: CalendarPermission,
    /// RFC 3339 timestamp of the last successful sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    /// Last sync error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Number of cached calendars.
    #[serde(default)]
    pub calendar_count: usize,
    /// Number of cached event occurrences.
    #[serde(default)]
    pub event_count: usize,
}

/// Persisted calendar preferences stored at `.rain/calendar.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarPreferences {
    /// Whether calendar syncing is enabled.
    pub enabled: bool,
    /// Calendar IDs hidden from default agenda/schedule views.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled_calendar_ids: BTreeSet<String>,
    /// Vault-relative folder where new event notes are created (`""` for vault root).
    #[serde(default = "default_events_folder", alias = "meetings_folder")]
    pub events_folder: String,
}

impl Default for CalendarPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            disabled_calendar_ids: BTreeSet::new(),
            events_folder: default_events_folder(),
        }
    }
}

/// Persisted Daily Notes preferences stored at `.rain/daily.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DailyNotesPreferences {
    /// Vault-relative folder for daily notes (`""` puts them at the vault root).
    pub folder: String,
}

impl Default for DailyNotesPreferences {
    fn default() -> Self {
        Self {
            folder: "Daily".to_owned(),
        }
    }
}

impl DailyNotesPreferences {
    /// Validates and normalizes the folder path while preserving an empty root folder.
    pub fn normalized(&self) -> Result<Self, DomainError> {
        let raw = self.folder.trim().trim_matches('/');
        if raw.is_empty() {
            return Ok(Self {
                folder: String::new(),
            });
        }
        let folder = FolderPath::new(raw)?;
        Ok(Self {
            folder: folder.as_str().to_owned(),
        })
    }
}

/// Persisted Page Template preferences stored at `.rain/templates.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplatePreferences {
    /// Vault-relative folder holding templates (`""` disables template discovery).
    #[serde(default = "default_templates_folder")]
    pub folder: String,
    /// Optional template Page path used when creating a new Daily Note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_template: Option<String>,
    /// Optional template Page path used when creating a new Calendar Event note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_template: Option<String>,
}

fn default_templates_folder() -> String {
    "Templates".to_owned()
}

impl Default for TemplatePreferences {
    fn default() -> Self {
        Self {
            folder: default_templates_folder(),
            daily_template: None,
            event_template: None,
        }
    }
}

impl TemplatePreferences {
    /// Validates the templates folder and optional daily/event template Page paths.
    pub fn normalized(&self) -> Result<Self, DomainError> {
        let raw_folder = self.folder.trim().trim_matches('/');
        let folder = if raw_folder.is_empty() {
            String::new()
        } else {
            FolderPath::new(raw_folder)?.as_str().to_owned()
        };
        let normalize_template = |value: &Option<String>| -> Result<Option<String>, DomainError> {
            match value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => {
                    let path = PagePath::normalize_with_extension(raw)?;
                    Ok(Some(path.as_str().to_owned()))
                }
                None => Ok(None),
            }
        };
        Ok(Self {
            folder,
            daily_template: normalize_template(&self.daily_template)?,
            event_template: normalize_template(&self.event_template)?,
        })
    }
}

/// One Markdown template discovered under the configured templates folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSummary {
    /// Vault-relative Page path of the template.
    pub path: PagePath,
    /// Path relative to the templates folder without the `.md` extension.
    pub name: String,
    /// Derived Page title (frontmatter title, first H1, or filename stem).
    pub title: String,
}

/// Variables substituted into template Markdown via `{{name}}` placeholders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateVars {
    /// Page title.
    pub title: String,
    /// `YYYY-MM-DD` date.
    pub date: String,
    /// `HH:MM` time.
    pub time: String,
    /// `YYYY-MM-DD HH:MM` date and time.
    pub datetime: String,
    /// Localized weekday name (for example `Monday`).
    pub weekday: String,
}

impl TemplateVars {
    /// Builds variables from the local current date and time.
    #[must_use]
    pub fn for_now(title: impl Into<String>) -> Self {
        let now = chrono::Local::now();
        Self {
            title: title.into(),
            date: now.format("%Y-%m-%d").to_string(),
            time: now.format("%H:%M").to_string(),
            datetime: now.format("%Y-%m-%d %H:%M").to_string(),
            weekday: now.format("%A").to_string(),
        }
    }

    /// Builds variables for an explicit date (used by Daily Notes and event notes).
    #[must_use]
    pub fn for_date(title: impl Into<String>, date: chrono::NaiveDate) -> Self {
        let now = chrono::Local::now();
        let date_str = date.format("%Y-%m-%d").to_string();
        let time = now.format("%H:%M").to_string();
        Self {
            title: title.into(),
            datetime: format!("{date_str} {time}"),
            date: date_str,
            time,
            weekday: date.format("%A").to_string(),
        }
    }
}

/// Replaces `{{title}}`, `{{date}}`, `{{time}}`, `{{datetime}}` and `{{weekday}}`
/// placeholders (case-insensitive, optional inner whitespace), preserving everything else.
#[must_use]
pub fn render_template(raw: &str, vars: &TemplateVars) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let inner = after[..end].trim();
            let replacement = match inner.to_ascii_lowercase().as_str() {
                "title" => Some(vars.title.as_str()),
                "date" => Some(vars.date.as_str()),
                "time" => Some(vars.time.as_str()),
                "datetime" => Some(vars.datetime.as_str()),
                "weekday" => Some(vars.weekday.as_str()),
                _ => None,
            };
            match replacement {
                Some(value) => out.push_str(value),
                None => {
                    out.push_str("{{");
                    out.push_str(&after[..end]);
                    out.push_str("}}");
                }
            }
            rest = &after[end + 2..];
        } else {
            out.push_str("{{");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}
