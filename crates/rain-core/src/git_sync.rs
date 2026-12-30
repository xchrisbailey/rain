//! Built-in plain-text Vault Git snapshots and remote sync via the local `git` binary.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::vault::VaultError;

/// Derived or secret local Vault files that Git must never commit.
pub const RAIN_GITIGNORE_ENTRIES: &[&str] = &[
    ".rain/index.db*",
    ".rain/local.token",
    ".rain/activity.jsonl",
    ".rain/history/",
    ".rain/settings.json",
    ".DS_Store",
];

/// Metadata for one Vault snapshot commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitSummary {
    /// Full commit hash.
    pub sha: String,
    /// Abbreviated commit hash.
    pub short_sha: String,
    /// Committer timestamp (strict ISO 8601).
    pub timestamp: String,
    /// Commit subject line.
    pub message: String,
}

/// Current Git state of a Vault directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatus {
    /// Whether a working `git` executable is available on PATH.
    pub git_available: bool,
    /// Whether the Vault directory contains a `.git` repository.
    pub initialized: bool,
    /// Checked-out branch name, or `None` for a detached HEAD.
    pub branch: Option<String>,
    /// First configured remote name (preferring `origin`).
    pub remote: Option<String>,
    /// Count of tracked/staged/unstaged modified paths.
    pub modified_count: usize,
    /// Count of untracked paths.
    pub untracked_count: usize,
    /// Commits ahead of the upstream branch, when known.
    pub ahead: usize,
    /// Commits behind the upstream branch, when known.
    pub behind: usize,
    /// Newest snapshot commits first (at most 10).
    pub recent_commits: Vec<GitCommitSummary>,
}

/// Outcome of creating a Vault snapshot commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitResult {
    /// Whether a new commit was created.
    pub committed: bool,
    /// Newly created commit summary, when `committed` is true.
    pub commit: Option<GitCommitSummary>,
    /// Human-readable outcome summary.
    pub summary: String,
}

/// Outcome of pulling and pushing the Vault with Git.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSyncResult {
    /// Whether `git pull --rebase --autostash` ran successfully.
    pub pulled: bool,
    /// Whether `git push` ran successfully.
    pub pushed: bool,
    /// Human-readable sync summary.
    pub summary: String,
    /// Refreshed Git state after sync.
    pub status: GitStatus,
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn run_git(vault_root: &Path, args: &[&str]) -> Result<std::process::Output, VaultError> {
    Command::new("git")
        .current_dir(vault_root)
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .output()
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                VaultError::Git("git is not installed or not on PATH".to_owned())
            } else {
                VaultError::Io(err)
            }
        })
}

fn git_error(action: &str, output: &std::process::Output) -> VaultError {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let detail = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("exited with {}", output.status)
    };
    VaultError::Git(format!("{action} failed: {detail}"))
}

fn run_git_checked(vault_root: &Path, args: &[&str], action: &str) -> Result<String, VaultError> {
    let output = run_git(vault_root, args)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(git_error(action, &output))
    }
}

fn parse_commit_line(line: &str) -> Option<GitCommitSummary> {
    let mut fields = line.splitn(4, '\x1f');
    let sha = fields.next()?.trim();
    let short_sha = fields.next()?.trim();
    let timestamp = fields.next()?.trim();
    let message = fields.next()?.trim();
    if sha.is_empty() || short_sha.is_empty() {
        return None;
    }
    Some(GitCommitSummary {
        sha: sha.to_owned(),
        short_sha: short_sha.to_owned(),
        timestamp: timestamp.to_owned(),
        message: message.to_owned(),
    })
}

fn parse_commit_log(stdout: &str) -> Vec<GitCommitSummary> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(parse_commit_line)
        .collect()
}

