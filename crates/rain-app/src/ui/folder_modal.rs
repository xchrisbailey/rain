//! Folder Create/Edit modal (with icon picker & OKLCH color swatches) and Move Page modal.

use rain_core::{FolderPath, VaultItemPath};
use rune::{
    Color, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, edit_access_opt,
    el, icon, row, text, text_input,
};

use crate::app::RainApp;
use crate::ui::icons::{self, FOLDER_ICONS};
use crate::ui::theme::{FOLDER_COLORS, ThemePalette};

/// Mode of the Create / Edit Folder modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderModalMode {
    Create { parent: Option<FolderPath> },
    Edit { original: FolderPath },
}

/// Interactive state for creating, renaming, customizing, or deleting a folder.
#[derive(Clone, Debug)]
pub struct FolderModalState {
    pub mode: FolderModalMode,
    pub name: TextEdit,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub error: Option<String>,
}

impl FolderModalState {
    /// Builds modal state for creating a new folder (optionally nested under `parent`).
    #[must_use]
    pub fn create(parent: Option<FolderPath>) -> Self {
        Self {
            mode: FolderModalMode::Create { parent },
            name: TextEdit::new(""),
            icon: None,
            color: Some("blue".to_owned()),
            error: None,
        }
    }

    /// Builds modal state for editing an existing folder's name, icon, and color.
    #[must_use]
    pub fn edit(path: FolderPath, icon: Option<String>, color: Option<String>) -> Self {
        let initial = path.as_str().to_owned();
        Self {
            mode: FolderModalMode::Edit { original: path },
            name: TextEdit::new(initial),
            icon,
            color,
            error: None,
        }
    }
}

/// Interactive state for moving a page into Vault Root or any existing folder.
#[derive(Clone, Debug)]
pub struct MovePageModalState {
    pub item: VaultItemPath,
}

fn submit_folder_modal(app: &mut RainApp) {
    let Some(modal) = app.folder_modal.clone() else {
        return;
    };
    let raw_name = modal.name.text.trim();
    if raw_name.is_empty() {
        if let Some(m) = app.folder_modal.as_mut() {
            m.error = Some("Enter a folder name".to_owned());
        }
        return;
    }

    let icon = modal.icon.clone().filter(|s| s != "folder");
    let color = modal.color.clone().filter(|s| s != "default");

    match modal.mode {
        FolderModalMode::Create { parent } => {
            let full = match parent {
                Some(p) if !raw_name.starts_with(&format!("{}/", p.as_str())) => {
                    format!("{}/{raw_name}", p.as_str())
                }
                _ => raw_name.to_owned(),
            };
            match FolderPath::new(&full) {
                Ok(path) => {
                    app.folder_modal = None;
                    app.create_folder(path, icon, color);
                }
                Err(e) => {
                    if let Some(m) = app.folder_modal.as_mut() {
                        m.error = Some(e.to_string());
                    }
                }
            }
        }
        FolderModalMode::Edit { original } => match FolderPath::new(raw_name) {
            Ok(target) => {
                app.folder_modal = None;
                if target != original {
                    app.rename_folder(original.clone(), target.clone());
                }
                app.update_folder_meta(target, icon, color);
            }
            Err(e) => {
                if let Some(m) = app.folder_modal.as_mut() {
                    m.error = Some(e.to_string());
                }
            }
        },
    }
}

fn handle_folder_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => {
            app.folder_modal = None;
            true
        }
        Key::Enter => {
            submit_folder_modal(app);
            true
        }
        _ => false,
    }
}

