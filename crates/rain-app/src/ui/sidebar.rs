//! Calm, spacious workspace sidebar with brand header, create menu, search bar,
//! smart navigation, virtualized folder tree with drag-and-drop, collapsible
//! tags and workspace sections, and a compact footer utility bar.

use std::rc::Rc;

use chrono::{DateTime, Utc};
use rain_core::{ConnectionMode, FolderSummary, PagePath, SpreadsheetPath, VaultItemPath};
use rune::{
    Align, Color, Cursor, Drag, El, Family, GrowthSpec, PayloadHoverPhase, Phase, PointerPress,
    ScrollSpec, Side, TextStyle, Tx, col, el, icon, row, text,
};

use crate::app::{ActiveView, DropTarget, RainApp, SettingsTab, TITLEBAR_HEIGHT, WindowChrome};
use crate::ui::delete_modal::DeleteTarget;
use crate::ui::icons;
use crate::ui::sidebar_tree::{FolderRow, Guides, SidebarTree, TreeRow, visible_pages};
use crate::ui::theme::ThemePalette;
use crate::vault_items::VaultItemInfo;

pub const DEFAULT_SIDEBAR_WIDTH: f32 = 240.0;
pub const MIN_SIDEBAR_WIDTH: f32 = 200.0;
pub const MAX_SIDEBAR_WIDTH: f32 = 340.0;
// Laid-out row heights. Rows not drawn yet count as this tall, so a wrong value only makes the
// scroll bar settle as rows are measured.
const ITEM_ROW_HEIGHT: f32 = 26.25;
const GUIDED_ROW_HEIGHT: f32 = 28.0;
const FOLDER_ROW_HEIGHT: f32 = 29.0;
const SPREADSHEETS_HEADER_HEIGHT: f32 = 26.75;
const FOLDERS_HEADER_HEIGHT: f32 = 32.0;
const EMPTY_FOLDERS_HEIGHT: f32 = 25.75;
const TABULAR: &str = "'tnum' 1";

/// Anchor position for a sidebar popover or context menu.
#[derive(Clone, Debug, PartialEq)]
pub enum SidebarMenuAnchor {
    Element(String),
    Point([f32; 2]),
}

/// Active menu rendered by [`menu_overlay`].
#[derive(Clone, Debug, PartialEq)]
pub enum SidebarMenuKind {
    Create,
    Folder(FolderSummary),
    Item(VaultItemPath),
}

/// Transient popover/context menu open from the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarMenuState {
    pub kind: SidebarMenuKind,
    pub anchor: SidebarMenuAnchor,
}

/// In-app drag payload carried when dragging a Page or Spreadsheet row onto a Folder or Root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedItem(pub VaultItemPath);

/// Compatibility alias for callers that used the old Page-only payload name.
pub type DraggedPage = DraggedItem;

/// Unified restrained count badge shared across Smart Nav and the footer.
fn count_badge(
    key: Option<&'static str>,
    count: usize,
    active: bool,
    palette: &ThemePalette,
    count_style: TextStyle,
) -> El {
    let mut badge = el()
        .px(5.5)
        .py(1.0)
        .radius(palette.badge_radius)
        .fill(if active {
            palette.surface_active
        } else {
            palette.well
        })
        .child(text(count.to_string()).font(count_style).color(if active {
            palette.fg
        } else {
            palette.fg_muted
        }));
    if let Some(k) = key {
        badge = badge.key(k);
    }
    badge
}

