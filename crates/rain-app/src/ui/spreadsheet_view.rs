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

    if let Some(panel) = crate::ui::spreadsheet_toolbar::menu_panel(state, palette) {
        shell = shell.child(panel);
    }

    let address = state.spreadsheet.selection_address();
    let reason = state.spreadsheet.formula_reason();
    let mono = TextStyle::new(12.5, 450.0).family(Family::Mono);
    let mono_small = TextStyle::new(11.5, 500.0).family(Family::Mono);
    let address_width = (address.chars().count() as f32 * 7.0 + 24.0).max(70.0);
    let formula_input = text_input(&state.spreadsheet.edit.formula_buffer, mono)
        .key(SHEET_FORMULA_INPUT_KEY)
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
    if let Some(reason) = reason {
        formula_row = formula_row.child(
            el().key("sheet-reason-wrap")
                .shrink()
                .px(10.0)
                .center_y()
                .clip_x()
                .child(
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
                .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                    app.switch_sheet(index);
                    app.focus_sheet_editor(tx);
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
    let input = text_input(&state.spreadsheet.edit.buffer, style)
        .key(SHEET_CELL_EDITOR_KEY)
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
        .fill(fill)
        .border(2.0, palette.accent)
        .clip_soft(0.0);
    if !editing {
        // In Select mode the visible text is the formatted result; a transparent input
        // remains mounted so IME composition and direct typing still start an edit.
        let anchor = state.spreadsheet.selection.anchor;
        let shown = state
            .spreadsheet
            .grid_cell(anchor.row, anchor.col, palette);
        let shown_style = shown.style;
        let mut shown_font = palette.ui_font(12.0, if shown_style.bold { 650.0 } else { 450.0 });
        if shown_style.italic {
            shown_font = shown_font.italic();
        }
        let mut display_row = row()
            .key("sheet-cell-display")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .px(6.0)
            .center_y();
        display_row = match shown_style.align {
            crate::ui::grid::GridAlign::Center => display_row.justify_center(),
            crate::ui::grid::GridAlign::Right => display_row.justify_end(),
            crate::ui::grid::GridAlign::Left => display_row,
        };
        if let Some((glyph, color)) = mark {
            display_row = display_row.child(
                text(glyph)
                    .key("sheet-cell-editor-mark")
                    .font(palette.ui_font(10.0, 700.0))
                    .color(color)
                    .pr(4.0)
                    .shrink(),
            );
        }
        wrapper = wrapper
            .child(
                display_row.child(
                    text(shown.text)
                        .font(shown_font)
                        .color(shown_style.color.unwrap_or(palette.fg))
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
            )
            .child(
                row()
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .px(6.0)
                    .center_y()
                    .child(input),
            );
        return Some(wrapper);
    }
    wrapper = wrapper.center_y().child(input);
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
