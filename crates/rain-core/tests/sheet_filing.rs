use std::fs;
use std::time::{Duration, Instant};

use rain_core::{
    CellAssignment, CellAssignments, CellRef, EditBatch, EditOp, FolderPath, PagePath,
    SpreadsheetPath, SpreadsheetRevision, TrashItemKind, Vault, VaultError, VaultEvent,
    VaultWatchEvent, VaultWatcher,
};
use tempfile::TempDir;

const SAMPLE: &str = "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 1\nvalue\n";
const DAMAGED: &str = "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n";

fn set_cell(sheet: &str, cell: &str, value: &str) -> EditBatch {
    EditBatch {
        base_rev: SpreadsheetRevision::new(0),
        ops: vec![EditOp::SetCells {
            sheet: sheet.to_owned(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1(cell).unwrap(),
                value: value.to_owned().into(),
                kept: None,
            }]),
        }],
        allow_changed_results: false,
        origin: None,
    }
}

fn set_from(
    vault: &mut Vault,
    path: &SpreadsheetPath,
    cell: &str,
    value: &str,
) -> SpreadsheetRevision {
    let base_rev = vault.read_spreadsheet_overview(path).unwrap().rev;
    let mut batch = set_cell("Sheet1", cell, value);
    batch.base_rev = base_rev;
    vault.edit_spreadsheet(path, &batch).unwrap().rev
}

#[test]
fn sheet_rename_carries_revisions_and_refuses_stale_or_existing_targets() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    // A Page and a Spreadsheet with the same stem may sit side by side in the vault.
    let lower = SpreadsheetPath::new("budget.sheet").unwrap();
    let page = PagePath::new("Budget.md").unwrap();
    vault
        .create_page(page.clone(), None, Some("page body".into()))
        .unwrap();
    vault.create_spreadsheet(&lower, Some("Sheet1")).unwrap();
    let rev_after_create = vault.read_spreadsheet_overview(&lower).unwrap().rev;
    let rev = set_from(&mut vault, &lower, "A1", "1");
    assert!(rev > rev_after_create);

    // Rename only the letter case.
    let upper = SpreadsheetPath::new("Budget.sheet").unwrap();
    let renamed = vault.rename_spreadsheet(&lower, &upper, Some(rev)).unwrap();
    assert_eq!(renamed.path, upper);
    assert_eq!(renamed.rev, rev);
    let listed: Vec<String> = vault
        .list_spreadsheets()
        .unwrap()
        .into_iter()
        .map(|s| s.path.to_string())
        .collect();
    assert_eq!(listed, vec!["Budget.sheet"]);
    assert_eq!(vault.read_page_by_path(&page).unwrap().path, page);

    // An edit based on the revision before the rename still works at the new path.
    let mut after_rename = set_cell("Sheet1", "A1", "2");
    after_rename.base_rev = rev;
    let edited = vault.edit_spreadsheet(&upper, &after_rename).unwrap();
    assert!(edited.calculated);
    assert_eq!(edited.rev.value(), rev.value() + 1);

    // Renaming over another existing Spreadsheet is refused and changes nothing.
    let other = SpreadsheetPath::new("Other.sheet").unwrap();
    vault.create_spreadsheet(&other, None).unwrap();
    let err = vault.rename_spreadsheet(&upper, &other, None).unwrap_err();
    assert!(matches!(err, VaultError::SpreadsheetAlreadyExists(p) if p == other));
    assert!(vault.read_spreadsheet_overview(&upper).is_ok());
    assert!(vault.read_spreadsheet_overview(&other).is_ok());

    // A stale revision is refused for rename.
    let current = vault.read_spreadsheet_overview(&upper).unwrap().rev;
    let moved = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    let err = vault
        .rename_spreadsheet(
            &upper,
            &moved,
            Some(SpreadsheetRevision::new(current.value() - 1)),
        )
        .unwrap_err();
    match err {
        VaultError::SpreadsheetConflict {
            current_rev,
            path,
            cells,
            ..
        } => {
            assert_eq!(path, upper);
            assert_eq!(current_rev, current);
            assert!(cells.is_empty());
        }
        other => panic!("expected SpreadsheetConflict, got {other:?}"),
    }
    assert!(vault.read_spreadsheet_overview(&upper).is_ok());
    assert!(vault.read_spreadsheet_overview(&moved).is_err());

    // Moving into a new folder creates the destination directory and keeps the revision.
    vault
        .rename_spreadsheet(&upper, &moved, Some(current))
        .unwrap();
    assert!(tmp.path().join("Work/Budget.sheet").is_file());
    let overview = vault.read_spreadsheet_overview(&moved).unwrap();
    assert_eq!(overview.rev, current);
    let mut moved_edit = set_cell("Sheet1", "A1", "3");
    moved_edit.base_rev = current;
    vault.edit_spreadsheet(&moved, &moved_edit).unwrap();

    // Damaged Spreadsheets can also be renamed and deleted.
    let damaged = SpreadsheetPath::new("Broken.sheet").unwrap();
    fs::write(tmp.path().join("Broken.sheet"), DAMAGED).unwrap();
    let damaged_moved = SpreadsheetPath::new("Work/Broken.sheet").unwrap();
    let damaged_rev = vault.read_spreadsheet_overview(&damaged).unwrap().rev;
    let renamed_damaged = vault
        .rename_spreadsheet(&damaged, &damaged_moved, None)
        .unwrap();
    assert_eq!(renamed_damaged.rev, damaged_rev);
    assert!(renamed_damaged.problem.is_some());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Work/Broken.sheet")).unwrap(),
        DAMAGED
    );
    vault.delete_spreadsheet(&damaged_moved, false).unwrap();
    assert!(!tmp.path().join("Work/Broken.sheet").exists());
}