/// Renders the active sidebar popover menu (create menu or context menu) at root overlay level.
pub fn menu_overlay(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let menu = state.sidebar_menu.as_ref()?;
    let item_style = palette.ui_font(12.5, 500.0);
    let kbd_style = TextStyle::new(10.5, 500.0).family(Family::Mono);

    let (menu_key, content) = match &menu.kind {
        SidebarMenuKind::Create => {
            let entries = col()
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .key("sidebar-create-new-page")
                        .role("button")
                        .label("New Page")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .justify_between()
                        .center_y()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.create_untitled_page();
                        })
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(icon(&icons::FILE_TEXT, 13.0).color(palette.fg_muted))
                                .child(text("New Page").font(item_style).color(palette.fg)),
                        )
                        .child(text("⌘N").font(kbd_style).color(palette.fg_subtle)),
                )
                .child(
                    row()
                        .key("sidebar-create-new-spreadsheet")
                        .role("button")
                        .label("New Spreadsheet")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.create_untitled_spreadsheet();
                        })
                        .child(icon(&icons::SHEET, 13.0).color(palette.fg_muted))
                        .child(text("New Spreadsheet").font(item_style).color(palette.fg)),
                )
                .child(
                    row()
                        .key("sidebar-create-from-template")
                        .role("button")
                        .label("From Template")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.open_template_modal();
                        })
                        .child(icon(&icons::SPARKLES, 13.0).color(palette.fg_muted))
                        .child(text("From Template").font(item_style).color(palette.fg)),
                );
            ("sidebar-create-menu", entries)
        }
        SidebarMenuKind::Folder(folder) => {
            let add_page_folder = folder.path.clone();
            let add_sheet_folder = folder.path.clone();
            let add_sub_folder = folder.path.clone();
            let edit_summary = folder.clone();
            let entries = col()
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .key("sidebar-menu-folder-new-page")
                        .role("button")
                        .label("New Page")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.create_untitled_page_in_folder(Some(&add_page_folder));
                        })
                        .child(icon(&icons::FILE_TEXT, 13.0).color(palette.fg_muted))
                        .child(text("New Page").font(item_style).color(palette.fg)),
                )
                .child(
                    row()
                        .key("sidebar-menu-folder-new-spreadsheet")
                        .role("button")
                        .label("New Spreadsheet")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.create_untitled_spreadsheet_in_folder(Some(&add_sheet_folder));
                        })
                        .child(icon(&icons::SHEET, 13.0).color(palette.fg_muted))
                        .child(text("New Spreadsheet").font(item_style).color(palette.fg)),
                )
                .child(
                    row()
                        .key("sidebar-menu-folder-new-subfolder")
                        .role("button")
                        .label("New Subfolder")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.open_create_folder_modal(Some(add_sub_folder.clone()));
                        })
                        .child(icon(&icons::FOLDER, 13.0).color(palette.fg_muted))
                        .child(text("New Subfolder").font(item_style).color(palette.fg)),
                )
                .child(
                    col()
                        .w_full()
                        .py(2.0)
                        .child(el().role("separator").w_full().h(1.0).fill(palette.border)),
                )
                .child(
                    row()
                        .key("sidebar-menu-folder-edit")
                        .role("button")
                        .label("Edit Folder")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.open_edit_folder_modal(&edit_summary);
                        })
                        .child(icon(&icons::SLIDERS, 13.0).color(palette.fg_muted))
                        .child(text("Edit Folder").font(item_style).color(palette.fg)),
                );
            ("sidebar-folder-menu", entries)
        }
        SidebarMenuKind::Item(item) => {
            let is_pinned = state.is_item_pinned(item);
            let item_pin = item.clone();
            let item_move = item.clone();
            let item_rename = item.clone();
            let item_delete = item.clone();
            let pin_label = if is_pinned { "Unpin" } else { "Pin" };
            let entries = col()
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .key("sidebar-menu-item-pin")
                        .role("button")
                        .label(pin_label)
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.toggle_pin_item(&item_pin);
                        })
                        .child(
                            icon(
                                if is_pinned {
                                    &icons::PIN_FILLED
                                } else {
                                    &icons::PIN
                                },
                                13.0,
                            )
                            .color(if is_pinned {
                                palette.accent
                            } else {
                                palette.fg_muted
                            }),
                        )
                        .child(text(pin_label).font(item_style).color(palette.fg)),
                )
                .child(
                    row()
                        .key("sidebar-menu-item-move")
                        .role("button")
                        .label("Move")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            app.open_move_item_modal(item_move.clone());
                        })
                        .child(icon(&icons::MOVE_FOLDER, 13.0).color(palette.fg_muted))
                        .child(text("Move…").font(item_style).color(palette.fg)),
                )
                .child(
                    row()
                        .key("sidebar-menu-item-rename")
                        .role("button")
                        .label("Rename")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .center_y()
                        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                            app.start_rename_item(item_rename.clone(), tx);
                        })
                        .child(icon(&icons::PENCIL, 13.0).color(palette.fg_muted))
                        .child(text("Rename…").font(item_style).color(palette.fg)),
                )
                .child(
                    col()
                        .w_full()
                        .py(2.0)
                        .child(el().role("separator").w_full().h(1.0).fill(palette.border)),
                )
                .child(
                    row()
                        .key("sidebar-menu-item-delete")
                        .role("button")
                        .label("Delete")
                        .w_full()
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(6.0)
                        .hover(palette.danger_soft)
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.sidebar_menu = None;
                            let target = match &item_delete {
                                VaultItemPath::Page(path) => DeleteTarget::Page(path.clone()),
                                VaultItemPath::Spreadsheet(path) => {
                                    DeleteTarget::Spreadsheet(path.clone())
                                }
                            };
                            app.open_delete_modal(target);
                        })
                        .child(icon(&icons::TRASH, 13.0).color(palette.danger))
                        .child(text("Delete").font(item_style).color(palette.danger)),
                );
            ("sidebar-item-menu", entries)
        }
    };

    let panel = row().key(menu_key).w(196.0).child(
        palette
            .style_modal(content.padding(5.0).w_full().min_w(0.0))
            .w_full()
            .min_w(0.0),
    );

    Some(match &menu.anchor {
        SidebarMenuAnchor::Element(anchor_key) => {
            panel.anchored(anchor_key.clone(), Side::Bottom, Align::End, 4.0)
        }
        SidebarMenuAnchor::Point(pt) => {
            panel.anchored_rect([pt[0], pt[1], 0.0, 0.0], Side::Bottom, Align::Start, 4.0)
        }
    })
}

/// Text styles shared by every tree row.
#[derive(Clone, Copy)]
struct RowStyles {
    body: TextStyle,
    active: TextStyle,
    count: TextStyle,
    section: TextStyle,
}

