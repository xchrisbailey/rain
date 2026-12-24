//! Import report, refusal message and export completion dialogs.

use rain_core::ImportFormat;
use rune::{El, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, icon, row, text, text_input};

use crate::app::RainApp;
use crate::sheet_files::{
    ExportDoneModal, FileMessageModal, FileModal, ImportModalState, import_summary_line,
    kept_groups, notice_groups, rename_group, result_groups,
};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

use std::collections::BTreeSet;

/// Renders whichever file-transfer dialog is open.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.file_transfer.modal.as_ref() else {
        return el();
    };
    match modal {
        FileModal::Import(import) => view_import(state, import, palette),
        FileModal::Message(message) => view_message(state, message, palette),
        FileModal::ExportDone(done) => view_export_done(state, done, palette),
    }
}

fn handle_dialog_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => {
            app.cancel_file_modal();
            true
        }
        Key::Enter => match app.file_transfer.modal.as_ref() {
            Some(FileModal::Import(modal)) if modal.report_ready() && !modal.saving => {
                app.confirm_import();
                true
            }
            Some(FileModal::Import(modal)) if modal.saving => true,
            Some(FileModal::Message(_)) | Some(FileModal::ExportDone(_)) => {
                app.close_file_modal();
                true
            }
            _ => false,
        },
        _ => false,
    }
}

fn progress_bar(palette: &ThemePalette, key: &str) -> El {
    row()
        .key(key)
        .w_full()
        .h(6.0)
        .radius(3.0)
        .fill(palette.well)
        .clip_soft(3.0)
        .child(el().w(180.0).h(6.0).fill(palette.accent))
}

fn header_row(title: String, palette: &ThemePalette, close_key: &str, close_label: &str) -> El {
    let title_style = palette.ui_font(15.0, 650.0);
    let close_key = close_key.to_owned();
    row()
        .key("import-header")
        .w_full()
        .justify_between()
        .center_y()
        .gap(10.0)
        .child(
            el().grow(1.0)
                .min_w(0.0)
                .clip_x()
                .child(text(title).font(title_style).color(palette.fg).truncate()),
        )
        .child(
            el().key(close_key)
                .role("button")
                .label(close_label)
                .w(24.0)
                .h(24.0)
                .radius(5.0)
                .hover(palette.surface_hover)
                .center()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.cancel_file_modal();
                })
                .child(text("×").font(title_style).color(palette.fg_subtle)),
        )
}

