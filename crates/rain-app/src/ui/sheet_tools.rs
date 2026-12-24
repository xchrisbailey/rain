//! Sort dialog, filter panel, their banner and the sort range outline.

use rain_core::SortDirection;
use rune::{Color, El, Tx, col, el, row, text, text_input};

use crate::app::RainApp;
use crate::sheet_filter::{
    FILTER_ALL_KEY, FILTER_APPLY_KEY, FILTER_BACKDROP_KEY, FILTER_CANCEL_KEY, FILTER_CLEAR_ALL_KEY,
    FILTER_CLEAR_COLUMN_KEY, FILTER_COND_A_KEY, FILTER_COND_B_KEY, FILTER_NONE_KEY,
    FILTER_PANEL_KEY, FILTER_SEARCH_KEY, FILTER_STATUS_KEY, FILTER_TAB_CONDITIONS_KEY,
    FILTER_TAB_VALUES_KEY, FilterCondition, FilterFocus, FilterTab, HIDDEN_CANCEL_KEY,
    HIDDEN_CONFIRM_KEY, HIDDEN_WARNING_KEY, column_heading_name, condition_choices,
    filter_panel_apply_reason, filter_value_key, filter_value_label,
};
use crate::sheet_sort::{
    SORT_ADD_KEY, SORT_APPLY_KEY, SORT_CANCEL_KEY, SORT_DIALOG_KEY, SORT_ERROR_KEY,
    SORT_HEADING_KEY, SORT_OUTLINE_KEY, SortDialogState, SortField, SortFocus,
    sort_direction_label, sort_dropdown_key, sort_level_column_key, sort_level_direction_key,
    sort_level_remove_key, sort_option_key,
};
use crate::ui::theme::ThemePalette;

fn panel_position(state: &RainApp, width: f32, height: f32) -> (f32, f32) {
    let shell = state
        .spreadsheet
        .toolbar
        .shell_rect
        .map(|rect| (rect[2], rect[3]))
        .unwrap_or((1280.0, 820.0));
    let x = ((shell.0 - width) / 2.0).max(12.0);
    let y = ((shell.1 - height) / 2.0).max(64.0);
    (x, y)
}

fn column_choice(
    state: &RainApp,
    table: crate::sheet_filter::TableBounds,
    col0: u32,
) -> (String, Option<String>) {
    let letter = crate::sheet_actions::column_label(col0 as usize);
    match column_heading_name(&state.spreadsheet, table, col0) {
        Some(name) => (name, Some(format!("Column {letter}"))),
        None => (format!("Column {letter}"), None),
    }
}

