//! Calendar Settings modal for Apple EventKit permission, sync, events folder,
//! and per-calendar visibility toggles grouped by account (`iCloud`, `Gmail`, etc.).

use std::collections::BTreeMap;

use chrono::{DateTime, Local};
use rain_core::{CalendarPermission, CalendarSource};
use rune::{
    Color, El, Family, Key, ScrollSpec, TextStyle, Tx, col, el, icon, row, text, text_input,
};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::{ThemePalette, parse_hex_color};

/// Renders the Calendar Settings modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let heading_style = TextStyle::new(16.0, 650.0).family(Family::Sans);
    let section_style = TextStyle::new(10.5, 620.0)
        .family(Family::Sans)
        .tracking(0.8);
    let body_style = TextStyle::new(13.0, 460.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);

    let (perm_label, perm_color, perm_bg) = match state.calendar.status.permission {
        CalendarPermission::Authorized => ("Connected", palette.success, palette.well),
        CalendarPermission::NotDetermined => {
            ("Not connected", palette.warning, palette.warning_soft)
        }
        CalendarPermission::Denied => ("Access denied", palette.danger, palette.danger_soft),
        CalendarPermission::Restricted => ("Restricted", palette.danger, palette.danger_soft),
        CalendarPermission::Unavailable => ("Unavailable", palette.fg_subtle, palette.well),
        CalendarPermission::Unknown => ("Checking...", palette.fg_subtle, palette.well),
    };

    let sync_note = state
        .calendar
        .status
        .last_synced_at
        .as_deref()
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|dt| {
            format!(
                "Last synced {}",
                dt.with_timezone(&Local).format("%-I:%M %p")
            )
        })
        .unwrap_or_else(|| "Not synced yet".to_owned());

    let mut actions = row().gap(8.0).center_y();
    match state.calendar.status.permission {
        CalendarPermission::NotDetermined | CalendarPermission::Unknown => {
            actions = actions.child(
                el().key("calendar-modal-connect-btn")
                    .role("button")
                    .label("Connect Apple Calendar")
                    .px(11.0)
                    .py(6.0)
                    .radius(7.0)
                    .fill(palette.cta_bg)
                    .hover(palette.cta_bg_hover)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.request_calendar_access();
                    })
                    .child(
                        text("Connect Apple Calendar")
                            .font(small_style)
                            .color(palette.cta_fg),
                    ),
            );
        }
        CalendarPermission::Denied | CalendarPermission::Restricted => {
            actions = actions
                .child(
                    el().key("calendar-modal-os-settings-btn")
                        .role("button")
                        .label("Open System Settings")
                        .px(11.0)
                        .py(6.0)
                        .radius(7.0)
                        .fill(palette.cta_bg)
                        .hover(palette.cta_bg_hover)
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
                    el().key("calendar-modal-recheck-btn")
                        .role("button")
                        .label("Recheck calendar permission")
                        .px(10.0)
                        .py(6.0)
                        .radius(7.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.refresh_calendar();
                        })
                        .child(text("Recheck").font(small_style).color(palette.fg)),
                );
        }
        CalendarPermission::Authorized => {
            actions = actions.child(
                row()
                    .key("calendar-modal-sync-btn")
                    .role("button")
                    .label("Sync calendars now")
                    .px(10.0)
                    .py(6.0)
                    .gap(5.0)
                    .radius(7.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .center_y()
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.sync_calendar();
                    })
                    .child(icon(&icons::REFRESH, 12.0).color(palette.fg_muted))
                    .child(
                        text(if state.calendar.syncing {
                            "Syncing..."
                        } else {
                            "Sync Now"
                        })
                        .font(small_style)
                        .color(palette.fg),
                    ),
            );
        }
        CalendarPermission::Unavailable => {}
    }

    let status_card = col()
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(7.0)
                        .center_y()
                        .child(
                            el().px(7.0)
                                .py(2.0)
                                .radius(5.0)
                                .fill(perm_bg)
                                .border(1.0, palette.border)
                                .child(text(perm_label).font(small_style).color(perm_color)),
                        )
                        .child(text(sync_note).font(small_style).color(palette.fg_subtle)),
                )
                .child(
                    text("Apple EventKit")
                        .font(TextStyle::new(11.0, 450.0).family(Family::Mono))
                        .color(palette.fg_subtle),
                ),
        )
        .child(actions);

    let folder_row = col()
        .w_full()
        .gap(5.0)
        .child(
            text("EVENTS FOLDER")
                .font(section_style)
                .color(palette.fg_subtle),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text_input(&state.calendar.events_folder_edit, body_style)
                        .key("calendar-events-folder-input")
                        .label("Events folder")
                        .grow(1.0)
                        .min_w(0.0)
                        .px(9.0)
                        .py(6.5)
                        .radius(7.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .color(palette.fg)
                        .placeholder("Events (blank for vault root)", palette.fg_subtle)
                        .caret(palette.accent, palette.sel)
                        .single_line()
                        .on_edit(|app: &mut RainApp| &mut app.calendar.events_folder_edit)
                        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                            app.save_events_folder();
                        }),
                )
                .child(
                    el().key("calendar-events-folder-save")
                        .role("button")
                        .label("Save events folder")
                        .px(11.0)
                        .py(6.5)
                        .radius(7.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.save_events_folder();
                        })
                        .child(text("Save").font(small_style).color(palette.fg)),
                ),
        );

    // Group calendars by Apple account (`iCloud`, `Gmail`, etc.)
    let mut grouped: BTreeMap<&str, Vec<&CalendarSource>> = BTreeMap::new();
    for src in &state.calendar.sources {
        grouped.entry(src.account.as_str()).or_default().push(src);
    }

    let mut list = col()
        .key("calendar-sources-list")
        .w_full()
        .max_h(260.0)
        .gap(8.0)
        .scroll(ScrollSpec::default());

    if grouped.is_empty() {
        list = list.child(
            el().w_full().py(14.0).center().child(
                text("No calendars loaded yet.")
                    .font(body_style)
                    .color(palette.fg_subtle),
            ),
        );
    } else {
        for (account, cals) in grouped {
            let mut group = col().w_full().gap(4.0).child(
                text(account.to_uppercase())
                    .font(section_style)
                    .color(palette.fg_subtle),
            );
            for cal in cals {
                let cal_id = cal.id.clone();
                let dot_color = cal
                    .color_hex
                    .as_deref()
                    .and_then(parse_hex_color)
                    .unwrap_or(palette.accent);
                let enabled = cal.enabled;
                group = group.child(
                    row()
                        .key(format!("calendar-toggle-{}", cal.id))
                        .role("checkbox")
                        .label(format!("Toggle calendar {}", cal.title))
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(6.0)
                        .gap(9.0)
                        .radius(7.0)
                        .hover(palette.surface_hover)
                        .justify_between()
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.toggle_calendar_enabled(&cal_id);
                        })
                        .child(
                            row()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(8.0)
                                .center_y()
                                .child(
                                    el().w(16.0)
                                        .h(16.0)
                                        .radius(4.0)
                                        .fill(if enabled { dot_color } else { palette.surface })
                                        .border(
                                            1.0,
                                            if enabled {
                                                dot_color
                                            } else {
                                                palette.border_strong
                                            },
                                        )
                                        .center()
                                        .child(
                                            text(if enabled { "✓" } else { "" })
                                                .font(
                                                    TextStyle::new(10.0, 700.0)
                                                        .family(Family::Sans),
                                                )
                                                .color(Color::WHITE),
                                        ),
                                )
                                .child(
                                    el().grow(1.0).min_w(0.0).clip_x().child(
                                        text(&cal.title)
                                            .font(body_style)
                                            .color(if enabled {
                                                palette.fg
                                            } else {
                                                palette.fg_subtle
                                            })
                                            .truncate(),
                                    ),
                                ),
                        )
                        .child(
                            text(if cal.read_only { "Read-only" } else { "" })
                                .font(TextStyle::new(10.5, 450.0).family(Family::Sans))
                                .color(palette.fg_subtle),
                        ),
                );
            }
            list = list.child(group);
        }
    }

    let dialog = col()
        .key("calendar-modal")
        .role("dialog")
        .label("Calendar Settings")
        .w(500.0)
        .max_h(600.0)
        .padding(18.0)
        .gap(14.0)
        .radius(12.0)
        .fill(palette.surface)
        .border(1.0, palette.border_strong)
        .shadow(8.0, 28.0, Color::BLACK.alpha(0.24))
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.calendar.modal_open = false;
        })
        .on_key(|app: &mut RainApp, ev, _tx: &mut Tx| {
            if ev.key == Key::Escape {
                app.calendar.modal_open = false;
                true
            } else {
                false
            }
        })
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::CALENDAR, 16.0).color(palette.accent))
                        .child(text("Calendars").font(heading_style).color(palette.fg)),
                )
                .child(
                    el().key("calendar-modal-close")
                        .role("button")
                        .label("Close Calendar Settings")
                        .px(8.0)
                        .py(3.5)
                        .radius(6.0)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.calendar.modal_open = false;
                        })
                        .child(text("Done").font(small_style).color(palette.fg_muted)),
                ),
        )
        .child(status_card)
        .child(folder_row)
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("VISIBLE CALENDARS")
                        .font(section_style)
                        .color(palette.fg_subtle),
                )
                .child(list),
        );

    el().key("calendar-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.42,
        })
        .child(dialog)
}
