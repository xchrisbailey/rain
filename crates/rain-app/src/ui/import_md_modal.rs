//! In-app Obsidian / Markdown folder importer modal.

use rain_core::MarkdownImportConflictPolicy;
use rune::{
    El, FileDialogOptions, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, icon, row, text,
    text_input,
};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Interactive state for the Import Markdown / Obsidian Folder modal.
#[derive(Clone, Debug)]
pub struct ImportMdModalState {
    pub source_input: TextEdit,
    pub dest_folder_input: TextEdit,
    pub on_conflict: MarkdownImportConflictPolicy,
    pub plan: Option<rain_core::MarkdownImportPlan>,
    pub result: Option<rain_core::MarkdownImportResult>,
    pub busy: bool,
    pub error: Option<String>,
}

impl Default for ImportMdModalState {
    fn default() -> Self {
        Self {
            source_input: TextEdit::new(""),
            dest_folder_input: TextEdit::new(""),
            on_conflict: MarkdownImportConflictPolicy::Rename,
            plan: None,
            result: None,
            busy: false,
            error: None,
        }
    }
}

impl ImportMdModalState {
    /// Builds a fresh import modal state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn handle_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        app.close_import_md_modal();
        true
    } else {
        false
    }
}

fn summary_line(key: String, label: String, palette: &ThemePalette, style: rune::TextStyle) -> El {
    el().key(key)
        .w_full()
        .min_w(0.0)
        .clip_x()
        .child(text(label).font(style).color(palette.fg).truncate())
}

