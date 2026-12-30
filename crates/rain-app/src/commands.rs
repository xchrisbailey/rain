//! Native macOS application menu bar and shortcut wiring for Rain.

#[cfg(target_os = "macos")]
use rune::{AboutPanel, App, MenuItem, Shortcut, Tx};

use crate::app::RainApp;
#[cfg(target_os = "macos")]
use crate::app::{ActiveView, HistoryModalTab};
#[cfg(target_os = "macos")]
use rain_core::ThemePreset;

#[cfg(target_os = "macos")]
fn menu_item(
    id: &'static str,
    menu: &'static str,
    title: &'static str,
    shortcut: Option<&'static str>,
    action: fn(&mut RainApp),
) -> MenuItem<RainApp> {
    let mut item = MenuItem::with_action(title, move |state: &mut RainApp, _tx| action(state))
        .id(id)
        .menu(menu);
    if let Some(sc) = shortcut
        && let Ok(parsed) = sc.parse::<Shortcut>()
    {
        item = item.key_equivalent(parsed).keys_first();
    }
    item
}

#[cfg(target_os = "macos")]
fn menu_item_with_tx(
    id: &'static str,
    menu: &'static str,
    title: &'static str,
    shortcut: Option<&'static str>,
    action: fn(&mut RainApp, &mut Tx),
) -> MenuItem<RainApp> {
    let mut item = MenuItem::with_action(title, move |state: &mut RainApp, tx: &mut Tx| {
        action(state, tx);
    })
    .id(id)
    .menu(menu);
    if let Some(sc) = shortcut
        && let Ok(parsed) = sc.parse::<Shortcut>()
    {
        item = item.key_equivalent(parsed).keys_first();
    }
    item
}

