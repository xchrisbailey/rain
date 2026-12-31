//! Centered per-block Notion-style Markdown editor view with live triggers,
//! slash command menu, wikilink autocomplete, and non-destructive conflict banner.

use rain_core::{parse_rain_sheet_spec, resolve_attachment_path};
use rune::{
    ClipboardContent, Color, El, Family, Key, KeyEvent, ScrollSpec, SurfaceFit, TextEdit,
    TextStyle, Tx, col, edit_access_opt, el, icon, row, text, text_input,
};

use crate::app::{
    AttachmentImageState, COPY_FEEDBACK_DURATION, QueryEmbedState, RainApp, SheetEmbedState,
    WindowChrome,
};
use crate::editor::callout::{CalloutInfo, callout_style, parse_callout_prefix};
use crate::editor::highlight::apply_code_highlights;
use crate::editor::inline::apply_inline_shortcut;
use crate::editor::mermaid::parse_mermaid;
use crate::editor::model::{
    EditorBlock, EditorBlockKind, EditorDoc, LinkPopoverState, SlashCommand,
    compute_numbered_ordinals, filter_code_languages,
};
use crate::editor::ops::{
    apply_slash_command, apply_wikilink_selection, backspace_at_start, check_live_prefix,
    extend_block_selection, indent_block, reorder_block, select_all_blocks, split_block_on_enter,
    sync_raw_extension_body, sync_slash_menu, sync_wikilink_menu, table_add_column, table_add_row,
    table_cycle_alignment, table_remove_column, table_remove_row, toggle_raw_edit,
    toggle_todo_block,
};
use crate::editor::properties::{parse_frontmatter_tags, remove_page_property, remove_page_tag};
use crate::editor::table::{EditableTable, TableAlign};
use crate::ui::icons;
use crate::ui::theme::{ProseTypography, ThemePalette};

/// Renders the main scrollable block editor column beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let small_style = palette.ui_font(12.0, 450.0);
    let mono_small = TextStyle::new(12.0, 450.0).family(Family::Mono);
    let typo = palette.prose_typography(state.settings.prose_font, state.settings.prose_size);
    let title_style = typo.page_title;

    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };

    let mut left_group = row()
        .key("editor-topbar-left")
        .grow(1.0)
        .min_w(0.0)
        .gap(10.0)
        .center_y();
    if !state.sidebar_open {
        left_group = left_group.child(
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

    let Some(doc) = state.doc.as_ref() else {
        let topbar = row()
            .key("editor-topbar")
            .w_full()
            .h(chrome.bar_height)
            .pt(chrome.content_top_pad)
            .pl(leading_pad)
            .pr(16.0)
            .gap(12.0)
            .justify_between()
            .center_y()
            .window_drag()
            .child(left_group);

        return col()
            .key("editor-shell")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(topbar)
            .child(el().w_full().h(1.0).fill(palette.border))
            .child(
                el().key("editor-empty")
                    .grow(1.0)
                    .min_h(0.0)
                    .w_full()
                    .center()
                    .child(
                        col()
                            .gap(10.0)
                            .center_y()
                            .child(
                                text("Select or create a page")
                                    .font(TextStyle::new(16.0, 500.0).family(Family::Sans))
                                    .color(palette.fg_muted),
                            )
                            .child(
                                el().key("empty-new-page-btn")
                                    .role("button")
                                    .label("New Page")
                                    .px(12.0)
                                    .py(6.0)
                                    .radius(6.0)
                                    .fill(palette.surface)
                                    .border(1.0, palette.border)
                                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                                        app.create_untitled_page();
                                    })
                                    .child(
                                        text("+ New Page")
                                            .font(TextStyle::new(13.0, 500.0).family(Family::Sans))
                                            .color(palette.fg),
                                    ),
                            ),
                    ),
            );
    };

    left_group = left_group.child(crate::ui::nav_history_buttons(state, palette));

    // Fixed top bar: sidebar toggle (when collapsed) + breadcrumb + save status + backlinks toggle
    let status_label = if doc.save_in_flight {
        "Saving..."
    } else if doc.dirty {
        "Unsaved"
    } else {
        "Saved"
    };
    let move_target_page = doc.path.clone();
    let breadcrumb = if let Some(folder_str) = doc.path.folder() {
        let meta = state.folders.iter().find(|f| f.path.as_str() == folder_str);
        let (fg_color, soft_bg) = palette.folder_color(meta.and_then(|m| m.color.as_deref()));
        let ic = icons::folder_icon_by_slug(meta.and_then(|m| m.icon.as_deref()));
        row()
            .grow(1.0)
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(
                row()
                    .key("editor-breadcrumb-folder")
                    .role("button")
                    .label("Move page to folder")
                    .px(6.0)
                    .py(2.0)
                    .gap(5.0)
                    .radius(5.0)
                    .fill(soft_bg)
                    .hover(palette.surface_hover)
                    .center_y()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_move_page_modal(move_target_page.clone());
                    })
                    .child(icon(ic, 12.0).color(fg_color))
                    .child(
                        text(folder_str)
                            .font(small_style)
                            .color(fg_color)
                            .truncate(),
                    ),
            )
            .child(text("/").font(mono_small).color(palette.fg_subtle))
            .child(
                el().grow(1.0).min_w(0.0).clip_x().child(
                    text(doc.path.file_name())
                        .font(mono_small)
                        .color(palette.fg_subtle)
                        .truncate(),
                ),
            )
    } else {
        el().key("editor-breadcrumb-root")
            .role("button")
            .label("Move page to folder")
            .grow(1.0)
            .min_w(0.0)
            .clip_x()
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.open_move_page_modal(move_target_page.clone());
            })
            .child(
                text(doc.path.as_str())
                    .font(mono_small)
                    .color(palette.fg_subtle)
                    .truncate(),
            )
    };
    left_group = left_group.child(breadcrumb);
    let pin_target_page = doc.path.clone();
    let is_pinned = state.is_page_pinned(&doc.path);
    let right_group = row()
        .key("editor-topbar-right")
        .gap(8.0)
        .center_y()
        .child(
            text(format!("r{} · {status_label}", doc.rev.value()))
                .font(small_style)
                .color(palette.fg_subtle),
        )
        .child(
            palette
                .style_control(
                    el().key("editor-split-btn")
                        .role("button")
                        .label("Toggle Split View")
                        .px(7.0)
                        .py(3.0)
                        .fill(if state.split_pane.open {
                            palette.accent_soft
                        } else {
                            palette.surface
                        })
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.toggle_split_view();
                })
                .child(
                    icon(&icons::SPLIT_VIEW, 13.0).color(if state.split_pane.open {
                        palette.accent
                    } else {
                        palette.fg_muted
                    }),
                ),
        )
        .child(
            palette
                .style_control(
                    el().key("editor-pin-btn")
                        .role("button")
                        .label(if is_pinned { "Unpin Page" } else { "Pin Page" })
                        .px(7.0)
                        .py(3.0)
                        .fill(if is_pinned {
                            palette.accent_soft
                        } else {
                            palette.surface
                        })
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.toggle_pin_page(&pin_target_page);
                })
                .child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(
                            icon(
                                if is_pinned {
                                    &icons::PIN_FILLED
                                } else {
                                    &icons::PIN
                                },
                                12.0,
                            )
                            .color(if is_pinned {
                                palette.accent
                            } else {
                                palette.fg_muted
                            }),
                        )
                        .child(
                            text(if is_pinned { "Pinned" } else { "Pin" })
                                .font(small_style)
                                .color(if is_pinned {
                                    palette.accent
                                } else {
                                    palette.fg_muted
                                }),
                        ),
                ),
        )
        .child(
            palette
                .style_control(
                    el().key("editor-history-btn")
                        .role("button")
                        .label("Page History")
                        .px(7.0)
                        .py(3.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_history_modal(crate::app::HistoryModalTab::PageHistory);
                })
                .child(icon(&icons::CLOCK, 13.0).color(palette.fg_muted)),
        )
        .child(
            palette
                .style_control(
                    el().key("editor-backlinks-btn")
                        .role("button")
                        .label("Toggle Backlinks")
                        .px(8.0)
                        .py(3.0)
                        .fill(if state.backlinks_open {
                            palette.accent_soft
                        } else {
                            palette.surface
                        })
                        .border(1.0, palette.border),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.toggle_backlinks();
                })
                .child(text("Links").font(small_style).color(palette.fg_muted)),
        );
    let topbar = row()
        .key("editor-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(12.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(left_group)
        .child(right_group);

    let mut column = col()
        .key("editor-column")
        .w_full()
        .min_w(0.0)
        .max_w(typo.measure_max_w)
        .gap(2.0);

    // Non-destructive 409 Conflict banner
    if let Some(ref banner) = doc.conflict {
        column = column.child(conflict_banner(banner.current_rev.value(), palette));
    }

    // Editable page title
    column = column.child(
        text_input(&doc.title_edit, title_style)
            .key("editor-title")
            .label("Page title")
            .w_full()
            .pt(22.0)
            .pb(10.0)
            .color(palette.fg)
            .placeholder("Untitled", palette.fg_subtle)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                app.doc.as_mut().map(|d| &mut d.title_edit)
            }))
            .on_focus_change(|app: &mut RainApp, focused, _tx| {
                if focused {
                    app.code_lang_picker = None;
                }
            })
            .on_input_change(|app: &mut RainApp, _tx| {
                if let Some(doc) = app.doc.as_mut() {
                    doc.mark_dirty();
                }
            })
            .on_submit(|app: &mut RainApp, tx: &mut Tx| {
                if let Some(first_id) = app
                    .doc
                    .as_ref()
                    .and_then(|d| d.blocks.first().map(|b| b.id.clone()))
                {
                    tx.focus(EditorDoc::block_key(&first_id), false);
                }
            }),
    );

    // Collapsible Page Properties / frontmatter inspector beneath the title.
    column = column.child(render_properties_inspector(doc, palette));

    // Block rows
    let ordinals = compute_numbered_ordinals(&doc.blocks);
    for (idx, block) in doc.blocks.iter().enumerate() {
        let ordinal = ordinals.get(idx).copied().unwrap_or(1);
        let prev_kind = idx
            .checked_sub(1)
            .and_then(|prev| doc.blocks.get(prev))
            .map(|b| &b.kind);
        let next_kind = doc.blocks.get(idx + 1).map(|b| &b.kind);
        column = column.child(render_block_row(
            state, block, idx, ordinal, palette, &typo, prev_kind, next_kind,
        ));

        // Compact external Link Popover directly under the active block.
        if let Some(ref popover) = state.link_popover
            && popover.block_id == block.id
        {
            column = column.child(render_link_popover(popover, palette));
        }

        // Floating Slash Command Menu directly under its trigger block.
        if let Some(ref menu) = doc.slash_menu
            && menu.block_idx == idx
        {
            column = column.child(render_slash_menu(&menu.query, menu.selected, palette));
        }

        // Floating Wikilink Autocomplete Popover directly under its trigger block.
        if let Some(ref menu) = doc.wikilink_menu
            && menu.block_idx == idx
        {
            let candidates = wikilink_candidates(state, &menu.query);
            column = column.child(render_wikilink_menu(&candidates, menu.selected, palette));
        }
    }

    // Bottom breathing room for comfortable scrolling.
    column = column.child(el().w_full().h(120.0));

    let mut shell = col()
        .key("editor-shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(topbar)
        .child(el().w_full().h(1.0).fill(palette.border));
    if state.find.open {
        shell = shell
            .child(render_find_bar(state, palette))
            .child(el().w_full().h(1.0).fill(palette.border));
    }
    if let Some(banner) = crate::ui::update_banner::view(state, palette) {
        shell = shell.child(banner);
    }
    shell.child(
        col()
            .key("editor-pane")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .scroll(ScrollSpec::default())
            .px(36.0)
            .py(24.0)
            .items_center()
            .on_drop_files(|app: &mut RainApp, files, _tx| {
                app.attach_dropped_files_to_page(files);
            })
            .child(column),
    )
}

