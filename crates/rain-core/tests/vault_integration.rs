use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use rain_core::{
    AppSettings, Block, BlockKind, CalendarEvent, CalendarEventStatus, CalendarSource,
    ConnectionMode, DailyNotesPreferences, FolderPath, PagePath, PageRevision, ProseFont,
    ProseSize, SavedView, SavedViewLayout, SpreadsheetPath, TemplatePreferences, TemplateVars,
    ThemeMode, ThemePreset, TodoFilter, TrashItemKind, Vault, VaultError, VaultWatchEvent,
    VaultWatcher, parse_daily_date, parse_frontmatter, render_template, resolve_vault_path,
    seed_starter_vault,
};
use rusqlite::Connection;
use tempfile::TempDir;

#[test]
fn saved_views_crud_and_atomic_0600_persistence() {
    let tmp = TempDir::new().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    assert!(vault.list_views().is_empty());

    let view = SavedView {
        id: "projects".into(),
        name: "Projects".into(),
        layout: SavedViewLayout::Board,
        folder: Some("Work".into()),
        tag: Some("#project".into()),
        columns: vec!["status".into(), "priority".into(), "status".into()],
        group_by: "status".into(),
        sort_by: Some("title".into()),
        sort_desc: false,
        rollups: std::collections::BTreeMap::new(),
    };
    let saved = vault.upsert_view(view.clone()).unwrap();
    assert_eq!(saved.id, "projects");
    assert_eq!(saved.name, "Projects");
    assert_eq!(saved.tag.as_deref(), Some("project"));
    assert_eq!(saved.columns, vec!["status", "priority"]);
    assert_eq!(vault.list_views(), vec![saved.clone()]);

    let file = tmp.path().join(".rain/views.json");
    assert!(file.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("Projects"), "{raw}");

    // Upsert by id replaces in place instead of appending a duplicate.
    let mut updated = saved.clone();
    updated.name = "Work Projects".into();
    updated.layout = SavedViewLayout::Table;
    let saved = vault.upsert_view(updated).unwrap();
    assert_eq!(saved.name, "Work Projects");
    assert_eq!(saved.layout, SavedViewLayout::Table);
    assert_eq!(vault.list_views().len(), 1);
    assert_eq!(vault.list_views()[0], saved);

    // A second view appends; invalid views are rejected before touching disk.
    let mut second = saved.clone();
    second.id = "tasks".into();
    second.name = "Tasks Board".into();
    vault.upsert_view(second).unwrap();
    assert_eq!(vault.list_views().len(), 2);
    let before = fs::read_to_string(&file).unwrap();
    let mut invalid = saved.clone();
    invalid.id = "   ".into();
    assert!(vault.upsert_view(invalid).is_err());
    let mut invalid_name = saved.clone();
    invalid_name.name = "".into();
    assert!(vault.upsert_view(invalid_name).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), before);

    // Persists across reopen; delete reports whether the id existed.
    drop(vault);
    let vault = Vault::open(tmp.path()).unwrap();
    let ids: Vec<_> = vault.list_views().into_iter().map(|view| view.id).collect();
    assert_eq!(ids, vec!["projects", "tasks"]);
    assert!(vault.delete_view("projects").unwrap());
    assert!(!vault.delete_view("projects").unwrap());
    assert_eq!(vault.list_views().len(), 1);
    assert_eq!(vault.list_views()[0].id, "tasks");
}

#[test]
fn set_page_property_preserves_yaml_comments_order_and_body() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = PagePath::new("Project.md").unwrap();
    let original = "---\n# keep comment\ntitle: Project\nstatus: active\n---\n\n# Project\n\nBody stays verbatim.\n\n- [ ] Ship it\n";
    vault.write_raw_markdown(&path, original, None).unwrap();

    let updated = vault
        .set_page_property(&path, "priority", Some("  high  ".into()))
        .unwrap();
    assert_eq!(
        updated
            .frontmatter
            .extra
            .get("priority")
            .map(String::as_str),
        Some("high")
    );
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(disk.contains("# keep comment"), "{disk}");
    assert!(disk.contains("priority: high"), "{disk}");
    let (fm, body) = parse_frontmatter(&disk);
    assert_eq!(fm.title.as_deref(), Some("Project"));
    assert_eq!(fm.extra.get("status").map(String::as_str), Some("active"));
    let status_pos = disk.find("status: active").unwrap();
    let priority_pos = disk.find("priority: high").unwrap();
    assert!(
        status_pos < priority_pos,
        "existing key order kept:\n{disk}"
    );
    assert_eq!(
        body, "\n# Project\n\nBody stays verbatim.\n\n- [ ] Ship it\n",
        "body must stay verbatim:\n{disk}"
    );

    // Updating an existing property changes only that line and keeps the comment/body.
    vault
        .set_page_property(&path, "status", Some("done".into()))
        .unwrap();
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(disk.contains("# keep comment"), "{disk}");
    assert!(disk.contains("status: done"), "{disk}");
    assert!(!disk.contains("status: active"), "{disk}");
    assert!(disk.contains("priority: high"), "{disk}");
    let (_, body) = parse_frontmatter(&disk);
    assert_eq!(
        body,
        "\n# Project\n\nBody stays verbatim.\n\n- [ ] Ship it\n"
    );

    // None or empty removes the property while preserving everything else.
    vault.set_page_property(&path, "priority", None).unwrap();
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(!disk.contains("priority"), "{disk}");
    assert!(disk.contains("# keep comment"), "{disk}");
    vault
        .set_page_property(&path, "status", Some("   ".into()))
        .unwrap();
    let disk = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    assert!(!disk.contains("status:"), "{disk}");
    let (_, body) = parse_frontmatter(&disk);
    assert_eq!(
        body,
        "\n# Project\n\nBody stays verbatim.\n\n- [ ] Ship it\n"
    );

    // Reserved and malformed keys are rejected without changing the file.
    let before = fs::read_to_string(tmp.path().join("Project.md")).unwrap();
    for bad in [
        "",
        "id",
        "Title",
        "created",
        "updated",
        "bad:key",
        "bad#key",
        "line\nbreak",
        "has space",
    ] {
        assert!(
            vault
                .set_page_property(&path, bad, Some("x".into()))
                .is_err(),
            "expected key {bad:?} to be rejected"
        );
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("Project.md")).unwrap(),
        before
    );
    let missing = PagePath::new("Missing.md").unwrap();
    assert!(matches!(
        vault.set_page_property(&missing, "status", Some("x".into())),
        Err(VaultError::NotFound(_))
    ));

    // Adding a property to a frontmatter-free external page keeps its body intact.
    let raw_path = PagePath::new("Raw.md").unwrap();
    vault
        .write_raw_markdown(&raw_path, "# Raw\n\nPlain body.\n", None)
        .unwrap();
    vault
        .set_page_property(&raw_path, "status", Some("open".into()))
        .unwrap();
    let disk = fs::read_to_string(tmp.path().join("Raw.md")).unwrap();
    let (fm, body) = parse_frontmatter(&disk);
    assert_eq!(fm.extra.get("status").map(String::as_str), Some("open"));
    assert_eq!(body, "\n# Raw\n\nPlain body.\n");
}

#[test]
fn crud_todos_append_and_read_variants() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let path = PagePath::new("projects/rain.md").unwrap();
    let created = vault
        .create_page(
            path.clone(),
            Some("Rain Spec".into()),
            Some("Initial intro paragraph.".into()),
        )
        .unwrap();
    assert_eq!(created.rev, PageRevision::new(1));
    assert_eq!(created.title, "Rain Spec");

    // Read by exact path, without .md, and by title.
    assert_eq!(
        vault.read_page("projects/rain.md").unwrap().title,
        "Rain Spec"
    );
    assert_eq!(vault.read_page("projects/rain").unwrap().title, "Rain Spec");
    assert_eq!(vault.read_page("Rain Spec").unwrap().path, path);

    // List with and without folder filter.
    let all = vault.list_pages(None).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(vault.list_pages(Some("projects")).unwrap().len(), 1);
    assert_eq!(vault.list_pages(Some("other")).unwrap().len(), 0);

    // Append blocks.
    let appended = vault
        .append_blocks(
            &path,
            vec![Block {
                id: "new".into(),
                indent: 0,
                kind: BlockKind::Paragraph {
                    text: "Appended line with [[Inbox]]".into(),
                },
            }],
            Some(created.rev),
        )
        .unwrap();
    assert_eq!(appended.rev, PageRevision::new(2));
    assert_eq!(appended.blocks.len(), 2);

    // Add todo defaulting to inbox.md (auto-creates inbox.md).
    let (inbox, todo_idx) = vault.add_todo("Buy milk".into(), None).unwrap();
    assert_eq!(inbox.path.as_str(), "inbox.md");
    let open = vault.list_todos(TodoFilter::Open, None).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].text, "Buy milk");

    // Toggle todo done.
    let toggled = vault
        .toggle_todo(&inbox.path, todo_idx, Some(true), Some(inbox.rev))
        .unwrap();
    assert!(matches!(
        toggled.blocks[todo_idx].kind,
        BlockKind::Todo { checked: true, .. }
    ));
    assert_eq!(vault.list_todos(TodoFilter::Open, None).unwrap().len(), 0);
    assert_eq!(vault.list_todos(TodoFilter::Done, None).unwrap().len(), 1);
    assert_eq!(vault.list_todos(TodoFilter::All, None).unwrap().len(), 1);

    // Backlink from projects/rain.md to newly created inbox.md resolved automatically!
    let bl = vault.backlinks(&inbox.path).unwrap();
    assert_eq!(bl.len(), 1);
    assert_eq!(bl[0].source_path, path);
}