impl RowStyles {
    fn new(palette: &ThemePalette) -> Self {
        Self {
            body: palette.ui_font(13.0, 460.0),
            active: palette.ui_font(13.0, 600.0),
            count: palette.ui_font(11.0, 500.0).features(TABULAR),
            section: palette.ui_font(10.5, 620.0).tracking(0.8),
        }
    }
}
/// Renders the collapsible workspace sidebar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let brand_style = palette.display_font(16.0, 650.0).tracking(-0.2);
    let styles = RowStyles::new(palette);
    let (body_style, active_style, count_style) = (styles.body, styles.active, styles.count);
    let small_style = palette.ui_font(11.5, 500.0);
    let section_style = styles.section;
    let tree = state.sidebar_tree.get(state);
    let kbd_style = TextStyle::new(10.5, 500.0).family(Family::Mono);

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
            app.set_sidebar_open(false);
        })
        .child(icon(&icons::PANEL_LEFT, 14.0).color(palette.fg_muted));

    let create_menu_open = state
        .sidebar_menu
        .as_ref()
        .is_some_and(|m| m.kind == SidebarMenuKind::Create);
    let create_btn = palette
        .style_control(
            el().key("sidebar-create-btn")
                .role("button")
                .label("New")
                .w(26.0)
                .h(26.0)
                .fill(if create_menu_open {
                    palette.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .hover(palette.surface_hover)
                .center(),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            if app
                .sidebar_menu
                .as_ref()
                .is_some_and(|m| m.kind == SidebarMenuKind::Create)
            {
                app.sidebar_menu = None;
            } else {
                app.sidebar_menu = Some(SidebarMenuState {
                    kind: SidebarMenuKind::Create,
                    anchor: SidebarMenuAnchor::Element("sidebar-create-btn".to_owned()),
                });
            }
        })
        .child(icon(&icons::PLUS, 14.0).color(if create_menu_open {
            palette.fg
        } else {
            palette.fg_muted
        }));

    // Row 1: Quiet brand title on the left + compact `+` create button on the right
    let mut header_actions = row().gap(2.0).center_y().child(create_btn);
    if chrome.leading_inset <= 0.0 {
        header_actions = header_actions.child(collapse_btn.clone());
    }

    let header = row()
        .key("sidebar-header")
        .w_full()
        .px(10.0)
        .pt(if chrome.leading_inset > 0.0 {
            4.0
        } else {
            10.0
        })
        .pb(6.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .key("sidebar-brand-home-btn")
                .role("button")
                .label("Rain Home")
                .gap(7.0)
                .px(8.0)
                .py(3.0)
                .radius(6.0)
                .hover(palette.surface_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_home_view();
                })
                .child(icon(&icons::RAIN_MARK, 16.0).color(palette.fg_muted))
                .child(text("Rain").font(brand_style).color(palette.fg)),
        )
        .child(header_actions);

    // Row 2: Compact Search… ⌘K well
    let search_btn = palette
        .style_well(
            row()
                .key("sidebar-search-btn")
                .role("button")
                .label("Quick Switcher")
                .w_full()
                .px(9.0)
                .py(5.5)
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
                    text("Search…")
                        .font(palette.ui_font(12.5, 450.0))
                        .color(palette.fg_subtle),
                ),
        )
        .child({
            let kbd_r = (palette.well_radius - 5.0).max(4.0);
            let mut kbd = el()
                .px(5.0)
                .py(1.0)
                .radius(kbd_r)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .child(text("⌘K").font(kbd_style).color(palette.fg_subtle));
            if palette.continuous_corners {
                kbd = kbd.continuous_corners();
            }
            kbd
        });

    // Pinned Smart Navigation: daily destinations (all rows aligned to px(8.0))
    let home_active = state.active_view == ActiveView::Home;
    let home_row = palette
        .style_nav_item(
            row()
                .key("sidebar-home-btn")
                .role("button")
                .label("Home")
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .justify_between()
                .center_y(),
            home_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_home_view();
        })
        .child(
            row()
                .gap(7.0)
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

    let today_stem = chrono::Local::now().format("%Y-%m-%d").to_string();
    let today_active = state.active_view == ActiveView::Editor
        && state
            .doc
            .as_ref()
            .is_some_and(|d| d.path.file_stem() == today_stem);
    let today_row = palette
        .style_nav_item(
            row()
                .key("sidebar-today-btn")
                .role("button")
                .label("Today")
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .justify_between()
                .center_y(),
            today_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_daily_note(None);
        })
        .child(
            row()
                .gap(7.0)
                .center_y()
                .child(icon(&icons::TODAY, 14.0).color(if today_active {
                    palette.fg
                } else {
                    palette.fg_muted
                }))
                .child(
                    text("Today")
                        .font(if today_active {
                            active_style
                        } else {
                            body_style
                        })
                        .color(if today_active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        }),
                ),
        );

    let active_path = state.doc.as_ref().map(|d| &d.path);
    let inbox_active = state.active_view == ActiveView::Editor
        && active_path
            .is_some_and(|p| p.folder().is_none() && p.as_str().eq_ignore_ascii_case("inbox.md"));
    let inbox_open = tree.inbox_open_todos;

    let mut inbox_row = palette
        .style_nav_item(
            row()
                .key("sidebar-inbox-btn")
                .role("button")
                .label("Inbox")
                .w_full()
                .px(8.0)
                .py(5.0)
                .justify_between()
                .center_y(),
            inbox_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_inbox_page();
        })
        .on_secondary_press(|app: &mut RainApp, press: PointerPress, _tx: &mut Tx| {
            if let Some(found) = app.pages.iter().find(|p| {
                p.path.folder().is_none() && p.path.as_str().eq_ignore_ascii_case("inbox.md")
            }) {
                app.sidebar_menu = Some(SidebarMenuState {
                    kind: SidebarMenuKind::Item(VaultItemPath::Page(found.path.clone())),
                    anchor: SidebarMenuAnchor::Point([press.x, press.y]),
                });
            }
        })
        .child(
            row()
                .gap(7.0)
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
        inbox_row = inbox_row.child(count_badge(
            None,
            inbox_open,
            inbox_active,
            palette,
            count_style,
        ));
    }

    let open_count = tree.open_todos;
    let todos_active = state.active_view == ActiveView::Todos;
    let mut todos_row = palette
        .style_nav_item(
            row()
                .key("sidebar-todos-btn")
                .role("button")
                .label("Todos")
                .w_full()
                .px(8.0)
                .py(5.0)
                .justify_between()
                .center_y(),
            todos_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_todos_view();
        })
        .child(
            row()
                .gap(7.0)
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
        todos_row = todos_row.child(count_badge(
            Some("sidebar-todos-badge"),
            open_count,
            todos_active,
            palette,
            count_style,
        ));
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
                .px(8.0)
                .py(5.0)
                .justify_between()
                .center_y(),
            calendar_active,
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_calendar_view();
        })
        .child(
            row()
                .gap(7.0)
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
        calendar_row = calendar_row.child(count_badge(
            Some("sidebar-calendar-badge"),
            calendar_today_count,
            calendar_active,
            palette,
            count_style,
        ));
    }

    let mut content = col().key("sidebar-tree").w_full().gap(2.0);

    // PAGES section header — hidden when there are 0 root pages (unless dragging over root).
    let root_drop_active = state.drag_over_target == Some(DropTarget::Root);
    if tree.root_page_count > 0 || root_drop_active {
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
            .on_payload_drop_as::<RainApp, DraggedItem>(|app, dragged, _pt, _tx| {
                app.drag_over_target = None;
                app.move_item_to_folder(dragged.0.clone(), None);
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
                text(tree.root_page_count.to_string())
                    .key("sidebar-pages-count")
                    .font(count_style)
                    .color(palette.fg_subtle),
            );
        content = content.child(pages_header);
    }
    content = content.child(tree_rows(&tree, palette));

    // Collapsible TAGS section — placed below FOLDERS, collapsed by default unless filtering.
    if !state.tags.is_empty() || state.active_tag_filter.is_some() {
        let tags_open = state.sidebar_tags_expanded || state.active_tag_filter.is_some();
        let tags_chev = if tags_open {
            &icons::CHEVRON_DOWN
        } else {
            &icons::CHEVRON_RIGHT
        };
        let mut tags_col = col().key("sidebar-tags-section").w_full().pt(10.0).gap(4.0);
        tags_col = tags_col.child(
            row()
                .key("sidebar-tags-header")
                .role("button")
                .label(if tags_open {
                    "Collapse Tags"
                } else {
                    "Expand Tags"
                })
                .w_full()
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.sidebar_tags_expanded = !app.sidebar_tags_expanded;
                })
                .child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(icon(tags_chev, 10.5).color(palette.fg_subtle))
                        .child(text("TAGS").font(section_style).color(palette.fg_subtle)),
                )
                .child(
                    text(state.tags.len().to_string())
                        .key("sidebar-tags-count")
                        .font(count_style)
                        .color(palette.fg_subtle),
                ),
        );
        if tags_open {
            if let Some(active) = state.active_tag_filter.as_deref() {
                tags_col = tags_col.child(
                    row()
                        .key("sidebar-clear-tag-filter")
                        .role("button")
                        .label(format!("Clear tag filter #{active}"))
                        .w_full()
                        .px(8.0)
                        .py(4.0)
                        .gap(6.0)
                        .radius(6.0)
                        .fill(palette.accent_soft)
                        .border(1.0, palette.accent)
                        .justify_between()
                        .center_y()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.clear_tag_filter();
                        })
                        .child(
                            el().grow(1.0).min_w(0.0).clip_x().child(
                                text(format!("#{active}"))
                                    .font(palette.ui_font(11.5, 560.0))
                                    .color(palette.accent)
                                    .truncate(),
                            ),
                        )
                        .child(
                            text("Clear")
                                .font(palette.ui_font(10.5, 560.0))
                                .color(palette.accent),
                        ),
                );
            }
            let mut chips = row()
                .key("sidebar-tags-list")
                .w_full()
                .px(4.0)
                .flex_wrap()
                .gap(4.0);
            for t in &state.tags {
                let active = state.active_tag_filter.as_deref() == Some(t.tag.as_str());
                let tag_owned = t.tag.clone();
                let chip = row()
                    .key(format!("sidebar-tag-{}", t.tag))
                    .role("button")
                    .label(format!("Filter by tag #{}, {} pages", t.tag, t.count))
                    .px(6.0)
                    .py(2.5)
                    .gap(4.0)
                    .radius(5.0)
                    .fill(if active {
                        palette.accent_soft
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
                    )
                    .hover(palette.surface_hover)
                    .center_y()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.toggle_tag_filter(&tag_owned);
                    })
                    .child(
                        el().max_w(140.0).clip_x().child(
                            text(format!("#{}", t.tag))
                                .font(palette.ui_font(11.0, 520.0))
                                .color(if active {
                                    palette.accent
                                } else {
                                    palette.fg_muted
                                })
                                .truncate(),
                        ),
                    )
                    .child(
                        text(t.count.to_string())
                            .font(count_style)
                            .color(palette.fg_subtle),
                    );
                chips = chips.child(chip);
            }
            tags_col = tags_col.child(chips);
        }
        content = content.child(tags_col);
    }

    // Collapsible WORKSPACE section — Graph & Views moved out of the pinned top block.
    let graph_active = state.active_view == ActiveView::Graph;
    let views_active = state.active_view == ActiveView::Views;
    let workspace_open = state.sidebar_workspace_expanded || graph_active || views_active;
    let workspace_chev = if workspace_open {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let mut workspace_col = col()
        .key("sidebar-workspace-section")
        .w_full()
        .pt(10.0)
        .gap(2.0)
        .child(
            row()
                .key("sidebar-workspace-header")
                .role("button")
                .label(if workspace_open {
                    "Collapse Workspace"
                } else {
                    "Expand Workspace"
                })
                .w_full()
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.sidebar_workspace_expanded = !app.sidebar_workspace_expanded;
                })
                .child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(icon(workspace_chev, 10.5).color(palette.fg_subtle))
                        .child(
                            text("WORKSPACE")
                                .font(section_style)
                                .color(palette.fg_subtle),
                        ),
                ),
        );
    if workspace_open {
        let graph_row = palette
            .style_nav_item(
                row()
                    .key("sidebar-nav-graph")
                    .role("button")
                    .label("Graph")
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .gap(7.0)
                    .center_y(),
                graph_active,
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.open_graph_view(false);
            })
            .child(icon(&icons::GRAPH, 14.0).color(if graph_active {
                palette.fg
            } else {
                palette.fg_muted
            }))
            .child(
                text("Graph")
                    .font(if graph_active {
                        active_style
                    } else {
                        body_style
                    })
                    .color(if graph_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    }),
            );

        let views_row = palette
            .style_nav_item(
                row()
                    .key("sidebar-nav-views")
                    .role("button")
                    .label("Views")
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .gap(7.0)
                    .center_y(),
                views_active,
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.open_database_views();
            })
            .child(icon(&icons::LAYERS, 14.0).color(if views_active {
                palette.fg
            } else {
                palette.fg_muted
            }))
            .child(
                text("Views")
                    .font(if views_active {
                        active_style
                    } else {
                        body_style
                    })
                    .color(if views_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    }),
            );
        workspace_col = workspace_col.child(graph_row).child(views_row);
    }
    content = content.child(workspace_col);

    let mut top_controls = col().w_full().px(10.0).gap(6.0).child(search_btn).child(
        col()
            .w_full()
            .pt(2.0)
            .gap(2.0)
            .child(
                row()
                    .key("sidebar-nav-home-today")
                    .w_full()
                    .gap(2.0)
                    .child(home_row)
                    .child(today_row),
            )
            .child(inbox_row)
            .child(todos_row)
            .child(calendar_row),
    );
    if state.file_transfer.file_drop_target == Some(DropTarget::Root) {
        top_controls = top_controls.child(
            row()
                .key("sidebar-file-drop-root")
                .role("status")
                .label("Drop to import into vault root")
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .radius(6.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.accent)
                .center_y()
                .child(icon(&icons::SHEET, 12.0).color(palette.accent))
                .child(
                    text("Drop .xlsx or .csv to import")
                        .font(palette.ui_font(11.5, 520.0))
                        .color(palette.accent),
                ),
        );
    }
    top_controls = top_controls.child(
        el().w_full()
            .pt(4.0)
            .child(el().w_full().h(1.0).fill(palette.border)),
    );

    let scroll_area = col()
        .key("sidebar-scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .px(10.0)
        .pt(8.0)
        .pb(8.0)
        .scroll(ScrollSpec::default())
        .child(content);

    // Compact ~36px footer utility row: Settings (+ quiet Remote/Offline pill) and Trash
    let footer = vault_footer(state, palette, small_style, count_style);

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
        .child(footer)
        .on_drop_files(|app: &mut RainApp, files, _tx| {
            app.import_dropped_files(files, None);
        })
        .on_drop_hover(|app: &mut RainApp, over, _tx| {
            if over {
                app.file_transfer.file_drop_target = Some(DropTarget::Root);
            } else if app.file_transfer.file_drop_target == Some(DropTarget::Root) {
                app.file_transfer.file_drop_target = None;
            }
        });

    let width = state
        .sidebar_width
        .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
    if palette.floating_sidebar {
        el().key("sidebar-frame")
            .w(width + inset)
            .min_w(width + inset)
            .h_full()
            .pl(inset)
            .py(inset)
            .child(panel)
    } else {
        el().key("sidebar-frame")
            .w(width)
            .min_w(width)
            .h_full()
            .child(panel)
    }
}

