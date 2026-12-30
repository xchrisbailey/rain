//! Dedicated 14-day Calendar agenda view (`⌘3`) synced via macOS EventKit.

use std::collections::BTreeMap;

use chrono::{DateTime, Local, NaiveDate};
use rain_core::{CalendarEvent, CalendarPermission};
use rune::{El, Family, ScrollSpec, TextStyle, Tx, col, el, icon, row, text, text_input};

use crate::app::{RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::{ThemePalette, parse_hex_color};

const TABULAR: &str = "'tnum' 1";

/// Renders the dedicated 14-day Calendar agenda view beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let title_style = palette.display_font(24.0, 700.0);
    let body_style = palette.ui_font(13.5, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let day_style = palette.ui_font(11.5, 620.0).tracking(0.6);
    let time_style = TextStyle::new(12.0, 500.0)
        .family(Family::Mono)
        .features(TABULAR);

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
            text("Calendar")
                .font(TextStyle::new(12.0, 450.0).family(Family::Mono))
                .color(palette.fg_subtle),
        );
    let topbar = row()
        .key("calendar-topbar")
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

    let mut header_actions = row().gap(8.0).center_y();
    if state.calendar.status.permission == CalendarPermission::Authorized {
        header_actions = header_actions.child(
            palette
                .style_control(
                    row()
                        .key("calendar-view-sync-btn")
                        .role("button")
                        .label("Sync calendars")
                        .px(9.0)
                        .py(5.0)
                        .gap(5.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .center_y(),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.sync_calendar();
                })
                .child(icon(&icons::REFRESH, 12.0).color(palette.fg_muted))
                .child(
                    text(if state.calendar.syncing {
                        "Syncing..."
                    } else {
                        "Sync"
                    })
                    .font(small_style)
                    .color(palette.fg_muted),
                ),
        );
    }
    header_actions = header_actions.child(
        palette
            .style_control(
                el().key("calendar-view-manage-btn")
                    .role("button")
                    .label("Manage calendars")
                    .px(10.0)
                    .py(5.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover),
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.open_calendar_modal();
            })
            .child(text("Calendars").font(small_style).color(palette.fg)),
    );

    let mut column = col()
        .key("calendar-column")
        .w_full()
        .max_w(740.0)
        .gap(14.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Calendar").font(title_style).color(palette.fg))
                .child(header_actions),
        );

    match state.calendar.status.permission {
        CalendarPermission::NotDetermined | CalendarPermission::Unknown => {
            column = column.child(
                palette
                    .style_card(
                        col()
                            .key("calendar-permission-prompt")
                            .w_full()
                            .padding(20.0)
                            .gap(10.0),
                    )
                    .child(
                        text("Connect Apple Calendar")
                            .font(palette.ui_font(15.0, 620.0))
                            .color(palette.fg),
                    )
                    .child(
                        text("Rain reads iCloud and Gmail calendars signed into macOS Calendar so you can view your schedule and create linked Markdown event notes.")
                            .font(body_style)
                            .color(palette.fg_muted)
                            .w_full()
                            .wrap(),
                    )
                    .child(
                        row().child(
                            palette
                                .style_cta(
                                    el().key("calendar-view-connect-btn")
                                        .role("button")
                                        .label("Connect Apple Calendar")
                                        .px(12.0)
                                        .py(7.0),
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
                    ),
            );
        }
        CalendarPermission::Denied | CalendarPermission::Restricted => {
            column = column.child(
                palette
                    .style_card(
                        col()
                            .key("calendar-permission-denied")
                            .w_full()
                            .padding(20.0)
                            .gap(10.0),
                    )
                    .child(
                        text("Calendar access is turned off")
                            .font(palette.ui_font(15.0, 620.0))
                            .color(palette.fg),
                    )
                    .child(
                        text("Enable Rain in macOS System Settings → Privacy & Security → Calendars.")
                            .font(body_style)
                            .color(palette.fg_muted)
                            .w_full()
                            .wrap(),
                    )
                    .child(
                        row()
                            .gap(8.0)
                            .child(
                                palette
                                    .style_cta(
                                        el().key("calendar-view-os-settings")
                                            .role("button")
                                            .label("Open System Settings")
                                            .px(12.0)
                                            .py(7.0),
                                    )
                                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                        app.open_calendar_privacy_settings();
                                    })
                                    .child(
                                        text("Open System Settings")
                                            .font(small_style)
                                            .color(palette.cta_fg),
                                    ),
                            )
                            .child(
                                palette
                                    .style_control(
                                        el().key("calendar-view-recheck")
                                            .role("button")
                                            .label("Recheck permission")
                                            .px(11.0)
                                            .py(7.0)
                                            .fill(palette.well)
                                            .border(1.0, palette.border)
                                            .hover(palette.surface_hover),
                                    )
                                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                        app.refresh_calendar();
                                    })
                                    .child(text("Recheck").font(small_style).color(palette.fg)),
                            ),
                    ),
            );
        }
        CalendarPermission::Unavailable => {
            column = column.child(
                palette
                    .style_card(el().key("calendar-unavailable").w_full().padding(20.0))
                    .child(
                        text("Apple EventKit calendar sync is unavailable on this server.")
                            .font(body_style)
                            .color(palette.fg_subtle)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
        CalendarPermission::Authorized => {
            column = column.child(
                palette
                    .style_well(
                        text_input(&state.calendar.search, body_style)
                            .key("calendar-search-input")
                            .label("Filter calendar events")
                            .w_full()
                            .px(10.0)
                            .py(7.0),
                    )
                    .color(palette.fg)
                    .placeholder(
                        "Filter events, locations, or calendars...",
                        palette.fg_subtle,
                    )
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit(|app: &mut RainApp| &mut app.calendar.search),
            );

            let q = state.calendar.search.text.trim().to_ascii_lowercase();
            let mut by_day: BTreeMap<NaiveDate, Vec<&CalendarEvent>> = BTreeMap::new();
            for ev in &state.calendar.events {
                if !q.is_empty() {
                    let hay_title = ev.title.to_ascii_lowercase();
                    let hay_cal = ev.calendar_title.to_ascii_lowercase();
                    let hay_acc = ev.account.to_ascii_lowercase();
                    let hay_loc = ev.location.as_deref().unwrap_or("").to_ascii_lowercase();
                    if !hay_title.contains(&q)
                        && !hay_cal.contains(&q)
                        && !hay_acc.contains(&q)
                        && !hay_loc.contains(&q)
                    {
                        continue;
                    }
                }
                let day = event_local_date(ev);
                by_day.entry(day).or_default().push(ev);
            }

            if by_day.is_empty() {
                column = column.child(
                    el().key("calendar-agenda-empty")
                        .w_full()
                        .py(28.0)
                        .center()
                        .child(
                            text("No upcoming events in the next 14 days.")
                                .font(body_style)
                                .color(palette.fg_subtle),
                        ),
                );
            } else {
                let today = Local::now().date_naive();
                for (day, events) in by_day {
                    let heading = day_label(today, day);
                    let mut group = palette
                        .style_card(
                            col()
                                .key(format!("calendar-day-{day}"))
                                .w_full()
                                .padding(12.0)
                                .gap(6.0),
                        )
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .center_y()
                                .child(text(heading).font(day_style).color(palette.fg_subtle))
                                .child(
                                    palette
                                        .style_control(
                                            el().key(format!("calendar-daily-note-{day}"))
                                                .role("button")
                                                .label(format!("Open daily note for {day}"))
                                                .px(7.0)
                                                .py(2.5)
                                                .fill(palette.well)
                                                .border(1.0, palette.border)
                                                .hover(palette.surface_hover),
                                        )
                                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                            app.open_daily_note(Some(day));
                                        })
                                        .child(
                                            text("Daily note")
                                                .font(small_style)
                                                .color(palette.fg_muted),
                                        ),
                                ),
                        );

                    for ev in events {
                        let dot_color = ev
                            .color_hex
                            .as_deref()
                            .and_then(parse_hex_color)
                            .unwrap_or(palette.accent);
                        let when = format_event_time_range(ev);
                        let mut meta = format!("{} · {}", ev.calendar_title, ev.account);
                        if let Some(ref loc) = ev.location
                            && !loc.trim().is_empty()
                        {
                            meta.push_str(" · ");
                            meta.push_str(loc.trim());
                        }
                        let uid = ev.uid.clone();
                        let has_note = ev.linked_page.is_some();

                        group = group.child(
                            row()
                                .key(format!("calendar-event-row-{}", ev.uid))
                                .w_full()
                                .min_w(0.0)
                                .px(6.0)
                                .py(6.0)
                                .gap(10.0)
                                .radius(7.0)
                                .hover(palette.surface_hover)
                                .justify_between()
                                .center_y()
                                .child(
                                    row()
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .gap(10.0)
                                        .center_y()
                                        .child(
                                            el().w(96.0).min_w(96.0).clip_x().child(
                                                text(when)
                                                    .font(time_style)
                                                    .color(palette.fg_muted)
                                                    .truncate(),
                                            ),
                                        )
                                        .child(el().w(8.0).h(8.0).radius(4.0).fill(dot_color))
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
                                                        text(meta)
                                                            .font(
                                                                TextStyle::new(11.0, 420.0)
                                                                    .family(Family::Sans),
                                                            )
                                                            .color(palette.fg_subtle)
                                                            .truncate(),
                                                    ),
                                                ),
                                        ),
                                )
                                .child(
                                    el().key(format!("calendar-event-note-{}", ev.uid))
                                        .role("button")
                                        .label(if has_note {
                                            format!("Open event note for {}", ev.title)
                                        } else {
                                            format!("Create event note for {}", ev.title)
                                        })
                                        .px(8.0)
                                        .py(4.0)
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
                    column = column.child(group);
                }
            }
        }
    }

    column = column.child(el().w_full().h(64.0));

    let mut shell = col()
        .key("calendar-shell")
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
            .key("calendar-view")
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

