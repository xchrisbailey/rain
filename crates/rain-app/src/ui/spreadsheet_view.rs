//! Spreadsheet screen in layout A: title, formula bar, grid, Sheet tabs and selection stats.

use rune::{El, Family, ScrollSpec, TextStyle, Tx, col, el, icon, row, text, text_input};

use crate::app::{RainApp, WindowChrome};
use crate::spreadsheet::{named_fill, named_text};
use crate::spreadsheet_edit::{
    EditMode, EditOrigin, KeptAction, OverlayKind, SHEET_CELL_EDITOR_KEY, SHEET_FORMULA_INPUT_KEY,
};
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
        .child(crate::ui::nav_history_buttons(state, palette))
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
    let has_unsaved = state.spreadsheet.edit.mode != EditMode::Select
        || state.spreadsheet.edit.kept_warning.is_some()
        || state.spreadsheet.path.as_ref().is_some_and(|path| {
            state
                .spreadsheet
                .edit
                .overlays
                .get(path)
                .is_some_and(|sheets| !sheets.is_empty())
                || state.spreadsheet.edit.has_failed_for(path)
                || state
                    .spreadsheet
                    .edit
                    .conflicts
                    .iter()
                    .any(|c| &c.path == path)
        });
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
    } else if state.spreadsheet.edit.in_flight.is_some() || !state.spreadsheet.edit.queue.is_empty()
    {
        "Saving..."
    } else if has_unsaved {
        "Not saved"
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
            row()
                .key("sheet-topbar-right")
                .gap(10.0)
                .center_y()
                .shrink()
                .child(crate::ui::spreadsheet_toolbar::toolbar(state, palette))
                .child(
                    text(status_label)
                        .key("sheet-status")
                        .font(palette.ui_font(12.0, 450.0))
                        .color(palette.fg_subtle)
                        .shrink(),
                ),
        );

    let mut shell = col()
        .key("spreadsheet-shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(palette.bg)
        .on_key_preview(|app: &mut RainApp, ev: &rune::KeyEvent, tx: &mut Tx| {
            app.handle_sheet_key_preview(ev, tx)
        })
        .on_layout_tx(|app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
            let changed = app.spreadsheet.toolbar.shell_rect.is_none_or(|old| {
                old.iter()
                    .zip(rect.iter())
                    .any(|(a, b)| (a - b).abs() > 0.25)
            });
            if changed {
                app.spreadsheet.toolbar.shell_rect = Some(rect);
                tx.live_only();
            }
        })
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

    let address = state.spreadsheet.name_box_address();
    let reason = state.spreadsheet.formula_reason();
    let mono = TextStyle::new(12.5, 450.0).family(Family::Mono);
    let mono_small = TextStyle::new(11.5, 500.0).family(Family::Mono);
    let address_width = (address.chars().count() as f32 * 7.0 + 24.0).max(70.0);
    let formula_highlights = crate::ui::formula_outline::formula_text_highlights(state, palette);
    let mut formula_input = text_input(&state.spreadsheet.edit.formula_buffer, mono)
        .key(SHEET_FORMULA_INPUT_KEY)
        .text_highlights(formula_highlights)
        .label(state.spreadsheet.formula_a11y_label())
        .single_line()
        .w_full()
        .min_w(0.0)
        .px(2.0)
        .color(palette.fg)
        .caret(palette.accent, palette.accent_soft)
        .on_edit(|app: &mut RainApp| &mut app.spreadsheet.edit.formula_buffer)
        .on_input_change(|app: &mut RainApp, _tx| {
            app.handle_sheet_editor_changed_from(EditOrigin::FormulaBar);
        })
        .on_focus_change(|app: &mut RainApp, focused: bool, tx: &mut Tx| {
            app.handle_sheet_editor_focus(focused, EditOrigin::FormulaBar, tx)
        });
    if state.spreadsheet.selected_cell_loading_indicator() {
        formula_input = formula_input.placeholder("Loading...", palette.fg_subtle);
    }
    let (grid_width, _) = state.spreadsheet.grid.viewport_size();
    let narrow = grid_width > 0.0 && grid_width < 900.0;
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
            el().key("sheet-address-wrap")
                .w(address_width)
                .h_full()
                .px(10.0)
                .center_y()
                .child(
                    text(address)
                        .key("sheet-address")
                        .font(mono_small)
                        .color(palette.fg_muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        )
        .child(
            el().key("sheet-formula-sep")
                .w(1.0)
                .h_full()
                .fill(palette.border),
        )
        .child(
            el().key("sheet-formula-input-wrap")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .px(8.0)
                .center_y()
                .clip_x()
                .child(formula_input),
        );
    let reason_color = if state
        .spreadsheet
        .selected_cell()
        .is_some_and(|cell| cell.error.is_some())
    {
        palette.danger
    } else {
        palette.fg_muted
    };
    if let Some(reason) = reason.as_ref()
        && !narrow
    {
        formula_row = formula_row.child(
            el().key("sheet-reason-wrap")
                .shrink()
                .px(10.0)
                .center_y()
                .clip_x()
                .child(
                    text(reason.clone())
                        .key("sheet-formula-reason")
                        .font(palette.ui_font(12.0, 500.0))
                        .color(reason_color)
                        .truncate()
                        .shrink()
                        .min_w(0.0)
                        .help(reason.clone()),
                ),
        );
    }
    let reason_row = if narrow {
        reason.map(|reason| {
            el().key("sheet-formula-reason-row")
                .w_full()
                .px(10.0)
                .py(4.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .radius(6.0)
                .child(
                    text(reason.clone())
                        .key("sheet-formula-reason")
                        .w_full()
                        .font(palette.ui_font(12.0, 500.0))
                        .color(reason_color)
                        .wrap()
                        .help(reason),
                )
        })
    } else {
        None
    };
    let mut formula_area = col()
        .key("sheet-formula-area")
        .w_full()
        .px(16.0)
        .pb(10.0)
        .pt(2.0)
        .child(formula_row);
    if let Some(row) = reason_row {
        formula_area = formula_area.child(row);
    }
    shell = shell.child(formula_area);

    let active_path = state.spreadsheet.path.clone();
    if let Some(notice) = state.spreadsheet.edit.notice.clone() {
        shell = shell.child(
            row()
                .key("sheet-edit-notice")
                .w_full()
                .px(16.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(notice)
                        .key("sheet-edit-notice-text")
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(warning) = state.spreadsheet.edit.kept_warning.clone()
        && active_path.as_ref() == Some(&warning.path)
        && state.spreadsheet.active_sheet_name() == Some(warning.sheet.as_str())
    {
        let action_label = match warning.action {
            KeptAction::Clear { .. } => "Clear anyway",
            KeptAction::Edit | KeptAction::Replace { .. } => "Edit anyway",
        };
        shell = shell.child(
            row()
                .key("sheet-kept-warning")
                .w_full()
                .px(16.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(format!("{} — {}.", warning.title, warning.detail))
                        .key("sheet-kept-warning-text")
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    el().key("sheet-kept-confirm")
                        .role("button")
                        .label(action_label)
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.accent_soft)
                        .border(1.0, palette.accent)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.confirm_sheet_kept_warning(tx);
                        })
                        .child(
                            text(action_label)
                                .font(palette.ui_font(12.0, 550.0))
                                .color(palette.accent),
                        ),
                )
                .child(
                    el().key("sheet-kept-cancel")
                        .role("button")
                        .label("Cancel")
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.cancel_sheet_kept_warning(tx);
                        })
                        .child(
                            text("Cancel")
                                .font(palette.ui_font(12.0, 500.0))
                                .color(palette.fg_muted),
                        ),
                ),
        );
    }
    if let Some(active_path) = active_path.as_ref()
        && let Some(failure) = state.spreadsheet.edit.failure_message_for(active_path)
    {
        shell = shell.child(
            row()
                .key("sheet-save-failure")
                .w_full()
                .px(16.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(
                    text(format!("{failure}. Your text is kept."))
                        .key("sheet-save-failure-text")
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    el().key("sheet-save-retry")
                        .role("button")
                        .label("Try again")
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.surface)
                        .border(1.0, palette.accent)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.retry_failed_sheet_save(tx);
                        })
                        .child(
                            text("Try again")
                                .font(palette.ui_font(12.0, 550.0))
                                .color(palette.accent),
                        ),
                )
                .child(
                    el().key("sheet-save-discard")
                        .role("button")
                        .label("Discard")
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.discard_failed_sheet_save(tx);
                        })
                        .child(
                            text("Discard")
                                .font(palette.ui_font(12.0, 550.0))
                                .color(palette.fg_muted),
                        ),
                ),
        );
    }
    let conflicts: Vec<(u64, String, String, String, bool)> = state
        .spreadsheet
        .active_conflicts()
        .into_iter()
        .map(|conflict| {
            (
                conflict.id,
                format!("{}!{}", conflict.sheet, conflict.cell.to_a1()),
                conflict.raw.clone(),
                state.spreadsheet.conflict_newer_text(conflict),
                conflict.deleted,
            )
        })
        .collect();
    for (id, address, typed, newer, deleted) in conflicts {
        let message = if deleted {
            format!(
                "{address} was deleted elsewhere. Your text: \"{typed}\" is kept and not saved."
            )
        } else {
            format!(
                "{address} changed elsewhere. Your text: \"{typed}\" — newer value: \"{newer}\"."
            )
        };
        shell = shell.child(
            row()
                .key(format!("sheet-conflict-{id}"))
                .w_full()
                .px(16.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .fill(palette.warning_soft)
                .border(1.0, palette.warning)
                .child(
                    text(message)
                        .key(format!("sheet-conflict-text-{id}"))
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    el().key(format!("sheet-conflict-keep-{id}"))
                        .role("button")
                        .label("Keep mine")
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.surface)
                        .border(1.0, palette.accent)
                        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                            app.resolve_sheet_conflict_keep(id, tx);
                        })
                        .child(
                            text("Keep mine")
                                .font(palette.ui_font(12.0, 550.0))
                                .color(palette.accent),
                        ),
                )
                .child(
                    el().key(format!("sheet-conflict-theirs-{id}"))
                        .role("button")
                        .label("Use theirs")
                        .px(9.0)
                        .py(4.0)
                        .radius(6.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                            app.resolve_sheet_conflict_theirs(id, tx);
                        })
                        .child(
                            text("Use theirs")
                                .font(palette.ui_font(12.0, 500.0))
                                .color(palette.fg_muted),
                        ),
                ),
        );
    }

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
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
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

    if let Some(banner) = crate::ui::sheet_chrome::rename_error_banner(state, palette) {
        shell = shell.child(banner);
    }
    if let Some(banner) = crate::ui::sheet_chrome::result_refusal_banner(state, palette) {
        shell = shell.child(banner);
    }
    if let Some(banner) = crate::ui::sheet_tools::hidden_warning(state, palette) {
        shell = shell.child(banner);
    }
    if let Some(banner) = crate::ui::update_banner::view(state, palette) {
        shell = shell.child(banner);
    }
    if let Some(panel) = crate::ui::sheet_charts::charts_panel(state, palette) {
        shell = shell.child(panel);
    }

    let grid = state.build_spreadsheet_grid(palette);
    shell = shell.child(
        el().key("sheet-grid-wrap")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(palette.surface)
            .border(1.0, palette.border)
            .on_layout_tx(|app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
                let changed = app.spreadsheet.chrome.grid_rect.is_none_or(|old| {
                    old.iter()
                        .zip(rect.iter())
                        .any(|(a, b)| (a - b).abs() > 0.25)
                });
                if changed {
                    app.spreadsheet.chrome.grid_rect = Some(rect);
                    tx.live_only();
                }
            })
            .child(grid),
    );

    let tabs = crate::ui::sheet_chrome::tabs_strip(state, palette);

    let filter_active = state.spreadsheet.has_active_filter();
    let shown_note = if filter_active { " (shown)" } else { "" };
    let sum_text = match &state.spreadsheet.stats {
        Some(stats) => format!("Sum{shown_note} {}", format_stat_number(stats.sum)),
        None => format!("Sum{shown_note} —"),
    };
    let average_text = match state
        .spreadsheet
        .stats
        .as_ref()
        .and_then(|stats| stats.average)
    {
        Some(average) => format!("Average{shown_note} {}", format_stat_number(average)),
        None => format!("Average{shown_note} —"),
    };
    let count_text = match &state.spreadsheet.stats {
        Some(stats) => format!("Count{shown_note} {}", stats.count),
        None => format!("Count{shown_note} —"),
    };
    let stat_style = palette.ui_font(12.0, 450.0).features("'tnum' 1");
    let stats_row = row()
        .key("sheet-stats")
        .label(format!("{sum_text}, {average_text}, {count_text}"))
        .gap(8.0)
        .shrink()
        .min_w(0.0)
        .center_y()
        .child(
            text(sum_text)
                .key("sheet-stat-sum")
                .font(stat_style)
                .color(palette.fg_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(average_text)
                .key("sheet-stat-average")
                .font(stat_style)
                .color(palette.fg_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(count_text)
                .key("sheet-stat-count")
                .font(stat_style)
                .color(palette.fg_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    let filter_controls = if let Some((status, _)) = crate::ui::sheet_tools::filter_status(state) {
        Some(
            row()
                .key("sheet-filter-controls")
                .gap(6.0)
                .shrink()
                .center_y()
                .child(
                    text(status)
                        .key(crate::sheet_filter::FILTER_STATUS_KEY)
                        .font(palette.ui_font(11.5, 600.0))
                        .color(palette.accent),
                )
                .child(
                    el().key(crate::sheet_filter::FILTER_CLEAR_ALL_KEY)
                        .role("button")
                        .label("Clear all filters")
                        .press_on_return()
                        .focusable(true)
                        .px(7.0)
                        .py(2.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.clear_filter_all();
                        })
                        .child(
                            text("Clear")
                                .font(palette.ui_font(11.5, 550.0))
                                .color(palette.accent),
                        ),
                ),
        )
    } else {
        None
    };

    let mut footer = row()
        .key("sheet-footer")
        .w_full()
        .min_h(38.0)
        .px(12.0)
        .py(6.0)
        .gap(10.0)
        .fill(palette.sidebar_bg)
        .border(1.0, palette.border)
        .center_y()
        .child(tabs)
        .child(crate::ui::sheet_charts::toolbar_button(state, palette));
    if let Some(controls) = filter_controls {
        footer = footer.child(controls);
    }
    footer = footer.child(stats_row);
    shell = shell.child(footer);
    if let Some(backdrop) = crate::ui::sheet_charts::popover_backdrop(state, palette) {
        shell = shell.child(backdrop);
    }
    if let Some(panel) = crate::ui::sheet_charts::insert_popover(state, palette) {
        shell = shell.child(panel);
    }
    if let Some(panel) = crate::ui::spreadsheet_toolbar::menu_panel(state, palette) {
        shell = shell
            .child(
                el().key("sheet-toolbar-backdrop")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.spreadsheet.toolbar.menu = None;
                    }),
            )
            .child(panel);
    }
    if let Some(panel) = crate::ui::sheet_chrome::menu_panel(state, palette) {
        shell = shell
            .child(
                el().key("sheet-menu-backdrop")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .on_press(|app: &mut RainApp, tx: &mut Tx| {
                        app.close_sheet_menu(tx);
                    }),
            )
            .child(panel);
    }
    if state.spreadsheet.condfmt.open {
        shell = shell.child(
            el().key("sheet-condfmt-backdrop")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.close_condfmt_panel(tx);
                }),
        );
        if let Some(panel) = crate::ui::sheet_chrome::condfmt_panel(state, palette) {
            shell = shell.child(panel);
        }
    }
    for backdrop in crate::ui::sheet_tools::sort_filter_backdrops(state, palette) {
        shell = shell.child(backdrop);
    }
    if let Some(panel) = crate::ui::sheet_tools::sort_dialog(state, palette) {
        shell = shell.child(panel);
    }
    if let Some(panel) = crate::ui::sheet_tools::filter_panel(state, palette) {
        shell = shell.child(panel);
    }

    shell
}