fn view_import(state: &RainApp, modal: &ImportModalState, palette: &ThemePalette) -> El {
    let title = format!("Import {}", modal.source_name);
    let name_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 480.0);
    let label_style = palette.ui_font(10.5, 620.0).tracking(0.6);

    let mut dialog = col()
        .key("import-modal")
        .role("dialog")
        .label(title.clone())
        .focusable(true)
        .w(600.0)
        .max_h(720.0)
        .padding(16.0)
        .gap(10.0);

    // Planning or saving: progress sign, with Cancel while planning.
    if modal.saving || modal.planning || modal.plan.is_none() {
        let saving = modal.saving;
        let label = if saving {
            format!("Saving {}...", modal.name.text.trim())
        } else if modal.plan.is_some() {
            format!(
                "Checking {} with the current CSV choice...",
                modal.source_name
            )
        } else {
            format!("Checking {}...", modal.source_name)
        };
        dialog = dialog
            .child(header_row(title, palette, "import-close", "Cancel import"))
            .child(
                col()
                    .key("import-progress")
                    .w_full()
                    .gap(10.0)
                    .child(
                        text(label)
                            .key("import-progress-label")
                            .font(name_style)
                            .color(palette.fg)
                            .wrap(),
                    )
                    .child(progress_bar(palette, "import-progress-bar"))
                    .child(
                        text("Planning runs in the background, so the window stays responsive. Large workbooks can take a moment.")
                            .font(small_style)
                            .color(palette.fg_muted)
                            .wrap(),
                    ),
            );
        if !saving {
            dialog = dialog.child(
                row()
                    .key("import-footer-planning")
                    .w_full()
                    .justify_end()
                    .child(
                        el().key("import-cancel")
                            .role("button")
                            .label("Cancel")
                            .px(12.0)
                            .py(7.0)
                            .radius(7.0)
                            .fill(palette.well)
                            .border(1.0, palette.border)
                            .hover(palette.surface_hover)
                            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                app.cancel_file_modal();
                            })
                            .child(text("Cancel").font(small_style).color(palette.fg_muted)),
                    ),
            );
        }
    } else {
        // Report stage.
        let Some(plan) = modal.plan.as_ref() else {
            return el();
        };
        let report = &plan.report;
        let destination = state.import_destination();
        let dest_error = destination.as_ref().err().cloned();
        let validation_error = dest_error.clone();
        let shown_error = modal.error.clone().or(validation_error);
        let can_import = dest_error.is_none() && !modal.saving;

        dialog = dialog.child(header_row(title, palette, "import-close", "Cancel import"));

        // One-line summary first: Sheets, cells, formulas.
        dialog = dialog.child(
            text(import_summary_line(plan))
                .key("import-summary")
                .font(palette.ui_font(13.5, 560.0))
                .color(palette.fg)
                .truncate(),
        );

        // Name and Folder can be changed before importing.
        let name_input = text_input(&modal.name, name_style)
            .key("import-name-input")
            .label("Spreadsheet name")
            .single_line()
            .w_full()
            .px(9.0)
            .py(7.0)
            .color(palette.fg)
            .caret(palette.accent, palette.accent_soft)
            .on_edit(|app: &mut RainApp| &mut app.import_modal_mut().name)
            .on_input_change(|app: &mut RainApp, _tx: &mut Tx| {
                let modal = app.import_modal_mut();
                modal.name_auto = false;
                modal.error = None;
            })
            .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                app.confirm_import();
            });
        let folder_label = modal
            .folder
            .as_ref()
            .map(|f| f.as_str().to_owned())
            .unwrap_or_else(|| "Vault Root".to_owned());
        let folder_button = el()
            .key("import-folder-button")
            .role("button")
            .label(format!("Destination folder: {folder_label}"))
            .w(210.0)
            .px(9.0)
            .py(7.0)
            .radius(7.0)
            .fill(palette.surface)
            .border(1.0, palette.border)
            .hover(palette.surface_hover)
            .justify_between()
            .center_y()
            .gap(6.0)
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                let modal = app.import_modal_mut();
                modal.folder_menu_open = !modal.folder_menu_open;
                app.file_transfer.pending_focus = Some("import-folder-button".to_owned());
            })
            .child(
                el().grow(1.0).min_w(0.0).clip_x().child(
                    text(folder_label)
                        .font(name_style)
                        .color(palette.fg)
                        .truncate(),
                ),
            )
            .child(icon(&icons::CHEVRON_DOWN, 11.0).color(palette.fg_muted));

        dialog = dialog.child(
            row()
                .key("import-fields")
                .w_full()
                .gap(10.0)
                .child(
                    col()
                        .key("import-name-field")
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(text("NAME").font(label_style).color(palette.fg_subtle))
                        .child(name_input),
                )
                .child(
                    col()
                        .key("import-folder-field")
                        .w(210.0)
                        .gap(4.0)
                        .child(text("FOLDER").font(label_style).color(palette.fg_subtle))
                        .child(folder_button),
                ),
        );

        if modal.folder_menu_open {
            let mut list = col()
                .key("import-folder-menu")
                .role("listbox")
                .label("Destination folder")
                .w_full()
                .max_h(118.0)
                .padding(4.0)
                .gap(2.0)
                .radius(7.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .scroll(ScrollSpec::default());
            let root_selected = modal.folder.is_none();
            list = list.child(
                row()
                    .key("import-folder-option-root")
                    .role("option")
                    .label("Destination folder: Vault Root")
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(5.0)
                    .gap(6.0)
                    .center_y()
                    .fill(if root_selected {
                        palette.surface_active
                    } else {
                        rune::Color::TRANSPARENT
                    })
                    .hover(palette.surface_hover)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.set_import_folder(None);
                    })
                    .child(icon(&icons::FOLDER, 12.0).color(palette.fg_muted))
                    .child(text("Vault Root").font(name_style).color(palette.fg)),
            );
            for folder in &state.folders {
                let selected = modal.folder.as_ref() == Some(&folder.path);
                let path = folder.path.clone();
                let label = format!("Destination folder: {}", folder.path);
                list = list.child(
                    row()
                        .key(format!("import-folder-option-{}", folder.path))
                        .role("option")
                        .label(label)
                        .w_full()
                        .min_w(0.0)
                        .pl(8.0 + (folder.path.depth() as f32) * 12.0)
                        .pr(8.0)
                        .py(5.0)
                        .radius(5.0)
                        .gap(6.0)
                        .center_y()
                        .fill(if selected {
                            palette.surface_active
                        } else {
                            rune::Color::TRANSPARENT
                        })
                        .hover(palette.surface_hover)
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.set_import_folder(Some(path.clone()));
                        })
                        .child(icon(&icons::FOLDER, 12.0).color(palette.fg_muted))
                        .child(
                            el().grow(1.0).min_w(0.0).clip_x().child(
                                text(folder.path.as_str())
                                    .font(name_style)
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                        ),
                );
            }
            dialog = dialog.child(list);
        }

        if let Some(error) = shown_error {
            dialog = dialog.child(
                el().key("import-error-wrap")
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .radius(6.0)
                    .fill(palette.danger_soft)
                    .border(1.0, palette.danger)
                    .child(
                        text(error)
                            .key("import-error")
                            .font(small_style)
                            .color(palette.fg)
                            .w_full()
                            .wrap(),
                    ),
            );
        } else if let Ok(path) = destination.as_ref() {
            dialog = dialog.child(
                text(format!("Saves as {}", path.as_str()))
                    .key("import-destination")
                    .font(palette.ui_font(11.0, 450.0))
                    .color(palette.fg_subtle)
                    .truncate(),
            );
        }

        // CSV choice: keep every cell as text and update the report.
        if report.format == ImportFormat::Csv {
            let checked = modal.csv_all_text;
            dialog = dialog.child(
                row()
                    .key("import-csv-all-text")
                    .role("checkbox")
                    .label("Keep everything as text")
                    .w_full()
                    .gap(8.0)
                    .py(3.0)
                    .center_y()
                    .hover(palette.surface_hover)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.toggle_import_csv_all_text();
                    })
                    .child(
                        el().w(18.0)
                            .h(18.0)
                            .radius(palette.checkbox_radius)
                            .fill(if checked {
                                palette.checkbox_checked_bg
                            } else {
                                palette.surface
                            })
                            .border(
                                1.0,
                                if checked {
                                    palette.checkbox_checked_bg
                                } else {
                                    palette.border_strong
                                },
                            )
                            .center()
                            .child(
                                text(if checked { "✓" } else { "" })
                                    .font(TextStyle::new(11.0, 700.0).family(rune::Family::Sans))
                                    .color(rune::Color::WHITE),
                            ),
                    )
                    .child(
                        text(
                            "Keep everything as text (no CSV amounts, dates or booleans converted)",
                        )
                        .font(small_style)
                        .color(palette.fg)
                        .wrap(),
                    ),
            );
        }

        // Report groups in a scrollable body.
        let mut body = col()
            .key("import-report-scroll")
            .w_full()
            .min_h(0.0)
            .max_h(360.0)
            .gap(3.0)
            .pr(4.0)
            .scroll(ScrollSpec::default());

        let nothing_lost = report.changed.is_empty()
            && report.dropped.is_empty()
            && report.unknown.is_empty()
            && report.kept_values.is_empty()
            && report.result_differences.is_empty()
            && report.sheet_renames.is_empty()
            && report.notes.is_empty();
        if nothing_lost {
            body = body.child(
                text("Nothing was changed or dropped.")
                    .key("import-nothing")
                    .font(small_style)
                    .color(palette.fg_muted)
                    .wrap(),
            );
        }

        let expanded = &modal.expanded;
        let section_header = |label: String, key: &str| {
            text(label)
                .key(key)
                .font(palette.ui_font(11.0, 640.0))
                .color(palette.fg_muted)
                .w_full()
                .pt(4.0)
        };

        if !report.kept_values.is_empty() {
            body = body.child(section_header(
                format!("Kept Values ({})", report.kept_values.len()),
                "import-section-kept",
            ));
            for group in kept_groups(report) {
                body = body.child(group_row(palette, "kept", &group, expanded));
            }
        }
        if !report.result_differences.is_empty() {
            body = body.child(section_header(
                format!("Different results ({})", report.result_differences.len()),
                "import-section-results",
            ));
            for group in result_groups(report) {
                body = body.child(group_row(palette, "results", &group, expanded));
            }
        }
        if let Some(group) = rename_group(report) {
            body = body.child(section_header(
                format!("Renamed Sheets ({})", report.sheet_renames.len()),
                "import-section-renames",
            ));
            body = body.child(group_row(palette, "renames", &group, expanded));
        }
        if !report.changed.is_empty() {
            body = body.child(section_header(
                format!("Changed ({})", report.changed.len()),
                "import-section-changed",
            ));
            for group in notice_groups(&report.changed, "changed") {
                body = body.child(group_row(palette, "changed", &group, expanded));
            }
        }
        if !report.dropped.is_empty() {
            body = body.child(section_header(
                format!("Dropped ({})", report.dropped.len()),
                "import-section-dropped",
            ));
            for group in notice_groups(&report.dropped, "dropped") {
                body = body.child(group_row(palette, "dropped", &group, expanded));
            }
        }
        if !report.unknown.is_empty() {
            body = body.child(section_header(
                format!("Unknown ({})", report.unknown.len()),
                "import-section-unknown",
            ));
            for group in notice_groups(&report.unknown, "unknown") {
                body = body.child(group_row(palette, "unknown", &group, expanded));
            }
        }
        if !report.notes.is_empty() {
            body = body.child(section_header("Notes".to_owned(), "import-section-notes"));
            let total_notes = report.notes.len();
            for (index, note) in report.notes.iter().take(100).enumerate() {
                body = body.child(
                    text(note.clone())
                        .key(format!("import-note-{index}"))
                        .font(palette.ui_font(11.0, 450.0))
                        .color(palette.fg_muted)
                        .w_full()
                        .wrap(),
                );
            }
            if total_notes > 100 {
                body = body.child(
                    text(format!("… and {} more notes", total_notes - 100))
                        .font(small_style)
                        .color(palette.fg_subtle)
                        .wrap(),
                );
            }
        }
        dialog = dialog.child(body);

        // Import / Cancel footer. Enter imports, Escape cancels.
        let button_label = if modal.error.is_some() {
            "Try Again"
        } else {
            "Import"
        };
        let import_btn = el()
            .key("import-confirm")
            .role("button")
            .label(button_label)
            .disabled(!can_import)
            .px(14.0)
            .py(7.0)
            .radius(7.0)
            .fill(if can_import {
                palette.accent
            } else {
                palette.border
            })
            .hover(if can_import {
                palette.accent_soft
            } else {
                palette.border
            })
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.confirm_import();
            })
            .child(text(button_label).font(small_style).color(if can_import {
                palette.cta_fg
            } else {
                palette.fg_subtle
            }));
        dialog = dialog.child(
            row()
                .key("import-footer")
                .w_full()
                .pt(2.0)
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(
                    el().key("import-cancel")
                        .role("button")
                        .label("Cancel")
                        .px(12.0)
                        .py(7.0)
                        .radius(7.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.cancel_file_modal();
                        })
                        .child(text("Cancel").font(small_style).color(palette.fg_muted)),
                )
                .child(import_btn),
        );
    }

    palette
        .style_modal(dialog)
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.cancel_file_modal();
        })
        .on_key(handle_dialog_key)
        .into_backdrop(palette, "import-backdrop")
}

