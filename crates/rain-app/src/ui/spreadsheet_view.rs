//! Spreadsheet screen in layout A: title, formula bar, grid, Sheet tabs and selection stats.

use rune::{El, Family, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};

use crate::app::{RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Renders the open Spreadsheet, or a read-only damaged/loading state.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };
    let mut left = row().grow(1.0).min_w(0.0).gap(10.0).center_y();
    if !state.sidebar_open {
        left = left.child(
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
                        .child(
                            text("Sidebar")
                                .font(palette.ui_font(12.0, 500.0))
                                .color(palette.fg_muted),
                        ),
                ),
        );
    }
    left = left
        .child(icon(&icons::SHEET, 16.0).color(palette.fg_muted))
        .child(
            text(state.spreadsheet.title.clone())
                .key("sheet-title")
                .font(palette.ui_font(15.0, 600.0))
                .color(palette.fg)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    let status_label = if state.spreadsheet.damaged_problem.is_some()
        || state
            .spreadsheet
            .overview
            .as_ref()
            .is_some_and(|overview| overview.problem.is_some())
    {
        "Read-only"
    } else if state.spreadsheet.loading_overview {
        "Loading..."
    } else {
        "Saved"
    };
    let topbar = row()
        .key("sheet-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(12.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(left)
        .child(
            text(status_label)
                .key("sheet-status")
                .font(palette.ui_font(12.0, 450.0))
                .color(palette.fg_subtle),
        );

    let mut shell = col()
        .key("spreadsheet-shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(palette.bg)
        .child(topbar);

    let damaged_problem = state.spreadsheet.damaged_problem.clone().or_else(|| {
        state
            .spreadsheet
            .overview
            .as_ref()
            .and_then(|overview| overview.problem.clone())
    });
    if let Some(problem) = damaged_problem {
        let raw = state
            .spreadsheet
            .damaged_text
            .clone()
            .or_else(|| {
                state
                    .spreadsheet
                    .overview
                    .as_ref()
                    .and_then(|overview| overview.text.clone())
            })
            .unwrap_or_default();
        shell = shell.child(damaged_view(palette, &problem.to_string(), &raw));
        return shell;
    }

    if state.spreadsheet.overview.is_none() {
        let message = if let Some(notice) = &state.spreadsheet.missing_notice {
            notice.clone()
        } else if let Some(error) = &state.spreadsheet.open_error {
            error.clone()
        } else {
            "Loading Spreadsheet...".to_owned()
        };
        shell = shell.child(
            el().key("sheet-loading-state")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .child(
                    text(message)
                        .font(palette.ui_font(14.0, 450.0))
                        .color(palette.fg_muted)
                        .wrap(),
                ),
        );
        return shell;
    }

    // Title and formula bar. Editing (#34) replaces the read-only contents text with the
    // inline formula bar field and the grid cell overlay; nothing edits in this ticket.
    let address = state.spreadsheet.selection_address();
    let contents = state.spreadsheet.formula_contents();
    let reason = state.spreadsheet.formula_reason();
    let mono = TextStyle::new(12.5, 450.0).family(Family::Mono);
    let mono_small = TextStyle::new(11.5, 500.0).family(Family::Mono);
    let address_width = (address.chars().count() as f32 * 7.0 + 24.0).max(70.0);
    let mut formula_row = row()
        .key("sheet-formula-bar")
        .w_full()
        .h(32.0)
        .radius(7.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .center_y()
        .clip_soft(0.0)
        .child(
            el().w(address_width).h_full().px(10.0).center_y().child(
                text(address)
                    .key("sheet-address")
                    .font(mono_small)
                    .color(palette.fg_muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            ),
        )
        .child(el().w(1.0).h_full().fill(palette.border))
        .child(
            el().grow(1.0)
                .min_w(0.0)
                .px(10.0)
                .center_y()
                .clip_x()
                .child(
                    text(contents.clone())
                        .key("sheet-formula-contents")
                        .font(mono)
                        .color(palette.fg)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    if let Some(reason) = reason {
        formula_row = formula_row.child(
            el().shrink().px(10.0).center_y().clip_x().child(
                text(reason)
                    .key("sheet-formula-reason")
                    .font(palette.ui_font(12.0, 500.0))
                    .color(
                        if state
                            .spreadsheet
                            .selected_cell()
                            .is_some_and(|cell| cell.error.is_some())
                        {
                            palette.danger
                        } else {
                            palette.fg_muted
                        },
                    )
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            ),
        );
    }
    // Keep the formula bar full width on its own row under the title.
    shell = shell.child(
        el().key("sheet-formula-area")
            .w_full()
            .px(16.0)
            .pb(10.0)
            .pt(2.0)
            .child(formula_row),
    );

    if let Some(notice) = &state.spreadsheet.missing_notice {
        shell = shell.child(
            row()
                .key("sheet-missing-notice")
                .w_full()
                .px(16.0)
                .py(6.0)
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(notice)
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(notice) = &state.spreadsheet.sheet_notice {
        shell = shell.child(
            row()
                .key("sheet-target-notice")
                .w_full()
                .px(16.0)
                .py(6.0)
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(notice.clone())
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(notice) = state.spreadsheet.load_notice() {
        shell = shell.child(
            row()
                .key("sheet-load-notice")
                .w_full()
                .px(16.0)
                .py(6.0)
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(notice)
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(reason) = &state.spreadsheet.calculation_problem {
        shell = shell.child(
            row()
                .key("sheet-calculation-problem")
                .w_full()
                .px(16.0)
                .py(6.0)
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(format!("Not calculated: {reason}"))
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(error) = &state.spreadsheet.open_error {
        shell = shell.child(
            row()
                .key("sheet-open-error")
                .w_full()
                .px(16.0)
                .py(6.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(
                    text(error)
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }

    let grid = state.build_spreadsheet_grid(palette);
    shell = shell.child(
        el().key("sheet-grid-wrap")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(palette.surface)
            .border(1.0, palette.border)
            .child(grid),
    );

    // Sheet tabs and selection statistics
    let mut tabs = row().key("sheet-tabs").gap(2.0).center_y();
    if let Some(overview) = &state.spreadsheet.overview {
        for (index, info) in overview.sheets.iter().enumerate() {
            let active = index == state.spreadsheet.active_sheet;
            let name = info.name.clone();
            let button = palette
                .style_control(
                    el().key(format!("sheet-tab-{index}"))
                        .role("button")
                        .label(name.clone())
                        .a11y_selected(active)
                        .px(10.0)
                        .py(4.0)
                        .fill(if active {
                            palette.accent_soft
                        } else {
                            rune::Color::TRANSPARENT
                        })
                        .hover(palette.surface_hover),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.spreadsheet.set_active_sheet(index);
                })
                .child(
                    text(name)
                        .font(palette.ui_font(12.5, if active { 560.0 } else { 450.0 }))
                        .color(if active {
                            palette.accent
                        } else {
                            palette.fg_muted
                        }),
                );
            tabs = tabs.child(button);
        }
    }

    let sum_text = match &state.spreadsheet.stats {
        Some(stats) => format!("Sum {}", format_stat_number(stats.sum)),
        None => "Sum —".to_owned(),
    };
    let average_text = match state
        .spreadsheet
        .stats
        .as_ref()
        .and_then(|stats| stats.average)
    {
        Some(average) => format!("Average {}", format_stat_number(average)),
        None => "Average —".to_owned(),
    };
    let count_text = match &state.spreadsheet.stats {
        Some(stats) => format!("Count {}", stats.count),
        None => "Count —".to_owned(),
    };
    let stat_style = palette.ui_font(12.0, 450.0).features("'tnum' 1");
    let stats_row = row()
        .key("sheet-stats")
        .label(format!("{sum_text}, {average_text}, {count_text}"))
        .gap(14.0)
        .center_y()
        .child(
            text(sum_text)
                .key("sheet-stat-sum")
                .font(stat_style)
                .color(palette.fg_muted),
        )
        .child(
            text(average_text)
                .key("sheet-stat-average")
                .font(stat_style)
                .color(palette.fg_muted),
        )
        .child(
            text(count_text)
                .key("sheet-stat-count")
                .font(stat_style)
                .color(palette.fg_muted),
        );

    let footer = row()
        .key("sheet-footer")
        .w_full()
        .min_h(38.0)
        .px(12.0)
        .py(6.0)
        .gap(12.0)
        .fill(palette.sidebar_bg)
        .border(1.0, palette.border)
        .justify_between()
        .center_y()
        .child(tabs)
        .child(stats_row);
    shell = shell.child(footer);

    shell
}

fn damaged_view(palette: &ThemePalette, problem: &str, raw: &str) -> El {
    let mono = TextStyle::new(12.0, 450.0).family(Family::Mono);
    col()
        .key("sheet-damaged-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .px(16.0)
        .pb(12.0)
        .pt(2.0)
        .child(
            row()
                .key("sheet-damaged-notice")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(7.0)
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(format!(
                        "This Spreadsheet is read-only because Rain cannot open it safely: {problem}"
                    ))
                    .font(palette.ui_font(12.5, 500.0))
                    .color(palette.fg)
                    .wrap(),
                ),
        )
        .child(
            el().key("sheet-damaged-text")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .fill(palette.surface)
                .border(1.0, palette.border)
                .radius(7.0)
                .child(
                    text(raw.to_owned())
                        .font(mono)
                        .color(palette.fg)
                        .w_full()
                        .px(12.0)
                        .py(10.0)
                        .wrap(),
                ),
        )
}

fn format_stat_number(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_owned();
    }
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if rounded == 0.0 {
        "0".to_owned()
    } else if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        let mut text = format!("{rounded:.6}");
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
        text
    }
}
