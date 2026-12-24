//! Confirmation shown when Spreadsheet edits cannot be saved before closing or quitting.

use rune::{El, Family, Key, KeyEvent, TextStyle, Tx, col, el, icon, row, text};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// What the person was trying to do when saving failed or could not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuitConfirmAction {
    Close,
    Quit,
    Switch {
        url: String,
        token: String,
        device_id: Option<String>,
    },
}

impl QuitConfirmAction {
    fn title(&self) -> &'static str {
        match self {
            Self::Close => "Close without saving Spreadsheet edits?",
            Self::Quit => "Quit without saving Spreadsheet edits?",
            Self::Switch { .. } => "Switch servers without saving Spreadsheet edits?",
        }
    }

    fn discard_label(&self) -> &'static str {
        match self {
            Self::Close => "Close without saving",
            Self::Quit => "Quit without saving",
            Self::Switch { .. } => "Switch without saving",
        }
    }

    fn stay_label(&self) -> &'static str {
        match self {
            Self::Switch { .. } => "Stay",
            Self::Close | Self::Quit => "Cancel",
        }
    }
}

/// Unsaved edits named in a quit confirmation.
#[derive(Clone, Debug)]
pub struct QuitConfirmState {
    pub action: QuitConfirmAction,
    pub items: Vec<String>,
    pub reason: Option<String>,
}

/// Modal shown while a close, quit or server switch waits for saving.
pub fn saving_view(message: &str, palette: &ThemePalette) -> El {
    let title_style = TextStyle::new(14.0, 600.0).family(Family::Sans);
    let body_style = TextStyle::new(12.5, 450.0).family(Family::Sans);
    let dialog = palette
        .style_modal(
            col()
                .key("saving-modal")
                .role("dialog")
                .label("Saving changes".to_owned())
                .w(380.0)
                .padding(16.0)
                .gap(10.0),
        )
        .modal_tx(true, |app: &mut RainApp, tx: &mut Tx| {
            app.cancel_pending_leave(tx);
        })
        .child(
            text("Saving changes")
                .font(title_style)
                .color(palette.fg),
        )
        .child(
            text(message.to_owned())
                .key("saving-modal-text")
                .font(body_style)
                .color(palette.fg_muted)
                .w_full()
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .justify_end()
                .child(
                    el().key("saving-modal-cancel")
                        .role("button")
                        .label("Cancel")
                        .px(12.0)
                        .py(7.0)
                        .radius(7.0)
                        .fill(palette.accent_soft)
                        .border(1.0, palette.accent)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.cancel_pending_leave(tx);
                        })
                        .child(text("Cancel").font(body_style).color(palette.accent)),
                ),
        );
    el().key("saving-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

impl QuitConfirmState {
    #[must_use]
    pub fn items_text(&self) -> String {
        if self.items.is_empty() {
            return "- Spreadsheet edits".to_owned();
        }
        self.items
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Renders the quit-without-saving confirmation with Cancel as the default action.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.quit_confirm.as_ref() else {
        return el();
    };
    let title_style = TextStyle::new(15.0, 650.0).family(Family::Sans);
    let body_style = TextStyle::new(13.0, 450.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);
    let items = modal.items_text();
    let title = modal.action.title();
    let discard_label = modal.action.discard_label();
    let stay_label = modal.action.stay_label();

    let dialog = palette
        .style_modal(
            col()
                .key("quit-modal")
                .role("dialog")
                .label("Unsaved Spreadsheet edits".to_owned())
                .w(440.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, tx: &mut Tx| {
            app.cancel_quit_confirm(tx);
        })
        .on_key(
            |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| match ev.key {
                Key::Escape | Key::Enter => {
                    app.cancel_quit_confirm(tx);
                    true
                }
                _ => false,
            },
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::SHEET, 16.0).color(palette.warning))
                        .child(
                            text(title)
                                .font(title_style)
                                .color(palette.fg),
                        ),
                )
                .child(
                    el().key("quit-modal-close")
                        .role("button")
                        .label("Cancel")
                        .w(24.0)
                        .h(24.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.cancel_quit_confirm(tx);
                        })
                        .child(text("×").font(title_style).color(palette.fg_subtle)),
                ),
        )
        .child(
            text(format!(
                "{}These Spreadsheet edits are not saved yet:\n{items}",
                modal
                    .reason
                    .as_deref()
                    .map(|reason| format!("{reason}\n"))
                    .unwrap_or_default(),
            ))
            .key("quit-modal-items")
            .font(body_style)
            .color(palette.fg_muted)
            .w_full()
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .pt(4.0)
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(
                    el().key("quit-modal-cancel")
                        .role("button")
                        .label("Cancel")
                        .px(12.0)
                        .py(7.0)
                        .radius(7.0)
                        .fill(palette.accent_soft)
                        .border(1.0, palette.accent)
                        .hover(palette.surface_hover)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.cancel_quit_confirm(tx);
                        })
                        .child(text(stay_label).font(small_style).color(palette.accent)),
                )
                .child(
                    el().key("quit-modal-discard")
                        .role("button")
                        .label(discard_label)
                        .px(12.0)
                        .py(7.0)
                        .radius(7.0)
                        .fill(palette.danger)
                        .hover(palette.danger_soft)
                        .on_press(|app: &mut RainApp, tx: &mut Tx| {
                            app.confirm_quit_without_saving(tx);
                        })
                        .child(
                            text(discard_label)
                                .font(small_style)
                                .color(palette.cta_fg),
                        ),
                ),
        );

    el().key("quit-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
