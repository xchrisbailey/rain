//! Elevated 260 px workspace sidebar with bespoke Rain brand mark, primary CTA,
//! search bar, smart navigation, recursive color/icon folders with drag-and-drop,
//! recent pages, and Vault Status card.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rain_core::{
    ConnectionMode, FolderPath, FolderSummary, PagePath, PageSummary, SpreadsheetSummary,
    ThemeMode, ThemePreset,
};
use rune::{
    Color, El, Family, Key, PayloadHoverPhase, ScrollSpec, TextEdit, TextStyle, Tx, col,
    edit_access_opt, el, icon, row, text, text_input,
};

use crate::app::{ActiveView, DropTarget, RainApp, TITLEBAR_HEIGHT, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

const SIDEBAR_WIDTH: f32 = 260.0;
const TABULAR: &str = "'tnum' 1";

/// In-app drag payload carried when dragging a page row onto a folder or Vault Root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedPage(pub PagePath);

struct FolderTreeNode<'a> {
    path: FolderPath,
    icon: Option<String>,
    color: Option<String>,
    pages: Vec<&'a PageSummary>,
    children: BTreeMap<String, FolderTreeNode<'a>>,
}

impl<'a> FolderTreeNode<'a> {
    fn total_pages(&self) -> usize {
        self.pages.len() + self.children.values().map(Self::total_pages).sum::<usize>()
    }
}

