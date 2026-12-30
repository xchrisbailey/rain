use std::fs;
use std::time::Duration;

use rain_core::{
    CellAssignment, CellAssignments, CellRef, EditBatch, EditOp, FolderPath, PagePath, SearchHit,
    SpreadsheetPath, SpreadsheetRevision, Vault, VaultItemPath,
};
use tempfile::TempDir;

fn set_cell(sheet: &str, cell: &str, value: &str) -> EditBatch {
    EditBatch {
        base_rev: SpreadsheetRevision::new(0),
        allow_changed_results: false,
        ops: vec![EditOp::SetCells {
            sheet: sheet.to_owned(),
            cells: CellAssignments(vec![CellAssignment {
                cell: CellRef::parse_a1(cell).unwrap(),
                value: value.to_owned().into(),
                kept: None,
            }]),
        }],
        origin: None,
    }
}

fn set_cells(sheet: &str, values: &[(&str, &str)]) -> EditBatch {
    EditBatch {
        base_rev: SpreadsheetRevision::new(0),
        allow_changed_results: false,
        ops: vec![EditOp::SetCells {
            sheet: sheet.to_owned(),
            cells: CellAssignments(
                values
                    .iter()
                    .map(|(cell, value)| CellAssignment {
                        cell: CellRef::parse_a1(cell).unwrap(),
                        value: (*value).to_owned().into(),
                        kept: None,
                    })
                    .collect(),
            ),
        }],
        origin: None,
    }
}

fn edit_from(
    vault: &mut Vault,
    path: &SpreadsheetPath,
    mut batch: EditBatch,
) -> rain_core::EditSpreadsheetResponse {
    batch.base_rev = vault.read_spreadsheet_overview(path).unwrap().rev;
    vault.edit_spreadsheet(path, &batch).unwrap()
}

#[test]
fn links_resolve_pages_first_then_sheets_and_rename_keeps_forms() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let page = PagePath::new("Budget.md").unwrap();
    vault
        .create_page(page.clone(), Some("Budget".into()), Some("page".into()))
        .unwrap();
    let sheet = SpreadsheetPath::new("Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Sheet1")).unwrap();
    edit_from(&mut vault, &sheet, set_cell("Sheet1", "A1", "100"));

    // Plain name picks the Page, explicit .sheet picks the Spreadsheet.
    assert_eq!(
        vault.resolve_link("Budget").unwrap(),
        Some(VaultItemPath::Page(page.clone()))
    );
    assert_eq!(
        vault.resolve_link("Budget.sheet").unwrap(),
        Some(VaultItemPath::Spreadsheet(sheet.clone()))
    );
    assert_eq!(
        vault.resolve_link("budget").unwrap(),
        Some(VaultItemPath::Page(page.clone()))
    );
    assert_eq!(
        vault.resolve_link("budget.SHEET").unwrap(),
        Some(VaultItemPath::Spreadsheet(sheet.clone()))
    );

    let referrer = PagePath::new("Referrer.md").unwrap();
    vault
        .create_page(
            referrer.clone(),
            Some("Referrer".into()),
            Some(
                "---\nid: keep-me\ncustom: verbatim\n---\nSee [[Budget]] and [[Budget.sheet|this month]].\n\nKeep `[[Budget.sheet]]` literal.\n\n```md\n[[Budget.sheet]]\n```\n".into(),
            ),
        )
        .unwrap();

    let sheet_backlinks = vault
        .backlinks_to(&VaultItemPath::Spreadsheet(sheet.clone()))
        .unwrap();
    assert_eq!(sheet_backlinks.len(), 1);
    assert_eq!(sheet_backlinks[0].source_path, referrer);
    let page_backlinks = vault.backlinks(&page).unwrap();
    assert_eq!(page_backlinks.len(), 1);

    // Rename the Spreadsheet while a Page still owns the plain name.
    let renamed = SpreadsheetPath::new("Finances.sheet").unwrap();
    vault.rename_spreadsheet(&sheet, &renamed, None).unwrap();
    let text = fs::read_to_string(tmp.path().join("Referrer.md")).unwrap();
    assert!(text.contains("[[Budget]]"));
    assert!(text.contains("[[Finances.sheet|this month]]"));
    assert!(text.contains("custom: verbatim"));
    assert!(text.contains("Keep `[[Budget.sheet]]` literal."));
    assert!(text.contains("```md\n[[Budget.sheet]]\n```"));
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(renamed.clone()))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(sheet))
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn plain_links_pick_sheets_only_without_pages_and_follow_creation_order() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let early = PagePath::new("Early.md").unwrap();
    vault
        .create_page(early.clone(), None, Some("link to [[Later]]".into()))
        .unwrap();
    assert_eq!(vault.resolve_link("Later").unwrap(), None);

    let later = SpreadsheetPath::new("Later.sheet").unwrap();
    vault.create_spreadsheet(&later, None).unwrap();
    assert_eq!(
        vault.resolve_link("Later").unwrap(),
        Some(VaultItemPath::Spreadsheet(later.clone()))
    );
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(later.clone()))
            .unwrap()
            .len(),
        1
    );

    // A Page with the same name created later takes over the plain link.
    let later_page = PagePath::new("Later.md").unwrap();
    vault
        .create_page(later_page.clone(), None, Some("now a page".into()))
        .unwrap();
    assert_eq!(
        vault.resolve_link("Later").unwrap(),
        Some(VaultItemPath::Page(later_page.clone()))
    );
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(later.clone()))
            .unwrap()
            .len(),
        0
    );
    assert_eq!(vault.backlinks(&later_page).unwrap().len(), 1);
    // Explicit .sheet still means the Spreadsheet.
    assert_eq!(
        vault.resolve_link("Later.sheet").unwrap(),
        Some(VaultItemPath::Spreadsheet(later.clone()))
    );
}

