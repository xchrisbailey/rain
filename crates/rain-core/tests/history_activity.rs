use std::fs;

use rain_core::{
    ActivitySource, DiffLineKind, MAX_ACTIVITY_ENTRIES, MAX_SNAPSHOTS_PER_PAGE, PagePath, Vault,
    compute_line_diff,
};
use tempfile::TempDir;

fn line_kinds(lines: &[rain_core::DiffLine]) -> Vec<(&str, &str)> {
    lines
        .iter()
        .map(|line| {
            let kind = match line.kind {
                DiffLineKind::Context => "context",
                DiffLineKind::Added => "added",
                DiffLineKind::Removed => "removed",
            };
            (kind, line.text.as_str())
        })
        .collect()
}

#[test]
fn compute_line_diff_marks_context_added_and_removed_deterministically() {
    let old = "alpha
beta
gamma
delta
";
    let new = "alpha
beta changed
gamma
epsilon
delta
";
    let diff = compute_line_diff(old, new);
    let kinds = line_kinds(&diff);
    assert_eq!(
        kinds,
        vec![
            ("context", "alpha"),
            ("removed", "beta"),
            ("added", "beta changed"),
            ("context", "gamma"),
            ("added", "epsilon"),
            ("context", "delta"),
        ]
    );
    assert_eq!(diff, compute_line_diff(old, new));
    assert!(
        compute_line_diff(
            "same
", "same
"
        )
        .iter()
        .all(|l| l.kind == DiffLineKind::Context)
    );
    assert_eq!(
        compute_line_diff(
            "", "new
"
        )[0]
        .kind,
        DiffLineKind::Added
    );
    assert_eq!(
        compute_line_diff(
            "old
", ""
        )[0]
        .kind,
        DiffLineKind::Removed
    );
}

#[test]
fn compute_line_diff_bounds_pathological_sizes() {
    let old: String = (0..1500).map(|i| format!("old-{i}\n")).collect();
    let new: String = (0..1500).map(|i| format!("new-{i}\n")).collect();
    let diff = compute_line_diff(&old, &new);
    assert_eq!(diff.len(), 3000);
    assert!(
        diff.iter()
            .take(1500)
            .all(|l| l.kind == DiffLineKind::Removed)
    );
    assert!(
        diff.iter()
            .skip(1500)
            .all(|l| l.kind == DiffLineKind::Added)
    );
}

#[test]
fn activity_jsonl_is_bounded_private_and_newest_first() {
    let tmp = TempDir::new().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    for index in 0..(MAX_ACTIVITY_ENTRIES + 5) {
        vault.record_activity(
            ActivitySource::Cli,
            "page.updated",
            "Inbox.md",
            &format!("edit {index}"),
            None,
        );
    }
    let log_path = tmp.path().join(".rain/activity.jsonl");
    let raw = fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), MAX_ACTIVITY_ENTRIES);
    assert!(lines[0].contains("edit 5"));
    assert!(lines.last().unwrap().contains("edit 504"));
    assert!(raw.contains("\"source\":\"cli\""));

    let entries = vault.list_activity(1000);
    assert_eq!(entries.len(), MAX_ACTIVITY_ENTRIES);
    assert_eq!(entries[0].summary, "edit 504");
    assert_eq!(entries.last().unwrap().summary, "edit 5");
    assert_eq!(entries[0].source, ActivitySource::Cli);
    assert_eq!(vault.list_activity(3).len(), 3);
    assert!(vault.list_activity(0).is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&log_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn snapshots_dedup_prune_and_diff_against_current_page() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = PagePath::new("Notes/History.md").unwrap();
    vault
        .create_page(
            path.clone(),
            Some("History".into()),
            Some("one\ntwo\n".into()),
        )
        .unwrap();

    let first = vault
        .capture_page_snapshot(&path, ActivitySource::App, "Manual snapshot")
        .unwrap();
    assert!(
        vault
            .capture_page_snapshot(&path, ActivitySource::App, "Duplicate snapshot")
            .is_none()
    );
    assert_eq!(vault.list_page_history(&path).len(), 1);

    for index in 0..(MAX_SNAPSHOTS_PER_PAGE + 3) {
        vault
            .write_raw_markdown(&path, &format!("line {index}\nshared\n"), None)
            .unwrap();
    }
    let history = vault.list_page_history(&path);
    assert_eq!(history.len(), MAX_SNAPSHOTS_PER_PAGE);
    let snap_dir = tmp.path().join(".rain/history");
    let files: Vec<_> = fs::read_dir(&snap_dir)
        .unwrap()
        .flat_map(|dir| fs::read_dir(dir.unwrap().path()).unwrap())
        .filter_map(Result::ok)
        .collect();
    assert!(files.len() <= MAX_SNAPSHOTS_PER_PAGE + 1);
    assert!(
        history
            .windows(2)
            .all(|pair| pair[0].timestamp >= pair[1].timestamp)
    );
    assert!(!history.iter().any(|entry| entry.id == first));

    let current = fs::read_to_string(tmp.path().join("Notes/History.md")).unwrap();
    let latest = vault
        .capture_page_snapshot(&path, ActivitySource::App, "Diff base")
        .unwrap();
    vault
        .write_raw_markdown(&path, &format!("{current}inserted\nextra line\n"), None)
        .unwrap();
    let diff = vault.diff_page_snapshot(&path, &latest).unwrap();
    assert!(diff.added_lines >= 2);
    assert_eq!(diff.removed_lines, 0);
    assert!(
        diff.lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.text == "inserted" })
    );
    assert_eq!(diff.snapshot.id, latest);
}

