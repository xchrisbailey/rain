//! Aggregated cross-page Todos view (`Cmd+2`).

use std::collections::BTreeMap;

use rain_core::{PagePath, TodoFilter, TodoItem};
use rune::{
    Color, El, Family, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text, text_input,
};

use crate::app::{RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// State for the Aggregated Todos view.
#[derive(Clone, Debug)]
pub struct TodosViewState {
    pub filter: TodoFilter,
    pub search: TextEdit,
    pub quick_add: TextEdit,
    pub items: Vec<TodoItem>,
}

impl Default for TodosViewState {
    fn default() -> Self {
        Self {
            filter: TodoFilter::Open,
            search: TextEdit::new(""),
            quick_add: TextEdit::new(""),
            items: Vec::new(),
        }
    }
}

/// Renders the Aggregated Todos view beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let title_style = palette.display_font(24.0, 700.0);
    let body_style = palette.ui_font(13.5, 450.0);
    let bold_style = palette.ui_font(13.0, 600.0);
    let small_style = palette.ui_font(12.0, 500.0);

    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };
    let mut top_left = row().grow(1.0).min_w(0.0).gap(10.0).center_y();
    if !state.sidebar_open {
        top_left = top_left.child(
            palette
                .style_control(
                    el().key("topbar-sidebar-btn")
                        .role("button")
                        .label("Show Sidebar")
                        .px(8.0)
                        .py(3.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.set_sidebar_open(true);
                })
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(icon(&icons::PANEL_LEFT, 13.0).color(palette.fg_muted))
                        .child(text("Sidebar").font(small_style).color(palette.fg_muted)),
                ),
        );
    }
    top_left = top_left
        .child(crate::ui::nav_history_buttons(state, palette))
        .child(
            text("Todos")
                .font(TextStyle::new(12.0, 450.0).family(Family::Mono))
                .color(palette.fg_subtle),
        );
    let topbar = row()
        .key("todos-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(12.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(top_left);

    // Filter tabs
    let tab = |label: &'static str, f: TodoFilter, key: &'static str| {
        let active = state.todos.filter == f;
        palette
            .style_control(
                el().key(key)
                    .role("tab")
                    .px(10.0)
                    .py(5.0)
                    .fill(if active {
                        palette.surface_active
                    } else {
                        palette.well
                    })
                    .border(
                        1.0,
                        if active {
                            palette.accent
                        } else {
                            palette.border
                        },
                    ),
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.todos.filter = f;
                app.refresh_todos();
            })
            .child(text(label).font(small_style).color(if active {
                palette.fg
            } else {
                palette.fg_muted
            }))
    };

    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(text("Todos").font(title_style).color(palette.fg))
        .child(
            row()
                .gap(6.0)
                .child(tab("Open", TodoFilter::Open, "todos-filter-open"))
                .child(tab("Done", TodoFilter::Done, "todos-filter-done"))
                .child(tab("All", TodoFilter::All, "todos-filter-all")),
        );

    // Inline text filter
    let search_input = palette
        .style_well(
            text_input(&state.todos.search, body_style)
                .key("todos-search-input")
                .label("Filter todos")
                .w_full()
                .px(10.0)
                .py(7.0),
        )
        .color(palette.fg)
        .placeholder("Filter todos...", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut RainApp| &mut app.todos.search);

    // Quick-capture input
    let quick_add = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            palette
                .style_well(
                    text_input(&state.todos.quick_add, body_style)
                        .key("todos-quick-add")
                        .label("Add todo to Inbox")
                        .grow(1.0)
                        .min_w(0.0)
                        .px(10.0)
                        .py(7.0),
                )
                .color(palette.fg)
                .placeholder("+ Add todo to Inbox...", palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit(|app: &mut RainApp| &mut app.todos.quick_add)
                .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                    app.quick_add_todo();
                }),
        )
        .child(
            palette
                .style_cta(
                    el().key("todos-quick-add-btn")
                        .role("button")
                        .px(13.0)
                        .py(7.0),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.quick_add_todo();
                })
                .child(text("Add").font(small_style).color(palette.cta_fg)),
        );

    // Group matching todos by page
    let q = state.todos.search.text.trim().to_ascii_lowercase();
    let mut grouped: BTreeMap<PagePath, (String, Vec<&TodoItem>)> = BTreeMap::new();
    for item in &state.todos.items {
        if !q.is_empty()
            && !item.text.to_ascii_lowercase().contains(&q)
            && !item.page_title.to_ascii_lowercase().contains(&q)
        {
            continue;
        }
        grouped
            .entry(item.page_path.clone())
            .or_insert_with(|| (item.page_title.clone(), Vec::new()))
            .1
            .push(item);
    }

    let mut column = col()
        .key("todos-column")
        .w_full()
        .max_w(740.0)
        .gap(12.0)
        .child(header);

    if !state.tags.is_empty() {
        let all_active = state.todos_tag_filter.is_none();
        let mut tag_filters = row()
            .key("todos-tag-filters")
            .w_full()
            .flex_wrap()
            .gap(6.0)
            .center_y()
            .child(
                palette
                    .style_control(
                        el().key("todos-tag-filter-all")
                            .role("tab")
                            .label("All tags")
                            .px(9.0)
                            .py(4.0)
                            .fill(if all_active {
                                palette.surface_active
                            } else {
                                palette.well
                            })
                            .border(
                                1.0,
                                if all_active {
                                    palette.accent
                                } else {
                                    palette.border
                                },
                            ),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.set_todos_tag_filter(None);
                    })
                    .child(text("All tags").font(small_style).color(if all_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    })),
            );
        for t in &state.tags {
            let active = state.todos_tag_filter.as_deref() == Some(t.tag.as_str());
            let tag_owned = t.tag.clone();
            let pill = palette
                .style_control(
                    row()
                        .key(format!("todos-tag-filter-{}", t.tag))
                        .role("tab")
                        .label(format!("#{}, {} pages", t.tag, t.count))
                        .px(9.0)
                        .py(4.0)
                        .gap(4.0)
                        .center_y()
                        .fill(if active {
                            palette.surface_active
                        } else {
                            palette.well
                        })
                        .border(
                            1.0,
                            if active {
                                palette.accent
                            } else {
                                palette.border
                            },
                        ),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_todos_tag_filter(Some(tag_owned.clone()));
                })
                .child(
                    el().max_w(160.0).clip_x().child(
                        text(format!("#{}", t.tag))
                            .font(small_style)
                            .color(if active { palette.fg } else { palette.fg_muted })
                            .truncate(),
                    ),
                )
                .child(
                    text(t.count.to_string())
                        .font(TextStyle::new(11.0, 500.0).family(Family::Sans))
                        .color(palette.fg_subtle),
                );
            tag_filters = tag_filters.child(pill);
        }
        column = column.child(tag_filters);
    }

    column = column.child(quick_add).child(search_input);

    if grouped.is_empty() {
        column = column.child(
            el().key("todos-empty").w_full().py(28.0).center().child(
                text("No matching todos.")
                    .font(body_style)
                    .color(palette.fg_subtle),
            ),
        );
    } else {
        for (page_path, (page_title, items)) in grouped {
            let p_open = page_path.as_str().to_owned();
            let mut group = palette
                .style_card(
                    col()
                        .key(format!("todos-group-{page_path}"))
                        .w_full()
                        .gap(4.0)
                        .padding(12.0),
                )
                .child(
                    row()
                        .key(format!("todos-page-jump-{page_path}"))
                        .role("button")
                        .w_full()
                        .justify_between()
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.open_page(&p_open);
                        })
                        .child(text(page_title).font(bold_style).color(palette.accent))
                        .child(
                            text(page_path.as_str())
                                .font(TextStyle::new(11.0, 400.0).family(Family::Mono))
                                .color(palette.fg_subtle),
                        ),
                );

            for item in items {
                let checked = item.checked;
                let p_toggle = item.page_path.clone();
                let idx = item.block_index;
                let p_jump = item.page_path.as_str().to_owned();

                group = group.child(
                    row()
                        .key(format!("todo-row-{}-{idx}", item.page_path))
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .py(3.0)
                        .center_y()
                        .child(
                            el().key(format!("agg-todo-check-{}-{idx}", item.page_path))
                                .role("checkbox")
                                .label("Toggle todo")
                                .w(18.0)
                                .h(18.0)
                                .radius(palette.checkbox_radius)
                                .fill(if checked {
                                    palette.checkbox_checked_bg
                                } else {
                                    palette.surface
                                })
                                .border(
                                    1.0,
                                    if checked {
                                        palette.checkbox_checked_bg
                                    } else {
                                        palette.border_strong
                                    },
                                )
                                .center()
                                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                    app.toggle_aggregated_todo(p_toggle.clone(), idx, !checked);
                                })
                                .child(
                                    text(if checked { "✓" } else { "" })
                                        .font(TextStyle::new(11.0, 700.0).family(Family::Sans))
                                        .color(Color::WHITE),
                                ),
                        )
                        .child(
                            el().grow(1.0)
                                .min_w(0.0)
                                .role("button")
                                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                    app.open_page_at_block(&p_jump, idx);
                                })
                                .child(text(&item.text).font(body_style).color(if checked {
                                    palette.fg_subtle
                                } else {
                                    palette.fg
                                })),
                        ),
                );
            }
            column = column.child(group);
        }
    }

    column = column.child(el().w_full().h(64.0));

    let mut shell = col()
        .key("todos-shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(topbar)
        .child(el().w_full().h(1.0).fill(palette.border));
    if let Some(banner) = crate::ui::update_banner::view(state, palette) {
        shell = shell.child(banner);
    }
    shell.child(
        col()
            .key("todos-view")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(ScrollSpec::default())
            .px(32.0)
            .py(24.0)
            .items_center()
            .child(column),
    )
}
