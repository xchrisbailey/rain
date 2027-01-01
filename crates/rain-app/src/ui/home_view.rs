//! Non-Markdown Home dashboard landing view with Quick Capture to Inbox,
//! Pinned Pages, Open Todos, Recent Pages, and Folders overview cards.

use std::collections::BTreeMap;

use chrono::{DateTime, Local, Timelike, Utc};
use rain_core::{CalendarPermission, TodoItem};
use rune::{El, Family, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text, text_input};

use crate::app::{ActiveView, RainApp, WindowChrome};
use crate::ui::calendar_view::{event_local_date, format_event_time_range};
use crate::ui::icons;
use crate::ui::sidebar::format_relative_age;
use crate::ui::theme::{ThemePalette, parse_hex_color};

const TABULAR: &str = "'tnum' 1";
const MAX_OPEN_TODOS: usize = 6;
const MAX_RECENT_PAGES: usize = 6;

/// Target format for the Quick Capture to Inbox input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureKind {
    #[default]
    Note,
    Todo,
}

/// UI state for the Home dashboard view.
#[derive(Clone, Debug)]
pub struct HomeViewState {
    pub capture_input: TextEdit,
    pub capture_kind: CaptureKind,
    pub capture_feedback: Option<String>,
    pub open_todos: Vec<TodoItem>,
}

impl Default for HomeViewState {
    fn default() -> Self {
        Self {
            capture_input: TextEdit::new(""),
            capture_kind: CaptureKind::Note,
            capture_feedback: None,
            open_todos: Vec::new(),
        }
    }
}

/// Renders the Home landing dashboard beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let eyebrow_style = palette.ui_font(10.5, 620.0).tracking(0.9);
    let greeting_style = palette.display_font(26.0, 650.0).tracking(-0.3);
    let card_title_style = palette.ui_font(13.5, 620.0);
    let body_style = palette.ui_font(13.0, 450.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let count_style = palette.ui_font(11.0, 500.0).features(TABULAR);
    let mono_num = TextStyle::new(10.5, 500.0)
        .family(Family::Mono)
        .features(TABULAR);

    let topbar = build_topbar(state, palette, chrome, small_style);

    let now_local = Local::now();
    let now_utc = Utc::now();
    let date_eyebrow = now_local.format("%A · %B %-d").to_string().to_uppercase();
    let greeting = greeting_for_hour(now_local.hour());

    // Editorial header row
    let mut header = row()
        .key("home-header")
        .w_full()
        .gap(12.0)
        .justify_between()
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(date_eyebrow)
                        .font(eyebrow_style)
                        .color(palette.fg_subtle),
                )
                .child(
                    text(greeting)
                        .font(greeting_style)
                        .color(palette.fg)
                        .truncate(),
                ),
        );

    if let Some(doc) = state.doc.as_ref() {
        let label = format!("Continue: {}", doc.title_edit.text.trim());
        let display = if doc.title_edit.text.trim().is_empty() {
            format!("Continue: {}", doc.path.file_stem())
        } else {
            label
        };
        header = header.child(
            palette
                .style_control(
                    row()
                        .key("home-continue-btn")
                        .role("button")
                        .label(display.clone())
                        .max_w(220.0)
                        .px(11.0)
                        .py(6.5)
                        .gap(6.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .center_y(),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.active_view = ActiveView::Editor;
                })
                .child(icon(&icons::FILE_TEXT, 13.0).color(palette.fg_muted))
                .child(
                    el().grow(1.0)
                        .min_w(0.0)
                        .clip_x()
                        .child(text(display).font(small_style).color(palette.fg).truncate()),
                )
                .child(icon(&icons::ARROW_UP_RIGHT, 12.0).color(palette.fg_subtle)),
        );
    }

    let capture_card =
        build_capture_card(state, palette, card_title_style, body_style, small_style);
    let pinned_card = build_pinned_card(
        state,
        palette,
        card_title_style,
        body_style,
        small_style,
        count_style,
    );

    let todos_card = build_todos_card(
        state,
        palette,
        card_title_style,
        body_style,
        small_style,
        count_style,
    );
    let recent_card = build_recent_card(
        state,
        palette,
        now_utc,
        card_title_style,
        body_style,
        small_style,
        mono_num,
    );
    let main_grid = row()
        .key("home-main-grid")
        .w_full()
        .gap(16.0)
        .child(todos_card)
        .child(recent_card);

    let folders_card = build_folders_card(
        state,
        palette,
        card_title_style,
        body_style,
        small_style,
        count_style,
    );

    let schedule_card = build_schedule_card(
        state,
        palette,
        card_title_style,
        body_style,
        small_style,
        count_style,
        mono_num,
    );

    let column = col()
        .key("home-column")
        .w_full()
        .max_w(880.0)
        .gap(16.0)
        .child(header)
        .child(capture_card)
        .child(pinned_card)
        .child(schedule_card)
        .child(main_grid)
        .child(folders_card)
        .child(el().w_full().h(48.0));

    let mut shell = col()
        .key("home-shell")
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
            .key("home-view")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(ScrollSpec::default())
            .px(28.0)
            .py(24.0)
            .items_center()
            .child(column),
    )
}