/// Renders the vertical drag-resize handle along the sidebar's trailing edge.
pub fn resize_handle(state: &RainApp, palette: &ThemePalette) -> El {
    let dragging = state.sidebar_resize_start_width.is_some();
    let handle_w = if palette.floating_sidebar { 6.0 } else { 5.0 };
    let mut handle = el()
        .key("sidebar-resize-handle")
        .role("separator")
        .label("Resize sidebar")
        .help("Drag to resize sidebar; double-click to reset")
        .w(handle_w)
        .min_w(handle_w)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .on_drag(|app: &mut RainApp, d: &mut Drag, _tx: &mut Tx| {
            if d.clicks >= 2 {
                return;
            }
            match d.phase {
                Phase::Down => app.begin_sidebar_resize(),
                Phase::Move => app.update_sidebar_resize(d.dx),
                Phase::Up => app.finish_sidebar_resize(d.dx, d.cancelled()),
            }
        })
        .on_double_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.reset_sidebar_width();
        });

    if palette.floating_sidebar {
        let inset = palette.sidebar_inset;
        handle = handle.py(inset + 12.0).center().child(
            el().w(2.0)
                .h_full()
                .radius(1.0)
                .fill(if dragging {
                    palette.accent
                } else {
                    Color::TRANSPARENT
                })
                .hover(if dragging {
                    palette.accent
                } else {
                    palette.border_strong
                }),
        );
    } else {
        handle = handle.child(el().w(if dragging { 2.0 } else { 1.0 }).h_full().fill(
            if dragging {
                palette.accent
            } else {
                palette.border
            },
        ));
    }
    handle
}