#[test]
fn stale_base_rev_returns_conflict_without_mutating_disk() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let path = PagePath::new("Note.md").unwrap();
    let p1 = vault
        .create_page(path.clone(), Some("Note".into()), Some("v1".into()))
        .unwrap();

    let p2 = vault
        .write_raw_markdown(&path, "# Note\n\nv2\n", Some(p1.rev))
        .unwrap();
    assert_eq!(p2.rev, PageRevision::new(2));

    let disk_before = fs::read_to_string(tmp.path().join("Note.md")).unwrap();

    let err = vault
        .write_raw_markdown(&path, "# Note\n\nstale\n", Some(p1.rev))
        .unwrap_err();
    match err {
        VaultError::Conflict {
            current_rev,
            current_page,
        } => {
            assert_eq!(current_rev, p2.rev);
            assert_eq!(current_page.rev, p2.rev);
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    let disk_after = fs::read_to_string(tmp.path().join("Note.md")).unwrap();
    assert_eq!(disk_after, disk_before);
}

#[test]
fn safe_trash_and_permanent_delete() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let p_trash = PagePath::new("notes/TrashMe.md").unwrap();
    let p_perm = PagePath::new("notes/KillMe.md").unwrap();
    vault
        .create_page(p_trash.clone(), Some("Trash".into()), Some("bye".into()))
        .unwrap();
    vault
        .create_page(p_perm.clone(), Some("Kill".into()), Some("gone".into()))
        .unwrap();

    vault.delete_page(&p_trash, false).unwrap();
    assert!(!tmp.path().join("notes/TrashMe.md").exists());
    assert!(vault.read_page_by_path(&p_trash).is_err());
    let trash_entries: Vec<_> = fs::read_dir(tmp.path().join(".rain/trash"))
        .unwrap()
        .collect();
    assert_eq!(trash_entries.len(), 1);
    let trash_name = trash_entries[0]
        .as_ref()
        .unwrap()
        .file_name()
        .to_string_lossy()
        .into_owned();
    assert!(trash_name.ends_with("notes__TrashMe.md"));

    vault.delete_page(&p_perm, true).unwrap();
    assert!(!tmp.path().join("notes/KillMe.md").exists());
    // Still only the one trashed file.
    assert_eq!(
        fs::read_dir(tmp.path().join(".rain/trash"))
            .unwrap()
            .count(),
        1
    );
    assert!(vault.list_pages(None).unwrap().is_empty());
}

#[test]
fn rename_page_updates_wikilinks_outside_code() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let old_path = PagePath::new("OldName.md").unwrap();
    let new_path = PagePath::new("NewName.md").unwrap();
    let src_path = PagePath::new("Referrer.md").unwrap();

    let old_page = vault
        .create_page(
            old_path.clone(),
            Some("OldName".into()),
            Some("Target".into()),
        )
        .unwrap();
    vault
        .create_page(
            src_path.clone(),
            Some("Referrer".into()),
            Some(
                "See [[OldName]] and [[OldName|Custom Alias]].\n\nKeep `[[OldName]]` literal.\n\n```md\n[[OldName]]\n```\n"
                    .into(),
            ),
        )
        .unwrap();

    assert_eq!(vault.backlinks(&old_path).unwrap().len(), 2);

    vault
        .rename_page(&old_path, &new_path, true, Some(old_page.rev))
        .unwrap();

    assert!(!tmp.path().join("OldName.md").exists());
    assert!(tmp.path().join("NewName.md").exists());

    let rewritten = fs::read_to_string(tmp.path().join("Referrer.md")).unwrap();
    assert!(rewritten.contains("[[NewName]]"));
    assert!(rewritten.contains("[[NewName|Custom Alias]]"));
    assert!(rewritten.contains("`[[OldName]]`"));
    assert!(rewritten.contains("```md\n[[OldName]]\n```"));

    assert_eq!(vault.backlinks(&new_path).unwrap().len(), 2);
    let outgoing = vault.outgoing_links(&src_path).unwrap();
    assert_eq!(outgoing.len(), 2);
    assert!(
        outgoing
            .iter()
            .all(|l| l.resolved_path.as_ref() == Some(&new_path))
    );
}

#[test]
fn index_rebuilds_identically_after_delete_corrupt_or_version_mismatch() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let alpha = PagePath::new("Alpha.md").unwrap();
    let beta = PagePath::new("Beta.md").unwrap();
    vault
        .create_page(
            alpha.clone(),
            Some("Alpha".into()),
            Some("Quantum coffee notes referencing [[Beta]].\n\n- [ ] Brew espresso\n".into()),
        )
        .unwrap();
    vault
        .create_page(
            beta.clone(),
            Some("Beta".into()),
            Some("Notes about [[Alpha]] and roasting.\n\n- [x] Order beans\n".into()),
        )
        .unwrap();

    let pages_before = vault.list_pages(None).unwrap();
    let todos_before = vault.list_todos(TodoFilter::All, None).unwrap();
    let backlinks_before = vault.backlinks(&beta).unwrap();
    let outgoing_before = vault.outgoing_links(&alpha).unwrap();
    let search_before = vault.search("quantum", 10).unwrap();
    drop(vault);

    let db_path = tmp.path().join(".rain/index.db");

    // 1. Delete index.db
    fs::remove_file(&db_path).unwrap();
    let reopened = Vault::open(tmp.path()).unwrap();
    assert_eq!(reopened.list_pages(None).unwrap(), pages_before);
    assert_eq!(
        reopened.list_todos(TodoFilter::All, None).unwrap(),
        todos_before
    );
    assert_eq!(reopened.backlinks(&beta).unwrap(), backlinks_before);
    assert_eq!(reopened.outgoing_links(&alpha).unwrap(), outgoing_before);
    assert_eq!(
        reopened
            .search("quantum", 10)
            .unwrap()
            .iter()
            .map(rain_core::SearchHit::path_str)
            .collect::<Vec<_>>(),
        search_before
            .iter()
            .map(rain_core::SearchHit::path_str)
            .collect::<Vec<_>>()
    );
    drop(reopened);

    // 2. Corrupt index.db
    fs::write(&db_path, b"not a valid sqlite database").unwrap();
    let reopened2 = Vault::open(tmp.path()).unwrap();
    assert_eq!(reopened2.list_pages(None).unwrap().len(), 2);
    assert_eq!(reopened2.search("espresso", 10).unwrap().len(), 1);
    drop(reopened2);

    // 3. Mismatched user_version
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 99u32).unwrap();
    }
    let reopened3 = Vault::open(tmp.path()).unwrap();
    assert_eq!(reopened3.list_pages(None).unwrap().len(), 2);
    assert_eq!(reopened3.backlinks(&beta).unwrap(), backlinks_before);
}

#[test]
fn external_frontmatter_free_file_is_not_rewritten_on_read() {
    let tmp = TempDir::new().unwrap();
    let raw = "# External Note\n\nPlain body with no frontmatter.\n";
    let file_path = tmp.path().join("External.md");
    fs::write(&file_path, raw).unwrap();

    let vault = Vault::open(tmp.path()).unwrap();
    let page = vault.read_page("External").unwrap();
    assert!(page.frontmatter.is_empty());
    assert_eq!(page.title, "External Note");
    assert_eq!(fs::read_to_string(&file_path).unwrap(), raw);
}

#[test]
fn watcher_emits_external_edits_and_suppresses_self_writes() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let (_watcher, rx) =
        VaultWatcher::start(tmp.path().to_path_buf(), vault.self_write_cache()).unwrap();

    // Give macOS FSEvents a brief settle window after registration.
    std::thread::sleep(Duration::from_millis(200));

    // Self-write should be suppressed.
    let self_path = PagePath::new("Self.md").unwrap();
    vault
        .create_page(
            self_path.clone(),
            Some("Self".into()),
            Some("internal".into()),
        )
        .unwrap();
    let unexpected = rx.recv_timeout(Duration::from_millis(450));
    if let Ok(VaultWatchEvent::PagesChanged(paths)) = unexpected {
        assert!(
            !paths.contains(&self_path),
            "self-write should have been suppressed: {paths:?}"
        );
    }

    // External write must emit PagesChanged for External.md.
    let ext_path = PagePath::new("External.md").unwrap();
    fs::write(tmp.path().join("External.md"), "# External\n\nhello\n").unwrap();

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_external = false;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(VaultWatchEvent::PagesChanged(paths)) if paths.contains(&ext_path) => {
                saw_external = true;
                break;
            }
            Ok(VaultWatchEvent::FullRescan) => {
                saw_external = true;
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert!(saw_external, "expected watcher event for External.md");
}