/// Renders the collapsible 260 px sidebar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let brand_style = palette.display_font(17.5, 650.0).tracking(-0.2);
    let body_style = palette.ui_font(13.0, 460.0);
    let active_style = palette.ui_font(13.0, 600.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let count_style = palette.ui_font(11.0, 500.0).features(TABULAR);
    let section_style = palette.ui_font(10.5, 620.0).tracking(0.8);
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
                .key("sidebar-brand-home-btn")
                .role("button")
                .label("Rain Home")
                .gap(8.0)
                .px(4.0)
                .py(2.0)
                .radius(7.0)
                .hover(palette.surface_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_home_view();
                })
                .child(
                    palette
                        .style_cta(el().w(26.0).h(26.0).center())
                        .child(icon(&icons::RAIN_MARK, 16.0).color(palette.cta_fg)),
                )
                .child(text("Rain").font(brand_style).color(palette.fg)),
        )
        .child(header_actions);

    // Primary high-contrast CTA button
    let new_page_btn = palette
        .style_cta(
            row()
                .key("sidebar-new-page")
                .role("button")
                .label("New Page")
                .w_full()
                .px(12.0)
                .py(8.5)
                .justify_between()
                .center_y(),
        )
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
                        .font(palette.ui_font(13.0, 560.0))
                        .color(palette.cta_fg),
                ),
        )
        .child(text("⌘N").font(kbd_style).color(palette.cta_fg_muted));

    // Sleek search trigger bar (Cmd+K)
    let search_btn = palette
        .style_well(
            row()
                .key("sidebar-search-btn")
                .role("button")
                .label("Quick Switcher")
                .w_full()
                .px(10.0)
                .py(6.5)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y(),
        )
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
                        .font(palette.ui_font(12.5, 450.0))
                        .color(palette.fg_subtle),
                ),
        )
        .child({
            let kbd_r = (palette.well_radius - 5.0).max(4.0);
            let mut kbd = el()
                .px(5.0)
                .py(1.5)
                .radius(kbd_r)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .child(text("⌘K").font(kbd_style).color(palette.fg_subtle));
            if palette.continuous_corners {
                kbd = kbd.continuous_corners();
            }
            kbd
        });

    // Smart navigation: Home + Inbox + Todos
    let home_active = state.active_view == ActiveView::Home;
    let home_row = palette
        .style_nav_item(
            row()
                .key("sidebar-home-btn")
                .role("button")
                .label("Home")
                .w_full()
                .px(9.0)
                .py(6.0)
                .justify_between()
                .center_y(),
            home_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_home_view();
        })
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::HOME, 14.0).color(if home_active {
                    palette.fg
                } else {
                    palette.fg_muted
                }))
                .child(
                    text("Home")
                        .font(if home_active {
                            active_style
                        } else {
                            body_style
                        })
                        .color(if home_active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        }),
                ),
        );

    let active_path = state.doc.as_ref().map(|d| &d.path);
    let inbox_active = state.active_view == ActiveView::Editor
        && active_path.is_some_and(|p| p.as_str().eq_ignore_ascii_case("inbox.md"));
    let inbox_open = state
        .pages
        .iter()
        .find(|p| p.path.as_str().eq_ignore_ascii_case("inbox.md"))
        .map_or(0, |p| p.open_todos);

    let mut inbox_row = palette
        .style_nav_item(
            row()
                .key("sidebar-inbox-btn")
                .role("button")
                .label("Inbox")
                .w_full()
                .px(9.0)
                .py(6.0)
                .justify_between()
                .center_y(),
            inbox_active,
        )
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
                .radius(palette.badge_radius)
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
    let mut todos_row = palette
        .style_nav_item(
            row()
                .key("sidebar-todos-btn")
                .role("button")
                .label("Todos")
                .w_full()
                .px(9.0)
                .py(6.0)
                .justify_between()
                .center_y(),
            todos_active,
        )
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
                .radius(palette.badge_radius)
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

    let calendar_today_count = state.today_calendar_event_count();
    let calendar_active = state.active_view == ActiveView::Calendar;
    let mut calendar_row = palette
        .style_nav_item(
            row()
                .key("sidebar-calendar-btn")
                .role("button")
                .label("Calendar")
                .w_full()
                .px(9.0)
                .py(6.0)
                .justify_between()
                .center_y(),
            calendar_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_calendar_view();
        })
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::CALENDAR, 14.0).color(if calendar_active {
                    palette.fg
                } else {
                    palette.fg_muted
                }))
                .child(
                    text("Calendar")
                        .font(if calendar_active {
                            active_style
                        } else {
                            body_style
                        })
                        .color(if calendar_active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        }),
                ),
        );
    if calendar_today_count > 0 {
        calendar_row = calendar_row.child(
            el().key("sidebar-calendar-badge")
                .px(6.0)
                .py(1.0)
                .radius(palette.badge_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text(calendar_today_count.to_string())
                        .font(count_style)
                        .color(palette.fg_muted),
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

    // Scrollable workspace tree: PAGES (root drop zone), FOLDERS (recursive tree), RECENT
    let mut tree = col().key("sidebar-tree").w_full().gap(2.0);
    let (root_pages, folder_tree) = build_folder_tree(&state.folders, &state.pages);

    // PAGES section header — doubles as drop target to move pages back to vault root.
    let root_drop_active = state.drag_over_target == Some(DropTarget::Root);
    let pages_header = row()
        .key("sidebar-pages-header")
        .w_full()
        .px(8.0)
        .py(3.0)
        .radius(5.0)
        .fill(if root_drop_active {
            palette.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if root_drop_active {
                palette.accent
            } else {
                Color::TRANSPARENT
            },
        )
        .justify_between()
        .center_y()
        .on_payload_hover(|app: &mut RainApp, hover, _tx| match hover.phase() {
            PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                app.drag_over_target = Some(DropTarget::Root);
            }
            PayloadHoverPhase::Leave => {
                if app.drag_over_target == Some(DropTarget::Root) {
                    app.drag_over_target = None;
                }
            }
        })
        .on_payload_drop_as::<RainApp, DraggedPage>(|app, dragged, _pt, _tx| {
            app.drag_over_target = None;
            app.move_page_to_folder(dragged.0.clone(), None);
        })
        .child(
            text("PAGES")
                .font(section_style)
                .color(if root_drop_active {
                    palette.accent
                } else {
                    palette.fg_subtle
                }),
        )
        .child(
            text(root_pages.len().to_string())
                .font(count_style)
                .color(palette.fg_subtle),
        );
    tree = tree.child(pages_header);

    for page in root_pages {
        let is_active = state.active_view == ActiveView::Editor && active_path == Some(&page.path);
        let is_pinned = state.is_page_pinned(&page.path);
        tree = tree.child(page_row(
            page,
            is_active,
            is_pinned,
            palette,
            body_style,
            active_style,
            count_style,
        ));
    }

    if !state.spreadsheets.is_empty() {
        tree = tree.child(
            row()
                .key("sidebar-spreadsheets-header")
                .w_full()
                .px(8.0)
                .pt(10.0)
                .pb(3.0)
                .justify_between()
                .center_y()
                .child(
                    text("SPREADSHEETS")
                        .font(section_style)
                        .color(palette.fg_subtle),
                )
                .child(
                    text(state.spreadsheets.len().to_string())
                        .font(count_style)
                        .color(palette.fg_subtle),
                ),
        );
        for sheet in &state.spreadsheets {
            let is_active = state.active_view == ActiveView::Spreadsheet
                && state.spreadsheet.path.as_ref() == Some(&sheet.path);
            tree = tree.child(spreadsheet_row(
                sheet,
                is_active,
                palette,
                body_style,
                active_style,
            ));
        }
    }

    // FOLDERS section — always visible with `+` icon button to create a new folder
    let folders_header = row()
        .key("sidebar-folders-header")
        .w_full()
        .px(8.0)
        .pt(10.0)
        .pb(4.0)
        .justify_between()
        .center_y()
        .child(text("FOLDERS").font(section_style).color(palette.fg_subtle))
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text(folder_tree.len().to_string())
                        .font(count_style)
                        .color(palette.fg_subtle),
                )
                .child(
                    el().key("sidebar-new-folder-btn")
                        .role("button")
                        .label("New Folder")
                        .w(18.0)
                        .h(18.0)
                        .radius(4.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.open_create_folder_modal(None);
                        })
                        .child(icon(&icons::PLUS, 11.5).color(palette.fg_muted)),
                ),
        );
    tree = tree.child(folders_header);

    if folder_tree.is_empty() {
        tree = tree.child(
            row()
                .key("sidebar-empty-folders-cta")
                .role("button")
                .label("Create first folder")
                .w_full()
                .px(8.0)
                .py(5.0)
                .gap(7.0)
                .radius(6.0)
                .hover(palette.surface_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_create_folder_modal(None);
                })
                .child(icon(&icons::FOLDER, 13.0).color(palette.fg_subtle))
                .child(
                    text("New folder...")
                        .font(TextStyle::new(12.5, 440.0).family(Family::Sans))
                        .color(palette.fg_subtle),
                ),
        );
    } else {
        for node in folder_tree.values() {
            tree = render_folder_node(
                tree,
                node,
                state,
                active_path,
                palette,
                body_style,
                active_style,
                count_style,
                Vec::new(),
            );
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
                .child(home_row)
                .child(inbox_row)
                .child(todos_row)
                .child(calendar_row),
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

    let inset = if palette.floating_sidebar {
        palette.sidebar_inset
    } else {
        0.0
    };
    let mut sidebar = palette.style_sidebar(col().key("sidebar").w_full().h_full());
    if chrome.leading_inset > 0.0 {
        let drag_h = if palette.floating_sidebar {
            TITLEBAR_HEIGHT
        } else {
            chrome.bar_height
        };
        sidebar = sidebar.child(
            row()
                .key("sidebar-titlebar-drag")
                .w_full()
                .h(drag_h)
                .pl((chrome.leading_inset - inset).max(0.0) + 8.0)
                .pr(10.0)
                .justify_end()
                .center_y()
                .window_drag()
                .child(collapse_btn),
        );
    }
    let panel = sidebar
        .child(header)
        .child(top_controls)
        .child(scroll_area)
        .child(footer);

    if palette.floating_sidebar {
        el().key("sidebar-frame")
            .w(SIDEBAR_WIDTH + inset)
            .min_w(SIDEBAR_WIDTH + inset)
            .h_full()
            .pl(inset)
            .py(inset)
            .child(panel)
    } else {
        el().key("sidebar-frame")
            .w(SIDEBAR_WIDTH)
            .min_w(SIDEBAR_WIDTH)
            .h_full()
            .child(panel)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_folder_node(
    mut container: El,
    node: &FolderTreeNode<'_>,
    state: &RainApp,
    active_path: Option<&PagePath>,
    palette: &ThemePalette,
    body_style: TextStyle,
    active_style: TextStyle,
    count_style: TextStyle,
    ancestor_continues: Vec<bool>,
) -> El {
    let collapsed = state.collapsed_folders.contains(node.path.as_str());
    let drop_target = DropTarget::Folder(node.path.clone());
    let is_drop_hover = state.drag_over_target.as_ref() == Some(&drop_target);
    let (fg_color, soft_bg) = palette.folder_color(node.color.as_deref());
    let folder_icon = icons::folder_icon_by_slug(node.icon.as_deref());
    let chev_icon = if collapsed {
        &icons::CHEVRON_RIGHT
    } else {
        &icons::CHEVRON_DOWN
    };

    let toggle_id = node.path.as_str().to_owned();
    let add_page_folder = node.path.clone();
    let edit_summary = FolderSummary {
        path: node.path.clone(),
        icon: node.icon.clone(),
        color: node.color.clone(),
        page_count: node.total_pages(),
        spreadsheet_count: 0,
    };
    let hover_target = drop_target.clone();
    let leave_target = drop_target;
    let drop_dest = node.path.clone();

    let mut folder_row = row()
        .key(format!("sidebar-folder-{}", node.path))
        .role("button")
        .label(format!("Folder {}", node.path.name()))
        .grow(1.0)
        .min_w(0.0)
        .px(6.0)
        .py(4.5)
        .gap(5.0)
        .radius(6.0)
        .fill(if is_drop_hover {
            palette.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if is_drop_hover {
                palette.accent
            } else {
                Color::TRANSPARENT
            },
        )
        .hover(if is_drop_hover {
            palette.accent_soft
        } else {
            palette.surface_hover
        })
        .justify_between()
        .center_y()
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.toggle_folder_collapsed(&toggle_id);
        })
        .on_payload_hover(move |app: &mut RainApp, hover, _tx| match hover.phase() {
            PayloadHoverPhase::Enter | PayloadHoverPhase::Over => {
                app.drag_over_target = Some(hover_target.clone());
            }
            PayloadHoverPhase::Leave => {
                if app.drag_over_target.as_ref() == Some(&leave_target) {
                    app.drag_over_target = None;
                }
            }
        })
        .on_payload_drop_as::<RainApp, DraggedPage>(move |app, dragged, _pt, _tx| {
            app.drag_over_target = None;
            app.move_page_to_folder(dragged.0.clone(), Some(&drop_dest));
        })
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(5.0)
                .center_y()
                .child(icon(chev_icon, 11.0).color(palette.fg_subtle))
                .child(
                    el().w(20.0)
                        .h(20.0)
                        .radius(5.0)
                        .fill(soft_bg)
                        .center()
                        .child(icon(folder_icon, 12.0).color(fg_color)),
                )
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text(node.path.name())
                            .font(TextStyle::new(12.5, 520.0).family(Family::Sans))
                            .color(palette.fg)
                            .truncate(),
                    ),
                ),
        )
        .child(
            row()
                .gap(2.0)
                .center_y()
                .child(
                    text(node.total_pages().to_string())
                        .font(count_style)
                        .color(palette.fg_subtle),
                )
                .child(
                    el().key(format!("sidebar-folder-add-page-{}", node.path))
                        .role("button")
                        .label(format!("New page in {}", node.path.name()))
                        .w(18.0)
                        .h(18.0)
                        .radius(4.0)
                        .hover(palette.surface)
                        .center()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.create_untitled_page_in_folder(Some(&add_page_folder));
                        })
                        .child(icon(&icons::PLUS, 10.5).color(palette.fg_subtle)),
                )
                .child(
                    el().key(format!("sidebar-folder-edit-{}", node.path))
                        .role("button")
                        .label(format!("Edit folder {}", node.path.name()))
                        .w(18.0)
                        .h(18.0)
                        .radius(4.0)
                        .hover(palette.surface)
                        .center()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.open_edit_folder_modal(&edit_summary);
                        })
                        .child(icon(&icons::SLIDERS, 10.5).color(palette.fg_subtle)),
                ),
        );

    // Prepend ancestor guide stems if nested inside a parent folder.
    if !ancestor_continues.is_empty() {
        let mut r = row().w_full().min_w(0.0).center_y();
        let last_idx = ancestor_continues.len() - 1;
        for (idx, &continues) in ancestor_continues.iter().enumerate() {
            if idx == last_idx {
                r = r.child(tree_guide(!continues, palette.guide_line));
            } else {
                r = r.child(ancestor_guide_stem(continues, palette.guide_line));
            }
        }
        folder_row = r.child(folder_row);
    }
    container = container.child(folder_row);

    if !collapsed {
        let total_entries = node.children.len() + node.pages.len();
        let mut entry_idx = 0usize;

        for child in node.children.values() {
            let is_last = entry_idx + 1 == total_entries;
            entry_idx += 1;
            let mut child_ancestors = ancestor_continues.clone();
            child_ancestors.push(!is_last);
            container = render_folder_node(
                container,
                child,
                state,
                active_path,
                palette,
                body_style,
                active_style,
                count_style,
                child_ancestors,
            );
        }

        for page in &node.pages {
            let is_last = entry_idx + 1 == total_entries;
            entry_idx += 1;
            let is_active =
                state.active_view == ActiveView::Editor && active_path == Some(&page.path);
            let mut r = row().w_full().min_w(0.0).center_y();
            for &continues in &ancestor_continues {
                r = r.child(ancestor_guide_stem(continues, palette.guide_line));
            }
            r = r.child(tree_guide(is_last, palette.guide_line)).child(
                el().grow(1.0).min_w(0.0).child(page_row(
                    page,
                    is_active,
                    state.is_page_pinned(&page.path),
                    palette,
                    body_style,
                    active_style,
                    count_style,
                )),
            );
            container = container.child(r);
        }
    }

    container
}

