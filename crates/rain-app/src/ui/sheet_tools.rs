//! Sort dialog, filter panel, their banner and the sort range outline.

use rain_core::SortDirection;
use rune::{El, Color, Tx, col, el, row, text, text_input};

use crate::app::RainApp;
use crate::sheet_filter::{
    ColumnKind, FilterCondition, FilterTab, FILTER_ALL_KEY, FILTER_APPLY_KEY, FILTER_BACKDROP_KEY,
    FILTER_CANCEL_KEY, FILTER_CLEAR_COLUMN_KEY, FILTER_COND_A_KEY, FILTER_COND_B_KEY,
    FILTER_NONE_KEY, FILTER_PANEL_KEY, FILTER_SEARCH_KEY, FILTER_TAB_CONDITIONS_KEY,
    FILTER_TAB_VALUES_KEY, FilterFocus, condition_choices, filter_value_key, filter_value_label,
    FILTER_CLEAR_ALL_KEY, FILTER_STATUS_KEY, HIDDEN_CANCEL_KEY,
    HIDDEN_CONFIRM_KEY, HIDDEN_WARNING_KEY,
};
use crate::sheet_sort::{
    SORT_APPLY_KEY, SORT_CANCEL_KEY, SORT_DIALOG_KEY, SORT_ERROR_KEY, SORT_HEADING_KEY,
    SORT_OUTLINE_KEY, sort_action_label, sort_column_key,
};
use crate::ui::theme::ThemePalette;

fn panel_position(palette: ThemePalette, width: f32, height: f32) -> (f32, f32) {
    let _ = palette;
    let shell = [0.0, 0.0, 1280.0, 820.0];
    let x = ((shell[2] - width) / 2.0).max(12.0);
    let y = ((shell[3] - height) / 2.0).max(70.0);
    (x, y)
}