/// Builds copy/fill outlines and the fill handle.
pub(crate) fn build_grid_overlays(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let mut overlay = el()
        .key("sheet-grid-overlays")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full();
    let active_path = state.spreadsheet.path.clone();
    let active_sheet = state.spreadsheet.active_sheet_name().map(str::to_owned);
    if let Some(active) = &state.spreadsheet.clipboard.active
        && active_path.as_ref() == Some(&active.path)
        && active_sheet.as_deref() == Some(active.sheet.as_str())
    {
        let (x, y, w, h) = state.spreadsheet.grid_range_rect(active.range);
        overlay = overlay.child(
            el().key("sheet-copy-outline")
                .role("presentation")
                .label(if active.cut {
                    format!("Cut range {}", active.range)
                } else {
                    format!("Copied range {}", active.range)
                })
                .absolute(x - 1.0, y - 1.0)
                .w(w + 2.0)
                .h(h + 2.0)
                .border(1.5, palette.accent)
                .border_dash(4.0, 3.0),
        );
    }
    if let Some(preview) = &state.spreadsheet.clipboard.fill_preview
        && active_path.as_ref() == Some(&preview.path)
        && active_sheet.as_deref() == Some(preview.sheet.as_str())
    {
        let (x, y, w, h) = state.spreadsheet.grid_range_rect(preview.target);
        overlay = overlay.child(
            el().key("sheet-fill-preview")
                .role("presentation")
                .label(format!("Fill preview {}", preview.target))
                .absolute(x - 1.0, y - 1.0)
                .w(w + 2.0)
                .h(h + 2.0)
                .border(1.5, palette.accent)
                .border_dash(3.0, 2.0),
        );
        if !preview.label.is_empty() {
            let _ = (x, y, w, h);
            let (vp_w, vp_h) = state.spreadsheet.grid.viewport_size();
            let label_x = (x + w + 6.0).min((vp_w - 80.0).max(0.0)).max(0.0);
            let label_y = (y + h - 22.0).clamp(0.0, (vp_h - 28.0).max(0.0));
            overlay = overlay.child(
                el().key("sheet-fill-label")
                    .role("status")
                    .label(format!("Last value {}", preview.label))
                    .absolute(label_x, label_y)
                    .px(6.0)
                    .py(2.0)
                    .radius(5.0)
                    .fill(palette.surface)
                    .border(1.0, palette.accent)
                    .child(
                        text(preview.label.clone())
                            .key("sheet-fill-label-text")
                            .font(palette.ui_font(11.0, 600.0))
                            .color(palette.fg),
                    ),
            );
        }
    }
    if state.spreadsheet.edit.mode == EditMode::Select && state.sheet_can_edit() {
        let (_, bottom, _, right) = state.spreadsheet.selection.bounds(
            crate::spreadsheet::MAX_ROWS_USIZE,
            crate::spreadsheet::MAX_COLS_USIZE,
        );
        let cell = rain_core::CellRef::new(bottom as u32 + 1, right as u32 + 1);
        let (gx, gy, gw, gh) = state.spreadsheet.grid_cell_rect(cell);
        let (vp_w, vp_h) = state.spreadsheet.grid.viewport_size();
        let handle_left = gx + gw - 3.5;
        let handle_top = gy + gh - 3.5;
        if handle_left >= 0.0 && handle_top >= 0.0 && handle_left <= vp_w && handle_top <= vp_h {
            overlay = overlay.child(
                el().key("sheet-fill-handle")
                    .role("button")
                    .label("Fill handle")
                    .absolute(handle_left, handle_top)
                    .w(7.0)
                    .h(7.0)
                    .fill(palette.accent)
                    .border(1.0, palette.surface)
                    .on_drag(move |app: &mut RainApp, d: &mut rune::Drag, tx: &mut Tx| {
                        app.handle_fill_handle_drag(d, handle_left, handle_top, tx);
                    }),
            );
        }
    }
    if let Some(outline) = crate::ui::sheet_tools::sort_outline(state, palette) {
        overlay = overlay.child(outline);
    }
    Some(overlay)
}