fn ancestor_guide_stem(continues: bool, color: Color) -> El {
    el().w(14.0).h(28.0).child(if continues {
        el().w(1.0).h(28.0).ml(6.0).fill(color)
    } else {
        el().w(1.0).h(1.0)
    })
}

fn tree_guide(is_last: bool, color: Color) -> El {
    // 14 px leading gutter with crisp L-shaped tree connector (stem stops at mid-height on last item).
    el().w(14.0)
        .h(28.0)
        .child(
            el().w(1.0)
                .h(if is_last { 14.0 } else { 28.0 })
                .ml(6.0)
                .fill(color),
        )
        .child(
            el().w(7.0)
                .h(1.0)
                .pin(Some(14.0), None, None, Some(6.0))
                .fill(color),
        )
}

fn spreadsheet_row(
    sheet: &SpreadsheetSummary,
    is_active: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    active_style: TextStyle,
) -> El {
    let path_for_open = sheet.path.clone();
    let title = sheet.path.file_stem().to_owned();
    let label = title.clone();
    palette
        .style_nav_item(
            row()
                .key(format!("sidebar-spreadsheet-{}", sheet.path))
                .role("button")
                .label(label)
                .w_full()
                .min_w(0.0)
                .px(7.0)
                .py(5.0)
                .gap(6.0),
            is_active,
        )
        .press(palette.surface_active)
        .center_y()
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.open_spreadsheet(path_for_open.clone());
        })
        .child(icon(&icons::SHEET, 13.0).color(if is_active {
            palette.fg
        } else {
            palette.fg_subtle
        }))
        .child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(&title)
                    .font(if is_active { active_style } else { body_style })
                    .color(if is_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    })
                    .truncate(),
            ),
        )
}

