//! Trash view (`Cmd+4`) listing deleted Pages and Spreadsheets with restore and permanent delete.

use rain_core::{TrashItem, TrashItemKind};
use rune::{
    El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text,
    text_input,
};

use crate::app::{RainApp, WindowChrome};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// A pending permanent-delete confirmation shown as a modal overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashConfirm {
    /// Permanently delete one Trash item.
    DeleteItem {
        /// Trash item id (plain filename).
        id: String,
        /// Human title shown in the confirmation copy.
        title: String,
    },
    /// Permanently delete every Trash item.
    Empty {
        /// Number of items currently in Trash.
        count: usize,
    },
}

/// Inline conflict notice shown next to a Trash item whose restore destination exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashConflict {
    /// Trash item id that collided.
    pub id: String,
    /// Server error message explaining the collision.
    pub message: String,
}

/// State for the Trash view and confirmation modal.
#[derive(Clone, Debug)]
pub struct TrashViewState {
    /// Deleted Pages and Spreadsheets, newest first.
    pub items: Vec<TrashItem>,
    /// Whether the list has been fetched at least once.
    pub loaded: bool,
    /// Inline filter query.
    pub search: TextEdit,
    /// Restore conflict shown inline for a specific item.
    pub conflict: Option<TrashConflict>,
    /// Pending permanent-delete confirmation, rendered as a modal.
    pub pending_confirm: Option<TrashConfirm>,
    /// Error shown inside the confirmation modal.
    pub confirm_error: Option<String>,
    /// True while a permanent delete request is in flight.
    pub confirm_busy: bool,
    /// General Trash error banner.
    pub error: Option<String>,
    /// Trash item id currently being restored.
    pub busy_id: Option<String>,
}

impl Default for TrashViewState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            loaded: false,
            search: TextEdit::new(""),
            conflict: None,
            pending_confirm: None,
            confirm_error: None,
            confirm_busy: false,
            error: None,
            busy_id: None,
        }
    }
}