#[test]
fn paths_config_and_seed_behavior() {
    let settings = AppSettings {
        vault_path: Some(Path::new("/from/settings").to_path_buf()),
        theme: ThemeMode::Dark,
        theme_preset: ThemePreset::Sunshower,
        sidebar_open: false,
        sidebar_width: Some(264),
        backlinks_open: true,
        connection_mode: ConnectionMode::Remote,
        remote_url: Some("http://host.example.ts.net:7426".into()),
        remote_token: Some("tok".into()),
        remote_device_id: Some("dev-1".into()),
        last_open_page: Some("Welcome.md".into()),
        collapsed_folders: ["Work".to_owned()].into_iter().collect(),
        pinned_pages: vec!["Welcome.md".to_owned()],
        recent_vaults: Vec::new(),
        inbox_page: None,
        check_for_updates: true,
        dismissed_update_version: None,
        prose_font: ProseFont::Sans,
        prose_size: ProseSize::Comfortable,
    };

    assert_eq!(
        resolve_vault_path(Some(Path::new("/from/cli")), Some("/from/env"), &settings),
        Path::new("/from/cli")
    );
    assert_eq!(
        resolve_vault_path(None, Some("/from/env"), &settings),
        Path::new("/from/env")
    );
    assert_eq!(
        resolve_vault_path(None, None, &settings),
        Path::new("/from/settings")
    );

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("settings.json");
    settings.save(&cfg_path).unwrap();
    let loaded = AppSettings::load(&cfg_path).unwrap();
    assert_eq!(loaded, settings);

    // Legacy settings JSON without theme_preset defaults to Atelier.
    let legacy_path = tmp.path().join("legacy_settings.json");
    std::fs::write(&legacy_path, r#"{"theme":"light","sidebar_open":true}"#).unwrap();
    let legacy = AppSettings::load(&legacy_path).unwrap();
    assert_eq!(legacy.theme, ThemeMode::Light);
    assert_eq!(legacy.theme_preset, ThemePreset::Atelier);

    // Round-trip all ThemePreset variants.
    for &preset in ThemePreset::ALL {
        let s = AppSettings {
            theme_preset: preset,
            ..Default::default()
        };
        let p = tmp.path().join(format!("preset_{}.json", preset.label()));
        s.save(&p).unwrap();
        let got = AppSettings::load(&p).unwrap();
        assert_eq!(got.theme_preset, preset);
    }

    let vault_dir = tmp.path().join("vault");
    assert!(seed_starter_vault(&vault_dir).unwrap());
    assert!(vault_dir.join("Welcome.md").exists());
    assert!(vault_dir.join("Inbox.md").exists());
    assert!(vault_dir.join("Rain Guide.md").exists());
    // Re-seeding a non-empty vault is a no-op.
    assert!(!seed_starter_vault(&vault_dir).unwrap());
}

#[test]
fn folders_create_meta_rename_with_links_and_safe_trash_delete() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    // Validation rejects traversal and internal directories.
    assert!(FolderPath::new("").is_err());
    assert!(FolderPath::new("../escape").is_err());
    assert!(FolderPath::new("/abs").is_err());
    assert!(FolderPath::new(".rain/cache").is_err());
    assert!(FolderPath::new(".git").is_err());
    assert!(FolderPath::new("Work\\Sub").is_err());

    let work = FolderPath::new("Work").unwrap();
    let sub = FolderPath::new("Work/Projects").unwrap();

    // Empty folders appear in list_folders with icon/color metadata.
    let created = vault
        .create_folder(work.clone(), Some("briefcase".into()), Some("blue".into()))
        .unwrap();
    assert_eq!(created.icon.as_deref(), Some("briefcase"));
    assert_eq!(created.color.as_deref(), Some("blue"));
    vault
        .create_folder(sub.clone(), Some("code".into()), Some("violet".into()))
        .unwrap();

    let listed = vault.list_folders().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].path, work);
    assert_eq!(listed[1].path, sub);

    // Update icon/color metadata.
    let updated = vault
        .update_folder_meta(&work, Some("star".into()), Some("amber".into()))
        .unwrap();
    assert_eq!(updated.icon.as_deref(), Some("star"));
    assert_eq!(updated.color.as_deref(), Some("amber"));

    // Create a page inside Work/Projects and link to it from root.
    let page_in_sub = sub.join_page("Rain.md").unwrap();
    vault
        .create_page(
            page_in_sub.clone(),
            Some("Rain Plan".into()),
            Some("Hi".into()),
        )
        .unwrap();
    let root_page = PagePath::new("Index.md").unwrap();
    vault
        .create_page(
            root_page.clone(),
            Some("Index".into()),
            Some("See [[Work/Projects/Rain]].".into()),
        )
        .unwrap();

    // Reject moving folder into its own descendant.
    let bad_dst = FolderPath::new("Work/Sub").unwrap();
    assert!(vault.rename_folder(&work, &bad_dst, true).is_err());

    // Rename Work -> Studio and verify nested page, metadata, and wikilinks update.
    let studio = FolderPath::new("Studio").unwrap();
    let renamed = vault.rename_folder(&work, &studio, true).unwrap();
    assert_eq!(renamed.path, studio);
    assert_eq!(renamed.icon.as_deref(), Some("star"));
    assert_eq!(renamed.color.as_deref(), Some("amber"));

    let folders_after = vault.list_folders().unwrap();
    assert_eq!(folders_after.len(), 2);
    assert_eq!(folders_after[0].path.as_str(), "Studio");
    assert_eq!(folders_after[1].path.as_str(), "Studio/Projects");
    assert_eq!(folders_after[1].icon.as_deref(), Some("code"));

    let index_disk = fs::read_to_string(tmp.path().join("Index.md")).unwrap();
    assert!(
        index_disk.contains("[[Studio/Projects/Rain]]"),
        "expected rewritten wikilink, got:\n{index_disk}"
    );

    // Safe delete moves contained .md pages to .rain/trash/ and removes directories + metadata.
    vault.delete_folder(&studio, false).unwrap();
    assert!(!tmp.path().join("Studio").exists());
    assert!(vault.list_folders().unwrap().is_empty());
    let trash_entries: Vec<_> = fs::read_dir(tmp.path().join(".rain/trash"))
        .unwrap()
        .collect();
    assert_eq!(trash_entries.len(), 1);
    assert!(vault.read_page("Studio/Projects/Rain.md").is_err());

    // Permanent delete removes directory immediately without trashing.
    let temp_folder = FolderPath::new("Temp").unwrap();
    vault
        .create_folder(temp_folder.clone(), None, None)
        .unwrap();
    vault
        .create_page(
            temp_folder.join_page("Scratch").unwrap(),
            None,
            Some("x".into()),
        )
        .unwrap();
    vault.delete_folder(&temp_folder, true).unwrap();
    assert!(!tmp.path().join("Temp").exists());
}

