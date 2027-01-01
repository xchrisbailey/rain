//! Unified Settings modal (`Cmd+,`) with Vault switcher, default folders,
//! appearance, and connection tabs.

use rain_core::{ConnectionMode, ProseFont, ProseSize, ThemeMode, ThemePreset};
use rune::{
    El, FileDialogOptions, Key, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text,
    text_input,
};

use crate::app::{RainApp, SettingsTab};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;
use crate::ui::update_banner::progress_bar;
use crate::updater::{CURRENT_VERSION, UpdateInstallPhase};

/// Renders the Settings modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let Some(modal) = state.settings_modal.as_ref() else {
        return el().key("settings-modal-empty");
    };
    let heading_style = palette.display_font(17.0, 650.0);
    let body_style = palette.ui_font(13.0, 460.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let mono_style = TextStyle::new(11.0, 450.0).family(rune::Family::Mono);

    let header = row()
        .key("settings-header")
        .w_full()
        .min_w(0.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::SLIDERS, 16.0).color(palette.accent))
                .child(text("Settings").font(heading_style).color(palette.fg)),
        )
        .child(
            el().key("settings-close-btn")
                .role("button")
                .label("Close Settings")
                .px(8.0)
                .py(3.5)
                .radius(6.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.close_settings_modal();
                })
                .child(text("Done").font(small_style).color(palette.fg_muted)),
        );

    let mut tabs = row()
        .key("settings-tabs")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .center_y();
    for (tab, label, key) in [
        (SettingsTab::Vault, "Vault", "settings-tab-vault"),
        (SettingsTab::Folders, "Folders", "settings-tab-folders"),
        (
            SettingsTab::Appearance,
            "Appearance",
            "settings-tab-appearance",
        ),
        (
            SettingsTab::Connection,
            "Connection",
            "settings-tab-connection",
        ),
    ] {
        let active = modal.active_tab == tab;
        tabs = tabs.child(
            palette
                .style_control(
                    el().key(key)
                        .role("tab")
                        .label(label)
                        .grow(1.0)
                        .min_w(0.0)
                        .justify_center()
                        .px(8.0)
                        .py(6.0)
                        .fill(if active {
                            palette.surface_active
                        } else {
                            palette.well
                        })
                        .border(
                            1.0,
                            if active {
                                palette.accent
                            } else {
                                palette.border
                            },
                        ),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(modal) = app.settings_modal.as_mut() {
                        modal.active_tab = tab;
                    }
                    if matches!(tab, SettingsTab::Vault | SettingsTab::Connection) {
                        app.refresh_git_status();
                    }
                })
                .child(text(label).font(small_style).color(if active {
                    palette.fg
                } else {
                    palette.fg_muted
                })),
        );
    }

    let panel = match modal.active_tab {
        SettingsTab::Vault => vault_tab(state, palette, body_style, small_style, mono_style),
        SettingsTab::Folders => folders_tab(state, palette, body_style, small_style),
        SettingsTab::Appearance => appearance_tab(state, palette, body_style, small_style),
        SettingsTab::Connection => connection_tab(state, palette, body_style, small_style),
    };

    let mut dialog = palette
        .style_modal(
            col()
                .key("settings-modal")
                .role("dialog")
                .label("Settings")
                .w(580.0)
                .max_h(560.0)
                .padding(18.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.close_settings_modal();
        })
        .on_key(|app: &mut RainApp, ev, _tx: &mut Tx| {
            if ev.key == Key::Escape {
                app.close_settings_modal();
                true
            } else {
                false
            }
        })
        .child(header)
        .child(tabs)
        .child(
            col()
                .key("settings-panel")
                .w_full()
                .min_w(0.0)
                .max_h(350.0)
                .gap(10.0)
                .scroll(ScrollSpec::default())
                .child(panel),
        );

    if let Some(error) = modal.error_msg.as_deref() {
        dialog = dialog.child(
            el().key("settings-error")
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(text(error).font(small_style).color(palette.danger).wrap()),
        );
    } else if let Some(status) = modal.status_msg.as_deref() {
        dialog = dialog.child(
            el().key("settings-status")
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(7.0)
                .radius(7.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.accent)
                .child(text(status).font(small_style).color(palette.accent).wrap()),
        );
    }

    el().key("settings-modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

fn vault_tab(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
    mono_style: TextStyle,
) -> El {
    let Some(modal) = state.settings_modal.as_ref() else {
        return col();
    };
    let current_path = state.current_vault_path();
    let total_pages = state.pages.len();
    let total_sheets = state.spreadsheets.len();
    let vault_counts = {
        let pages_label = if total_pages == 1 {
            "1 page".to_owned()
        } else {
            format!("{total_pages} pages")
        };
        if total_sheets == 0 {
            pages_label
        } else {
            let sheets_label = if total_sheets == 1 {
                "1 sheet".to_owned()
            } else {
                format!("{total_sheets} sheets")
            };
            format!("{pages_label} · {sheets_label}")
        }
    };

    let current_card = col()
        .key("settings-current-vault-card")
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .gap(3.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .gap(8.0)
                .child(
                    text("CURRENT VAULT")
                        .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                        .color(palette.fg_subtle),
                )
                .child(
                    text(vault_counts)
                        .key("settings-vault-count")
                        .font(palette.ui_font(10.5, 500.0).features("'tnum' 1"))
                        .color(palette.fg_muted),
                ),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    el().key("settings-current-vault-path")
                        .grow(1.0)
                        .min_w(0.0)
                        .clip_x()
                        .child(
                            text(current_path.display().to_string())
                                .font(mono_style)
                                .color(palette.fg)
                                .truncate(),
                        ),
                )
                .child(
                    palette
                        .style_control(
                            row()
                                .key("settings-reveal-vault-btn")
                                .role("button")
                                .label("Reveal in Finder")
                                .px(7.0)
                                .py(2.0)
                                .gap(4.0)
                                .fill(palette.surface)
                                .border(1.0, palette.border)
                                .hover(palette.surface_hover)
                                .center_y()
                                .shrink(),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.reveal_vault_in_finder();
                        })
                        .child(icon(&icons::FOLDER_OPEN, 11.5).color(palette.fg_muted))
                        .child(
                            text("Reveal in Finder")
                                .font(palette.ui_font(11.0, 500.0))
                                .color(palette.fg_muted),
                        ),
                ),
        );

    let path_input = palette
        .style_well(
            text_input(&modal.vault_path_input, body_style)
                .key("settings-vault-path-input")
                .label("Vault folder path")
                .grow(1.0)
                .min_w(0.0)
                .px(9.0)
                .py(6.0),
        )
        .color(palette.fg)
        .placeholder("/path/to/vault", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut RainApp| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .vault_path_input
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.submit_vault_path_input();
        });

    let path_row = row()
        .key("settings-vault-path-row")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(path_input)
        .child(
            palette
                .style_cta(
                    el().key("settings-switch-vault-btn")
                        .role("button")
                        .label("Open or Create Vault")
                        .px(11.0)
                        .py(6.5)
                        .shrink(),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.submit_vault_path_input();
                })
                .child(
                    text("Open / Create Vault")
                        .font(small_style)
                        .color(palette.cta_fg),
                ),
        );

    let choose_row = row()
        .key("settings-choose-vault-row")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            palette
                .style_control(
                    el().key("settings-choose-vault-btn")
                        .role("button")
                        .label("Choose Rain Vault Folder")
                        .px(10.0)
                        .py(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|_app: &mut RainApp, tx: &mut Tx| {
                    tx.open_folder::<RainApp>(
                        FileDialogOptions {
                            title: "Choose Rain Vault Folder".into(),
                            ..FileDialogOptions::default()
                        },
                        |app, result, _tx| match result {
                            Ok(Some(path)) => {
                                let _ = app.switch_vault(path);
                            }
                            Ok(None) => {}
                            Err(error) => {
                                app.set_settings_error(format!("Folder picker failed: {error}"));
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
                ),
        );

    let import_md_row = row()
        .key("settings-import-md-row")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            palette
                .style_control(
                    el().key("settings-import-md-btn")
                        .role("button")
                        .label("Import Markdown / Obsidian Folder...")
                        .px(10.0)
                        .py(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_import_md_modal();
                })
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(icon(&icons::FOLDER_OPEN, 13.0).color(palette.fg_muted))
                        .child(
                            text("Import Markdown / Obsidian Folder...")
                                .font(small_style)
                                .color(palette.fg),
                        ),
                ),
        );

    let recent = if state.settings.recent_vaults.is_empty() {
        col().key("settings-recent-empty").w_full().child(
            text("No recent vaults yet.")
                .font(small_style)
                .color(palette.fg_subtle),
        )
    } else {
        let mut list = col()
            .key("settings-recent-vaults")
            .w_full()
            .min_w(0.0)
            .gap(4.0);
        for (index, path) in state.settings.recent_vaults.iter().enumerate() {
            let is_current = path == &current_path;
            let target = path.clone();
            let mut item = palette
                .style_nav_item(
                    row()
                        .key(format!("settings-recent-vault-{index}"))
                        .role("button")
                        .label(format!("Switch to vault {}", path.display()))
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(6.0)
                        .gap(8.0)
                        .justify_between()
                        .center_y(),
                    false,
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    let _ = app.switch_vault(target.clone());
                })
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text(path.display().to_string())
                            .font(mono_style)
                            .color(palette.fg)
                            .truncate(),
                    ),
                );
            if is_current {
                item = item.child(
                    el().px(6.0)
                        .py(1.5)
                        .radius(5.0)
                        .fill(palette.accent_soft)
                        .shrink()
                        .child(
                            text("Current")
                                .font(palette.ui_font(10.0, 620.0))
                                .color(palette.accent),
                        ),
                );
            }
            list = list.child(item);
        }
        list
    };

    col()
        .key("settings-vault-tab")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(current_card)
        .child(
            text("SWITCH VAULT")
                .key("settings-switch-vault-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(path_row)
        .child(choose_row)
        .child(import_md_row)
        .child(
            text("RECENT VAULTS")
                .key("settings-recent-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(recent)
        .child(git_card(
            &modal.git,
            palette,
            body_style,
            small_style,
            mono_style,
        ))
}

fn git_card(
    git: &crate::app::GitSettingsState,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
    mono_style: TextStyle,
) -> El {
    let mut card = col()
        .key("settings-git-card")
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(
            el().key("settings-git-header").w_full().min_w(0.0).child(
                text("Git Backups & Snapshots")
                    .font(palette.ui_font(12.5, 620.0))
                    .color(palette.fg)
                    .truncate(),
            ),
        );

    let Some(status) = git.status.as_ref() else {
        return card.child(
            el().key("settings-git-loading").w_full().min_w(0.0).child(
                text("Checking Git backup status…")
                    .font(small_style)
                    .color(palette.fg_subtle)
                    .wrap(),
            ),
        );
    };

    if !status.git_available {
        return card.child(
            el().key("settings-git-unavailable")
                .w_full()
                .min_w(0.0)
                .child(
                    text("Git is not installed or not available on PATH.")
                        .font(small_style)
                        .color(palette.danger)
                        .wrap(),
                ),
        );
    }

    if !status.initialized {
        card = card
            .child(
                el().key("settings-git-explainer").w_full().min_w(0.0).child(
                    text("Back up plain Markdown pages and Spreadsheets to any Git remote. Rain keeps derived .rain/ state and tokens out of Git.")
                        .font(small_style)
                        .color(palette.fg_muted)
                        .wrap(),
                ),
            )
            .child(
                palette
                    .style_cta(
                        el().key("settings-git-init-btn")
                            .role("button")
                            .label("Initialize Git Repo")
                            .px(11.0)
                            .py(6.0)
                            .shrink()
                            .disabled(git.busy),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.init_vault_git();
                    })
                    .child(
                        text(if git.busy {
                            "Initializing…"
                        } else {
                            "Initialize Git Repo"
                        })
                        .font(small_style)
                        .color(if git.busy {
                            palette.cta_fg_muted
                        } else {
                            palette.cta_fg
                        }),
                    ),
            );
        if let Some(error) = git.error.as_deref() {
            card = card.child(
                el().key("settings-git-error")
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(6.0)
                    .fill(palette.danger_soft)
                    .border(1.0, palette.danger)
                    .child(text(error).font(small_style).color(palette.danger).wrap()),
            );
        }
        return card;
    }

    let branch = status
        .branch
        .clone()
        .unwrap_or_else(|| "detached".to_owned());
    let dirty_total = status.modified_count + status.untracked_count;
    let dirty_label = if dirty_total == 0 {
        "Clean".to_owned()
    } else {
        format!("{dirty_total} changed")
    };
    let dirty_color = if dirty_total == 0 {
        palette.success
    } else {
        palette.warning
    };

    card = card
        .child(
            row()
                .key("settings-git-info-row")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .justify_between()
                .center_y()
                .child(
                    el().key("settings-git-branch-wrap")
                        .grow(1.0)
                        .min_w(0.0)
                        .clip_x()
                        .child(
                            row()
                                .key("settings-git-branch-row")
                                .min_w(0.0)
                                .gap(6.0)
                                .center_y()
                                .child(
                                    el().key("settings-git-branch")
                                        .min_w(0.0)
                                        .px(7.0)
                                        .py(2.0)
                                        .radius(6.0)
                                        .fill(palette.accent_soft)
                                        .child(
                                            text(branch)
                                                .font(mono_style)
                                                .color(palette.accent)
                                                .truncate(),
                                        ),
                                )
                                .child(
                                    el().key("settings-git-dirty").shrink().child(
                                        text(dirty_label).font(small_style).color(dirty_color),
                                    ),
                                ),
                        ),
                ),
        )
        .child(
            el().key("settings-git-remote").w_full().min_w(0.0).child(
                text(match status.remote.as_deref() {
                    Some(remote) => format!("Remote: {remote}"),
                    None => "No remote configured — add one with git remote add origin <url>."
                        .to_owned(),
                })
                .font(small_style)
                .color(palette.fg_muted)
                .wrap(),
            ),
        );

    let msg_input = palette
        .style_well(
            text_input(&git.commit_msg, body_style)
                .key("settings-git-msg-input")
                .label("Snapshot message")
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(6.0),
        )
        .color(palette.fg)
        .placeholder("Snapshot message (optional)", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut RainApp| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .git
                .commit_msg
        })
        .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
            app.commit_vault_snapshot();
        });
    card = card.child(msg_input);

    let mut actions = row()
        .key("settings-git-actions")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            palette
                .style_cta(
                    el().key("settings-git-commit-btn")
                        .role("button")
                        .label("Create Snapshot")
                        .px(11.0)
                        .py(6.0)
                        .shrink()
                        .disabled(git.busy),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.commit_vault_snapshot();
                })
                .child(
                    text("Create Snapshot")
                        .font(small_style)
                        .color(if git.busy {
                            palette.cta_fg_muted
                        } else {
                            palette.cta_fg
                        }),
                ),
        );
    if status.remote.is_some() {
        actions = actions.child(
            palette
                .style_control(
                    el().key("settings-git-sync-btn")
                        .role("button")
                        .label("Sync Remote")
                        .px(10.0)
                        .py(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .shrink()
                        .disabled(git.busy),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.sync_vault_git();
                })
                .child(
                    text(if git.busy {
                        "Syncing…"
                    } else {
                        "Sync Remote"
                    })
                    .font(small_style)
                    .color(if git.busy {
                        palette.fg_subtle
                    } else {
                        palette.fg
                    }),
                ),
        );
    }
    card = card.child(actions);

    if let Some(error) = git.error.as_deref() {
        card = card.child(
            el().key("settings-git-error")
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(palette.danger_soft)
                .border(1.0, palette.danger)
                .child(text(error).font(small_style).color(palette.danger).wrap()),
        );
    } else if let Some(message) = git.message.as_deref() {
        card = card.child(
            el().key("settings-git-message")
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.accent)
                .child(text(message).font(small_style).color(palette.accent).wrap()),
        );
    }

    let mut commits = col()
        .key("settings-git-commits")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            el().key("settings-git-commits-heading")
                .w_full()
                .min_w(0.0)
                .child(
                    text("RECENT SNAPSHOTS")
                        .font(palette.ui_font(10.0, 620.0).tracking(0.8))
                        .color(palette.fg_subtle),
                ),
        );
    if status.recent_commits.is_empty() {
        commits = commits.child(
            el().key("settings-git-commits-empty")
                .w_full()
                .min_w(0.0)
                .child(
                    text("No snapshots yet.")
                        .font(small_style)
                        .color(palette.fg_subtle)
                        .wrap(),
                ),
        );
    } else {
        for (index, commit) in status.recent_commits.iter().take(5).enumerate() {
            commits = commits.child(
                row()
                    .key(format!("settings-git-commit-{index}"))
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        el().key(format!("settings-git-commit-sha-{index}"))
                            .shrink()
                            .child(
                                text(commit.short_sha.clone())
                                    .font(mono_style)
                                    .color(palette.fg_subtle),
                            ),
                    )
                    .child(
                        el().key(format!("settings-git-commit-msg-{index}"))
                            .grow(1.0)
                            .min_w(0.0)
                            .clip_x()
                            .child(
                                text(commit.message.clone())
                                    .font(small_style)
                                    .color(palette.fg)
                                    .truncate(),
                            ),
                    ),
            );
        }
    }
    card = card.child(commits);
    card
}