fn build_topbar(
    state: &RainApp,
    palette: &ThemePalette,
    chrome: WindowChrome,
    small_style: TextStyle,
) -> El {
    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };

    let mut left_group = row()
        .key("home-topbar-left")
        .grow(1.0)
        .min_w(0.0)
        .gap(10.0)
        .center_y();
    if !state.sidebar_open {
        left_group = left_group.child(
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
    left_group = left_group
        .child(crate::ui::nav_history_buttons(state, palette))
        .child(
            text("Home")
                .font(TextStyle::new(12.0, 450.0).family(Family::Mono))
                .color(palette.fg_subtle),
        );

    let mut bar = row()
        .key("home-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(12.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(left_group);

    if !state.sidebar_open {
        let right_group = row()
            .key("home-topbar-right")
            .gap(8.0)
            .center_y()
            .child(
                palette
                    .style_control(
                        row()
                            .key("home-topbar-search")
                            .role("button")
                            .label("Quick Switcher")
                            .px(8.0)
                            .py(3.0)
                            .gap(5.0)
                            .fill(palette.surface)
                            .border(1.0, palette.border)
                            .hover(palette.surface_hover)
                            .center_y(),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.open_palette();
                    })
                    .child(icon(&icons::SEARCH, 12.0).color(palette.fg_muted))
                    .child(text("Search").font(small_style).color(palette.fg_muted))
                    .child(
                        text("⌘K")
                            .font(TextStyle::new(10.0, 500.0).family(Family::Mono))
                            .color(palette.fg_subtle),
                    ),
            )
            .child(
                palette
                    .style_control(
                        row()
                            .key("home-topbar-today")
                            .role("button")
                            .label("Today's Note")
                            .px(9.0)
                            .py(3.5)
                            .gap(4.0)
                            .fill(palette.surface)
                            .border(1.0, palette.border)
                            .hover(palette.surface_hover)
                            .center_y(),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.open_daily_note(None);
                    })
                    .child(icon(&icons::TODAY, 12.0).color(palette.fg_muted))
                    .child(text("Today's Note").font(small_style).color(palette.fg)),
            )
            .child(
                palette
                    .style_cta(
                        row()
                            .key("home-topbar-new-page")
                            .role("button")
                            .label("New Page")
                            .px(9.0)
                            .py(3.5)
                            .gap(4.0)
                            .center_y(),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.create_untitled_page();
                    })
                    .child(icon(&icons::PLUS, 12.0).color(palette.cta_fg))
                    .child(text("New Page").font(small_style).color(palette.cta_fg)),
            );
        bar = bar.child(right_group);
    }

    bar
}

fn card_shell(key: &'static str, palette: &ThemePalette) -> El {
    palette.style_card(col().key(key).w_full().min_w(0.0).padding(14.0).gap(10.0))
}