#[test]
fn renaming_a_sheet_adds_explicit_sheet_form_when_plain_name_would_hit_a_page() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    let sheet = SpreadsheetPath::new("Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, None).unwrap();
    let referrer = PagePath::new("Referrer.md").unwrap();
    vault
        .create_page(
            referrer.clone(),
            None,
            Some("See [[Budget]] and [[Budget|numbers]]".into()),
        )
        .unwrap();
    assert_eq!(
        vault.resolve_link("Budget").unwrap(),
        Some(VaultItemPath::Spreadsheet(sheet.clone()))
    );

    // After rename, a Page named Finances would steal plain [[Finances]].
    let blocker = PagePath::new("Finances.md").unwrap();
    vault
        .create_page(blocker, None, Some("page".into()))
        .unwrap();
    let renamed = SpreadsheetPath::new("Finances.sheet").unwrap();
    vault.rename_spreadsheet(&sheet, &renamed, None).unwrap();

    let text = fs::read_to_string(tmp.path().join("Referrer.md")).unwrap();
    assert!(text.contains("[[Finances.sheet]]"), "got: {text}");
    assert!(text.contains("[[Finances.sheet|numbers]]"), "got: {text}");
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(renamed))
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn folder_rename_updates_sheet_links_and_preserves_folder_form() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let work = FolderPath::new("Work").unwrap();
    let archive = FolderPath::new("Archive").unwrap();
    vault.create_folder(work.clone(), None, None).unwrap();
    let sheet = SpreadsheetPath::new("Work/Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, None).unwrap();

    let root = PagePath::new("Root.md").unwrap();
    vault
        .create_page(
            root.clone(),
            None,
            Some("[[Work/Budget]] / [[work/budget.sheet|alias]] / [[Budget.sheet]]".into()),
        )
        .unwrap();
    vault.rename_folder(&work, &archive, true).unwrap();
    let text = fs::read_to_string(tmp.path().join("Root.md")).unwrap();
    assert!(text.contains("[[Archive/Budget]]"), "got: {text}");
    assert!(
        text.contains("[[Archive/Budget.sheet|alias]]"),
        "got: {text}"
    );
    assert!(text.contains("[[Budget.sheet]]"), "got: {text}");
    let moved = SpreadsheetPath::new("Archive/Budget.sheet").unwrap();
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(moved))
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn links_and_todos_inside_cells_create_no_backlinks_or_todos() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let target = PagePath::new("Target.md").unwrap();
    vault
        .create_page(target.clone(), None, Some("page".into()))
        .unwrap();
    let sheet = SpreadsheetPath::new("Notes.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Sheet1")).unwrap();
    edit_from(
        &mut vault,
        &sheet,
        set_cells(
            "Sheet1",
            &[
                ("A1", "[[Target]] and [[Target|alias]]"),
                ("A2", "- [ ] buy milk"),
            ],
        ),
    );
    assert!(vault.backlinks(&target).unwrap().is_empty());
    assert!(
        vault
            .list_todos(rain_core::TodoFilter::All, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn search_finds_sheet_name_sheet_cells_and_updates_after_edit() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let page = PagePath::new("Notes.md").unwrap();
    vault
        .create_page(
            page.clone(),
            Some("Notes".into()),
            Some("Pages mention 2050 too".into()),
        )
        .unwrap();
    let sheet = SpreadsheetPath::new("Household/Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Spending")).unwrap();
    edit_from(
        &mut vault,
        &sheet,
        set_cells(
            "Spending",
            &[
                ("A1", "Category"),
                ("B1", "Amount"),
                ("A2", "Groceries"),
                ("B2", "1000"),
                ("C2", "=B2*2"),
            ],
        ),
    );

    // Name, Sheet name and displayed formula result all find the Spreadsheet.
    let by_name = vault.search("Budget", 10).unwrap();
    assert!(by_name.iter().any(
        |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet && h.kind == "spreadsheet")
    ));
    let by_sheet = vault.search("Spending", 10).unwrap();
    assert!(by_sheet.iter().any(
        |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet && h.sheet == "Spending")
    ));

    let by_value = vault.search("2000", 10).unwrap();
    let sheet_hit = by_value
        .iter()
        .find_map(|hit| match hit {
            SearchHit::Spreadsheet(h) if h.path == sheet => Some(h),
            _ => None,
        })
        .expect("displayed result hit");
    assert_eq!(sheet_hit.sheet, "Spending");
    assert_eq!(sheet_hit.cell, "C2");
    assert!(
        sheet_hit.row.contains("Groceries"),
        "row: {}",
        sheet_hit.row
    );
    assert!(sheet_hit.row.contains("2000"), "row: {}", sheet_hit.row);

    // A Page hit keeps its exact original JSON fields.
    let both = vault.search("2050", 10).unwrap();
    let page_hit = both
        .iter()
        .find(|hit| matches!(hit, SearchHit::Page(h) if h.path == page))
        .expect("page hit");
    let value = serde_json::to_value(page_hit).unwrap();
    let object = value.as_object().unwrap();
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["path", "title", "snippet", "score"]);
    assert_eq!(object["path"], "Notes.md");

    // Changing an input changes the displayed result that search finds.
    edit_from(&mut vault, &sheet, set_cell("Spending", "B2", "1500"));
    let updated = vault.search("3000", 10).unwrap();
    assert!(
        updated.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet && h.cell == "C2")
        )
    );
    let old = vault.search("2000", 10).unwrap();
    assert!(
        !old.iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet))
    );
}