fn render_find_bar(state: &RainApp, palette: &ThemePalette) -> El {
    let input_style = palette.ui_font(12.5, 450.0);
    let button_style = palette.ui_font(12.0, 500.0);
    let mono_style = TextStyle::new(12.0, 500.0).family(Family::Mono);
    let query_empty = state.find.query.text.is_empty();
    let count_label = if query_empty {
        String::new()
    } else if state.find.matches.is_empty() {
        "0 matches".to_owned()
    } else {
        let active = state
            .find
            .current
            .min(state.find.matches.len().saturating_sub(1))
            + 1;
        format!("{active} / {}", state.find.matches.len())
    };
    let case_active = state.find.case_sensitive;

    let case_btn = palette
        .style_control(
            el().key("editor-find-case-btn")
                .role("button")
                .label("Match case")
                .px(7.0)
                .py(3.0)
                .fill(if case_active {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(
                    1.0,
                    if case_active {
                        palette.accent
                    } else {
                        palette.border
                    },
                )
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, tx: &mut Tx| {
            app.toggle_find_case(tx);
        })
        .child(text("Aa").font(mono_style).color(if case_active {
            palette.accent
        } else {
            palette.fg_muted
        }));

    let prev_btn = palette
        .style_control(
            el().key("editor-find-prev-btn")
                .role("button")
                .label("Previous match")
                .px(7.0)
                .py(3.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, tx: &mut Tx| {
            app.step_find(-1, tx);
        })
        .child(text("↑").font(button_style).color(palette.fg_muted));

    let next_btn = palette
        .style_control(
            el().key("editor-find-next-btn")
                .role("button")
                .label("Next match")
                .px(7.0)
                .py(3.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, tx: &mut Tx| {
            app.step_find(1, tx);
        })
        .child(text("↓").font(button_style).color(palette.fg_muted));

    let replace_toggle_btn = palette
        .style_control(
            el().key("editor-find-toggle-replace")
                .role("button")
                .label("Toggle replace")
                .px(8.0)
                .py(3.0)
                .fill(if state.find.replace_open {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.find.replace_open = !app.find.replace_open;
        })
        .child(text("Replace").font(button_style).color(palette.fg_muted));

    let close_btn = palette
        .style_control(
            el().key("editor-find-close-btn")
                .role("button")
                .label("Close find")
                .px(7.0)
                .py(3.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(|app: &mut RainApp, tx: &mut Tx| {
            app.close_find_bar(tx);
        })
        .child(text("×").font(button_style).color(palette.fg_muted));

    let find_row = row()
        .key("editor-find-row")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text_input(&state.find.query, input_style)
                .key("editor-find-input")
                .label("Find in page")
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(4.0)
                .color(palette.fg)
                .placeholder("Find in page", palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit(|app: &mut RainApp| &mut app.find.query)
                .on_input_change(|app: &mut RainApp, tx: &mut Tx| {
                    app.on_find_query_changed(tx);
                })
                .on_input_key(|app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                    app.handle_find_key(ev, tx, false)
                }),
        )
        .child(
            el().min_w(62.0)
                .justify_end()
                .child(text(count_label).font(mono_style).color(palette.fg_muted)),
        )
        .child(case_btn)
        .child(prev_btn)
        .child(next_btn)
        .child(replace_toggle_btn)
        .child(close_btn);

    let mut bar = col()
        .key("editor-find-bar")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(6.0)
        .gap(6.0)
        .fill(palette.surface)
        .child(find_row);

    if state.find.replace_open {
        let replace_btn = palette
            .style_control(
                el().key("editor-replace-one-btn")
                    .role("button")
                    .label("Replace current match")
                    .px(8.0)
                    .py(3.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover),
            )
            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                app.replace_find_current(tx);
            })
            .child(text("Replace").font(button_style).color(palette.fg_muted));
        let replace_all_btn = palette
            .style_control(
                el().key("editor-replace-all-btn")
                    .role("button")
                    .label("Replace all matches")
                    .px(8.0)
                    .py(3.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover),
            )
            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                app.replace_find_all(tx);
            })
            .child(
                text("Replace All")
                    .font(button_style)
                    .color(palette.fg_muted),
            );
        let replace_row = row()
            .key("editor-replace-row")
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(
                text_input(&state.find.replacement, input_style)
                    .key("editor-replace-input")
                    .label("Replace with")
                    .grow(1.0)
                    .min_w(0.0)
                    .px(8.0)
                    .py(4.0)
                    .color(palette.fg)
                    .placeholder("Replace with", palette.fg_subtle)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit(|app: &mut RainApp| &mut app.find.replacement)
                    .on_input_key(|app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                        app.handle_find_key(ev, tx, true)
                    }),
            )
            .child(replace_btn)
            .child(replace_all_btn);
        bar = bar.child(replace_row);
    }

    bar
}

fn conflict_banner(server_rev: u64, palette: &ThemePalette) -> El {
    let label_style = TextStyle::new(12.5, 550.0).family(Family::Sans);
    let btn_style = TextStyle::new(12.0, 500.0).family(Family::Sans);

    row()
        .key("conflict-banner")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .radius(8.0)
        .fill(palette.warning_soft)
        .border(1.0, palette.warning)
        .justify_between()
        .center_y()
        .child(
            text(format!(
                "Conflict: server has newer revision r{server_rev}."
            ))
            .font(label_style)
            .color(palette.fg),
        )
        .child(
            row()
                .gap(6.0)
                .child(
                    el().key("conflict-reload-btn")
                        .role("button")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.resolve_conflict_reload();
                        })
                        .child(text("Reload Latest").font(btn_style).color(palette.fg)),
                )
                .child(
                    el().key("conflict-overwrite-btn")
                        .role("button")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.danger)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.resolve_conflict_overwrite();
                        })
                        .child(text("Overwrite").font(btn_style).color(palette.danger)),
                )
                .child(
                    el().key("conflict-save-copy-btn")
                        .role("button")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.resolve_conflict_save_copy();
                        })
                        .child(text("Save Copy").font(btn_style).color(palette.fg)),
                ),
        )
}

fn render_properties_inspector(doc: &EditorDoc, palette: &ThemePalette) -> El {
    let label_style = palette.ui_font(12.0, 550.0);
    let muted_style = palette.ui_font(12.0, 450.0);
    let meta_label = TextStyle::new(11.0, 550.0).family(Family::Mono);
    let key_style = TextStyle::new(12.0, 550.0).family(Family::Mono);
    let input_style = palette.ui_font(12.5, 450.0);
    let small_button = palette.ui_font(11.5, 550.0);

    let tags = parse_frontmatter_tags(&doc.frontmatter.extra);
    let custom_count = doc
        .frontmatter
        .extra
        .keys()
        .filter(|key| key.as_str() != "tags")
        .count();
    let count = custom_count + tags.len();
    let expanded = doc.properties.expanded;

    let header = row()
        .key("editor-properties-toggle")
        .role("button")
        .label("Toggle Page Properties")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .px(4.0)
        .py(3.0)
        .radius(5.0)
        .hover(palette.surface_hover)
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.toggle_properties_inspector();
        })
        .child(
            text(if expanded { "▾" } else { "▸" })
                .font(TextStyle::new(10.0, 600.0).family(Family::Sans))
                .color(palette.fg_subtle),
        )
        .child(text("Properties").font(label_style).color(palette.fg_muted));
    let header = if count > 0 {
        header.child(
            el().px(5.0)
                .py(1.0)
                .radius(palette.badge_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text(format!("· {count}"))
                        .font(TextStyle::new(10.5, 550.0).family(Family::Sans))
                        .color(palette.fg_subtle),
                ),
        )
    } else {
        header
    };

    let mut root = col()
        .key("editor-properties")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(header);
    if !expanded {
        return root;
    }

    let mut panel = palette.style_well(
        col()
            .key("editor-properties-panel")
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .px(10.0)
            .py(8.0),
    );

    for (label, value, key) in [
        (
            "Created",
            doc.frontmatter.created.as_deref(),
            "prop-created",
        ),
        (
            "Updated",
            doc.frontmatter.updated.as_deref(),
            "prop-updated",
        ),
    ] {
        let Some(value) = value else {
            continue;
        };
        panel = panel.child(
            row()
                .key(key)
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    el().w(92.0).min_w(0.0).clip_x().child(
                        text(label)
                            .font(meta_label)
                            .color(palette.fg_subtle)
                            .truncate(),
                    ),
                )
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text(value)
                            .font(muted_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
                ),
        );
    }

    // Tags row: pills with inline remove controls plus a quick add field.
    let mut tags_section = col().key("prop-tags-section").w_full().min_w(0.0).gap(4.0);
    if !tags.is_empty() {
        let mut pills = row()
            .key("prop-tags-list")
            .w_full()
            .min_w(0.0)
            .flex_wrap()
            .gap(4.0);
        for tag in &tags {
            let tag_owned = tag.clone();
            let pill = row()
                .key(format!("prop-tag-{tag}"))
                .px(6.0)
                .py(2.0)
                .gap(4.0)
                .radius(5.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .center_y()
                .child(
                    el().max_w(140.0).clip_x().child(
                        text(format!("#{tag}"))
                            .font(TextStyle::new(11.0, 520.0).family(Family::Sans))
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
                )
                .child(
                    el().key(format!("prop-tag-del-{tag}"))
                        .role("button")
                        .label(format!("Remove tag {tag}"))
                        .px(2.0)
                        .radius(3.0)
                        .hover(palette.surface_hover)
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            if let Some(doc) = app.doc.as_mut() {
                                remove_page_tag(doc, &tag_owned);
                                doc.properties.error = None;
                            }
                        })
                        .child(
                            text("×")
                                .font(TextStyle::new(11.0, 600.0).family(Family::Sans))
                                .color(palette.fg_subtle),
                        ),
                );
            pills = pills.child(pill);
        }
        tags_section = tags_section.child(pills);
    }
    let tag_add_row = row()
        .key("prop-tag-add-row")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            el().w(92.0).min_w(0.0).clip_x().child(
                text("Tags")
                    .font(meta_label)
                    .color(palette.fg_subtle)
                    .truncate(),
            ),
        )
        .child(
            text_input(&doc.properties.tag_input, input_style)
                .key("prop-tag-input")
                .label("Add tag")
                .grow(1.0)
                .min_w(0.0)
                .px(6.0)
                .py(3.0)
                .color(palette.fg)
                .placeholder("Add tag...", palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                    app.doc.as_mut().map(|d| &mut d.properties.tag_input)
                }))
                .on_input_change(|app: &mut RainApp, _tx| {
                    if let Some(doc) = app.doc.as_mut() {
                        doc.properties.error = None;
                    }
                })
                .on_submit(|app: &mut RainApp, _tx| {
                    app.submit_new_tag();
                }),
        )
        .child(
            palette
                .style_control(
                    el().key("prop-tag-add-btn")
                        .role("button")
                        .label("Add tag")
                        .px(8.0)
                        .py(3.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.submit_new_tag();
                })
                .child(text("Add").font(small_button).color(palette.fg_muted)),
        );
    tags_section = tags_section.child(tag_add_row);
    panel = panel.child(tags_section);

    // Custom frontmatter properties (BTreeMap gives deterministic sorted keys).
    let custom_keys: Vec<String> = doc
        .frontmatter
        .extra
        .keys()
        .filter(|key| key.as_str() != "tags")
        .cloned()
        .collect();
    for key in custom_keys {
        let value = doc.frontmatter.extra.get(&key).cloned().unwrap_or_default();
        let dotted_style = TextStyle::new(11.0, 550.0).family(Family::Mono);
        let mut r = row()
            .key(format!("prop-row-{key}"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(
                el().key(format!("prop-key-{key}"))
                    .w(120.0)
                    .min_w(0.0)
                    .clip_x()
                    .child(
                        text(key.clone())
                            .font(key_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
            );
        let value_key = key.clone();
        if value.contains('\n') {
            r = r.child(
                el().key(format!("prop-val-{key}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .clip_x()
                    .child(
                        text("multi-line value · read-only")
                            .font(muted_style)
                            .color(palette.fg_subtle)
                            .truncate(),
                    ),
            );
        } else if let Some(editor) = doc.properties.editors.get(&key) {
            let id_edit = key.clone();
            let id_chg = key.clone();
            let focus_token = format!("prop-{key}");
            let change_token = focus_token.clone();
            let input = text_input(editor, input_style)
                .key(format!("prop-val-{key}"))
                .label(format!("Property {key}"))
                .grow(1.0)
                .min_w(0.0)
                .px(6.0)
                .py(3.0)
                .color(palette.fg)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
                    app.doc
                        .as_mut()
                        .and_then(|d| d.properties.editors.get_mut(&id_edit))
                }))
                .on_focus_change(move |app: &mut RainApp, focused, _tx| {
                    if focused {
                        app.code_lang_picker = None;
                        if let Some(doc) = app.doc.as_mut() {
                            doc.begin_interactive_edit(&focus_token);
                        }
                    }
                })
                .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                    handle_property_input_key(app, ev, tx)
                })
                .on_input_change(move |app: &mut RainApp, _tx| {
                    if let Some(doc) = app.doc.as_mut() {
                        let Some(new_value) = doc
                            .properties
                            .editors
                            .get(&id_chg)
                            .map(|editor| editor.text.clone())
                        else {
                            return;
                        };
                        doc.commit_interactive_edit(&change_token);
                        if doc.frontmatter.extra.get(&id_chg).map(String::as_str)
                            != Some(new_value.as_str())
                        {
                            doc.frontmatter.extra.insert(id_chg.clone(), new_value);
                            doc.mark_dirty();
                        }
                        doc.properties.error = None;
                    }
                });
            r = r.child(input);
        } else {
            r = r.child(
                el().key(format!("prop-val-{key}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .clip_x()
                    .child(
                        text(value)
                            .font(dotted_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
            );
        }
        let delete_key = value_key;
        r = r.child(
            el().key(format!("prop-del-{key}"))
                .role("button")
                .label(format!("Delete property {key}"))
                .w(22.0)
                .h(22.0)
                .radius(4.0)
                .hover(palette.surface_hover)
                .center()
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(doc) = app.doc.as_mut() {
                        remove_page_property(doc, &delete_key);
                        doc.properties.error = None;
                    }
                })
                .child(
                    text("×")
                        .font(TextStyle::new(12.0, 600.0).family(Family::Sans))
                        .color(palette.fg_subtle),
                ),
        );
        panel = panel.child(r);
    }

    // Inline "+ Add property" form.
    if doc.properties.adding {
        let add_row = row()
            .key("prop-add-row")
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(
                text_input(&doc.properties.new_key, input_style)
                    .key("prop-new-key")
                    .label("Property key")
                    .grow(1.0)
                    .min_w(0.0)
                    .px(6.0)
                    .py(3.0)
                    .color(palette.fg)
                    .placeholder("key", palette.fg_subtle)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                        app.doc.as_mut().map(|d| &mut d.properties.new_key)
                    }))
                    .on_input_change(|app: &mut RainApp, _tx| {
                        if let Some(doc) = app.doc.as_mut() {
                            doc.properties.error = None;
                        }
                    })
                    .on_submit(|app: &mut RainApp, _tx| {
                        app.submit_new_property();
                    }),
            )
            .child(
                text_input(&doc.properties.new_value, input_style)
                    .key("prop-new-val")
                    .label("Property value")
                    .grow(1.0)
                    .min_w(0.0)
                    .px(6.0)
                    .py(3.0)
                    .color(palette.fg)
                    .placeholder("value", palette.fg_subtle)
                    .caret(palette.accent, palette.sel)
                    .single_line()
                    .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                        app.doc.as_mut().map(|d| &mut d.properties.new_value)
                    }))
                    .on_input_change(|app: &mut RainApp, _tx| {
                        if let Some(doc) = app.doc.as_mut() {
                            doc.properties.error = None;
                        }
                    })
                    .on_submit(|app: &mut RainApp, _tx| {
                        app.submit_new_property();
                    }),
            )
            .child(
                palette
                    .style_control(
                        el().key("prop-new-submit")
                            .role("button")
                            .label("Add property")
                            .px(8.0)
                            .py(3.0)
                            .fill(palette.accent_soft)
                            .border(1.0, palette.border)
                            .hover(palette.surface_hover),
                    )
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        app.submit_new_property();
                    })
                    .child(text("Add").font(small_button).color(palette.accent)),
            )
            .child(
                el().key("prop-new-cancel")
                    .role("button")
                    .label("Cancel adding property")
                    .px(6.0)
                    .py(3.0)
                    .radius(4.0)
                    .hover(palette.surface_hover)
                    .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                        if let Some(doc) = app.doc.as_mut() {
                            doc.properties.adding = false;
                            doc.properties.error = None;
                        }
                    })
                    .child(text("Cancel").font(small_button).color(palette.fg_subtle)),
            );
        panel = panel.child(add_row);
    } else {
        panel = panel.child(
            el().key("prop-add-btn")
                .role("button")
                .label("Add property")
                .px(4.0)
                .py(3.0)
                .radius(4.0)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(doc) = app.doc.as_mut() {
                        doc.properties.adding = true;
                        doc.properties.error = None;
                    }
                })
                .child(
                    text("+ Add property")
                        .font(small_button)
                        .color(palette.fg_muted),
                ),
        );
    }

    if let Some(err) = &doc.properties.error {
        panel = panel.child(
            el().key("prop-error")
                .w_full()
                .min_w(0.0)
                .child(text(err).font(muted_style).color(palette.danger).wrap()),
        );
    }

    root = root.child(panel);
    root
}