fn build_capture_card(
    state: &RainApp,
    palette: &ThemePalette,
    card_title_style: TextStyle,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let mode_btn = |label: &'static str, kind: CaptureKind, key: &'static str| {
        let active = state.home.capture_kind == kind;
        palette
            .style_segmented_item(
                el().key(key)
                    .role("button")
                    .label(format!("Capture as {label}"))
                    .px(10.0)
                    .py(3.5),
                active,
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.home.capture_kind = kind;
                app.home.capture_feedback = None;
            })
            .child(text(label).font(small_style).color(if active {
                palette.fg
            } else {
                palette.fg_muted
            }))
    };

    let mut title_row = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(7.0)
        .center_y()
        .child(icon(&icons::INBOX, 14.0).color(palette.accent))
        .child(
            text("Quick capture")
                .font(card_title_style)
                .color(palette.fg),
        );
    if let Some(ref feedback) = state.home.capture_feedback {
        title_row = title_row.child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(feedback.as_str())
                    .font(small_style)
                    .color(palette.success)
                    .truncate(),
            ),
        );
    }

    let placeholder = match state.home.capture_kind {
        CaptureKind::Note => "Jot a thought into Inbox...",
        CaptureKind::Todo => "Add a task to Inbox...",
    };

    card_shell("home-capture-card", palette)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .justify_between()
                .center_y()
                .child(title_row)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(
                            palette
                                .style_segmented_track(row())
                                .child(mode_btn(
                                    "Note",
                                    CaptureKind::Note,
                                    "home-capture-mode-note",
                                ))
                                .child(mode_btn(
                                    "Todo",
                                    CaptureKind::Todo,
                                    "home-capture-mode-todo",
                                )),
                        )
                        .child(
                            palette
                                .style_control(
                                    el().key("home-open-inbox-btn")
                                        .role("button")
                                        .label("Open Inbox")
                                        .px(7.0)
                                        .py(3.5)
                                        .hover(palette.surface_hover),
                                )
                                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                    app.open_or_create_wikilink("Inbox");
                                })
                                .child(text("Inbox").font(small_style).color(palette.fg_muted)),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    palette
                        .style_well(
                            text_input(&state.home.capture_input, body_style)
                                .key("home-capture-input")
                                .label("Quick capture to Inbox")
                                .grow(1.0)
                                .min_w(0.0)
                                .px(10.0)
                                .py(8.0),
                        )
                        .color(palette.fg)
                        .placeholder(placeholder, palette.fg_subtle)
                        .caret(palette.accent, palette.sel)
                        .single_line()
                        .on_edit(|app: &mut RainApp| &mut app.home.capture_input)
                        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                            app.quick_capture_to_inbox();
                        }),
                )
                .child(
                    palette
                        .style_cta(
                            el().key("home-capture-submit")
                                .role("button")
                                .label("Capture to Inbox")
                                .px(13.0)
                                .py(8.0),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.quick_capture_to_inbox();
                        })
                        .child(text("Capture").font(small_style).color(palette.cta_fg)),
                ),
        )
}

fn build_pinned_card(
    state: &RainApp,
    palette: &ThemePalette,
    card_title_style: TextStyle,
    body_style: TextStyle,
    small_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let pinned = crate::vault_items::pinned_items(state);

    let mut card = card_shell("home-pinned-card", palette).child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(
                row()
                    .gap(7.0)
                    .center_y()
                    .child(icon(&icons::PIN_FILLED, 13.0).color(palette.accent))
                    .child(text("Pinned").font(card_title_style).color(palette.fg)),
            )
            .child(
                text(pinned.len().to_string())
                    .font(count_style)
                    .color(palette.fg_subtle),
            ),
    );

    if pinned.is_empty() {
        let mut suggestions = row().gap(6.0).center_y();
        for info in crate::vault_items::recent_items(state, 2) {
            let item_pin = info.item.clone();
            let chip_label = format!("Pin {}", info.title);
            suggestions = suggestions.child(
                el().key(format!("home-pin-suggest-{}", info.item.as_str()))
                    .role("button")
                    .label(chip_label.clone())
                    .max_w(160.0)
                    .px(8.0)
                    .py(3.5)
                    .radius(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.toggle_pin_item(&item_pin);
                    })
                    .child(
                        el().w_full().clip_x().child(
                            text(chip_label)
                                .font(small_style)
                                .color(palette.fg_muted)
                                .truncate(),
                        ),
                    ),
            );
        }
        card = card.child(
            row()
                .w_full()
                .gap(10.0)
                .justify_between()
                .center_y()
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text("Pin important items to keep them handy here.")
                            .font(body_style)
                            .color(palette.fg_subtle)
                            .truncate(),
                    ),
                )
                .child(suggestions),
        );
        return card;
    }

    for chunk in pinned.chunks(2) {
        let mut grid_row = row().w_full().gap(10.0);
        for info in chunk {
            let item_open = info.item.clone();
            let item_unpin = info.item.clone();
            let (badge_fg, badge_bg, badge_icon) =
                crate::vault_items::item_badge(state, palette, info);
            let sub = if let Some(folder) = info.folder.clone() {
                folder
            } else if info.open_todos > 0 {
                format!("{} open", info.open_todos)
            } else if info.is_spreadsheet() {
                "Spreadsheet".to_owned()
            } else {
                info.item.file_name().to_owned()
            };
            let title = info.title.clone();
            let kind_label = if info.is_spreadsheet() {
                "Open pinned spreadsheet"
            } else {
                "Open pinned page"
            };
            let unpin_label = if info.is_spreadsheet() {
                "Unpin spreadsheet"
            } else {
                "Unpin page"
            };

            let tile = palette
                .style_well(
                    row()
                        .key(format!("home-pinned-{}", info.item.as_str()))
                        .role("button")
                        .label(format!("{kind_label} {title}"))
                        .grow(1.0)
                        .min_w(0.0)
                        .px(10.0)
                        .py(8.0)
                        .gap(8.0)
                        .hover(palette.surface_hover)
                        .justify_between()
                        .center_y(),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.open_item(&item_open);
                })
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().w(24.0)
                                .h(24.0)
                                .radius(6.0)
                                .fill(badge_bg)
                                .center()
                                .child(icon(badge_icon, 13.0).color(badge_fg)),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(1.0)
                                .child(
                                    el().w_full().clip_x().child(
                                        text(&title)
                                            .font(TextStyle::new(13.0, 560.0).family(Family::Sans))
                                            .color(palette.fg)
                                            .truncate(),
                                    ),
                                )
                                .child(
                                    el().w_full().clip_x().child(
                                        text(sub)
                                            .font(TextStyle::new(11.0, 420.0).family(Family::Sans))
                                            .color(palette.fg_subtle)
                                            .truncate(),
                                    ),
                                ),
                        ),
                )
                .child(
                    el().key(format!("home-unpin-{}", info.item.as_str()))
                        .role("button")
                        .label(unpin_label)
                        .w(22.0)
                        .h(22.0)
                        .radius(5.0)
                        .hover(palette.surface)
                        .center()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.toggle_pin_item(&item_unpin);
                        })
                        .child(icon(&icons::PIN_FILLED, 11.5).color(palette.accent)),
                );
            grid_row = grid_row.child(tile);
        }
        if chunk.len() == 1 {
            grid_row = grid_row.child(el().grow(1.0).min_w(0.0));
        }
        card = card.child(grid_row);
    }

    card
}