#[test]
fn search_caps_hits_per_sheet_and_finds_damaged_and_failed_files() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let page = PagePath::new("Needle.md").unwrap();
    vault
        .create_page(
            page.clone(),
            Some("Needle".into()),
            Some("needle page".into()),
        )
        .unwrap();

    let big = SpreadsheetPath::new("Many.sheet").unwrap();
    vault.create_spreadsheet(&big, Some("Rows")).unwrap();
    let values: Vec<(String, String)> = (1..=80)
        .map(|row| (format!("A{row}"), format!("needle {row}")))
        .collect();
    let refs: Vec<(&str, &str)> = values
        .iter()
        .map(|(cell, value)| (cell.as_str(), value.as_str()))
        .collect();
    edit_from(&mut vault, &big, set_cells("Rows", &refs));

    let hits = vault.search("needle", 10).unwrap();
    let sheet_hits = hits
        .iter()
        .filter(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == big))
        .count();
    assert!(
        sheet_hits > 0 && sheet_hits <= 5,
        "sheet hits: {sheet_hits}"
    );
    assert!(
        hits.iter()
            .any(|hit| matches!(hit, SearchHit::Page(h) if h.path == page))
    );

    // A damaged file is still found by name.
    fs::write(
        tmp.path().join("Broken.sheet"),
        "# rain-spreadsheet 1\n\n@sheet Bad\n@rows 1\nbad\\q\n",
    )
    .unwrap();
    vault
        .resync_spreadsheets(&[SpreadsheetPath::new("Broken.sheet").unwrap()])
        .unwrap();
    let damaged = vault.search("Broken", 10).unwrap();
    assert!(
        damaged.iter().any(
            |hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path.as_str() == "Broken.sheet")
        )
    );

    // A file whose calculation fails is still found by its stored contents.
    vault.set_spreadsheet_calculation_timeout(Duration::from_millis(25));
    let slow = SpreadsheetPath::new("Slow.sheet").unwrap();
    vault.create_spreadsheet(&slow, Some("Sheet1")).unwrap();
    edit_from(
        &mut vault,
        &slow,
        set_cells(
            "Sheet1",
            &[
                ("A1", "Quarterly Report"),
                (
                    "A2",
                    "=SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)+SUMPRODUCT(A100:A900000,B100:B900000)",
                ),
            ],
        ),
    );
    let failed = vault.search("Quarterly", 10).unwrap();
    assert!(
        failed
            .iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == slow))
    );
    let formula = vault.search("SUMPRODUCT", 10).unwrap();
    assert!(
        formula
            .iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == slow))
    );
}