fn handle_property_input_key(app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match ev.key {
        Key::Command('z') => {
            if ev.mods.shift {
                app.redo_active_doc();
            } else {
                app.undo_active_doc();
            }
            true
        }
        _ => false,
    }
}

fn is_editor_list_kind(kind: &EditorBlockKind) -> bool {
    matches!(
        kind,
        EditorBlockKind::Bullet | EditorBlockKind::Numbered | EditorBlockKind::Todo { .. }
    )
}

fn editorial_block_spacing(
    kind: &EditorBlockKind,
    idx: usize,
    prev_kind: Option<&EditorBlockKind>,
    next_kind: Option<&EditorBlockKind>,
) -> (f32, f32) {
    match kind {
        EditorBlockKind::Heading { level: 1 } => (if idx == 0 { 8.0 } else { 26.0 }, 6.0),
        EditorBlockKind::Heading { level: 2 } => (if idx == 0 { 6.0 } else { 22.0 }, 4.0),
        EditorBlockKind::Heading { level: 3 } => (if idx == 0 { 4.0 } else { 16.0 }, 3.0),
        EditorBlockKind::Heading { .. } => (if idx == 0 { 4.0 } else { 12.0 }, 2.0),
        EditorBlockKind::Paragraph => (4.0, 8.0),
        EditorBlockKind::Bullet | EditorBlockKind::Numbered | EditorBlockKind::Todo { .. } => {
            let prev_is_list = prev_kind.is_some_and(is_editor_list_kind);
            let next_is_list = next_kind.is_some_and(is_editor_list_kind);
            (
                if prev_is_list { 2.0 } else { 6.0 },
                if next_is_list { 2.0 } else { 8.0 },
            )
        }
        EditorBlockKind::Quote
        | EditorBlockKind::Code { .. }
        | EditorBlockKind::Divider
        | EditorBlockKind::Table(_)
        | EditorBlockKind::Image { .. }
        | EditorBlockKind::RawExtension { .. } => (8.0, 10.0),
    }
}

fn pad_block_vertically(inner: El, pt: f32, pb: f32, id: &str) -> El {
    col()
        .key(format!("editor-rhythm-{id}"))
        .w_full()
        .min_w(0.0)
        .pt(pt)
        .pb(pb)
        .child(inner)
}