pub fn sort_dialog(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let dialog = state.spreadsheet.sort_dialog.as_ref()?;
    let columns = dialog.range_columns();
    let mut content = col()
        .key(SORT_DIALOG_KEY)
        .gap(7.0)
        .w_full()
        .min_w(0.0)
        .child(
            text(format!("Sort {}", dialog.range))
                .key("sheet-sort-title")
                .font(palette.ui_font(13.0, 650.0))
                .color(palette.fg),
        )
        .child(
            text("The outlined range is what will move.")
                .key("sheet-sort-subtitle")
                .font(palette.ui_font(11.5, 450.0))
                .color(palette.fg_muted)
                .wrap(),
        );
    let heading_selected = dialog.focus == 0;
    let heading_label = format!(
        "Heading row: {}",
        if dialog.heading_row { "On" } else { "Off" }
    );
    content = content.child(
        el()
            .key(SORT_HEADING_KEY)
            .role("button")
            .label(heading_label.clone())
            .press_on_return()
            .focusable(true)
            .px(8.0)
            .py(5.0)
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
                    palette.border
                },
            )
            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                app.activate_sort_control(0, tx);
            })
            .child(
                text(heading_label)
                    .font(palette.ui_font(12.0, 500.0))
                    .color(palette.fg),
            ),
    );
    content = content.child(
        text("Columns (choose in priority order)")
            .font(palette.ui_font(11.0, 600.0))
            .color(palette.fg_subtle),
    );
    for (offset, column) in columns.iter().enumerate() {
        let index = offset + 1;
        let col0 = (*column - 1) as usize;
        let letter = crate::sheet_actions::column_label(col0);
        let direction = dialog.direction_for(*column);
        let detail = match direction {
            Some(SortDirection::Asc) => {
                let kind = state
                    .spreadsheet
                    .active_sheet_overview()
                    .and_then(|_| crate::sheet_sort::sort_table_around(&state.spreadsheet, col0))
                    .map(|table| crate::sheet_filter::column_kind(&state.spreadsheet, table, *column))
                    .unwrap_or(ColumnKind::Text);
                sort_action_label(kind, SortDirection::Asc).to_owned()
            }
            Some(SortDirection::Desc) => {
                let kind = state
                    .spreadsheet
                    .active_sheet_overview()
                    .and_then(|_| crate::sheet_sort::sort_table_around(&state.spreadsheet, col0))
                    .map(|table| crate::sheet_filter::column_kind(&state.spreadsheet, table, *column))
                    .unwrap_or(ColumnKind::Text);
                sort_action_label(kind, SortDirection::Desc).to_owned()
            }
            None => "Off".to_owned(),
        };
        let label = format!("Column {letter}: {detail}");
        let selected = dialog.focus == index;
        let active = direction.is_some();
        content = content.child(
            el()
                .key(sort_column_key(col0))
                .role("button")
                .label(label.clone())
                .press_on_return()
                .focusable(true)
                .px(8.0)
                .py(5.0)
                .radius(5.0)
                .fill(if selected {
                    palette.accent_soft
                } else if active {
                    palette.surface_hover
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
                .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                    app.activate_sort_control(index, tx);
                })
                .child(
                    text(label)
                        .font(palette.ui_font(12.0, if active { 600.0 } else { 450.0 }))
                        .color(if active { palette.fg } else { palette.fg_muted }),
                ),
        );
    }
    if let Some(error) = &dialog.error {
        content = content.child(
            text(error.clone())
                .key(SORT_ERROR_KEY)
                .font(palette.ui_font(12.0, 500.0))
                .color(palette.danger)
                .wrap(),
        );
    }
    content = content.child(
        row()
            .gap(8.0)
            .justify_end()
            .child(
                el()
                    .key(SORT_CANCEL_KEY)
                    .role("button")
                    .label("Cancel")
                    .focusable(true)
                    .press_on_return()
                    .px(10.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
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
                el()
                    .key(SORT_APPLY_KEY)
                    .role("button")
                    .label("Sort")
                    .focusable(true)
                    .press_on_return()
                    .px(10.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(palette.accent)
                    .border(1.0, palette.accent)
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
    let width = 340.0;
    let (x, y) = panel_position(*palette, width, 320.0);
    Some(
        el()
            .key("sheet-sort-panel")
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
    let mut content = col()
        .key(FILTER_PANEL_KEY)
        .gap(7.0)
        .w_full()
        .min_w(0.0)
        .child(
            text(format!("Filter Column {letter}"))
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
            el()
                .key(key)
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
                .border(1.0, if active { palette.accent } else { palette.border })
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
                        .color(if active { palette.accent } else { palette.fg_muted }),
                ),
        );
    }
    content = content.child(tabs);
    match panel.tab {
        FilterTab::Values => {
            let search = text_input(&panel.search, palette.ui_font(12.0, 450.0))
                .key(FILTER_SEARCH_KEY)
                .label(format!("Search values in column {letter}"))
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
                        el()
                            .key(FILTER_ALL_KEY)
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
                        el()
                            .key(FILTER_NONE_KEY)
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
            let cache_loaded = entry
                .caches
                .get(&panel.column)
                .is_some_and(|cache| cache.loaded);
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
                    el()
                        .key("sheet-filter-values-wrap")
                        .w_full()
                        .h(220.0)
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
                    el()
                        .key(format!("sheet-filter-cond-{slug}"))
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
                                .color(if selected { palette.fg } else { palette.fg_muted }),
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
    let has_filter = entry.columns.contains_key(&panel.column);
    content = content.child(
        row()
            .gap(8.0)
            .center_y()
            .justify_between()
            .child(
                if has_filter {
                    el()
                        .key(FILTER_CLEAR_COLUMN_KEY)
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
                },
            )
            .child(
                row()
                    .gap(6.0)
                    .child(
                        el()
                            .key(FILTER_CANCEL_KEY)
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
                        el()
                            .key(FILTER_APPLY_KEY)
                            .role("button")
                            .label("Apply filter")
                            .press_on_return()
                            .focusable(true)
                            .px(9.0)
                            .py(4.0)
                            .radius(6.0)
                            .fill(palette.accent)
                            .border(1.0, palette.accent)
                            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                                app.filter_panel_apply(tx);
                            })
                            .child(
                                text("Apply")
                                    .font(palette.ui_font(12.0, 600.0))
                                    .color(palette.surface),
                            ),
                    ),
            ),
    );
    let width = 340.0;
    let (x, y) = panel_position(*palette, width, 460.0);
    Some(
        el()
            .key("sheet-filter-panel-wrap")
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
    let label = format!(
        "{} {} ({count})",
        if checked { "☑" } else { "☐" },
        filter_value_label(key)
    );
    let click_key = key.clone();
    el()
        .key(filter_value_key(full_index))
        .role("button")
        .label(label.clone())
        .press_on_return()
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .px(6.0)
        .py(3.0)
        .radius(4.0)
        .fill(if checked {
            palette.surface_hover
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.filter_panel_toggle_value(&click_key);
        })
        .child(
            text(label)
                .font(palette.ui_font(12.0, 450.0))
                .color(if checked { palette.fg } else { palette.fg_muted })
                .truncate()
                .shrink()
                .min_w(0.0),
        )
}

fn condition_kind_matches(current: &FilterCondition, choice: &FilterCondition) -> bool {
    match (current, choice) {
        (FilterCondition::Empty, FilterCondition::Empty) => true,
        (FilterCondition::NotEmpty, FilterCondition::NotEmpty) => true,
        (
            FilterCondition::Number { op: a, .. },
            FilterCondition::Number { op: b, .. },
        ) => a == b,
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
                el()
                    .key(HIDDEN_CONFIRM_KEY)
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
                el()
                    .key(HIDDEN_CANCEL_KEY)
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
    let (x, y, w, h) = state.spreadsheet.grid_range_rect(dialog.range);
    Some(
        el()
            .key(SORT_OUTLINE_KEY)
            .role("presentation")
            .label(format!("Range to sort {}", dialog.range))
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
            el()
                .key("sheet-sort-backdrop")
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
            el()
                .key(FILTER_BACKDROP_KEY)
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
    Some((
        format!(
            "Filtered: {} of {} rows",
            filter.shown_table_rows(),
            filter.total_table_rows()
        ),
        true,
    ))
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
