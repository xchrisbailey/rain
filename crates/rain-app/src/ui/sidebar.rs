//! Elevated 260 px workspace sidebar with bespoke Rain brand mark, primary CTA,
//! search bar, smart navigation, tree-guided folders, recent pages, and Vault Status card.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rain_core::{ConnectionMode, PagePath, PageSummary, ThemeMode};
use rune::{
    Color, El, Family, Key, ScrollSpec, TextEdit, TextStyle, Tx, col, edit_access_opt, el, icon,
    row, text, text_input,
};

use crate::app::{ActiveView, RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

const SIDEBAR_WIDTH: f32 = 260.0;
const TABULAR: &str = "'tnum' 1";

/// Renders the collapsible 260 px sidebar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let brand_style = TextStyle::new(17.5, 650.0)
        .family(Family::Named("New York, Georgia, serif"))
        .tracking(-0.2);
    let body_style = TextStyle::new(13.0, 460.0).family(Family::Sans);
    let active_style = TextStyle::new(13.0, 600.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);
    let count_style = TextStyle::new(11.0, 500.0)
        .family(Family::Sans)
        .features(TABULAR);
    let section_style = TextStyle::new(10.5, 620.0)
        .family(Family::Sans)
        .tracking(0.8);
    let kbd_style = TextStyle::new(10.5, 500.0).family(Family::Mono);
    let mono_num = TextStyle::new(10.5, 500.0)
        .family(Family::Mono)
        .features(TABULAR);

    // Subtle top macOS traffic-light drag band with trailing collapse button
    let collapse_btn = el()
        .key("sidebar-collapse-btn")
        .role("button")
        .label("Hide Sidebar")
        .w(26.0)
        .h(26.0)
        .radius(6.0)
        .hover(palette.surface_hover)
        .center()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.sidebar_open = false;
            app.settings.sidebar_open = false;
        })
        .child(icon(&icons::PANEL_LEFT, 14.0).color(palette.fg_muted));

    // Brand header: Rain mark badge + serif wordmark + quick actions
    let mut header_actions = row().gap(2.0).center_y().child(
        el().key("sidebar-quick-search-btn")
            .role("button")
            .label("Search Vault")
            .w(28.0)
            .h(28.0)
            .radius(7.0)
            .hover(palette.surface_hover)
            .center()
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.open_palette();
            })
            .child(icon(&icons::SEARCH, 14.0).color(palette.fg_muted)),
    );
    if chrome.leading_inset <= 0.0 {
        header_actions = header_actions.child(collapse_btn.clone());
    }

    let header = row()
        .key("sidebar-header")
        .w_full()
        .px(12.0)
        .pt(if chrome.leading_inset > 0.0 {
            4.0
        } else {
            10.0
        })
        .pb(10.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    el().w(26.0)
                        .h(26.0)
                        .radius(7.0)
                        .fill(palette.cta_bg)
                        .center()
                        .child(icon(&icons::RAIN_MARK, 16.0).color(palette.cta_fg)),
                )
                .child(text("Rain").font(brand_style).color(palette.fg)),
        )
        .child(header_actions);

    // Primary high-contrast CTA button
    let new_page_btn = row()
        .key("sidebar-new-page")
        .role("button")
        .label("New Page")
        .w_full()
        .px(12.0)
        .py(8.5)
        .radius(9.0)
        .fill(palette.cta_bg)
        .hover(palette.cta_bg_hover)
        .shadow(1.0, 3.0, palette.card_shadow)
        .justify_between()
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.create_untitled_page();
        })
        .child(
            row()
                .gap(7.0)
                .center_y()
                .child(icon(&icons::PLUS, 14.0).color(palette.cta_fg))
                .child(
                    text("New page")
                        .font(TextStyle::new(13.0, 560.0).family(Family::Sans))
                        .color(palette.cta_fg),
                ),
        )
        .child(text("⌘N").font(kbd_style).color(palette.cta_fg_muted));

    // Sleek search trigger bar (Cmd+K)
    let search_btn = row()
        .key("sidebar-search-btn")
        .role("button")
        .label("Quick Switcher")
        .w_full()
        .px(10.0)
        .py(6.5)
        .radius(8.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .justify_between()
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_palette();
        })
        .child(
            row()
                .gap(7.0)
                .center_y()
                .child(icon(&icons::SEARCH, 13.0).color(palette.fg_subtle))
                .child(
                    text("Search vault...")
                        .font(TextStyle::new(12.5, 450.0).family(Family::Sans))
                        .color(palette.fg_subtle),
                ),
        )
        .child(
            el().px(5.0)
                .py(1.5)
                .radius(4.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(text("⌘K").font(kbd_style).color(palette.fg_subtle)),
        );

    // Smart navigation: Inbox + Todos
    let active_path = state.doc.as_ref().map(|d| &d.path);
    let inbox_active = state.active_view == ActiveView::Editor
        && active_path.is_some_and(|p| p.as_str().eq_ignore_ascii_case("inbox.md"));
    let inbox_open = state
        .pages
        .iter()
        .find(|p| p.path.as_str().eq_ignore_ascii_case("inbox.md"))
        .map_or(0, |p| p.open_todos);

    let mut inbox_row = row()
        .key("sidebar-inbox-btn")
        .role("button")
        .label("Inbox")
        .w_full()
        .px(9.0)
        .py(6.0)
        .radius(7.0)
        .fill(if inbox_active {
            palette.surface_active
        } else {
            Color::TRANSPARENT
        })
        .hover(if inbox_active {
            palette.surface_active
        } else {
            palette.surface_hover
        })
        .justify_between()
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_or_create_wikilink("Inbox");
        })
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::INBOX, 14.0).color(if inbox_active {
                    palette.fg
                } else {
                    palette.fg_muted
                }))
                .child(
                    text("Inbox")
                        .font(if inbox_active {
                            active_style
                        } else {
                            body_style
                        })
                        .color(if inbox_active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        }),
                ),
        );
    if inbox_open > 0 {
        inbox_row = inbox_row.child(
            el().px(6.0)
                .py(1.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text(inbox_open.to_string())
                        .font(count_style)
                        .color(palette.fg_muted),
                ),
        );
    }

    let open_count = state.open_todo_count();
    let todos_active = state.active_view == ActiveView::Todos;
    let mut todos_row = row()
        .key("sidebar-todos-btn")
        .role("button")
        .label("Todos")
        .w_full()
        .px(9.0)
        .py(6.0)
        .radius(7.0)
        .fill(if todos_active {
            palette.surface_active
        } else {
            Color::TRANSPARENT
        })
        .hover(if todos_active {
            palette.surface_active
        } else {
            palette.surface_hover
        })
        .justify_between()
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_todos_view();
        })
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::CHECK_SQUARE, 14.0).color(if todos_active {
                    palette.fg
                } else {
                    palette.fg_muted
                }))
                .child(
                    text("Todos")
                        .font(if todos_active {
                            active_style
                        } else {
                            body_style
                        })
                        .color(if todos_active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        }),
                ),
        );
    if open_count > 0 {
        todos_row = todos_row.child(
            el().key("sidebar-todos-badge")
                .px(6.0)
                .py(1.0)
                .radius(6.0)
                .fill(if todos_active {
                    palette.cta_bg
                } else {
                    palette.accent_soft
                })
                .child(
                    text(open_count.to_string())
                        .font(count_style)
                        .color(if todos_active {
                            palette.cta_fg
                        } else {
                            palette.accent
                        }),
                ),
        );
    }

    // Inline rename bar when active
    let rename_bar = state.renaming_page.as_ref().map(|(target_path, edit)| {
        let from = target_path.clone();
        col()
            .key("sidebar-rename-bar")
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(4.0)
            .radius(7.0)
            .fill(palette.surface)
            .border(1.0, palette.accent)
            .child(
                text(format!("Rename {}", target_path.file_name()))
                    .font(small_style)
                    .color(palette.fg_muted)
                    .truncate(),
            )
            .child(
                text_input(edit, body_style)
                    .key("sidebar-rename-input")
                    .label("Rename page")
                    .w_full()
                    .px(6.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(palette.well)
                    .color(palette.fg)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .autofocus()
                    .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                        app.renaming_page.as_mut().map(|(_, e)| e)
                    }))
                    .on_submit(move |app: &mut RainApp, _tx| {
                        if let Some((orig, ed)) = app.renaming_page.take() {
                            let next_raw = ed.text.trim().to_owned();
                            if !next_raw.is_empty()
                                && let Ok(to) = PagePath::normalize_with_extension(&next_raw)
                                && to != orig
                            {
                                app.rename_page(orig, to);
                            }
                        }
                    })
                    .on_input_key(|app: &mut RainApp, ev, _tx| {
                        if ev.key == Key::Escape {
                            app.renaming_page = None;
                            true
                        } else {
                            false
                        }
                    }),
            )
            .child(
                text(format!("From: {from}"))
                    .font(TextStyle::new(10.0, 400.0).family(Family::Mono))
                    .color(palette.fg_subtle)
                    .truncate(),
            )
    });

    // Scrollable workspace tree: PAGES, FOLDERS (with guide lines), RECENT
    let mut tree = col().key("sidebar-tree").w_full().gap(2.0);
    let (root_pages, folders) = group_pages(&state.pages);

    // PAGES section
    tree = tree.child(section_header(
        "PAGES",
        Some(root_pages.len().to_string()),
        palette,
        section_style,
        count_style,
    ));
    for page in root_pages {
        let is_active = state.active_view == ActiveView::Editor && active_path == Some(&page.path);
        tree = tree.child(page_row(
            page,
            is_active,
            palette,
            body_style,
            active_style,
            count_style,
        ));
    }

    // FOLDERS section with tree guide lines
    if !folders.is_empty() {
        tree = tree.child(el().w_full().h(10.0)).child(section_header(
            "FOLDERS",
            Some(folders.len().to_string()),
            palette,
            section_style,
            count_style,
        ));
        for (folder, pages) in folders {
            let collapsed = state.collapsed_folders.contains(&folder);
            let folder_id = folder.clone();
            let chev_icon = if collapsed {
                &icons::CHEVRON_RIGHT
            } else {
                &icons::CHEVRON_DOWN
            };
            tree = tree.child(
                row()
                    .key(format!("sidebar-folder-{folder}"))
                    .role("button")
                    .label(format!("Folder {folder}"))
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(5.0)
                    .gap(6.0)
                    .radius(6.0)
                    .hover(palette.surface_hover)
                    .justify_between()
                    .center_y()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        if !app.collapsed_folders.remove(&folder_id) {
                            app.collapsed_folders.insert(folder_id.clone());
                        }
                    })
                    .child(
                        row()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(6.0)
                            .center_y()
                            .child(icon(chev_icon, 12.0).color(palette.fg_subtle))
                            .child(icon(&icons::FOLDER, 13.5).color(palette.fg_muted))
                            .child(
                                el().grow(1.0).min_w(0.0).clip_x().child(
                                    text(&folder)
                                        .font(TextStyle::new(12.5, 500.0).family(Family::Sans))
                                        .color(palette.fg_muted)
                                        .truncate(),
                                ),
                            ),
                    )
                    .child(
                        text(pages.len().to_string())
                            .font(count_style)
                            .color(palette.fg_subtle),
                    ),
            );
            if !collapsed {
                let len = pages.len();
                for (i, page) in pages.into_iter().enumerate() {
                    let is_last = i + 1 == len;
                    let is_active =
                        state.active_view == ActiveView::Editor && active_path == Some(&page.path);
                    tree = tree.child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .center_y()
                            .child(tree_guide(is_last, palette.guide_line))
                            .child(el().grow(1.0).min_w(0.0).child(page_row(
                                page,
                                is_active,
                                palette,
                                body_style,
                                active_style,
                                count_style,
                            ))),
                    );
                }
            }
        }
    }

    // RECENT section (up to 3 most recently updated pages)
    let recent = recent_pages(&state.pages, 3);
    if !recent.is_empty() {
        let now = Utc::now();
        tree = tree.child(el().w_full().h(12.0)).child(
            row()
                .w_full()
                .px(8.0)
                .pb(4.0)
                .justify_between()
                .center_y()
                .child(text("RECENT").font(section_style).color(palette.fg_subtle))
                .child(icon(&icons::CLOCK, 11.5).color(palette.fg_subtle)),
        );
        for (page, age) in recent {
            let p_open = page.path.as_str().to_owned();
            let age_label = format_relative_age(now, age);
            tree = tree.child(
                row()
                    .key(format!("sidebar-recent-{}", page.path))
                    .role("button")
                    .label(format!("Recent: {}", page.title))
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(4.5)
                    .gap(7.0)
                    .radius(6.0)
                    .hover(palette.surface_hover)
                    .justify_between()
                    .center_y()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_page(&p_open);
                    })
                    .child(
                        row()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(7.0)
                            .center_y()
                            .child(icon(&icons::FILE_TEXT, 12.5).color(palette.fg_subtle))
                            .child(
                                el().grow(1.0).min_w(0.0).clip_x().child(
                                    text(&page.title)
                                        .font(TextStyle::new(12.5, 440.0).family(Family::Sans))
                                        .color(palette.fg_muted)
                                        .truncate(),
                                ),
                            ),
                    )
                    .child(text(age_label).font(mono_num).color(palette.fg_subtle)),
            );
        }
    }

    let mut top_controls = col()
        .w_full()
        .px(10.0)
        .gap(7.0)
        .child(new_page_btn)
        .child(search_btn)
        .child(
            col()
                .w_full()
                .pt(2.0)
                .gap(2.0)
                .child(inbox_row)
                .child(todos_row),
        );
    if let Some(rb) = rename_bar {
        top_controls = top_controls.child(rb);
    }
    top_controls = top_controls.child(
        el().w_full()
            .pt(4.0)
            .child(el().w_full().h(1.0).fill(palette.border)),
    );

    let scroll_area = col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .px(10.0)
        .pt(8.0)
        .pb(8.0)
        .scroll(ScrollSpec::default())
        .child(tree);

    // Elevated bottom Vault Status card + utility strip
    let footer = vault_footer(state, palette, small_style, mono_num);

    let mut sidebar = col()
        .key("sidebar")
        .w(SIDEBAR_WIDTH)
        .min_w(SIDEBAR_WIDTH)
        .h_full()
        .fill(palette.sidebar_bg);
    if chrome.leading_inset > 0.0 {
        sidebar = sidebar.child(
            row()
                .key("sidebar-titlebar-drag")
                .w_full()
                .h(chrome.bar_height)
                .pl(chrome.leading_inset + 8.0)
                .pr(10.0)
                .justify_end()
                .center_y()
                .window_drag()
                .child(collapse_btn),
        );
    }
    sidebar
        .child(header)
        .child(top_controls)
        .child(scroll_area)
        .child(footer)
}