fn sort_dialog_dropdown(
    state: &RainApp,
    palette: &ThemePalette,
    dialog: &SortDialogState,
    level: usize,
) -> Option<El> {
    let open = dialog.dropdown.as_ref()?;
    if open.level != level {
        return None;
    }
    let palette_copy = *palette;
    let table = dialog.table_bounds();
    let mut list = col()
        .key(sort_dropdown_key(level, open.field))
        .role("listbox")
        .w_full()
        .min_w(0.0)
        .padding(4.0)
        .gap(2.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border);
    match open.field {
        SortField::Column => {
            let options = dialog.column_options(level);
            let current = dialog.order.get(level).map(|entry| entry.column);
            for (index, column) in options.iter().copied().enumerate() {
                let (primary, hint) = column_choice(state, table, column - 1);
                let label = match &hint {
                    Some(hint) => format!("{primary}, {hint}"),
                    None => primary.clone(),
                };
                let selected = open.highlight == index;
                let is_current = current == Some(column);
                let palette_here = palette_copy;
                let mut row_el = row()
                    .key(sort_option_key(level, SortField::Column, index))
                    .role("option")
                    .label(label)
                    .a11y_selected(is_current)
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .px(8.0)
                    .py(5.0)
                    .radius(5.0)
                    .fill(if selected {
                        palette_here.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(palette_here.surface_hover)
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.sort_dialog_select_option(level, SortField::Column, index, tx);
                    })
                    .child(
                        text(primary)
                            .font(palette_here.ui_font(12.0, if selected { 600.0 } else { 480.0 }))
                            .color(palette_here.fg)
                            .truncate()
                            .shrink()
                            .min_w(0.0),
                    );
                if let Some(hint) = hint {
                    row_el = row_el.child(
                        text(hint)
                            .font(palette_here.ui_font(11.0, 450.0))
                            .color(palette_here.fg_subtle)
                            .truncate()
                            .shrink(),
                    );
                }
                list = list.child(row_el);
            }
        }
        SortField::Direction => {
            let kind = dialog.column_kind_for_level(&state.spreadsheet, level);
            for (index, direction) in [SortDirection::Asc, SortDirection::Desc]
                .into_iter()
                .enumerate()
            {
                let words = sort_direction_label(kind, direction);
                let selected = open.highlight == index;
                let current = dialog
                    .order
                    .get(level)
                    .is_some_and(|entry| entry.direction == direction);
                let palette_here = palette_copy;
                list = list.child(
                    row()
                        .key(sort_option_key(level, SortField::Direction, index))
                        .role("option")
                        .label(words)
                        .a11y_selected(current)
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(5.0)
                        .radius(5.0)
                        .fill(if selected {
                            palette_here.surface_active
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(palette_here.surface_hover)
                        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                            app.sort_dialog_select_option(level, SortField::Direction, index, tx);
                        })
                        .child(
                            text(words)
                                .font(
                                    palette_here
                                        .ui_font(12.0, if selected { 600.0 } else { 480.0 }),
                                )
                                .color(palette_here.fg)
                                .truncate()
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
        }
    }
    Some(list)
}

pub fn sort_dialog(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let dialog = state.spreadsheet.sort_dialog.as_ref()?;
    let count = dialog.moving_row_count();
    let noun = if count == 1 { "row" } else { "rows" };
    let table = dialog.table_bounds();
    let mut content = col()
        .key(SORT_DIALOG_KEY)
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .child(
            text(format!("Sort {count} {noun}"))
                .key("sheet-sort-title")
                .font(palette.ui_font(13.0, 650.0))
                .color(palette.fg),
        )
        .child(
            text("The outlined rows will move.")
                .key("sheet-sort-subtitle")
                .font(palette.ui_font(11.5, 450.0))
                .color(palette.fg_muted)
                .wrap(),
        );
    let heading_selected = dialog.focus == SortFocus::Heading;
    let heading_checked = dialog.heading_row;
    content = content.child(
        row()
            .key(SORT_HEADING_KEY)
            .role("checkbox")
            .checked(heading_checked)
            .label("First row is a heading")
            .press_on_return()
            .focusable(true)
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .px(6.0)
            .py(4.0)
            .radius(5.0)
            .fill(if heading_selected {
                palette.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .border(
                1.0,
                if heading_selected {
                    palette.accent
                } else {
                    Color::TRANSPARENT
                },
            )
            .hover(palette.surface_hover)
            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                app.sort_dialog_toggle_heading(tx);
            })
            .child(
                el().w(18.0)
                    .h(18.0)
                    .radius(palette.checkbox_radius)
                    .fill(if heading_checked {
                        palette.checkbox_checked_bg
                    } else {
                        palette.surface
                    })
                    .border(
                        1.0,
                        if heading_checked {
                            palette.checkbox_checked_bg
                        } else {
                            palette.border_strong
                        },
                    )
                    .center()
                    .child(
                        text(if heading_checked { "✓" } else { "" })
                            .font(rune::TextStyle::new(11.0, 700.0).family(rune::Family::Sans))
                            .color(Color::WHITE),
                    ),
            )
            .child(
                text("First row is a heading")
                    .font(palette.ui_font(12.0, 500.0))
                    .color(palette.fg),
            ),
    );

    let levels = dialog.order.len();
    for level in 0..levels {
        let entry = &dialog.order[level];
        let col0 = entry.column.saturating_sub(1);
        let (primary, hint) = column_choice(state, table, col0);
        let kind = dialog.column_kind_for_level(&state.spreadsheet, level);
        let words = sort_direction_label(kind, entry.direction);
        let lead = if level == 0 { "Sort by" } else { "Then by" };
        let column_focus = dialog.focus == SortFocus::LevelColumn(level);
        let direction_focus = dialog.focus == SortFocus::LevelDirection(level);
        let column_open = dialog
            .dropdown
            .as_ref()
            .is_some_and(|open| open.level == level && open.field == SortField::Column);
        let direction_open = dialog
            .dropdown
            .as_ref()
            .is_some_and(|open| open.level == level && open.field == SortField::Direction);
        let column_aria = match &hint {
            Some(hint) => format!("{primary}, {hint}"),
            None => primary.clone(),
        };
        let mut column_content = row().w_full().min_w(0.0).gap(5.0).center_y().child(
            text(primary)
                .font(palette.ui_font(12.0, 500.0))
                .color(palette.fg)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
        if let Some(hint) = &hint {
            column_content = column_content.child(
                text(hint.clone())
                    .font(palette.ui_font(11.0, 450.0))
                    .color(palette.fg_subtle)
                    .truncate()
                    .shrink(),
            );
        }
        column_content = column_content.child(el().grow(1.0).w(0.0).h(1.0)).child(
            text("▾")
                .font(palette.ui_font(11.0, 500.0))
                .color(palette.fg_muted),
        );
        let column_trigger = el()
            .key(sort_level_column_key(level))
            .role("button")
            .label(format!("Sort column {}: {column_aria}", level + 1))
            .press_on_return()
            .focusable(true)
            .grow(1.0)
            .min_w(0.0)
            .px(7.0)
            .py(4.0)
            .radius(5.0)
            .fill(if column_open {
                palette.accent_soft
            } else {
                palette.surface
            })
            .border(
                1.0,
                if column_focus || column_open {
                    palette.accent
                } else {
                    palette.border
                },
            )
            .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                app.sort_dialog_open_dropdown(level, SortField::Column, tx);
            })
            .child(column_content);
        let mut level_row = row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(
                text(lead)
                    .font(palette.ui_font(11.5, 600.0))
                    .color(palette.fg_muted)
                    .shrink(),
            )
            .child(column_trigger)
            .child(
                el().key(sort_level_direction_key(level))
                    .role("button")
                    .label(format!("Sort direction: {words}"))
                    .press_on_return()
                    .focusable(true)
                    .w(128.0)
                    .shrink()
                    .px(7.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(if direction_open {
                        palette.accent_soft
                    } else {
                        palette.surface
                    })
                    .border(
                        1.0,
                        if direction_focus || direction_open {
                            palette.accent
                        } else {
                            palette.border
                        },
                    )
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.sort_dialog_open_dropdown(level, SortField::Direction, tx);
                    })
                    .child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .gap(4.0)
                            .center_y()
                            .child(
                                text(words)
                                    .font(palette.ui_font(12.0, 500.0))
                                    .color(palette.fg)
                                    .truncate()
                                    .shrink()
                                    .min_w(0.0),
                            )
                            .child(
                                text("▾")
                                    .font(palette.ui_font(11.0, 500.0))
                                    .color(palette.fg_muted),
                            ),
                    ),
            );
        if dialog.has_remove_controls() {
            let remove_focus = dialog.focus == SortFocus::LevelRemove(level);
            level_row = level_row.child(
                el().key(sort_level_remove_key(level))
                    .role("button")
                    .label(format!("Remove sort level {}", level + 1))
                    .press_on_return()
                    .focusable(true)
                    .shrink()
                    .px(6.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(if remove_focus {
                        palette.accent_soft
                    } else {
                        palette.surface
                    })
                    .border(
                        1.0,
                        if remove_focus {
                            palette.accent
                        } else {
                            palette.border
                        },
                    )
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.sort_dialog_remove_level(level, tx);
                    })
                    .child(
                        text("Remove")
                            .font(palette.ui_font(11.5, 500.0))
                            .color(palette.fg_muted),
                    ),
            );
        }
        content = content.child(level_row);
        if let Some(list) = sort_dialog_dropdown(state, palette, dialog, level) {
            content = content.child(list);
        }
    }

    let has_unused = !dialog.unused_columns().is_empty();
    let add_focus = dialog.focus == SortFocus::Add;
    content = content.child(
        el().key(SORT_ADD_KEY)
            .role("button")
            .label("Add another column")
            .disabled(!has_unused)
            .focusable(has_unused)
            .press_on_return()
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(if add_focus && has_unused {
                palette.accent_soft
            } else {
                palette.surface
            })
            .border(
                1.0,
                if add_focus && has_unused {
                    palette.accent
                } else {
                    palette.border
                },
            )
            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                app.sort_dialog_add_level(tx);
            })
            .child(
                text("Add another column")
                    .font(palette.ui_font(11.5, 550.0))
                    .color(if has_unused {
                        palette.accent
                    } else {
                        palette.fg_subtle
                    }),
            ),
    );
    if let Some(error) = &dialog.error {
        content = content.child(
            text(error.clone())
                .key(SORT_ERROR_KEY)
                .font(palette.ui_font(12.0, 500.0))
                .color(palette.danger)
                .wrap(),
        );
    }
    let cancel_focus = dialog.focus == SortFocus::Cancel;
    let apply_focus = dialog.focus == SortFocus::Apply;
    content = content.child(
        row()
            .gap(8.0)
            .justify_end()
            .child(
                el().key(SORT_CANCEL_KEY)
                    .role("button")
                    .label("Cancel")
                    .focusable(true)
                    .press_on_return()
                    .px(10.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(
                        1.0,
                        if cancel_focus {
                            palette.accent
                        } else {
                            palette.border
                        },
                    )
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.close_sort_dialog(tx);
                    })
                    .child(
                        text("Cancel")
                            .font(palette.ui_font(12.0, 500.0))
                            .color(palette.fg_muted),
                    ),
            )
            .child(
                el().key(SORT_APPLY_KEY)
                    .role("button")
                    .label("Sort")
                    .focusable(true)
                    .press_on_return()
                    .px(10.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(palette.accent)
                    .border(
                        1.0,
                        if apply_focus {
                            palette.fg
                        } else {
                            palette.accent
                        },
                    )
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.apply_sort_dialog(tx);
                    })
                    .child(
                        text("Sort")
                            .font(palette.ui_font(12.0, 600.0))
                            .color(palette.surface),
                    ),
            ),
    );
    let shell_width = state
        .spreadsheet
        .toolbar
        .shell_rect
        .map(|rect| rect[2])
        .unwrap_or(1280.0);
    let width = (shell_width - 24.0).clamp(250.0, 420.0);
    let extra_levels = dialog.order.len().saturating_sub(1) as f32 * 38.0;
    let dropdown_extra = if dialog.dropdown.is_some() {
        110.0
    } else {
        0.0
    };
    let height = 236.0 + extra_levels + dropdown_extra;
    let (x, y) = panel_position(state, width, height);
    Some(
        el().key("sheet-sort-panel")
            .absolute(x, y)
            .w(width)
            .child(palette.style_modal(content.padding(12.0).w_full().min_w(0.0))),
    )
}