#[test]
fn calendar_cache_preferences_and_idempotent_meeting_notes() {
    use rain_core::{
        CalendarEvent, CalendarEventStatus, CalendarPreferences, CalendarProviderKind,
        CalendarSource,
    };

    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let sources = vec![
        CalendarSource {
            id: "icloud-work".into(),
            provider: CalendarProviderKind::AppleEventKit,
            account: "iCloud".into(),
            title: "Work".into(),
            color_hex: Some("#2563EB".into()),
            read_only: false,
            enabled: true,
        },
        CalendarSource {
            id: "gmail-personal".into(),
            provider: CalendarProviderKind::AppleEventKit,
            account: "Gmail".into(),
            title: "Personal".into(),
            color_hex: Some("#16A34A".into()),
            read_only: false,
            enabled: true,
        },
    ];
    let events = vec![
        CalendarEvent {
            uid: "ev-standup@2026-12-21T15:00:00Z".into(),
            event_id: "ev-standup".into(),
            calendar_id: "icloud-work".into(),
            calendar_title: "Work".into(),
            account: "iCloud".into(),
            color_hex: Some("#2563EB".into()),
            title: "Design Review: v2".into(),
            start_at: "2026-12-21T15:00:00Z".into(),
            end_at: "2026-12-21T15:30:00Z".into(),
            all_day: false,
            location: Some("Zoom".into()),
            url: Some("https://example.com/meet".into()),
            notes: None,
            status: CalendarEventStatus::Confirmed,
            linked_page: None,
        },
        CalendarEvent {
            uid: "ev-standup@2026-12-22T15:00:00Z".into(),
            event_id: "ev-standup".into(),
            calendar_id: "icloud-work".into(),
            calendar_title: "Work".into(),
            account: "iCloud".into(),
            color_hex: Some("#2563EB".into()),
            title: "Design Review: v2".into(),
            start_at: "2026-12-22T15:00:00Z".into(),
            end_at: "2026-12-22T15:30:00Z".into(),
            all_day: false,
            location: Some("Zoom".into()),
            url: None,
            notes: None,
            status: CalendarEventStatus::Confirmed,
            linked_page: None,
        },
        CalendarEvent {
            uid: "ev-dentist@2026-12-21T19:00:00Z".into(),
            event_id: "ev-dentist".into(),
            calendar_id: "gmail-personal".into(),
            calendar_title: "Personal".into(),
            account: "Gmail".into(),
            color_hex: Some("#16A34A".into()),
            title: "Dentist".into(),
            start_at: "2026-12-21T19:00:00Z".into(),
            end_at: "2026-12-21T20:00:00Z".into(),
            all_day: false,
            location: None,
            url: None,
            notes: None,
            status: CalendarEventStatus::Confirmed,
            linked_page: None,
        },
    ];

    vault.replace_calendar_cache(&sources, &events).unwrap();
    assert_eq!(vault.list_calendars().unwrap().len(), 2);
    assert_eq!(
        vault.list_calendar_events(None, None, false).unwrap().len(),
        3
    );

    // Disable Gmail Personal calendar via .rain/calendar.json.
    let mut prefs = CalendarPreferences::default();
    prefs.disabled_calendar_ids.insert("gmail-personal".into());
    vault.save_calendar_preferences(&prefs).unwrap();
    assert_eq!(
        vault.list_calendar_events(None, None, false).unwrap().len(),
        2
    );
    assert_eq!(
        vault.list_calendar_events(None, None, true).unwrap().len(),
        3
    );

    // Create event note (sanitizes `:`) and confirm idempotency on second call.
    let note1 = vault
        .create_or_open_event_note("ev-standup@2026-12-21T15:00:00Z")
        .unwrap();
    assert_eq!(
        note1.path.as_str(),
        "Events/2026-12-21 - Design Review v2.md"
    );
    let note2 = vault
        .create_or_open_event_note("ev-standup@2026-12-21T15:00:00Z")
        .unwrap();
    assert_eq!(note1.path, note2.path);

    let linked_ev = vault
        .list_calendar_events(None, None, false)
        .unwrap()
        .into_iter()
        .find(|e| e.uid == "ev-standup@2026-12-21T15:00:00Z")
        .unwrap();
    assert_eq!(linked_ev.linked_page, Some(note1.path.clone()));

    // Verify frontmatter link survives deleting and rebuilding `.rain/index.db`.
    drop(vault);
    fs::remove_file(tmp.path().join(".rain/index.db")).unwrap();
    let mut reopened = Vault::open(tmp.path()).unwrap();
    reopened.replace_calendar_cache(&sources, &events).unwrap();
    let after_rebuild = reopened
        .list_calendar_events(None, None, false)
        .unwrap()
        .into_iter()
        .find(|e| e.uid == "ev-standup@2026-12-21T15:00:00Z")
        .unwrap();
    assert_eq!(after_rebuild.linked_page, Some(note1.path));
}

#[test]
fn daily_notes_preferences_idempotent_open_and_custom_folders() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    assert_eq!(vault.load_daily_preferences().folder, "Daily");
    assert_eq!(
        parse_daily_date("2026-12-29").unwrap().to_string(),
        "2026-12-29"
    );
    for bad in [
        "2026-1-1",
        "2026-02-30",
        "not-a-date",
        "2026-12-29T00:00:00",
    ] {
        assert!(parse_daily_date(bad).is_err(), "{bad} should fail");
    }

    let (page, created) = vault
        .open_or_create_daily_note(parse_daily_date("2026-12-29").unwrap())
        .unwrap();
    assert!(created);
    assert_eq!(page.path.as_str(), "Daily/2026-12-29.md");
    assert_eq!(page.title, "2026-12-29");
    assert!(tmp.path().join("Daily/2026-12-29.md").is_file());
    let first_disk = fs::read_to_string(tmp.path().join("Daily/2026-12-29.md")).unwrap();
    assert!(!first_disk.contains("<!--"), "{first_disk}");

    // Re-opening is idempotent and never rewrites the existing page.
    let edited = vault
        .write_raw_markdown(&page.path, "# 2026-12-29\n\nWrote something.\n", None)
        .unwrap();
    let edited_disk = fs::read_to_string(tmp.path().join("Daily/2026-12-29.md")).unwrap();
    let (again, created_again) = vault
        .open_or_create_daily_note(parse_daily_date("2026-12-29").unwrap())
        .unwrap();
    assert!(!created_again);
    assert_eq!(again.path, page.path);
    assert_eq!(again.rev, edited.rev);
    assert_eq!(again.blocks.len(), edited.blocks.len());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Daily/2026-12-29.md")).unwrap(),
        edited_disk
    );

    // Custom nested folder persists atomically in .rain/daily.json (0600 on Unix) and creates parents.
    vault
        .save_daily_preferences(&DailyNotesPreferences {
            folder: "Journal/Days".into(),
        })
        .unwrap();
    assert_eq!(vault.load_daily_preferences().folder, "Journal/Days");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(tmp.path().join(".rain/daily.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let (custom, custom_created) = vault
        .open_or_create_daily_note(parse_daily_date("2026-12-30").unwrap())
        .unwrap();
    assert!(custom_created);
    assert_eq!(custom.path.as_str(), "Journal/Days/2026-12-30.md");
    assert_eq!(custom.title, "2026-12-30");

    // Invalid preferences are rejected before touching disk.
    assert!(
        vault
            .save_daily_preferences(&DailyNotesPreferences {
                folder: "../escape".into(),
            })
            .is_err()
    );
    assert_eq!(vault.load_daily_preferences().folder, "Journal/Days");

    // Empty folder places daily notes at the vault root.
    vault
        .save_daily_preferences(&DailyNotesPreferences {
            folder: String::new(),
        })
        .unwrap();
    let (rooted, rooted_created) = vault
        .open_or_create_daily_note(parse_daily_date("2026-12-31").unwrap())
        .unwrap();
    assert!(rooted_created);
    assert_eq!(rooted.path.as_str(), "2026-12-31.md");

    // Preferences survive reopening the vault.
    drop(vault);
    let vault = Vault::open(tmp.path()).unwrap();
    assert_eq!(vault.load_daily_preferences().folder, "");
}

#[test]
fn trash_manifest_list_restore_conflict_copy_delete_and_empty() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let path = PagePath::new("Work/Note.md").unwrap();
    vault
        .create_page(
            path.clone(),
            Some("Trashed Note".into()),
            Some("original body".into()),
        )
        .unwrap();
    vault.delete_page(&path, false).unwrap();

    let items = vault.list_trash().unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.kind, TrashItemKind::Page);
    assert_eq!(item.original_path, "Work/Note.md");
    assert_eq!(item.title, "Trashed Note");
    assert!(item.size_bytes > 0);
    assert!(chrono::DateTime::parse_from_rfc3339(&item.deleted_at).is_ok());
    assert!(tmp.path().join(".rain/trash.json").is_file());
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join(".rain/trash.json")).unwrap())
            .unwrap();
    assert!(manifest.get(&item.id).is_some());

    // Recreate the destination; restoring without rename must refuse and preserve Trash.
    vault
        .create_page(
            path.clone(),
            Some("New Note".into()),
            Some("new body".into()),
        )
        .unwrap();
    let err = vault.restore_from_trash(&item.id, None, false).unwrap_err();
    assert!(matches!(err, VaultError::AlreadyExists(p) if p == path));
    assert_eq!(vault.list_trash().unwrap().len(), 1);
    assert!(tmp.path().join(".rain/trash").join(&item.id).is_file());

    let restored = vault.restore_from_trash(&item.id, None, true).unwrap();
    assert_eq!(restored.kind, TrashItemKind::Page);
    assert_eq!(restored.restored_path, "Work/Note (restored).md");
    let page = restored.page.expect("restored page payload");
    assert_eq!(page.title, "Trashed Note");
    assert_eq!(page.path.as_str(), "Work/Note (restored).md");
    assert!(restored.spreadsheet.is_none());
    assert!(tmp.path().join("Work/Note (restored).md").is_file());
    assert!(vault.list_trash().unwrap().is_empty());
    assert!(
        vault
            .read_page_by_path(&PagePath::new("Work/Note (restored).md").unwrap())
            .is_ok()
    );

    // Second conflict picks the " (restored 2)" suffix.
    vault.delete_page(&path, false).unwrap();
    let second_id = vault.list_trash().unwrap()[0].id.clone();
    vault
        .create_page(path.clone(), Some("New Note".into()), None)
        .unwrap();
    let restored2 = vault.restore_from_trash(&second_id, None, true).unwrap();
    assert_eq!(restored2.restored_path, "Work/Note (restored 2).md");
    assert!(tmp.path().join("Work/Note (restored 2).md").is_file());

    // Destination override creates parent folders and restores there.
    let third = PagePath::new("Scratch/Third.md").unwrap();
    vault
        .create_page(third.clone(), Some("Third".into()), Some("move me".into()))
        .unwrap();
    vault.delete_page(&third, false).unwrap();
    let third_id = vault
        .list_trash()
        .unwrap()
        .into_iter()
        .find(|i| i.original_path == "Scratch/Third.md")
        .unwrap()
        .id;
    let overridden = vault
        .restore_from_trash(&third_id, Some("Archive/Deep/Third.md"), false)
        .unwrap();
    assert_eq!(overridden.restored_path, "Archive/Deep/Third.md");
    assert!(tmp.path().join("Archive/Deep/Third.md").is_file());
    assert!(
        vault
            .list_folders()
            .unwrap()
            .iter()
            .any(|f| f.path.as_str() == "Archive/Deep")
    );

    // Permanently delete one Trash item.
    let doomed = PagePath::new("Doomed.md").unwrap();
    vault
        .create_page(doomed.clone(), Some("Doomed".into()), None)
        .unwrap();
    vault.delete_page(&doomed, false).unwrap();
    let doomed_id = vault.list_trash().unwrap()[0].id.clone();
    vault.delete_trash_item(&doomed_id).unwrap();
    assert!(vault.list_trash().unwrap().is_empty());
    assert!(matches!(
        vault.delete_trash_item(&doomed_id).unwrap_err(),
        VaultError::NotFound(_)
    ));

    // Empty Trash permanently removes every remaining Page and clears trash.json.
    for name in ["One.md", "Two.md"] {
        let p = PagePath::new(name).unwrap();
        vault
            .create_page(p.clone(), None, Some("bye".into()))
            .unwrap();
        vault.delete_page(&p, false).unwrap();
    }
    assert_eq!(vault.empty_trash().unwrap(), 2);
    assert!(vault.list_trash().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(tmp.path().join(".rain/trash.json")).unwrap(),
        "{}"
    );
    assert_eq!(vault.empty_trash().unwrap(), 0);

    // Permanent delete bypasses Trash.
    let gone = PagePath::new("Gone.md").unwrap();
    vault.create_page(gone.clone(), None, None).unwrap();
    vault.delete_page(&gone, true).unwrap();
    assert!(vault.list_trash().unwrap().is_empty());
}

