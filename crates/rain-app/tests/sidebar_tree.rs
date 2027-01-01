//! The sidebar mounts only the rows near its viewport; these cover what that puts at risk.

mod common;

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use rain_app::app::{DropTarget, RainApp};
use rain_core::{AppSettings, PagePath};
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
    assert!(rect(rt, "sidebar-recent-header").is_some());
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
    scroll_to(rt, max - 400.0);
    let target = page_path(5, 50);
    assert!(rect(rt, &format!("sidebar-page-{target}")).is_some());

    rt.click(&format!("sidebar-page-{target}"));
    pump_until(rt, "far page open", |app| {
        app.doc.as_ref().is_some_and(|d| d.path.as_str() == target)
    });
    settle(rt);
    assert!((offset(rt) - (max - 400.0)).abs() < 4.0, "opening scrolled");

    rt.click(&format!("sidebar-pin-btn-{target}"));
    assert!(rt.state.pinned_pages.contains(&target));
    rt.click(&format!("sidebar-rename-btn-{target}"));
    settle(rt);
    rt.update(|app, _| {
        let (_, edit) = app.renaming_item.as_mut().expect("rename bar open");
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