fn group_row(
    palette: &ThemePalette,
    _section: &str,
    group: &crate::sheet_files::ReportGroup,
    expanded: &BTreeSet<String>,
) -> El {
    let is_open = expanded.contains(&group.key);
    let key = group.key.clone();
    let marker = if is_open { "▾" } else { "▸" };
    let mut col_node = col().w_full().gap(1.0).child(
        row()
            .key(format!("import-group-{}", group.key))
            .role("button")
            .label(group.line.clone())
            .w_full()
            .min_w(0.0)
            .px(6.0)
            .py(3.0)
            .gap(6.0)
            .radius(5.0)
            .hover(palette.surface_hover)
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.toggle_import_group(key.clone());
            })
            .child(
                text(marker)
                    .font(palette.ui_font(11.0, 500.0))
                    .color(palette.fg_subtle)
                    .shrink(),
            )
            .child(
                el().grow(1.0).min_w(0.0).child(
                    text(group.line.clone())
                        .font(palette.ui_font(11.5, 480.0))
                        .color(palette.fg)
                        .wrap(),
                ),
            ),
    );
    if is_open {
        for (index, detail) in group.details.iter().enumerate() {
            col_node = col_node.child(
                text(detail.clone())
                    .key(format!("import-detail-{}-{index}", group.key))
                    .font(palette.ui_font(11.0, 430.0))
                    .color(palette.fg_muted)
                    .w_full()
                    .pl(22.0)
                    .pr(4.0)
                    .py(1.5)
                    .wrap(),
            );
        }
        if group.total > group.details.len() {
            col_node = col_node.child(
                text(format!("… and {} more", group.total - group.details.len()))
                    .font(palette.ui_font(11.0, 430.0))
                    .color(palette.fg_subtle)
                    .pl(22.0)
                    .wrap(),
            );
        }
    }
    col_node
}