#[allow(clippy::too_many_arguments)]
fn render_block_row(
    state: &RainApp,
    block: &EditorBlock,
    idx: usize,
    ordinal: u64,
    palette: &ThemePalette,
    typo: &ProseTypography,
    prev_kind: Option<&EditorBlockKind>,
    next_kind: Option<&EditorBlockKind>,
) -> El {
    let indent_px = f32::from(block.indent) * 24.0;
    let id = block.id.clone();
    let selected = state
        .doc
        .as_ref()
        .is_some_and(|doc| doc.is_block_selected(idx));
    let (pt, pb) = editorial_block_spacing(&block.kind, idx, prev_kind, next_kind);
    let is_quote = matches!(block.kind, EditorBlockKind::Quote);

    match &block.kind {
        EditorBlockKind::Image { .. } => pad_block_vertically(
            render_image_block(state, block, palette, indent_px, selected),
            pt,
            pb,
            &id,
        ),
        EditorBlockKind::Divider => {
            let mut divider = el()
                .key(format!("editor-row-{id}"))
                .w_full()
                .pl(indent_px)
                .pt(pt)
                .pb(pb);
            if selected {
                divider = divider
                    .radius(palette.well_radius)
                    .fill(palette.accent_soft);
            }
            divider.child(el().w_full().h(1.0).fill(palette.border_strong))
        }
        EditorBlockKind::Table(table) => pad_block_vertically(
            render_table_block(state, block, table, palette, indent_px, selected),
            pt,
            pb,
            &id,
        ),
        EditorBlockKind::RawExtension {
            kind,
            body,
            raw_edit_open,
        } => pad_block_vertically(
            render_raw_extension_block(
                state,
                block,
                kind,
                body,
                *raw_edit_open,
                EmbedRenderCtx {
                    palette,
                    indent_px,
                    selected,
                },
            ),
            pt,
            pb,
            &id,
        ),
        EditorBlockKind::Code { language } => {
            if language
                .as_deref()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
            {
                return render_mermaid_block(state, block, palette, indent_px, selected);
            }
            let lang_label = language.as_deref().unwrap_or("plain");
            let id_edit = id.clone();
            let id_key = id.clone();
            let id_chg = id.clone();
            let id_paste = id.clone();
            let id_lang = id.clone();
            let id_copy = id.clone();
            let id_focus = id.clone();
            let picker_open = state
                .code_lang_picker
                .as_ref()
                .is_some_and(|picker| picker.block_id == id);
            let copied = state
                .copied_code_block
                .as_ref()
                .is_some_and(|(block, at)| block == &id && at.elapsed() < COPY_FEEDBACK_DURATION);
            let mono_small = TextStyle::new(10.5, 600.0).family(Family::Mono);
            let button_style = TextStyle::new(10.5, 550.0).family(Family::Mono);
            let header = row()
                .key(format!("code-header-{id}"))
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .justify_between()
                .center_y()
                .child(
                    el().key(format!("code-lang-btn-{id}"))
                        .role("button")
                        .label("Change code block language")
                        .min_w(0.0)
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(if picker_open {
                            palette.accent_soft
                        } else {
                            palette.surface
                        })
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                            let opened = app.toggle_code_lang_picker(&id_lang);
                            if opened {
                                tx.focus(format!("code-lang-input-{id_lang}"), false);
                            }
                        })
                        .child(
                            row()
                                .min_w(0.0)
                                .gap(4.0)
                                .center_y()
                                .child(
                                    el().min_w(0.0).clip_x().child(
                                        text(lang_label)
                                            .font(mono_small)
                                            .color(if picker_open {
                                                palette.accent
                                            } else {
                                                palette.fg_subtle
                                            })
                                            .truncate(),
                                    ),
                                )
                                .child(
                                    text("▾")
                                        .font(TextStyle::new(9.0, 600.0).family(Family::Sans))
                                        .color(palette.fg_subtle),
                                ),
                        ),
                )
                .child(
                    el().key(format!("code-copy-btn-{id}"))
                        .role("button")
                        .label("Copy code")
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover)
                        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                            app.copy_code_block(&id_copy, tx);
                            app.code_lang_picker = None;
                        })
                        .child(
                            text(if copied { "Copied" } else { "Copy" })
                                .font(button_style)
                                .color(if copied {
                                    palette.success
                                } else {
                                    palette.fg_muted
                                }),
                        ),
                );
            let mut frame = palette
                .style_well(
                    col()
                        .key(format!("editor-row-{id}"))
                        .w_full()
                        .min_w(0.0)
                        .pl(indent_px + 16.0)
                        .pr(16.0)
                        .py(12.0)
                        .gap(6.0),
                )
                .fill(palette.rich_style.code_block_bg)
                .child(header);
            if selected {
                frame = frame.fill(palette.accent_soft).radius(palette.well_radius);
            }
            if picker_open {
                frame = frame.child(render_code_lang_picker(state, &id, palette));
            }
            pad_block_vertically(
                frame.child(
                    text_input(&block.edit, typo.code)
                        .key(EditorDoc::block_key(&id))
                        .label("Code block")
                        .w_full()
                        .min_w(0.0)
                        .color(palette.fg)
                        .caret(palette.accent, palette.sel)
                        .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
                            app.doc.as_mut().and_then(|d| {
                                d.blocks
                                    .iter_mut()
                                    .find(|b| b.id == id_edit)
                                    .map(|b| &mut b.edit)
                            })
                        }))
                        .on_focus_change(move |app: &mut RainApp, focused, _tx| {
                            if focused
                                && app
                                    .code_lang_picker
                                    .as_ref()
                                    .is_some_and(|picker| picker.block_id != id_focus)
                            {
                                app.code_lang_picker = None;
                            }
                        })
                        .on_input_paste(
                            move |app: &mut RainApp, content: &ClipboardContent, tx: &mut Tx| {
                                app.handle_editor_paste(&id_paste, content, tx)
                            },
                        )
                        .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                            handle_block_key(app, &id_key, ev, tx)
                        })
                        .on_input_change(move |app: &mut RainApp, _tx| {
                            let is_dark = app.effective_is_dark();
                            if let Some(doc) = app.doc.as_mut()
                                && doc.blocks.iter().any(|b| b.id == id_chg)
                            {
                                doc.clear_block_selection();
                                apply_code_highlights(doc, is_dark);
                                doc.mark_dirty();
                            }
                            app.sync_find_matches_after_edit();
                        }),
                ),
                pt,
                pb,
                &id,
            )
        }
        _ => {
            let callout_info = if matches!(block.kind, EditorBlockKind::Quote) {
                parse_callout_prefix(&block.edit.text)
            } else {
                None
            };
            let (style, placeholder) = match &block.kind {
                EditorBlockKind::Heading { level: 1 } => (typo.h1, "Heading 1"),
                EditorBlockKind::Heading { level: 2 } => (typo.h2, "Heading 2"),
                EditorBlockKind::Heading { level: 3 } => (typo.h3, "Heading 3"),
                EditorBlockKind::Heading { .. } => (typo.h4_plus, "Heading"),
                EditorBlockKind::Quote if callout_info.is_some() => (typo.callout, "Callout"),
                EditorBlockKind::Quote => (typo.quote, ""),
                EditorBlockKind::Todo { .. }
                | EditorBlockKind::Bullet
                | EditorBlockKind::Numbered => (typo.list_item, ""),
                _ => (
                    typo.body,
                    if idx == 0 {
                        "Type '/' for commands, '[[' to link..."
                    } else {
                        ""
                    },
                ),
            };

            let id_edit = id.clone();
            let id_focus = id.clone();
            let id_key = id.clone();
            let id_chg = id.clone();
            let id_paste = id.clone();
            let id_toggle = id.clone();

            let text_color = match &block.kind {
                EditorBlockKind::Todo { checked: true } => palette.fg_subtle,
                EditorBlockKind::Quote if callout_info.is_none() => palette.fg_muted,
                _ => palette.fg,
            };

            let input = text_input(&block.edit, style)
                .key(EditorDoc::block_key(&id))
                .label("Block content")
                .grow(1.0)
                .min_w(0.0)
                .py(2.0)
                .color(text_color)
                .placeholder(placeholder, palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .rich_style(palette.rich_style)
                .pill_colors(palette.pill_bg, Some(palette.pill_fg))
                .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
                    app.doc.as_mut().and_then(|d| {
                        d.blocks
                            .iter_mut()
                            .find(|b| b.id == id_edit)
                            .map(|b| &mut b.edit)
                    })
                }))
                .on_pill_press(|app: &mut RainApp, pill_id: &str, _press, _tx| {
                    if let Some(target) = RainApp::wikilink_target_of_pill(pill_id) {
                        let owned = target.to_owned();
                        app.open_or_create_wikilink(&owned);
                        true
                    } else {
                        false
                    }
                })
                .on_focus_change(move |app: &mut RainApp, focused, _tx| {
                    if focused {
                        app.code_lang_picker = None;
                        if let Some(doc) = app.doc.as_mut()
                            && let Some(pos) = doc.blocks.iter().position(|b| b.id == id_focus)
                        {
                            doc.focused_block = pos;
                        }
                    }
                })
                .on_input_paste(
                    move |app: &mut RainApp, content: &ClipboardContent, tx: &mut Tx| {
                        app.handle_editor_paste(&id_paste, content, tx)
                    },
                )
                .on_link(move |app: &mut RainApp, url: &str, _tx: &mut Tx| {
                    app.open_editor_link(url);
                })
                .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                    handle_block_key(app, &id_key, ev, tx)
                })
                .on_input_change(move |app: &mut RainApp, tx| {
                    let mut converted_focus_key = None;
                    let is_dark = app.effective_is_dark();
                    if let Some(doc) = app.doc.as_mut()
                        && let Some(pos) = doc.blocks.iter().position(|b| b.id == id_chg)
                    {
                        doc.clear_block_selection();
                        if check_live_prefix(doc, pos) {
                            apply_code_highlights(doc, is_dark);
                            converted_focus_key = Some(block_focus_key(doc, doc.focused_block));
                        }
                        sync_slash_menu(doc, pos);
                        sync_wikilink_menu(doc, pos);
                        doc.mark_dirty();
                    }
                    if let Some(key) = converted_focus_key {
                        tx.focus(key, false);
                    }
                    app.sync_find_matches_after_edit();
                });

            if let Some(info) = callout_info {
                return render_callout_block(
                    &id, &info, input, palette, indent_px, selected, pt, pb,
                );
            }

            let mut r = row()
                .key(format!("editor-row-{id}"))
                .w_full()
                .min_w(0.0)
                .gap(8.0);
            if is_quote {
                r = r.pl(indent_px + 14.0).pr(14.0).py(10.0);
            } else {
                r = r.pl(indent_px).py(2.0);
            }

            match &block.kind {
                EditorBlockKind::Todo { checked } => {
                    let mark = if *checked { "✓" } else { "" };
                    r = r.child(
                        el().key(format!("todo-check-{id}"))
                            .role("checkbox")
                            .label("Toggle todo")
                            .w(18.0)
                            .h(18.0)
                            .mt(5.0)
                            .radius(palette.checkbox_radius)
                            .fill(if *checked {
                                palette.checkbox_checked_bg
                            } else {
                                palette.surface
                            })
                            .border(
                                1.0,
                                if *checked {
                                    palette.checkbox_checked_bg
                                } else {
                                    palette.border_strong
                                },
                            )
                            .center()
                            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                                if let Some(doc) = app.doc.as_mut()
                                    && let Some(pos) =
                                        doc.blocks.iter().position(|b| b.id == id_toggle)
                                    && toggle_todo_block(doc, pos)
                                {
                                    app.flush_save(false);
                                }
                            })
                            .child(
                                text(mark)
                                    .font(TextStyle::new(11.0, 700.0).family(Family::Sans))
                                    .color(Color::WHITE),
                            ),
                    );
                }
                EditorBlockKind::Bullet => {
                    r = r.child(
                        el().key(format!("bullet-marker-{id}"))
                            .w(18.0)
                            .pt(4.0)
                            .center()
                            .child(text("•").font(typo.list_marker).color(palette.fg_muted)),
                    );
                }
                EditorBlockKind::Numbered => {
                    r = r.child(
                        el().key(format!("num-marker-{id}"))
                            .min_w(22.0)
                            .pt(4.0)
                            .child(
                                text(format!("{ordinal}."))
                                    .font(typo.list_marker)
                                    .color(palette.fg_muted),
                            ),
                    );
                }
                EditorBlockKind::Quote => {
                    let mut bar = el()
                        .key(format!("quote-bar-{id}"))
                        .w(3.0)
                        .min_h(24.0)
                        .radius(2.0)
                        .fill(palette.rich_style.quote_bar);
                    if let Some(bot) = palette.quote_bar_bottom {
                        bar = bar.gradient(palette.rich_style.quote_bar, bot);
                    }
                    r = r.child(bar);
                    if palette.quote_bg.a > 0.0 {
                        r = r.radius(palette.well_radius).fill(palette.quote_bg);
                    }
                }
                _ => {}
            }

            if selected {
                r = r.radius(palette.well_radius).fill(palette.accent_soft);
            }
            pad_block_vertically(r.child(input), pt, pb, &id)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_callout_block(
    id: &str,
    info: &CalloutInfo,
    input: El,
    palette: &ThemePalette,
    indent_px: f32,
    selected: bool,
    pt: f32,
    pb: f32,
) -> El {
    let style = callout_style(info.kind, palette);
    let badge_style = TextStyle::new(10.5, 700.0).family(Family::Sans);
    let title_style = palette.ui_font(11.5, 500.0);
    let custom_title = !info.title.trim().is_empty()
        && !info.title.eq_ignore_ascii_case(info.kind.default_title());

    let mut header = row()
        .key(format!("editor-callout-header-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(icon(info.kind.icon(), 12.0).color(style.bar))
        .child(text(info.kind.label()).font(badge_style).color(style.bar));
    if custom_title {
        header = header.child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(info.title.clone())
                    .font(title_style)
                    .color(palette.fg_muted)
                    .truncate(),
            ),
        );
    } else {
        header = header.child(
            el().key(format!("editor-callout-spacer-{id}"))
                .grow(1.0)
                .min_w(0.0),
        );
    }

    let body = row()
        .key(format!("editor-callout-body-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(input);

    let container = row()
        .key(format!("editor-callout-{id}"))
        .w_full()
        .min_w(0.0)
        .radius(palette.well_radius)
        .fill(style.bg)
        .border(
            if selected { 1.5 } else { 1.0 },
            if selected {
                palette.accent
            } else {
                style.border
            },
        )
        .child(el().w(3.0).min_h(28.0).shrink().fill(style.bar))
        .child(
            col()
                .key(format!("editor-callout-content-{id}"))
                .grow(1.0)
                .min_w(0.0)
                .padding(10.0)
                .gap(5.0)
                .child(header)
                .child(body),
        );

    el().key(format!("editor-callout-wrap-{id}"))
        .w_full()
        .min_w(0.0)
        .pl(indent_px)
        .pt(pt)
        .pb(pb)
        .child(container)
}

fn render_mermaid_block(
    state: &RainApp,
    block: &EditorBlock,
    palette: &ThemePalette,
    indent_px: f32,
    selected: bool,
) -> El {
    let id = block.id.clone();
    let source = block.edit.text.clone();
    let editing = state
        .doc
        .as_ref()
        .is_some_and(|doc| doc.mermaid_edit_blocks.contains(&id));
    let parsed = parse_mermaid(&source);
    let copied = state
        .copied_code_block
        .as_ref()
        .is_some_and(|(block, at)| block == &id && at.elapsed() < COPY_FEEDBACK_DURATION);
    let mono_badge = TextStyle::new(10.5, 600.0).family(Family::Mono);
    let button_style = TextStyle::new(10.5, 550.0).family(Family::Mono);

    let kind_label = match &parsed {
        Ok(diagram) => diagram.kind_label(),
        Err(_) => "Error",
    };
    let toggle_id = id.clone();
    let focus_id = id.clone();
    let toggle_btn = el()
        .key(format!("mermaid-edit-toggle-{id}"))
        .role("button")
        .label(if editing {
            "Done editing Mermaid diagram"
        } else {
            "Edit Mermaid diagram"
        })
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(if editing {
            palette.accent_soft
        } else {
            palette.surface
        })
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
            let now_editing = if let Some(doc) = app.doc.as_mut() {
                if doc.mermaid_edit_blocks.contains(&toggle_id) {
                    doc.mermaid_edit_blocks.remove(&toggle_id);
                    false
                } else {
                    doc.mermaid_edit_blocks.insert(toggle_id.clone());
                    true
                }
            } else {
                false
            };
            app.code_lang_picker = None;
            if now_editing {
                tx.focus(EditorDoc::block_key(&focus_id), false);
            }
        })
        .child(
            text(if editing { "Done" } else { "Edit" })
                .font(button_style)
                .color(if editing {
                    palette.accent
                } else {
                    palette.fg_muted
                }),
        );

    let copy_id = id.clone();
    let copy_btn = el()
        .key(format!("code-copy-btn-{id}"))
        .role("button")
        .label("Copy Mermaid source")
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
            app.copy_code_block(&copy_id, tx);
            app.code_lang_picker = None;
        })
        .child(
            text(if copied { "Copied" } else { "Copy" })
                .font(button_style)
                .color(if copied {
                    palette.success
                } else {
                    palette.fg_muted
                }),
        );

    let header = row()
        .key(format!("mermaid-header-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .key(format!("mermaid-badges-{id}"))
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(
                    el().key(format!("mermaid-badge-{id}"))
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(palette.accent_soft)
                        .border(1.0, palette.accent)
                        .child(text("MERMAID").font(mono_badge).color(palette.accent)),
                )
                .child(
                    el().key(format!("mermaid-kind-{id}"))
                        .min_w(0.0)
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .child(
                            text(kind_label)
                                .key(format!("mermaid-kind-text-{id}"))
                                .font(button_style)
                                .color(if parsed.is_ok() {
                                    palette.fg_muted
                                } else {
                                    palette.warning
                                })
                                .truncate(),
                        ),
                ),
        )
        .child(
            row()
                .key(format!("mermaid-actions-{id}"))
                .gap(6.0)
                .center_y()
                .child(toggle_btn)
                .child(copy_btn),
        );

    let mut card = col()
        .key(format!("editor-row-{id}"))
        .w_full()
        .min_w(0.0)
        .pl(indent_px)
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(palette.well_radius)
        .fill(palette.surface)
        .border(1.0, palette.border);
    if selected {
        card = card.fill(palette.accent_soft).border(1.0, palette.accent);
    }
    card = card.child(header);

    if editing {
        let id_edit = id.clone();
        let id_key = id.clone();
        let id_paste = id.clone();
        let id_chg = id.clone();
        card = card.child(
            text_input(
                &block.edit,
                TextStyle::new(12.5, 400.0).family(Family::Mono),
            )
            .key(EditorDoc::block_key(&id))
            .label("Mermaid source")
            .w_full()
            .min_w(0.0)
            .color(palette.fg)
            .caret(palette.accent, palette.sel)
            .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
                app.doc.as_mut().and_then(|doc| {
                    doc.blocks
                        .iter_mut()
                        .find(|b| b.id == id_edit)
                        .map(|b| &mut b.edit)
                })
            }))
            .on_focus_change(move |app: &mut RainApp, focused, _tx| {
                if focused {
                    app.code_lang_picker = None;
                }
            })
            .on_input_paste(
                move |app: &mut RainApp, content: &ClipboardContent, tx: &mut Tx| {
                    app.handle_editor_paste(&id_paste, content, tx)
                },
            )
            .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                handle_block_key(app, &id_key, ev, tx)
            })
            .on_input_change(move |app: &mut RainApp, _tx| {
                let is_dark = app.effective_is_dark();
                if let Some(doc) = app.doc.as_mut()
                    && doc.blocks.iter().any(|b| b.id == id_chg)
                {
                    doc.clear_block_selection();
                    apply_code_highlights(doc, is_dark);
                    doc.mark_dirty();
                }
                app.sync_find_matches_after_edit();
            }),
        );
    }

    match parsed {
        Ok(_) => {
            card = card.child(crate::ui::mermaid_render::view(
                &source,
                &format!("mermaid-diagram-{id}"),
                palette,
            ));
        }
        Err(message) => {
            card = card.child(render_mermaid_error(&message, &source, &id, palette));
        }
    }
    card
}

fn render_mermaid_error(message: &str, source: &str, id: &str, palette: &ThemePalette) -> El {
    let edit_id = id.to_owned();
    let button_style = TextStyle::new(10.5, 550.0).family(Family::Mono);
    let edit_btn = el()
        .key(format!("mermaid-edit-source-{id}"))
        .role("button")
        .label("Edit Mermaid source")
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
            if let Some(doc) = app.doc.as_mut() {
                doc.mermaid_edit_blocks.insert(edit_id.clone());
            }
            app.code_lang_picker = None;
            tx.focus(EditorDoc::block_key(&edit_id), false);
        })
        .child(
            text("Edit source")
                .font(button_style)
                .color(palette.fg_muted),
        );

    col()
        .key(format!("mermaid-error-{id}"))
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(palette.warning_soft)
        .border(1.0, palette.warning)
        .child(
            row()
                .key(format!("mermaid-error-head-{id}"))
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .justify_between()
                .center_y()
                .child(
                    text("Mermaid diagram error")
                        .key(format!("mermaid-error-title-{id}"))
                        .font(palette.ui_font(12.0, 650.0))
                        .color(palette.fg)
                        .truncate(),
                )
                .child(edit_btn),
        )
        .child(
            text(message.to_owned())
                .key(format!("mermaid-error-message-{id}"))
                .font(palette.ui_font(11.5, 450.0))
                .color(palette.fg_muted)
                .wrap(),
        )
        .child(
            el().key(format!("mermaid-raw-{id}"))
                .w_full()
                .min_w(0.0)
                .padding(8.0)
                .radius(6.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .child(
                    text(source.to_owned())
                        .key(format!("mermaid-raw-text-{id}"))
                        .font(TextStyle::new(11.5, 420.0).family(Family::Mono))
                        .color(palette.fg_muted)
                        .wrap(),
                ),
        )
}
struct EmbedRenderCtx<'a> {
    palette: &'a ThemePalette,
    indent_px: f32,
    selected: bool,
}