pub fn filter_panel(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let panel = state.spreadsheet.filters.panel.as_ref()?;
    let entry = state.spreadsheet.filters.sheets.get(&panel.sheet)?;
    let col0 = panel.column as usize;
    let letter = crate::sheet_actions::column_label(col0);
    let title_name = column_heading_name(&state.spreadsheet, panel.table, panel.column)
        .unwrap_or_else(|| format!("Column {letter}"));
    let apply_reason = filter_panel_apply_reason(panel, entry);
    let cache_loaded = entry
        .caches
        .get(&panel.column)
        .is_some_and(|cache| cache.loaded);
    let list_height = match panel.tab {
        FilterTab::Values if cache_loaded => {
            (panel.visible_indices.len().clamp(1, 500) as f32 * 24.0).max(24.0)
        }
        FilterTab::Values => 28.0,
        FilterTab::Conditions => 0.0,
    };
    let mut content = col()
        .key(FILTER_PANEL_KEY)
        .gap(7.0)
        .w_full()
        .min_w(0.0)
        .child(
            text(format!("Filter {title_name}"))
                .key("sheet-filter-title")
                .font(palette.ui_font(13.0, 650.0))
                .color(palette.fg),
        );
    let mut tabs = row().gap(6.0);
    for (tab, key, label) in [
        (FilterTab::Values, FILTER_TAB_VALUES_KEY, "Values"),
        (
            FilterTab::Conditions,
            FILTER_TAB_CONDITIONS_KEY,
            "Conditions",
        ),
    ] {
        let active = panel.tab == tab;
        tabs = tabs.child(
            el().key(key)
                .role("button")
                .label(label)
                .press_on_return()
                .focusable(true)
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(if active {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(
                    1.0,
                    if active {
                        palette.accent
                    } else {
                        palette.border
                    },
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(panel) = app.spreadsheet.filters.panel.as_mut() {
                        panel.tab = match tab {
                            FilterTab::Values => FilterTab::Values,
                            FilterTab::Conditions => FilterTab::Conditions,
                        };
                        panel.error = None;
                    }
                })
                .child(
                    text(label)
                        .font(palette.ui_font(12.0, if active { 600.0 } else { 500.0 }))
                        .color(if active {
                            palette.accent
                        } else {
                            palette.fg_muted
                        }),
                ),
        );
    }
    content = content.child(tabs);
    match panel.tab {
        FilterTab::Values => {
            let search = text_input(&panel.search, palette.ui_font(12.0, 450.0))
                .key(FILTER_SEARCH_KEY)
                .label("Search values")
                .placeholder("Search values", palette.fg_subtle)
                .single_line()
                .w_full()
                .min_w(0.0)
                .px(6.0)
                .py(4.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .color(palette.fg)
                .caret(palette.accent, palette.accent_soft)
                .on_edit(|app: &mut RainApp| {
                    &mut app
                        .spreadsheet
                        .filters
                        .panel
                        .as_mut()
                        .expect("filter panel open")
                        .search
                })
                .on_input_change(|app: &mut RainApp, _tx| {
                    app.refresh_filter_panel_visible();
                });
            content = content.child(search);
            content = content.child(
                row()
                    .gap(6.0)
                    .child(
                        el().key(FILTER_ALL_KEY)
                            .role("button")
                            .label("All")
                            .press_on_return()
                            .focusable(true)
                            .px(8.0)
                            .py(3.0)
                            .radius(5.0)
                            .fill(palette.surface)
                            .border(1.0, palette.border)
                            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                app.filter_panel_all(true);
                            })
                            .child(
                                text("All")
                                    .font(palette.ui_font(11.5, 500.0))
                                    .color(palette.fg),
                            ),
                    )
                    .child(
                        el().key(FILTER_NONE_KEY)
                            .role("button")
                            .label("None")
                            .press_on_return()
                            .focusable(true)
                            .px(8.0)
                            .py(3.0)
                            .radius(5.0)
                            .fill(palette.surface)
                            .border(1.0, palette.border)
                            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                app.filter_panel_all(false);
                            })
                            .child(
                                text("None")
                                    .font(palette.ui_font(11.5, 500.0))
                                    .color(palette.fg),
                            ),
                    ),
            );
            if !cache_loaded {
                let message = entry
                    .caches
                    .get(&panel.column)
                    .and_then(|cache| cache.failed.clone())
                    .map(|reason| format!("Could not load values: {reason}"))
                    .unwrap_or_else(|| "Loading values...".to_owned());
                content = content.child(
                    text(message)
                        .key("sheet-filter-loading")
                        .font(palette.ui_font(12.0, 450.0))
                        .color(palette.fg_muted),
                );
            } else {
                let total = entry
                    .caches
                    .get(&panel.column)
                    .map(|cache| cache.distinct.len())
                    .unwrap_or(0);
                let visible = panel.visible_indices.len();
                let shown = visible.min(500);
                let palette_copy = *palette;
                let visible_version = panel.visible_version;
                let list = col()
                    .key("sheet-filter-values")
                    .w_full()
                    .growth(rune::GrowthSpec::default())
                    .virtual_rows_key_with(
                        shown,
                        24.0,
                        |app: &RainApp, index, emit| {
                            let full_index = app
                                .spreadsheet
                                .filters
                                .panel
                                .as_ref()
                                .and_then(|panel| panel.visible_indices.get(index).copied())
                                .unwrap_or(index);
                            emit_filter_value_key(full_index, emit);
                        },
                        move |app: &RainApp, index| {
                            build_filter_value_row(app, &palette_copy, index)
                        },
                    )
                    .virtual_rows_version(visible_version);
                content = content.child(
                    el().key("sheet-filter-values-wrap")
                        .w_full()
                        .h(list_height)
                        .scroll(rune::ScrollSpec::default())
                        .child(list),
                );
                if visible > shown {
                    content = content.child(
                        text(format!(
                            "Showing first {shown} of {visible} values. Type in the search box to find others."
                        ))
                        .key("sheet-filter-values-note")
                        .font(palette.ui_font(11.0, 450.0))
                        .color(palette.fg_subtle)
                        .wrap(),
                    );
                }
                if visible != total {
                    content = content.child(
                        text(format!("{visible} of {total} values match the search."))
                            .key("sheet-filter-values-note")
                            .font(palette.ui_font(11.0, 450.0))
                            .color(palette.fg_subtle)
                            .wrap(),
                    );
                }
            }
        }
        FilterTab::Conditions => {
            let choices = condition_choices(panel.kind);
            let mut choice_col = col().gap(2.0).w_full();
            for (label, condition) in choices {
                let selected = condition_kind_matches(&panel.condition, &condition);
                let slug = condition_slug(&condition);
                choice_col = choice_col.child(
                    el().key(format!("sheet-filter-cond-{slug}"))
                        .role("button")
                        .label(label)
                        .press_on_return()
                        .focusable(true)
                        .w_full()
                        .px(7.0)
                        .py(3.0)
                        .radius(4.0)
                        .fill(if selected {
                            palette.accent_soft
                        } else {
                            Color::TRANSPARENT
                        })
                        .border(
                            1.0,
                            if selected {
                                palette.accent
                            } else {
                                palette.border
                            },
                        )
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.filter_panel_set_condition(condition.clone());
                        })
                        .child(
                            text(label)
                                .font(palette.ui_font(12.0, if selected { 600.0 } else { 450.0 }))
                                .color(if selected {
                                    palette.fg
                                } else {
                                    palette.fg_muted
                                }),
                        ),
                );
            }
            content = content.child(choice_col);
            let needs_value = !matches!(
                panel.condition,
                FilterCondition::Empty | FilterCondition::NotEmpty
            );
            if needs_value {
                let input_a = text_input(&panel.condition_a, palette.ui_font(12.0, 450.0))
                    .key(FILTER_COND_A_KEY)
                    .label("Filter value")
                    .single_line()
                    .w_full()
                    .min_w(0.0)
                    .px(6.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .color(palette.fg)
                    .on_edit(|app: &mut RainApp| {
                        &mut app
                            .spreadsheet
                            .filters
                            .panel
                            .as_mut()
                            .expect("filter panel open")
                            .condition_a
                    });
                content = content.child(input_a);
                let needs_second = matches!(
                    panel.condition,
                    FilterCondition::Number {
                        op: crate::sheet_filter::NumberOp::Between,
                        ..
                    }
                );
                if needs_second {
                    let input_b = text_input(&panel.condition_b, palette.ui_font(12.0, 450.0))
                        .key(FILTER_COND_B_KEY)
                        .label("Filter upper value")
                        .single_line()
                        .w_full()
                        .min_w(0.0)
                        .px(6.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .color(palette.fg)
                        .on_edit(|app: &mut RainApp| {
                            &mut app
                                .spreadsheet
                                .filters
                                .panel
                                .as_mut()
                                .expect("filter panel open")
                                .condition_b
                        });
                    content = content.child(input_b);
                }
            }
        }
    }
    if let Some(error) = &panel.error {
        content = content.child(
            text(error.clone())
                .key("sheet-filter-error")
                .font(palette.ui_font(12.0, 500.0))
                .color(palette.danger)
                .wrap(),
        );
    }
    if let Some(reason) = apply_reason {
        content = content.child(
            text(reason)
                .key("sheet-filter-apply-reason")
                .font(palette.ui_font(11.5, 450.0))
                .color(palette.fg_subtle)
                .wrap(),
        );
    }
    let has_filter = entry.columns.contains_key(&panel.column);
    let apply_disabled = apply_reason.is_some();
    content = content.child(
        row()
            .gap(8.0)
            .center_y()
            .justify_between()
            .child(if has_filter {
                el().key(FILTER_CLEAR_COLUMN_KEY)
                    .role("button")
                    .label("Clear column filter")
                    .press_on_return()
                    .focusable(true)
                    .px(8.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        let column = app
                            .spreadsheet
                            .filters
                            .panel
                            .as_ref()
                            .map(|panel| panel.column);
                        app.spreadsheet.filters.panel = None;
                        if let Some(column) = column {
                            app.clear_filter_column(column);
                        }
                        app.focus_sheet_surface(tx);
                    })
                    .child(
                        text("Clear column filter")
                            .font(palette.ui_font(11.5, 500.0))
                            .color(palette.fg_muted),
                    )
            } else {
                el()
            })
            .child(
                row()
                    .gap(6.0)
                    .child(
                        el().key(FILTER_CANCEL_KEY)
                            .role("button")
                            .label("Cancel")
                            .press_on_return()
                            .focusable(true)
                            .px(9.0)
                            .py(4.0)
                            .radius(6.0)
                            .fill(palette.surface)
                            .border(1.0, palette.border)
                            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                                app.close_filter_panel(tx);
                            })
                            .child(
                                text("Cancel")
                                    .font(palette.ui_font(12.0, 500.0))
                                    .color(palette.fg_muted),
                            ),
                    )
                    .child(
                        el().key(FILTER_APPLY_KEY)
                            .role("button")
                            .label("Apply filter")
                            .disabled(apply_disabled)
                            .press_on_return()
                            .focusable(!apply_disabled)
                            .px(9.0)
                            .py(4.0)
                            .radius(6.0)
                            .fill(if apply_disabled {
                                palette.surface
                            } else {
                                palette.accent
                            })
                            .border(
                                1.0,
                                if apply_disabled {
                                    palette.border
                                } else {
                                    palette.accent
                                },
                            )
                            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                                app.filter_panel_apply(tx);
                            })
                            .child(text("Apply").font(palette.ui_font(12.0, 600.0)).color(
                                if apply_disabled {
                                    palette.fg_subtle
                                } else {
                                    palette.surface
                                },
                            )),
                    ),
            ),
    );
    let shell_width = state
        .spreadsheet
        .toolbar
        .shell_rect
        .map(|rect| rect[2])
        .unwrap_or(1280.0);
    let width = (shell_width - 24.0).clamp(260.0, 340.0);
    let estimated_height = match panel.tab {
        FilterTab::Values => 190.0 + list_height + if apply_reason.is_some() { 24.0 } else { 0.0 },
        FilterTab::Conditions => 330.0,
    };
    let (x, y) = panel_position(state, width, estimated_height);
    Some(
        el().key("sheet-filter-panel-wrap")
            .absolute(x, y)
            .w(width)
            .child(palette.style_modal(content.padding(12.0).w_full().min_w(0.0))),
    )
}

