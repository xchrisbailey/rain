//! Native macOS application menu bar and shortcut wiring for Rain.

#[cfg(target_os = "macos")]
use rune::{AboutPanel, App, MenuItem, Shortcut};

#[cfg(target_os = "macos")]
use crate::app::{ActiveView, RainApp};
#[cfg(target_os = "macos")]
use rain_core::ThemePreset;

/// Installs standard macOS menus plus Rain's shortcuts (`Cmd+N`, `Cmd+K`, `Cmd+S`,
/// `Cmd+\`, `Cmd+Shift+B`, `Cmd+1`, `Cmd+2`, `Cmd+Shift+P`).
#[cfg(target_os = "macos")]
pub fn configure_app_menus(mut app: App<RainApp>) -> App<RainApp> {
    app = app.standard_menus();
    app = app.menu_item(MenuItem::about(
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

    let add_item = |app: App<RainApp>,
                    id: &'static str,
                    menu: &'static str,
                    title: &'static str,
                    shortcut: Option<&'static str>,
                    action: fn(&mut RainApp)|
     -> App<RainApp> {
        let mut item = MenuItem::with_action(title, move |state: &mut RainApp, _tx| {
            action(state);
        })
        .id(id)
        .menu(menu);
        if let Some(sc) = shortcut
            && let Ok(parsed) = sc.parse::<Shortcut>()
        {
            item = item.key_equivalent(parsed).keys_first();
        }
        app.menu_item(item)
    };

    app = add_item(
        app,
        "file.new_page",
        "File",
        "New Page",
        Some("mod+n"),
        |s| {
            s.create_untitled_page();
        },
    );
    app = add_item(
        app,
        "file.new_spreadsheet",
        "File",
        "New Spreadsheet",
        Some("mod+shift+n"),
        |s| {
            s.create_untitled_spreadsheet();
        },
    );
    app = add_item(app, "file.save", "File", "Save", Some("mod+s"), |s| {
        s.flush_save(false);
    });
    app = add_item(
        app,
        "file.connect_device",
        "File",
        "Connect Device...",
        Some("mod+shift+p"),
        |s| {
            s.open_pair_modal();
        },
    );
    app = add_item(
        app,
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
    );
    app = add_item(
        app,
        "view.sidebar",
        "View",
        "Toggle Sidebar",
        Some("mod+backslash"),
        |s| {
            let next = !s.sidebar_open;
            s.set_sidebar_open(next);
        },
    );
    app = add_item(
        app,
        "view.backlinks",
        "View",
        "Toggle Backlinks",
        Some("mod+shift+b"),
        |s| {
            s.toggle_backlinks();
        },
    );
    app = add_item(app, "view.home", "View", "Home", Some("mod+0"), |s| {
        s.open_home_view();
    });
    app = add_item(app, "view.editor", "View", "Editor", Some("mod+1"), |s| {
        s.active_view = ActiveView::Editor;
    });
    app = add_item(app, "view.todos", "View", "All Todos", Some("mod+2"), |s| {
        s.open_todos_view();
    });
    app = add_item(
        app,
        "view.calendar",
        "View",
        "Calendar",
        Some("mod+3"),
        |s| {
            s.open_calendar_view();
        },
    );
    app = add_item(app, "view.theme", "View", "Cycle Light / Dark", None, |s| {
        s.cycle_theme();
    });
    app = add_item(
        app,
        "view.theme_preset.next",
        "View",
        "Next Theme",
        Some("mod+shift+t"),
        |s| {
            s.cycle_theme_preset();
        },
    );
    app = add_item(
        app,
        "view.theme_preset.atelier",
        "View",
        "Theme: Atelier (Studio)",
        None,
        |s| {
            s.set_theme_preset(ThemePreset::Atelier);
        },
    );
    app = add_item(
        app,
        "view.theme_preset.sunshower",
        "View",
        "Theme: Sunshower Glass",
        None,
        |s| {
            s.set_theme_preset(ThemePreset::Sunshower);
        },
    );
    app = add_item(
        app,
        "view.theme_preset.cloudberry",
        "View",
        "Theme: Cloudberry Plush",
        None,
        |s| {
            s.set_theme_preset(ThemePreset::Cloudberry);
        },
    );
    app = add_item(
        app,
        "view.theme_preset.greenhouse",
        "View",
        "Theme: Prism Greenhouse",
        None,
        |s| {
            s.set_theme_preset(ThemePreset::Greenhouse);
        },
    );
    app
}
