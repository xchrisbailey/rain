//! Quick Capture overlay (`Cmd+Shift+N`, `--capture`, `rain://capture`).

use rain_core::PagePath;
use rune::{
    El, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text, text_input,
};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Where a captured note or todo is appended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureDestination {
    #[default]
    Today,
    Inbox,
    CustomPage,
}

/// Editable state for the Quick Capture modal.
#[derive(Clone, Debug)]
pub struct CaptureModalState {
    pub text_input: TextEdit,
    pub is_todo: bool,
    pub destination: CaptureDestination,
    pub custom_path: TextEdit,
    pub tags_input: TextEdit,
    pub saving: bool,
    pub error: Option<String>,
}

impl Default for CaptureModalState {
    fn default() -> Self {
        Self {
            text_input: TextEdit::new(""),
            is_todo: false,
            destination: CaptureDestination::Today,
            custom_path: TextEdit::new(""),
            tags_input: TextEdit::new(""),
            saving: false,
            error: None,
        }
    }
}

impl CaptureModalState {
    /// Builds fresh modal state with an optional prefilled target path.
    #[must_use]
    pub fn with_target(target: Option<&str>) -> Self {
        let mut state = Self::default();
        if let Some(target) = target {
            match target {
                "today" => state.destination = CaptureDestination::Today,
                "inbox" => state.destination = CaptureDestination::Inbox,
                other => {
                    state.destination = CaptureDestination::CustomPage;
                    state.custom_path = TextEdit::new(other);
                }
            }
        }
        state
    }

    /// Validates the custom target path when one is active.
    pub fn target_path(&self) -> Result<Option<PagePath>, String> {
        match self.destination {
            CaptureDestination::Today | CaptureDestination::Inbox => Ok(None),
            CaptureDestination::CustomPage => {
                let raw = self.custom_path.text.trim();
                if raw.is_empty() {
                    return Err("Enter a page path or name".to_owned());
                }
                PagePath::normalize_with_extension(raw)
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
        }
    }
}

fn submit(app: &mut RainApp) {
    app.submit_capture_modal();
}

fn handle_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Escape => {
            app.close_capture_modal();
            true
        }
        Key::Enter if ev.mods.cmd => {
            submit(app);
            true
        }
        _ => false,
    }
}