trait BackdropExt {
    fn into_backdrop(self, palette: &ThemePalette, key: &str) -> El;
}

impl BackdropExt for El {
    fn into_backdrop(self, palette: &ThemePalette, key: &str) -> El {
        el().key(key)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .fill(palette.modal_backdrop)
            .child(self)
    }
}

struct MessageDialogSpec<'a> {
    key: &'a str,
    title: String,
    reason: String,
    advice: String,
    extra: Option<El>,
    buttons: El,
    width: f32,
}

fn simple_message_dialog(palette: &ThemePalette, spec: MessageDialogSpec<'_>) -> El {
    let MessageDialogSpec {
        key,
        title,
        reason,
        advice,
        extra,
        buttons,
        width,
    } = spec;
    let title_style = palette.ui_font(15.0, 650.0);
    let body_style = palette.ui_font(12.5, 450.0);
    let small_style = palette.ui_font(11.5, 450.0);
    let dialog = palette
        .style_modal(
            col()
                .key(key)
                .role("dialog")
                .label(title.clone())
                .focusable(true)
                .w(width)
                .padding(16.0)
                .gap(10.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::SLIDERS, 16.0).color(palette.warning))
                        .child(text(title).font(title_style).color(palette.fg)),
                )
                .child(
                    el().w_full()
                        .px(10.0)
                        .py(8.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .child(
                            text(reason)
                                .key(format!("{key}-reason"))
                                .font(body_style)
                                .color(palette.fg)
                                .w_full()
                                .wrap(),
                        ),
                )
                .child(
                    text(advice)
                        .key(format!("{key}-advice"))
                        .font(small_style)
                        .color(palette.fg_muted)
                        .w_full()
                        .wrap(),
                )
                .child(extra.unwrap_or_else(el))
                .child(buttons),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_file_modal();
        })
        .on_key(handle_dialog_key);
    dialog.into_backdrop(palette, &format!("{key}-backdrop"))
}