fn parse_status_header(header: &str) -> (Option<String>, usize, usize) {
    let mut branch = None;
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let rest = header.trim();
    if rest == "HEAD (no branch)" {
        return (branch, ahead, behind);
    }
    if let Some(name) = rest
        .strip_prefix("No commits yet on ")
        .or_else(|| rest.strip_prefix("Initial commit on "))
    {
        let name = name.split_whitespace().next().unwrap_or("").trim();
        if !name.is_empty() {
            branch = Some(name.to_owned());
        }
        return (branch, ahead, behind);
    }

    let branch_part = rest
        .split("...")
        .next()
        .unwrap_or(rest)
        .split_whitespace()
        .next()
        .unwrap_or("");
    if !branch_part.is_empty() && branch_part != "HEAD" {
        branch = Some(branch_part.to_owned());
    }

    if let Some(start) = rest.find('[')
        && let Some(end) = rest[start + 1..].find(']')
    {
        let inside = &rest[start + 1..start + 1 + end];
        let tokens: Vec<&str> = inside
            .split(|c: char| c == ',' || c.is_whitespace())
            .collect();
        for pair in tokens.windows(2) {
            match pair[0] {
                "ahead" => ahead = pair[1].parse().unwrap_or(0),
                "behind" => behind = pair[1].parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    (branch, ahead, behind)
}

/// Inspects whether a Vault is a Git repository, its dirty state, remotes, and recent snapshots.
pub fn git_status(vault_root: &Path) -> Result<GitStatus, VaultError> {
    let git_available = git_available();
    let initialized = vault_root.join(".git").exists();
    if !git_available || !initialized {
        return Ok(GitStatus {
            git_available,
            initialized,
            branch: None,
            remote: None,
            modified_count: 0,
            untracked_count: 0,
            ahead: 0,
            behind: 0,
            recent_commits: Vec::new(),
        });
    }

    let status_output = run_git(vault_root, &["status", "--porcelain=v1", "-b"])?;
    if !status_output.status.success() {
        return Err(git_error("git status", &status_output));
    }
    let status_text = String::from_utf8_lossy(&status_output.stdout);
    let mut branch = None;
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut modified_count = 0usize;
    let mut untracked_count = 0usize;
    let mut saw_header = false;
    for line in status_text.lines() {
        if let Some(header) = line.strip_prefix("## ") {
            if !saw_header {
                let parsed = parse_status_header(header);
                branch = parsed.0;
                ahead = parsed.1;
                behind = parsed.2;
                saw_header = true;
            }
            continue;
        }
        if line.len() < 2 {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes[0] == b'?' && bytes[1] == b'?' {
            untracked_count += 1;
        } else if bytes[0] != b'!' {
            modified_count += 1;
        }
    }

    let remote_output = run_git(vault_root, &["remote"])?;
    let remote = if remote_output.status.success() {
        let names: Vec<String> = String::from_utf8_lossy(&remote_output.stdout)
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        names
            .iter()
            .find(|name| name.as_str() == "origin")
            .cloned()
            .or_else(|| names.first().cloned())
    } else {
        None
    };

    let log_output = run_git(
        vault_root,
        &["log", "-n", "10", "--format=%H%x1f%h%x1f%cI%x1f%s"],
    )?;
    let recent_commits = if log_output.status.success() {
        parse_commit_log(&String::from_utf8_lossy(&log_output.stdout))
    } else {
        Vec::new()
    };

    Ok(GitStatus {
        git_available,
        initialized,
        branch,
        remote,
        modified_count,
        untracked_count,
        ahead,
        behind,
        recent_commits,
    })
}

fn ensure_gitignore(vault_root: &Path) -> Result<(), VaultError> {
    let path = vault_root.join(".gitignore");
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(VaultError::Io(err)),
    };
    let existing_lines: Vec<&str> = existing.lines().map(str::trim).collect();
    let missing: Vec<&str> = RAIN_GITIGNORE_ENTRIES
        .iter()
        .copied()
        .filter(|entry| !existing_lines.contains(entry))
        .collect();
    if missing.is_empty() && path.exists() {
        return Ok(());
    }
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for entry in missing {
        out.push_str(entry);
        out.push('\n');
    }
    fs::write(&path, out)?;
    Ok(())
}

fn ensure_local_author(vault_root: &Path) -> Result<(), VaultError> {
    let name = run_git(vault_root, &["config", "--get", "user.name"])?;
    let name_missing =
        !name.status.success() || String::from_utf8_lossy(&name.stdout).trim().is_empty();
    if name_missing {
        run_git_checked(
            vault_root,
            &["config", "user.name", "Rain"],
            "set git user.name",
        )?;
    }
    let email = run_git(vault_root, &["config", "--get", "user.email"])?;
    let email_missing =
        !email.status.success() || String::from_utf8_lossy(&email.stdout).trim().is_empty();
    if email_missing {
        run_git_checked(
            vault_root,
            &["config", "user.email", "rain@localhost"],
            "set git user.email",
        )?;
    }
    Ok(())
}

fn require_repo(vault_root: &Path) -> Result<(), VaultError> {
    if !git_available() {
        return Err(VaultError::Git(
            "git is not installed or not on PATH".to_owned(),
        ));
    }
    if !vault_root.join(".git").exists() {
        return Err(VaultError::Git(
            "vault is not a git repository; initialize it first".to_owned(),
        ));
    }
    Ok(())
}

/// Initializes a Git repository for the Vault, adds the Rain `.gitignore` entries,
/// and ensures a repository-local fallback commit author when none is configured.
pub fn git_init(vault_root: &Path) -> Result<GitStatus, VaultError> {
    if !git_available() {
        return Err(VaultError::Git(
            "git is not installed or not on PATH".to_owned(),
        ));
    }
    fs::create_dir_all(vault_root)?;
    if !vault_root.join(".git").exists() {
        let init = run_git(vault_root, &["init", "-b", "main"])?;
        if !init.status.success() {
            let fallback = run_git(vault_root, &["init"])?;
            if !fallback.status.success() {
                return Err(git_error("git init", &fallback));
            }
        }
    }
    ensure_gitignore(vault_root)?;
    ensure_local_author(vault_root)?;
    git_status(vault_root)
}

/// Captures the current Vault state as a Git snapshot commit when anything changed.
pub fn git_commit_snapshot(
    vault_root: &Path,
    message: Option<&str>,
) -> Result<GitCommitResult, VaultError> {
    require_repo(vault_root)?;
    ensure_gitignore(vault_root)?;
    ensure_local_author(vault_root)?;

    run_git_checked(vault_root, &["add", "-A"], "git add")?;
    let pending = run_git_checked(vault_root, &["status", "--porcelain"], "git status")?;
    if pending.trim().is_empty() {
        return Ok(GitCommitResult {
            committed: false,
            commit: None,
            summary: "Nothing to commit — working tree clean".to_owned(),
        });
    }

    let default_message;
    let commit_message = match message.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => text,
        None => {
            default_message = format!("Rain snapshot: {}", Local::now().format("%Y-%m-%d %H:%M"));
            default_message.as_str()
        }
    };
    run_git_checked(vault_root, &["commit", "-m", commit_message], "git commit")?;
    let head = run_git(vault_root, &["log", "-1", "--format=%H%x1f%h%x1f%cI%x1f%s"])?;
    let commit = if head.status.success() {
        parse_commit_log(&String::from_utf8_lossy(&head.stdout))
            .into_iter()
            .next()
    } else {
        None
    };
    let summary = match commit.as_ref() {
        Some(commit) => format!("Committed snapshot {}", commit.short_sha),
        None => "Committed snapshot".to_owned(),
    };
    Ok(GitCommitResult {
        committed: true,
        commit,
        summary,
    })
}

/// Snapshots local changes, pulls the upstream branch with rebase/autostash,
/// and pushes the Vault to its configured remote.
pub fn git_sync(vault_root: &Path) -> Result<GitSyncResult, VaultError> {
    require_repo(vault_root)?;
    let mut status = git_status(vault_root)?;
    let remote = status.remote.clone().ok_or_else(|| {
        VaultError::Git(
            "no git remote configured; add one with git remote add origin <url>".to_owned(),
        )
    })?;
    let branch = status.branch.clone().ok_or_else(|| {
        VaultError::Git("cannot sync a detached HEAD; check out a branch first".to_owned())
    })?;

    let snapshot_created = if status.modified_count > 0 || status.untracked_count > 0 {
        git_commit_snapshot(vault_root, None)?.committed
    } else {
        false
    };

    let upstream_exists = run_git(
        vault_root,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )?
    .status
    .success();
    let ls_remote = run_git(vault_root, &["ls-remote", "--heads", &remote, &branch])?;
    let remote_branch_exists =
        ls_remote.status.success() && !String::from_utf8_lossy(&ls_remote.stdout).trim().is_empty();

    let pulled = if remote_branch_exists {
        if upstream_exists {
            run_git_checked(vault_root, &["pull", "--rebase", "--autostash"], "git pull")?;
        } else {
            run_git_checked(
                vault_root,
                &["pull", "--rebase", "--autostash", &remote, &branch],
                "git pull",
            )?;
        }
        true
    } else {
        false
    };

    if upstream_exists && remote_branch_exists {
        run_git_checked(vault_root, &["push"], "git push")?;
    } else {
        run_git_checked(vault_root, &["push", "-u", &remote, &branch], "git push")?;
    }
    let pushed = true;

    status = git_status(vault_root)?;

    let mut parts = Vec::new();
    if snapshot_created {
        parts.push("Created snapshot".to_owned());
    }
    match (pulled, pushed) {
        (true, true) => parts.push(format!("pulled and pushed to {remote}")),
        (false, true) => parts.push(format!("pushed to {remote}")),
        (true, false) => parts.push(format!("pulled from {remote}")),
        (false, false) => parts.push(format!("already up to date with {remote}")),
    }
    Ok(GitSyncResult {
        pulled,
        pushed,
        summary: parts.join("; "),
        status,
    })
}
