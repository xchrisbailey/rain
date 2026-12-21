//! Non-Markdown Home dashboard landing view with Quick Capture to Inbox,
//! Pinned Pages, Open Todos, Recent Pages, and Folders overview cards.

use std::collections::BTreeMap;

use chrono::{DateTime, Local, Timelike, Utc};
use rain_core::{PageSummary, TodoItem};
use rune::{
    Color, El, Family, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text, text_input,
};

use crate::app::{ActiveView, RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::sidebar::format_relative_age;
use crate::ui::theme::ThemePalette;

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
    let eyebrow_style = TextStyle::new(10.5, 620.0)
        .family(Family::Sans)
        .tracking(0.9);
    let greeting_style = TextStyle::new(26.0, 650.0)
        .family(Family::Named("New York, Georgia, serif"))
        .tracking(-0.3);
    let card_title_style = TextStyle::new(13.5, 620.0).family(Family::Sans);
    let body_style = TextStyle::new(13.0, 450.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);
    let count_style = TextStyle::new(11.0, 500.0)
        .family(Family::Sans)
        .features(TABULAR);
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
            row()
                .key("home-continue-btn")
                .role("button")
                .label(display.clone())
                .max_w(220.0)
                .px(11.0)
                .py(6.5)
                .gap(6.0)
                .radius(8.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .center_y()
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

    let column = col()
        .key("home-column")
        .w_full()
        .max_w(880.0)
        .gap(16.0)
        .child(header)
        .child(capture_card)
        .child(pinned_card)
        .child(main_grid)
        .child(folders_card)
        .child(el().w_full().h(48.0));

    col()
        .key("home-shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(topbar)
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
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

    let mut left_group = row().grow(1.0).min_w(0.0).gap(10.0).center_y();
    if !state.sidebar_open {
        left_group = left_group.child(
            el().key("topbar-sidebar-btn")
                .role("button")
                .label("Show Sidebar")
                .px(8.0)
                .py(3.0)
                .radius(6.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.sidebar_open = true;
                    app.settings.sidebar_open = true;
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
    left_group = left_group.child(
        text("Home")
            .font(TextStyle::new(12.0, 450.0).family(Family::Mono))
            .color(palette.fg_subtle),
    );

    let right_group = row()
        .gap(8.0)
        .center_y()
        .child(
            row()
                .key("home-topbar-search")
                .role("button")
                .label("Quick Switcher")
                .px(8.0)
                .py(3.0)
                .gap(5.0)
                .radius(6.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .center_y()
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
            row()
                .key("home-topbar-new-page")
                .role("button")
                .label("New Page")
                .px(8.0)
                .py(3.0)
                .gap(4.0)
                .radius(6.0)
                .fill(palette.cta_bg)
                .hover(palette.cta_bg_hover)
                .center_y()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.create_untitled_page();
                })
                .child(icon(&icons::PLUS, 12.0).color(palette.cta_fg))
                .child(text("New Page").font(small_style).color(palette.cta_fg)),
        );

    row()
        .key("home-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pl(leading_pad)
        .pr(16.0)
        .gap(12.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(left_group)
        .child(right_group)
}

fn card_shell(key: &'static str, palette: &ThemePalette) -> El {
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .shadow(1.0, 4.0, palette.card_shadow)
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
        el().key(key)
            .role("button")
            .label(format!("Capture as {label}"))
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .fill(if active {
                palette.surface
            } else {
                Color::TRANSPARENT
            })
            .border(
                1.0,
                if active {
                    palette.border
                } else {
                    Color::TRANSPARENT
                },
            )
            .hover(if active {
                palette.surface
            } else {
                palette.surface_hover
            })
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
                            row()
                                .padding(2.0)
                                .gap(2.0)
                                .radius(7.0)
                                .fill(palette.well)
                                .border(1.0, palette.border)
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
                            el().key("home-open-inbox-btn")
                                .role("button")
                                .label("Open Inbox")
                                .px(7.0)
                                .py(3.5)
                                .radius(6.0)
                                .hover(palette.surface_hover)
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
                    text_input(&state.home.capture_input, body_style)
                        .key("home-capture-input")
                        .label("Quick capture to Inbox")
                        .grow(1.0)
                        .min_w(0.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(8.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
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
                    el().key("home-capture-submit")
                        .role("button")
                        .label("Capture to Inbox")
                        .px(13.0)
                        .py(8.0)
                        .radius(8.0)
                        .fill(palette.cta_bg)
                        .hover(palette.cta_bg_hover)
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
    let pinned: Vec<&PageSummary> = state
        .pinned_pages
        .iter()
        .filter_map(|raw| state.pages.iter().find(|p| p.path.as_str() == raw))
        .collect();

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
        for p in state.pages.iter().take(2) {
            let p_pin = p.path.clone();
            let chip_label = format!("Pin {}", p.title);
            suggestions = suggestions.child(
                el().key(format!("home-pin-suggest-{}", p.path))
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
                        app.toggle_pin_page(&p_pin);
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
                        text("Pin important pages to keep them handy here.")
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
        for page in chunk {
            let p_open = page.path.as_str().to_owned();
            let p_unpin = page.path.clone();
            let (badge_fg, badge_bg, badge_icon) = folder_badge(state, palette, page.path.folder());
            let sub = if let Some(folder) = page.path.folder() {
                folder.to_owned()
            } else if page.open_todos > 0 {
                format!("{} open", page.open_todos)
            } else {
                page.path.file_name().to_owned()
            };

            let tile = row()
                .key(format!("home-pinned-{}", page.path))
                .role("button")
                .label(format!("Open pinned page {}", page.title))
                .grow(1.0)
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .radius(8.0)
                .fill(palette.well)
                .border(1.0, palette.border)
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
                                        text(&page.title)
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
                    el().key(format!("home-unpin-{}", page.path))
                        .role("button")
                        .label("Unpin page")
                        .w(22.0)
                        .h(22.0)
                        .radius(5.0)
                        .hover(palette.surface)
                        .center()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.toggle_pin_page(&p_unpin);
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
    let mut card = col()
        .key("home-todos-card")
        .grow(1.0)
        .min_w(0.0)
        .padding(14.0)
        .gap(8.0)
        .radius(12.0)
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
                        .gap(7.0)
                        .center_y()
                        .child(icon(&icons::CHECK_SQUARE, 14.0).color(palette.accent))
                        .child(text("Open Todos").font(card_title_style).color(palette.fg))
                        .child(
                            el().px(6.0)
                                .py(1.0)
                                .radius(6.0)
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
                        .radius(4.0)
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
    let mut recent: Vec<(&PageSummary, Option<DateTime<Utc>>)> = state
        .pages
        .iter()
        .map(|p| {
            let dt = p
                .updated_at
                .as_deref()
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|d| d.with_timezone(&Utc));
            (p, dt)
        })
        .collect();
    recent.sort_by(|(pa, ta), (pb, tb)| tb.cmp(ta).then_with(|| pa.path.cmp(&pb.path)));
    recent.truncate(MAX_RECENT_PAGES);

    let mut card = col()
        .key("home-recent-card")
        .grow(1.0)
        .min_w(0.0)
        .padding(14.0)
        .gap(8.0)
        .radius(12.0)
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
                        .gap(7.0)
                        .center_y()
                        .child(icon(&icons::CLOCK, 14.0).color(palette.fg_muted))
                        .child(
                            text("Recent Pages")
                                .font(card_title_style)
                                .color(palette.fg),
                        ),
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
                    text("No pages yet.")
                        .font(body_style)
                        .color(palette.fg_subtle),
                ),
        );
        return card;
    }

    for (page, dt) in recent {
        let p_open = page.path.as_str().to_owned();
        let p_pin = page.path.clone();
        let is_pinned = state.is_page_pinned(&page.path);
        let (badge_fg, badge_bg, badge_icon) = folder_badge(state, palette, page.path.folder());
        let age = dt.map(|t| format_relative_age(now, t)).unwrap_or_default();
        let sub = if let Some(f) = page.path.folder() {
            f.to_owned()
        } else if page.open_todos > 0 {
            format!("{} open", page.open_todos)
        } else {
            String::new()
        };

        let mut text_col = col().grow(1.0).min_w(0.0).gap(1.0).child(
            el().w_full().clip_x().child(
                text(&page.title)
                    .font(body_style)
                    .color(palette.fg)
                    .truncate(),
            ),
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
        if !age.is_empty() {
            trailing = trailing.child(text(age).font(mono_num).color(palette.fg_subtle));
        }
        trailing = trailing.child(
            el().key(format!("home-recent-pin-{}", page.path))
                .role("button")
                .label(if is_pinned { "Unpin page" } else { "Pin page" })
                .w(20.0)
                .h(20.0)
                .radius(4.0)
                .hover(palette.surface)
                .center()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.toggle_pin_page(&p_pin);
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
                .key(format!("home-recent-{}", page.path))
                .role("button")
                .label(format!("Open {}", page.title))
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
                    app.open_page(&p_open);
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
    // Count pages per folder (including descendants) and track most recent page inside each folder.
    let mut folder_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for p in &state.pages {
        if let Some(f_str) = p.path.folder() {
            let mut cur = Some(f_str);
            while let Some(seg_path) = cur {
                *folder_counts.entry(seg_path).or_insert(0) += 1;
                cur = seg_path.rsplit_once('/').map(|(parent, _)| parent);
            }
        }
    }

    let mut card = card_shell("home-folders-card", palette).child(
        row()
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
                .w_full()
                .gap(10.0)
                .justify_between()
                .center_y()
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text("Organize pages into folders with custom icons and colors.")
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

    for chunk in state.folders.chunks(2) {
        let mut grid_row = row().w_full().gap(10.0);
        for folder in chunk {
            let (fg, soft_bg) = palette.folder_color(folder.color.as_deref());
            let ic = icons::folder_icon_by_slug(folder.icon.as_deref());
            let count = folder_counts
                .get(folder.path.as_str())
                .copied()
                .unwrap_or(0);
            let count_label = if count == 1 {
                "1 page".to_owned()
            } else {
                format!("{count} pages")
            };
            let f_open = folder.path.clone();
            let f_add = folder.path.clone();

            let tile = row()
                .key(format!("home-folder-{}", folder.path))
                .role("button")
                .label(format!("Folder {}", folder.path.as_str()))
                .grow(1.0)
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .radius(8.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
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
            grid_row = grid_row.child(el().grow(1.0).min_w(0.0));
        }
        card = card.child(grid_row);
    }

    card
}

fn folder_badge(
    state: &RainApp,
    palette: &ThemePalette,
    folder_str: Option<&str>,
) -> (Color, Color, &'static rune::Icon) {
    if let Some(f_str) = folder_str {
        let meta = state.folders.iter().find(|f| f.path.as_str() == f_str);
        let (fg, bg) = palette.folder_color(meta.and_then(|m| m.color.as_deref()));
        let ic = icons::folder_icon_by_slug(meta.and_then(|m| m.icon.as_deref()));
        (fg, bg, ic)
    } else {
        (palette.fg_muted, palette.well, &icons::FILE_TEXT)
    }
}

fn greeting_for_hour(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}
