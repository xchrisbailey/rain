//! Rune UI views and theme palette for Rain.

pub mod backlinks;
pub mod calendar_modal;
pub mod calendar_view;
pub mod capture_modal;
pub mod clip_modal;
pub mod database_view;
pub mod delete_modal;
pub mod editor_view;
pub mod file_transfer;
pub mod folder_modal;
pub mod formula_outline;
pub mod graph_view;
pub mod grid;
pub mod history_modal;
pub mod home_view;
pub mod icons;
pub mod import_md_modal;
pub mod mermaid_render;
pub mod pair_modal;
pub mod palette;
pub mod quit_modal;
pub mod settings_modal;
pub mod sheet_charts;
pub mod sheet_chrome;
pub mod sheet_tools;
pub mod sidebar;
pub mod sidebar_tree;
pub mod split_view;
pub mod spreadsheet_toolbar;
pub mod spreadsheet_view;
pub mod tabs_bar;
pub mod template_modal;
pub mod theme;
pub mod todos_view;
pub mod trash_view;
pub mod update_banner;

use rune::{El, Family, TextStyle, Tx, el, row, text};

use crate::app::RainApp;
use crate::ui::theme::ThemePalette;

/// Compact topbar Back/Forward history buttons, dimmed when unavailable.
#[must_use]
pub fn nav_history_buttons(state: &RainApp, palette: &ThemePalette) -> El {
    row()
        .key("topbar-nav-history")
        .gap(4.0)
        .center_y()
        .child(nav_button(
            palette,
            "topbar-nav-back",
            "Back",
            "←",
            state.nav_history.can_go_back(),
            true,
        ))
        .child(nav_button(
            palette,
            "topbar-nav-forward",
            "Forward",
            "→",
            state.nav_history.can_go_forward(),
            false,
        ))
}

fn nav_button(
    palette: &ThemePalette,
    key: &'static str,
    label: &'static str,
    glyph: &'static str,
    enabled: bool,
    back: bool,
) -> El {
    let arrow_style = TextStyle::new(13.0, 550.0).family(Family::Sans);
    palette
        .style_control(
            el().key(key)
                .role("button")
                .label(label)
                .px(7.0)
                .py(3.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .disabled(!enabled),
        )
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            if back {
                app.navigate_back();
            } else {
                app.navigate_forward();
            }
        })
        .child(text(glyph).font(arrow_style).color(if enabled {
            palette.fg_muted
        } else {
            palette.fg_subtle
        }))
}