fn emit_filter_value_key(value: usize, emit: &mut dyn FnMut(&str)) {
    const PREFIX: &[u8] = b"sheet-filter-value-";
    let mut buf = [0u8; 48];
    let mut digits = [0u8; 20];
    let mut value = value;
    let mut digits_len = 0usize;
    loop {
        digits[digits_len] = b'0' + (value % 10) as u8;
        digits_len += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let total = PREFIX.len() + digits_len;
    if total <= buf.len() {
        buf[..PREFIX.len()].copy_from_slice(PREFIX);
        for index in 0..digits_len {
            buf[PREFIX.len() + index] = digits[digits_len - 1 - index];
        }
        if let Ok(text) = std::str::from_utf8(&buf[..total]) {
            emit(text);
            return;
        }
    }
    let key = filter_value_key(value);
    emit(&key);
}

fn build_filter_value_row(app: &RainApp, palette: &ThemePalette, index: usize) -> El {
    let Some(panel) = app.spreadsheet.filters.panel.as_ref() else {
        return el();
    };
    let Some(entry) = app.spreadsheet.filters.sheets.get(&panel.sheet) else {
        return el();
    };
    let Some(cache) = entry.caches.get(&panel.column) else {
        return el();
    };
    let Some(&full_index) = panel.visible_indices.get(index) else {
        return el();
    };
    let Some((key, count)) = cache.distinct.get(full_index) else {
        return el();
    };
    let checked = panel.is_selected(key);
    let value_label = filter_value_label(key);
    let aria = format!("{value_label} ({count})");
    let click_key = key.clone();
    let palette_copy = *palette;
    row()
        .key(filter_value_key(full_index))
        .role("checkbox")
        .checked(checked)
        .label(aria)
        .press_on_return()
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .py(3.0)
        .px(6.0)
        .radius(4.0)
        .center_y()
        .fill(Color::TRANSPARENT)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.filter_panel_toggle_value(&click_key);
        })
        .child(
            el().w(18.0)
                .h(18.0)
                .radius(palette_copy.checkbox_radius)
                .fill(if checked {
                    palette_copy.checkbox_checked_bg
                } else {
                    palette_copy.surface
                })
                .border(
                    1.0,
                    if checked {
                        palette_copy.checkbox_checked_bg
                    } else {
                        palette_copy.border_strong
                    },
                )
                .center()
                .child(
                    text(if checked { "✓" } else { "" })
                        .font(rune::TextStyle::new(11.0, 700.0).family(rune::Family::Sans))
                        .color(Color::WHITE),
                ),
        )
        .child(
            text(value_label)
                .font(palette_copy.ui_font(12.0, 450.0))
                .color(palette_copy.fg)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(format!("({count})"))
                .font(palette_copy.ui_font(11.0, 450.0))
                .color(palette_copy.fg_subtle)
                .shrink(),
        )
}