fn folders_tab(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let Some(modal) = state.settings_modal.as_ref() else {
        return col();
    };
    let field = |label: &'static str,
                 placeholder: &'static str,
                 key: &'static str,
                 input: &TextEdit,
                 edit: fn(&mut RainApp) -> &mut TextEdit| {
        col()
            .key(format!("{key}-field"))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .child(text(label).font(small_style).color(palette.fg_muted))
            .child(
                palette
                    .style_well(
                        text_input(input, body_style)
                            .key(key)
                            .label(label)
                            .w_full()
                            .min_w(0.0)
                            .px(9.0)
                            .py(6.0),
                    )
                    .color(palette.fg)
                    .placeholder(placeholder, palette.fg_subtle)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit(edit)
                    .on_submit(|app: &mut RainApp, _tx: &mut Tx| {
                        app.save_folder_settings();
                    }),
            )
    };

    let inbox = field(
        "Inbox page",
        "Inbox.md",
        "settings-inbox-input",
        &modal.inbox_input,
        |app| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .inbox_input
        },
    );
    let daily = field(
        "Daily Notes folder",
        "Daily",
        "settings-daily-folder-input",
        &modal.daily_folder_input,
        |app| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .daily_folder_input
        },
    );
    let calendar = field(
        "Calendar Events folder",
        "Events",
        "settings-calendar-folder-input",
        &modal.calendar_folder_input,
        |app| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .calendar_folder_input
        },
    );
    let templates = field(
        "Templates folder",
        "Templates",
        "settings-templates-folder-input",
        &modal.templates_folder_input,
        |app| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .templates_folder_input
        },
    );
    let daily_template = field(
        "Daily Note template (optional)",
        "Templates/Daily.md",
        "settings-daily-template-input",
        &modal.daily_template_input,
        |app| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .daily_template_input
        },
    );
    let event_template = field(
        "Event Note template (optional)",
        "Templates/Event.md",
        "settings-event-template-input",
        &modal.event_template_input,
        |app| {
            &mut app
                .settings_modal
                .as_mut()
                .expect("settings modal open")
                .event_template_input
        },
    );

    let mut content = col()
        .key("settings-folders-tab")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            el().key("settings-folders-header").child(
                text("DEFAULT FOLDERS & PATHS")
                    .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                    .color(palette.fg_subtle),
            ),
        )
        .child(inbox)
        .child(daily)
        .child(calendar)
        .child(templates);

    if modal.loading_prefs {
        content = content.child(
            el().key("settings-folders-loading").child(
                text("Loading folder settings…")
                    .font(small_style)
                    .color(palette.fg_subtle),
            ),
        );
    }

    content = content
        .child(
            row()
                .key("settings-folders-actions")
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .child(
                    palette
                        .style_cta(
                            el().key("settings-save-folders-btn")
                                .role("button")
                                .label("Save folders")
                                .px(12.0)
                                .py(6.5),
                        )
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.save_folder_settings();
                        })
                        .child(
                            text(if modal.saving {
                                "Saving…"
                            } else {
                                "Save Folders"
                            })
                            .font(small_style)
                            .color(palette.cta_fg),
                        ),
                ),
        )
        .child(
            el().key("settings-optional-templates-header").child(
                text("OPTIONAL TEMPLATES")
                    .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                    .color(palette.fg_subtle),
            ),
        )
        .child(daily_template)
        .child(event_template);

    content
}