fn view_message(state: &RainApp, message: &FileMessageModal, palette: &ThemePalette) -> El {
    let _ = state;
    let small_style = palette.ui_font(11.5, 480.0);
    let can_choose = message.can_choose_file;
    let buttons = row().w_full().justify_end().gap(8.0).center_y().child(
        el().key("file-message-close")
            .role("button")
            .label("Close")
            .px(12.0)
            .py(7.0)
            .radius(7.0)
            .fill(palette.well)
            .border(1.0, palette.border)
            .hover(palette.surface_hover)
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.close_file_modal();
            })
            .child(text("Close").font(small_style).color(palette.fg_muted)),
    );
    let buttons = if can_choose {
        buttons.child(
            el().key("file-message-choose")
                .role("button")
                .label("Choose Another File...")
                .px(12.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.accent)
                .hover(palette.accent_soft)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.close_file_modal();
                    app.request_import();
                })
                .child(
                    text("Choose Another File...")
                        .font(small_style)
                        .color(palette.cta_fg),
                ),
        )
    } else {
        buttons
    };
    simple_message_dialog(
        palette,
        MessageDialogSpec {
            key: "file-message",
            title: message.title.clone(),
            reason: message.reason.clone(),
            advice: message.advice.clone(),
            extra: None,
            buttons,
            width: 460.0,
        },
    )
}