#[test]
fn trash_rejects_traversal_ids_and_restores_legacy_files_without_manifest() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let trash_dir = tmp.path().join(".rain/trash");
    fs::create_dir_all(&trash_dir).unwrap();
    fs::write(
        trash_dir.join("20240102T030405Z-Legacy__Old__Note.md"),
        "# Ignored Heading\n\nlegacy body\n",
    )
    .unwrap();
    fs::write(
        trash_dir.join("20240101T000000Z-Old__Book.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Sheet1\n@rows 0\n",
    )
    .unwrap();
    fs::write(trash_dir.join(".DS_Store"), "junk").unwrap();
    fs::write(trash_dir.join(".rain-tmp-1.md"), "junk").unwrap();
    fs::write(trash_dir.join("notes.txt"), "junk").unwrap();

    let items = vault.list_trash().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, "20240102T030405Z-Legacy__Old__Note.md");
    assert_eq!(items[0].kind, TrashItemKind::Page);
    assert_eq!(items[0].original_path, "Legacy/Old/Note.md");
    assert_eq!(items[0].title, "Note");
    assert_eq!(items[0].deleted_at, "2024-01-02T03:04:05+00:00");
    assert_eq!(items[1].id, "20240101T000000Z-Old__Book.sheet");
    assert_eq!(items[1].kind, TrashItemKind::Spreadsheet);
    assert_eq!(items[1].original_path, "Old/Book.sheet");
    assert_eq!(items[1].title, "Book");
    assert_eq!(items[1].deleted_at, "2024-01-01T00:00:00+00:00");

    // Restoring a legacy Page creates its original folder and reindexes it.
    let restored = vault.restore_from_trash(&items[0].id, None, false).unwrap();
    assert_eq!(restored.restored_path, "Legacy/Old/Note.md");
    assert!(tmp.path().join("Legacy/Old/Note.md").is_file());
    assert_eq!(
        fs::read_to_string(tmp.path().join("Legacy/Old/Note.md")).unwrap(),
        "# Ignored Heading\n\nlegacy body\n"
    );
    assert_eq!(
        vault
            .read_page_by_path(&PagePath::new("Legacy/Old/Note.md").unwrap())
            .unwrap()
            .title,
        "Ignored Heading"
    );
    // Hidden/temp/unmanaged files are untouched by empty_trash.
    vault.empty_trash().unwrap();
    assert!(trash_dir.join(".DS_Store").is_file());
    assert!(trash_dir.join(".rain-tmp-1.md").is_file());
    assert!(trash_dir.join("notes.txt").is_file());
    assert!(!trash_dir.join("20240101T000000Z-Old__Book.sheet").exists());

    // Traversal/hidden ids are rejected for restore and permanent delete.
    for bad in [
        "",
        ".hidden.md",
        "../escape.md",
        "a/b.md",
        "a\\b.md",
        "..md",
        "foo..md",
    ] {
        assert!(
            matches!(
                vault.restore_from_trash(bad, None, false).unwrap_err(),
                VaultError::InvalidTrashId(_)
            ),
            "restore should reject {bad:?}"
        );
        assert!(
            matches!(
                vault.delete_trash_item(bad).unwrap_err(),
                VaultError::InvalidTrashId(_)
            ),
            "delete should reject {bad:?}"
        );
    }
}

#[test]
fn attachments_save_read_list_and_safety() {
    use rain_core::{AttachmentPath, MAX_ATTACHMENT_BYTES};

    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    // Empty and oversized bytes, and Pages/Spreadsheet names, are rejected.
    assert!(matches!(
        vault.save_attachment("empty.png", &[]).unwrap_err(),
        VaultError::InvalidAttachment(_)
    ));
    let too_big = vec![0u8; MAX_ATTACHMENT_BYTES + 1];
    assert!(matches!(
        vault.save_attachment("big.png", &too_big).unwrap_err(),
        VaultError::AttachmentTooLarge { .. }
    ));
    assert!(matches!(
        vault.save_attachment("note.md", b"# hi").unwrap_err(),
        VaultError::InvalidAttachment(_)
    ));
    assert!(matches!(
        vault
            .save_attachment("budget.sheet", b"@sheet")
            .unwrap_err(),
        VaultError::InvalidAttachment(_)
    ));

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-data";
    let first = vault
        .save_attachment("../../My Screenshot.PNG", PNG)
        .unwrap();
    assert!(
        first
            .path
            .as_str()
            .starts_with("attachments/My-Screenshot-")
    );
    assert!(first.path.as_str().ends_with(".png"));
    assert_eq!(first.mime_type, "image/png");
    assert!(first.is_image);
    assert_eq!(first.size_bytes, PNG.len() as u64);
    assert_eq!(
        first.markdown_snippet(),
        format!("![{}]({})", first.path.file_stem(), first.path.as_str())
    );

    // Identical bytes never overwrite the first upload.
    let second = vault.save_attachment("My Screenshot.PNG", PNG).unwrap();
    assert_ne!(first.path, second.path);

    // Empty name with PNG magic defaults to attachment.png.
    let defaulted = vault.save_attachment("", PNG).unwrap();
    assert!(
        defaulted
            .path
            .as_str()
            .starts_with("attachments/attachment-")
    );
    assert!(defaulted.path.as_str().ends_with(".png"));

    // Non-image PDF uses standard link snippet and MIME.
    let pdf = vault
        .save_attachment("Report.PDF", b"%PDF-1.4 test")
        .unwrap();
    assert!(!pdf.is_image);
    assert_eq!(pdf.mime_type, "application/pdf");
    assert_eq!(
        pdf.markdown_snippet(),
        format!("[{}]({})", pdf.path.file_name(), pdf.path.as_str())
    );

    let (bytes, info) = vault.read_attachment(&first.path).unwrap();
    assert_eq!(bytes, PNG);
    assert_eq!(info, first);

    let listed = vault.list_attachments().unwrap();
    assert_eq!(listed.len(), 4);
    let mut expected = vec![
        first.path.clone(),
        second.path.clone(),
        defaulted.path.clone(),
        pdf.path.clone(),
    ];
    expected.sort();
    assert_eq!(
        listed.iter().map(|a| a.path.clone()).collect::<Vec<_>>(),
        expected
    );

    // Missing attachment reports NotFound.
    let missing = AttachmentPath::new("attachments/missing.png").unwrap();
    assert!(matches!(
        vault.read_attachment(&missing).unwrap_err(),
        VaultError::NotFound(_)
    ));

    // Attachments directory does not break page/folder listings.
    vault
        .create_page(
            PagePath::new("Note.md").unwrap(),
            Some("Note".into()),
            Some("Body".into()),
        )
        .unwrap();
    assert!(
        vault
            .list_pages(None)
            .unwrap()
            .iter()
            .any(|p| p.path.as_str() == "Note.md")
    );
    assert!(
        vault
            .list_folders()
            .unwrap()
            .iter()
            .any(|f| f.path.as_str() == "attachments")
    );

    // Symlinks escaping the vault are rejected on read and omitted from listings.
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.png");
        fs::write(&secret, b"secret-bytes").unwrap();
        let link = tmp.path().join("attachments").join("escape.png");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let link_path = AttachmentPath::new("attachments/escape.png").unwrap();
        assert!(matches!(
            vault.read_attachment(&link_path).unwrap_err(),
            VaultError::InvalidAttachment(_)
        ));
        assert!(
            !vault
                .list_attachments()
                .unwrap()
                .iter()
                .any(|a| a.path.as_str() == "attachments/escape.png")
        );
    }
}
#[test]
fn folder_delete_records_manifest_entries_for_pages_and_spreadsheets() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let team = FolderPath::new("Team").unwrap();
    vault.create_folder(team.clone(), None, None).unwrap();
    let one = PagePath::new("Team/One.md").unwrap();
    let two = PagePath::new("Team/Deep/Two.md").unwrap();
    let sheet = SpreadsheetPath::new("Team/Budget.sheet").unwrap();
    vault
        .create_page(one.clone(), Some("Page One".into()), Some("one".into()))
        .unwrap();
    vault
        .create_page(two.clone(), Some("Page Two".into()), Some("two".into()))
        .unwrap();
    vault.create_spreadsheet(&sheet, Some("Sheet1")).unwrap();

    vault.delete_folder(&team, false).unwrap();
    let items = vault.list_trash().unwrap();
    assert_eq!(items.len(), 3);
    let find = |original: &str| {
        items
            .iter()
            .find(|item| item.original_path == original)
            .unwrap_or_else(|| panic!("missing trash item for {original}"))
    };
    assert_eq!(find("Team/One.md").kind, TrashItemKind::Page);
    assert_eq!(find("Team/One.md").title, "Page One");
    assert_eq!(find("Team/Deep/Two.md").title, "Page Two");
    assert_eq!(find("Team/Budget.sheet").kind, TrashItemKind::Spreadsheet);
    assert_eq!(find("Team/Budget.sheet").title, "Budget");

    // Restoring one item recreates the folder tree and leaves the others in Trash.
    let id = find("Team/Deep/Two.md").id.clone();
    let restored = vault.restore_from_trash(&id, None, false).unwrap();
    assert_eq!(restored.restored_path, "Team/Deep/Two.md");
    assert!(tmp.path().join("Team/Deep/Two.md").is_file());
    assert_eq!(vault.list_trash().unwrap().len(), 2);
}

