//! "New Page from Template" modal listing Markdown templates, with an inline
//! starter template action when the templates folder is empty.

use rain_core::{PagePath, TemplateSummary};
use rune::{
    El, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text, text_input,
};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Starter template created from the empty modal state.
pub const STARTER_TEMPLATE_BODY: &str = "# {{title}}\n\n**Date:** {{date}} ({{weekday}})\n**Time:** {{time}}\n\n## Notes\n\n- \n\n## Action Items\n\n- [ ] \n";

/// Interactive state for the New Page from Template modal.
#[derive(Clone, Debug)]
pub struct TemplateModalState {
    pub selected: usize,
    pub dest: TextEdit,
    pub loading: bool,
    pub error: Option<String>,
    pub pending_select: Option<PagePath>,
}

impl TemplateModalState {
    /// Builds modal state defaulting the destination to the first template's suggested name.
    #[must_use]
    pub fn new(templates: &[TemplateSummary]) -> Self {
        let dest = templates
            .first()
            .map(default_template_dest)
            .unwrap_or_default();
        Self {
            selected: 0,
            dest: TextEdit::new(dest),
            loading: true,
            error: None,
            pending_select: None,
        }
    }
}

/// Suggests a clean vault-relative filename for a new page from `template`.
#[must_use]
pub fn default_template_dest(template: &TemplateSummary) -> String {
    let date = chrono::Local::now().format("%Y-%m-%d");
    format!("{} {date}.md", template.name)
}

fn submit(app: &mut RainApp) {
    let Some(modal) = app.template_modal.as_ref() else {
        return;
    };
    let Some(template) = app.templates.get(modal.selected).cloned() else {
        if let Some(modal) = app.template_modal.as_mut() {
            modal.error = Some("Choose a template first".to_owned());
        }
        return;
    };
    let raw = modal.dest.text.trim().to_owned();
    if raw.is_empty() {
        if let Some(modal) = app.template_modal.as_mut() {
            modal.error = Some("Enter a page title or path".to_owned());
        }
        return;
    }
    match PagePath::normalize_with_extension(&raw) {
        Ok(dest) => {
            let title = dest.file_stem().to_owned();
            app.create_page_from_template(dest, template.path, Some(title));
        }
        Err(e) => {
            if let Some(modal) = app.template_modal.as_mut() {
                modal.error = Some(e.to_string());
            }
        }
    }
}

fn handle_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => {
            app.template_modal = None;
            true
        }
        Key::Enter => {
            submit(app);
            true
        }
        _ => false,
    }
}

