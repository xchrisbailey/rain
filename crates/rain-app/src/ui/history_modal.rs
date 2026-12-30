//! Vault Activity Log and Page History modal with line diffs and one-click restore.

use chrono::{DateTime, Local};
use rain_core::{
    ActivityEntry, ActivitySource, DiffLineKind, PageHistoryDiff, PageSnapshotSummary,
};
use rune::{El, Family, Key, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Tabs of the Activity & Version History modal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryModalTab {
    /// Vault-wide activity feed newest first.
    #[default]
    Activity,
    /// Pre-edit snapshots and diff for the active Page.
    PageHistory,
}

/// State for the Activity & Version History modal.
#[derive(Clone, Debug, Default)]
pub struct HistoryModalState {
    /// Active tab.
    pub active_tab: HistoryModalTab,
    /// Loaded activity rows.
    pub entries: Vec<ActivityEntry>,
    /// Loaded snapshots for the active Page.
    pub snapshots: Vec<PageSnapshotSummary>,
    /// Selected snapshot id in the Page History tab.
    pub selected_snapshot: Option<String>,
    /// Diff for the selected snapshot against the current Page.
    pub diff: Option<PageHistoryDiff>,
    /// Whether activity or history data is in flight.
    pub loading: bool,
    /// Whether a snapshot restore is in flight.
    pub restoring: bool,
    /// Last error shown in the modal.
    pub error: Option<String>,
    /// Last success feedback shown in the modal.
    pub status: Option<String>,
}

impl HistoryModalState {
    /// Creates modal state opening on `tab`.
    #[must_use]
    pub fn new(tab: HistoryModalTab) -> Self {
        Self {
            active_tab: tab,
            loading: true,
            ..Self::default()
        }
    }
}

fn format_timestamp(raw: &str) -> String {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%b %-d · %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| raw.to_owned())
}

fn source_badge(
    source: ActivitySource,
    palette: &ThemePalette,
) -> (&'static str, rune::Color, rune::Color) {
    match source {
        ActivitySource::App => ("App", palette.accent, palette.accent_soft),
        ActivitySource::Mcp => ("MCP", palette.warning, palette.warning_soft),
        ActivitySource::Cli => ("CLI", palette.success, palette.well),
        ActivitySource::Watcher => ("Disk", palette.fg_muted, palette.well),
        ActivitySource::Unknown => ("API", palette.fg_subtle, palette.well),
    }
}

fn badge(
    key: String,
    label: &'static str,
    fg: rune::Color,
    bg: rune::Color,
    palette: &ThemePalette,
    style: TextStyle,
) -> El {
    el().key(key)
        .px(6.0)
        .py(1.5)
        .radius(5.0)
        .fill(bg)
        .border(1.0, palette.border)
        .child(text(label).font(style).color(fg))
}

fn tab_button(
    key: &'static str,
    label: &'static str,
    tab: HistoryModalTab,
    active: bool,
    palette: &ThemePalette,
    small_style: TextStyle,
) -> El {
    palette
        .style_control(
            el().key(key)
                .role("button")
                .label(label)
                .px(11.0)
                .py(5.0)
                .fill(if active {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(
                    1.0,
                    if active {
                        palette.accent
                    } else {
                        palette.border
                    },
                )
                .hover(palette.surface_hover),
        )
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.switch_history_tab(tab);
        })
        .child(text(label).font(small_style).color(if active {
            palette.accent
        } else {
            palette.fg_muted
        }))
}