fn condition_kind_matches(current: &FilterCondition, choice: &FilterCondition) -> bool {
    match (current, choice) {
        (FilterCondition::Empty, FilterCondition::Empty) => true,
        (FilterCondition::NotEmpty, FilterCondition::NotEmpty) => true,
        (FilterCondition::Number { op: a, .. }, FilterCondition::Number { op: b, .. }) => a == b,
        (FilterCondition::Text { op: a, .. }, FilterCondition::Text { op: b, .. }) => a == b,
        _ => false,
    }
}

fn condition_slug(condition: &FilterCondition) -> &'static str {
    use crate::sheet_filter::{NumberOp, TextOp};
    match condition {
        FilterCondition::Number { op, .. } => match op {
            NumberOp::Equals => "equals",
            NumberOp::MoreThan => "more",
            NumberOp::LessThan => "less",
            NumberOp::Between => "between",
        },
        FilterCondition::Text { op, .. } => match op {
            TextOp::Contains => "contains",
            TextOp::StartsWith => "starts",
            TextOp::Is => "is",
        },
        FilterCondition::Empty => "empty",
        FilterCondition::NotEmpty => "not-empty",
    }
}

pub fn hidden_warning(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let pending = state.spreadsheet.filters.pending_hidden.as_ref()?;
    Some(
        row()
            .key(HIDDEN_WARNING_KEY)
            .w_full()
            .px(16.0)
            .py(6.0)
            .gap(10.0)
            .center_y()
            .fill(palette.warning_soft)
            .border(1.0, palette.warning)
            .child(
                text(pending.message.clone())
                    .key("sheet-hidden-warning-text")
                    .font(palette.ui_font(12.5, 500.0))
                    .color(palette.fg)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                el().key(HIDDEN_CONFIRM_KEY)
                    .role("button")
                    .label("Change hidden rows")
                    .press_on_return()
                    .focusable(true)
                    .px(9.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(palette.accent_soft)
                    .border(1.0, palette.accent)
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.confirm_hidden_edit(tx);
                    })
                    .child(
                        text("Change hidden rows")
                            .font(palette.ui_font(12.0, 550.0))
                            .color(palette.accent),
                    ),
            )
            .child(
                el().key(HIDDEN_CANCEL_KEY)
                    .role("button")
                    .label("Cancel")
                    .press_on_return()
                    .focusable(true)
                    .px(9.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.cancel_hidden_edit(tx);
                    })
                    .child(
                        text("Cancel")
                            .font(palette.ui_font(12.0, 500.0))
                            .color(palette.fg_muted),
                    ),
            ),
    )
}