#[test]
fn index_rebuild_finds_everything_again_after_delete_or_old_version() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let sheet = SpreadsheetPath::new("Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Spending")).unwrap();
    edit_from(
        &mut vault,
        &sheet,
        set_cells("Spending", &[("A1", "Coffee"), ("B1", "=40+2")]),
    );
    drop(vault);

    // Deleting the index loses nothing.
    for suffix in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = fs::remove_file(tmp.path().join(".rain").join(suffix));
    }
    let vault = Vault::open(tmp.path()).unwrap();
    let found = vault.search("42", 10).unwrap();
    assert!(
        found
            .iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet))
    );
    assert!(
        vault
            .search("Spending", 10)
            .unwrap()
            .iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet))
    );
    drop(vault);

    // An older index version is discarded and rebuilt.
    {
        let conn = rusqlite::Connection::open(tmp.path().join(".rain/index.db")).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
    }
    let vault = Vault::open(tmp.path()).unwrap();
    let found = vault.search("Coffee", 10).unwrap();
    assert!(
        found
            .iter()
            .any(|hit| matches!(hit, SearchHit::Spreadsheet(h) if h.path == sheet))
    );
}

#[test]
fn deleting_and_trashing_a_sheet_updates_backlinks_and_search() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let sheet = SpreadsheetPath::new("Budget.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Sheet1")).unwrap();
    edit_from(&mut vault, &sheet, set_cell("Sheet1", "A1", "unique-value"));
    let referrer = PagePath::new("Referrer.md").unwrap();
    vault
        .create_page(referrer, None, Some("See [[Budget]]".into()))
        .unwrap();
    assert_eq!(
        vault
            .backlinks_to(&VaultItemPath::Spreadsheet(sheet.clone()))
            .unwrap()
            .len(),
        1
    );
    vault.delete_spreadsheet(&sheet, false).unwrap();
    assert!(
        vault.search("unique-value", 10).unwrap().is_empty()
            || vault
                .search("unique-value", 10)
                .unwrap()
                .iter()
                .all(|h| matches!(h, SearchHit::Page(_)))
    );
    // The link remains, but no longer resolves to the trashed sheet.
    assert_eq!(vault.resolve_link("Budget").unwrap(), None);

    // A Page created at the old name now takes over.
    let page = PagePath::new("Budget.md").unwrap();
    vault
        .create_page(page.clone(), None, Some("page".into()))
        .unwrap();
    assert_eq!(
        vault.resolve_link("Budget").unwrap(),
        Some(VaultItemPath::Page(page.clone()))
    );
    assert_eq!(vault.backlinks(&page).unwrap().len(), 1);
}