/// Renders the Import Markdown / Obsidian Folder modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.import_md_modal.as_ref() else {
        return el();
    };
    let title_style = palette.display_font(16.5, 650.0);
    let label_style = palette.ui_font(10.5, 620.0).tracking(0.8);
    let body_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);

    let header = row()
        .key("import-md-header")
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .key("import-md-title")
                .gap(8.0)
                .center_y()
                .child(icon(&icons::FOLDER_OPEN, 16.0).color(palette.accent))
                .child(
                    text("Import Markdown Folder")
                        .font(title_style)
                        .color(palette.fg),
                ),
        )
        .child(
            el().key("import-md-esc")
                .px(8.0)
                .py(3.5)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(text("Esc").font(small_style).color(palette.fg_subtle)),
        );

    let source_input = text_input(&modal.source_input, body_style)
        .key("import-md-source")
        .label("Source folder path")
        .grow(1.0)
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border_strong)
        .color(palette.fg)
        .placeholder("/path/to/Obsidian Vault", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
            app.import_md_modal
                .as_mut()
                .map(|modal| &mut modal.source_input)
        }))
        .on_input_change(|app: &mut RainApp, _tx| {
            if let Some(modal) = app.import_md_modal.as_mut() {
                modal.error = None;
                modal.plan = None;
                modal.result = None;
            }
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.preview_markdown_import();
        })
        .on_input_key(handle_key);

    let choose_btn = palette
        .style_control(
            el().key("import-md-choose-btn")
                .role("button")
                .label("Choose Folder…")
                .px(10.0)
                .py(7.0)
                .shrink()
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(|_app: &mut RainApp, tx: &mut Tx| {
            tx.open_folder::<RainApp>(
                FileDialogOptions {
                    title: "Choose Markdown Folder".into(),
                    ..FileDialogOptions::default()
                },
                |app, result, _tx| match result {
                    Ok(Some(path)) => {
                        if let Some(modal) = app.import_md_modal.as_mut() {
                            modal
                                .source_input
                                .replace_text(path.to_string_lossy().into_owned());
                            modal.error = None;
                            modal.plan = None;
                            modal.result = None;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if let Some(modal) = app.import_md_modal.as_mut() {
                            modal.error = Some(format!("Folder picker failed: {error}"));
                        }
                    }
                },
            );
        })
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::FOLDER_OPEN, 13.0).color(palette.fg_muted))
                .child(text("Choose Folder…").font(small_style).color(palette.fg)),
        );

    let source_field = col()
        .key("import-md-source-field")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            text("SOURCE FOLDER")
                .font(label_style)
                .color(palette.fg_subtle),
        )
        .child(
            row()
                .key("import-md-source-row")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(source_input)
                .child(choose_btn),
        );

    let dest_input = text_input(&modal.dest_folder_input, body_style)
        .key("import-md-dest")
        .label("Destination folder in vault")
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .color(palette.fg)
        .placeholder("Imported (optional; root when empty)", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
            app.import_md_modal
                .as_mut()
                .map(|modal| &mut modal.dest_folder_input)
        }))
        .on_input_change(|app: &mut RainApp, _tx| {
            if let Some(modal) = app.import_md_modal.as_mut() {
                modal.error = None;
                modal.plan = None;
                modal.result = None;
            }
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.preview_markdown_import();
        })
        .on_input_key(handle_key);

    let dest_field = col()
        .key("import-md-dest-field")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            text("DESTINATION FOLDER IN VAULT")
                .font(label_style)
                .color(palette.fg_subtle),
        )
        .child(dest_input);

    let rename_selected = modal.on_conflict == MarkdownImportConflictPolicy::Rename;
    let skip_selected = !rename_selected;
    let policy_rename = el()
        .key("import-md-policy-rename")
        .role("button")
        .label("Rename conflicts")
        .px(11.0)
        .py(5.5)
        .radius(6.0)
        .fill(if rename_selected {
            palette.accent_soft
        } else {
            palette.well
        })
        .border(
            1.0,
            if rename_selected {
                palette.accent
            } else {
                palette.border
            },
        )
        .hover(palette.surface_hover)
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            if let Some(modal) = app.import_md_modal.as_mut() {
                modal.on_conflict = MarkdownImportConflictPolicy::Rename;
                modal.plan = None;
                modal.result = None;
                modal.error = None;
            }
        })
        .child(text("Rename").font(small_style).color(if rename_selected {
            palette.accent
        } else {
            palette.fg_muted
        }));
    let policy_skip = el()
        .key("import-md-policy-skip")
        .role("button")
        .label("Skip conflicts")
        .px(11.0)
        .py(5.5)
        .radius(6.0)
        .fill(if skip_selected {
            palette.accent_soft
        } else {
            palette.well
        })
        .border(
            1.0,
            if skip_selected {
                palette.accent
            } else {
                palette.border
            },
        )
        .hover(palette.surface_hover)
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            if let Some(modal) = app.import_md_modal.as_mut() {
                modal.on_conflict = MarkdownImportConflictPolicy::Skip;
                modal.plan = None;
                modal.result = None;
                modal.error = None;
            }
        })
        .child(text("Skip").font(small_style).color(if skip_selected {
            palette.accent
        } else {
            palette.fg_muted
        }));

    let policy_field = col()
        .key("import-md-policy-field")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            text("ON CONFLICT")
                .font(label_style)
                .color(palette.fg_subtle),
        )
        .child(
            row()
                .key("import-md-policy-row")
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(policy_rename)
                .child(policy_skip)
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text("Rename adds (2), (3)…; Skip keeps existing Pages.")
                            .font(small_style)
                            .color(palette.fg_subtle)
                            .truncate(),
                    ),
                ),
        );

    let fields = col()
        .key("import-md-fields")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(source_field)
        .child(dest_field)
        .child(policy_field);

    let close_btn = palette
        .style_control(
            el().key("import-md-close-btn")
                .role("button")
                .label("Close")
                .px(11.0)
                .py(7.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.close_import_md_modal();
        })
        .child(text("Close").font(small_style).color(palette.fg_muted));

    let preview_btn = palette
        .style_control(
            el().key("import-md-preview-btn")
                .role("button")
                .label("Preview Import")
                .px(11.0)
                .py(7.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .disabled(modal.busy),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.preview_markdown_import();
        })
        .child(
            text("Preview Import")
                .font(small_style)
                .color(palette.fg_muted),
        );

    let run_btn = palette
        .style_cta(
            el().key("import-md-run-btn")
                .role("button")
                .label("Import Now")
                .px(12.0)
                .py(7.0)
                .disabled(modal.busy),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.run_markdown_import();
        })
        .child(
            text(if modal.busy {
                "Working..."
            } else {
                "Import Now"
            })
            .font(small_style)
            .color(palette.cta_fg),
        );

    let footer = row()
        .key("import-md-footer")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .justify_between()
        .center_y()
        .child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text("Frontmatter, comments and fenced code stay intact.")
                    .font(small_style)
                    .color(palette.fg_subtle)
                    .truncate(),
            ),
        )
        .child(
            row()
                .key("import-md-actions")
                .gap(8.0)
                .center_y()
                .shrink()
                .child(close_btn)
                .child(preview_btn)
                .child(run_btn),
        );

    let mut dialog = palette
        .style_modal(
            col()
                .key("import-md-modal")
                .role("dialog")
                .label("Import Markdown Folder")
                .w(540.0)
                .max_h(620.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_import_md_modal();
        })
        .on_key(handle_key)
        .child(header)
        .child(fields);

    if modal.busy {
        dialog = dialog.child(
            row()
                .key("import-md-busy")
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::CLOCK, 12.0).color(palette.accent))
                .child(
                    text("Working...")
                        .font(small_style)
                        .color(palette.accent)
                        .truncate(),
                ),
        );
    }

    if let Some(ref err) = modal.error {
        dialog = dialog.child(
            el().key("import-md-error")
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(text(err).font(small_style).color(palette.danger).wrap()),
        );
    }

    if let Some(ref plan) = modal.plan {
        let mut summary = col()
            .key("import-md-plan-summary")
            .w_full()
            .min_w(0.0)
            .max_h(180.0)
            .padding(9.0)
            .gap(3.0)
            .radius(8.0)
            .fill(palette.well)
            .border(1.0, palette.border)
            .scroll(ScrollSpec::default())
            .child(
                text("IMPORT PREVIEW")
                    .font(label_style)
                    .color(palette.fg_subtle),
            );
        let stats = [
            format!(
                "Pages: {} ({} skipped, {} renamed)",
                plan.pages.len(),
                plan.skipped_conflicts,
                plan.renamed_conflicts
            ),
            format!("Attachments: {}", plan.attachments.len()),
            format!("Converted embeds: {}", plan.converted_embeds),
            format!(
                "Conflicts: {}",
                plan.skipped_conflicts + plan.renamed_conflicts
            ),
            format!("Warnings: {}", plan.warnings.len()),
        ];
        for (index, line) in stats.into_iter().enumerate() {
            summary = summary.child(summary_line(
                format!("import-md-plan-stat-{index}"),
                line,
                palette,
                small_style,
            ));
        }
        for (index, page) in plan.pages.iter().take(8).enumerate() {
            let line = if page.skipped {
                format!("skip  {} -> {}", page.source_rel, page.dest_path)
            } else {
                format!("import  {} -> {}", page.source_rel, page.dest_path)
            };
            summary = summary.child(summary_line(
                format!("import-md-plan-page-{index}"),
                line,
                palette,
                small_style,
            ));
        }
        if plan.pages.len() > 8 {
            summary = summary.child(summary_line(
                "import-md-plan-pages-more".to_owned(),
                format!("and {} more pages", plan.pages.len() - 8),
                palette,
                small_style,
            ));
        }
        for (index, warning) in plan.warnings.iter().take(4).enumerate() {
            summary = summary.child(summary_line(
                format!("import-md-plan-warning-{index}"),
                format!("Warning: {warning}"),
                palette,
                small_style,
            ));
        }
        dialog = dialog.child(summary);
    }

    if let Some(ref result) = modal.result {
        let mut summary = col()
            .key("import-md-result-summary")
            .w_full()
            .min_w(0.0)
            .max_h(170.0)
            .padding(9.0)
            .gap(3.0)
            .radius(8.0)
            .fill(palette.accent_soft)
            .border(1.0, palette.accent)
            .scroll(ScrollSpec::default())
            .child(
                text("IMPORT COMPLETE")
                    .font(label_style)
                    .color(palette.accent),
            );
        let stats = [
            format!("Imported pages: {}", result.imported_pages.len()),
            format!("Attachments: {}", result.imported_attachments.len()),
            format!("Converted embeds: {}", result.converted_embeds),
            format!(
                "Conflicts: {} renamed, {} skipped",
                result.renamed_conflicts, result.skipped_conflicts
            ),
            format!("Warnings: {}", result.warnings.len()),
        ];
        for (index, line) in stats.into_iter().enumerate() {
            summary = summary.child(summary_line(
                format!("import-md-result-stat-{index}"),
                line,
                palette,
                small_style,
            ));
        }
        for (index, page) in result.imported_pages.iter().take(8).enumerate() {
            summary = summary.child(summary_line(
                format!("import-md-result-page-{index}"),
                format!("imported  {page}"),
                palette,
                small_style,
            ));
        }
        if result.imported_pages.len() > 8 {
            summary = summary.child(summary_line(
                "import-md-result-pages-more".to_owned(),
                format!("and {} more pages", result.imported_pages.len() - 8),
                palette,
                small_style,
            ));
        }
        for (index, warning) in result.warnings.iter().take(4).enumerate() {
            summary = summary.child(summary_line(
                format!("import-md-result-warning-{index}"),
                format!("Warning: {warning}"),
                palette,
                small_style,
            ));
        }
        dialog = dialog.child(summary);
    }

    dialog = dialog.child(footer);

    el().key("import-md-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