/// Renders the Activity & Version History modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.history_modal.as_ref() else {
        return el();
    };
    let heading_style = palette.display_font(17.0, 650.0);
    let body_style = palette.ui_font(12.5, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let tiny_style = palette.ui_font(10.5, 450.0);
    let mono_style = TextStyle::new(11.5, 450.0).family(Family::Mono);
    let badge_style = TextStyle::new(10.0, 650.0).family(Family::Sans);

    let header = row()
        .key("history-modal-header")
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::CLOCK, 16.0).color(palette.accent))
                .child(
                    text("Activity & Version History")
                        .font(heading_style)
                        .color(palette.fg)
                        .truncate(),
                ),
        )
        .child(
            el().key("history-modal-close")
                .role("button")
                .label("Close Activity and Version History")
                .px(8.0)
                .py(3.5)
                .radius(6.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.close_history_modal();
                })
                .child(text("Done").font(small_style).color(palette.fg_muted)),
        );

    let tabs = row()
        .key("history-modal-tabs")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(tab_button(
            "history-tab-activity",
            "Vault Activity",
            HistoryModalTab::Activity,
            modal.active_tab == HistoryModalTab::Activity,
            palette,
            small_style,
        ))
        .child(tab_button(
            "history-tab-page",
            "Page History",
            HistoryModalTab::PageHistory,
            modal.active_tab == HistoryModalTab::PageHistory,
            palette,
            small_style,
        ));

    let panel = match modal.active_tab {
        HistoryModalTab::Activity => activity_panel(
            modal,
            palette,
            body_style,
            small_style,
            tiny_style,
            mono_style,
            badge_style,
        ),
        HistoryModalTab::PageHistory => page_history_panel(
            modal,
            palette,
            small_style,
            tiny_style,
            mono_style,
            badge_style,
        ),
    };

    let mut dialog = palette
        .style_modal(
            col()
                .key("history-modal")
                .role("dialog")
                .label("Activity & Version History")
                .w(860.0)
                .max_h(620.0)
                .padding(18.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_history_modal();
        })
        .on_key(|app: &mut RainApp, ev, _tx: &mut Tx| {
            if ev.key == Key::Escape {
                app.close_history_modal();
                true
            } else {
                false
            }
        })
        .child(header)
        .child(tabs);

    if let Some(error) = modal.error.as_deref() {
        dialog = dialog.child(
            el().key("history-modal-error")
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(6.0)
                .radius(7.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(text(error).font(small_style).color(palette.danger).wrap()),
        );
    }
    if let Some(status) = modal.status.as_deref() {
        dialog = dialog.child(
            el().key("history-modal-status")
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(6.0)
                .radius(7.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.accent)
                .child(text(status).font(small_style).color(palette.accent).wrap()),
        );
    }

    dialog = dialog.child(panel);

    el().key("history-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

fn activity_panel(
    modal: &HistoryModalState,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
    tiny_style: TextStyle,
    mono_style: TextStyle,
    badge_style: TextStyle,
) -> El {
    let mut list = col()
        .key("history-activity-list")
        .w_full()
        .min_w(0.0)
        .max_h(410.0)
        .gap(6.0)
        .scroll(ScrollSpec::default());

    if modal.entries.is_empty() {
        list = list.child(
            el().key("history-activity-empty")
                .w_full()
                .py(18.0)
                .center()
                .child(
                    text(if modal.loading {
                        "Loading activity..."
                    } else {
                        "No activity yet."
                    })
                    .font(body_style)
                    .color(palette.fg_subtle),
                ),
        );
    } else {
        for (index, entry) in modal.entries.iter().enumerate() {
            let (label, fg, bg) = source_badge(entry.source, palette);
            let path_target = entry.path.clone();
            let action_label = entry.action.clone();
            list = list.child(
                col()
                    .key(format!("activity-row-{index}"))
                    .role("button")
                    .label(format!("Open {}", entry.path))
                    .w_full()
                    .min_w(0.0)
                    .padding(9.0)
                    .gap(4.0)
                    .radius(7.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_history_target(&path_target);
                    })
                    .child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .gap(8.0)
                            .center_y()
                            .child(badge(
                                format!("activity-source-{index}"),
                                label,
                                fg,
                                bg,
                                palette,
                                badge_style,
                            ))
                            .child(
                                el().grow(1.0).min_w(0.0).clip_x().child(
                                    text(action_label)
                                        .font(small_style)
                                        .color(palette.fg_muted)
                                        .truncate(),
                                ),
                            )
                            .child(
                                text(format_timestamp(&entry.timestamp))
                                    .font(tiny_style)
                                    .color(palette.fg_subtle),
                            ),
                    )
                    .child(
                        el().w_full().min_w(0.0).clip_x().child(
                            text(&entry.path)
                                .font(mono_style)
                                .color(palette.accent)
                                .truncate(),
                        ),
                    )
                    .child(
                        text(&entry.summary)
                            .font(body_style)
                            .color(palette.fg)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
    }

    col()
        .key("history-activity-pane")
        .w_full()
        .min_w(0.0)
        .child(list)
}

fn page_history_panel(
    modal: &HistoryModalState,
    palette: &ThemePalette,
    small_style: TextStyle,
    tiny_style: TextStyle,
    mono_style: TextStyle,
    badge_style: TextStyle,
) -> El {
    let mut left = col()
        .key("history-snapshot-list")
        .w(258.0)
        .min_w(0.0)
        .max_h(410.0)
        .gap(6.0)
        .scroll(ScrollSpec::default());

    if modal.snapshots.is_empty() {
        left = left.child(
            el().key("history-snapshots-empty")
                .w_full()
                .py(18.0)
                .center()
                .child(
                    text(if modal.loading {
                        "Loading history..."
                    } else {
                        "No snapshots yet."
                    })
                    .font(small_style)
                    .color(palette.fg_subtle),
                ),
        );
    } else {
        for (index, snapshot) in modal.snapshots.iter().enumerate() {
            let selected = modal.selected_snapshot.as_deref() == Some(snapshot.id.as_str());
            let (label, fg, bg) = source_badge(snapshot.source, palette);
            let snapshot_id = snapshot.id.clone();
            left = left.child(
                col()
                    .key(format!("history-snap-{index}"))
                    .role("button")
                    .label(format!("View snapshot {}", snapshot.id))
                    .w_full()
                    .min_w(0.0)
                    .padding(8.0)
                    .gap(4.0)
                    .radius(7.0)
                    .fill(if selected {
                        palette.accent_soft
                    } else {
                        palette.surface
                    })
                    .border(
                        1.0,
                        if selected {
                            palette.accent
                        } else {
                            palette.border
                        },
                    )
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.select_history_snapshot(&snapshot_id);
                    })
                    .child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .gap(6.0)
                            .center_y()
                            .child(badge(
                                format!("history-snap-source-{index}"),
                                label,
                                fg,
                                bg,
                                palette,
                                badge_style,
                            ))
                            .child(
                                el().grow(1.0).min_w(0.0).clip_x().child(
                                    text(format_timestamp(&snapshot.timestamp))
                                        .font(tiny_style)
                                        .color(palette.fg_subtle)
                                        .truncate(),
                                ),
                            ),
                    )
                    .child(
                        text(&snapshot.summary)
                            .font(small_style)
                            .color(palette.fg)
                            .w_full()
                            .wrap(),
                    )
                    .child(
                        text(format!("{} bytes", snapshot.bytes))
                            .font(tiny_style)
                            .color(palette.fg_subtle),
                    ),
            );
        }
    }

    let selected_summary = modal
        .selected_snapshot
        .as_ref()
        .and_then(|id| modal.snapshots.iter().find(|snapshot| &snapshot.id == id))
        .map(|snapshot| snapshot.summary.clone());
    let diff_summary = match &modal.diff {
        Some(diff) => format!(
            "+{} added · -{} removed",
            diff.added_lines, diff.removed_lines
        ),
        None => {
            if modal.loading || modal.selected_snapshot.is_some() {
                "Loading diff...".to_owned()
            } else {
                "Select a snapshot to preview changes".to_owned()
            }
        }
    };
    let can_restore = modal.selected_snapshot.is_some() && modal.diff.is_some() && !modal.restoring;
    let restore_label = if modal.restoring {
        "Restoring..."
    } else {
        "Restore Version"
    };

    let header = row()
        .key("history-diff-header")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .justify_between()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    el().w_full().min_w(0.0).clip_x().child(
                        text(selected_summary.unwrap_or_else(|| "Snapshot diff".to_owned()))
                            .font(small_style)
                            .color(palette.fg)
                            .truncate(),
                    ),
                )
                .child(
                    text(diff_summary)
                        .font(tiny_style)
                        .color(palette.fg_subtle)
                        .wrap(),
                ),
        )
        .child(
            palette
                .style_cta(
                    el().key("history-restore-btn")
                        .role("button")
                        .label("Restore Version")
                        .px(11.0)
                        .py(6.0)
                        .disabled(!can_restore),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.restore_history_snapshot();
                })
                .child(text(restore_label).font(small_style).color(palette.cta_fg)),
        );

    let mut diff_view = col()
        .key("history-diff-view")
        .w_full()
        .min_w(0.0)
        .max_h(340.0)
        .gap(1.0)
        .padding(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .scroll(ScrollSpec::default());

    if let Some(diff) = modal.diff.as_ref() {
        if diff.lines.is_empty() {
            diff_view = diff_view.child(
                el().key("history-diff-empty")
                    .w_full()
                    .py(12.0)
                    .center()
                    .child(
                        text("No line changes between this snapshot and the current page.")
                            .font(small_style)
                            .color(palette.fg_subtle)
                            .wrap(),
                    ),
            );
        } else {
            for (index, line) in diff.lines.iter().enumerate() {
                let (prefix, color, fill) = match line.kind {
                    DiffLineKind::Context => (" ", palette.fg_muted, palette.well),
                    DiffLineKind::Added => ("+", palette.success, palette.success.alpha(0.10)),
                    DiffLineKind::Removed => ("-", palette.danger, palette.danger.alpha(0.10)),
                };
                let display = if line.text.is_empty() {
                    " "
                } else {
                    line.text.as_str()
                };
                diff_view = diff_view.child(
                    row()
                        .key(format!("history-diff-line-{index}"))
                        .w_full()
                        .min_w(0.0)
                        .gap(6.0)
                        .items_start()
                        .padding(1.0)
                        .radius(3.0)
                        .fill(fill)
                        .child(
                            el().w(10.0)
                                .child(text(prefix).font(mono_style).color(color)),
                        )
                        .child(
                            el().grow(1.0)
                                .min_w(0.0)
                                .child(text(display).font(mono_style).color(color).wrap()),
                        ),
                );
            }
        }
    } else {
        diff_view = diff_view.child(
            el().key("history-diff-placeholder")
                .w_full()
                .py(12.0)
                .center()
                .child(
                    text(if modal.loading {
                        "Loading diff..."
                    } else {
                        "Select a snapshot to preview changes."
                    })
                    .font(small_style)
                    .color(palette.fg_subtle)
                    .wrap(),
                ),
        );
    }

    let right = col()
        .key("history-diff-pane")
        .grow(1.0)
        .min_w(0.0)
        .max_h(410.0)
        .gap(8.0)
        .child(header)
        .child(diff_view);

    row()
        .key("history-page-pane")
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .items_start()
        .child(left)
        .child(right)
}