pub fn sort_outline(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let dialog = state.spreadsheet.sort_dialog.as_ref()?;
    let range = dialog.moving_range();
    let (x, y, w, h) = state.spreadsheet.grid_range_rect(range);
    Some(
        el().key(SORT_OUTLINE_KEY)
            .role("presentation")
            .label(format!("Rows to sort {range}"))
            .absolute(x - 1.0, y - 1.0)
            .w(w + 2.0)
            .h(h + 2.0)
            .border(2.0, palette.accent)
            .fill(Color::TRANSPARENT),
    )
}

pub fn sort_filter_backdrops(state: &RainApp, palette: &ThemePalette) -> Vec<El> {
    let mut out = Vec::new();
    if state.spreadsheet.sort_dialog.is_some() {
        out.push(
            el().key("sheet-sort-backdrop")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(Color::BLACK.alpha(0.18))
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.close_sort_dialog(tx);
                }),
        );
    }
    if state.spreadsheet.filters.panel.is_some() {
        out.push(
            el().key(FILTER_BACKDROP_KEY)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(Color::BLACK.alpha(0.18))
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.close_filter_panel(tx);
                }),
        );
    }
    let _ = palette;
    out
}

pub fn filter_status(state: &RainApp) -> Option<(String, bool)> {
    let filter = state.spreadsheet.active_sheet_filter()?;
    let shown = filter.shown_table_rows();
    let total = filter.total_table_rows();
    Some((format!("Filtered: {shown} of {total} rows"), true))
}

pub fn filter_status_key() -> &'static str {
    FILTER_STATUS_KEY
}

pub fn filter_clear_all_key() -> &'static str {
    FILTER_CLEAR_ALL_KEY
}

pub fn filter_clear_column_key() -> &'static str {
    FILTER_CLEAR_COLUMN_KEY
}

pub fn filter_focus_marker(focus: &FilterFocus) -> &'static str {
    match focus {
        FilterFocus::Search => "search",
        FilterFocus::ValueList => "values",
        FilterFocus::TabValues => "tab-values",
        FilterFocus::TabConditions => "tab-conditions",
        FilterFocus::All => "all",
        FilterFocus::None => "none",
        FilterFocus::Condition => "condition",
        FilterFocus::ConditionA => "cond-a",
        FilterFocus::ConditionB => "cond-b",
        FilterFocus::Apply => "apply",
        FilterFocus::Cancel => "cancel",
        FilterFocus::ClearColumn => "clear-column",
    }
}
