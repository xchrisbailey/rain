//! Sheet tabs, inline rename, heading/Sheet overlay menus and refusal banner.

use rune::{
    Align, Color, El, Side, TextStyle, Tx, col, edit_access_opt, el, row, text, text_input,
};

use crate::app::RainApp;
use crate::sheet_actions::{
    DraggedSheet, SHEET_REFUSAL_APPLY_KEY, SHEET_REFUSAL_CANCEL_KEY, SHEET_TAB_ADD_KEY,
    SHEET_TAB_RENAME_KEY, SheetMenuTarget, SheetRenameState,
};
use crate::spreadsheet_edit::EditMode;
use crate::ui::theme::ThemePalette;

pub fn tabs_strip(state: &RainApp, palette: &ThemePalette) -> El {
    let mut tabs = row().key("sheet-tabs").gap(2.0).center_y().h(26.0).shrink();
    let strip_width = state
        .spreadsheet
        .chrome
        .tabs_viewport_rect
        .map(|rect| rect[2])
        .filter(|width| width.is_finite() && *width > 0.0)
        .unwrap_or(170.0);
    let max_tab_width = (strip_width - 8.0).clamp(24.0, 170.0);
    let max_label_width = (max_tab_width - 18.0).max(0.0);
    let drop_gap = state.spreadsheet.chrome.drag.target_gap;
    let gap_el = |gap: usize| {
        el().key(format!("sheet-tab-drop-{gap}"))
            .w(2.0)
            .h(20.0)
            .radius(1.0)
            .fill(if drop_gap == Some(gap) {
                palette.accent
            } else {
                Color::TRANSPARENT
            })
    };
    if let Some(overview) = &state.spreadsheet.overview {
        let count = overview.sheets.len();
        for (index, info) in overview.sheets.iter().enumerate() {
            tabs = tabs.child(gap_el(index));
            let active = index == state.spreadsheet.active_sheet;
            let name = info.name.clone();
            let editing_sheet = state.spreadsheet.edit.mode != EditMode::Select
                && state.spreadsheet.edit.edit_sheet.as_deref() == Some(name.as_str())
                && !active;
            let is_renaming = state
                .spreadsheet
                .chrome
                .rename
                .as_ref()
                .is_some_and(|rename| rename.sheet == name);
            if is_renaming {
                if let Some(rename) = state.spreadsheet.chrome.rename.as_ref() {
                    tabs = tabs.child(tab_rename_input(rename, palette));
                }
                continue;
            }
            let payload = DraggedSheet {
                from: index,
                name: name.clone(),
            };
            let label = name.clone();
            let index_for_layout = index;
            let index_for_double = index;
            let index_for_focus = index;
            let mut button = palette.style_control(
                el().key(format!("sheet-tab-{index}"))
                    .role("button")
                    .label(name.clone())
                    .help(name.clone())
                    .a11y_selected(active)
                    .focusable(true)
                    .press_on_return()
                    .px(9.0)
                    .py(4.0)
                    .min_w(0.0)
                    .max_w(max_tab_width)
                    .fill(if active {
                        palette.accent_soft
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(palette.surface_hover)
                    .on_layout_tx(move |app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
                        let changed = app
                            .spreadsheet
                            .chrome
                            .tab_rects
                            .get(&index_for_layout)
                            .is_none_or(|old| {
                                old.iter()
                                    .zip(rect.iter())
                                    .any(|(a, b)| (a - b).abs() > 0.25)
                            });
                        if changed {
                            app.spreadsheet
                                .chrome
                                .tab_rects
                                .insert(index_for_layout, rect);
                            tx.live_only();
                        }
                    })
                    .on_focus_change(move |app: &mut RainApp, focused: bool, _tx: &mut Tx| {
                        if focused {
                            app.spreadsheet.chrome.focused_tab = Some(index_for_focus);
                        } else if app.spreadsheet.chrome.focused_tab == Some(index_for_focus) {
                            app.spreadsheet.chrome.focused_tab = None;
                        }
                    })
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.switch_sheet(index);
                        app.focus_sheet_surface(tx);
                    })
                    .on_double_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.start_sheet_rename(index_for_double, tx);
                    })
                    .on_secondary_press(move |app: &mut RainApp, press, tx: &mut Tx| {
                        app.open_sheet_menu(index, [press.x, press.y], tx);
                    })
                    .drag_payload(payload)
                    .drag_preview_label(label)
                    .on_payload_drop_as::<RainApp, DraggedSheet>(
                        move |app: &mut RainApp,
                              dragged,
                              point: rune::PointerEvent,
                              tx: &mut Tx| {
                            let gap = index + usize::from(point.x >= point.w * 0.5);
                            app.drop_sheet_drag(dragged.from, gap, tx);
                        },
                    )
                    .on_payload_hover(move |app: &mut RainApp, hover, _tx: &mut Tx| {
                        let gap = index
                            + usize::from(
                                hover.point().is_some_and(|point| point.x >= point.w * 0.5),
                            );
                        if hover.over() {
                            app.spreadsheet.chrome.drag.source = Some(index);
                            app.spreadsheet.chrome.drag.target_gap = Some(gap);
                        } else if app.spreadsheet.chrome.drag.target_gap == Some(gap) {
                            app.spreadsheet.chrome.drag.target_gap = None;
                        }
                    })
                    .on_payload_drag_end(|app: &mut RainApp, _outcome, _tx: &mut Tx| {
                        app.spreadsheet.chrome.drag = Default::default();
                    }),
            );
            let label = text(name)
                .key(format!("sheet-tab-label-{index}"))
                .max_w(max_label_width)
                .font(palette.ui_font(12.5, if active { 560.0 } else { 450.0 }))
                .color(if active {
                    palette.accent
                } else {
                    palette.fg_muted
                })
                .truncate()
                .shrink()
                .min_w(0.0);
            button = if editing_sheet {
                button.child(
                    row().gap(3.0).center_y().child(label).child(
                        text("●")
                            .key(format!("sheet-tab-editing-{index}"))
                            .font(palette.ui_font(8.0, 700.0))
                            .color(palette.accent),
                    ),
                )
            } else {
                button.child(label)
            };
            tabs = tabs.child(button);
        }
        tabs = tabs.child(gap_el(count));
    }
    let tabs_viewport = el()
        .key("sheet-tabs-scroll")
        .grow(1.0)
        .min_w(0.0)
        .h(26.0)
        .scroll_x()
        .on_layout_tx(|app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
            let changed = app.spreadsheet.chrome.tabs_viewport_rect.is_none_or(|old| {
                old.iter()
                    .zip(rect.iter())
                    .any(|(a, b)| (a - b).abs() > 0.25)
            });
            if changed {
                app.spreadsheet.chrome.tabs_viewport_rect = Some(rect);
                tx.instant();
            }
        })
        .child(tabs);
    let add_button = palette
        .style_control(
            el().key(SHEET_TAB_ADD_KEY)
                .role("button")
                .label("Add a Sheet")
                .focusable(true)
                .press_on_return()
                .w(26.0)
                .h(24.0)
                .center()
                .fill(Color::TRANSPARENT)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_focus_change(|app: &mut RainApp, focused: bool, _tx: &mut Tx| {
                    app.spreadsheet.chrome.add_focused = focused;
                })
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.add_sheet(tx);
                }),
        )
        .child(
            text("+")
                .font(palette.ui_font(14.0, 500.0))
                .color(palette.fg_muted),
        );
    row()
        .key("sheet-tabs-row")
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .child(tabs_viewport)
        .child(add_button)
}