#[allow(clippy::too_many_arguments)]
fn page_row(
    page: &PageSummary,
    is_active: bool,
    is_pinned: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    active_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let path_for_open = page.path.as_str().to_owned();
    let path_for_pin = page.path.clone();
    let path_for_move = page.path.clone();
    let path_for_rename = page.path.clone();
    let path_for_delete = page.path.clone();
    let mut r = palette
        .style_nav_item(
            row()
                .key(format!("sidebar-page-{}", page.path))
                .role("button")
                .label(page.title.clone())
                .w_full()
                .min_w(0.0)
                .px(7.0)
                .py(5.0)
                .gap(6.0),
            is_active,
        )
        .press(palette.surface_active)
        .center_y()
        .drag_payload(DraggedPage(page.path.clone()))
        .drag_preview_label(page.title.clone())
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
                el().key(format!("sidebar-pin-btn-{}", page.path))
                    .role("button")
                    .label(if is_pinned { "Unpin page" } else { "Pin page" })
                    .w(19.0)
                    .h(19.0)
                    .radius(4.0)
                    .hover(palette.surface)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.toggle_pin_page(&path_for_pin);
                    })
                    .child(
                        icon(
                            if is_pinned {
                                &icons::PIN_FILLED
                            } else {
                                &icons::PIN
                            },
                            11.0,
                        )
                        .color(if is_pinned {
                            palette.accent
                        } else {
                            palette.fg_muted
                        }),
                    ),
            )
            .child(
                el().key(format!("sidebar-move-btn-{}", page.path))
                    .role("button")
                    .label("Move page")
                    .w(19.0)
                    .h(19.0)
                    .radius(4.0)
                    .hover(palette.surface)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_move_page_modal(path_for_move.clone());
                    })
                    .child(icon(&icons::MOVE_FOLDER, 11.5).color(palette.fg_muted)),
            )
            .child(
                el().key(format!("sidebar-rename-btn-{}", page.path))
                    .role("button")
                    .label("Rename page")
                    .w(19.0)
                    .h(19.0)
                    .radius(4.0)
                    .hover(palette.surface)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        let initial = path_for_rename.as_str().to_owned();
                        app.renaming_page = Some((path_for_rename.clone(), TextEdit::new(initial)));
                    })
                    .child(icon(&icons::PENCIL, 11.0).color(palette.fg_muted)),
            )
            .child(
                el().key(format!("sidebar-delete-btn-{}", page.path))
                    .role("button")
                    .label("Delete page")
                    .w(19.0)
                    .h(19.0)
                    .radius(4.0)
                    .hover(palette.danger_soft)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.delete_page(path_for_delete.clone());
                    })
                    .child(icon(&icons::TRASH, 11.0).color(palette.danger)),
            );
    } else if is_pinned || page.open_todos > 0 {
        let mut trail = row().gap(4.0).center_y();
        if is_pinned {
            trail = trail.child(icon(&icons::PIN_FILLED, 10.5).color(palette.accent));
        }
        if page.open_todos > 0 {
            trail = trail.child(
                text(page.open_todos.to_string())
                    .font(count_style)
                    .color(palette.fg_subtle),
            );
        }
        r = r.child(trail);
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
            let mut filled = el()
                .grow(done_todos as f32)
                .h(4.0)
                .fill(if open_todos == 0 {
                    palette.success
                } else {
                    palette.accent
                });
            if open_todos > 0
                && let Some((c0, c1, c2)) = palette.progress_gradient
            {
                filled = filled.linear_gradient(
                    std::f32::consts::FRAC_PI_2,
                    [(0.0, c0), (0.5, c1), (1.0, c2)],
                );
            }
            progress_track = progress_track.child(filled);
        }
        if open_todos > 0 {
            progress_track = progress_track.child(el().grow(open_todos as f32).h(4.0));
        }
    }

    let card = palette
        .style_card(col().w_full().padding(10.0).gap(8.0))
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
    let preset = state.settings.theme_preset;
    let preset_icon = if preset == ThemePreset::Atelier {
        &icons::LAYERS
    } else {
        &icons::SPARKLES
    };
    let mut swatches = row().gap(4.0).center_y();
    for &p in ThemePreset::ALL {
        let active = p == preset;
        let (top, bot) = ThemePalette::preset_swatch(p, palette.is_dark);
        let slug = match p {
            ThemePreset::Atelier => "atelier",
            ThemePreset::Sunshower => "sunshower",
            ThemePreset::Cloudberry => "cloudberry",
            ThemePreset::Greenhouse => "greenhouse",
        };
        swatches = swatches.child(
            el().key(format!("sidebar-preset-{slug}"))
                .role("button")
                .label(format!("Theme {}", p.display_name()))
                .w(18.0)
                .h(18.0)
                .radius(9.0)
                .fill(top)
                .gradient(top, bot)
                .border(
                    if active { 2.0 } else { 1.0 },
                    if active {
                        palette.fg
                    } else {
                        palette.border_strong
                    },
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_theme_preset(p);
                }),
        );
    }
    let preset_row = row()
        .key("sidebar-theme-presets")
        .w_full()
        .px(2.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .key("sidebar-style-cycle-btn")
                .role("button")
                .label("Cycle Theme Preset")
                .px(6.0)
                .py(3.5)
                .gap(5.0)
                .radius(palette.badge_radius)
                .hover(palette.surface_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.cycle_theme_preset();
                })
                .child(
                    icon(preset_icon, 12.5).color(if preset == ThemePreset::Atelier {
                        palette.fg_subtle
                    } else {
                        palette.accent
                    }),
                )
                .child(
                    text(preset.label())
                        .font(small_style)
                        .color(palette.fg_muted),
                ),
        )
        .child(swatches);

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
        .child(preset_row)
        .child(utility)
}

