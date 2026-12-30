//! Vault activity log entries, page snapshots, and pure-Rust line diffs.

use serde::{Deserialize, Serialize};

use crate::domain::PagePath;

/// Maximum number of entries retained in `.rain/activity.jsonl`.
pub const MAX_ACTIVITY_ENTRIES: usize = 500;

/// Maximum number of historical snapshots retained per Page.
pub const MAX_SNAPSHOTS_PER_PAGE: usize = 20;

/// Largest LCS table (`old.len() * new.len()` cells) computed before falling back
/// to a bounded replace-all diff on unusually large edits.
const MAX_LCS_CELLS: usize = 2_000_000;

/// Where an observed Vault mutation came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivitySource {
    /// Native desktop app.
    App,
    /// Model Context Protocol tool call.
    Mcp,
    /// Command line interface.
    Cli,
    /// Filesystem watcher observing external changes.
    Watcher,
    /// Unattributed or legacy mutation.
    Unknown,
}

impl ActivitySource {
    /// Header token sent in `X-Rain-Source`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Mcp => "mcp",
            Self::Cli => "cli",
            Self::Watcher => "watcher",
            Self::Unknown => "unknown",
        }
    }

    /// Parses an `X-Rain-Source` header or activity source token.
    #[must_use]
    pub fn from_header(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "app" | "desktop" => Some(Self::App),
            "mcp" => Some(Self::Mcp),
            "cli" => Some(Self::Cli),
            "watcher" | "disk" => Some(Self::Watcher),
            "unknown" | "server" | "api" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// Encodes the source as a compact numeric tag for atomic storage.
    pub(crate) const fn to_u8(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::App => 1,
            Self::Mcp => 2,
            Self::Cli => 3,
            Self::Watcher => 4,
        }
    }

    /// Decodes a source tag written by [`Self::to_u8`].
    pub(crate) const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::App,
            2 => Self::Mcp,
            3 => Self::Cli,
            4 => Self::Watcher,
            _ => Self::Unknown,
        }
    }
}

/// One persisted Vault activity entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEntry {
    /// Unique entry id.
    pub id: String,
    /// RFC 3339 UTC timestamp.
    pub timestamp: String,
    /// Originating client or watcher.
    pub source: ActivitySource,
    /// Stable action name (for example `page.updated`).
    pub action: String,
    /// Vault-relative target path.
    pub path: String,
    /// Short human-readable summary.
    pub summary: String,
    /// Pre-edit snapshot captured by this action, if any.
    pub snapshot_id: Option<String>,
}

/// Metadata describing one stored Page snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSnapshotSummary {
    /// Snapshot identifier unique within the Page.
    pub id: String,
    /// Page the snapshot belongs to.
    pub path: PagePath,
    /// RFC 3339 UTC timestamp when the snapshot was captured.
    pub timestamp: String,
    /// Source that triggered the capture.
    pub source: ActivitySource,
    /// Short description of the captured version.
    pub summary: String,
    /// Raw Markdown byte length.
    pub bytes: usize,
}

/// Classification of one line in a page history diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// Line unchanged between the snapshot and current page.
    Context,
    /// Line present only in the current page.
    Added,
    /// Line present only in the snapshot.
    Removed,
}

/// One line in a page history diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// Whether the line was added, removed, or unchanged.
    pub kind: DiffLineKind,
    /// Line text without its trailing newline.
    pub text: String,
}

/// Diff between a historical Page snapshot and the current Page on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageHistoryDiff {
    /// Metadata for the snapshot being compared.
    pub snapshot: PageSnapshotSummary,
    /// Number of added lines in the current page.
    pub added_lines: usize,
    /// Number of removed lines from the snapshot.
    pub removed_lines: usize,
    /// Ordered diff lines.
    pub lines: Vec<DiffLine>,
}

/// Computes a deterministic LCS line diff from `old` to `new`.
///
/// Common prefixes and suffixes are trimmed first, and very large middle sections
/// fall back to a single removed/added block so memory and time stay bounded.
#[must_use]
pub fn compute_line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    let mut out = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    for line in &old_lines[..prefix] {
        out.push(DiffLine {
            kind: DiffLineKind::Context,
            text: (*line).to_owned(),
        });
    }

    if old_mid.is_empty() {
        for line in new_mid {
            out.push(DiffLine {
                kind: DiffLineKind::Added,
                text: (*line).to_owned(),
            });
        }
    } else if new_mid.is_empty() {
        for line in old_mid {
            out.push(DiffLine {
                kind: DiffLineKind::Removed,
                text: (*line).to_owned(),
            });
        }
    } else if let Some(cells) = old_mid.len().checked_mul(new_mid.len())
        && cells <= MAX_LCS_CELLS
    {
        let cols = new_mid.len() + 1;
        let mut table = vec![0u32; (old_mid.len() + 1) * cols];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                table[i * cols + j] = if old_mid[i] == new_mid[j] {
                    table[(i + 1) * cols + j + 1] + 1
                } else {
                    table[(i + 1) * cols + j].max(table[i * cols + j + 1])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        while i < old_mid.len() && j < new_mid.len() {
            if old_mid[i] == new_mid[j] {
                out.push(DiffLine {
                    kind: DiffLineKind::Context,
                    text: old_mid[i].to_owned(),
                });
                i += 1;
                j += 1;
            } else if table[(i + 1) * cols + j] >= table[i * cols + j + 1] {
                out.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    text: old_mid[i].to_owned(),
                });
                i += 1;
            } else {
                out.push(DiffLine {
                    kind: DiffLineKind::Added,
                    text: new_mid[j].to_owned(),
                });
                j += 1;
            }
        }
        while i < old_mid.len() {
            out.push(DiffLine {
                kind: DiffLineKind::Removed,
                text: old_mid[i].to_owned(),
            });
            i += 1;
        }
        while j < new_mid.len() {
            out.push(DiffLine {
                kind: DiffLineKind::Added,
                text: new_mid[j].to_owned(),
            });
            j += 1;
        }
    } else {
        for line in old_mid {
            out.push(DiffLine {
                kind: DiffLineKind::Removed,
                text: (*line).to_owned(),
            });
        }
        for line in new_mid {
            out.push(DiffLine {
                kind: DiffLineKind::Added,
                text: (*line).to_owned(),
            });
        }
    }

    for line in &old_lines[old_lines.len() - suffix..] {
        out.push(DiffLine {
            kind: DiffLineKind::Context,
            text: (*line).to_owned(),
        });
    }
    out
}
