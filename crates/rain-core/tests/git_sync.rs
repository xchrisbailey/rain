use std::fs;
use std::path::Path;
use std::process::Command;

use rain_core::{
    RAIN_GITIGNORE_ENTRIES, VaultError, git_commit_snapshot, git_init, git_status, git_sync,
};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}\n{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write_vault_fixture(root: &Path) {
    fs::create_dir_all(root.join(".rain/history")).unwrap();
    fs::write(root.join("Index.md"), "# Index\n\nHello snapshots.\n").unwrap();
    fs::write(
        root.join("Budget.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\nA\tB\n1\t2\n",
    )
    .unwrap();
    fs::write(root.join(".rain/folders.json"), "{}\n").unwrap();
    fs::write(root.join(".rain/views.json"), "{}\n").unwrap();
    fs::write(root.join(".rain/daily.json"), "{\"folder\":\"Daily\"}\n").unwrap();
    fs::write(root.join(".rain/index.db"), "sqlite-derived").unwrap();
    fs::write(root.join(".rain/index.db-wal"), "sqlite-wal").unwrap();
    fs::write(root.join(".rain/local.token"), "secret-token").unwrap();
    fs::write(root.join(".rain/activity.jsonl"), "{}\n").unwrap();
    fs::write(root.join(".rain/history/snapshot.md"), "old").unwrap();
    fs::write(root.join(".rain/settings.json"), "{}\n").unwrap();
    fs::write(root.join(".DS_Store"), "finder").unwrap();
}

#[test]
fn git_init_commit_excludes_derived_files_and_preserves_user_gitignore() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_vault_fixture(root);
    fs::write(root.join(".gitignore"), "secret-user.txt\n").unwrap();
    fs::write(root.join("secret-user.txt"), "do not commit").unwrap();

    let before = git_status(root).unwrap();
    assert!(before.git_available, "git must be available for this test");
    assert!(!before.initialized);
    assert!(matches!(
        git_commit_snapshot(root, Some("before init")),
        Err(VaultError::Git(_))
    ));
    assert!(matches!(git_sync(root), Err(VaultError::Git(_))));

    let status = git_init(root).unwrap();
    assert!(status.git_available);
    assert!(status.initialized);
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert!(status.remote.is_none());
    assert!(root.join(".git").is_dir());

    let ignore = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(ignore.contains("secret-user.txt"), "{ignore}");
    for entry in RAIN_GITIGNORE_ENTRIES {
        assert!(
            ignore.lines().any(|line| line.trim() == *entry),
            "missing {entry} in {ignore}"
        );
    }

    let commit = git_commit_snapshot(root, Some("Initial snapshot")).unwrap();
    assert!(commit.committed);
    let summary = commit.commit.expect("commit summary");
    assert_eq!(summary.message, "Initial snapshot");
    assert!(!summary.sha.is_empty());
    assert!(!summary.short_sha.is_empty());
    assert!(summary.timestamp.contains('T'), "{}", summary.timestamp);
    assert!(commit.summary.contains(&summary.short_sha));

    let tracked = git(root, &["ls-files"]);
    for expected in [
        "Index.md",
        "Budget.sheet",
        ".gitignore",
        ".rain/folders.json",
        ".rain/views.json",
        ".rain/daily.json",
    ] {
        assert!(
            tracked.lines().any(|line| line == expected),
            "expected {expected} tracked:\n{tracked}"
        );
    }
    for excluded in [
        ".rain/index.db",
        ".rain/index.db-wal",
        ".rain/local.token",
        ".rain/activity.jsonl",
        ".rain/history/snapshot.md",
        ".rain/settings.json",
        ".DS_Store",
        "secret-user.txt",
    ] {
        assert!(
            !tracked.lines().any(|line| line == excluded),
            "derived {excluded} must not be tracked:\n{tracked}"
        );
    }

    let second = git_commit_snapshot(root, None).unwrap();
    assert!(!second.committed);
    assert!(second.commit.is_none());
    assert_eq!(second.summary, "Nothing to commit — working tree clean");

    fs::write(root.join("Index.md"), "# Index\n\nChanged.\n").unwrap();
    let third = git_commit_snapshot(root, None).unwrap();
    assert!(third.committed);
    let default_message = third.commit.unwrap().message;
    assert!(
        default_message.starts_with("Rain snapshot: "),
        "{default_message}"
    );

    let after = git_status(root).unwrap();
    assert_eq!(after.modified_count, 0);
    assert_eq!(after.untracked_count, 0);
    assert_eq!(after.recent_commits.len(), 2);
    assert_eq!(after.recent_commits[0].message, default_message);
    assert_eq!(after.recent_commits[1].message, "Initial snapshot");
}

#[test]
fn git_sync_pushes_pulls_and_creates_snapshot_before_sync() {
    let base = TempDir::new().unwrap();
    let vault = base.path().join("vault");
    let remote = base.path().join("remote.git");
    fs::create_dir_all(&vault).unwrap();
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "--initial-branch=main"]);

    fs::write(vault.join("Note.md"), "# Note\n\nLocal.\n").unwrap();
    fs::create_dir_all(vault.join(".rain")).unwrap();
    fs::write(vault.join(".rain/local.token"), "secret").unwrap();
    git_init(&vault).unwrap();

    let no_remote = git_sync(&vault).unwrap_err();
    assert!(matches!(no_remote, VaultError::Git(_)), "{no_remote}");

    git(
        &vault,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let first = git_sync(&vault).unwrap();
    assert!(!first.pulled);
    assert!(first.pushed);
    assert_eq!(first.status.remote.as_deref(), Some("origin"));
    assert_eq!(first.status.branch.as_deref(), Some("main"));
    assert!(!first.status.recent_commits.is_empty());
    assert!(first.summary.contains("pushed"), "{}", first.summary);

    let remote_log = git(
        &remote,
        &[
            "--git-dir",
            remote.to_str().unwrap(),
            "log",
            "main",
            "--format=%s",
        ],
    );
    assert!(remote_log.contains("Rain snapshot:"), "{remote_log}");
    let remote_files = git(
        &remote,
        &[
            "--git-dir",
            remote.to_str().unwrap(),
            "ls-tree",
            "-r",
            "--name-only",
            "main",
        ],
    );
    assert!(remote_files.lines().any(|line| line == "Note.md"));
    assert!(
        !remote_files
            .lines()
            .any(|line| line.contains("local.token"))
    );

    let clone = base.path().join("other");
    git(
        base.path(),
        &[
            "clone",
            "--branch",
            "main",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["config", "user.name", "Other"]);
    git(&clone, &["config", "user.email", "other@example.com"]);
    fs::write(clone.join("Remote Note.md"), "# From remote\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-m", "Remote commit"]);
    git(&clone, &["push", "origin", "main"]);

    fs::write(vault.join("Note.md"), "# Note\n\nUpdated locally.\n").unwrap();
    let synced = git_sync(&vault).unwrap();
    assert!(synced.pulled);
    assert!(synced.pushed);
    assert!(synced.summary.contains("snapshot"), "{}", synced.summary);
    assert_eq!(synced.status.modified_count, 0);
    assert_eq!(synced.status.untracked_count, 0);
    assert!(vault.join("Remote Note.md").is_file());
    assert_eq!(
        fs::read_to_string(vault.join("Note.md")).unwrap(),
        "# Note\n\nUpdated locally.\n"
    );
    assert!(
        synced
            .status
            .recent_commits
            .iter()
            .any(|commit| commit.message == "Remote commit")
    );
    assert_eq!(git(&vault, &["status", "--porcelain"]), "");
}