fn section_header(
    label: &'static str,
    count: Option<String>,
    palette: &ThemePalette,
    section_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let mut r = row()
        .w_full()
        .px(8.0)
        .pb(4.0)
        .justify_between()
        .center_y()
        .child(text(label).font(section_style).color(palette.fg_subtle));
    if let Some(c) = count {
        r = r.child(text(c).font(count_style).color(palette.fg_subtle));
    }
    r
}

fn tree_guide(is_last: bool, color: Color) -> El {
    // 18 px leading gutter with crisp L-shaped tree connector (stem stops at mid-height on last item).
    el().w(18.0)
        .h(28.0)
        .child(
            el().w(1.0)
                .h(if is_last { 14.0 } else { 28.0 })
                .ml(8.0)
                .fill(color),
        )
        .child(
            el().w(8.0)
                .h(1.0)
                .pin(Some(14.0), None, None, Some(8.0))
                .fill(color),
        )
}

fn page_row(
    page: &PageSummary,
    is_active: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    active_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let path_for_open = page.path.as_str().to_owned();
    let path_for_rename = page.path.clone();
    let path_for_delete = page.path.clone();
    let mut r = row()
        .key(format!("sidebar-page-{}", page.path))
        .role("button")
        .label(page.title.clone())
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(5.0)
        .gap(7.0)
        .radius(6.0)
        .fill(if is_active {
            palette.surface_active
        } else {
            Color::TRANSPARENT
        })
        .hover(if is_active {
            palette.surface_active
        } else {
            palette.surface_hover
        })
        .press(palette.surface_active)
        .center_y()
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.open_page(&path_for_open);
        })
        .child(icon(&icons::FILE_TEXT, 13.0).color(if is_active {
            palette.fg
        } else {
            palette.fg_subtle
        }))
        .child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(&page.title)
                    .font(if is_active { active_style } else { body_style })
                    .color(if is_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    })
                    .truncate(),
            ),
        );

    if is_active {
        r = r
            .child(
                el().key(format!("sidebar-rename-btn-{}", page.path))
                    .role("button")
                    .label("Rename page")
                    .w(20.0)
                    .h(20.0)
                    .radius(4.0)
                    .hover(palette.surface)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        let initial = path_for_rename.as_str().to_owned();
                        app.renaming_page = Some((path_for_rename.clone(), TextEdit::new(initial)));
                    })
                    .child(icon(&icons::PENCIL, 11.5).color(palette.fg_muted)),
            )
            .child(
                el().key(format!("sidebar-delete-btn-{}", page.path))
                    .role("button")
                    .label("Delete page")
                    .w(20.0)
                    .h(20.0)
                    .radius(4.0)
                    .hover(palette.danger_soft)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.delete_page(path_for_delete.clone());
                    })
                    .child(icon(&icons::TRASH, 11.5).color(palette.danger)),
            );
    } else if page.open_todos > 0 {
        r = r.child(
            text(page.open_todos.to_string())
                .font(count_style)
                .color(palette.fg_subtle),
        );
    }

    r
}