#[test]
fn sheet_delete_trashes_with_collision_suffix_and_new_file_rejects_old_revisions() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let path = SpreadsheetPath::new("Work/Dup.sheet").unwrap();
    vault.create_spreadsheet(&path, Some("Sheet1")).unwrap();
    let old_rev = set_from(&mut vault, &path, "A1", "old");

    // Occupy every Trash name this delete could choose so the suffix is not
    // decided by whether the wall clock crosses a second between the deletes.
    let trash_dir = tmp.path().join(".rain/trash");
    fs::create_dir_all(&trash_dir).unwrap();
    let now = chrono::Utc::now();
    let occupied: Vec<_> = (0..=30)
        .map(|offset| {
            let stamp = (now + chrono::Duration::seconds(offset))
                .format("%Y%m%dT%H%M%SZ")
                .to_string();
            let occupied = trash_dir.join(format!("{stamp}-Work__Dup.sheet"));
            fs::write(&occupied, "").unwrap();
            occupied
        })
        .collect();

    // Delete to Trash, then recreate the same path and delete again.
    vault.delete_spreadsheet(&path, false).unwrap();
    assert!(!tmp.path().join("Work/Dup.sheet").exists());
    vault.create_spreadsheet(&path, Some("Sheet1")).unwrap();
    let new_rev = vault.read_spreadsheet_overview(&path).unwrap().rev;
    assert_ne!(new_rev, old_rev);

    // A batch meant for the deleted file is refused at the new file.
    let mut old_batch = set_cell("Sheet1", "A1", "stale");
    old_batch.base_rev = old_rev;
    let err = vault.edit_spreadsheet(&path, &old_batch).unwrap_err();
    assert!(matches!(err, VaultError::SpreadsheetConflict { .. }));

    vault.delete_spreadsheet(&path, false).unwrap();
    for occupied in &occupied {
        if occupied.exists() {
            fs::remove_file(occupied).unwrap();
        }
    }
    let trash_entries: Vec<_> = fs::read_dir(tmp.path().join(".rain/trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(trash_entries.len(), 2, "trash entries: {trash_entries:?}");
    assert!(
        trash_entries
            .iter()
            .all(|n| n.contains("Work__Dup") && n.ends_with(".sheet"))
    );
    assert!(
        trash_entries
            .iter()
            .any(|n| n.contains("Work__Dup-1.sheet"))
    );
    let mut contents: Vec<String> = trash_entries
        .iter()
        .map(|n| fs::read_to_string(tmp.path().join(".rain/trash").join(n)).unwrap())
        .collect();
    contents.sort();
    assert!(contents.iter().any(|c| c.contains("old")));
    assert!(
        contents.iter().any(|c| c.contains("value")) || contents.iter().any(|c| !c.contains("old"))
    );

    // Permanent delete removes the file without adding to Trash.
    let permanent = SpreadsheetPath::new("Kill.sheet").unwrap();
    vault.create_spreadsheet(&permanent, None).unwrap();
    vault.delete_spreadsheet(&permanent, true).unwrap();
    assert!(!tmp.path().join("Kill.sheet").exists());
    assert_eq!(
        fs::read_dir(tmp.path().join(".rain/trash"))
            .unwrap()
            .count(),
        2
    );
}

#[test]
fn folder_rename_and_delete_include_spreadsheets_damaged_files_nested_and_refuse_unmanaged() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let work = FolderPath::new("Work").unwrap();
    let sub = FolderPath::new("Work/Sub").unwrap();
    vault
        .create_folder(work.clone(), Some("briefcase".into()), Some("blue".into()))
        .unwrap();
    vault
        .create_folder(sub.clone(), Some("code".into()), None)
        .unwrap();

    let page1 = PagePath::new("Work/Page.md").unwrap();
    let page2 = PagePath::new("Work/Sub/Deep.md").unwrap();
    vault
        .create_page(page1.clone(), None, Some("one".into()))
        .unwrap();
    vault
        .create_page(page2.clone(), None, Some("two".into()))
        .unwrap();
    let linker = PagePath::new("Index.md").unwrap();
    vault
        .create_page(linker.clone(), None, Some("See [[Work/Page]].".into()))
        .unwrap();

    let budget = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    vault.create_spreadsheet(&budget, Some("Sheet1")).unwrap();
    let budget_rev = set_from(&mut vault, &budget, "A1", "42");
    fs::write(tmp.path().join("Work/Broken.sheet"), DAMAGED).unwrap();
    fs::write(tmp.path().join("Work/Sub/Nested.sheet"), SAMPLE).unwrap();
    fs::write(tmp.path().join("Work/attachment.txt"), "keep me").unwrap();
    fs::write(tmp.path().join("Work/Sub/raw.bin"), [1u8, 2, 3]).unwrap();

    // Folder counts include Pages and Spreadsheets, including nested ones.
    let folders = vault.list_folders().unwrap();
    let work_summary = folders.iter().find(|f| f.path == work).unwrap();
    assert_eq!(work_summary.page_count, 2);
    assert_eq!(work_summary.spreadsheet_count, 3);

    // Rename moves everything, including unmanaged files, and keeps sheet revisions.
    let studio = FolderPath::new("Studio").unwrap();
    let renamed = vault.rename_folder(&work, &studio, true).unwrap();
    assert_eq!(renamed.path, studio);
    assert_eq!(renamed.page_count, 2);
    assert_eq!(renamed.spreadsheet_count, 3);
    assert!(!tmp.path().join("Work").exists());
    assert!(tmp.path().join("Studio/Page.md").is_file());
    assert!(tmp.path().join("Studio/Sub/Deep.md").is_file());
    assert!(tmp.path().join("Studio/Budget.sheet").is_file());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Studio/attachment.txt")).unwrap(),
        "keep me"
    );
    assert_eq!(
        fs::read(tmp.path().join("Studio/Sub/raw.bin")).unwrap(),
        vec![1u8, 2, 3]
    );
    assert!(
        fs::read_to_string(tmp.path().join("Index.md"))
            .unwrap()
            .contains("[[Studio/Page]]")
    );

    let moved_budget = SpreadsheetPath::new("Studio/Budget.sheet").unwrap();
    let after = vault.read_spreadsheet_overview(&moved_budget).unwrap();
    assert_eq!(after.rev, budget_rev);
    let mut edit = set_cell("Sheet1", "A1", "43");
    edit.base_rev = budget_rev;
    assert!(
        vault
            .edit_spreadsheet(&moved_budget, &edit)
            .unwrap()
            .calculated
    );
    assert!(vault.read_spreadsheet_overview(&budget).is_err());

    // Deleting a folder that still has files Rain does not manage refuses cleanly,
    // leaving every Page and Spreadsheet where it was.
    let before_files: Vec<_> = walk_files(tmp.path().join("Studio"));
    let err = vault.delete_folder(&studio, false).unwrap_err();
    assert!(matches!(err, VaultError::InvalidFolderOp(_)), "got {err:?}");
    assert_eq!(walk_files(tmp.path().join("Studio")), before_files);
    assert_eq!(vault.list_pages(None).unwrap().len(), 3);
    assert!(vault.read_spreadsheet_overview(&moved_budget).is_ok());

    // Once the unmanaged files are gone, non-permanent delete trashes Pages and Spreadsheets.
    fs::remove_file(tmp.path().join("Studio/attachment.txt")).unwrap();
    fs::remove_file(tmp.path().join("Studio/Sub/raw.bin")).unwrap();
    vault.delete_folder(&studio, false).unwrap();
    assert!(!tmp.path().join("Studio").exists());
    assert!(vault.list_folders().unwrap().is_empty());
    assert_eq!(vault.list_pages(None).unwrap().len(), 1); // Index.md remains
    assert!(vault.list_spreadsheets().unwrap().is_empty());

    let trash: Vec<_> = fs::read_dir(tmp.path().join(".rain/trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(trash.len(), 5, "trash: {trash:?}");
    assert!(trash.iter().any(|n| n.ends_with("Studio__Page.md")));
    assert!(trash.iter().any(|n| n.ends_with("Studio__Sub__Deep.md")));
    assert!(trash.iter().any(|n| n.ends_with("Studio__Budget.sheet")));
    assert!(trash.iter().any(|n| n.ends_with("Studio__Broken.sheet")));
    assert!(
        trash
            .iter()
            .any(|n| n.ends_with("Studio__Sub__Nested.sheet"))
    );

    // Permanent delete recursively removes tracked and unmanaged contents and clears caches.
    let temp = FolderPath::new("Temp").unwrap();
    vault.create_folder(temp.clone(), None, None).unwrap();
    vault
        .create_page(
            PagePath::new("Temp/Scratch.md").unwrap(),
            None,
            Some("x".into()),
        )
        .unwrap();
    vault
        .create_spreadsheet(&SpreadsheetPath::new("Temp/Scratch.sheet").unwrap(), None)
        .unwrap();
    fs::write(tmp.path().join("Temp/extra.txt"), "bye").unwrap();
    vault.delete_folder(&temp, true).unwrap();
    assert!(!tmp.path().join("Temp").exists());
    assert!(vault.list_spreadsheets().unwrap().is_empty());
    assert_eq!(vault.list_pages(None).unwrap().len(), 1);
}

fn walk_files(dir: impl AsRef<std::path::Path>) -> Vec<String> {
    fn rec(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        if !dir.is_dir() {
            return;
        }
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                rec(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let root = dir.as_ref();
    let mut out = Vec::new();
    rec(root, root, &mut out);
    out.sort();
    out
}

#[test]
fn watcher_suppresses_own_sheet_and_folder_moves_and_reports_outside_sheet_rename() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    vault
        .create_folder(FolderPath::new("Work").unwrap(), None, None)
        .unwrap();
    let sheet = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, None).unwrap();
    let page = PagePath::new("Work/Note.md").unwrap();
    vault.create_page(page, None, Some("hi".into())).unwrap();
    let external = SpreadsheetPath::new("External.sheet").unwrap();
    vault.create_spreadsheet(&external, None).unwrap();

    let (_watcher, rx) =
        VaultWatcher::start(tmp.path().to_path_buf(), vault.self_write_cache()).unwrap();
    std::thread::sleep(Duration::from_millis(250));

    let moved_sheet = SpreadsheetPath::new("Work/Renamed.sheet").unwrap();
    vault
        .rename_spreadsheet(&sheet, &moved_sheet, None)
        .unwrap();
    let studio = FolderPath::new("Studio").unwrap();
    vault
        .rename_folder(&FolderPath::new("Work").unwrap(), &studio, false)
        .unwrap();
    vault
        .delete_spreadsheet(
            &SpreadsheetPath::new("Studio/Renamed.sheet").unwrap(),
            false,
        )
        .unwrap();

    let quiet_deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < quiet_deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
            match ev {
                VaultWatchEvent::PagesChanged(paths) => {
                    assert!(
                        paths.is_empty(),
                        "own folder move produced page events: {paths:?}"
                    );
                }
                VaultWatchEvent::SpreadsheetsChanged(paths) => {
                    assert!(
                        paths.is_empty(),
                        "own sheet operation produced sheet events: {paths:?}"
                    );
                }
                VaultWatchEvent::FullRescan => panic!("unexpected full rescan"),
            }
        }
    }

    // An outside rename of a .sheet file reports the old path gone and the new path created.
    let renamed_external = SpreadsheetPath::new("Outside.sheet").unwrap();
    fs::rename(
        tmp.path().join("External.sheet"),
        tmp.path().join("Outside.sheet"),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut changed_paths: Vec<SpreadsheetPath> = Vec::new();
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(VaultWatchEvent::SpreadsheetsChanged(paths)) => {
                changed_paths.extend(paths);
                if changed_paths.contains(&external) && changed_paths.contains(&renamed_external) {
                    break;
                }
            }
            Ok(VaultWatchEvent::FullRescan) => panic!("unexpected full rescan"),
            Ok(_) => {}
            Err(_) => {}
        }
    }
    assert!(
        changed_paths.contains(&external),
        "paths: {changed_paths:?}"
    );
    assert!(
        changed_paths.contains(&renamed_external),
        "paths: {changed_paths:?}"
    );
    let events = vault.resync_spreadsheets(&changed_paths).unwrap();
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, VaultEvent::SpreadsheetDeleted { path } if *path == external))
    );
    assert!(events.iter().any(
        |ev| matches!(ev, VaultEvent::SpreadsheetCreated { path, .. } if *path == renamed_external)
    ));
}