#[test]
fn tags_index_filters_todos_and_rebuilds() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let plan = PagePath::new("Work/Plan.md").unwrap();
    let other = PagePath::new("Work/Other.md").unwrap();
    let workshop = PagePath::new("Workshop.md").unwrap();

    vault
        .create_page(
            plan.clone(),
            Some("Plan".into()),
            Some(
                "---\ntags:\n- work\n- rain/app\n---\n\n# Plan\n\nShip #work/rain and #urgent.\n\n- [ ] Review #release\n- [ ] Write docs\n".into(),
            ),
        )
        .unwrap();
    vault
        .create_page(
            other.clone(),
            Some("Other".into()),
            Some("---\ntag: work\n---\n\n- [ ] Call vendor\n".into()),
        )
        .unwrap();
    vault
        .create_page(
            workshop.clone(),
            Some("Workshop".into()),
            Some("Body #workshop\n\n- [ ] Book room\n".into()),
        )
        .unwrap();

    let tags = vault.list_tags().unwrap();
    assert_eq!(tags[0].tag, "work");
    assert_eq!(tags[0].count, 2);
    let names: Vec<&str> = tags.iter().map(|t| t.tag.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "work",
            "rain/app",
            "release",
            "urgent",
            "work/rain",
            "workshop"
        ]
    );
    assert_eq!(tags[1].count, 1);

    let work_pages: Vec<String> = vault
        .list_pages_filtered(None, Some("work"))
        .unwrap()
        .into_iter()
        .map(|p| p.path.as_str().to_owned())
        .collect();
    assert_eq!(work_pages, vec!["Work/Other.md", "Work/Plan.md"]);
    assert_eq!(
        vault
            .list_pages_filtered(None, Some("#WORK"))
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        vault
            .list_pages_filtered(None, Some("workshop"))
            .unwrap()
            .into_iter()
            .map(|p| p.path.as_str().to_owned())
            .collect::<Vec<_>>(),
        vec!["Workshop.md"]
    );
    let nested = vault
        .list_pages_filtered(Some("Work"), Some("work/rain"))
        .unwrap();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].path, plan);
    assert!(
        vault
            .list_pages_filtered(None, Some("work/rain"))
            .unwrap()
            .iter()
            .all(|p| p.path == plan)
    );
    assert!(
        vault
            .list_pages_filtered(None, Some("missing"))
            .unwrap()
            .is_empty()
    );
    assert!(
        vault
            .list_pages_filtered(None, Some("bad//tag"))
            .unwrap()
            .is_empty()
    );

    let open_work = vault
        .list_todos_filtered(TodoFilter::Open, None, Some("work"))
        .unwrap();
    assert_eq!(open_work.len(), 3);
    assert!(open_work.iter().all(|t| t.page_path != workshop));
    let nested_todos = vault
        .list_todos_filtered(TodoFilter::All, None, Some("work/rain"))
        .unwrap();
    assert_eq!(nested_todos.len(), 2);
    assert!(nested_todos.iter().all(|t| t.page_path == plan));
    assert!(
        vault
            .list_todos_filtered(TodoFilter::All, None, Some("missing"))
            .unwrap()
            .is_empty()
    );

    // Rewriting clears old tags for that page.
    vault
        .write_raw_markdown(&other, "# Other\n\nNow #ops only.\n", None)
        .unwrap();
    let work_after_rewrite = vault.list_pages_filtered(None, Some("work")).unwrap();
    assert_eq!(work_after_rewrite.len(), 1);
    assert_eq!(work_after_rewrite[0].path, plan);
    assert!(vault.list_tags().unwrap().iter().any(|t| t.tag == "ops"));

    // Deleting removes its tags from the index.
    vault.delete_page(&plan, true).unwrap();
    let tag_names: Vec<String> = vault
        .list_tags()
        .unwrap()
        .into_iter()
        .map(|t| t.tag)
        .collect();
    assert!(!tag_names.contains(&"rain/app".to_owned()));
    assert!(!tag_names.contains(&"work/rain".to_owned()));
    assert_eq!(
        tag_names,
        vec!["ops", "workshop"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
    );

    // Removing the disposable index and reopening rebuilds identical tags.
    let before = vault.list_tags().unwrap();
    let pages_before: Vec<String> = vault
        .list_pages_filtered(None, Some("work"))
        .unwrap()
        .into_iter()
        .map(|p| p.path.as_str().to_owned())
        .collect();
    drop(vault);
    fs::remove_dir_all(tmp.path().join(".rain")).unwrap();
    let mut reopened = Vault::open(tmp.path()).unwrap();
    assert_eq!(reopened.list_tags().unwrap(), before);
    assert_eq!(
        reopened
            .list_pages_filtered(None, Some("work"))
            .unwrap()
            .into_iter()
            .map(|p| p.path.as_str().to_owned())
            .collect::<Vec<_>>(),
        pages_before
    );
    // Re-adding the deleted page restores its tags after rebuild.
    reopened
        .create_page(
            plan,
            Some("Plan".into()),
            Some("---\ntags: [work, rain/app]\n---\n\nShip #work/rain.\n".into()),
        )
        .unwrap();
    assert!(
        reopened
            .list_tags()
            .unwrap()
            .iter()
            .any(|t| t.tag == "rain/app")
    );
}