fn build_todos_card(
    state: &RainApp,
    palette: &ThemePalette,
    card_title_style: TextStyle,
    body_style: TextStyle,
    small_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let total_open = state.home.open_todos.len();
    let mut card = palette
        .style_card(
            col()
                .key("home-todos-card")
                .grow(1.0)
                .min_w(0.0)
                .padding(14.0)
                .gap(8.0),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(7.0)
                        .center_y()
                        .child(icon(&icons::CHECK_SQUARE, 14.0).color(palette.accent))
                        .child(text("Open Todos").font(card_title_style).color(palette.fg))
                        .child(
                            el().px(6.0)
                                .py(1.0)
                                .radius(palette.badge_radius)
                                .fill(palette.accent_soft)
                                .child(
                                    text(total_open.to_string())
                                        .font(count_style)
                                        .color(palette.accent),
                                ),
                        ),
                )
                .child(
                    el().key("home-view-all-todos")
                        .role("button")
                        .label("View all todos")
                        .px(7.0)
                        .py(3.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.open_todos_view();
                        })
                        .child(text("All").font(small_style).color(palette.fg_muted)),
                ),
        );

    if state.home.open_todos.is_empty() {
        card = card.child(
            el().key("home-todos-empty")
                .w_full()
                .py(18.0)
                .center()
                .child(
                    text("All caught up.")
                        .font(body_style)
                        .color(palette.fg_subtle),
                ),
        );
        return card;
    }

    for item in state.home.open_todos.iter().take(MAX_OPEN_TODOS) {
        let p_toggle = item.page_path.clone();
        let p_jump = item.page_path.as_str().to_owned();
        let idx = item.block_index;

        card = card.child(
            row()
                .key(format!("home-todo-row-{}-{idx}", item.page_path))
                .w_full()
                .min_w(0.0)
                .px(6.0)
                .py(5.0)
                .gap(8.0)
                .radius(7.0)
                .hover(palette.surface_hover)
                .center_y()
                .child(
                    el().key(format!("home-todo-check-{}-{idx}", item.page_path))
                        .role("checkbox")
                        .label("Complete todo")
                        .w(17.0)
                        .h(17.0)
                        .radius(palette.checkbox_radius)
                        .fill(palette.surface)
                        .border(1.0, palette.border_strong)
                        .hover(palette.accent_soft)
                        .center()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.toggle_aggregated_todo(p_toggle.clone(), idx, true);
                        }),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .role("button")
                        .label(format!("Open todo in {}", item.page_title))
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.open_page_at_block(&p_jump, idx);
                        })
                        .child(
                            el().w_full().clip_x().child(
                                text(&item.text)
                                    .font(body_style)
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                        )
                        .child(
                            el().w_full().clip_x().child(
                                text(&item.page_title)
                                    .font(TextStyle::new(11.0, 420.0).family(Family::Sans))
                                    .color(palette.fg_subtle)
                                    .truncate(),
                            ),
                        ),
                ),
        );
    }

    if total_open > MAX_OPEN_TODOS {
        let extra = total_open - MAX_OPEN_TODOS;
        card = card.child(
            el().key("home-todos-more")
                .role("button")
                .label(format!("View {extra} more todos"))
                .w_full()
                .px(6.0)
                .py(5.0)
                .radius(6.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_todos_view();
                })
                .child(
                    text(format!("+ {extra} more"))
                        .font(small_style)
                        .color(palette.accent),
                ),
        );
    }

    card
}