fn render_raw_extension_block(
    state: &RainApp,
    block: &EditorBlock,
    kind: &str,
    body: &str,
    raw_edit_open: bool,
    ctx: EmbedRenderCtx<'_>,
) -> El {
    if kind == "rain-sheet" || kind == "rain-query" {
        return render_live_embed(state, block, kind, body, raw_edit_open, ctx);
    }
    let EmbedRenderCtx {
        palette,
        indent_px,
        selected,
    } = ctx;
    let id = block.id.clone();
    let mono_label = TextStyle::new(11.0, 600.0).family(Family::Mono);
    let button_style = TextStyle::new(10.5, 550.0).family(Family::Mono);
    let mono_body = TextStyle::new(12.0, 400.0).family(Family::Mono);

    let toggle_id = id.clone();
    let focus_id = id.clone();
    let toggle_btn = el()
        .key(format!("raw-ext-toggle-{id}"))
        .role("button")
        .label(if raw_edit_open {
            "Finish editing raw block"
        } else {
            "Edit raw block"
        })
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(if raw_edit_open {
            palette.accent_soft
        } else {
            palette.surface
        })
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
            let opened = if let Some(doc) = app.doc.as_mut()
                && let Some(pos) = doc.blocks.iter().position(|b| b.id == toggle_id)
                && toggle_raw_edit(doc, pos)
            {
                matches!(
                    &doc.blocks[pos].kind,
                    EditorBlockKind::RawExtension {
                        raw_edit_open: true,
                        ..
                    }
                )
            } else {
                false
            };
            if opened {
                tx.focus(format!("raw-ext-input-{focus_id}"), false);
            }
        })
        .child(
            text(if raw_edit_open { "Done" } else { "Edit" })
                .font(button_style)
                .color(if raw_edit_open {
                    palette.accent
                } else {
                    palette.fg_muted
                }),
        );

    let delete_id = id.clone();
    let delete_btn = el()
        .key(format!("raw-ext-delete-{id}"))
        .role("button")
        .label("Remove raw block")
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.remove_image_block(&delete_id);
        })
        .child(text("Remove").font(button_style).color(palette.fg_muted));

    let header = row()
        .key(format!("raw-ext-header-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(text(kind).font(mono_label).color(palette.accent).truncate())
        .child(el().grow(1.0).min_w(0.0))
        .child(toggle_btn)
        .child(delete_btn);

    let mut card = palette.style_well(
        col()
            .key(format!("editor-row-{id}"))
            .w_full()
            .min_w(0.0)
            .pl(indent_px + 12.0)
            .pr(12.0)
            .py(8.0)
            .gap(6.0),
    );
    if selected {
        card = card.fill(palette.accent_soft).radius(palette.well_radius);
    }
    card = card.child(header);

    if raw_edit_open {
        card = card.child(raw_extension_input(block, mono_body, palette));
    } else {
        card = card.child(
            text(body)
                .font(mono_body)
                .color(palette.fg_muted)
                .w_full()
                .min_w(0.0)
                .wrap(),
        );
    }
    card
}

fn render_table_block(
    _state: &RainApp,
    block: &EditorBlock,
    table: &EditableTable,
    palette: &ThemePalette,
    indent_px: f32,
    selected: bool,
) -> El {
    let id = block.id.clone();
    let cols = table.headers.len().max(1);
    let name_style = TextStyle::new(11.0, 600.0).family(Family::Mono);
    let button_style = TextStyle::new(10.5, 550.0).family(Family::Mono);
    let fallback = TextEdit::new("");

    let add_row_id = id.clone();
    let add_row_btn = el()
        .key(format!("table-add-row-{id}"))
        .role("button")
        .label("Add table row")
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            if let Some(doc) = app.doc.as_mut()
                && let Some(pos) = doc.blocks.iter().position(|b| b.id == add_row_id)
            {
                table_add_row(doc, pos);
            }
        })
        .child(text("+ Row").font(button_style).color(palette.fg_muted));

    let add_col_id = id.clone();
    let add_col_btn = el()
        .key(format!("table-add-col-{id}"))
        .role("button")
        .label("Add table column")
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            if let Some(doc) = app.doc.as_mut()
                && let Some(pos) = doc.blocks.iter().position(|b| b.id == add_col_id)
            {
                table_add_column(doc, pos);
            }
        })
        .child(text("+ Col").font(button_style).color(palette.fg_muted));

    let delete_id = id.clone();
    let delete_btn = el()
        .key(format!("table-delete-{id}"))
        .role("button")
        .label("Delete table")
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .hover(palette.surface_hover)
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.remove_image_block(&delete_id);
        })
        .child(text("Delete").font(button_style).color(palette.fg_muted));

    let toolbar = row()
        .key(format!("table-toolbar-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .px(8.0)
        .py(5.0)
        .child(text("Table").font(name_style).color(palette.accent))
        .child(el().grow(1.0).min_w(0.0))
        .child(add_row_btn)
        .child(add_col_btn)
        .child(delete_btn);

    let mut header_row = row()
        .key(format!("table-hdr-row-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .px(8.0)
        .py(5.0);
    for c in 0..cols {
        let header_edit = table.headers.get(c).unwrap_or(&fallback);
        let input = table_cell_input(
            &id,
            format!("table-hdr-{id}-{c}"),
            format!("Table column {} header", c + 1),
            header_edit,
            true,
            None,
            c,
            palette,
        );
        let align = table.alignments.get(c).copied().unwrap_or(TableAlign::None);
        let align_id = id.clone();
        let align_btn = el()
            .key(format!("table-align-{id}-{c}"))
            .role("button")
            .label(format!("Cycle alignment for column {}", c + 1))
            .px(5.0)
            .py(2.0)
            .radius(4.0)
            .fill(palette.well)
            .border(1.0, palette.border)
            .hover(palette.surface_hover)
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                if let Some(doc) = app.doc.as_mut()
                    && let Some(pos) = doc.blocks.iter().position(|b| b.id == align_id)
                {
                    table_cycle_alignment(doc, pos, c);
                }
            })
            .child(
                text(table_align_glyph(align))
                    .font(button_style)
                    .color(palette.fg_muted),
            );
        let mut controls = row().min_w(0.0).gap(2.0).center_y().child(align_btn);
        if cols > 1 {
            let del_id = id.clone();
            controls = controls.child(
                el().key(format!("table-del-col-{id}-{c}"))
                    .role("button")
                    .label(format!("Remove table column {}", c + 1))
                    .px(4.0)
                    .py(2.0)
                    .radius(4.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        if let Some(doc) = app.doc.as_mut()
                            && let Some(pos) = doc.blocks.iter().position(|b| b.id == del_id)
                        {
                            table_remove_column(doc, pos, c);
                        }
                    })
                    .child(text("×").font(button_style).color(palette.fg_muted)),
            );
        }
        header_row = header_row.child(
            col()
                .key(format!("table-hdr-cell-{id}-{c}"))
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(input)
                .child(controls),
        );
    }
    header_row = header_row.child(el().w(18.0));

    let mut card = col()
        .key(format!("table-card-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(0.0)
        .radius(palette.well_radius)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .child(toolbar)
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(header_row);
    if selected {
        card = card.fill(palette.accent_soft);
    }

    if !table.rows.is_empty() {
        card = card.child(el().w_full().h(1.0).fill(palette.border));
    }
    for r in 0..table.rows.len() {
        let mut body_row = row()
            .key(format!("table-row-{id}-{r}"))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .px(8.0)
            .py(4.0);
        for c in 0..cols {
            let cell_edit = table
                .rows
                .get(r)
                .and_then(|row| row.get(c))
                .unwrap_or(&fallback);
            let input = table_cell_input(
                &id,
                format!("table-cell-{id}-{r}-{c}"),
                format!("Table cell row {} column {}", r + 1, c + 1),
                cell_edit,
                false,
                Some(r),
                c,
                palette,
            );
            body_row = body_row.child(
                col()
                    .key(format!("table-cell-wrap-{id}-{r}-{c}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .child(input),
            );
        }
        let del_id = id.clone();
        body_row = body_row.child(
            el().key(format!("table-del-row-{id}-{r}"))
                .role("button")
                .label(format!("Remove table row {}", r + 1))
                .px(4.0)
                .py(2.0)
                .radius(4.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    if let Some(doc) = app.doc.as_mut()
                        && let Some(pos) = doc.blocks.iter().position(|b| b.id == del_id)
                    {
                        table_remove_row(doc, pos, r);
                    }
                })
                .child(text("×").font(button_style).color(palette.fg_muted)),
        );
        card = card.child(body_row);
    }

    col()
        .key(format!("editor-table-{id}"))
        .w_full()
        .min_w(0.0)
        .pl(indent_px)
        .child(card)
}

fn table_align_glyph(align: TableAlign) -> &'static str {
    match align {
        TableAlign::None => "·",
        TableAlign::Left => "←",
        TableAlign::Center => "↔",
        TableAlign::Right => "→",
    }
}

#[allow(clippy::too_many_arguments)]
fn table_cell_input(
    block_id: &str,
    key: String,
    label: String,
    edit: &TextEdit,
    header: bool,
    row: Option<usize>,
    col: usize,
    palette: &ThemePalette,
) -> El {
    let id_edit = block_id.to_owned();
    let id_focus = block_id.to_owned();
    let id_key = block_id.to_owned();
    let id_paste = block_id.to_owned();
    let focus_key = key.clone();
    let change_key = key.clone();
    let style = if header {
        palette.ui_font(12.5, 600.0)
    } else {
        palette.ui_font(13.0, 450.0)
    };
    text_input(edit, style)
        .key(key)
        .label(label)
        .w_full()
        .min_w(0.0)
        .px(6.0)
        .py(3.0)
        .color(palette.fg)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
            app.doc.as_mut().and_then(|d| {
                d.blocks
                    .iter_mut()
                    .find(|b| b.id == id_edit)
                    .and_then(|b| match &mut b.kind {
                        EditorBlockKind::Table(t) => {
                            if header {
                                t.headers.get_mut(col)
                            } else {
                                t.rows
                                    .get_mut(row.unwrap_or(0))
                                    .and_then(|r| r.get_mut(col))
                            }
                        }
                        _ => None,
                    })
            })
        }))
        .on_focus_change(move |app: &mut RainApp, focused, _tx| {
            if focused {
                app.code_lang_picker = None;
                if let Some(doc) = app.doc.as_mut() {
                    if let Some(pos) = doc.blocks.iter().position(|b| b.id == id_focus) {
                        doc.focused_block = pos;
                    }
                    doc.begin_interactive_edit(&focus_key);
                }
            }
        })
        .on_input_paste(
            move |app: &mut RainApp, content: &ClipboardContent, _tx: &mut Tx| {
                app.handle_table_cell_paste(&id_paste, header, row, col, content)
            },
        )
        .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_table_cell_key(app, &id_key, row, col, ev, tx)
        })
        .on_input_change(move |app: &mut RainApp, _tx| {
            if let Some(doc) = app.doc.as_mut() {
                doc.clear_block_selection();
                doc.commit_interactive_edit(&change_key);
                doc.mark_dirty();
            }
            app.sync_find_matches_after_edit();
        })
}

fn handle_table_cell_key(
    app: &mut RainApp,
    block_id: &str,
    row: Option<usize>,
    col: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    match ev.key {
        Key::Command('z') => {
            if ev.mods.shift {
                app.redo_active_doc();
            } else {
                app.undo_active_doc();
            }
            true
        }
        Key::Tab => {
            let Some(doc) = app.doc.as_ref() else {
                return true;
            };
            let Some(block) = doc.blocks.iter().find(|b| b.id == block_id) else {
                return true;
            };
            let EditorBlockKind::Table(table) = &block.kind else {
                return true;
            };
            let cols = table.headers.len();
            if cols == 0 {
                return true;
            }
            let current = match row {
                None => col,
                Some(r) => cols + r * cols + col,
            };
            let total = cols + table.rows.len() * cols;
            let delta = if ev.mods.shift { -1 } else { 1 };
            let next = current as isize + delta;
            if next < 0 || next as usize >= total {
                return true;
            }
            let idx = next as usize;
            let target = if idx < cols {
                format!("table-hdr-{block_id}-{idx}")
            } else {
                let rem = idx - cols;
                format!("table-cell-{block_id}-{}-{}", rem / cols, rem % cols)
            };
            tx.focus(target, false);
            true
        }
        _ => false,
    }
}

fn block_focus_key(doc: &EditorDoc, idx: usize) -> String {
    let block = &doc.blocks[idx];
    match &block.kind {
        EditorBlockKind::Table(_) => format!("table-hdr-{}-0", block.id),
        EditorBlockKind::RawExtension {
            raw_edit_open: true,
            ..
        } => format!("raw-ext-input-{}", block.id),
        _ => EditorDoc::block_key(&block.id),
    }
}

fn raw_extension_input(block: &EditorBlock, mono_body: TextStyle, palette: &ThemePalette) -> El {
    let id = block.id.clone();
    let id_edit = id.clone();
    let id_focus = id.clone();
    let id_key = id.clone();
    let id_chg = id.clone();
    let input_key = format!("raw-ext-input-{id}");
    let focus_key = input_key.clone();
    let change_key = input_key.clone();
    text_input(&block.edit, mono_body)
        .key(input_key)
        .label("Raw block content")
        .w_full()
        .min_w(0.0)
        .color(palette.fg)
        .caret(palette.accent, palette.sel)
        .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
            app.doc.as_mut().and_then(|d| {
                d.blocks
                    .iter_mut()
                    .find(|b| b.id == id_edit)
                    .map(|b| &mut b.edit)
            })
        }))
        .on_focus_change(move |app: &mut RainApp, focused, _tx| {
            if focused {
                app.code_lang_picker = None;
                if let Some(doc) = app.doc.as_mut() {
                    if let Some(pos) = doc.blocks.iter().position(|b| b.id == id_focus) {
                        doc.focused_block = pos;
                    }
                    doc.begin_interactive_edit(&focus_key);
                }
            }
        })
        .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, _tx: &mut Tx| {
            handle_raw_ext_key(app, &id_key, ev)
        })
        .on_input_change(move |app: &mut RainApp, _tx| {
            if let Some(doc) = app.doc.as_mut()
                && let Some(pos) = doc.blocks.iter().position(|b| b.id == id_chg)
            {
                doc.clear_block_selection();
                doc.commit_interactive_edit(&change_key);
                sync_raw_extension_body(doc, pos);
                doc.mark_dirty();
            }
            app.sync_find_matches_after_edit();
        })
}