fn tab_rename_input(rename: &SheetRenameState, palette: &ThemePalette) -> El {
    let style = TextStyle::new(12.5, 500.0);
    text_input(&rename.edit, style)
        .key(SHEET_TAB_RENAME_KEY)
        .label("Rename Sheet")
        .single_line()
        .autofocus()
        .w(170.0)
        .px(6.0)
        .py(3.0)
        .radius(5.0)
        .fill(palette.surface)
        .border(1.0, palette.accent)
        .color(palette.fg)
        .caret(palette.accent, palette.accent_soft)
        .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
            app.spreadsheet
                .chrome
                .rename
                .as_mut()
                .map(|rename| &mut rename.edit)
        }))
        .on_submit(|app: &mut RainApp, tx: &mut Tx| {
            app.submit_sheet_rename(tx);
        })
        .on_input_key(|app: &mut RainApp, ev, tx: &mut Tx| match ev.key {
            rune::Key::Escape => {
                app.cancel_sheet_rename(tx);
                true
            }
            rune::Key::Enter => {
                app.submit_sheet_rename(tx);
                true
            }
            _ => false,
        })
}

pub fn rename_error_banner(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let error = state.spreadsheet.chrome.rename.as_ref()?.error.clone()?;
    Some(
        row()
            .key("sheet-rename-error")
            .w_full()
            .px(16.0)
            .py(5.0)
            .fill(palette.danger_soft)
            .border(1.0, palette.danger)
            .child(
                text(error)
                    .key("sheet-rename-error-text")
                    .font(palette.ui_font(12.5, 500.0))
                    .color(palette.fg)
                    .wrap(),
            ),
    )
}