fn build_recent_card(
    state: &RainApp,
    palette: &ThemePalette,
    now: DateTime<Utc>,
    card_title_style: TextStyle,
    body_style: TextStyle,
    small_style: TextStyle,
    mono_num: TextStyle,
) -> El {
    let recent = crate::vault_items::recent_items(state, MAX_RECENT_PAGES);

    let mut card = palette
        .style_card(
            col()
                .key("home-recent-card")
                .grow(1.0)
                .min_w(0.0)
                .padding(14.0)
                .gap(8.0),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(7.0)
                        .center_y()
                        .child(icon(&icons::CLOCK, 14.0).color(palette.fg_muted))
                        .child(text("Recent").font(card_title_style).color(palette.fg)),
                )
                .child(
                    el().key("home-recent-new-page")
                        .role("button")
                        .label("New page")
                        .px(7.0)
                        .py(3.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.create_untitled_page();
                        })
                        .child(text("New").font(small_style).color(palette.fg_muted)),
                ),
        );

    if recent.is_empty() {
        card = card.child(
            el().key("home-recent-empty")
                .w_full()
                .py(18.0)
                .center()
                .child(
                    text("No items yet.")
                        .font(body_style)
                        .color(palette.fg_subtle),
                ),
        );
        return card;
    }

    for info in recent {
        let item_open = info.item.clone();
        let item_pin = info.item.clone();
        let is_pinned = state.is_item_pinned(&info.item);
        let (badge_fg, badge_bg, badge_icon) =
            crate::vault_items::item_badge(state, palette, &info);
        let age_label = info
            .updated_at
            .map(|t| format_relative_age(now, t))
            .unwrap_or_default();
        let sub = if let Some(f) = info.folder.clone() {
            f
        } else if info.open_todos > 0 {
            format!("{} open", info.open_todos)
        } else if info.is_spreadsheet() {
            "Spreadsheet".to_owned()
        } else {
            String::new()
        };
        let title = info.title.clone();

        let mut text_col = col().grow(1.0).min_w(0.0).gap(1.0).child(
            el().w_full()
                .clip_x()
                .child(text(&title).font(body_style).color(palette.fg).truncate()),
        );
        if !sub.is_empty() {
            text_col = text_col.child(
                el().w_full().clip_x().child(
                    text(sub)
                        .font(TextStyle::new(11.0, 420.0).family(Family::Sans))
                        .color(palette.fg_subtle)
                        .truncate(),
                ),
            );
        }

        let mut trailing = row().gap(4.0).center_y();
        if !age_label.is_empty() {
            trailing = trailing.child(text(age_label).font(mono_num).color(palette.fg_subtle));
        }
        trailing = trailing.child(
            el().key(format!("home-recent-pin-{}", info.item.as_str()))
                .role("button")
                .label(if is_pinned {
                    if info.is_spreadsheet() {
                        "Unpin spreadsheet"
                    } else {
                        "Unpin page"
                    }
                } else if info.is_spreadsheet() {
                    "Pin spreadsheet"
                } else {
                    "Pin page"
                })
                .w(20.0)
                .h(20.0)
                .radius(4.0)
                .hover(palette.surface)
                .center()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.toggle_pin_item(&item_pin);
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
                        palette.fg_subtle
                    }),
                ),
        );

        card = card.child(
            row()
                .key(format!("home-recent-{}", info.item.as_str()))
                .role("button")
                .label(format!("Open {}", info.title))
                .w_full()
                .min_w(0.0)
                .px(6.0)
                .py(5.0)
                .gap(8.0)
                .radius(7.0)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.open_item(&item_open);
                })
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().w(22.0)
                                .h(22.0)
                                .radius(5.0)
                                .fill(badge_bg)
                                .center()
                                .child(icon(badge_icon, 12.0).color(badge_fg)),
                        )
                        .child(text_col),
                )
                .child(trailing),
        );
    }

    card
}