fn render_live_embed(
    state: &RainApp,
    block: &EditorBlock,
    kind: &str,
    body: &str,
    raw_edit_open: bool,
    ctx: EmbedRenderCtx<'_>,
) -> El {
    let EmbedRenderCtx {
        palette,
        indent_px,
        selected,
    } = ctx;
    let id = block.id.clone();
    let badge_style = TextStyle::new(10.0, 700.0).family(Family::Mono);
    let info_style = TextStyle::new(11.0, 450.0).family(Family::Mono);
    let button_style = TextStyle::new(10.5, 550.0).family(Family::Mono);
    let mono_body = TextStyle::new(12.0, 400.0).family(Family::Mono);

    let parsed_sheet = if kind == "rain-sheet" {
        parse_rain_sheet_spec(body).ok()
    } else {
        None
    };
    let badge_label = if kind == "rain-sheet" {
        "SHEET"
    } else {
        "QUERY"
    };
    let badge = palette
        .style_control(
            el().px(5.0)
                .py(1.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.border),
        )
        .child(text(badge_label).font(badge_style).color(palette.accent));

    let info_text = if kind == "rain-sheet" {
        match &parsed_sheet {
            Some(spec) => {
                let mut label = spec.path.as_str().to_owned();
                if let Some(sheet) = &spec.sheet {
                    label.push_str(" · ");
                    label.push_str(sheet);
                }
                if let Some(range) = &spec.range {
                    label.push(' ');
                    label.push_str(range);
                }
                label
            }
            None => "Configure path, sheet, range".to_owned(),
        }
    } else {
        match state.query_embeds.get(&id) {
            Some(QueryEmbedState::Loaded { rows, .. }) => {
                let count = rows.len();
                format!("{count} match{}", if count == 1 { "" } else { "es" })
            }
            Some(QueryEmbedState::Error(_)) => "Query error".to_owned(),
            Some(QueryEmbedState::Loading) | None => "Loading...".to_owned(),
        }
    };

    let mut header = row()
        .key(format!("embed-header-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(badge)
        .child(
            el().grow(1.0).min_w(0.0).clip_x().child(
                text(info_text)
                    .font(info_style)
                    .color(palette.fg_muted)
                    .truncate(),
            ),
        );

    if kind == "rain-sheet" {
        let open_path = parsed_sheet.as_ref().map(|spec| spec.path.clone());
        let open_btn = palette
            .style_control(
                el().key(format!("embed-sheet-open-{id}"))
                    .role("button")
                    .label("Open Spreadsheet")
                    .px(6.0)
                    .py(2.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover),
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                if let Some(path) = open_path.clone() {
                    app.open_spreadsheet(path);
                }
            })
            .child(text("Open").font(button_style).color(palette.accent));
        header = header.child(open_btn);
    }

    let toggle_id = id.clone();
    let focus_id = id.clone();
    let toggle_btn = palette
        .style_control(
            el().key(format!("raw-edit-toggle-{id}"))
                .role("button")
                .label(if raw_edit_open {
                    "Finish editing embedded block"
                } else {
                    "Edit embedded block"
                })
                .px(6.0)
                .py(2.0)
                .fill(if raw_edit_open {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(move |app: &mut RainApp, tx: &mut Tx| {
            let mut opened = false;
            let mut closed = false;
            if let Some(doc) = app.doc.as_mut()
                && let Some(pos) = doc.blocks.iter().position(|b| b.id == toggle_id)
            {
                let was_open = matches!(
                    &doc.blocks[pos].kind,
                    EditorBlockKind::RawExtension {
                        raw_edit_open: true,
                        ..
                    }
                );
                if toggle_raw_edit(doc, pos)
                    && let EditorBlockKind::RawExtension { raw_edit_open, .. } =
                        &doc.blocks[pos].kind
                {
                    if *raw_edit_open {
                        opened = true;
                    } else if was_open {
                        sync_raw_extension_body(doc, pos);
                        closed = true;
                    }
                }
            }
            if opened {
                tx.focus(format!("raw-ext-input-{focus_id}"), false);
            }
            if closed {
                app.flush_save(false);
                app.refresh_live_embeds();
            }
        })
        .child(
            text(if raw_edit_open { "Done" } else { "Edit" })
                .font(button_style)
                .color(if raw_edit_open {
                    palette.accent
                } else {
                    palette.fg_muted
                }),
        );
    header = header.child(toggle_btn);

    let delete_id = id.clone();
    let delete_btn = palette
        .style_control(
            el().key(format!("raw-ext-delete-{id}"))
                .role("button")
                .label("Remove embedded block")
                .px(6.0)
                .py(2.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.remove_image_block(&delete_id);
        })
        .child(text("Remove").font(button_style).color(palette.fg_muted));
    header = header.child(delete_btn);

    let mut card = palette.style_well(
        col()
            .key(format!("editor-row-{id}"))
            .w_full()
            .min_w(0.0)
            .pl(indent_px + 12.0)
            .pr(12.0)
            .py(8.0)
            .gap(6.0),
    );
    if selected {
        card = card.fill(palette.accent_soft).radius(palette.well_radius);
    }
    card = card.child(header);

    if raw_edit_open {
        card = card.child(raw_extension_input(block, mono_body, palette));
    } else if kind == "rain-sheet" {
        card = card.child(render_sheet_embed_body(state, &id, palette));
    } else {
        card = card.child(render_query_embed_body(state, &id, palette));
    }
    card
}

fn render_sheet_embed_body(state: &RainApp, id: &str, palette: &ThemePalette) -> El {
    let msg_style = palette.ui_font(11.5, 450.0);
    let header_style = TextStyle::new(10.0, 650.0).family(Family::Mono);
    let cell_style = palette.ui_font(11.5, 450.0);
    let outer = col()
        .key(format!("embed-sheet-card-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    match state.sheet_embeds.get(id) {
        Some(SheetEmbedState::Loaded { columns, rows, .. })
            if !rows.is_empty() && !columns.is_empty() =>
        {
            let mut table = col()
                .w_full()
                .min_w(0.0)
                .gap(0.0)
                .radius(palette.well_radius)
                .fill(palette.surface)
                .border(1.0, palette.border);
            let mut header = row().w_full().min_w(0.0).gap(0.0).fill(palette.well);
            for column in columns {
                header = header.child(
                    el().grow(1.0).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                        text(column)
                            .font(header_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
                );
            }
            table = table.child(header);
            const MAX_EMBED_ROWS: usize = 50;
            for cell_row in rows.iter().take(MAX_EMBED_ROWS) {
                table = table.child(el().w_full().h(1.0).fill(palette.border));
                let mut body_row = row().w_full().min_w(0.0).gap(0.0);
                for index in 0..columns.len() {
                    let value = cell_row.get(index).map(String::as_str).unwrap_or("");
                    let shown = if value.is_empty() { " " } else { value };
                    body_row = body_row.child(
                        el().grow(1.0)
                            .min_w(0.0)
                            .clip_x()
                            .px(6.0)
                            .py(3.0)
                            .child(text(shown).font(cell_style).color(palette.fg).truncate()),
                    );
                }
                table = table.child(body_row);
            }
            if rows.len() > MAX_EMBED_ROWS {
                table = table.child(el().w_full().h(1.0).fill(palette.border));
                table = table.child(
                    el().w_full().min_w(0.0).px(6.0).py(3.0).child(
                        text(format!("… {} more rows", rows.len() - MAX_EMBED_ROWS))
                            .font(msg_style)
                            .color(palette.fg_subtle)
                            .truncate(),
                    ),
                );
            }
            outer.child(table)
        }
        Some(SheetEmbedState::Loaded { sheet_name, .. }) => outer.child(
            text(format!("No data in {sheet_name}."))
                .font(msg_style)
                .color(palette.fg_subtle)
                .w_full()
                .min_w(0.0)
                .wrap(),
        ),
        Some(SheetEmbedState::Error(message)) => outer.child(
            text(message)
                .font(msg_style)
                .color(palette.danger)
                .w_full()
                .min_w(0.0)
                .wrap(),
        ),
        Some(SheetEmbedState::Loading) | None => outer.child(
            text("Loading spreadsheet...")
                .font(msg_style)
                .color(palette.fg_subtle)
                .truncate(),
        ),
    }
}

fn query_row_property(row: &rain_core::PageQueryRow, key: &str) -> Option<String> {
    row.properties
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.clone())
}

fn render_query_embed_body(state: &RainApp, id: &str, palette: &ThemePalette) -> El {
    let msg_style = palette.ui_font(11.5, 450.0);
    let header_style = TextStyle::new(10.0, 650.0).family(Family::Mono);
    let cell_style = palette.ui_font(11.5, 450.0);
    let title_style = palette.ui_font(11.5, 550.0);
    let outer = col()
        .key(format!("embed-query-card-{id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    match state.query_embeds.get(id) {
        Some(QueryEmbedState::Loaded {
            columns,
            rows,
            rollups,
            rollup_ops,
        }) if !rows.is_empty() => {
            let extra_columns: Vec<&String> = columns
                .iter()
                .filter(|column| {
                    !column.eq_ignore_ascii_case("title") && !column.eq_ignore_ascii_case("tags")
                })
                .collect();
            let mut table = col()
                .w_full()
                .min_w(0.0)
                .gap(0.0)
                .radius(palette.well_radius)
                .fill(palette.surface)
                .border(1.0, palette.border);
            let mut header = row().w_full().min_w(0.0).gap(0.0).fill(palette.well);
            header = header.child(
                el().grow(1.4).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                    text("Page")
                        .font(header_style)
                        .color(palette.fg_muted)
                        .truncate(),
                ),
            );
            for column in &extra_columns {
                header = header.child(
                    el().grow(1.0).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                        text(column.as_str())
                            .font(header_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
                );
            }
            header = header.child(
                el().grow(1.0).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                    text("Tags")
                        .font(header_style)
                        .color(palette.fg_muted)
                        .truncate(),
                ),
            );
            table = table.child(header);
            for (index, result) in rows.iter().enumerate() {
                table = table.child(el().w_full().h(1.0).fill(palette.border));
                let target = result.path.as_str().to_owned();
                let title = result.title.clone();
                let mut row_el = row()
                    .key(format!("embed-query-row-{id}-{index}"))
                    .role("button")
                    .label(format!("Open {title}"))
                    .w_full()
                    .min_w(0.0)
                    .gap(0.0)
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_page(&target);
                    });
                row_el = row_el.child(
                    el().grow(1.4).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                        text(&result.title)
                            .font(title_style)
                            .color(palette.accent)
                            .truncate(),
                    ),
                );
                for column in &extra_columns {
                    let value = query_row_property(result, column);
                    let shown = value
                        .as_deref()
                        .filter(|value| !value.is_empty())
                        .unwrap_or("—");
                    row_el = row_el.child(
                        el().grow(1.0).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                            text(shown)
                                .font(cell_style)
                                .color(palette.fg_muted)
                                .truncate(),
                        ),
                    );
                }
                let tags = if result.tags.is_empty() {
                    "—".to_owned()
                } else {
                    result.tags.join(", ")
                };
                row_el = row_el.child(
                    el().grow(1.0).min_w(0.0).clip_x().px(6.0).py(3.0).child(
                        text(tags)
                            .font(cell_style)
                            .color(palette.fg_muted)
                            .truncate(),
                    ),
                );
                table = table.child(row_el);
            }
            if !rollups.is_empty() {
                table = table.child(el().w_full().h(1.0).fill(palette.border));
                let mut footer = row()
                    .key(format!("embed-query-rollup-{id}"))
                    .w_full()
                    .min_w(0.0)
                    .gap(0.0)
                    .px(6.0)
                    .py(3.0)
                    .fill(palette.well);
                for (index, (column, value)) in rollups.iter().enumerate() {
                    let label = rollup_ops
                        .get(column)
                        .map(|op| op.label())
                        .map_or_else(String::new, |label| format!("{label} "));
                    footer = footer.child(
                        el().key(format!("embed-query-rollup-{id}-{index}"))
                            .grow(1.0)
                            .min_w(0.0)
                            .clip_x()
                            .child(
                                text(format!("{label}{column} {value}"))
                                    .font(cell_style)
                                    .color(palette.fg_muted)
                                    .truncate(),
                            ),
                    );
                }
                table = table.child(footer);
            }
            outer.child(table)
        }
        Some(QueryEmbedState::Loaded { .. }) => outer.child(
            text("No matching pages.")
                .font(msg_style)
                .color(palette.fg_subtle)
                .w_full()
                .min_w(0.0)
                .wrap(),
        ),
        Some(QueryEmbedState::Error(message)) => outer.child(
            text(message)
                .font(msg_style)
                .color(palette.danger)
                .w_full()
                .min_w(0.0)
                .wrap(),
        ),
        Some(QueryEmbedState::Loading) | None => outer.child(
            text("Running query...")
                .font(msg_style)
                .color(palette.fg_subtle)
                .truncate(),
        ),
    }
}

fn handle_raw_ext_key(app: &mut RainApp, _block_id: &str, ev: &KeyEvent) -> bool {
    match ev.key {
        Key::Command('z') => {
            if ev.mods.shift {
                app.redo_active_doc();
            } else {
                app.undo_active_doc();
            }
            true
        }
        _ => false,
    }
}

fn render_image_block(
    state: &RainApp,
    block: &EditorBlock,
    palette: &ThemePalette,
    indent_px: f32,
    selected: bool,
) -> El {
    let EditorBlockKind::Image { url, .. } = &block.kind else {
        return el();
    };
    let id = block.id.clone();
    let resolved = state
        .doc
        .as_ref()
        .and_then(|doc| resolve_attachment_path(&doc.path, url));
    let key_str = resolved.as_ref().map(|p| p.as_str().to_owned());
    let image_state = key_str
        .as_ref()
        .and_then(|key| state.loaded_images.get(key));

    let small_style = palette.ui_font(11.5, 450.0);
    let path_style = TextStyle::new(11.0, 450.0).family(Family::Mono);
    let caption_style = palette.ui_font(13.0, 400.0);

    let mut frame = col()
        .key(format!("editor-image-{id}"))
        .w_full()
        .min_w(0.0)
        .pl(indent_px + 10.0)
        .pr(10.0)
        .py(10.0)
        .gap(6.0)
        .radius(palette.well_radius)
        .fill(palette.surface)
        .border(1.0, palette.border);
    if selected {
        frame = frame.fill(palette.accent_soft);
    }

    let visual = match image_state {
        Some(AttachmentImageState::Ready(img)) => {
            if let Some(error) = img.error() {
                el().w_full().min_h(48.0).center().child(
                    text(format!("Could not decode image: {error}"))
                        .font(small_style)
                        .color(palette.danger)
                        .w_full()
                        .wrap(),
                )
            } else {
                el().key(format!("editor-image-pixels-{id}"))
                    .w_full()
                    .max_h(420.0)
                    .min_h(80.0)
                    .radius(6.0)
                    .pixels_fit(img.pixels(), SurfaceFit::Fit)
            }
        }
        Some(AttachmentImageState::Loading) => el()
            .key(format!("editor-image-loading-{id}"))
            .w_full()
            .min_h(48.0)
            .center()
            .child(
                text("Loading image...")
                    .font(small_style)
                    .color(palette.fg_subtle),
            ),
        Some(AttachmentImageState::Error(message)) => el().w_full().min_h(48.0).center().child(
            text(format!("Image unavailable: {message}"))
                .font(small_style)
                .color(palette.danger)
                .w_full()
                .wrap(),
        ),
        None => {
            let label = if resolved.is_some() {
                "Loading image...".to_owned()
            } else if url.trim().is_empty() {
                "Drop an image, paste from clipboard, or add a URL in Markdown".to_owned()
            } else {
                format!("Image unavailable: {}", url.trim())
            };
            el().key(format!("editor-image-placeholder-{id}"))
                .w_full()
                .min_h(48.0)
                .center()
                .child(
                    text(label)
                        .font(small_style)
                        .color(palette.fg_subtle)
                        .w_full()
                        .wrap(),
                )
        }
    };
    frame = frame.child(visual);

    let id_edit = id.clone();
    let id_focus = id.clone();
    let id_key = id.clone();
    let id_chg = id.clone();
    let id_paste = id.clone();
    let input = text_input(&block.edit, caption_style)
        .key(EditorDoc::block_key(&id))
        .label("Image caption")
        .w_full()
        .min_w(0.0)
        .color(palette.fg)
        .placeholder("Add a caption", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
            app.doc.as_mut().and_then(|d| {
                d.blocks
                    .iter_mut()
                    .find(|b| b.id == id_edit)
                    .map(|b| &mut b.edit)
            })
        }))
        .on_focus_change(move |app: &mut RainApp, focused, _tx| {
            if focused {
                app.code_lang_picker = None;
                if let Some(doc) = app.doc.as_mut()
                    && let Some(pos) = doc.blocks.iter().position(|b| b.id == id_focus)
                {
                    doc.focused_block = pos;
                }
            }
        })
        .on_input_paste(
            move |app: &mut RainApp, content: &ClipboardContent, tx: &mut Tx| {
                app.handle_editor_paste(&id_paste, content, tx)
            },
        )
        .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_block_key(app, &id_key, ev, tx)
        })
        .on_input_change(move |app: &mut RainApp, _tx| {
            if let Some(doc) = app.doc.as_mut()
                && let Some(pos) = doc.blocks.iter().position(|b| b.id == id_chg)
            {
                doc.clear_block_selection();
                let text_value = doc.blocks[pos].edit.text.clone();
                if let EditorBlockKind::Image { alt, .. } = &mut doc.blocks[pos].kind {
                    *alt = text_value;
                }
                doc.mark_dirty();
            }
            app.sync_find_matches_after_edit();
        });
    frame = frame.child(input);

    let label_text = resolved
        .as_ref()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_else(|| url.trim().to_owned());
    let mut left = row().grow(1.0).min_w(0.0).gap(6.0).center_y();
    if let Some(path) = resolved.clone() {
        let open_path = path.clone();
        left = left.child(
            el().key(format!("editor-image-open-{id}"))
                .role("button")
                .label("Open attachment")
                .px(7.0)
                .py(2.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.open_attachment(open_path.clone());
                })
                .child(text("Open").font(small_style).color(palette.fg_muted)),
        );
    }
    left = left.child(
        el().grow(1.0).min_w(0.0).clip_x().child(
            text(label_text)
                .font(path_style)
                .color(palette.fg_subtle)
                .truncate(),
        ),
    );
    let id_remove = id.clone();
    let meta = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .justify_between()
        .child(left)
        .child(
            el().key(format!("editor-image-remove-{id}"))
                .role("button")
                .label("Remove image")
                .px(7.0)
                .py(2.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.remove_image_block(&id_remove);
                })
                .child(text("Remove").font(small_style).color(palette.fg_muted)),
        );
    frame.child(meta)
}
fn render_code_lang_picker(state: &RainApp, block_id: &str, palette: &ThemePalette) -> El {
    let Some(picker) = state
        .code_lang_picker
        .as_ref()
        .filter(|picker| picker.block_id == block_id)
    else {
        return col();
    };
    let query = picker.input.text.trim();
    let filtered = filter_code_languages(query);
    let input_id = block_id.to_owned();
    let input_key_id = block_id.to_owned();
    let current_language = state
        .doc
        .as_ref()
        .and_then(|doc| doc.blocks.iter().find(|b| b.id == block_id))
        .and_then(|block| match &block.kind {
            EditorBlockKind::Code { language } => language.clone(),
            _ => None,
        });
    let input_style = TextStyle::new(12.0, 450.0).family(Family::Mono);
    let option_style = TextStyle::new(11.0, 500.0).family(Family::Mono);
    let hint_style = TextStyle::new(11.0, 450.0).family(Family::Sans);

    let mut panel = col()
        .key(format!("code-lang-picker-{block_id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(8.0)
        .radius(6.0)
        .fill(palette.surface)
        .border(1.0, palette.border);

    panel = panel.child(
        text_input(&picker.input, input_style)
            .key(format!("code-lang-input-{block_id}"))
            .label("Code language")
            .w_full()
            .min_w(0.0)
            .color(palette.fg)
            .placeholder("Type a language (e.g. rust)", palette.fg_subtle)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit_opt(edit_access_opt(move |app: &mut RainApp| {
                app.code_lang_picker
                    .as_mut()
                    .filter(|picker| picker.block_id == input_id)
                    .map(|picker| &mut picker.input)
            }))
            .on_input_key(move |app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                handle_code_lang_key(app, &input_key_id, ev, tx)
            })
            .on_input_change(|app: &mut RainApp, _tx| {
                if let Some(picker) = app.code_lang_picker.as_mut() {
                    picker.selected = 0;
                }
            }),
    );

    if filtered.is_empty() {
        panel = panel.child(
            text(format!("Press Enter to use \"{query}\""))
                .font(hint_style)
                .color(palette.fg_muted),
        );
    } else {
        let mut grid = row()
            .key(format!("code-lang-options-{block_id}"))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .flex_wrap();
        let selected_idx = picker.selected.min(filtered.len().saturating_sub(1));
        for (idx, lang) in filtered.iter().enumerate() {
            let chosen = (*lang).to_owned();
            let target = block_id.to_owned();
            let is_current = current_language
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(lang));
            let is_selected = idx == selected_idx;
            grid = grid.child(
                el().key(format!("code-lang-opt-{lang}"))
                    .role("button")
                    .label(format!("Use {lang}"))
                    .px(7.0)
                    .py(3.0)
                    .radius(4.0)
                    .fill(if is_current {
                        palette.accent_soft
                    } else if is_selected {
                        palette.surface_hover
                    } else {
                        palette.well
                    })
                    .border(1.0, palette.border)
                    .hover(palette.surface_hover)
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        app.set_code_block_language(&target, &chosen);
                        tx.blur();
                    })
                    .child(text(*lang).font(option_style).color(if is_current {
                        palette.accent
                    } else {
                        palette.fg_muted
                    })),
            );
        }
        panel = panel.child(grid);
    }
    panel
}