/// Builds the inline cell editor overlay positioned over the active cell.
pub(crate) fn build_cell_editor(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let rect = state.spreadsheet.editor_rect()?;
    let cell_ref = state
        .spreadsheet
        .edit
        .edit_cell
        .unwrap_or_else(|| state.spreadsheet.selected_cell_ref());
    let resolved = state.spreadsheet.prepared_formats.resolve(cell_ref);
    let fill = resolved
        .fill
        .map(|c| named_fill(palette, c))
        .unwrap_or(palette.surface);
    let text_color = resolved
        .text
        .map(|c| named_text(palette, c))
        .unwrap_or(palette.fg);
    let normalized = crate::spreadsheet_edit::normalize_cell_text(
        &state.spreadsheet.edit.buffer.text,
        &state.spreadsheet.sheet_region,
    );
    let right_for_value = matches!(resolved.align, rain_core::Alignment::Auto)
        && matches!(
            rain_core::parse_typed_cell(&normalized),
            Some(rain_core::CellValue::Number(_) | rain_core::CellValue::Date(_))
        );
    let alignment = match resolved.align {
        rain_core::Alignment::Left => rune::Align::Start,
        rain_core::Alignment::Center => rune::Align::Center,
        rain_core::Alignment::Right => rune::Align::End,
        rain_core::Alignment::Auto if right_for_value => rune::Align::End,
        rain_core::Alignment::Auto => rune::Align::Start,
    };
    let mut style = palette.ui_font(12.0, if resolved.bold { 650.0 } else { 450.0 });
    if resolved.italic {
        style = style.italic();
    }
    let label = state.spreadsheet.editor_a11y_label();
    let description = state
        .spreadsheet
        .path
        .as_ref()
        .and_then(|path| {
            let sheet = state.spreadsheet.active_sheet_name()?;
            state.spreadsheet.edit.overlay(path, sheet, cell_ref)
        })
        .map(|overlay| match overlay.kind {
            OverlayKind::Unsaved => "not saved yet",
            OverlayKind::Conflict => "changed by someone else",
        })
        .unwrap_or("");
    let editing = state.spreadsheet.edit.mode != EditMode::Select;
    let input_color = if editing {
        text_color
    } else {
        rune::Color::TRANSPARENT
    };
    let input_caret = if editing {
        palette.accent
    } else {
        rune::Color::TRANSPARENT
    };
    let input_selection = if editing {
        palette.accent_soft
    } else {
        rune::Color::TRANSPARENT
    };
    let cell_highlights = crate::ui::formula_outline::formula_text_highlights(state, palette);
    let input = text_input(&state.spreadsheet.edit.buffer, style)
        .key(SHEET_CELL_EDITOR_KEY)
        .text_highlights(cell_highlights)
        .label(label)
        .description(description)
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .px(6.0)
        .align(alignment)
        .color(input_color)
        .caret(input_caret, input_selection)
        .on_edit(|app: &mut RainApp| &mut app.spreadsheet.edit.buffer)
        .on_input_change(|app: &mut RainApp, _tx| app.handle_sheet_editor_changed())
        .on_focus_change(|app: &mut RainApp, focused: bool, tx: &mut Tx| {
            app.handle_sheet_editor_focus(focused, EditOrigin::Cell, tx)
        });
    let active_overlay = state
        .spreadsheet
        .active_overlay(cell_ref)
        .map(|overlay| overlay.kind);
    let mark = if active_overlay == Some(OverlayKind::Conflict) {
        Some(("!", palette.danger))
    } else if active_overlay == Some(OverlayKind::Unsaved)
        || state.spreadsheet.edit.mode != EditMode::Select
    {
        Some(("•", palette.accent))
    } else {
        None
    };
    let mut wrapper = el()
        .key("sheet-cell-editor-wrap")
        .absolute(rect.x, rect.y)
        .w(rect.width)
        .h(rect.height)
        .clip_soft(0.0);
    if !editing {
        // In Select mode the grid cell already draws the formatted value and selection border.
        // A transparent input stays mounted for IME and direct typing without moving anything.
        wrapper = wrapper.child(
            row()
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .center_y()
                .child(input),
        );
        return Some(wrapper);
    }
    wrapper = wrapper
        .fill(fill)
        .border(2.0, palette.accent)
        .center_y()
        .child(input);
    if state.formula_pick_fits() {
        let cell_width = state
            .spreadsheet
            .column_width(cell_ref.column.saturating_sub(1) as usize)
            .max(1.0);
        wrapper = wrapper.child(
            el().key("sheet-cell-self-pick")
                .absolute(0.0, 0.0)
                .w(cell_width)
                .h_full()
                .fill(rune::Color::TRANSPARENT)
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.handle_self_cell_pick(tx);
                }),
        );
    }
    if let Some((glyph, color)) = mark {
        wrapper = wrapper.child(
            text(glyph)
                .key("sheet-cell-editor-mark")
                .font(palette.ui_font(10.0, 700.0))
                .color(color)
                .pr(4.0)
                .shrink(),
        );
    }
    Some(wrapper)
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