fn build_folders_card(
    state: &RainApp,
    palette: &ThemePalette,
    card_title_style: TextStyle,
    body_style: TextStyle,
    small_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let mut folder_counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for p in &state.pages {
        if let Some(f_str) = p.path.folder() {
            let mut cur = Some(f_str);
            while let Some(seg_path) = cur {
                let entry = folder_counts.entry(seg_path).or_insert((0, 0));
                entry.0 += 1;
                cur = seg_path.rsplit_once('/').map(|(parent, _)| parent);
            }
        }
    }
    for s in &state.spreadsheets {
        if let Some(f_str) = s.path.folder() {
            let mut cur = Some(f_str);
            while let Some(seg_path) = cur {
                let entry = folder_counts.entry(seg_path).or_insert((0, 0));
                entry.1 += 1;
                cur = seg_path.rsplit_once('/').map(|(parent, _)| parent);
            }
        }
    }

    let mut card = card_shell("home-folders-card", palette).child(
        row()
            .key("home-folders-header")
            .w_full()
            .justify_between()
            .center_y()
            .child(
                row()
                    .gap(7.0)
                    .center_y()
                    .child(icon(&icons::FOLDER, 14.0).color(palette.fg_muted))
                    .child(text("Folders").font(card_title_style).color(palette.fg))
                    .child(
                        text(state.folders.len().to_string())
                            .font(count_style)
                            .color(palette.fg_subtle),
                    ),
            )
            .child(
                row()
                    .key("home-new-folder-btn")
                    .role("button")
                    .label("New Folder")
                    .px(8.0)
                    .py(3.5)
                    .gap(4.0)
                    .radius(6.0)
                    .hover(palette.surface_hover)
                    .center_y()
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.open_create_folder_modal(None);
                    })
                    .child(icon(&icons::PLUS, 12.0).color(palette.fg_muted))
                    .child(text("New").font(small_style).color(palette.fg_muted)),
            ),
    );

    if state.folders.is_empty() {
        card = card.child(
            row()
                .key("home-folders-empty")
                .w_full()
                .gap(10.0)
                .justify_between()
                .center_y()
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text("Organize pages and spreadsheets into folders with custom icons and colors.")
                            .font(body_style)
                            .color(palette.fg_subtle)
                            .truncate(),
                    ),
                )
                .child(
                    el().key("home-empty-create-folder")
                        .role("button")
                        .label("Create folder")
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.open_create_folder_modal(None);
                        })
                        .child(
                            text("Create folder")
                                .font(small_style)
                                .color(palette.fg_muted),
                        ),
                ),
        );
        return card;
    }

    for (row_index, chunk) in state.folders.chunks(2).enumerate() {
        let mut grid_row = row()
            .key(format!("home-folders-row-{row_index}"))
            .w_full()
            .gap(10.0);
        for folder in chunk {
            let (fg, soft_bg) = palette.folder_color(folder.color.as_deref());
            let ic = icons::folder_icon_by_slug(folder.icon.as_deref());
            let (page_count, sheet_count) = folder_counts
                .get(folder.path.as_str())
                .copied()
                .unwrap_or((0, 0));
            let pages_label = if page_count == 1 {
                "1 page".to_owned()
            } else {
                format!("{page_count} pages")
            };
            let count_label = if sheet_count == 0 {
                pages_label
            } else {
                let sheets_label = if sheet_count == 1 {
                    "1 spreadsheet".to_owned()
                } else {
                    format!("{sheet_count} spreadsheets")
                };
                format!("{pages_label} · {sheets_label}")
            };
            let f_open = folder.path.clone();
            let f_add = folder.path.clone();

            let tile = palette
                .style_well(
                    row()
                        .key(format!("home-folder-{}", folder.path))
                        .role("button")
                        .label(format!("Folder {}", folder.path.as_str()))
                        .grow(1.0)
                        .min_w(0.0)
                        .px(10.0)
                        .py(8.0)
                        .gap(8.0)
                        .hover(palette.surface_hover)
                        .justify_between()
                        .center_y(),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.open_folder_from_home(&f_open);
                })
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().w(24.0)
                                .h(24.0)
                                .radius(6.0)
                                .fill(soft_bg)
                                .center()
                                .child(icon(ic, 13.0).color(fg)),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(1.0)
                                .child(
                                    el().w_full().clip_x().child(
                                        text(folder.path.as_str())
                                            .font(TextStyle::new(13.0, 540.0).family(Family::Sans))
                                            .color(palette.fg)
                                            .truncate(),
                                    ),
                                )
                                .child(
                                    text(count_label)
                                        .font(TextStyle::new(11.0, 420.0).family(Family::Sans))
                                        .color(palette.fg_subtle),
                                ),
                        ),
                )
                .child(
                    el().key(format!("home-folder-add-page-{}", folder.path))
                        .role("button")
                        .label(format!("New page in {}", folder.path.name()))
                        .w(22.0)
                        .h(22.0)
                        .radius(5.0)
                        .hover(palette.surface)
                        .center()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.create_untitled_page_in_folder(Some(&f_add));
                        })
                        .child(icon(&icons::PLUS, 12.0).color(palette.fg_muted)),
                );
            grid_row = grid_row.child(tile);
        }
        if chunk.len() == 1 {
            grid_row = grid_row.child(
                el().key(format!("home-folders-filler-{row_index}"))
                    .grow(1.0)
                    .min_w(0.0),
            );
        }
        card = card.child(grid_row);
    }

    card
}