pub fn result_refusal_banner(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let refusal = state.spreadsheet.chrome.result_refusal.as_ref()?;
    if state.spreadsheet.path.as_ref() != Some(&refusal.path) {
        return None;
    }
    let mut message = String::new();
    for (index, change) in refusal.changes.iter().enumerate() {
        if index > 0 {
            message.push_str("; ");
        }
        message.push_str(&format!(
            "{}!{} would show {} instead of {}, because {}",
            change.sheet,
            change.cell.to_a1(),
            change.new,
            change.old,
            change.reason
        ));
    }
    if refusal.total > refusal.changes.len() {
        message.push_str(&format!(
            "; and {} more cell{} would change",
            refusal.total - refusal.changes.len(),
            if refusal.total - refusal.changes.len() == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if message.is_empty() {
        message = if refusal.message.is_empty() {
            "This change would change a formula's result.".to_owned()
        } else {
            refusal.message.clone()
        };
    }
    let apply_label = refusal.apply_label.clone();
    Some(
        row()
            .key("sheet-result-refusal")
            .w_full()
            .px(16.0)
            .py(7.0)
            .gap(10.0)
            .center_y()
            .fill(palette.warning_soft)
            .border(1.0, palette.warning)
            .child(
                text(format!(
                    "This change would change a formula's result: {message}."
                ))
                .key("sheet-result-refusal-text")
                .font(palette.ui_font(12.5, 500.0))
                .color(palette.fg)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
            )
            .child(
                el().key(SHEET_REFUSAL_APPLY_KEY)
                    .role("button")
                    .label(apply_label.clone())
                    .focusable(true)
                    .press_on_return()
                    .px(9.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(palette.accent_soft)
                    .border(1.0, palette.accent)
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.accept_sheet_result_refusal(tx);
                    })
                    .child(
                        text(apply_label)
                            .font(palette.ui_font(12.0, 550.0))
                            .color(palette.accent),
                    ),
            )
            .child(
                el().key(SHEET_REFUSAL_CANCEL_KEY)
                    .role("button")
                    .label("Cancel")
                    .focusable(true)
                    .press_on_return()
                    .px(9.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.cancel_sheet_result_refusal(tx);
                    })
                    .child(
                        text("Cancel")
                            .font(palette.ui_font(12.0, 500.0))
                            .color(palette.fg_muted),
                    ),
            ),
    )
}

pub fn menu_panel(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let menu = state.spreadsheet.chrome.menu.as_ref()?;
    let entries = state.sheet_menu_entries();
    if entries.is_empty() {
        return None;
    }
    let title = match &menu.target {
        SheetMenuTarget::Rows { top, bottom, .. } => {
            if top == bottom {
                format!("Row {top}")
            } else {
                format!("Rows {top}-{bottom}")
            }
        }
        SheetMenuTarget::Columns { left, right, .. } => {
            if left == right {
                format!(
                    "Column {}",
                    crate::sheet_actions::column_label(*left as usize - 1)
                )
            } else {
                format!(
                    "Columns {}-{}",
                    crate::sheet_actions::column_label(*left as usize - 1),
                    crate::sheet_actions::column_label(*right as usize - 1)
                )
            }
        }
        SheetMenuTarget::Selection {
            top,
            bottom,
            left,
            right,
            ..
        } => {
            let rows = if top == bottom {
                format!("Row {top}")
            } else {
                format!("Rows {top}-{bottom}")
            };
            let cols = if left == right {
                format!(
                    "Column {}",
                    crate::sheet_actions::column_label(*left as usize - 1)
                )
            } else {
                format!(
                    "Columns {}-{}",
                    crate::sheet_actions::column_label(*left as usize - 1),
                    crate::sheet_actions::column_label(*right as usize - 1)
                )
            };
            format!("{rows}, {cols}")
        }
        SheetMenuTarget::Sheet { name, .. } => format!("Sheet \"{name}\""),
    };
    let mut content = col()
        .key("sheet-context-menu-content")
        .gap(2.0)
        .w_full()
        .min_w(0.0)
        .child(
            text(title)
                .key("sheet-context-menu-title")
                .font(palette.ui_font(11.0, 600.0))
                .color(palette.fg_subtle)
                .px(8.0)
                .py(3.0)
                .truncate(),
        );
    let mut last_group = None;
    for (entry_index, entry) in entries.iter().enumerate() {
        let group = if entry.key.starts_with("sheet-menu-col-sort") {
            1
        } else if entry.key.starts_with("sheet-menu-col-filter")
            || entry.key == "sheet-menu-col-clear-filter"
        {
            2
        } else {
            0
        };
        if last_group.is_some_and(|previous| previous != group) {
            content = content.child(
                col()
                    .key(format!("sheet-menu-separator-{entry_index}"))
                    .w_full()
                    .py(2.0)
                    .child(el().role("separator").w_full().h(1.0).fill(palette.border)),
            );
        }
        last_group = Some(group);
        let key = entry.key.to_owned();
        let action = entry.action;
        let disabled = entry.disabled;
        let mut item = el()
            .key(key.clone())
            .role("button")
            .label(entry.label.clone())
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(5.0)
            .radius(5.0)
            .fill(Color::TRANSPARENT)
            .hover(palette.surface_hover);
        if !disabled {
            item = item
                .focusable(true)
                .press_on_return()
                .on_focus_change(|_app: &mut RainApp, _focused: bool, _tx: &mut Tx| {})
                .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                    app.run_sheet_menu_action(action, tx);
                });
        } else {
            item = item.focusable(false);
        }
        item = item.child(
            text(entry.label.clone())
                .font(palette.ui_font(12.5, 500.0))
                .color(if disabled {
                    palette.fg_subtle
                } else {
                    palette.fg
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        );
        content = content.child(item);
        if let Some(reason) = &entry.reason {
            content = content.child(
                text(reason.clone())
                    .key(format!("{key}-reason"))
                    .font(palette.ui_font(11.0, 450.0))
                    .color(palette.fg_muted)
                    .px(8.0)
                    .pb(4.0)
                    .wrap(),
            );
        }
    }
    let shell = state
        .spreadsheet
        .toolbar
        .shell_rect
        .unwrap_or([0.0, 0.0, 1280.0, 820.0]);
    let width = 248.0_f32.min((shell[2] - 16.0).max(140.0));
    let panel = row().key("sheet-context-menu").w(width).child(
        palette
            .style_modal(content.padding(6.0).gap(2.0).w_full().min_w(0.0))
            .w_full()
            .min_w(0.0),
    );
    Some(match &menu.target {
        SheetMenuTarget::Sheet { index, .. } => {
            panel.anchored(format!("sheet-tab-{index}"), Side::Top, Align::Start, 4.0)
        }
        _ => panel.anchored_rect(
            [menu.anchor[0], menu.anchor[1], 0.0, 0.0],
            Side::Bottom,
            Align::Start,
            4.0,
        ),
    })
}
