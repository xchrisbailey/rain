//! In-app web clipper modal (`Cmd+Shift+U`) collecting a URL, optional destination, and tags.

use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, icon, row, text, text_input};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Interactive state for the Clip Web Page modal.
#[derive(Clone, Debug)]
pub struct ClipModalState {
    pub url_input: TextEdit,
    pub path_input: TextEdit,
    pub tags_input: TextEdit,
    pub clipping: bool,
    pub error: Option<String>,
}

impl Default for ClipModalState {
    fn default() -> Self {
        Self {
            url_input: TextEdit::new(""),
            path_input: TextEdit::new(""),
            tags_input: TextEdit::new(""),
            clipping: false,
            error: None,
        }
    }
}

impl ClipModalState {
    /// Builds a fresh clip modal state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn handle_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        app.close_clip_modal();
        true
    } else {
        false
    }
}

/// Renders the Clip Web Page modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.clip_modal.as_ref() else {
        return el();
    };
    let title_style = palette.display_font(16.5, 650.0);
    let label_style = palette.ui_font(10.5, 620.0).tracking(0.8);
    let body_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);

    let header = row()
        .key("clip-modal-header")
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .key("clip-modal-title")
                .gap(8.0)
                .center_y()
                .child(icon(&icons::FILE_TEXT, 16.0).color(palette.accent))
                .child(text("Clip Web Page").font(title_style).color(palette.fg)),
        )
        .child(
            el().key("clip-modal-close")
                .role("button")
                .label("Close")
                .px(8.0)
                .py(3.5)
                .radius(6.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.close_clip_modal();
                })
                .child(text("Esc").font(small_style).color(palette.fg_subtle)),
        );

    let url_input = text_input(&modal.url_input, body_style)
        .key("clip-url-input")
        .label("Web page URL")
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border_strong)
        .color(palette.fg)
        .placeholder("https://example.com/article", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
            app.clip_modal.as_mut().map(|m| &mut m.url_input)
        }))
        .on_input_change(|app: &mut RainApp, _tx| {
            if let Some(m) = app.clip_modal.as_mut() {
                m.error = None;
            }
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.submit_clip_modal(None);
        })
        .on_input_key(handle_key);

    let path_input = text_input(&modal.path_input, body_style)
        .key("clip-path-input")
        .label("Destination path")
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .color(palette.fg)
        .placeholder("Clippings/My Note.md (optional)", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
            app.clip_modal.as_mut().map(|m| &mut m.path_input)
        }))
        .on_input_change(|app: &mut RainApp, _tx| {
            if let Some(m) = app.clip_modal.as_mut() {
                m.error = None;
            }
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.submit_clip_modal(None);
        })
        .on_input_key(handle_key);

    let tags_input = text_input(&modal.tags_input, body_style)
        .key("clip-tags-input")
        .label("Tags")
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .color(palette.fg)
        .placeholder("research, reading (optional)", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
            app.clip_modal.as_mut().map(|m| &mut m.tags_input)
        }))
        .on_input_change(|app: &mut RainApp, _tx| {
            if let Some(m) = app.clip_modal.as_mut() {
                m.error = None;
            }
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.submit_clip_modal(None);
        })
        .on_input_key(handle_key);

    let fields = col()
        .key("clip-fields")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(
            col()
                .key("clip-url-field")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    text("WEB PAGE URL")
                        .font(label_style)
                        .color(palette.fg_subtle),
                )
                .child(url_input),
        )
        .child(
            col()
                .key("clip-path-field")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    text("DESTINATION PATH")
                        .font(label_style)
                        .color(palette.fg_subtle),
                )
                .child(path_input),
        )
        .child(
            col()
                .key("clip-tags-field")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(text("TAGS").font(label_style).color(palette.fg_subtle))
                .child(tags_input),
        );

    let cancel_btn = el()
        .key("clip-cancel-btn")
        .role("button")
        .label("Cancel")
        .px(12.0)
        .py(7.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.close_clip_modal();
        })
        .child(text("Cancel").font(small_style).color(palette.fg_muted));

    let submit_label = if modal.clipping {
        "Clipping..."
    } else {
        "Clip Page"
    };
    let submit_btn = palette
        .style_cta(
            el().key("clip-submit-btn")
                .role("button")
                .label("Clip Page")
                .px(14.0)
                .py(7.0)
                .disabled(modal.clipping),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.submit_clip_modal(None);
        })
        .child(text(submit_label).font(small_style).color(palette.cta_fg));

    let footer = row()
        .key("clip-modal-footer")
        .w_full()
        .min_w(0.0)
        .pt(4.0)
        .justify_between()
        .center_y()
        .child(
            text("Clips become plain GFM Pages with source frontmatter.")
                .font(small_style)
                .color(palette.fg_subtle)
                .truncate(),
        )
        .child(
            row()
                .key("clip-modal-actions")
                .gap(8.0)
                .center_y()
                .child(cancel_btn)
                .child(submit_btn),
        );

    let mut dialog = palette
        .style_modal(
            col()
                .key("clip-modal")
                .role("dialog")
                .label("Clip Web Page")
                .w(460.0)
                .max_h(520.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_clip_modal();
        })
        .on_key(handle_key)
        .child(header)
        .child(fields);

    if let Some(ref err) = modal.error {
        dialog = dialog.child(
            el().key("clip-error")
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

    dialog = dialog.child(footer);

    el().key("clip-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