/// Renders the Quick Capture modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.capture_modal.as_ref() else {
        return el();
    };

    let heading_style = palette.display_font(17.0, 650.0);
    let section_style = palette.ui_font(10.5, 620.0).tracking(0.8);
    let body_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);

    let mut header = row()
        .key("capture-header")
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .gap(12.0)
        .child(
            row()
                .key("capture-title-row")
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::INBOX, 16.0).color(palette.accent))
                .child(text("Quick Capture").font(heading_style).color(palette.fg)),
        );

    let mode_track = palette
        .style_segmented_track(row().key("capture-mode-track").gap(2.0).shrink())
        .child(
            palette
                .style_segmented_item(
                    el().key("capture-mode-note")
                        .role("button")
                        .label("Note")
                        .px(10.0)
                        .py(4.0)
                        .justify_center(),
                    !modal.is_todo,
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(modal) = app.capture_modal.as_mut() {
                        modal.is_todo = false;
                        modal.error = None;
                    }
                })
                .child(text("Note").font(small_style).color(if modal.is_todo {
                    palette.fg_muted
                } else {
                    palette.fg
                })),
        )
        .child(
            palette
                .style_segmented_item(
                    el().key("capture-mode-todo")
                        .role("button")
                        .label("Todo")
                        .px(10.0)
                        .py(4.0)
                        .justify_center(),
                    modal.is_todo,
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(modal) = app.capture_modal.as_mut() {
                        modal.is_todo = true;
                        modal.error = None;
                    }
                })
                .child(text("Todo").font(small_style).color(if modal.is_todo {
                    palette.fg
                } else {
                    palette.fg_muted
                })),
        );
    header = header.child(mode_track);

    let dest_pill = |key: &'static str,
                     label: &'static str,
                     accessible: &'static str,
                     dest: CaptureDestination| {
        let active = modal.destination == dest;
        palette
            .style_segmented_item(
                el().key(key)
                    .role("button")
                    .label(accessible)
                    .grow(1.0)
                    .min_w(0.0)
                    .px(10.0)
                    .py(5.0)
                    .justify_center(),
                active,
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                if let Some(modal) = app.capture_modal.as_mut() {
                    modal.destination = dest;
                    modal.error = None;
                }
            })
            .child(text(label).font(small_style).color(if active {
                palette.fg
            } else {
                palette.fg_muted
            }))
    };

    let destination = col()
        .key("capture-destination")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            text("DESTINATION")
                .key("capture-destination-label")
                .font(section_style)
                .color(palette.fg_subtle),
        )
        .child(
            palette
                .style_segmented_track(row().key("capture-dest-pills").w_full().gap(2.0))
                .child(dest_pill(
                    "capture-dest-today",
                    "Today",
                    "Capture to Today",
                    CaptureDestination::Today,
                ))
                .child(dest_pill(
                    "capture-dest-inbox",
                    "Inbox",
                    "Capture to Inbox",
                    CaptureDestination::Inbox,
                ))
                .child(dest_pill(
                    "capture-dest-custom",
                    "Page…",
                    "Capture to a page",
                    CaptureDestination::CustomPage,
                )),
        );

    let placeholder = if modal.is_todo {
        "Add a task (one per line)..."
    } else {
        "Write a note in Markdown..."
    };
    let text_field = col()
        .key("capture-text-field")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(
            text(if modal.is_todo { "TODO" } else { "NOTE" })
                .key("capture-text-label")
                .font(section_style)
                .color(palette.fg_subtle),
        )
        .child(
            text_input(&modal.text_input, body_style)
                .key("capture-text-input")
                .label("Quick capture text")
                .w_full()
                .min_w(0.0)
                .min_h(92.0)
                .px(10.0)
                .py(8.0)
                .radius(7.0)
                .fill(palette.well)
                .border(1.0, palette.border_strong)
                .color(palette.fg)
                .placeholder(placeholder, palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .return_inserts_newline(true)
                .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
                    app.capture_modal.as_mut().map(|m| &mut m.text_input)
                }))
                .on_input_change(|app: &mut RainApp, _tx| {
                    if let Some(modal) = app.capture_modal.as_mut() {
                        modal.error = None;
                    }
                })
                .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                    submit(app);
                })
                .on_input_key(handle_key),
        );

    let mut fields = col()
        .key("capture-fields")
        .w_full()
        .min_w(0.0)
        .max_h(330.0)
        .gap(12.0)
        .scroll(ScrollSpec::default())
        .child(text_field);

    if modal.destination == CaptureDestination::CustomPage {
        fields = fields.child(
            col()
                .key("capture-custom-path-wrap")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    text("PAGE PATH")
                        .key("capture-custom-path-label")
                        .font(section_style)
                        .color(palette.fg_subtle),
                )
                .child(
                    text_input(&modal.custom_path, body_style)
                        .key("capture-custom-path")
                        .label("Target page path")
                        .w_full()
                        .min_w(0.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(7.0)
                        .fill(palette.well)
                        .border(1.0, palette.border_strong)
                        .color(palette.fg)
                        .placeholder("e.g. Projects/Ideas.md", palette.fg_subtle)
                        .caret(palette.accent, palette.sel)
                        .single_line()
                        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
                            app.capture_modal.as_mut().map(|m| &mut m.custom_path)
                        }))
                        .on_input_change(|app: &mut RainApp, _tx| {
                            if let Some(modal) = app.capture_modal.as_mut() {
                                modal.error = None;
                            }
                        })
                        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                            submit(app);
                        })
                        .on_input_key(handle_key),
                ),
        );
    }

    fields = fields.child(
        col()
            .key("capture-tags-field")
            .w_full()
            .min_w(0.0)
            .gap(5.0)
            .child(
                text("TAGS")
                    .key("capture-tags-label")
                    .font(section_style)
                    .color(palette.fg_subtle),
            )
            .child(
                text_input(&modal.tags_input, body_style)
                    .key("capture-tags-input")
                    .label("Tags")
                    .w_full()
                    .min_w(0.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(7.0)
                    .fill(palette.well)
                    .border(1.0, palette.border_strong)
                    .color(palette.fg)
                    .placeholder("#work #idea", palette.fg_subtle)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
                        app.capture_modal.as_mut().map(|m| &mut m.tags_input)
                    }))
                    .on_input_change(|app: &mut RainApp, _tx| {
                        if let Some(modal) = app.capture_modal.as_mut() {
                            modal.error = None;
                        }
                    })
                    .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                        submit(app);
                    })
                    .on_input_key(handle_key),
            ),
    );

    let footer = row()
        .key("capture-footer")
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .gap(8.0)
        .child(
            text("⌘↵ to capture")
                .key("capture-hint")
                .font(small_style)
                .color(palette.fg_subtle),
        )
        .child(
            row()
                .key("capture-actions")
                .gap(8.0)
                .center_y()
                .child(
                    palette
                        .style_control(
                            el().key("capture-cancel-btn")
                                .role("button")
                                .label("Cancel")
                                .px(11.0)
                                .py(6.5)
                                .fill(palette.well)
                                .border(1.0, palette.border)
                                .hover(palette.surface_hover),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.close_capture_modal();
                        })
                        .child(text("Cancel").font(small_style).color(palette.fg)),
                )
                .child(
                    palette
                        .style_cta(
                            el().key("capture-submit-btn")
                                .role("button")
                                .label("Capture")
                                .px(13.0)
                                .py(7.0)
                                .disabled(modal.saving),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            submit(app);
                        })
                        .child(
                            text(if modal.saving {
                                "Capturing..."
                            } else {
                                "Capture"
                            })
                            .font(TextStyle::new(12.0, 600.0).family(rune::Family::Sans))
                            .color(palette.cta_fg),
                        ),
                ),
        );

    let mut dialog = palette
        .style_modal(
            col()
                .key("capture-modal")
                .role("dialog")
                .label("Quick Capture")
                .w(520.0)
                .max_h(580.0)
                .padding(18.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_capture_modal();
        })
        .on_key(handle_key)
        .child(header)
        .child(destination)
        .child(fields);

    if let Some(error) = modal.error.as_deref() {
        dialog = dialog.child(
            el().key("capture-error")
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

    dialog = dialog.child(footer);

    el().key("capture-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