#[test]
fn search_ranks_exact_displayed_values_above_prefixes_and_formula_text() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let sheet = SpreadsheetPath::new("Numbers.sheet").unwrap();
    vault.create_spreadsheet(&sheet, Some("Data")).unwrap();
    edit_from(
        &mut vault,
        &sheet,
        set_cells(
            "Data",
            &[
                ("A1", "29007"),
                ("A2", "29000"),
                ("A3", "2900"),
                ("A4", "=2900+7"),
                ("A5", "=SUM(2900,1)"),
            ],
        ),
    );
    let hits = vault.search("2900", 10).unwrap();
    let sheet_hits: Vec<_> = hits
        .iter()
        .filter_map(|hit| match hit {
            SearchHit::Spreadsheet(h) if h.path == sheet => Some(h),
            _ => None,
        })
        .collect();
    assert!(!sheet_hits.is_empty());
    assert_eq!(
        sheet_hits[0].cell, "A3",
        "exact displayed value first: {sheet_hits:?}"
    );
    assert!(sheet_hits[0].row.starts_with("2900"));
    let formula_cells: Vec<&str> = sheet_hits
        .iter()
        .filter(|h| h.cell == "A4" || h.cell == "A5")
        .map(|h| h.cell.as_str())
        .collect();
    let displayed_prefix_cells: Vec<&str> = sheet_hits
        .iter()
        .filter(|h| h.cell == "A1" || h.cell == "A2")
        .map(|h| h.cell.as_str())
        .collect();
    assert_eq!(displayed_prefix_cells.len(), 2);
    assert!(!formula_cells.is_empty());
    let last_displayed = sheet_hits
        .iter()
        .rposition(|h| h.cell == "A1" || h.cell == "A2")
        .unwrap();
    let first_formula = sheet_hits
        .iter()
        .position(|h| h.cell == "A4" || h.cell == "A5")
        .unwrap();
    assert!(
        last_displayed < first_formula,
        "displayed values must rank above formula text: {sheet_hits:?}"
    );
}