fn handle_code_lang_key(app: &mut RainApp, block_id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !app
        .code_lang_picker
        .as_ref()
        .is_some_and(|picker| picker.block_id == block_id)
    {
        return false;
    }
    match ev.key {
        Key::Escape => {
            app.code_lang_picker = None;
            tx.blur();
            true
        }
        Key::Enter => {
            let query = app
                .code_lang_picker
                .as_ref()
                .map(|picker| picker.input.text.trim().to_owned())
                .unwrap_or_default();
            let selected = app
                .code_lang_picker
                .as_ref()
                .map_or(0, |picker| picker.selected);
            let filtered = filter_code_languages(&query);
            let chosen = if !query.is_empty() {
                query
            } else if filtered.is_empty() {
                "plain".to_owned()
            } else {
                filtered[selected.min(filtered.len() - 1)].to_owned()
            };
            app.set_code_block_language(block_id, &chosen);
            tx.blur();
            true
        }
        Key::Down => {
            if let Some(picker) = app.code_lang_picker.as_mut() {
                let count = filter_code_languages(&picker.input.text).len();
                if count > 0 {
                    picker.selected = (picker.selected + 1) % count;
                }
            }
            true
        }
        Key::Up => {
            if let Some(picker) = app.code_lang_picker.as_mut() {
                let count = filter_code_languages(&picker.input.text).len();
                if count > 0 {
                    picker.selected = if picker.selected == 0 {
                        count - 1
                    } else {
                        picker.selected - 1
                    };
                }
            }
            true
        }
        _ => false,
    }
}

fn render_link_popover(popover: &LinkPopoverState, palette: &ThemePalette) -> El {
    let input_style = palette.ui_font(12.5, 450.0);
    let button_style = palette.ui_font(12.0, 500.0);
    let error_style = palette.ui_font(11.5, 450.0);

    let mut panel = palette.style_modal(
        col()
            .key("editor-link-popover")
            .w(320.0)
            .min_w(0.0)
            .padding(8.0)
            .gap(6.0),
    );

    panel = panel.child(
        text_input(&popover.label, input_style)
            .key("editor-link-label-input")
            .label("Link label")
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(4.0)
            .color(palette.fg)
            .placeholder("Display text (optional)", palette.fg_subtle)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                app.link_popover.as_mut().map(|p| &mut p.label)
            }))
            .on_input_change(|app: &mut RainApp, _tx| {
                if let Some(popover) = app.link_popover.as_mut() {
                    popover.error = None;
                }
            })
            .on_input_key(|app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                handle_link_popover_key(app, ev, tx)
            }),
    );
    panel = panel.child(
        text_input(&popover.url, input_style)
            .key("editor-link-url-input")
            .label("Link URL")
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(4.0)
            .color(palette.fg)
            .placeholder("https://example.com", palette.fg_subtle)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit_opt(edit_access_opt(|app: &mut RainApp| {
                app.link_popover.as_mut().map(|p| &mut p.url)
            }))
            .on_input_change(|app: &mut RainApp, _tx| {
                if let Some(popover) = app.link_popover.as_mut() {
                    popover.error = None;
                }
            })
            .on_input_key(|app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx| {
                handle_link_popover_key(app, ev, tx)
            }),
    );
    if let Some(error) = popover.error.as_deref() {
        panel = panel.child(
            text(error)
                .key("editor-link-error")
                .font(error_style)
                .color(palette.danger)
                .w_full()
                .min_w(0.0)
                .wrap(),
        );
    }

    let mut actions = row().w_full().min_w(0.0).gap(6.0).justify_end().center_y();
    if popover.editing_existing {
        actions = actions.child(
            el().key("editor-link-remove-btn")
                .role("button")
                .label("Remove link")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    let _ = app.remove_link_popover(tx);
                })
                .child(text("Remove").font(button_style).color(palette.fg_muted)),
        );
    }
    actions = actions
        .child(
            el().key("editor-link-cancel-btn")
                .role("button")
                .label("Cancel")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.cancel_link_popover(tx);
                })
                .child(text("Cancel").font(button_style).color(palette.fg_muted)),
        )
        .child(
            el().key("editor-link-apply-btn")
                .role("button")
                .label("Apply link")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.accent)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    let _ = app.apply_link_popover(tx);
                })
                .child(text("Apply").font(button_style).color(palette.accent)),
        );
    panel.child(actions)
}

