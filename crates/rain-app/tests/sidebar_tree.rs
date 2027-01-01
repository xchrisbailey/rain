//! The sidebar mounts only the rows near its viewport; these cover what that puts at risk.

mod common;

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use rain_app::app::{ActiveView, DropTarget, RainApp, SettingsTab};
use rain_app::ui::sidebar::{DEFAULT_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH};
use rain_core::{AppSettings, ConnectionMode, PagePath, ThemeMode, ThemePreset};
use rune::{Key, KeyEvent, Mods, Runtime};

const DT: f64 = 1.0 / 60.0;
const FOLDERS: usize = 6;
const PAGES_PER_FOLDER: usize = 60;

fn page_path(folder: usize, page: usize) -> String {
    format!("Area {folder}/Sub/Note {folder}-{page:02}.md")
}

struct Started {
    rt: Runtime<RainApp>,
    // Dropped last, after the server that watches it.
    _tokio: std::sync::Arc<tokio::runtime::Runtime>,
    _vault: tempfile::TempDir,
}

fn start() -> Started {
    let mut files = vec![("Root.md".to_owned(), "# Root\n\ntext\n".to_owned())];
    for folder in 0..FOLDERS {
        for page in 0..PAGES_PER_FOLDER {
            files.push((
                page_path(folder, page),
                format!("# Note {folder}-{page}\n\ntext\n"),
            ));
        }
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let vault = tempfile::TempDir::new().unwrap();
    let app = common::start_at(
        vault.path(),
        &files,
        &[],
        AppSettings::default(),
        common::TestOptions::default(),
    );
    let mut started = Started {
        rt: app.rt,
        _tokio: app.tokio_rt,
        _vault: vault,
    };
    settle(&mut started.rt);
    started
}

fn settle(rt: &mut Runtime<RainApp>) {
    for _ in 0..4 {
        rt.frame(DT);
    }
    rt.settle_all();
}

fn pump_until(rt: &mut Runtime<RainApp>, label: &str, pred: impl Fn(&RainApp) -> bool) {
    common::pump_until_with(rt, label, Duration::from_secs(5), pred);
}

fn scroll_to(rt: &mut Runtime<RainApp>, y: f64) {
    rt.update(|_, tx| tx.scroll_to_instant_f64("sidebar-scroll", 0.0, y));
    settle(rt);
}

fn offset(rt: &Runtime<RainApp>) -> f64 {
    rt.scroll_offset_f64("sidebar-scroll").unwrap().1
}

fn rect(rt: &Runtime<RainApp>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn mounted_pages(rt: &Runtime<RainApp>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter_map(|e| Some(e.key?.strip_prefix("sidebar-page-")?.to_owned()))
        .collect()
}

#[test]
fn long_tree_mounts_few_rows_and_scrolling_reaches_every_one() {
    let mut app = start();
    let rt = &mut app.rt;
    rt.enable_key_warnings();
    let max = rt.scroll_max_f64("sidebar-scroll").unwrap().1;

    let mut seen = BTreeSet::new();
    let mut y = 0.0;
    while y < max + 200.0 {
        scroll_to(rt, y);
        let mounted = mounted_pages(rt);
        assert!(mounted.len() < 80, "{} rows mounted at {y}", mounted.len());
        seen.extend(mounted);
        y += 200.0;
    }
    assert_eq!(seen.len(), FOLDERS * PAGES_PER_FOLDER + 1);
    // Estimated heights match laid-out ones, so the scroll bar never shifts on the way down.
    let end = rt.scroll_max_f64("sidebar-scroll").unwrap().1;
    assert!((end - max).abs() < 1.0, "scroll range moved {max} -> {end}");
    assert!(rect(rt, "sidebar-recent-header").is_none());
    assert!(rect(rt, "sidebar-workspace-header").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
    assert!(
        rt.key_warnings().is_none_or(<[String]>::is_empty),
        "{:?}",
        rt.key_warnings()
    );
}

#[test]
fn row_far_down_opens_and_keeps_its_actions() {
    let mut app = start();
    let rt = &mut app.rt;
    let max = rt.scroll_max_f64("sidebar-scroll").unwrap().1;
    scroll_to(rt, max - 260.0);
    let target = page_path(5, 50);
    assert!(rect(rt, &format!("sidebar-page-{target}")).is_some());

    rt.click(&format!("sidebar-page-{target}"));
    pump_until(rt, "far page open", |app| {
        app.doc.as_ref().is_some_and(|d| d.path.as_str() == target)
    });
    settle(rt);
    assert!((offset(rt) - (max - 260.0)).abs() < 4.0, "opening scrolled");

    let row_y_before_rename = rect(rt, &format!("sidebar-page-{target}")).unwrap()[1];
    rt.click(&format!("sidebar-item-more-{target}"));
    settle(rt);
    rt.click("sidebar-menu-item-pin");
    settle(rt);
    assert!(rt.state.pinned_pages.contains(&target));

    rt.click(&format!("sidebar-item-more-{target}"));
    settle(rt);
    rt.click("sidebar-menu-item-rename");
    settle(rt);
    assert!(rect(rt, "rename-modal").is_some());
    assert!(
        (rect(rt, &format!("sidebar-page-{target}")).unwrap()[1] - row_y_before_rename).abs() < 1.0,
        "opening rename modal should not jump tree rows"
    );
    rt.update(|app, _| {
        let (_, edit) = app.renaming_item.as_mut().expect("rename modal open");
        edit.replace_text("Area 5/Sub/Renamed.md");
    });
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    pump_until(rt, "renamed", |app| {
        app.pages
            .iter()
            .any(|p| p.path.as_str() == "Area 5/Sub/Renamed.md")
    });
    settle(rt);
    assert!(rect(rt, "sidebar-page-Area 5/Sub/Renamed.md").is_some());
    assert!(rect(rt, &format!("sidebar-page-{target}")).is_none());
}

#[test]
fn visible_rows_stay_put_when_the_tree_changes_above_them() {
    let mut app = start();
    let rt = &mut app.rt;
    scroll_to(rt, 3000.0);
    let key = mounted_pages(rt)
        .into_iter()
        .map(|p| format!("sidebar-page-{p}"))
        .find(|k| rect(rt, k).is_some_and(|r| r[1] > 420.0 && r[1] < 600.0))
        .expect("a row in view");
    let before = rect(rt, &key).unwrap()[1];
    let add_page = |rt: &mut Runtime<RainApp>, path: &str| {
        rt.update(|app, _| {
            let mut page = app.pages[0].clone();
            page.path = PagePath::new(path).unwrap();
            app.pages.insert(0, page);
        });
        settle(rt);
    };

    add_page(rt, "AAA.md");
    assert!((rect(rt, &key).unwrap()[1] - before).abs() < 1.0);
    rt.update(|app, _| app.toggle_folder_collapsed("Area 0"));
    settle(rt);
    assert!((rect(rt, &key).unwrap()[1] - before).abs() < 1.0);

    // At the very top a new first row shows instead of scrolling out of sight.
    scroll_to(rt, 0.0);
    add_page(rt, "AAB.md");
    assert!(offset(rt) < 1.0);
    assert!(rect(rt, "sidebar-page-AAB.md").is_some());

    rt.click("sidebar-folder-Area 0");
    settle(rt);
    assert!(rect(rt, "sidebar-folder-Area 0/Sub").is_some());
    rt.click("sidebar-folder-Area 0");
    settle(rt);
    assert!(rect(rt, "sidebar-folder-Area 0/Sub").is_none());
}

#[test]
fn drag_survives_its_row_unmounting_and_drops_on_a_far_folder() {
    let mut app = start();
    let rt = &mut app.rt;
    let row = rect(rt, "sidebar-page-Root.md").expect("root row");
    let (x, y) = (row[0] + 40.0, row[1] + 10.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 20.0, y + 4.0);
    rt.frame(DT);

    let view = rect(rt, "sidebar-scroll").expect("viewport");
    let middle = view[1] + view[3] * 0.5;
    rt.pointer_move(x, middle);
    let in_view = |rt: &Runtime<RainApp>| {
        rect(rt, "sidebar-folder-Area 5")
            .filter(|r| r[1] > view[1] + 60.0 && r[1] + r[3] < view[1] + view[3] - 60.0)
    };
    for _ in 0..400 {
        if in_view(rt).is_some() {
            break;
        }
        rt.wheel_xy(x, middle, 0.0, -50.0);
        rt.frame(DT);
    }
    let folder = in_view(rt).expect("scrolled to the last folder");
    assert!(rect(rt, "sidebar-page-Root.md").is_none());

    let (fx, fy) = (folder[0] + 50.0, folder[1] + 12.0);
    rt.pointer_move(fx, fy);
    rt.frame(DT);
    assert!(
        matches!(&rt.state.drag_over_target, Some(DropTarget::Folder(f)) if f.as_str() == "Area 5")
    );
    rt.pointer_up(fx, fy);
    pump_until(rt, "page moved", |app| {
        app.pages
            .iter()
            .any(|p| p.path.as_str() == "Area 5/Root.md")
    });
    assert!(rt.state.drag_over_target.is_none());
}

#[test]
fn rows_are_derived_again_only_when_the_listing_changes() {
    let mut app = start();
    let rt = &mut app.rt;
    rt.update(|app, _| app.open_page("Root.md"));
    pump_until(rt, "page open", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Root.md")
    });
    settle(rt);
    let tree = |rt: &Runtime<RainApp>| rt.state.sidebar_tree.get(&rt.state);

    let before = tree(rt);
    rt.update(|app, _| {
        let doc = app.doc.as_mut().unwrap();
        doc.title_edit.replace_text("Typed");
    });
    rt.frame(DT);
    assert!(Rc::ptr_eq(&before, &tree(rt)));

    // A reload that brings nothing new, as the echo of a save does, keeps the rows too.
    rt.update(|app, _| app.refresh_pages());
    for _ in 0..30 {
        rt.update(|app, _| {
            app.drain_messages();
        });
        rt.frame(DT);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(Rc::ptr_eq(&before, &tree(rt)));

    rt.update(|app, _| app.pages[0].open_todos += 3);
    rt.frame(DT);
    let after = tree(rt);
    assert!(!Rc::ptr_eq(&before, &after));
    assert_eq!(after.open_todos, before.open_todos + 3);
}

fn right_click(rt: &mut Runtime<RainApp>, key: &str) {
    let r = rect(rt, key).unwrap_or_else(|| panic!("missing element {key}"));
    let (x, y) = (r[0] + r[2] * 0.4, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.frame(DT);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
}

#[test]
fn sidebar_cleanup_menus_right_click_inactive_rows_inbox_dedupe_and_tags() {
    let vault = tempfile::TempDir::new().unwrap();
    let app = common::start_at(
        vault.path(),
        &[
            ("Inbox.md", "# Inbox\n\n- [ ] Triage\n"),
            ("Work/Inbox.md", "# Work Inbox\n\nFolder inbox stays.\n"),
            ("Work/Alpha.md", "# Alpha\n\n#focus\n"),
            ("Work/Beta.md", "# Beta\n\nInactive target.\n"),
            (
                "Work/Plan.sheet",
                "# rain-spreadsheet 1\n\n@sheet Main\nA\t1\n",
            ),
        ],
        &[],
        AppSettings::default(),
        common::TestOptions::default(),
    );
    let mut rt = app.rt;
    let _tokio = app.tokio_rt;
    settle(&mut rt);

    // Header deduplication: no duplicate quick-search button, compact + create menu works.
    assert!(rect(&rt, "sidebar-quick-search-btn").is_none());
    assert!(rect(&rt, "sidebar-new-page").is_none());
    assert!(rect(&rt, "sidebar-create-btn").is_some());
    assert!(rect(&rt, "sidebar-search-btn").is_some());
    rt.click("sidebar-create-btn");
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-create-new-page").is_some());
    assert!(rect(&rt, "sidebar-create-new-spreadsheet").is_some());
    assert!(rect(&rt, "sidebar-create-from-template").is_some());
    // Dismiss create menu with Escape.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-create-menu").is_none());

    // Root Inbox.md is deduplicated from PAGES, while Work/Inbox.md stays visible,
    // and PAGES header hides when there are 0 displayed root pages.
    assert!(rect(&rt, "sidebar-page-Inbox.md").is_none());
    assert!(rect(&rt, "sidebar-pages-header").is_none());
    assert!(rect(&rt, "sidebar-page-Work/Inbox.md").is_some());

    // When dragging over root, PAGES header appears as the drop target.
    rt.update(|app, _| app.drag_over_target = Some(DropTarget::Root));
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-pages-header").is_some());
    rt.update(|app, _| app.drag_over_target = None);
    settle(&mut rt);

    // TAGS sits below FOLDERS and is collapsed by default; WORKSPACE is collapsible.
    pump_until(&mut rt, "tags loaded", |app| !app.tags.is_empty());
    settle(&mut rt);
    let folders_y = rect(&rt, "sidebar-folders-header").unwrap()[1];
    let tags_y = rect(&rt, "sidebar-tags-header").unwrap()[1];
    assert!(
        tags_y > folders_y,
        "TAGS ({tags_y}) should sit below FOLDERS ({folders_y})"
    );
    assert!(rect(&rt, "sidebar-tag-focus").is_none());
    rt.click("sidebar-tags-header");
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-tag-focus").is_some());
    rt.click("sidebar-tags-header");
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-tag-focus").is_none());

    assert!(rect(&rt, "sidebar-nav-graph").is_some());
    assert!(rect(&rt, "sidebar-nav-views").is_some());
    rt.click("sidebar-workspace-header");
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-nav-graph").is_none());
    rt.click("sidebar-workspace-header");
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-nav-graph").is_some());

    // Open Alpha so Beta is inactive, then right-click Beta to act on it without opening it!
    rt.click("sidebar-page-Work/Alpha.md");
    pump_until(&mut rt, "alpha open", |app| {
        app.doc
            .as_ref()
            .is_some_and(|d| d.path.as_str() == "Work/Alpha.md")
    });
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-item-more-Work/Alpha.md").is_some());
    assert!(rect(&rt, "sidebar-item-more-Work/Beta.md").is_none());

    right_click(&mut rt, "sidebar-page-Work/Beta.md");
    assert!(rect(&rt, "sidebar-item-menu").is_some());
    rt.click("sidebar-menu-item-pin");
    settle(&mut rt);
    assert!(rt.state.pinned_pages.iter().any(|p| p == "Work/Beta.md"));
    assert_eq!(
        rt.state.doc.as_ref().map(|d| d.path.as_str()),
        Some("Work/Alpha.md"),
        "right-clicking and pinning an inactive row should not open it"
    );

    // Right-clicking an inactive row and choosing Rename opens the jump-free modal.
    let alpha_y_before = rect(&rt, "sidebar-page-Work/Alpha.md").unwrap()[1];
    right_click(&mut rt, "sidebar-page-Work/Beta.md");
    rt.click("sidebar-menu-item-rename");
    settle(&mut rt);
    assert!(rect(&rt, "rename-modal").is_some());
    assert!(
        (rect(&rt, "sidebar-page-Work/Alpha.md").unwrap()[1] - alpha_y_before).abs() < 1.0,
        "rename modal must not shift the sidebar tree"
    );
    rt.update(|app, _| {
        let (_, edit) = app.renaming_item.as_mut().unwrap();
        edit.replace_text("Work/Beta Renamed.md");
    });
    rt.click("rename-modal-submit");
    pump_until(&mut rt, "inactive row renamed", |app| {
        app.pages
            .iter()
            .any(|p| p.path.as_str() == "Work/Beta Renamed.md")
    });
    assert_eq!(
        rt.state.doc.as_ref().map(|d| d.path.as_str()),
        Some("Work/Alpha.md")
    );

    // Right-click a folder to access New Page, New Spreadsheet, New Subfolder, Edit Folder.
    right_click(&mut rt, "sidebar-folder-Work");
    assert!(rect(&rt, "sidebar-folder-menu").is_some());
    assert!(rect(&rt, "sidebar-menu-folder-new-page").is_some());
    assert!(rect(&rt, "sidebar-menu-folder-new-spreadsheet").is_some());
    assert!(rect(&rt, "sidebar-menu-folder-new-subfolder").is_some());
    assert!(rect(&rt, "sidebar-menu-folder-edit").is_some());
    rt.click("sidebar-menu-folder-new-subfolder");
    settle(&mut rt);
    assert!(rect(&rt, "folder-modal").is_some());
    assert!(
        rt.overflow_warnings().is_empty(),
        "{:?}",
        rt.overflow_warnings()
    );
}

#[test]
fn sidebar_resize_clamps_persists_and_stays_clean_across_themes_and_narrow_windows() {
    let vault = tempfile::TempDir::new().unwrap();
    let app = common::start_at(
        vault.path(),
        &[("Welcome.md", "# Welcome\n\nBody\n")],
        &[],
        AppSettings::default(),
        common::TestOptions::default(),
    );
    let mut rt = app.rt;
    let _tokio = app.tokio_rt;
    settle(&mut rt);

    assert_eq!(rt.state.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
    assert!((rect(&rt, "sidebar-frame").unwrap()[2] - DEFAULT_SIDEBAR_WIDTH).abs() < 1.0);

    // Drag right by +60px -> 300px and persist to settings.json.
    let h = rect(&rt, "sidebar-resize-handle").expect("resize handle");
    let (hx, hy) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_move(hx + 60.0, hy);
    rt.frame(DT);
    rt.pointer_up(hx + 60.0, hy);
    settle(&mut rt);
    assert!((rt.state.sidebar_width - 300.0).abs() <= 1.0);
    assert_eq!(rt.state.settings.sidebar_width, Some(300));

    // Clamp to max (340) and min (200).
    let h = rect(&rt, "sidebar-resize-handle").unwrap();
    let (hx, hy) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(hx, hy);
    rt.pointer_move(hx + 200.0, hy);
    rt.pointer_up(hx + 200.0, hy);
    settle(&mut rt);
    assert_eq!(rt.state.sidebar_width, MAX_SIDEBAR_WIDTH);

    let h = rect(&rt, "sidebar-resize-handle").unwrap();
    let (hx, hy) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(hx, hy);
    rt.pointer_move(hx - 300.0, hy);
    rt.pointer_up(hx - 300.0, hy);
    settle(&mut rt);
    assert_eq!(rt.state.sidebar_width, MIN_SIDEBAR_WIDTH);

    // Reset back to default.
    rt.update(|app, _| app.reset_sidebar_width());
    settle(&mut rt);
    assert_eq!(rt.state.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
    assert_eq!(rt.state.settings.sidebar_width, None);

    // Check every theme preset (including floating Sunshower/Cloudberry/Greenhouse) in Light & Dark
    // at standard (1280x820) and narrow (760x560) window widths.
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        for &preset in ThemePreset::ALL {
            rt.update(move |app, _| {
                app.set_theme(mode);
                app.set_theme_preset(preset);
            });
            settle(&mut rt);
            assert!(
                rt.overflow_warnings().is_empty(),
                "overflow at 1280x820 {mode:?} {preset:?}: {:?}",
                rt.overflow_warnings()
            );
        }
    }

    let narrow_vault = tempfile::TempDir::new().unwrap();
    let narrow_app = common::start_at(
        narrow_vault.path(),
        &[("Welcome.md", "# Welcome\n\nBody\n")],
        &[],
        AppSettings::default(),
        common::TestOptions {
            size: (760.0, 560.0),
            ..common::TestOptions::default()
        },
    );
    let mut narrow_rt = narrow_app.rt;
    let _narrow_tokio = narrow_app.tokio_rt;
    settle(&mut narrow_rt);
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        for &preset in ThemePreset::ALL {
            narrow_rt.update(move |app, _| {
                app.set_theme(mode);
                app.set_theme_preset(preset);
            });
            settle(&mut narrow_rt);
            assert!(
                narrow_rt.overflow_warnings().is_empty(),
                "overflow at 760x560 {mode:?} {preset:?}: {:?}",
                narrow_rt.overflow_warnings()
            );
        }
    }
}

#[test]
fn sidebar_footer_shows_status_only_when_remote_or_offline_and_settings_shows_vault_info() {
    let vault = tempfile::TempDir::new().unwrap();
    let app = common::start_at(
        vault.path(),
        &[
            ("One.md", "# One\n"),
            ("Two.md", "# Two\n"),
            (
                "Budget.sheet",
                "# rain-spreadsheet 1\n\n@sheet Main\nA\t1\n",
            ),
        ],
        &[],
        AppSettings::default(),
        common::TestOptions::default(),
    );
    let mut rt = app.rt;
    let _tokio = app.tokio_rt;
    settle(&mut rt);

    // Local + Live: compact footer, no status pill, clicking Settings opens Vault tab with counts + Reveal.
    let footer_rect = rect(&rt, "sidebar-footer").expect("footer");
    assert!(
        footer_rect[3] <= 44.0,
        "footer should be compact ~36px, got {}",
        footer_rect[3]
    );
    assert!(rect(&rt, "sidebar-connection-status").is_none());
    rt.click("sidebar-settings-btn");
    settle(&mut rt);
    assert_eq!(
        rt.state.settings_modal.as_ref().map(|m| m.active_tab),
        Some(SettingsTab::Vault)
    );
    let count_text = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("settings-vault-count"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert!(
        count_text.contains("pages") && count_text.contains("sheet"),
        "{count_text}"
    );
    assert!(rect(&rt, "settings-reveal-vault-btn").is_some());
    rt.update(|app, _| app.close_settings_modal());
    settle(&mut rt);

    // Remote mode: shows quiet Remote pill, clicking Settings opens Connection tab.
    rt.update(|app, _| {
        app.connection.mode = ConnectionMode::Remote;
        app.connection.ws_connected = true;
    });
    settle(&mut rt);
    assert!(rect(&rt, "sidebar-connection-status").is_some());
    rt.click("sidebar-settings-btn");
    settle(&mut rt);
    assert_eq!(
        rt.state.settings_modal.as_ref().map(|m| m.active_tab),
        Some(SettingsTab::Connection)
    );
    assert!(rt.state.active_view != ActiveView::Trash);
}