#[test]
fn folder_move_and_case_only_rename_carry_sheets_revisions_and_unmanaged_files() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    vault
        .create_folder(FolderPath::new("Archive").unwrap(), None, None)
        .unwrap();
    vault
        .create_folder(FolderPath::new("Work").unwrap(), None, None)
        .unwrap();
    let page = PagePath::new("Work/Page.md").unwrap();
    vault.create_page(page, None, Some("page".into())).unwrap();
    let sheet = SpreadsheetPath::new("Work/Data.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Sheet1")).unwrap();
    let rev = set_from(&mut vault, &sheet, "A1", "before move");
    fs::write(tmp.path().join("Work/raw.txt"), "attachment").unwrap();

    let moved_folder = FolderPath::new("Archive/Work").unwrap();
    let moved = vault
        .rename_folder(&FolderPath::new("Work").unwrap(), &moved_folder, false)
        .unwrap();
    assert_eq!(moved.path, moved_folder);
    assert_eq!(moved.page_count, 1);
    assert_eq!(moved.spreadsheet_count, 1);
    assert!(!tmp.path().join("Work").exists());
    assert!(tmp.path().join("Archive/Work/Page.md").is_file());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Archive/Work/raw.txt")).unwrap(),
        "attachment"
    );
    let moved_sheet = SpreadsheetPath::new("Archive/Work/Data.sheet").unwrap();
    assert_eq!(
        vault.read_spreadsheet_overview(&moved_sheet).unwrap().rev,
        rev
    );
    let mut edit = set_cell("Sheet1", "A1", "after move");
    edit.base_rev = rev;
    assert!(
        vault
            .edit_spreadsheet(&moved_sheet, &edit)
            .unwrap()
            .calculated
    );

    // Rename only the folder's letter case; revisions follow to the new path.
    let archive_parent = FolderPath::new("Archive").unwrap();
    let lower_archive = FolderPath::new("archive").unwrap();
    let case_renamed = vault
        .rename_folder(&archive_parent, &lower_archive, false)
        .unwrap();
    assert_eq!(case_renamed.path, lower_archive);
    assert_eq!(case_renamed.spreadsheet_count, 1);
    let deeper_sheet = SpreadsheetPath::new("archive/Work/Data.sheet").unwrap();
    let overview = vault.read_spreadsheet_overview(&deeper_sheet).unwrap();
    assert_eq!(overview.rev.value(), rev.value() + 1);
    let folder_names: Vec<String> = vault
        .list_folders()
        .unwrap()
        .into_iter()
        .map(|f| f.path.to_string())
        .collect();
    assert_eq!(folder_names, vec!["archive", "archive/Work"]);

    // Unmanaged files still block a non-permanent delete after the moves.
    let err = vault.delete_folder(&lower_archive, false).unwrap_err();
    assert!(matches!(err, VaultError::InvalidFolderOp(_)));
    assert!(tmp.path().join("archive/Work/raw.txt").is_file());
    fs::remove_file(tmp.path().join("archive/Work/raw.txt")).unwrap();
    vault.delete_folder(&lower_archive, false).unwrap();
    assert!(!tmp.path().join("archive").exists());
}