fn vault_footer(
    state: &RainApp,
    palette: &ThemePalette,
    small_style: TextStyle,
    mono_num: TextStyle,
) -> El {
    let mode_label = match state.connection.mode {
        ConnectionMode::Local => "Local Vault",
        ConnectionMode::Remote => "Remote Server",
    };
    let live = state.connection.ws_connected || state.connection.embedded_server.is_some();
    let dot_color = if live {
        palette.success
    } else {
        palette.warning
    };
    let status_word = if live { "Live" } else { "Offline" };

    let total_pages = state.pages.len();
    let total_todos: usize = state.pages.iter().map(|p| p.total_todos).sum();
    let open_todos: usize = state.pages.iter().map(|p| p.open_todos).sum();
    let done_todos = total_todos.saturating_sub(open_todos);
    let todo_summary = if total_todos == 0 {
        "All clear".to_owned()
    } else {
        format!("{done_todos}/{total_todos} todos")
    };

    let mut progress_track = row()
        .w_full()
        .h(4.0)
        .radius(2.0)
        .fill(palette.well)
        .clip_x();
    if total_todos == 0 {
        progress_track = progress_track.child(el().grow(1.0).h(4.0).fill(palette.accent_soft));
    } else {
        if done_todos > 0 {
            progress_track = progress_track.child(el().grow(done_todos as f32).h(4.0).fill(
                if open_todos == 0 {
                    palette.success
                } else {
                    palette.accent
                },
            ));
        }
        if open_todos > 0 {
            progress_track = progress_track.child(el().grow(open_todos as f32).h(4.0));
        }
    }

    let card = col()
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(10.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .shadow(1.0, 4.0, palette.card_shadow)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(el().w(7.0).h(7.0).radius(4.0).fill(dot_color))
                        .child(
                            text(mode_label)
                                .font(TextStyle::new(12.0, 580.0).family(Family::Sans))
                                .color(palette.fg),
                        ),
                )
                .child(
                    text(status_word)
                        .font(TextStyle::new(11.0, 500.0).family(Family::Sans))
                        .color(if live {
                            palette.success
                        } else {
                            palette.warning
                        }),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text(if total_pages == 1 {
                                "1 page".to_owned()
                            } else {
                                format!("{total_pages} pages")
                            })
                            .font(mono_num)
                            .color(palette.fg_muted),
                        )
                        .child(text(todo_summary).font(mono_num).color(palette.fg_subtle)),
                )
                .child(progress_track),
        )
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            row()
                .key("sidebar-connect-btn")
                .role("button")
                .label("Connect Device")
                .w_full()
                .px(6.0)
                .py(4.0)
                .radius(6.0)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_pair_modal();
                })
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(icon(&icons::DEVICES, 13.0).color(palette.fg_muted))
                        .child(text("Connect Device").font(small_style).color(palette.fg)),
                )
                .child(icon(&icons::ARROW_UP_RIGHT, 12.0).color(palette.fg_subtle)),
        );

    let (theme_icon, theme_label) = match state.settings.theme {
        ThemeMode::Light => (&icons::SUN, "Light"),
        ThemeMode::Dark => (&icons::MOON, "Dark"),
        ThemeMode::System => (&icons::MONITOR, "System"),
    };
    let utility = row()
        .w_full()
        .px(2.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .key("sidebar-theme-btn")
                .role("button")
                .label("Cycle Theme")
                .px(6.0)
                .py(4.0)
                .gap(5.0)
                .radius(6.0)
                .hover(palette.surface_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.cycle_theme();
                })
                .child(icon(theme_icon, 12.5).color(palette.fg_subtle))
                .child(text(theme_label).font(small_style).color(palette.fg_muted)),
        )
        .child(
            row()
                .key("sidebar-reveal-btn")
                .role("button")
                .label("Reveal Vault in Finder")
                .px(6.0)
                .py(4.0)
                .gap(5.0)
                .radius(6.0)
                .hover(palette.surface_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.reveal_vault_in_finder();
                })
                .child(icon(&icons::FOLDER_OPEN, 12.5).color(palette.fg_subtle))
                .child(text("Vault").font(small_style).color(palette.fg_muted)),
        );

    col()
        .key("sidebar-footer")
        .w_full()
        .px(10.0)
        .pt(6.0)
        .pb(10.0)
        .gap(6.0)
        .child(card)
        .child(utility)
}

fn group_pages(pages: &[PageSummary]) -> (Vec<&PageSummary>, BTreeMap<String, Vec<&PageSummary>>) {
    let mut root = Vec::new();
    let mut folders: BTreeMap<String, Vec<&PageSummary>> = BTreeMap::new();
    for p in pages {
        if let Some(f) = p.path.folder() {
            folders.entry(f.to_owned()).or_default().push(p);
        } else {
            root.push(p);
        }
    }
    (root, folders)
}

fn recent_pages(pages: &[PageSummary], limit: usize) -> Vec<(&PageSummary, DateTime<Utc>)> {
    let mut items: Vec<(&PageSummary, DateTime<Utc>)> = pages
        .iter()
        .filter_map(|p| {
            let raw = p.updated_at.as_deref()?;
            let dt = DateTime::parse_from_rfc3339(raw).ok()?.with_timezone(&Utc);
            Some((p, dt))
        })
        .collect();
    items.sort_by_key(|a| std::cmp::Reverse(a.1));
    items.truncate(limit);
    items
}

fn format_relative_age(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let secs = (now - then).num_seconds().max(0);
    if secs < 60 {
        "now".to_owned()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}