/// The scrolling tree, which mounts only the rows near the viewport.
fn tree_rows(tree: &Rc<SidebarTree>, palette: &ThemePalette) -> El {
    let (for_keys, for_heights, for_rows) = (Rc::clone(tree), Rc::clone(tree), Rc::clone(tree));
    let palette = *palette;
    let styles = RowStyles::new(&palette);
    col()
        .key("sidebar-rows")
        .w_full()
        .gap(2.0)
        .growth(GrowthSpec::default())
        .scroll_anchor_off_top()
        .virtual_rows_key_with(
            tree.rows.len(),
            ITEM_ROW_HEIGHT,
            move |state: &RainApp, index, emit| emit(&row_key(state, &for_keys.rows[index])),
            move |state: &RainApp, index| tree_row(state, &for_rows.rows[index], &palette, &styles),
        )
        .virtual_rows_version(tree.stamp)
        .virtual_row_estimates(move |_: &RainApp, index| {
            row_height_estimate(&for_heights.rows[index])
        })
        .virtual_row_estimates_version(tree.stamp)
        .virtual_overscan(1.0, 0.5)
}

/// Expected heights before a row is first drawn, so the scroll bar starts out accurate.
fn row_height_estimate(row: &TreeRow) -> f32 {
    match row {
        TreeRow::Page { guides, .. } | TreeRow::Spreadsheet { guides, .. } => {
            if guides.is_some() {
                GUIDED_ROW_HEIGHT
            } else {
                ITEM_ROW_HEIGHT
            }
        }
        TreeRow::Folder(_) => FOLDER_ROW_HEIGHT,
        TreeRow::SpreadsheetsHeader { .. } => SPREADSHEETS_HEADER_HEIGHT,
        TreeRow::FoldersHeader => FOLDERS_HEADER_HEIGHT,
        TreeRow::EmptyFolders => EMPTY_FOLDERS_HEIGHT,
    }
}

