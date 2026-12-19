//! Collapsible left sidebar with search button, Todos view, folder/page tree, and connection status.

use std::collections::BTreeMap;

use rain_core::{ConnectionMode, PagePath, PageSummary};
use rune::{
    Color, El, Family, Key, ScrollSpec, TextEdit, TextStyle, Tx, col, edit_access_opt, el, row,
    text, text_input,
};

use crate::app::{ActiveView, RainApp};
use crate::ui::theme::ThemePalette;

/// Renders the collapsible 240 px sidebar.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let title_style = TextStyle::new(14.0, 650.0).family(Family::Sans);
    let body_style = TextStyle::new(13.0, 450.0).family(Family::Sans);
    let active_style = TextStyle::new(13.0, 600.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);

    // Header
    let header = row()
        .key("sidebar-header")
        .w_full()
        .px(12.0)
        .py(10.0)
        .justify_between()
        .center_y()
        .child(text("Rain").font(title_style).color(palette.fg))
        .child(
            el().key("sidebar-new-page")
                .role("button")
                .label("New Page")
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.create_untitled_page();
                })
                .child(text("+ New").font(small_style).color(palette.fg)),
        );

    // Search trigger (Cmd+K)
    let search_btn = row()
        .key("sidebar-search-btn")
        .role("button")
        .label("Quick Switcher")
        .w_full()
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .justify_between()
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.palette_open = true;
        })
        .child(text("Search...").font(body_style).color(palette.fg_subtle))
        .child(text("⌘K").font(small_style).color(palette.fg_subtle));

    // Todos smart view row + live open badge
    let open_count = state.open_todo_count();
    let todos_active = state.active_view == ActiveView::Todos;
    let mut todos_row = row()
        .key("sidebar-todos-btn")
        .role("button")
        .label("Todos")
        .w_full()
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .fill(if todos_active {
            palette.surface_active
        } else {
            Color::TRANSPARENT
        })
        .justify_between()
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.active_view = ActiveView::Todos;
        })
        .child(
            text("Todos")
                .font(if todos_active {
                    active_style
                } else {
                    body_style
                })
                .color(palette.fg),
        );
    if open_count > 0 {
        todos_row = todos_row.child(
            el().key("sidebar-todos-badge")
                .px(6.0)
                .py(1.0)
                .radius(8.0)
                .fill(palette.accent_soft)
                .child(
                    text(open_count.to_string())
                        .font(small_style)
                        .color(palette.accent),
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
            .radius(6.0)
            .fill(palette.surface)
            .border(1.0, palette.accent)
            .child(
                text(format!("Rename {}", target_path.file_name()))
                    .font(small_style)
                    .color(palette.fg_muted),
            )
            .child(
                text_input(edit, body_style)
                    .key("sidebar-rename-input")
                    .w_full()
                    .px(6.0)
                    .py(4.0)
                    .radius(4.0)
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
                    .color(palette.fg_subtle),
            )
    });

    // Folder/page tree
    let mut tree = col().key("sidebar-tree").w_full().gap(2.0);
    let active_path = state.doc.as_ref().map(|d| &d.path);
    let (root_pages, folders) = group_pages(&state.pages);

    for page in root_pages {
        let is_active = state.active_view == ActiveView::Editor && active_path == Some(&page.path);
        tree = tree.child(page_row(
            page,
            is_active,
            palette,
            body_style,
            active_style,
            small_style,
        ));
    }

    for (folder, pages) in folders {
        let collapsed = state.collapsed_folders.contains(&folder);
        let folder_id = folder.clone();
        let chevron = if collapsed { "▸" } else { "▾" };
        tree = tree.child(
            row()
                .key(format!("sidebar-folder-{folder}"))
                .role("button")
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .radius(5.0)
                .center_y()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    if !app.collapsed_folders.remove(&folder_id) {
                        app.collapsed_folders.insert(folder_id.clone());
                    }
                })
                .child(text(chevron).font(small_style).color(palette.fg_subtle))
                .child(text(&folder).font(small_style).color(palette.fg_muted)),
        );
        if !collapsed {
            for page in pages {
                let is_active =
                    state.active_view == ActiveView::Editor && active_path == Some(&page.path);
                tree = tree.child(el().w_full().pl(14.0).child(page_row(
                    page,
                    is_active,
                    palette,
                    body_style,
                    active_style,
                    small_style,
                )));
            }
        }
    }

    let mut top_controls = col()
        .w_full()
        .px(10.0)
        .gap(6.0)
        .child(search_btn)
        .child(todos_row);
    if let Some(rb) = rename_bar {
        top_controls = top_controls.child(rb);
    }

    let scroll_area = col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .px(10.0)
        .pt(8.0)
        .pb(8.0)
        .scroll(ScrollSpec::default())
        .child(tree);

    // Bottom connection status + Connect Device button
    let mode_label = match state.connection.mode {
        ConnectionMode::Local => "Local",
        ConnectionMode::Remote => "Remote",
    };
    let dot_color = if state.connection.ws_connected || state.connection.embedded_server.is_some() {
        palette.success
    } else {
        palette.warning
    };

    let footer = col()
        .key("sidebar-footer")
        .w_full()
        .px(10.0)
        .py(10.0)
        .gap(6.0)
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(el().w(7.0).h(7.0).radius(4.0).fill(dot_color))
                .child(text(mode_label).font(small_style).color(palette.fg_muted)),
        )
        .child(
            el().key("sidebar-connect-btn")
                .role("button")
                .label("Connect Device")
                .w_full()
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .center()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.pair_modal_open = true;
                })
                .child(text("Connect Device").font(small_style).color(palette.fg)),
        );

    col()
        .key("sidebar")
        .w(240.0)
        .min_w(240.0)
        .h_full()
        .fill(palette.sidebar_bg)
        .child(header)
        .child(top_controls)
        .child(scroll_area)
        .child(footer)
}

fn page_row(
    page: &PageSummary,
    is_active: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    active_style: TextStyle,
    small_style: TextStyle,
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
        .gap(4.0)
        .radius(6.0)
        .fill(if is_active {
            palette.surface_active
        } else {
            Color::TRANSPARENT
        })
        .center_y()
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.open_page(&path_for_open);
        })
        .child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(&page.title)
                    .font(if is_active { active_style } else { body_style })
                    .color(if is_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    }),
            ),
        );

    if is_active {
        r = r
            .child(
                el().key(format!("sidebar-rename-btn-{}", page.path))
                    .role("button")
                    .label("Rename page")
                    .px(4.0)
                    .py(1.0)
                    .radius(4.0)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        let initial = path_for_rename.as_str().to_owned();
                        app.renaming_page = Some((path_for_rename.clone(), TextEdit::new(initial)));
                    })
                    .child(text("✎").font(small_style).color(palette.fg_subtle)),
            )
            .child(
                el().key(format!("sidebar-delete-btn-{}", page.path))
                    .role("button")
                    .label("Delete page")
                    .px(4.0)
                    .py(1.0)
                    .radius(4.0)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.delete_page(path_for_delete.clone());
                    })
                    .child(text("×").font(small_style).color(palette.danger)),
            );
    }

    r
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