#[test]
fn sheet_trash_metadata_restore_conflict_copy_reindexes_and_stays_editable() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    vault.create_spreadsheet(&path, Some("Sheet1")).unwrap();
    let rev = set_from(&mut vault, &path, "A1", "Rent");
    assert!(rev.value() > 0);
    assert_eq!(vault.search("Rent", 10).unwrap().len(), 1);

    vault.delete_spreadsheet(&path, false).unwrap();
    assert!(vault.search("Rent", 10).unwrap().is_empty());
    let items = vault.list_trash().unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.kind, TrashItemKind::Spreadsheet);
    assert_eq!(item.original_path, "Work/Budget.sheet");
    assert_eq!(item.title, "Budget");
    assert!(item.size_bytes > 0);

    // Recreate the same path: restore without rename refuses without overwriting.
    vault.create_spreadsheet(&path, Some("Fresh")).unwrap();
    let err = vault.restore_from_trash(&item.id, None, false).unwrap_err();
    assert!(matches!(err, VaultError::SpreadsheetAlreadyExists(p) if p == path));
    assert_eq!(
        vault
            .read_spreadsheet_overview(&path)
            .unwrap()
            .sheets
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Fresh"]
    );
    assert_eq!(vault.list_trash().unwrap().len(), 1);

    let restored = vault.restore_from_trash(&item.id, None, true).unwrap();
    assert_eq!(restored.kind, TrashItemKind::Spreadsheet);
    assert_eq!(restored.restored_path, "Work/Budget (restored).sheet");
    let summary = restored.spreadsheet.expect("restored spreadsheet summary");
    assert_eq!(summary.path.as_str(), "Work/Budget (restored).sheet");
    assert_eq!(summary.sheets, vec!["Sheet1".to_owned()]);
    assert!(restored.page.is_none());
    assert!(vault.list_trash().unwrap().is_empty());
    assert!(tmp.path().join("Work/Budget (restored).sheet").is_file());
    assert!(!vault.search("Rent", 10).unwrap().is_empty());

    // Restored Spreadsheet is indexed and editable with its current revision.
    let restored_path = SpreadsheetPath::new("Work/Budget (restored).sheet").unwrap();
    let overview = vault.read_spreadsheet_overview(&restored_path).unwrap();
    assert_eq!(overview.rev, summary.rev);
    let mut edit = set_cell("Sheet1", "A2", "Utilities");
    edit.base_rev = summary.rev;
    assert!(
        vault
            .edit_spreadsheet(&restored_path, &edit)
            .unwrap()
            .calculated
    );

    // Original recreated Spreadsheet is untouched.
    assert_eq!(
        vault
            .read_spreadsheet_overview(&path)
            .unwrap()
            .sheets
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Fresh"]
    );
}