fn row_key(state: &RainApp, row: &TreeRow) -> String {
    let item_key = |path: &str, kind: &str, guides: &Option<Guides>| {
        if guides.is_some() {
            format!("sidebar-folder-item-{path}")
        } else {
            format!("sidebar-{kind}-{path}")
        }
    };
    match row {
        TreeRow::Page { index, guides } => visible_pages(state)
            .get(*index)
            .map_or_else(String::new, |p| item_key(p.path.as_str(), "page", guides)),
        TreeRow::Spreadsheet { index, guides } => state
            .spreadsheets
            .get(*index)
            .map_or_else(String::new, |s| {
                item_key(s.path.as_str(), "spreadsheet", guides)
            }),
        TreeRow::SpreadsheetsHeader { .. } => "sidebar-spreadsheets-header".to_owned(),
        TreeRow::FoldersHeader => "sidebar-folders-header".to_owned(),
        TreeRow::EmptyFolders => "sidebar-empty-folders-cta".to_owned(),
        TreeRow::Folder(folder) if folder.ancestors.is_empty() => {
            format!("sidebar-folder-{}", folder.summary.path)
        }
        TreeRow::Folder(folder) => format!("sidebar-folder-branch-{}", folder.summary.path),
    }
}

fn tree_row(state: &RainApp, row: &TreeRow, palette: &ThemePalette, styles: &RowStyles) -> El {
    match row {
        TreeRow::Page { index, guides } => visible_pages(state).get(*index).map_or_else(el, |p| {
            guided_item_row(
                state,
                &VaultItemInfo::from_page(p),
                guides.as_ref(),
                palette,
                styles,
            )
        }),
        TreeRow::Spreadsheet { index, guides } => {
            state.spreadsheets.get(*index).map_or_else(el, |s| {
                guided_item_row(
                    state,
                    &VaultItemInfo::from_spreadsheet(s),
                    guides.as_ref(),
                    palette,
                    styles,
                )
            })
        }
        TreeRow::SpreadsheetsHeader { count } => spreadsheets_header(*count, palette, styles),
        TreeRow::FoldersHeader => folders_header(state.folders.len(), palette, styles),
        TreeRow::EmptyFolders => empty_folders_row(palette),
        TreeRow::Folder(folder) => folder_row(state, folder, palette, styles),
    }
}

/// An item row, behind its tree guides when it sits inside a Folder.
fn guided_item_row(
    state: &RainApp,
    info: &VaultItemInfo,
    guides: Option<&Guides>,
    palette: &ThemePalette,
    styles: &RowStyles,
) -> El {
    let menu_open = state
        .sidebar_menu
        .as_ref()
        .is_some_and(|m| matches!(&m.kind, SidebarMenuKind::Item(p) if *p == info.item));
    let item = item_row(
        info,
        item_is_active(state, &info.item),
        state.is_item_pinned(&info.item),
        menu_open,
        palette,
        styles,
    );
    let Some(guides) = guides else {
        return item;
    };
    let mut r = row()
        .key(format!("sidebar-folder-item-{}", info.item.as_str()))
        .w_full()
        .min_w(0.0)
        .center_y();
    for &continues in guides.ancestors.iter() {
        r = r.child(ancestor_guide_stem(continues, palette.guide_line));
    }
    r.child(tree_guide(guides.is_last, palette.guide_line))
        .child(el().grow(1.0).min_w(0.0).child(item))
}
fn spreadsheets_header(count: usize, palette: &ThemePalette, styles: &RowStyles) -> El {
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
                .font(styles.section)
                .color(palette.fg_subtle),
        )
        .child(
            text(count.to_string())
                .key("sidebar-spreadsheets-count")
                .font(styles.count)
                .color(palette.fg_subtle),
        )
}

/// Always shown, with a `+` button to create a Folder.
fn folders_header(count: usize, palette: &ThemePalette, styles: &RowStyles) -> El {
    row()
        .key("sidebar-folders-header")
        .w_full()
        .px(8.0)
        .pt(10.0)
        .pb(4.0)
        .justify_between()
        .center_y()
        .child(
            text("FOLDERS")
                .font(styles.section)
                .color(palette.fg_subtle),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text(count.to_string())
                        .key("sidebar-folders-count")
                        .font(styles.count)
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
        )
}

fn empty_folders_row(palette: &ThemePalette) -> El {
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
                .font(palette.ui_font(12.5, 440.0))
                .color(palette.fg_subtle),
        )
}