/// Renders the Trash view beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let title_style = palette.display_font(24.0, 700.0);
    let body_style = palette.ui_font(13.5, 450.0);
    let bold_style = palette.ui_font(13.0, 600.0);
    let small_style = palette.ui_font(12.0, 500.0);
    let mono_style = TextStyle::new(11.0, 400.0).family(Family::Mono);

    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };
    let mut top_left = row().grow(1.0).min_w(0.0).gap(10.0).center_y();
    if !state.sidebar_open {
        top_left = top_left.child(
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
                        .child(text("Sidebar").font(small_style).color(palette.fg_muted)),
                ),
        );
    }
    top_left = top_left
        .child(crate::ui::nav_history_buttons(state, palette))
        .child(text("Trash").font(mono_style).color(palette.fg_subtle));
    let topbar = row()
        .key("trash-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(12.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(top_left);

    let item_count = state.trash.items.len();
    let empty_trash =
        item_count == 0 || state.trash.pending_confirm.is_some() || state.trash.confirm_busy;
    let empty_label = if item_count == 1 {
        "Empty Trash (1 item)".to_owned()
    } else {
        format!("Empty Trash ({item_count})")
    };
    let empty_btn = palette
        .style_control(
            el().key("trash-empty-btn")
                .role("button")
                .label("Empty Trash")
                .px(11.0)
                .py(6.0)
                .radius(7.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .hover(palette.surface_hover)
                .disabled(empty_trash),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.request_empty_trash_confirm();
        })
        .child(text(empty_label).font(small_style).color(if empty_trash {
            palette.fg_subtle
        } else {
            palette.danger
        }));

    let header = row()
        .key("trash-header")
        .w_full()
        .justify_between()
        .center_y()
        .child(text("Trash").font(title_style).color(palette.fg))
        .child(empty_btn);

    let search_input = palette
        .style_well(
            text_input(&state.trash.search, body_style)
                .key("trash-search-input")
                .label("Filter trash")
                .w_full()
                .px(10.0)
                .py(7.0),
        )
        .color(palette.fg)
        .placeholder("Filter trash by title or path...", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut RainApp| &mut app.trash.search);

    let mut column = col()
        .key("trash-column")
        .w_full()
        .max_w(740.0)
        .gap(12.0)
        .child(header)
        .child(search_input);

    if let Some(err) = &state.trash.error {
        column = column.child(
            el().key("trash-error")
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(6.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(
                    text(err.clone())
                        .font(small_style)
                        .color(palette.fg)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    let query = state.trash.search.text.trim().to_ascii_lowercase();
    let visible: Vec<&TrashItem> = state
        .trash
        .items
        .iter()
        .filter(|item| {
            query.is_empty()
                || item.title.to_ascii_lowercase().contains(&query)
                || item.original_path.to_ascii_lowercase().contains(&query)
                || item.id.to_ascii_lowercase().contains(&query)
                || item.kind.as_str().contains(&query)
        })
        .collect();

    if visible.is_empty() {
        let empty_text = if item_count == 0 {
            "Trash is empty."
        } else {
            "No matching items in Trash."
        };
        column = column.child(
            el().key("trash-empty")
                .w_full()
                .py(28.0)
                .center()
                .child(text(empty_text).font(body_style).color(palette.fg_subtle)),
        );
    } else {
        for item in visible {
            let id = item.id.clone();
            let title = item.title.clone();
            let (kind_icon, kind_label) = match item.kind {
                TrashItemKind::Page => (&icons::FILE_TEXT, "Page"),
                TrashItemKind::Spreadsheet => (&icons::SHEET, "Sheet"),
            };
            let restore_id = id.clone();
            let delete_id = id.clone();
            let delete_title = title.clone();
            let mut card = palette
                .style_card(
                    col()
                        .key(format!("trash-row-{id}"))
                        .w_full()
                        .gap(8.0)
                        .padding(12.0),
                )
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(10.0)
                        .center_y()
                        .child(icon(kind_icon, 15.0).color(palette.fg_muted))
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(3.0)
                                .child(
                                    row()
                                        .w_full()
                                        .min_w(0.0)
                                        .gap(6.0)
                                        .center_y()
                                        .child(
                                            text(&item.title)
                                                .font(bold_style)
                                                .color(palette.fg)
                                                .grow(1.0)
                                                .min_w(0.0)
                                                .wrap(),
                                        )
                                        .child(
                                            el().px(6.0)
                                                .py(1.0)
                                                .radius(palette.badge_radius)
                                                .fill(palette.well)
                                                .border(1.0, palette.border)
                                                .child(
                                                    text(kind_label)
                                                        .font(
                                                            TextStyle::new(10.5, 550.0)
                                                                .family(Family::Sans),
                                                        )
                                                        .color(palette.fg_muted),
                                                ),
                                        ),
                                )
                                .child(
                                    text(format!(
                                        "{} · deleted {}",
                                        item.original_path,
                                        format_deleted_at(&item.deleted_at)
                                    ))
                                    .font(mono_style)
                                    .color(palette.fg_subtle)
                                    .w_full()
                                    .wrap(),
                                ),
                        )
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(
                                    palette
                                        .style_control(
                                            el().key(format!("trash-restore-{id}"))
                                                .role("button")
                                                .label("Restore")
                                                .px(10.0)
                                                .py(6.0)
                                                .radius(7.0)
                                                .fill(palette.accent_soft)
                                                .border(1.0, palette.accent)
                                                .hover(palette.surface_hover),
                                        )
                                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                            app.restore_trash_item(&restore_id, false);
                                        })
                                        .child(
                                            text(
                                                if state.trash.busy_id.as_deref()
                                                    == Some(item.id.as_str())
                                                {
                                                    "Restoring..."
                                                } else {
                                                    "Restore"
                                                },
                                            )
                                            .font(small_style)
                                            .color(palette.accent),
                                        ),
                                )
                                .child(
                                    palette
                                        .style_control(
                                            el().key(format!("trash-delete-{id}"))
                                                .role("button")
                                                .label("Delete Forever")
                                                .px(10.0)
                                                .py(6.0)
                                                .radius(7.0)
                                                .fill(palette.well)
                                                .border(1.0, palette.border)
                                                .hover(palette.danger_soft),
                                        )
                                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                            app.request_delete_trash_confirm(
                                                &delete_id,
                                                &delete_title,
                                            );
                                        })
                                        .child(
                                            text("Delete Forever")
                                                .font(small_style)
                                                .color(palette.danger),
                                        ),
                                ),
                        ),
                );
            if let Some(conflict) = state
                .trash
                .conflict
                .as_ref()
                .filter(|conflict| conflict.id == item.id)
            {
                let copy_id = item.id.clone();
                card = card.child(
                    el().key(format!("trash-conflict-{}", item.id))
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .radius(6.0)
                        .fill(palette.danger_soft)
                        .border(1.0, palette.danger)
                        .child(
                            row()
                                .w_full()
                                .min_w(0.0)
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text(format!("Destination exists: {}", conflict.message))
                                        .font(small_style)
                                        .color(palette.fg)
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .wrap(),
                                )
                                .child(
                                    palette
                                        .style_control(
                                            el().key(format!("trash-restore-copy-{}", item.id))
                                                .role("button")
                                                .label("Restore as Copy")
                                                .px(10.0)
                                                .py(5.0)
                                                .radius(6.0)
                                                .fill(palette.accent_soft)
                                                .border(1.0, palette.accent)
                                                .hover(palette.surface_hover),
                                        )
                                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                            app.restore_trash_item(&copy_id, true);
                                        })
                                        .child(
                                            text("Restore as Copy")
                                                .font(small_style)
                                                .color(palette.accent),
                                        ),
                                ),
                        ),
                );
            }
            column = column.child(card);
        }
    }

    column = column.child(el().w_full().h(64.0));

    let mut shell = col()
        .key("trash-shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(topbar)
        .child(el().w_full().h(1.0).fill(palette.border));
    if let Some(banner) = crate::ui::update_banner::view(state, palette) {
        shell = shell.child(banner);
    }
    shell.child(
        col()
            .key("trash-view")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(ScrollSpec::default())
            .px(32.0)
            .py(24.0)
            .items_center()
            .child(column),
    )
}