fn build_schedule_card(
    state: &RainApp,
    palette: &ThemePalette,
    card_title_style: TextStyle,
    body_style: TextStyle,
    small_style: TextStyle,
    count_style: TextStyle,
    mono_num: TextStyle,
) -> El {
    let today = Local::now().date_naive();
    let today_count = state.today_calendar_event_count();
    let mut header_actions = row().key("home-schedule-actions").gap(4.0).center_y();
    if state.calendar.status.permission == CalendarPermission::Authorized {
        header_actions = header_actions.child(
            el().key("home-calendar-sync-btn")
                .role("button")
                .label("Sync calendars")
                .w(24.0)
                .h(24.0)
                .radius(5.0)
                .hover(palette.surface_hover)
                .center()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.sync_calendar();
                })
                .child(icon(&icons::REFRESH, 12.0).color(palette.fg_muted)),
        );
    }
    header_actions = header_actions
        .child(
            el().key("home-calendar-manage-btn")
                .role("button")
                .label("Calendar settings")
                .px(7.0)
                .py(3.0)
                .radius(5.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_calendar_modal();
                })
                .child(text("Calendars").font(small_style).color(palette.fg_muted)),
        )
        .child(
            el().key("home-calendar-open-view")
                .role("button")
                .label("Open calendar agenda")
                .px(7.0)
                .py(3.0)
                .radius(5.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_calendar_view();
                })
                .child(text("All").font(small_style).color(palette.fg_muted)),
        );

    let mut title_group = row()
        .key("home-schedule-title")
        .gap(7.0)
        .center_y()
        .child(icon(&icons::CALENDAR, 14.0).color(palette.accent))
        .child(text("Schedule").font(card_title_style).color(palette.fg));
    if today_count > 0 {
        title_group = title_group.child(
            el().key("home-schedule-today-badge")
                .px(6.0)
                .py(1.0)
                .radius(palette.badge_radius)
                .fill(palette.accent_soft)
                .child(
                    text(today_count.to_string())
                        .font(count_style)
                        .color(palette.accent),
                ),
        );
    }

    let mut card = card_shell("home-schedule-card", palette).child(
        row()
            .key("home-schedule-header")
            .w_full()
            .justify_between()
            .center_y()
            .child(title_group)
            .child(header_actions),
    );

    match state.calendar.status.permission {
        CalendarPermission::NotDetermined | CalendarPermission::Unknown => {
            return card.child(
                row()
                    .key("home-schedule-connect")
                    .w_full()
                    .gap(10.0)
                    .justify_between()
                    .center_y()
                    .child(
                        el().grow(1.0).min_w(0.0).clip_x().child(
                            text("Show iCloud and Gmail events from Apple Calendar.")
                                .font(body_style)
                                .color(palette.fg_subtle)
                                .truncate(),
                        ),
                    )
                    .child(
                        palette
                            .style_cta(
                                el().key("home-calendar-connect-btn")
                                    .role("button")
                                    .label("Connect Apple Calendar")
                                    .px(11.0)
                                    .py(5.5),
                            )
                            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                app.request_calendar_access();
                            })
                            .child(
                                text("Connect Apple Calendar")
                                    .font(small_style)
                                    .color(palette.cta_fg),
                            ),
                    ),
            );
        }
        CalendarPermission::Denied | CalendarPermission::Restricted => {
            return card.child(
                row()
                    .key("home-schedule-denied")
                    .w_full()
                    .gap(10.0)
                    .justify_between()
                    .center_y()
                    .child(
                        el().grow(1.0).min_w(0.0).clip_x().child(
                            text("Calendar access is off in macOS System Settings.")
                                .font(body_style)
                                .color(palette.fg_subtle)
                                .truncate(),
                        ),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .child(
                                palette
                                    .style_cta(
                                        el().key("home-calendar-settings-os-btn")
                                            .role("button")
                                            .label("Open System Settings")
                                            .px(9.0)
                                            .py(5.0),
                                    )
                                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                        app.open_calendar_privacy_settings();
                                    })
                                    .child(
                                        text("System Settings")
                                            .font(small_style)
                                            .color(palette.cta_fg),
                                    ),
                            )
                            .child(
                                el().key("home-calendar-recheck-btn")
                                    .role("button")
                                    .label("Recheck calendar access")
                                    .px(9.0)
                                    .py(5.0)
                                    .radius(6.0)
                                    .fill(palette.well)
                                    .border(1.0, palette.border)
                                    .hover(palette.surface_hover)
                                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                        app.refresh_calendar();
                                    })
                                    .child(text("Recheck").font(small_style).color(palette.fg)),
                            ),
                    ),
            );
        }
        CalendarPermission::Unavailable => {
            return card.child(
                text("Calendar sync is unavailable on this server.")
                    .key("home-schedule-unavailable")
                    .font(body_style)
                    .color(palette.fg_subtle),
            );
        }
        CalendarPermission::Authorized => {}
    }

    let upcoming: Vec<_> = state
        .calendar
        .events
        .iter()
        .filter(|ev| event_local_date(ev) >= today)
        .take(5)
        .collect();

    if upcoming.is_empty() {
        return card.child(
            el().key("home-schedule-empty")
                .w_full()
                .py(10.0)
                .center()
                .child(
                    text("No upcoming events.")
                        .font(body_style)
                        .color(palette.fg_subtle),
                ),
        );
    }

    for ev in upcoming {
        let dot_color = ev
            .color_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(palette.accent);
        let ev_day = event_local_date(ev);
        let day_prefix = match (ev_day - today).num_days() {
            0 => String::new(),
            1 => "Tmrw ".to_owned(),
            _ => format!("{} ", ev_day.format("%a")),
        };
        let when = format!("{day_prefix}{}", format_event_time_range(ev));
        let mut sub = format!("{} · {}", ev.calendar_title, ev.account);
        if let Some(ref loc) = ev.location
            && !loc.trim().is_empty()
        {
            sub.push_str(" · ");
            sub.push_str(loc.trim());
        }
        let uid = ev.uid.clone();
        let has_note = ev.linked_page.is_some();

        card = card.child(
            row()
                .key(format!("home-calendar-event-{}", ev.uid))
                .w_full()
                .min_w(0.0)
                .px(6.0)
                .py(5.0)
                .gap(8.0)
                .radius(7.0)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(el().w(7.0).h(7.0).radius(4.0).fill(dot_color))
                        .child(
                            el().w(104.0).min_w(104.0).clip_x().child(
                                text(when).font(mono_num).color(palette.fg_muted).truncate(),
                            ),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(1.0)
                                .child(
                                    el().w_full().clip_x().child(
                                        text(&ev.title)
                                            .font(body_style)
                                            .color(palette.fg)
                                            .truncate(),
                                    ),
                                )
                                .child(
                                    el().w_full().clip_x().child(
                                        text(sub)
                                            .font(TextStyle::new(11.0, 420.0).family(Family::Sans))
                                            .color(palette.fg_subtle)
                                            .truncate(),
                                    ),
                                ),
                        ),
                )
                .child(
                    el().key(format!("home-calendar-note-{}", ev.uid))
                        .role("button")
                        .label(if has_note {
                            format!("Open event note for {}", ev.title)
                        } else {
                            format!("Create event note for {}", ev.title)
                        })
                        .px(8.0)
                        .py(3.5)
                        .radius(6.0)
                        .fill(if has_note {
                            palette.accent_soft
                        } else {
                            palette.well
                        })
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.open_or_create_event_note(&uid);
                        })
                        .child(
                            text(if has_note { "Note ↗" } else { "+ Note" })
                                .font(small_style)
                                .color(if has_note {
                                    palette.accent
                                } else {
                                    palette.fg_muted
                                }),
                        ),
                ),
        );
    }

    card
}

fn greeting_for_hour(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}