#[test]
fn templates_render_substitute_custom_frontmatter_and_list() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    // A missing templates folder lists cleanly as empty.
    assert!(vault.list_templates().unwrap().is_empty());
    assert_eq!(
        vault.load_template_preferences(),
        TemplatePreferences::default()
    );

    let templates_dir = tmp.path().join("Templates");
    fs::create_dir_all(templates_dir.join("Work")).unwrap();
    let raw_template = "---\nid: template-id\ntitle: Template Title\ncreated: 2000-01-01T00:00:00Z\nupdated: 2000-01-01T00:00:00Z\n# keep this comment\nstatus: draft-{{date}}\ntags: [meeting, {{weekday}}]\n---\n\n# {{ title }}\n\nPrepared for {{Title}} on {{ DATE }} ({{weekday}}) at {{time}} / {{ datetime }}.\n\nUnknown {{unknown}} stays.\n";
    fs::write(templates_dir.join("Meeting Note.md"), raw_template).unwrap();
    fs::write(templates_dir.join("Work/One on One.md"), "# 1:1\n").unwrap();

    let vars = TemplateVars {
        title: "Kickoff".into(),
        date: "2026-12-30".into(),
        time: "09:30".into(),
        datetime: "2026-12-30 09:30".into(),
        weekday: "Wednesday".into(),
    };
    let rendered = render_template(
        "{{title}} / {{ Title }} / {{DATE}} / {{ date }} / {{time}} / {{datetime}} / {{weekday}} / {{other}}",
        &vars,
    );
    assert_eq!(
        rendered,
        "Kickoff / Kickoff / 2026-12-30 / 2026-12-30 / 09:30 / 2026-12-30 09:30 / Wednesday / {{other}}"
    );

    let listed = vault.list_templates().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].name, "Meeting Note");
    assert_eq!(listed[0].path.as_str(), "Templates/Meeting Note.md");
    assert_eq!(listed[0].title, "Template Title");
    assert_eq!(listed[1].name, "Work/One on One");
    assert_eq!(listed[1].path.as_str(), "Templates/Work/One on One.md");

    let template_path = PagePath::new("Templates/Meeting Note.md").unwrap();
    let dest = PagePath::new("Meetings/Kickoff.md").unwrap();
    let page = vault
        .create_page_from_template(
            dest.clone(),
            &template_path,
            Some("Kickoff".into()),
            Some(vars.clone()),
        )
        .unwrap();
    assert_eq!(page.path, dest);
    assert_eq!(page.title, "Kickoff");
    assert_eq!(page.rev, PageRevision::new(1));
    let id = page.frontmatter.id.clone().unwrap();
    assert_ne!(id, "template-id");
    assert_eq!(page.frontmatter.title.as_deref(), Some("Kickoff"));
    assert_ne!(
        page.frontmatter.created.as_deref(),
        Some("2000-01-01T00:00:00Z")
    );
    assert_ne!(
        page.frontmatter.updated.as_deref(),
        Some("2000-01-01T00:00:00Z")
    );
    assert_eq!(
        page.frontmatter.extra.get("status").map(String::as_str),
        Some("draft-2026-12-30")
    );
    let tags = page.frontmatter.extra.get("tags").unwrap();
    assert!(tags.contains("meeting"), "{tags}");
    assert!(tags.contains("Wednesday"), "{tags}");
    let disk = fs::read_to_string(tmp.path().join("Meetings/Kickoff.md")).unwrap();
    assert!(disk.contains("# keep this comment"), "{disk}");
    assert!(
        disk.contains(
            "Prepared for Kickoff on 2026-12-30 (Wednesday) at 09:30 / 2026-12-30 09:30."
        ),
        "{disk}"
    );
    assert!(disk.contains("Unknown {{unknown}} stays."), "{disk}");
    assert!(!disk.contains("<!--"), "{disk}");
    assert!(!disk.contains("template-id"), "{disk}");

    // Default variables fill from local now using the explicit title.
    let second_dest = PagePath::new("Meetings/Standup.md").unwrap();
    let second = vault
        .create_page_from_template(second_dest, &template_path, Some("Standup".into()), None)
        .unwrap();
    assert_eq!(second.title, "Standup");
    let second_disk = fs::read_to_string(tmp.path().join("Meetings/Standup.md")).unwrap();
    assert!(
        second_disk.contains("Prepared for Standup on "),
        "{second_disk}"
    );
    assert!(!second_disk.contains("{{ DATE }}"));

    // Existing destination is refused and a missing template reports NotFound.
    assert!(matches!(
        vault.create_page_from_template(
            PagePath::new("Meetings/Kickoff.md").unwrap(),
            &template_path,
            None,
            None,
        ),
        Err(VaultError::AlreadyExists(_))
    ));
    assert!(matches!(
        vault.create_page_from_template(
            PagePath::new("Meetings/Missing.md").unwrap(),
            &PagePath::new("Templates/Nope.md").unwrap(),
            None,
            None,
        ),
        Err(VaultError::NotFound(_))
    ));

    // Preferences persist atomically with 0600 permissions on Unix.
    let prefs = TemplatePreferences {
        folder: "Templates".into(),
        daily_template: Some("Templates/Meeting Note.md".into()),
        event_template: None,
    };
    vault.save_template_preferences(&prefs).unwrap();
    assert_eq!(vault.load_template_preferences(), prefs);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(tmp.path().join(".rain/templates.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert!(
        vault
            .save_template_preferences(&TemplatePreferences {
                folder: "../escape".into(),
                ..TemplatePreferences::default()
            })
            .is_err()
    );
    assert!(
        vault
            .save_template_preferences(&TemplatePreferences {
                daily_template: Some("../escape.md".into()),
                ..TemplatePreferences::default()
            })
            .is_err()
    );
}

#[test]
fn daily_and_event_templates_apply_with_fallback_and_event_uid() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let templates_dir = tmp.path().join("Templates");
    fs::create_dir_all(&templates_dir).unwrap();
    fs::write(
        templates_dir.join("Daily.md"),
        "---\ntags: [daily, journal]\nstatus: open-{{date}}\n---\n\n# {{title}}\n\nDate: {{date}}\nWeekday: {{weekday}}\n",
    )
    .unwrap();
    fs::write(
        templates_dir.join("Event.md"),
        "---\ncalendar_event_uid: stale-uid\ntags: [meeting]\nstatus: planned\n---\n\n# {{title}}\n\nEvent on {{date}} ({{weekday}})\n\n- [ ] Prep\n",
    )
    .unwrap();

    vault
        .save_template_preferences(&TemplatePreferences {
            folder: "Templates".into(),
            daily_template: Some("Templates/Daily.md".into()),
            event_template: Some("Templates/Event.md".into()),
        })
        .unwrap();

    let date = parse_daily_date("2026-12-30").unwrap();
    let (daily, created) = vault.open_or_create_daily_note(date).unwrap();
    assert!(created);
    assert_eq!(daily.path.as_str(), "Daily/2026-12-30.md");
    assert_eq!(daily.title, "2026-12-30");
    assert_eq!(
        daily.frontmatter.extra.get("status").map(String::as_str),
        Some("open-2026-12-30")
    );
    assert!(
        daily
            .frontmatter
            .extra
            .get("tags")
            .unwrap()
            .contains("daily")
    );
    let daily_disk = fs::read_to_string(tmp.path().join("Daily/2026-12-30.md")).unwrap();
    assert!(daily_disk.contains("# 2026-12-30"), "{daily_disk}");
    assert!(daily_disk.contains("Date: 2026-12-30"), "{daily_disk}");
    assert!(daily_disk.contains("Weekday: Wednesday"), "{daily_disk}");
    assert!(!daily_disk.contains("{{"), "{daily_disk}");

    let sources = vec![CalendarSource {
        id: "cal".into(),
        provider: rain_core::CalendarProviderKind::AppleEventKit,
        account: "iCloud".into(),
        title: "Work".into(),
        color_hex: Some("#112233".into()),
        read_only: false,
        enabled: true,
    }];
    let make_event = |uid: &str, title: &str, start_at: &str| CalendarEvent {
        uid: uid.into(),
        event_id: uid.split('@').next().unwrap_or(uid).into(),
        calendar_id: "cal".into(),
        calendar_title: "Work".into(),
        account: "iCloud".into(),
        color_hex: None,
        title: title.into(),
        start_at: start_at.into(),
        end_at: start_at.into(),
        all_day: false,
        location: None,
        url: None,
        notes: None,
        status: CalendarEventStatus::Confirmed,
        linked_page: None,
    };
    let events = vec![
        make_event(
            "ev-1@2026-12-21T15:00:00Z",
            "Design Review",
            "2026-12-21T15:00:00Z",
        ),
        make_event(
            "ev-2@2026-12-22T15:00:00Z",
            "Fallback Check",
            "2026-12-22T15:00:00Z",
        ),
    ];
    vault.replace_calendar_cache(&sources, &events).unwrap();

    let note = vault
        .create_or_open_event_note("ev-1@2026-12-21T15:00:00Z")
        .unwrap();
    assert_eq!(note.title, "Design Review");
    assert_eq!(
        note.frontmatter
            .extra
            .get("calendar_event_uid")
            .map(String::as_str),
        Some("ev-1@2026-12-21T15:00:00Z")
    );
    assert!(
        note.frontmatter
            .extra
            .get("tags")
            .unwrap()
            .contains("meeting")
    );
    assert_eq!(
        note.frontmatter.extra.get("status").map(String::as_str),
        Some("planned")
    );
    let local_date = chrono::DateTime::parse_from_rfc3339("2026-12-21T15:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Local)
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    let event_disk = fs::read_to_string(tmp.path().join(note.path.as_str())).unwrap();
    assert!(
        event_disk.contains(&format!("Event on {local_date}")),
        "{event_disk}"
    );
    assert!(!event_disk.contains("stale-uid"), "{event_disk}");
    let linked = vault
        .list_calendar_events(None, None, false)
        .unwrap()
        .into_iter()
        .find(|event| event.uid == "ev-1@2026-12-21T15:00:00Z")
        .unwrap();
    assert_eq!(linked.linked_page, Some(note.path.clone()));

    // Deleting the configured templates falls back to the normal built-in notes.
    fs::remove_file(templates_dir.join("Daily.md")).unwrap();
    fs::remove_file(templates_dir.join("Event.md")).unwrap();
    let next_date = parse_daily_date("2026-12-31").unwrap();
    let (fallback_daily, _) = vault.open_or_create_daily_note(next_date).unwrap();
    assert_eq!(fallback_daily.title, "2026-12-31");
    let fallback_disk = fs::read_to_string(tmp.path().join("Daily/2026-12-31.md")).unwrap();
    assert!(!fallback_disk.contains("Weekday:"), "{fallback_disk}");
    let fallback_event = vault
        .create_or_open_event_note("ev-2@2026-12-22T15:00:00Z")
        .unwrap();
    assert_eq!(fallback_event.title, "Fallback Check");
    let fallback_event_disk =
        fs::read_to_string(tmp.path().join(fallback_event.path.as_str())).unwrap();
    assert!(
        fallback_event_disk.contains("**When:**"),
        "{fallback_event_disk}"
    );
    assert!(
        fallback_event_disk.contains("calendar_event_uid: ev-2@2026-12-22T15:00:00Z"),
        "{fallback_event_disk}"
    );
}

