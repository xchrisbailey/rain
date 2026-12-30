//! Sleek horizontal workspace tab strip shown above multi-tab or Split View workspaces.

use rune::{Color, El, TextStyle, Tx, el, icon, row, text};

use crate::app::{ActiveView, RainApp, WindowChrome};
use crate::tabs::TabTarget;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Returns whether the tab is the active item and currently has unsaved edits.
fn tab_is_dirty(state: &RainApp, target: &TabTarget) -> bool {
    match target {
        TabTarget::Page(path) => {
            state.active_view == ActiveView::Editor
                && state
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.path == *path && (doc.dirty || doc.save_in_flight))
        }
        TabTarget::Spreadsheet(path) => {
            state.active_view == ActiveView::Spreadsheet
                && state.spreadsheet.path.as_ref() == Some(path)
                && state.has_unsaved_sheet_edits()
        }
    }
}

/// Renders the 32 pt workspace tab strip with per-tab icons, dirty dots and a Split toggle.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let tab_font = palette.ui_font(12.0, 520.0);
    let active_font = palette.ui_font(12.0, 650.0);
    let small_style = palette.ui_font(11.5, 550.0);
    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 8.0
    } else {
        8.0
    };

    let mut tabs = row().key("workspace-tabs-row").gap(2.0).center_y();
    for (index, target) in state.workspace_tabs.tabs.iter().enumerate() {
        let active = state.workspace_tabs.active == Some(index);
        let title = target.title(&state.pages, &state.spreadsheets);
        let tab_label = format!("Switch to tab {title}");
        let dirty = tab_is_dirty(state, target);
        let is_sheet = matches!(target, TabTarget::Spreadsheet(_));
        let select_index = index;
        let close_index = index;
        let close_label = format!("Close tab {title}");
        let icon_color = if active {
            palette.accent
        } else {
            palette.fg_muted
        };
        let label_color = if active { palette.fg } else { palette.fg_muted };

        let mut tab_content = row()
            .key(format!("workspace-tab-content-{index}"))
            .gap(6.0)
            .center_y()
            .min_w(0.0)
            .child(
                icon(
                    if is_sheet {
                        &icons::SHEET
                    } else {
                        &icons::FILE_TEXT
                    },
                    12.5,
                )
                .key(format!("workspace-tab-icon-{index}"))
                .color(icon_color),
            )
            .child(
                el().key(format!("workspace-tab-label-wrap-{index}"))
                    .min_w(0.0)
                    .clip_x()
                    .child(
                        text(title)
                            .key(format!("workspace-tab-label-{index}"))
                            .font(if active { active_font } else { tab_font })
                            .color(label_color)
                            .truncate(),
                    ),
            );
        if dirty {
            tab_content = tab_content.child(
                text("●")
                    .key(format!("workspace-tab-dirty-{index}"))
                    .font(TextStyle::new(8.0, 700.0))
                    .color(palette.warning),
            );
        }
        tab_content = tab_content.child(
            el().key(format!("workspace-tab-close-{index}"))
                .role("button")
                .label(close_label)
                .w(18.0)
                .h(18.0)
                .radius(4.0)
                .center()
                .fill(Color::TRANSPARENT)
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.close_tab(close_index);
                })
                .child(
                    text("×")
                        .font(TextStyle::new(13.0, 520.0))
                        .color(if active {
                            palette.fg_muted
                        } else {
                            palette.fg_subtle
                        }),
                ),
        );

        let tab_button = palette
            .style_control(
                el().key(format!("workspace-tab-{index}"))
                    .role("button")
                    .label(tab_label)
                    .a11y_selected(active)
                    .min_w(0.0)
                    .max_w(190.0)
                    .h(26.0)
                    .px(8.0)
                    .py(3.0)
                    .fill(if active {
                        palette.accent_soft
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.select_tab(select_index);
                    }),
            )
            .child(tab_content);
        tabs = tabs.child(tab_button);
    }

    let tabs_viewport = el()
        .key("workspace-tabs-scroll")
        .grow(1.0)
        .min_w(0.0)
        .h(32.0)
        .scroll_x()
        .child(tabs);

    let split_active = state.split_pane.open;
    let split_button = palette
        .style_control(
            el().key("topbar-split-toggle")
                .role("button")
                .label("Toggle Split View")
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(if split_active {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.toggle_split_view();
                }),
        )
        .child(
            row()
                .gap(5.0)
                .center_y()
                .child(icon(&icons::SPLIT_VIEW, 12.5).color(if split_active {
                    palette.accent
                } else {
                    palette.fg_muted
                }))
                .child(text("Split").font(small_style).color(if split_active {
                    palette.accent
                } else {
                    palette.fg_muted
                })),
        );

    row()
        .key("workspace-tab-bar")
        .w_full()
        .h(32.0)
        .gap(6.0)
        .pl(leading_pad)
        .pr(8.0)
        .center_y()
        .fill(palette.bg)
        .window_drag()
        .child(tabs_viewport)
        .child(
            el().key("workspace-tab-bar-sep")
                .w(1.0)
                .h(16.0)
                .fill(palette.border),
        )
        .child(split_button)
}