#[test]
fn saving_a_page_resolves_only_its_links_and_title_changes_update_incoming() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();
    let old = PagePath::new("Old.md").unwrap();
    let referrer = PagePath::new("Referrer.md").unwrap();
    vault
        .create_page(old.clone(), Some("Original".into()), Some("x".into()))
        .unwrap();
    vault
        .create_page(
            referrer.clone(),
            Some("Referrer".into()),
            Some("See [[Original]] and [[Old]]".into()),
        )
        .unwrap();
    assert_eq!(vault.backlinks(&old).unwrap().len(), 2);

    // Same-identity content save still resolves the saved page's own links.
    let page = vault.read_page_by_path(&old).unwrap();
    let mut blocks = page.blocks;
    blocks.push(rain_core::Block {
        id: "new".into(),
        indent: 0,
        kind: rain_core::BlockKind::Paragraph {
            text: "Now links [[Referrer]]".into(),
        },
    });
    vault
        .write_page(&old, page.frontmatter, blocks, Some(page.rev))
        .unwrap();
    let outgoing = vault.outgoing_links(&old).unwrap();
    assert!(outgoing.iter().any(
        |link| link.target_raw == "Referrer" && link.resolved_path.as_ref() == Some(&referrer)
    ));

    // Changing the Page title re-resolves only links that could match old/new names.
    let saved = vault.read_page_by_path(&old).unwrap();
    let mut frontmatter = saved.frontmatter;
    frontmatter.title = Some("Renamed Title".into());
    vault
        .write_page(&old, frontmatter, saved.blocks, Some(saved.rev))
        .unwrap();
    let text = fs::read_to_string(tmp.path().join("Referrer.md")).unwrap();
    assert!(text.contains("[[Old]]"));
    assert_eq!(vault.backlinks(&old).unwrap().len(), 1);
}

#[test]
fn spreadsheet_name_and_cell_hits_show_one_entry_per_sheet_and_cell() {
    let tmp = TempDir::new().unwrap();
    let mut vault = Vault::open(tmp.path()).unwrap();

    // File name and Sheet name both match the query and point at the same first cell.
    let same = SpreadsheetPath::new("Budget.sheet").unwrap();
    vault.create_spreadsheet(&same, Some("Budget")).unwrap();
    edit_from(
        &mut vault,
        &same,
        set_cells("Budget", &[("A1", "Category")]),
    );
    let hits = vault.search("Budget", 20).unwrap();
    let matching: Vec<_> = hits
        .iter()
        .filter_map(|hit| match hit {
            SearchHit::Spreadsheet(h) if h.path == same => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(matching.len(), 1, "hits: {matching:?}");
    assert_eq!(matching[0].sheet, "Budget");
    assert_eq!(matching[0].cell, "A1");

    // A cell match at the same Sheet/cell as the name match is folded into the name entry.
    let cell_match = SpreadsheetPath::new("Planner.sheet").unwrap();
    vault
        .create_spreadsheet(&cell_match, Some("Sheet1"))
        .unwrap();
    edit_from(
        &mut vault,
        &cell_match,
        set_cells("Sheet1", &[("A1", "Planner total"), ("B1", "10")]),
    );
    let hits = vault.search("Planner", 20).unwrap();
    let matching: Vec<_> = hits
        .iter()
        .filter_map(|hit| match hit {
            SearchHit::Spreadsheet(h) if h.path == cell_match => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(matching.len(), 1, "hits: {matching:?}");
    assert_eq!(matching[0].sheet, "Sheet1");
    assert_eq!(matching[0].cell, "A1");
    assert!(
        matching[0].row.contains("Planner"),
        "row: {}",
        matching[0].row
    );
}

#[test]
fn imported_spreadsheet_cells_are_indexed_when_the_vault_is_opened_again() {
    let tmp = TempDir::new().unwrap();
    {
        let mut vault = Vault::open(tmp.path()).unwrap();
        vault.set_read_only_revisions(false);
        let path = SpreadsheetPath::new("Imported.sheet").unwrap();
        vault
            .import_spreadsheet(
                &path,
                "# rain-spreadsheet 1\n\n@sheet Data\n@rows 1\nItem\nWidgetxyz\n",
            )
            .unwrap();
        assert!(
            vault.spreadsheet_needs_full_index(&path).unwrap(),
            "a freshly imported Spreadsheet must owe its full index"
        );
    }
    let vault = Vault::open(tmp.path()).unwrap();
    let hits = vault.search("Widgetxyz", 10).unwrap();
    assert!(
        hits.iter().any(|hit| matches!(
            hit,
            SearchHit::Spreadsheet(hit) if hit.path.as_str() == "Imported.sheet" && hit.cell == "A2"
        )),
        "{hits:?}"
    );
}