fn view_export_done(_state: &RainApp, done: &ExportDoneModal, palette: &ThemePalette) -> El {
    let small_style = palette.ui_font(11.5, 480.0);
    let mut extra = col().key("export-done-details").w_full().gap(4.0);
    for (index, line) in done.lines.iter().enumerate() {
        extra = extra.child(
            text(line.clone())
                .key(format!("export-notice-{index}"))
                .font(small_style)
                .color(palette.fg_muted)
                .w_full()
                .wrap(),
        );
    }
    let dest = done.dest.clone();
    let buttons = row()
        .w_full()
        .justify_end()
        .gap(8.0)
        .center_y()
        .child(
            el().key("export-show-in-finder")
                .role("button")
                .label("Show in Finder")
                .px(12.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.reveal_path_in_finder(&dest);
                })
                .child(
                    text("Show in Finder")
                        .font(small_style)
                        .color(palette.fg_muted),
                ),
        )
        .child(
            el().key("export-done")
                .role("button")
                .label("Done")
                .px(14.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.accent)
                .hover(palette.accent_soft)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.close_file_modal();
                })
                .child(text("Done").font(small_style).color(palette.cta_fg)),
        );
    let dialog = palette
        .style_modal(
            col()
                .key("export-done-modal")
                .role("dialog")
                .label("Export complete")
                .focusable(true)
                .w(480.0)
                .padding(16.0)
                .gap(10.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::CHECK_SQUARE, 16.0).color(palette.success))
                        .child(
                            text("Export complete")
                                .font(palette.ui_font(15.0, 650.0))
                                .color(palette.fg),
                        ),
                )
                .child(
                    text(done.summary.clone())
                        .key("export-done-summary")
                        .font(palette.ui_font(12.5, 500.0))
                        .color(palette.fg)
                        .wrap(),
                )
                .child(extra)
                .child(buttons),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_file_modal();
        })
        .on_key(handle_dialog_key);
    dialog.into_backdrop(palette, "export-done-backdrop")
}