/// All custom Rain menu items; export is disabled when no Spreadsheet is open.
#[cfg(target_os = "macos")]
pub fn menu_items(export_enabled: bool) -> Vec<MenuItem<RainApp>> {
    let mut items = Vec::new();
    items.push(MenuItem::about(
        "About Rain",
        |_state: &mut RainApp, _tx| {
            let panel = AboutPanel::new()
                .name("Rain")
                .version(env!("CARGO_PKG_VERSION"))
                .build("")
                .credits("Local-first Markdown second brain.")
                .icon(crate::icon::APP_ICON_PNG);
            if let Err(err) = panel.show() {
                eprintln!("rain-app: failed to show About panel: {err}");
            }
        },
    ));
    items.push(menu_item(
        "file.new_page",
        "File",
        "New Page",
        Some("mod+n"),
        |s| s.create_untitled_page(),
    ));
    items.push(menu_item(
        "file.new_from_template",
        "File",
        "New Page from Template...",
        None,
        |s| s.open_template_modal(),
    ));
    items.push(menu_item(
        "file.quick_capture",
        "File",
        "Quick Capture...",
        Some("mod+shift+n"),
        |s| s.open_capture_modal(),
    ));
    items.push(menu_item(
        "file.new_spreadsheet",
        "File",
        "New Spreadsheet",
        None,
        |s| s.create_untitled_spreadsheet(),
    ));
    items.push(menu_item(
        "file.clip_url",
        "File",
        "Clip Web Page...",
        Some("mod+shift+u"),
        |s| s.open_clip_modal(),
    ));
    items.push(menu_item(
        "file.import_markdown",
        "File",
        "Import Markdown / Obsidian Folder...",
        None,
        |s| s.open_import_md_modal(),
    ));
    items.push(menu_item(
        "file.import",
        "File",
        "Import Spreadsheet...",
        Some("mod+shift+i"),
        |s| s.request_import(),
    ));
    items.push(
        menu_item(
            "file.export",
            "File",
            "Export Spreadsheet...",
            Some("mod+shift+e"),
            |s| {
                s.request_export();
            },
        )
        .enabled(export_enabled),
    );
    items.push(menu_item(
        "file.export_page_html",
        "File",
        "Export Page as HTML...",
        None,
        |s| {
            s.request_page_export(rain_core::PageExportFormat::Html);
        },
    ));
    items.push(menu_item(
        "file.export_page_pdf",
        "File",
        "Export Page as PDF...",
        None,
        |s| {
            s.request_page_export(rain_core::PageExportFormat::Pdf);
        },
    ));
    items.push(menu_item("file.save", "File", "Save", Some("mod+s"), |s| {
        s.flush_save(false)
    }));
    items.push(menu_item(
        "file.close_tab",
        "File",
        "Close Tab",
        Some("mod+w"),
        |s| s.close_active_tab(),
    ));
    items.push(menu_item(
        "app.settings",
        "File",
        "Settings...",
        Some("mod+,"),
        |s| s.open_settings_modal(),
    ));
    items.push(menu_item(
        "file.connect_device",
        "File",
        "Connect Device...",
        Some("mod+shift+p"),
        |s| s.open_pair_modal(),
    ));
    items.push(menu_item_with_tx(
        "edit.find",
        "Edit",
        "Find in Page...",
        Some("mod+f"),
        |s, tx| s.open_find_bar(false, tx),
    ));
    items.push(menu_item_with_tx(
        "edit.find_replace",
        "Edit",
        "Find and Replace...",
        Some("mod+alt+f"),
        |s, tx| s.open_find_bar(true, tx),
    ));
    items.push(menu_item_with_tx(
        "edit.insert_link",
        "Edit",
        "Insert / Edit Link...",
        Some("mod+l"),
        |s, tx| {
            let _ = s.open_link_popover(tx);
        },
    ));
    items.push(menu_item(
        "nav.quick_switcher",
        "Navigate",
        "Quick Switcher",
        Some("mod+k"),
        |s| {
            if s.palette_open {
                s.palette_open = false;
            } else {
                s.open_palette();
            }
        },
    ));
    items.push(menu_item(
        "nav.back",
        "Navigate",
        "Back",
        Some("mod+["),
        |s| {
            s.navigate_back();
        },
    ));
    items.push(menu_item(
        "nav.forward",
        "Navigate",
        "Forward",
        Some("mod+]"),
        |s| {
            s.navigate_forward();
        },
    ));
    items.push(menu_item(
        "nav.views",
        "Navigate",
        "Views",
        Some("mod+shift+v"),
        |s| s.open_database_views(),
    ));
    items.push(menu_item(
        "nav.daily_note",
        "Navigate",
        "Today's Daily Note",
        Some("mod+d"),
        |s| s.open_daily_note(None),
    ));
    items.push(menu_item(
        "nav.graph",
        "Navigate",
        "Graph View",
        Some("mod+shift+g"),
        |s| s.open_graph_view(false),
    ));
    items.push(menu_item(
        "view.sidebar",
        "View",
        "Toggle Sidebar",
        None,
        |s| {
            let next = !s.sidebar_open;
            s.set_sidebar_open(next);
        },
    ));
    items.push(menu_item(
        "view.split",
        "View",
        "Toggle Split View",
        Some("mod+backslash"),
        |s| s.toggle_split_view(),
    ));
    items.push(menu_item(
        "view.backlinks",
        "View",
        "Toggle Backlinks",
        Some("mod+shift+b"),
        |s| s.toggle_backlinks(),
    ));
    items.push(menu_item("view.home", "View", "Home", Some("mod+0"), |s| {
        s.open_home_view();
    }));
    items.push(menu_item("view.editor", "View", "Editor", None, |s| {
        s.active_view = ActiveView::Editor
    }));
    items.push(menu_item("view.todos", "View", "All Todos", None, |s| {
        s.open_todos_view()
    }));
    items.push(menu_item(
        "view.history",
        "View",
        "Activity & Version History...",
        Some("mod+shift+h"),
        |s| s.open_history_modal(HistoryModalTab::Activity),
    ));
    items.push(menu_item("view.calendar", "View", "Calendar", None, |s| {
        s.open_calendar_view()
    }));
    items.push(menu_item("view.trash", "View", "Trash", None, |s| {
        s.open_trash_view()
    }));
    items.push(menu_item(
        "view.theme",
        "View",
        "Cycle Light / Dark",
        None,
        |s| s.cycle_theme(),
    ));
    items.push(menu_item(
        "view.theme_preset.next",
        "View",
        "Next Theme",
        Some("mod+shift+t"),
        |s| s.cycle_theme_preset(),
    ));
    items.push(menu_item(
        "view.theme_preset.atelier",
        "View",
        "Theme: Atelier (Studio)",
        None,
        |s| s.set_theme_preset(ThemePreset::Atelier),
    ));
    items.push(menu_item(
        "view.theme_preset.sunshower",
        "View",
        "Theme: Sunshower Glass",
        None,
        |s| s.set_theme_preset(ThemePreset::Sunshower),
    ));
    items.push(menu_item(
        "view.theme_preset.cloudberry",
        "View",
        "Theme: Cloudberry Plush",
        None,
        |s| s.set_theme_preset(ThemePreset::Cloudberry),
    ));
    items.push(menu_item(
        "view.theme_preset.greenhouse",
        "View",
        "Theme: Prism Greenhouse",
        None,
        |s| s.set_theme_preset(ThemePreset::Greenhouse),
    ));
    items
}

/// Installs standard macOS menus plus Rain's shortcuts (`Cmd+N`, `Cmd+K`, `Cmd+S`,
/// `Cmd+\`, `Cmd+Shift+B`, `Cmd+1`, `Cmd+2`, `Cmd+Shift+P`, import/export).
#[cfg(target_os = "macos")]
pub fn configure_app_menus(mut app: App<RainApp>) -> App<RainApp> {
    app = app.standard_menus();
    for item in menu_items(false) {
        app = app.menu_item(item);
    }
    app
}

/// Pushes the Export Spreadsheet item's enabled state to the native menu.
#[cfg(target_os = "macos")]
pub fn update_export_menu(state: &RainApp, export_enabled: bool) {
    if let Some(handle) = state.app_handle.as_ref() {
        let _ = handle.set_menu(menu_items(export_enabled));
        let _ = handle.take_menu_errors();
    }
}

/// Non-macOS builds have no native menu bar to update.
#[cfg(not(target_os = "macos"))]
pub fn update_export_menu(_state: &RainApp, _export_enabled: bool) {}