fn folder_row(
    state: &RainApp,
    folder: &FolderRow,
    palette: &ThemePalette,
    styles: &RowStyles,
) -> El {
    let node = &folder.summary;
    let drop_target = DropTarget::Folder(node.path.clone());
    let is_drop_hover = state.drag_over_target.as_ref() == Some(&drop_target);
    let file_drop_here = state.file_transfer.file_drop_target.as_ref() == Some(&drop_target);
    let (fg_color, soft_bg) = palette.folder_color(node.color.as_deref());
    let folder_icon = icons::folder_icon_by_slug(node.icon.as_deref());
    let chev_icon = if folder.collapsed {
        &icons::CHEVRON_RIGHT
    } else {
        &icons::CHEVRON_DOWN
    };

    let toggle_id = node.path.as_str().to_owned();
    let menu_summary_ctx = node.clone();
    let menu_summary_btn = node.clone();
    let more_key = format!("sidebar-folder-more-{}", node.path);
    let more_key_press = more_key.clone();
    let folder_menu_open = state
        .sidebar_menu
        .as_ref()
        .is_some_and(|m| matches!(&m.kind, SidebarMenuKind::Folder(f) if f.path == node.path));
    let hover_target = drop_target.clone();
    let leave_target = drop_target;
    let drop_dest = node.path.clone();
    let file_drop_folder = node.path.clone();
    let file_drop_hover_target = DropTarget::Folder(node.path.clone());
    let file_drop_leave_target = DropTarget::Folder(node.path.clone());
    let drop_highlight = is_drop_hover || file_drop_here;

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
        .fill(if drop_highlight {
            palette.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if drop_highlight {
                palette.accent
            } else {
                Color::TRANSPARENT
            },
        )
        .hover(if drop_highlight {
            palette.accent_soft
        } else {
            palette.surface_hover
        })
        .justify_between()
        .center_y()
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.toggle_folder_collapsed(&toggle_id);
        })
        .on_secondary_press(
            move |app: &mut RainApp, press: PointerPress, _tx: &mut Tx| {
                app.sidebar_menu = Some(SidebarMenuState {
                    kind: SidebarMenuKind::Folder(menu_summary_ctx.clone()),
                    anchor: SidebarMenuAnchor::Point([press.x, press.y]),
                });
            },
        )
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
        .on_payload_drop_as::<RainApp, DraggedItem>(move |app, dragged, _pt, _tx| {
            app.drag_over_target = None;
            app.move_item_to_folder(dragged.0.clone(), Some(&drop_dest));
        })
        .on_drop_files(move |app: &mut RainApp, files, _tx: &mut Tx| {
            app.import_dropped_files(files, Some(file_drop_folder.clone()));
        })
        .on_drop_hover(move |app: &mut RainApp, over, _tx: &mut Tx| {
            if over {
                app.file_transfer.file_drop_target = Some(file_drop_hover_target.clone());
            } else if app.file_transfer.file_drop_target == Some(file_drop_leave_target.clone()) {
                app.file_transfer.file_drop_target = None;
            }
        })
        .child({
            let mut left = row()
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
                            .font(palette.ui_font(12.5, 520.0))
                            .color(palette.fg)
                            .truncate(),
                    ),
                );
            if file_drop_here {
                left = left.child(
                    el().key(format!("sidebar-folder-file-drop-{}", node.path))
                        .role("status")
                        .label(format!("Drop to import into {}", node.path))
                        .px(5.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(palette.accent)
                        .shrink()
                        .child(
                            text("Drop to import")
                                .font(palette.ui_font(10.0, 600.0))
                                .color(palette.cta_fg),
                        ),
                );
            }
            left
        });
    let trailing = if file_drop_here {
        row()
    } else {
        row()
            .gap(4.0)
            .center_y()
            .child(
                text((node.page_count + node.spreadsheet_count).to_string())
                    .key(format!("sidebar-folder-count-{}", node.path))
                    .font(styles.count)
                    .color(palette.fg_subtle),
            )
            .child(
                el().key(more_key)
                    .role("button")
                    .label(format!("More actions for folder {}", node.path.name()))
                    .w(18.0)
                    .h(18.0)
                    .radius(4.0)
                    .fill(if folder_menu_open {
                        palette.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(palette.surface)
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        let already = app.sidebar_menu.as_ref().is_some_and(|m| {
                            matches!(&m.kind, SidebarMenuKind::Folder(f) if f.path == menu_summary_btn.path)
                        });
                        if already {
                            app.sidebar_menu = None;
                        } else {
                            app.sidebar_menu = Some(SidebarMenuState {
                                kind: SidebarMenuKind::Folder(menu_summary_btn.clone()),
                                anchor: SidebarMenuAnchor::Element(more_key_press.clone()),
                            });
                        }
                    })
                    .child(icon(&icons::MORE_HORIZONTAL, 12.0).color(if folder_menu_open {
                        palette.fg
                    } else {
                        palette.fg_subtle
                    })),
            )
    };
    folder_row = folder_row.child(trailing);

    // Prepend ancestor guide stems if nested inside a parent folder.
    if !folder.ancestors.is_empty() {
        let mut r = row()
            .key(format!("sidebar-folder-branch-{}", node.path))
            .w_full()
            .min_w(0.0)
            .center_y();
        let last_idx = folder.ancestors.len() - 1;
        for (idx, &continues) in folder.ancestors.iter().enumerate() {
            if idx == last_idx {
                r = r.child(tree_guide(!continues, palette.guide_line));
            } else {
                r = r.child(ancestor_guide_stem(continues, palette.guide_line));
            }
        }
        folder_row = r.child(folder_row);
    }
    folder_row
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

pub(crate) fn submit_rename_bar(app: &mut RainApp) {
    if let Some((orig, ed)) = app.renaming_item.take() {
        let next_raw = ed.text.trim().to_owned();
        if next_raw.is_empty() {
            return;
        }
        match orig {
            VaultItemPath::Page(orig) => {
                if let Ok(to) = PagePath::normalize_with_extension(&next_raw)
                    && to != orig
                {
                    app.rename_page(orig, to);
                }
            }
            VaultItemPath::Spreadsheet(orig) => {
                if let Ok(to) = SpreadsheetPath::normalize_with_extension(&next_raw)
                    && to != orig
                {
                    app.rename_spreadsheet(orig, to);
                }
            }
        }
    }
}

fn item_is_active(state: &RainApp, item: &VaultItemPath) -> bool {
    match item {
        VaultItemPath::Page(path) => {
            state.active_view == ActiveView::Editor
                && state.doc.as_ref().is_some_and(|d| d.path == *path)
        }
        VaultItemPath::Spreadsheet(path) => {
            state.active_view == ActiveView::Spreadsheet
                && state.spreadsheet.path.as_ref() == Some(path)
        }
    }
}

