//! Confirmation dialog for deleting a Page, Spreadsheet, or Folder to Trash.

use rain_core::{FolderPath, PagePath, SpreadsheetPath, VaultItemPath};
use rune::{El, Family, Key, KeyEvent, TextStyle, Tx, col, el, icon, row, text};

use crate::app::RainApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// What the delete confirmation will move to Trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteTarget {
    Page(PagePath),
    Spreadsheet(SpreadsheetPath),
    Folder(FolderPath),
}

impl DeleteTarget {
    #[must_use]
    pub fn item(&self) -> Option<VaultItemPath> {
        match self {
            Self::Page(path) => Some(VaultItemPath::Page(path.clone())),
            Self::Spreadsheet(path) => Some(VaultItemPath::Spreadsheet(path.clone())),
            Self::Folder(_) => None,
        }
    }

    #[must_use]
    pub fn path_string(&self) -> String {
        match self {
            Self::Page(path) => path.as_str().to_owned(),
            Self::Spreadsheet(path) => path.as_str().to_owned(),
            Self::Folder(path) => path.as_str().to_owned(),
        }
    }
}

/// State for the Trash confirmation overlay.
#[derive(Clone, Debug)]
pub struct DeleteModalState {
    pub target: DeleteTarget,
    pub error: Option<String>,
    pub in_flight: bool,
}

/// Renders the Delete-to-Trash confirmation dialog.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.delete_modal.as_ref() else {
        return el();
    };
    let title_style = TextStyle::new(15.0, 650.0).family(Family::Sans);
    let body_style = TextStyle::new(13.0, 450.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);

    let (title, icon_glyph, message) = match &modal.target {
        DeleteTarget::Page(path) => (
            "Delete page?".to_owned(),
            &icons::FILE_TEXT,
            format!(
                "\"{}\" will be moved to Trash (.rain/trash). You can restore it from the vault folder.",
                path.file_name()
            ),
        ),
        DeleteTarget::Spreadsheet(path) => (
            "Delete spreadsheet?".to_owned(),
            &icons::SHEET,
            format!(
                "\"{}\" will be moved to Trash (.rain/trash). You can restore it from the vault folder.",
                path.file_name()
            ),
        ),
        DeleteTarget::Folder(path) => {
            let (pages, sheets) = crate::vault_items::folder_counts(state, path.as_str());
            (
                "Delete folder?".to_owned(),
                &icons::FOLDER,
                format!(
                    "Folder \"{}\" holds {} and {}. Deleting it moves them to Trash (.rain/trash).",
                    path.as_str(),
                    count_label(pages, "page", "pages"),
                    count_label(sheets, "spreadsheet", "spreadsheets"),
                ),
            )
        }
    };

    let mut dialog = palette
        .style_modal(
            col()
                .key("delete-modal")
                .role("dialog")
                .label(title.clone())
                .w(400.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.delete_modal = None;
        })
        .on_key(
            |app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx| match ev.key {
                Key::Escape => {
                    app.delete_modal = None;
                    true
                }
                Key::Enter => {
                    app.confirm_delete_modal();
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
                        .child(icon(icon_glyph, 16.0).color(palette.danger))
                        .child(text(title).font(title_style).color(palette.fg)),
                )
                .child(
                    el().key("delete-modal-close")
                        .role("button")
                        .label("Close")
                        .w(24.0)
                        .h(24.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.delete_modal = None;
                        })
                        .child(text("×").font(title_style).color(palette.fg_subtle)),
                ),
        )
        .child(
            text(message)
                .key("delete-modal-message")
                .font(body_style)
                .color(palette.fg_muted)
                .w_full()
                .wrap(),
        );

    if let Some(err) = &modal.error {
        dialog = dialog.child(
            el().key("delete-modal-error")
                .w_full()
                .px(10.0)
                .py(7.0)
                .radius(6.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(
                    text(err.clone())
                        .font(TextStyle::new(12.0, 500.0).family(Family::Sans))
                        .color(palette.fg)
                        .wrap(),
                ),
        );
    }

    dialog = dialog.child(
        row()
            .w_full()
            .pt(4.0)
            .justify_end()
            .gap(8.0)
            .center_y()
            .child(
                el().key("delete-modal-cancel")
                    .role("button")
                    .label("Cancel")
                    .px(12.0)
                    .py(7.0)
                    .radius(7.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.delete_modal = None;
                    })
                    .child(text("Cancel").font(small_style).color(palette.fg_muted)),
            )
            .child(
                el().key("delete-modal-confirm")
                    .role("button")
                    .label("Move to Trash")
                    .px(12.0)
                    .py(7.0)
                    .radius(7.0)
                    .fill(palette.danger)
                    .hover(palette.danger_soft)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.confirm_delete_modal();
                    })
                    .child(
                        text(if modal.in_flight {
                            "Deleting..."
                        } else {
                            "Move to Trash"
                        })
                        .font(small_style)
                        .color(palette.cta_fg),
                    ),
            ),
    );

    el().key("delete-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

fn count_label(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}