/// Renders the New Page from Template modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.template_modal.as_ref() else {
        return el();
    };

    let heading_style = palette.display_font(17.0, 650.0);
    let section_style = palette.ui_font(10.5, 620.0).tracking(0.8);
    let body_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);

    let mut dialog_body = col()
        .key("template-modal")
        .role("dialog")
        .label("New Page from Template")
        .w(520.0)
        .max_h(560.0)
        .padding(18.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::FILE_TEXT, 16.0).color(palette.accent))
                        .child(
                            text("New Page from Template")
                                .font(heading_style)
                                .color(palette.fg),
                        ),
                )
                .child(
                    el().key("template-modal-close")
                        .role("button")
                        .label("Close")
                        .px(8.0)
                        .py(4.0)
                        .radius(7.0)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.template_modal = None;
                        })
                        .child(text("Esc").font(small_style).color(palette.fg_subtle)),
                ),
        );

    if state.templates.is_empty() {
        let mut empty = col()
            .key("template-empty-state")
            .w_full()
            .padding(16.0)
            .gap(10.0)
            .radius(8.0)
            .fill(palette.well)
            .border(1.0, palette.border)
            .items_center();

        if modal.loading {
            empty = empty.child(
                text("Loading templates...")
                    .font(small_style)
                    .color(palette.fg_subtle),
            );
        } else {
            empty = empty.child(
                text("No templates yet")
                    .font(TextStyle::new(14.0, 600.0).family(rune::Family::Sans))
                    .color(palette.fg),
            );
        }
        empty = empty.child(
            el().w_full().center().child(
                text(format!(
                    "Templates live as plain Markdown in {}.",
                    if state.template_preferences.folder.is_empty() {
                        "Templates/"
                    } else {
                        state.template_preferences.folder.as_str()
                    }
                ))
                .font(small_style)
                .color(palette.fg_subtle),
            ),
        );
        empty = empty.child(
            palette
                .style_control(
                    el().key("template-create-starter")
                        .role("button")
                        .label("Create Starter Template")
                        .px(11.0)
                        .py(6.5)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.create_starter_template();
                })
                .child(
                    text("Create Starter Template")
                        .font(small_style)
                        .color(palette.fg),
                ),
        );
        dialog_body = dialog_body.child(empty);
    } else {
        dialog_body = dialog_body.child(
            text("CHOOSE A TEMPLATE")
                .font(section_style)
                .color(palette.fg_subtle),
        );
        let mut list = col()
            .key("template-list")
            .role("listbox")
            .w_full()
            .max_h(190.0)
            .gap(2.0)
            .scroll(ScrollSpec::default());
        for (i, template) in state.templates.iter().enumerate() {
            let selected = i == modal.selected;
            list = list.child(
                palette
                    .style_nav_item(
                        row()
                            .key(format!("template-option-{i}"))
                            .role("option")
                            .w_full()
                            .min_w(0.0)
                            .px(10.0)
                            .py(7.0)
                            .gap(9.0)
                            .center_y(),
                        selected,
                    )
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.select_template(i);
                    })
                    .child(icon(&icons::FILE_TEXT, 14.0).color(if selected {
                        palette.accent
                    } else {
                        palette.fg_muted
                    }))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(1.0)
                            .child(
                                el().w_full().clip_x().child(
                                    text(template.name.clone())
                                        .font(
                                            TextStyle::new(
                                                13.0,
                                                if selected { 600.0 } else { 460.0 },
                                            )
                                            .family(rune::Family::Sans),
                                        )
                                        .color(palette.fg)
                                        .truncate(),
                                ),
                            )
                            .child(
                                el().w_full().clip_x().child(
                                    text(template.path.as_str().to_owned())
                                        .font(
                                            TextStyle::new(11.0, 450.0).family(rune::Family::Mono),
                                        )
                                        .color(palette.fg_subtle)
                                        .truncate(),
                                ),
                            ),
                    ),
            );
        }
        dialog_body = dialog_body.child(list);

        dialog_body = dialog_body.child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("PAGE TITLE OR PATH")
                        .font(section_style)
                        .color(palette.fg_subtle),
                )
                .child(
                    text_input(&modal.dest, body_style)
                        .key("template-dest-input")
                        .label("Page title or path")
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .radius(7.0)
                        .fill(palette.well)
                        .border(1.0, palette.border_strong)
                        .color(palette.fg)
                        .placeholder("e.g. Meeting Note 2026-01-01.md", palette.fg_subtle)
                        .caret(palette.accent, palette.sel)
                        .single_line()
                        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
                            app.template_modal.as_mut().map(|m| &mut m.dest)
                        }))
                        .on_input_change(|app: &mut RainApp, _tx| {
                            if let Some(m) = app.template_modal.as_mut() {
                                m.error = None;
                            }
                        })
                        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                            submit(app);
                        })
                        .on_input_key(handle_key),
                ),
        );
    }

    if let Some(error) = modal.error.as_deref() {
        dialog_body = dialog_body.child(
            el().key("template-modal-error")
                .w_full()
                .px(9.0)
                .py(6.0)
                .radius(7.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(text(error).font(small_style).color(palette.danger)),
        );
    }

    let actions = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(
            text("Plain GFM Markdown in your vault")
                .font(small_style)
                .color(palette.fg_subtle)
                .truncate(),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    palette
                        .style_control(
                            el().key("template-modal-cancel")
                                .role("button")
                                .label("Cancel")
                                .px(11.0)
                                .py(6.5)
                                .fill(palette.well)
                                .border(1.0, palette.border)
                                .hover(palette.surface_hover),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.template_modal = None;
                        })
                        .child(text("Cancel").font(small_style).color(palette.fg)),
                )
                .child(
                    palette
                        .style_cta(
                            el().key("template-modal-create")
                                .role("button")
                                .label("Create Page")
                                .px(13.0)
                                .py(7.0),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            submit(app);
                        })
                        .child(
                            text("Create Page")
                                .font(TextStyle::new(12.0, 600.0).family(rune::Family::Sans))
                                .color(palette.cta_fg),
                        ),
                ),
        );
    dialog_body = dialog_body.child(actions);

    let dialog = palette
        .style_modal(dialog_body)
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.template_modal = None;
        })
        .on_key(handle_key);

    el().key("template-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