fn item_row(
    info: &VaultItemInfo,
    is_active: bool,
    is_pinned: bool,
    menu_open: bool,
    palette: &ThemePalette,
    styles: &RowStyles,
) -> El {
    let item_for_open = info.item.clone();
    let item_for_ctx = info.item.clone();
    let item_for_more = info.item.clone();
    let key_prefix = if info.item.is_spreadsheet() {
        "spreadsheet"
    } else {
        "page"
    };
    let more_key = format!("sidebar-item-more-{}", info.item.as_str());
    let more_key_press = more_key.clone();

    let mut r = palette
        .style_nav_item(
            row()
                .key(format!("sidebar-{key_prefix}-{}", info.item.as_str()))
                .role("button")
                .label(info.title.clone())
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .gap(6.0),
            is_active,
        )
        .press(palette.surface_active)
        .center_y()
        .drag_payload(DraggedItem(info.item.clone()))
        .drag_preview_label(info.title.clone())
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.open_item(&item_for_open);
        })
        .on_secondary_press(
            move |app: &mut RainApp, press: PointerPress, _tx: &mut Tx| {
                app.sidebar_menu = Some(SidebarMenuState {
                    kind: SidebarMenuKind::Item(item_for_ctx.clone()),
                    anchor: SidebarMenuAnchor::Point([press.x, press.y]),
                });
            },
        )
        .child(icon(info.icon(), 13.0).color(if is_active {
            palette.fg
        } else {
            palette.fg_subtle
        }))
        .child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(&info.title)
                    .font(if is_active {
                        styles.active
                    } else {
                        styles.body
                    })
                    .color(if is_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    })
                    .truncate(),
            ),
        );

    if is_active {
        let mut trail = row().gap(4.0).center_y();
        if is_pinned {
            trail = trail.child(icon(&icons::PIN_FILLED, 10.5).color(palette.accent));
        }
        trail = trail.child(
            el().key(more_key)
                .role("button")
                .label(format!("More actions for {}", info.title))
                .w(18.0)
                .h(18.0)
                .radius(4.0)
                .fill(if menu_open {
                    palette.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .hover(palette.surface)
                .center()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    let already = app.sidebar_menu.as_ref().is_some_and(
                        |m| matches!(&m.kind, SidebarMenuKind::Item(p) if *p == item_for_more),
                    );
                    if already {
                        app.sidebar_menu = None;
                    } else {
                        app.sidebar_menu = Some(SidebarMenuState {
                            kind: SidebarMenuKind::Item(item_for_more.clone()),
                            anchor: SidebarMenuAnchor::Element(more_key_press.clone()),
                        });
                    }
                })
                .child(icon(&icons::MORE_HORIZONTAL, 12.0).color(if menu_open {
                    palette.fg
                } else {
                    palette.fg_muted
                })),
        );
        r = r.child(trail);
    } else if is_pinned || info.open_todos > 0 {
        let mut trail = row().gap(4.0).center_y();
        if is_pinned {
            trail = trail.child(icon(&icons::PIN_FILLED, 10.5).color(palette.accent));
        }
        if info.open_todos > 0 {
            trail = trail.child(
                text(info.open_todos.to_string())
                    .font(styles.count)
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
    count_style: TextStyle,
) -> El {
    let live = state.connection.ws_connected || state.connection.embedded_server.is_some();
    let is_remote = state.connection.mode == ConnectionMode::Remote;
    let status_pill = if !live {
        Some(("Offline", palette.warning))
    } else if is_remote {
        Some(("Remote", palette.accent))
    } else {
        None
    };
    let open_connection_tab = status_pill.is_some();

    let mut settings_btn = row()
        .key("sidebar-settings-btn")
        .role("button")
        .label("Settings")
        .px(6.0)
        .py(4.0)
        .gap(5.0)
        .radius(6.0)
        .hover(palette.surface_hover)
        .center_y()
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            if open_connection_tab {
                app.open_settings_modal_tab(SettingsTab::Connection);
            } else {
                app.open_settings_modal();
            }
        })
        .child(icon(&icons::SLIDERS, 12.5).color(palette.fg_subtle))
        .child(text("Settings").font(small_style).color(palette.fg_muted));

    if let Some((status_label, dot_color)) = status_pill {
        settings_btn = settings_btn.child(
            row()
                .key("sidebar-connection-status")
                .px(5.5)
                .py(1.0)
                .gap(4.0)
                .radius(palette.badge_radius)
                .fill(palette.well)
                .center_y()
                .child(el().w(5.5).h(5.5).radius(3.0).fill(dot_color))
                .child(
                    text(status_label)
                        .font(palette.ui_font(10.0, 520.0))
                        .color(palette.fg_muted),
                ),
        );
    }

    let trash_count = state.trash.items.len();
    let trash_active = state.active_view == ActiveView::Trash;
    let mut trash_btn = row()
        .key("sidebar-trash-btn")
        .role("button")
        .label("Trash")
        .px(6.0)
        .py(4.0)
        .gap(5.0)
        .radius(6.0)
        .fill(if trash_active {
            palette.surface_active
        } else {
            Color::TRANSPARENT
        })
        .hover(palette.surface_hover)
        .center_y()
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_trash_view();
        })
        .child(icon(&icons::TRASH, 12.5).color(if trash_active {
            palette.fg
        } else {
            palette.fg_subtle
        }))
        .child(text("Trash").font(small_style).color(if trash_active {
            palette.fg
        } else {
            palette.fg_muted
        }));
    if trash_count > 0 {
        trash_btn = trash_btn.child(count_badge(
            Some("sidebar-trash-badge"),
            trash_count,
            trash_active,
            palette,
            count_style,
        ));
    }

    col()
        .key("sidebar-footer")
        .w_full()
        .px(10.0)
        .pb(6.0)
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            row()
                .w_full()
                .pt(5.0)
                .px(2.0)
                .justify_between()
                .center_y()
                .child(settings_btn)
                .child(trash_btn),
        )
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