/// Renders the permanent-delete confirmation modal when one is pending.
pub fn confirm_view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(confirm) = state.trash.pending_confirm.as_ref() else {
        return el();
    };
    let title_style = TextStyle::new(15.0, 650.0).family(Family::Sans);
    let body_style = TextStyle::new(13.0, 450.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 500.0).family(Family::Sans);

    let (title, message, confirm_label) = match confirm {
        TrashConfirm::DeleteItem { title, .. } => (
            "Delete forever?".to_owned(),
            format!("\"{title}\" will be permanently deleted from Trash. This cannot be undone."),
            "Delete Forever",
        ),
        TrashConfirm::Empty { count } => {
            let count_label = if *count == 1 {
                "1 item".to_owned()
            } else {
                format!("{count} items")
            };
            (
                "Empty Trash?".to_owned(),
                format!(
                    "{count_label} will be permanently deleted from Trash. This cannot be undone."
                ),
                "Empty Trash",
            )
        }
    };

    let busy = state.trash.confirm_busy;
    let mut dialog = palette
        .style_modal(
            col()
                .key("trash-confirm-modal")
                .role("dialog")
                .label(title.clone())
                .w(410.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.cancel_trash_confirm();
        })
        .on_key(
            |app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx| match ev.key {
                Key::Escape => {
                    app.cancel_trash_confirm();
                    true
                }
                Key::Enter => {
                    app.confirm_trash_action();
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
                        .child(icon(&icons::TRASH, 16.0).color(palette.danger))
                        .child(text(title).font(title_style).color(palette.fg)),
                )
                .child(
                    el().key("trash-confirm-close")
                        .role("button")
                        .label("Close")
                        .w(24.0)
                        .h(24.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.cancel_trash_confirm();
                        })
                        .child(text("×").font(title_style).color(palette.fg_subtle)),
                ),
        )
        .child(
            text(message)
                .key("trash-confirm-message")
                .font(body_style)
                .color(palette.fg_muted)
                .w_full()
                .wrap(),
        );

    if let Some(err) = &state.trash.confirm_error {
        dialog = dialog.child(
            el().key("trash-confirm-error")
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
                el().key("trash-confirm-cancel")
                    .role("button")
                    .label("Cancel")
                    .px(12.0)
                    .py(7.0)
                    .radius(7.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .disabled(busy)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.cancel_trash_confirm();
                    })
                    .child(text("Cancel").font(small_style).color(palette.fg_muted)),
            )
            .child(
                el().key("trash-confirm-ok")
                    .role("button")
                    .label(confirm_label)
                    .px(12.0)
                    .py(7.0)
                    .radius(7.0)
                    .fill(palette.danger)
                    .hover(palette.danger_soft)
                    .disabled(busy)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.confirm_trash_action();
                    })
                    .child(
                        text(if busy { "Deleting..." } else { confirm_label })
                            .font(small_style)
                            .color(palette.cta_fg),
                    ),
            ),
    );

    el().key("trash-confirm-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

fn format_deleted_at(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|stamp| {
            stamp
                .with_timezone(&chrono::Local)
                .format("%b %-d, %Y %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| {
            if raw.is_empty() {
                "unknown time".to_owned()
            } else {
                raw.to_owned()
            }
        })
}