/// Converts an event's `start_at` timestamp to its local calendar date.
pub(crate) fn event_local_date(ev: &CalendarEvent) -> NaiveDate {
    if ev.all_day
        && ev.start_at.len() >= 10
        && let Ok(d) = NaiveDate::parse_from_str(&ev.start_at[..10], "%Y-%m-%d")
    {
        return d;
    }
    DateTime::parse_from_rfc3339(&ev.start_at)
        .map(|dt| dt.with_timezone(&Local).date_naive())
        .unwrap_or_else(|_| Local::now().date_naive())
}

/// Formats an event's time label concisely in local time (`All day` or `9:30 – 10:00`).
pub(crate) fn format_event_time_range(ev: &CalendarEvent) -> String {
    if ev.all_day {
        return "All day".to_owned();
    }
    let start = DateTime::parse_from_rfc3339(&ev.start_at)
        .ok()
        .map(|d| d.with_timezone(&Local).format("%H:%M").to_string());
    let end = DateTime::parse_from_rfc3339(&ev.end_at)
        .ok()
        .map(|d| d.with_timezone(&Local).format("%H:%M").to_string());
    match (start, end) {
        (Some(s), Some(e)) => format!("{s}–{e}"),
        (Some(s), None) => s,
        _ => String::new(),
    }
}

fn day_label(today: NaiveDate, day: NaiveDate) -> String {
    let diff = (day - today).num_days();
    let date_str = day.format("%a, %b %-d").to_string();
    match diff {
        0 => format!("TODAY · {}", date_str.to_uppercase()),
        1 => format!("TOMORROW · {}", date_str.to_uppercase()),
        _ => date_str.to_uppercase(),
    }
}