#[test]
fn query_pages_filters_columns_sorts_and_limits() {
    use rain_core::{FilterOp, PageQuery, PropertyFilter};

    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let pages = [
        (
            "Work/Active/Alpha.md",
            "---\ntitle: Alpha\ntags: [project, work/active]\nstatus: active\ndue: 2026-02-01\nsummary: Launch checklist\ncreated: 2026-01-01\nupdated: 2026-02-10\n---\n\n# Alpha\n",
        ),
        (
            "Work/Active/Beta.md",
            "---\ntitle: Beta\ntags: [project]\nstatus: paused\ndue: 2026-03-01\nsummary: RAIN roadmap notes\ncreated: 2026-01-02\nupdated: 2026-02-20\n---\n\n# Beta\n",
        ),
        (
            "Work/Done/Gamma.md",
            "---\ntitle: Gamma\ntags: [project]\nstatus: archived\nsummary: finished\ncreated: 2026-01-03\nupdated: 2026-03-05\n---\n\n# Gamma\n",
        ),
        (
            "Personal/Delta.md",
            "---\ntitle: Delta\ntags: [personal]\nstatus: active\nsummary: home list\nupdated: 2026-01-15\n---\n\n# Delta\n",
        ),
        (
            "Root.md",
            "---\ntitle: Root\nstatus: active\n---\n\n#project notes\n",
        ),
    ];
    for (path, content) in pages {
        let page_path = PagePath::new(path).unwrap();
        vault.write_raw_markdown(&page_path, content, None).unwrap();
    }

    // Folder + tag + equality filter.
    let active = vault
        .query_pages(&PageQuery {
            folder: Some("work".into()),
            tag: Some("project".into()),
            filters: vec![PropertyFilter {
                key: "status".into(),
                op: FilterOp::Eq,
                value: "ACTIVE".into(),
            }],
            columns: vec!["status".into(), "due".into()],
            ..PageQuery::default()
        })
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].path.as_str(), "Work/Active/Alpha.md");
    assert_eq!(active[0].title, "Alpha");
    assert_eq!(active[0].folder.as_deref(), Some("Work/Active"));
    assert!(active[0].tags.contains(&"project".to_owned()));
    assert!(active[0].tags.contains(&"work/active".to_owned()));
    assert_eq!(active[0].updated_at, "2026-02-10");
    assert_eq!(
        active[0].properties.get("status").map(String::as_str),
        Some("active")
    );
    assert_eq!(
        active[0].properties.get("due").map(String::as_str),
        Some("2026-02-01")
    );
    assert_eq!(
        active[0].properties.get("summary").map(String::as_str),
        Some("Launch checklist")
    );

    // Inequality keeps pages without the property too.
    let not_active_work = vault
        .query_pages(&PageQuery {
            folder: Some("Work/Active".into()),
            filters: vec![PropertyFilter {
                key: "status".into(),
                op: FilterOp::NotEq,
                value: "active".into(),
            }],
            ..PageQuery::default()
        })
        .unwrap();
    assert_eq!(not_active_work.len(), 1);
    assert_eq!(not_active_work[0].title, "Beta");

    // Contains is case-insensitive.
    let roadmap = vault
        .query_pages(&PageQuery {
            filters: vec![PropertyFilter {
                key: "Summary".into(),
                op: FilterOp::Contains,
                value: "rain".into(),
            }],
            ..PageQuery::default()
        })
        .unwrap();
    assert_eq!(roadmap.len(), 1);
    assert_eq!(roadmap[0].title, "Beta");

    // Inline tags are searchable too.
    let inline_tag = vault
        .query_pages(&PageQuery {
            tag: Some("project".into()),
            ..PageQuery::default()
        })
        .unwrap();
    assert_eq!(inline_tag.len(), 4);
    assert!(inline_tag.iter().any(|row| row.path.as_str() == "Root.md"));

    // Sort by property, then deterministic limit.
    let sorted = vault
        .query_pages(&PageQuery {
            sort_by: Some("updated".into()),
            sort_desc: true,
            limit: Some(2),
            ..PageQuery::default()
        })
        .unwrap();
    assert_eq!(sorted.len(), 2);
    assert_eq!(sorted[0].title, "Gamma");
    assert_eq!(sorted[1].title, "Beta");

    let by_title = vault
        .query_pages(&PageQuery {
            sort_by: Some("title".into()),
            limit: Some(2),
            ..PageQuery::default()
        })
        .unwrap();
    assert_eq!(
        by_title
            .iter()
            .map(|row| row.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Alpha", "Beta"]
    );
}

#[test]
fn build_graph_nodes_edges_tags_degrees_and_unresolved_targets() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let alpha = PagePath::new("Alpha.md").unwrap();
    vault
        .create_page(
            alpha.clone(),
            Some("Alpha".into()),
            Some(
                "---\ntags: [project, work/rain]\n---\n\n# Alpha\n\n[[Beta]] and [[Beta|Alias]] plus [[Ghost]] and [[ghost]].\n"
                    .to_owned(),
            ),
        )
        .unwrap();

    let beta = PagePath::new("Work/Beta.md").unwrap();
    vault
        .create_page(
            beta.clone(),
            Some("Beta".into()),
            Some("---\ntags: [project/sub]\n---\n\n# Beta\n\nBack to [[Alpha]].\n".to_owned()),
        )
        .unwrap();

    let graph = vault.build_graph().unwrap();
    let node_ids: Vec<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        node_ids,
        vec!["Alpha.md", "Work/Beta.md", "unresolved:ghost"]
    );

    let alpha_node = graph.nodes.iter().find(|n| n.id == "Alpha.md").unwrap();
    assert_eq!(alpha_node.path, Some(alpha.clone()));
    assert_eq!(alpha_node.title, "Alpha");
    assert_eq!(alpha_node.folder, None);
    assert_eq!(alpha_node.tags, vec!["project", "work/rain"]);
    assert!(!alpha_node.unresolved);
    assert_eq!(alpha_node.degree, 3);

    let beta_node = graph.nodes.iter().find(|n| n.id == "Work/Beta.md").unwrap();
    assert_eq!(beta_node.folder.as_deref(), Some("Work"));
    assert_eq!(beta_node.tags, vec!["project/sub"]);
    assert_eq!(beta_node.degree, 2);

    let ghost = graph
        .nodes
        .iter()
        .find(|n| n.id == "unresolved:ghost")
        .unwrap();
    assert!(ghost.unresolved);
    assert_eq!(ghost.path, None);
    assert_eq!(ghost.title, "Ghost");
    assert_eq!(ghost.folder, None);
    assert!(ghost.tags.is_empty());
    assert_eq!(ghost.degree, 1);

    let mut edges: Vec<(&str, &str, bool)> = graph
        .edges
        .iter()
        .map(|e| (e.source.as_str(), e.target.as_str(), e.resolved))
        .collect();
    edges.sort();
    assert_eq!(
        edges,
        vec![
            ("Alpha.md", "Work/Beta.md", true),
            ("Alpha.md", "unresolved:ghost", false),
            ("Work/Beta.md", "Alpha.md", true),
        ]
    );

    // Deterministic across repeated rebuilds and after reopening the index.
    assert_eq!(vault.build_graph().unwrap(), graph);
    drop(vault);
    let reopened = Vault::open(tmp.path()).unwrap();
    assert_eq!(reopened.build_graph().unwrap(), graph);
}