fn handle_link_popover_key(app: &mut RainApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if app.link_popover.is_none() {
        return false;
    }
    match ev.key {
        Key::Escape => {
            app.cancel_link_popover(tx);
            true
        }
        Key::Enter => {
            let _ = app.apply_link_popover(tx);
            true
        }
        _ => false,
    }
}

fn render_slash_menu(query: &str, selected: usize, palette: &ThemePalette) -> El {
    let cmds = SlashCommand::filter(query);
    let label_style = TextStyle::new(13.0, 500.0).family(Family::Sans);
    let hint_style = TextStyle::new(11.5, 450.0).family(Family::Mono);

    let mut menu = palette.style_modal(col().key("slash-menu").w(280.0).padding(6.0).gap(2.0));

    if cmds.is_empty() {
        menu = menu.child(
            el().px(8.0).py(6.0).child(
                text("No commands")
                    .font(label_style)
                    .color(palette.fg_subtle),
            ),
        );
    } else {
        for (i, cmd) in cmds.iter().enumerate() {
            let is_sel = i == selected.min(cmds.len() - 1);
            let chosen = *cmd;
            menu = menu.child(
                palette
                    .style_nav_item(
                        row()
                            .key(format!("slash-item-{}", cmd.label()))
                            .role("button")
                            .w_full()
                            .px(8.0)
                            .py(5.0)
                            .justify_between()
                            .center_y(),
                        is_sel,
                    )
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        if let Some(doc) = app.doc.as_mut()
                            && apply_slash_command(doc, chosen)
                        {
                            let key = block_focus_key(doc, doc.focused_block);
                            tx.focus(key, false);
                        }
                    })
                    .child(text(cmd.label()).font(label_style).color(palette.fg))
                    .child(text(cmd.hint()).font(hint_style).color(palette.fg_subtle)),
            );
        }
    }
    menu
}

fn wikilink_candidates(state: &RainApp, query: &str) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    let page_slots = if state.spreadsheets.is_empty() { 8 } else { 6 };
    let mut out: Vec<String> = state
        .pages
        .iter()
        .filter(|p| {
            q.is_empty()
                || p.title.to_ascii_lowercase().contains(&q)
                || p.path.as_str().to_ascii_lowercase().contains(&q)
        })
        .take(page_slots)
        .map(|p| p.title.clone())
        .collect();
    let remaining = 8usize.saturating_sub(out.len());
    for sheet in state
        .spreadsheets
        .iter()
        .filter(|s| {
            q.is_empty()
                || s.path.file_stem().to_ascii_lowercase().contains(&q)
                || s.path.as_str().to_ascii_lowercase().contains(&q)
        })
        .take(remaining)
    {
        out.push(format!("{}.sheet", sheet.path.file_stem()));
    }
    if out.is_empty() && !query.trim().is_empty() {
        out.push(query.trim().to_owned());
    }
    out
}

fn render_wikilink_menu(candidates: &[String], selected: usize, palette: &ThemePalette) -> El {
    let label_style = TextStyle::new(13.0, 500.0).family(Family::Sans);
    let mut menu = palette.style_modal(col().key("wikilink-menu").w(280.0).padding(6.0).gap(2.0));

    if candidates.is_empty() {
        menu = menu.child(
            el().px(8.0)
                .py(6.0)
                .child(text("No pages").font(label_style).color(palette.fg_subtle)),
        );
    } else {
        for (i, target) in candidates.iter().enumerate() {
            let is_sel = i == selected.min(candidates.len() - 1);
            let t = target.clone();
            menu = menu.child(
                palette
                    .style_nav_item(
                        row()
                            .key(format!("wikilink-item-{i}"))
                            .role("button")
                            .w_full()
                            .px(8.0)
                            .py(5.0),
                        is_sel,
                    )
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        if let Some(doc) = app.doc.as_mut()
                            && apply_wikilink_selection(doc, &t)
                        {
                            let focus_id = doc.blocks[doc.focused_block].id.clone();
                            tx.focus(EditorDoc::block_key(&focus_id), false);
                        }
                    })
                    .child(text(target).font(label_style).color(palette.fg)),
            );
        }
    }
    menu
}

fn handle_block_key(app: &mut RainApp, block_id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(pos) = app
        .doc
        .as_ref()
        .and_then(|d| d.blocks.iter().position(|b| b.id == block_id))
    else {
        return false;
    };

    let cmd_char = match &ev.key {
        Key::Command(c) => Some(c.to_ascii_lowercase()),
        Key::Text(t) if ev.mods.cmd && t.chars().count() == 1 => {
            t.chars().next().map(|c| c.to_ascii_lowercase())
        }
        _ => None,
    };

    // 0. Cross-block selection shortcuts and extension.
    if cmd_char == Some('a')
        && ev.mods.shift
        && !ev.mods.alt
        && !ev.mods.ctrl
        && app.doc.as_mut().is_some_and(select_all_blocks)
    {
        return true;
    }

    let block_range = app.doc.as_ref().and_then(|doc| {
        let block = doc.blocks.get(pos)?;
        let (start, end) = block.edit.range();
        Some((start, end, block.edit.text.len()))
    });
    let extend_up = ev.key == Key::Up
        && ev.mods.shift
        && !ev.mods.alt
        && !ev.mods.ctrl
        && block_range.is_some_and(|(start, end, _)| ev.mods.cmd || (start == 0 && end == 0));
    let extend_down = ev.key == Key::Down
        && ev.mods.shift
        && !ev.mods.alt
        && !ev.mods.ctrl
        && block_range.is_some_and(|(start, end, len)| ev.mods.cmd || (start == len && end == len));
    if extend_up || extend_down {
        let delta = if extend_up { -1 } else { 1 };
        if let Some(doc) = app.doc.as_mut()
            && let Some(next_idx) = extend_block_selection(doc, delta)
        {
            if let Some(block) = doc.blocks.get(next_idx)
                && block.is_text_editable()
            {
                tx.focus(EditorDoc::block_key(&block.id), false);
            }
            return true;
        }
        return false;
    }

    if app
        .doc
        .as_ref()
        .is_some_and(|doc| doc.selected_blocks.is_some())
    {
        if ev.key == Key::Escape && !ev.mods.cmd && !ev.mods.alt && !ev.mods.ctrl {
            if let Some(doc) = app.doc.as_mut() {
                doc.clear_block_selection();
            }
            return true;
        }
        if ev.key == Key::Tab && !ev.mods.cmd && !ev.mods.alt && !ev.mods.ctrl {
            let delta = if ev.mods.shift { -1 } else { 1 };
            app.indent_selected_editor_blocks(delta);
            return true;
        }
        if ev.mods.cmd && !ev.mods.alt && !ev.mods.ctrl && !ev.mods.shift {
            if cmd_char == Some('c') {
                app.copy_selected_editor_blocks(tx);
                return true;
            }
            if cmd_char == Some('x') {
                app.copy_selected_editor_blocks(tx);
                app.delete_selected_editor_blocks(tx);
                return true;
            }
        }
        if (ev.key == Key::Backspace || ev.key == Key::Delete)
            && !ev.mods.cmd
            && !ev.mods.alt
            && !ev.mods.ctrl
        {
            app.delete_selected_editor_blocks(tx);
            return true;
        }
        // Any other edit or typing dismisses the block selection and edits normally.
        if let Some(doc) = app.doc.as_mut() {
            doc.clear_block_selection();
        }
    }

    // 1. Slash menu keyboard navigation
    if let Some(menu) = app
        .doc
        .as_ref()
        .and_then(|d| d.slash_menu.as_ref())
        .filter(|m| m.block_idx == pos)
        .cloned()
    {
        let cmds = SlashCommand::filter(&menu.query);
        match ev.key {
            Key::Escape => {
                if let Some(doc) = app.doc.as_mut() {
                    doc.slash_menu = None;
                }
                return true;
            }
            Key::Down if !cmds.is_empty() => {
                if let Some(m) = app.doc.as_mut().and_then(|d| d.slash_menu.as_mut()) {
                    m.selected = (m.selected + 1) % cmds.len();
                }
                return true;
            }
            Key::Up if !cmds.is_empty() => {
                if let Some(m) = app.doc.as_mut().and_then(|d| d.slash_menu.as_mut()) {
                    m.selected = if m.selected == 0 {
                        cmds.len() - 1
                    } else {
                        m.selected - 1
                    };
                }
                return true;
            }
            Key::Enter if !cmds.is_empty() => {
                let chosen = cmds[menu.selected.min(cmds.len() - 1)];
                if let Some(doc) = app.doc.as_mut()
                    && apply_slash_command(doc, chosen)
                {
                    let key = block_focus_key(doc, doc.focused_block);
                    tx.focus(key, false);
                }
                return true;
            }
            _ => {}
        }
    }

    // 2. Wikilink menu keyboard navigation
    if let Some(menu) = app
        .doc
        .as_ref()
        .and_then(|d| d.wikilink_menu.as_ref())
        .filter(|m| m.block_idx == pos)
        .cloned()
    {
        let cands = wikilink_candidates(app, &menu.query);
        match ev.key {
            Key::Escape => {
                if let Some(doc) = app.doc.as_mut() {
                    doc.wikilink_menu = None;
                }
                return true;
            }
            Key::Down if !cands.is_empty() => {
                if let Some(m) = app.doc.as_mut().and_then(|d| d.wikilink_menu.as_mut()) {
                    m.selected = (m.selected + 1) % cands.len();
                }
                return true;
            }
            Key::Up if !cands.is_empty() => {
                if let Some(m) = app.doc.as_mut().and_then(|d| d.wikilink_menu.as_mut()) {
                    m.selected = if m.selected == 0 {
                        cands.len() - 1
                    } else {
                        m.selected - 1
                    };
                }
                return true;
            }
            Key::Enter if !cands.is_empty() => {
                let target = cands[menu.selected.min(cands.len() - 1)].clone();
                if let Some(doc) = app.doc.as_mut()
                    && apply_wikilink_selection(doc, &target)
                {
                    let focus_id = doc.blocks[doc.focused_block].id.clone();
                    tx.focus(EditorDoc::block_key(&focus_id), false);
                }
                return true;
            }
            _ => {}
        }
    }

    // 3. Inline formatting shortcuts (Cmd+B/I/E/Shift+X)
    if let Some(doc) = app.doc.as_mut()
        && let Some(block) = doc.blocks.get_mut(pos)
        && !matches!(block.kind, EditorBlockKind::Code { .. })
        && apply_inline_shortcut(&mut block.edit, ev)
    {
        doc.mark_dirty();
        return true;
    }

    // 4. Block-level keys
    match ev.key {
        Key::Command('z') => {
            if ev.mods.shift {
                app.redo_active_doc()
            } else {
                app.undo_active_doc()
            }
        }
        Key::Enter if ev.mods.cmd => {
            if let Some(doc) = app.doc.as_mut()
                && toggle_todo_block(doc, pos)
            {
                app.flush_save(false);
                return true;
            }
            false
        }
        Key::Enter if !ev.mods.shift => {
            let is_code = app
                .doc
                .as_ref()
                .and_then(|d| d.blocks.get(pos))
                .is_some_and(|b| matches!(b.kind, EditorBlockKind::Code { .. }));
            if is_code {
                return false;
            }
            if let Some(doc) = app.doc.as_mut() {
                let next_idx = split_block_on_enter(doc, pos);
                let next_id = doc.blocks[next_idx].id.clone();
                tx.focus(EditorDoc::block_key(&next_id), false);
                return true;
            }
            false
        }
        Key::Tab => {
            let delta = if ev.mods.shift { -1 } else { 1 };
            if let Some(doc) = app.doc.as_mut() {
                indent_block(doc, pos, delta);
                return true;
            }
            false
        }
        Key::Backspace => {
            if let Some(doc) = app.doc.as_mut()
                && let Some(next_idx) = backspace_at_start(doc, pos)
            {
                let next_id = doc.blocks[next_idx].id.clone();
                tx.focus(EditorDoc::block_key(&next_id), false);
                return true;
            }
            false
        }
        Key::Up if ev.mods.cmd && ev.mods.alt => {
            if let Some(doc) = app.doc.as_mut()
                && let Some(next_idx) = reorder_block(doc, pos, -1)
            {
                let next_id = doc.blocks[next_idx].id.clone();
                tx.focus(EditorDoc::block_key(&next_id), false);
                return true;
            }
            false
        }
        Key::Down if ev.mods.cmd && ev.mods.alt => {
            if let Some(doc) = app.doc.as_mut()
                && let Some(next_idx) = reorder_block(doc, pos, 1)
            {
                let next_id = doc.blocks[next_idx].id.clone();
                tx.focus(EditorDoc::block_key(&next_id), false);
                return true;
            }
            false
        }
        Key::Up => {
            if let Some(doc) = app.doc.as_mut()
                && let Some(target_idx) = (0..pos).rev().find(|&i| doc.blocks[i].is_text_editable())
            {
                let target_id = doc.blocks[target_idx].id.clone();
                doc.focused_block = target_idx;
                tx.focus(EditorDoc::block_key(&target_id), false);
                return true;
            }
            false
        }
        Key::Down => {
            if let Some(doc) = app.doc.as_mut()
                && let Some(target_idx) =
                    (pos + 1..doc.blocks.len()).find(|&i| doc.blocks[i].is_text_editable())
            {
                let target_id = doc.blocks[target_idx].id.clone();
                doc.focused_block = target_idx;
                tx.focus(EditorDoc::block_key(&target_id), false);
                return true;
            }
            false
        }
        _ => false,
    }
}