/// Renders the Create / Edit Folder modal with live preview, icon picker, and color swatches.
pub fn view_folder_modal(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.folder_modal.as_ref() else {
        return el();
    };

    let title_style = palette.display_font(16.5, 650.0);
    let label_style = palette.ui_font(11.0, 620.0).tracking(0.6);
    let body_style = palette.ui_font(13.5, 450.0);
    let small_style = palette.ui_font(12.0, 500.0);

    let is_edit = matches!(modal.mode, FolderModalMode::Edit { .. });
    let heading = match &modal.mode {
        FolderModalMode::Create { parent: Some(p) } => format!("New subfolder in {}", p.name()),
        FolderModalMode::Create { parent: None } => "New folder".to_owned(),
        FolderModalMode::Edit { .. } => "Edit folder".to_owned(),
    };

    let (fg_color, soft_bg) = palette.folder_color(modal.color.as_deref());
    let chosen_icon = icons::folder_icon_by_slug(modal.icon.as_deref());
    let preview_name = {
        let trimmed = modal.name.text.trim();
        if trimmed.is_empty() {
            "Untitled folder"
        } else {
            trimmed.rsplit('/').next().unwrap_or(trimmed)
        }
    };

    let preview_subtitle = match &modal.mode {
        FolderModalMode::Edit { .. } => "Icon, color, and path".to_owned(),
        FolderModalMode::Create { parent } => {
            let trimmed = modal.name.text.trim();
            match parent {
                Some(p) if !trimmed.is_empty() => {
                    let full = if trimmed.starts_with(&format!("{}/", p.as_str())) {
                        trimmed.to_owned()
                    } else {
                        format!("{}/{trimmed}", p.as_str())
                    };
                    format!("Creates {full}")
                }
                Some(p) => format!("Inside {}", p.as_str()),
                None if !trimmed.is_empty() => format!("Creates {trimmed}"),
                None => "At vault root".to_owned(),
            }
        }
    };

    // Live preview pill
    let preview = row()
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(10.0)
        .radius(9.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .center_y()
        .child(
            el().w(34.0)
                .h(34.0)
                .radius(8.0)
                .fill(soft_bg)
                .border(1.0, palette.border)
                .center()
                .child(icon(chosen_icon, 18.0).color(fg_color)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(preview_name)
                        .font(TextStyle::new(14.0, 600.0).family(Family::Sans))
                        .color(palette.fg)
                        .truncate(),
                )
                .child(
                    text(preview_subtitle)
                        .font(TextStyle::new(11.5, 400.0).family(Family::Sans))
                        .color(palette.fg_subtle)
                        .truncate(),
                ),
        );

    // Name input
    let name_input = text_input(&modal.name, body_style)
        .key("folder-modal-name")
        .label("Folder name")
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(7.0)
        .fill(palette.well)
        .border(1.0, palette.border_strong)
        .color(palette.fg)
        .placeholder("e.g. Work or Work/Projects", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit_opt(rune::edit_access_opt(|app: &mut RainApp| {
            app.folder_modal.as_mut().map(|m| &mut m.name)
        }))
        .on_input_change(|app: &mut RainApp, _tx| {
            if let Some(m) = app.folder_modal.as_mut() {
                m.error = None;
            }
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            submit_folder_modal(app);
        })
        .on_input_key(handle_folder_key);

    // 2×6 icon picker grid
    let selected_icon = modal.icon.as_deref().unwrap_or("folder");
    let mut icon_grid = col().w_full().gap(6.0);
    for chunk in FOLDER_ICONS.chunks(6) {
        let mut r = row().w_full().gap(6.0);
        for &(slug, label, ic) in chunk {
            let active = slug == selected_icon;
            let slug_owned = slug.to_owned();
            r = r.child(
                el().key(format!("folder-icon-{slug}"))
                    .role("button")
                    .label(format!("Icon {label}"))
                    .grow(1.0)
                    .h(38.0)
                    .radius(8.0)
                    .fill(if active { soft_bg } else { palette.well })
                    .border(
                        if active { 1.5 } else { 1.0 },
                        if active { fg_color } else { palette.border },
                    )
                    .hover(if active {
                        soft_bg
                    } else {
                        palette.surface_hover
                    })
                    .center()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        if let Some(m) = app.folder_modal.as_mut() {
                            m.icon = Some(slug_owned.clone());
                        }
                    })
                    .child(icon(ic, 16.0).color(if active { fg_color } else { palette.fg_muted })),
            );
        }
        icon_grid = icon_grid.child(r);
    }

    // 1×8 OKLCH color swatch row
    let selected_color = modal.color.as_deref().unwrap_or("default");
    let mut color_row = row().w_full().gap(8.0).center_y();
    for &(slug, label) in FOLDER_COLORS {
        let active = slug == selected_color;
        let (swatch_fg, swatch_bg) = palette.folder_color(Some(slug));
        let dot_color = if slug == "default" {
            palette.fg_muted
        } else {
            swatch_fg
        };
        let slug_owned = slug.to_owned();
        color_row = color_row.child(
            el().key(format!("folder-color-{slug}"))
                .role("button")
                .label(format!("Color {label}"))
                .w(30.0)
                .h(30.0)
                .radius(15.0)
                .fill(if active {
                    swatch_bg
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    if active { 2.0 } else { 1.0 },
                    if active { dot_color } else { palette.border },
                )
                .center()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(m) = app.folder_modal.as_mut() {
                        m.color = Some(slug_owned.clone());
                    }
                })
                .child(el().w(16.0).h(16.0).radius(8.0).fill(dot_color)),
        );
    }

    // Footer actions
    let mut left_actions = row().gap(8.0).center_y();
    if let FolderModalMode::Edit { ref original } = modal.mode {
        let sub_parent = original.clone();
        let del_path = original.clone();
        left_actions = left_actions
            .child(
                el().key("folder-modal-new-subfolder")
                    .role("button")
                    .label("New Subfolder")
                    .px(10.0)
                    .py(7.0)
                    .radius(7.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_create_folder_modal(Some(sub_parent.clone()));
                    })
                    .child(text("+ Subfolder").font(small_style).color(palette.fg)),
            )
            .child(
                el().key("folder-modal-delete")
                    .role("button")
                    .label("Delete Folder")
                    .px(10.0)
                    .py(7.0)
                    .radius(7.0)
                    .fill(palette.danger_soft)
                    .border(1.0, palette.danger)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.folder_modal = None;
                        app.open_delete_modal(crate::ui::delete_modal::DeleteTarget::Folder(
                            del_path.clone(),
                        ));
                    })
                    .child(text("Delete").font(small_style).color(palette.danger)),
            );
    }

    let right_actions = row()
        .gap(8.0)
        .center_y()
        .child(
            el().key("folder-modal-cancel")
                .role("button")
                .label("Cancel")
                .px(12.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.folder_modal = None;
                })
                .child(text("Cancel").font(small_style).color(palette.fg_muted)),
        )
        .child(
            palette
                .style_cta(
                    el().key("folder-modal-submit")
                        .role("button")
                        .label(if is_edit {
                            "Save Folder"
                        } else {
                            "Create Folder"
                        })
                        .px(14.0)
                        .py(7.0),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    submit_folder_modal(app);
                })
                .child(
                    text(if is_edit { "Save" } else { "Create folder" })
                        .font(small_style)
                        .color(palette.cta_fg),
                ),
        );

    // Optional parent-folder picker in Create mode when folders exist
    let parent_picker = match &modal.mode {
        FolderModalMode::Create { parent } if !state.folders.is_empty() => {
            let mut list = col()
                .key("folder-modal-parent-list")
                .role("listbox")
                .w_full()
                .max_h(104.0)
                .padding(4.0)
                .gap(2.0)
                .radius(7.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .scroll(ScrollSpec::default());

            let root_selected = parent.is_none();
            list = list.child(
                row()
                    .key("folder-parent-root")
                    .role("option")
                    .label("Parent: Vault Root")
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .gap(7.0)
                    .radius(5.0)
                    .fill(if root_selected {
                        palette.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(palette.surface_hover)
                    .justify_between()
                    .center_y()
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        if let Some(m) = app.folder_modal.as_mut() {
                            m.mode = FolderModalMode::Create { parent: None };
                            m.error = None;
                        }
                    })
                    .child(
                        row()
                            .gap(7.0)
                            .center_y()
                            .child(icon(&icons::FOLDER, 13.0).color(palette.fg_muted))
                            .child(
                                text("Vault Root")
                                    .font(TextStyle::new(12.5, 480.0).family(Family::Sans))
                                    .color(palette.fg),
                            ),
                    )
                    .child(
                        text(if root_selected { "Selected" } else { "" })
                            .font(TextStyle::new(11.0, 450.0).family(Family::Sans))
                            .color(palette.fg_subtle),
                    ),
            );

            for folder in &state.folders {
                let is_sel = parent.as_ref() == Some(&folder.path);
                let (f_fg, f_bg) = palette.folder_color(folder.color.as_deref());
                let f_ic = icons::folder_icon_by_slug(folder.icon.as_deref());
                let indent = (folder.path.depth() as f32) * 14.0;
                let dest = folder.path.clone();
                list = list.child(
                    row()
                        .key(format!("folder-parent-{}", folder.path))
                        .role("option")
                        .label(format!("Parent: {}", folder.path))
                        .w_full()
                        .min_w(0.0)
                        .pl(8.0 + indent)
                        .pr(8.0)
                        .py(5.0)
                        .gap(7.0)
                        .radius(5.0)
                        .fill(if is_sel {
                            palette.surface_active
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(palette.surface_hover)
                        .justify_between()
                        .center_y()
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            if let Some(m) = app.folder_modal.as_mut() {
                                m.mode = FolderModalMode::Create {
                                    parent: Some(dest.clone()),
                                };
                                m.error = None;
                            }
                        })
                        .child(
                            row()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(7.0)
                                .center_y()
                                .child(
                                    el().w(20.0)
                                        .h(20.0)
                                        .radius(4.0)
                                        .fill(f_bg)
                                        .center()
                                        .child(icon(f_ic, 12.0).color(f_fg)),
                                )
                                .child(
                                    el().grow(1.0).min_w(0.0).clip_x().child(
                                        text(folder.path.name())
                                            .font(TextStyle::new(12.5, 480.0).family(Family::Sans))
                                            .color(palette.fg)
                                            .truncate(),
                                    ),
                                ),
                        )
                        .child(
                            text(if is_sel { "Selected" } else { "" })
                                .font(TextStyle::new(11.0, 450.0).family(Family::Sans))
                                .color(palette.fg_subtle),
                        ),
                );
            }

            Some(
                col()
                    .w_full()
                    .gap(5.0)
                    .child(text("LOCATION").font(label_style).color(palette.fg_subtle))
                    .child(list),
            )
        }
        _ => None,
    };

    let mut form = col()
        .w_full()
        .max_h(360.0)
        .gap(12.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("NAME").font(label_style).color(palette.fg_subtle))
                .child(name_input),
        );
    if let Some(picker) = parent_picker {
        form = form.child(picker);
    }
    form = form
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(text("ICON").font(label_style).color(palette.fg_subtle))
                .child(icon_grid),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(text("COLOR").font(label_style).color(palette.fg_subtle))
                .child(color_row),
        );

    let mut dialog = palette
        .style_modal(
            col()
                .key("folder-modal")
                .role("dialog")
                .label(heading.clone())
                .w(420.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.folder_modal = None;
        })
        .on_key(handle_folder_key)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text(heading).font(title_style).color(palette.fg))
                .child(
                    el().key("folder-modal-close")
                        .role("button")
                        .label("Close")
                        .w(24.0)
                        .h(24.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.folder_modal = None;
                        })
                        .child(text("×").font(title_style).color(palette.fg_subtle)),
                ),
        )
        .child(preview)
        .child(form);

    if let Some(ref err) = modal.error {
        dialog = dialog.child(text(err).font(small_style).color(palette.danger).wrap());
    }

    dialog = dialog.child(
        row()
            .w_full()
            .pt(4.0)
            .justify_between()
            .center_y()
            .child(left_actions)
            .child(right_actions),
    );

    el().key("folder-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

/// Renders the Move Page to Folder picker modal.
pub fn view_move_modal(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.move_modal.as_ref() else {
        return el();
    };

    let title_style = TextStyle::new(15.0, 650.0).family(Family::Sans);
    let body_style = TextStyle::new(13.0, 480.0).family(Family::Sans);
    let small_style = TextStyle::new(11.5, 450.0).family(Family::Sans);
    let cur_folder = modal.item.folder();

    let mut list = col()
        .key("move-modal-list")
        .role("listbox")
        .w_full()
        .max_h(320.0)
        .gap(3.0)
        .scroll(ScrollSpec::default());

    // Vault Root option
    let is_root = cur_folder.is_none();
    let item_for_root = modal.item.clone();
    let root_icon = if modal.item.is_spreadsheet() {
        &icons::SHEET
    } else {
        &icons::FILE_TEXT
    };
    list = list.child(
        row()
            .key("move-target-root")
            .role("option")
            .label("Vault Root")
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(8.0)
            .radius(7.0)
            .fill(if is_root {
                palette.surface_active
            } else {
                Color::TRANSPARENT
            })
            .hover(palette.surface_hover)
            .justify_between()
            .center_y()
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.move_modal = None;
                app.move_item_to_folder(item_for_root.clone(), None);
            })
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(icon(root_icon, 14.0).color(palette.fg_muted))
                    .child(text("Vault Root").font(body_style).color(palette.fg)),
            )
            .child(
                text(if is_root { "Current" } else { "" })
                    .font(small_style)
                    .color(palette.fg_subtle),
            ),
    );

    // Every existing folder (indented by depth with custom icon & color)
    for folder in &state.folders {
        let is_cur = cur_folder == Some(folder.path.as_str());
        let (fg_color, soft_bg) = palette.folder_color(folder.color.as_deref());
        let ic = icons::folder_icon_by_slug(folder.icon.as_deref());
        let item_clone = modal.item.clone();
        let dest = folder.path.clone();
        let indent = (folder.path.depth() as f32) * 16.0;

        list = list.child(
            row()
                .key(format!("move-target-{}", folder.path))
                .role("option")
                .label(format!("Move to {}", folder.path))
                .w_full()
                .min_w(0.0)
                .pl(10.0 + indent)
                .pr(10.0)
                .py(7.0)
                .gap(8.0)
                .radius(7.0)
                .fill(if is_cur {
                    palette.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .hover(palette.surface_hover)
                .justify_between()
                .center_y()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.move_modal = None;
                    app.move_item_to_folder(item_clone.clone(), Some(&dest));
                })
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            el().w(22.0)
                                .h(22.0)
                                .radius(5.0)
                                .fill(soft_bg)
                                .center()
                                .child(icon(ic, 13.0).color(fg_color)),
                        )
                        .child(
                            el().grow(1.0).min_w(0.0).clip_x().child(
                                text(folder.path.name())
                                    .font(body_style)
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                        ),
                )
                .child(
                    text(if is_cur { "Current" } else { "" })
                        .font(small_style)
                        .color(palette.fg_subtle),
                ),
        );
    }

    let dialog = palette
        .style_modal(
            col()
                .key("move-modal")
                .role("dialog")
                .label(if modal.item.is_spreadsheet() {
                    "Move spreadsheet"
                } else {
                    "Move page"
                })
                .w(380.0)
                .padding(14.0)
                .gap(10.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.move_modal = None;
        })
        .on_key(|app: &mut RainApp, ev, _tx| {
            if ev.key == Key::Escape {
                app.move_modal = None;
                true
            } else {
                false
            }
        })
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(if modal.item.is_spreadsheet() {
                                "Move spreadsheet"
                            } else {
                                "Move page"
                            })
                            .font(title_style)
                            .color(palette.fg),
                        )
                        .child(
                            text(modal.item.as_str())
                                .font(small_style)
                                .color(palette.fg_subtle)
                                .truncate(),
                        ),
                )
                .child(
                    el().key("move-modal-close")
                        .role("button")
                        .label("Close")
                        .w(24.0)
                        .h(24.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.move_modal = None;
                        })
                        .child(text("×").font(title_style).color(palette.fg_subtle)),
                ),
        )
        .child(list);

    el().key("move-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

/// Renders the compact jump-free Rename Page / Spreadsheet modal.
pub fn view_rename_modal(state: &RainApp, palette: &ThemePalette) -> El {
    let Some((target_path, edit)) = state.renaming_item.as_ref() else {
        return el().key("rename-modal-empty");
    };
    let title_style = palette.ui_font(15.0, 620.0);
    let body_style = palette.ui_font(13.0, 480.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let mono_style = TextStyle::new(11.0, 450.0).family(Family::Mono);
    let is_sheet = target_path.is_spreadsheet();
    let heading = if is_sheet {
        "Rename spreadsheet"
    } else {
        "Rename page"
    };
    let from = target_path.as_str().to_owned();

    let dialog = palette
        .style_modal(
            col()
                .key("rename-modal")
                .role("dialog")
                .label(heading)
                .w(380.0)
                .padding(14.0)
                .gap(10.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.renaming_item = None;
        })
        .on_key(|app: &mut RainApp, ev, _tx| match ev.key {
            Key::Escape => {
                app.renaming_item = None;
                true
            }
            Key::Enter => {
                crate::ui::sidebar::submit_rename_bar(app);
                true
            }
            _ => false,
        })
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text(heading).font(title_style).color(palette.fg))
                        .child(
                            text(format!("From: {from}"))
                                .font(mono_style)
                                .color(palette.fg_subtle)
                                .truncate(),
                        ),
                )
                .child(
                    el().key("rename-modal-close")
                        .role("button")
                        .label("Close")
                        .w(24.0)
                        .h(24.0)
                        .radius(5.0)
                        .hover(palette.surface_hover)
                        .center()
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.renaming_item = None;
                        })
                        .child(text("×").font(title_style).color(palette.fg_subtle)),
                ),
        )
        .child(
            palette
                .style_well(
                    text_input(edit, body_style)
                        .key("sidebar-rename-input")
                        .label(heading)
                        .w_full()
                        .px(9.0)
                        .py(6.5),
                )
                .color(palette.fg)
                .caret(palette.accent, palette.sel)
                .single_line()
                .autofocus()
                .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                    app.renaming_item.as_mut().map(|(_, e)| e)
                }))
                .on_submit(|app: &mut RainApp, _tx| {
                    crate::ui::sidebar::submit_rename_bar(app);
                })
                .on_input_key(|app: &mut RainApp, ev, _tx| match ev.key {
                    Key::Escape => {
                        app.renaming_item = None;
                        true
                    }
                    Key::Enter => {
                        crate::ui::sidebar::submit_rename_bar(app);
                        true
                    }
                    _ => false,
                }),
        )
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(
                    palette
                        .style_control(
                            el().key("rename-modal-cancel")
                                .role("button")
                                .label("Cancel")
                                .px(10.0)
                                .py(5.5)
                                .fill(palette.surface)
                                .border(1.0, palette.border)
                                .hover(palette.surface_hover),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.renaming_item = None;
                        })
                        .child(text("Cancel").font(small_style).color(palette.fg_muted)),
                )
                .child(
                    palette
                        .style_cta(
                            el().key("rename-modal-submit")
                                .role("button")
                                .label("Rename")
                                .px(12.0)
                                .py(5.5),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            crate::ui::sidebar::submit_rename_bar(app);
                        })
                        .child(text("Rename").font(small_style).color(palette.cta_fg)),
                ),
        );

    el().key("rename-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}