fn ensure_folder_node<'r, 'a>(
    roots: &'r mut BTreeMap<String, FolderTreeNode<'a>>,
    path: &FolderPath,
) -> &'r mut FolderTreeNode<'a> {
    let mut parts = path.as_str().split('/');
    let first = parts.next().expect("non-empty folder path");
    let mut accum = first.to_owned();
    let mut current = roots
        .entry(first.to_owned())
        .or_insert_with(|| FolderTreeNode {
            path: FolderPath::new(&accum).expect("valid prefix"),
            icon: None,
            color: None,
            pages: Vec::new(),
            children: BTreeMap::new(),
        });
    for seg in parts {
        accum.push('/');
        accum.push_str(seg);
        current = current
            .children
            .entry(seg.to_owned())
            .or_insert_with(|| FolderTreeNode {
                path: FolderPath::new(&accum).expect("valid prefix"),
                icon: None,
                color: None,
                pages: Vec::new(),
                children: BTreeMap::new(),
            });
    }
    current
}

fn build_folder_tree<'a>(
    folders: &[FolderSummary],
    pages: &'a [PageSummary],
) -> (Vec<&'a PageSummary>, BTreeMap<String, FolderTreeNode<'a>>) {
    let mut root_pages = Vec::new();
    let mut tree: BTreeMap<String, FolderTreeNode<'a>> = BTreeMap::new();

    for f in folders {
        let node = ensure_folder_node(&mut tree, &f.path);
        node.icon.clone_from(&f.icon);
        node.color.clone_from(&f.color);
    }

    for p in pages {
        if let Some(folder_str) = p.path.folder()
            && let Ok(fp) = FolderPath::new(folder_str)
        {
            ensure_folder_node(&mut tree, &fp).pages.push(p);
        } else {
            root_pages.push(p);
        }
    }

    (root_pages, tree)
}

pub(crate) fn recent_pages(
    pages: &[PageSummary],
    limit: usize,
) -> Vec<(&PageSummary, DateTime<Utc>)> {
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

pub(crate) fn format_relative_age(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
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