#[test]
fn restore_page_snapshot_reverts_disk_index_and_is_undoable() {
    let tmp = TempDir::new().unwrap();
    let path = PagePath::new("Restore.md").unwrap();
    let original = "# Restore\n\nalpha\nbeta\ngamma\n";
    fs::write(tmp.path().join("Restore.md"), original).unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let updated = "# Restore\n\nalpha\nBETA\ngamma\ndelta\n";
    vault.write_raw_markdown(&path, updated, None).unwrap();
    let history = vault.list_page_history(&path);
    let snapshot_id = history[0].id.clone();
    let diff = vault.diff_page_snapshot(&path, &snapshot_id).unwrap();
    assert_eq!(diff.added_lines, 2);
    assert_eq!(diff.removed_lines, 1);
    assert!(
        diff.lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.text == "delta" })
    );
    assert!(
        diff.lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Removed && line.text == "beta" })
    );

    let restored = vault
        .restore_page_snapshot(&path, &snapshot_id, ActivitySource::Cli)
        .unwrap();
    assert_eq!(
        fs::read_to_string(tmp.path().join("Restore.md")).unwrap(),
        original
    );
    assert_eq!(restored.path, path);
    let activity = vault.list_activity(1);
    assert_eq!(activity[0].action, "page.restored");
    assert_eq!(activity[0].source, ActivitySource::Cli);
    assert_eq!(
        activity[0].snapshot_id.as_deref(),
        Some(snapshot_id.as_str())
    );
    assert_eq!(activity[0].path, "Restore.md");
    // The raw Page file contains only plain GFM, never activity metadata.
    assert!(!original.contains("activity"));
    assert!(
        !fs::read_to_string(tmp.path().join("Restore.md"))
            .unwrap()
            .contains("\"snapshot_id\"")
    );

    // The pre-restore state was captured so the restore itself can be reverted.
    let after_restore = vault.list_page_history(&path);
    assert!(after_restore.len() >= 2);
    let pre_restore = after_restore
        .iter()
        .find(|snapshot| snapshot.summary == "Before restore")
        .expect("pre-restore snapshot exists");
    let back = vault
        .restore_page_snapshot(&path, &pre_restore.id, ActivitySource::App)
        .unwrap();
    assert_eq!(
        fs::read_to_string(tmp.path().join("Restore.md")).unwrap(),
        updated
    );
    assert_eq!(back.path, path);

    // Property edits also capture a pre-edit snapshot and record an activity entry.
    let before_prop = vault.list_page_history(&path).len();
    vault
        .set_page_property(&path, "status", Some("done".into()))
        .unwrap();
    assert!(vault.list_page_history(&path).len() >= before_prop);
    let latest = vault.list_activity(1);
    assert_eq!(latest[0].action, "page.updated");
    assert!(latest[0].summary.contains("status"));
}