fn appearance_tab(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let current_mode = state.settings.theme;

    let mut modes = row()
        .key("settings-theme-modes")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y();
    for (mode, label, key, glyph) in [
        (
            ThemeMode::System,
            "System",
            "settings-theme-system",
            &icons::MONITOR,
        ),
        (
            ThemeMode::Light,
            "Light",
            "settings-theme-light",
            &icons::SUN,
        ),
        (ThemeMode::Dark, "Dark", "settings-theme-dark", &icons::MOON),
    ] {
        let active = current_mode == mode;
        modes = modes.child(
            palette
                .style_segmented_item(
                    el().key(key)
                        .role("button")
                        .label(format!("Use {label} appearance"))
                        .grow(1.0)
                        .min_w(0.0)
                        .justify_center()
                        .px(8.0)
                        .py(7.0),
                    active,
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_theme(mode);
                })
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(icon(glyph, 13.0).color(if active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        }))
                        .child(text(label).font(small_style).color(if active {
                            palette.fg
                        } else {
                            palette.fg_muted
                        })),
                ),
        );
    }

    let current_preset = state.settings.theme_preset;
    let mut presets = row()
        .key("settings-theme-presets")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y();
    for &preset in ThemePreset::ALL {
        let active = preset == current_preset;
        let (top, bottom) = ThemePalette::preset_swatch(preset, palette.is_dark);
        let slug = preset.as_str();
        presets = presets.child(
            palette
                .style_card(
                    col()
                        .key(format!("settings-preset-{slug}"))
                        .role("button")
                        .label(format!("Use {} theme", preset.display_name()))
                        .grow(1.0)
                        .min_w(0.0)
                        .padding(9.0)
                        .gap(7.0)
                        .border(
                            if active { 1.5 } else { 1.0 },
                            if active {
                                palette.accent
                            } else {
                                palette.border
                            },
                        )
                        .hover(palette.surface_hover),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_theme_preset(preset);
                })
                .child(
                    el().w(24.0)
                        .h(24.0)
                        .radius(12.0)
                        .fill(top)
                        .gradient(top, bottom)
                        .border(1.0, palette.border_strong),
                )
                .child(
                    el().w_full().min_w(0.0).clip_x().child(
                        text(preset.label())
                            .font(body_style)
                            .color(if active { palette.fg } else { palette.fg_muted })
                            .truncate(),
                    ),
                ),
        );
    }

    let current_font = state.settings.prose_font;
    let mut font_buttons = row()
        .key("settings-prose-font-control")
        .w_full()
        .min_w(0.0)
        .gap(2.0);
    for &font in ProseFont::ALL {
        let active = font == current_font;
        let key = format!("settings-prose-font-{}", font.as_str());
        font_buttons = font_buttons.child(
            palette
                .style_segmented_item(
                    el().key(key)
                        .role("button")
                        .label(format!("Use {} prose font", font.label()))
                        .grow(1.0)
                        .min_w(0.0)
                        .justify_center()
                        .px(8.0)
                        .py(6.0),
                    active,
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_prose_font(font);
                })
                .child(text(font.label()).font(small_style).color(if active {
                    palette.fg
                } else {
                    palette.fg_muted
                })),
        );
    }
    let font_track = palette.style_segmented_track(font_buttons);

    let current_size = state.settings.prose_size;
    let mut size_buttons = row()
        .key("settings-prose-size-control")
        .w_full()
        .min_w(0.0)
        .gap(2.0);
    for &size in ProseSize::ALL {
        let active = size == current_size;
        let key = format!("settings-prose-size-{}", size.as_str());
        size_buttons = size_buttons.child(
            palette
                .style_segmented_item(
                    el().key(key)
                        .role("button")
                        .label(format!("Use {} text size", size.label()))
                        .grow(1.0)
                        .min_w(0.0)
                        .justify_center()
                        .px(8.0)
                        .py(6.0),
                    active,
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_prose_size(size);
                })
                .child(text(size.label()).font(small_style).color(if active {
                    palette.fg
                } else {
                    palette.fg_muted
                })),
        );
    }
    let size_track = palette.style_segmented_track(size_buttons);

    let typography_card = palette
        .style_well(
            col()
                .key("settings-typography-card")
                .w_full()
                .min_w(0.0)
                .padding(12.0)
                .gap(10.0),
        )
        .child(
            col()
                .key("settings-prose-font-group")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    text("Prose Font")
                        .key("settings-prose-font-label")
                        .font(palette.ui_font(12.0, 560.0))
                        .color(palette.fg)
                        .truncate(),
                )
                .child(font_track),
        )
        .child(
            col()
                .key("settings-prose-size-group")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    text("Text Size")
                        .key("settings-prose-size-label")
                        .font(palette.ui_font(12.0, 560.0))
                        .color(palette.fg)
                        .truncate(),
                )
                .child(size_track),
        );

    col()
        .key("settings-appearance-tab")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(
            text("APPEARANCE")
                .key("settings-appearance-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(modes)
        .child(
            text("THEME PRESET")
                .key("settings-preset-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(presets)
        .child(
            text("Theme presets combine with the System, Light, or Dark mode.")
                .key("settings-preset-note")
                .font(small_style)
                .color(palette.fg_subtle)
                .wrap(),
        )
        .child(
            text("READING TYPOGRAPHY")
                .key("settings-typography-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(typography_card)
}

fn connection_tab(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let mode_label = match state.connection.mode {
        ConnectionMode::Local => "Local embedded server",
        ConnectionMode::Remote => "Remote paired server",
    };
    let ws_label = if state.connection.ws_connected {
        "Connected"
    } else {
        "Disconnected"
    };
    let ws_color = if state.connection.ws_connected {
        palette.success
    } else {
        palette.warning
    };

    let info_row = |label: &'static str, value: &str, wrap: bool| {
        let value_text = if wrap {
            text(value).font(body_style).color(palette.fg).wrap()
        } else {
            text(value).font(body_style).color(palette.fg).truncate()
        };
        row()
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .justify_between()
            .center_y()
            .child(
                text(label)
                    .font(small_style)
                    .color(palette.fg_muted)
                    .shrink(),
            )
            .child(el().grow(1.0).min_w(0.0).clip_x().child(value_text))
    };

    let status_card = col()
        .key("settings-connection-status")
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(info_row("Mode", mode_label, false))
        .child(info_row("Server URL", &state.connection.server_url, true))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .child(
                    text("WebSocket")
                        .font(small_style)
                        .color(palette.fg_muted)
                        .shrink(),
                )
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(el().w(7.0).h(7.0).radius(4.0).fill(ws_color))
                        .child(text(ws_label).font(small_style).color(ws_color)),
                ),
        );

    let mut actions = row()
        .key("settings-connection-actions")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y();
    actions = actions.child(
        palette
            .style_cta(
                el().key("settings-open-pair-btn")
                    .role("button")
                    .label("Connect Device")
                    .px(11.0)
                    .py(6.5),
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.close_settings_modal();
                app.open_pair_modal();
            })
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(icon(&icons::DEVICES, 13.0).color(palette.cta_fg))
                    .child(
                        text("Connect Device…")
                            .font(small_style)
                            .color(palette.cta_fg),
                    ),
            ),
    );
    if state.connection.mode == ConnectionMode::Remote {
        actions = actions.child(
            palette
                .style_control(
                    el().key("settings-switch-local-btn")
                        .role("button")
                        .label("Switch to Local Vault")
                        .px(10.0)
                        .py(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.switch_to_local_vault();
                })
                .child(
                    text("Switch to Local Vault")
                        .font(small_style)
                        .color(palette.fg),
                ),
        );
    }

    col()
        .key("settings-connection-tab")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(
            text("CONNECTION")
                .key("settings-connection-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(status_card)
        .child(
            text("Pair another device over Tailscale or connect directly to a remote Rain server.")
                .key("settings-connection-note")
                .font(small_style)
                .color(palette.fg_muted)
                .wrap(),
        )
        .child(actions)
        .child(
            text("UPDATES")
                .key("settings-updates-heading")
                .font(palette.ui_font(10.5, 620.0).tracking(0.8))
                .color(palette.fg_subtle),
        )
        .child(updates_card(state, palette, body_style, small_style))
}

fn updates_card(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    let update_state = &state.update_state;
    let status = update_state
        .last_checked_status
        .clone()
        .unwrap_or_else(|| "Not checked yet".to_owned());
    let install_failed = matches!(update_state.install_phase, UpdateInstallPhase::Failed(_));
    let status_color = if status.starts_with("Update check failed") || install_failed {
        palette.danger
    } else if update_state.available.is_some() {
        palette.accent
    } else {
        palette.fg_muted
    };
    let checked = state.settings.check_for_updates;
    let checking = update_state.checking;

    let toggle = palette
        .style_control(
            row()
                .key("settings-auto-updates-toggle")
                .role("checkbox")
                .label("Check automatically on launch")
                .gap(7.0)
                .py(4.0)
                .px(2.0)
                .center_y()
                .shrink()
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.toggle_check_for_updates();
        })
        .child(
            el().w(16.0)
                .h(16.0)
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
            text("Check automatically on launch")
                .font(small_style)
                .color(palette.fg)
                .shrink(),
        );

    let check_btn = palette
        .style_control(
            el().key("settings-check-updates-btn")
                .role("button")
                .label("Check for Updates")
                .px(10.0)
                .py(5.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .disabled(checking)
                .shrink(),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.check_for_updates(true);
        })
        .child(
            text(if checking {
                "Checking…"
            } else {
                "Check for Updates"
            })
            .font(small_style)
            .color(if checking {
                palette.fg_subtle
            } else {
                palette.fg
            }),
        );

    let mut card = col()
        .key("settings-updates-card")
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .child(
            row()
                .key("settings-updates-info")
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .justify_between()
                .center_y()
                .child(
                    text(format!("Rain v{CURRENT_VERSION}"))
                        .key("settings-updates-version")
                        .font(body_style)
                        .color(palette.fg)
                        .shrink(),
                )
                .child(
                    el().key("settings-updates-status-wrap")
                        .grow(1.0)
                        .min_w(0.0)
                        .clip_x()
                        .child(
                            text(status)
                                .key("settings-updates-status")
                                .font(small_style)
                                .color(status_color)
                                .truncate(),
                        ),
                ),
        )
        .child(
            row()
                .key("settings-updates-controls")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .justify_between()
                .center_y()
                .child(toggle)
                .child(check_btn),
        );

    if let Some(update) = update_state.available.as_ref() {
        let version = update.version.clone();
        let phase = &update_state.install_phase;
        let in_progress = phase.is_in_progress();
        if in_progress || matches!(phase, UpdateInstallPhase::ReadyToRelaunch { .. }) {
            card = card.child(
                col()
                    .key("settings-update-progress")
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .child(
                        text(phase.status_line())
                            .key("settings-update-progress-label")
                            .font(small_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    )
                    .child(progress_bar(
                        palette,
                        "settings-update-progress-bar",
                        phase.progress_fraction().unwrap_or(0.0),
                    )),
            );
        }
        if let UpdateInstallPhase::Failed(message) = phase {
            card = card.child(
                text(message.clone())
                    .key("settings-update-error")
                    .font(small_style)
                    .color(palette.danger)
                    .wrap(),
            );
        }
        if matches!(phase, UpdateInstallPhase::OpenedDmgFallback { .. }) {
            card = card.child(
                text(phase.status_line())
                    .key("settings-update-fallback")
                    .font(small_style)
                    .color(palette.fg_muted)
                    .wrap(),
            );
        }
        let install_label = if matches!(phase, UpdateInstallPhase::Failed(_)) {
            format!("Retry Install v{version}")
        } else {
            format!("Install v{version}")
        };
        let install_btn = palette
            .style_cta(
                el().key("settings-install-update-btn")
                    .role("button")
                    .label(format!("{install_label} and restart"))
                    .px(11.0)
                    .py(6.0)
                    .shrink()
                    .disabled(in_progress),
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.install_available_update();
            })
            .child(text(install_label).font(small_style).color(palette.cta_fg));
        let download_btn = palette
            .style_control(
                el().key("settings-download-update-btn")
                    .role("button")
                    .label(format!("Download Manually (Rain {version})"))
                    .px(11.0)
                    .py(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .shrink(),
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.open_update_download();
            })
            .child(
                text("Download Manually")
                    .font(small_style)
                    .color(palette.fg),
            );
        card = card.child(
            row()
                .key("settings-update-actions")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(install_btn)
                .child(download_btn),
        );
    }

    card
}
