//! Collapsible right-hand inspector panel: Backlinks, Outgoing Links, and Page Outline.

use rain_core::{Backlink, OutgoingLink, PagePath, VaultItemPath};
use rune::{Color, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::{RainApp, RightPanelTab, TITLEBAR_HEIGHT, WindowChrome};
use crate::editor::model::EditorDoc;
pub use crate::editor::model::{OutlineItem, extract_page_outline};
use crate::ui::theme::ThemePalette;

/// Cached backlinks and outgoing links for the active page.
#[derive(Clone, Debug, Default)]
pub struct BacklinksState {
    pub for_path: Option<PagePath>,
    pub for_item: Option<VaultItemPath>,
    pub backlinks: Vec<Backlink>,
    pub outgoing: Vec<OutgoingLink>,
}

fn tab_button(
    palette: &ThemePalette,
    key: &'static str,
    label: String,
    active: bool,
    tab: RightPanelTab,
) -> El {
    let font = palette.ui_font(12.0, if active { 620.0 } else { 540.0 });
    palette
        .style_control(
            el().key(key)
                .role("tab")
                .label(label.clone())
                .focusable(true)
                .press_on_return()
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .min_h(26.0)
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
                )
                .hover(palette.surface_hover),
        )
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.right_panel_tab = tab;
        })
        .child(
            el().w_full().min_w(0.0).clip_x().center().child(
                text(label)
                    .font(font)
                    .color(if active { palette.fg } else { palette.fg_muted })
                    .truncate(),
            ),
        )
}

fn backlinks_content(state: &RainApp, palette: &ThemePalette) -> El {
    let header_style = palette.ui_font(12.0, 650.0);
    let title_style = palette.ui_font(13.0, 550.0);
    let snippet_style = palette.ui_font(11.5, 400.0);

    let mut content = col()
        .key("inspector-backlinks-content")
        .w_full()
        .min_w(0.0)
        .gap(14.0);

    // Incoming Backlinks
    let mut incoming_col = col()
        .key("backlinks-incoming")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            text(format!("Backlinks ({})", state.backlinks.backlinks.len()))
                .font(header_style)
                .color(palette.fg_muted),
        );
    if state.backlinks.backlinks.is_empty() {
        incoming_col = incoming_col.child(
            text("No incoming backlinks.")
                .font(snippet_style)
                .color(palette.fg_subtle),
        );
    } else {
        for (i, bl) in state.backlinks.backlinks.iter().enumerate() {
            let src = bl.source_path.as_str().to_owned();
            let block_idx = bl.block_index;
            incoming_col = incoming_col.child(
                palette
                    .style_well(
                        col()
                            .key(format!("backlink-item-{i}"))
                            .role("button")
                            .label(bl.source_title.clone())
                            .w_full()
                            .min_w(0.0)
                            .padding(8.0)
                            .gap(3.0),
                    )
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.open_page_at_block(&src, block_idx);
                    })
                    .child(
                        text(&bl.source_title)
                            .font(title_style)
                            .color(palette.accent)
                            .truncate(),
                    )
                    .child(
                        text(&bl.snippet)
                            .font(snippet_style)
                            .color(palette.fg_muted)
                            .wrap(),
                    ),
            );
        }
    }

    // Outgoing Links
    let mut outgoing_col = col()
        .key("backlinks-outgoing")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            text(format!("Outgoing ({})", state.backlinks.outgoing.len()))
                .font(header_style)
                .color(palette.fg_muted),
        );
    if state.backlinks.outgoing.is_empty() {
        outgoing_col = outgoing_col.child(
            text("No outgoing links.")
                .font(snippet_style)
                .color(palette.fg_subtle),
        );
    } else {
        for (i, link) in state.backlinks.outgoing.iter().enumerate() {
            let target_raw = link.target_raw.clone();
            let resolved = link.resolved_path.clone();
            let resolved_sheet = link.resolved_spreadsheet_path.clone();
            let is_resolved = resolved.is_some() || resolved_sheet.is_some();
            outgoing_col = outgoing_col.child(
                palette
                    .style_well(
                        row()
                            .key(format!("outgoing-item-{i}"))
                            .role("button")
                            .label(format!("[[{}]]", link.target_raw))
                            .w_full()
                            .min_w(0.0)
                            .padding(7.0)
                            .gap(6.0)
                            .justify_between()
                            .center_y(),
                    )
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        if let Some(ref p) = resolved {
                            app.open_page(p.as_str());
                        } else if let Some(ref sheet) = resolved_sheet {
                            app.open_spreadsheet(sheet.clone());
                        } else {
                            app.open_or_create_wikilink(&target_raw);
                        }
                    })
                    .child(
                        el().grow(1.0).min_w(0.0).clip_x().child(
                            text(format!("[[{}]]", link.target_raw))
                                .font(title_style)
                                .color(if is_resolved {
                                    palette.accent
                                } else {
                                    palette.fg_muted
                                })
                                .truncate(),
                        ),
                    )
                    .child(
                        text(if is_resolved { "Open" } else { "+ Create" })
                            .font(snippet_style)
                            .color(if is_resolved {
                                palette.fg_subtle
                            } else {
                                palette.accent
                            }),
                    ),
            );
        }
    }

    content = content.child(incoming_col).child(outgoing_col);
    content
}

fn outline_content(state: &RainApp, palette: &ThemePalette, items: &[OutlineItem]) -> El {
    let snippet_style = palette.ui_font(11.5, 400.0);
    let mut outline_col = col()
        .key("inspector-outline-content")
        .w_full()
        .min_w(0.0)
        .gap(2.0);

    let Some(doc) = state.doc.as_ref() else {
        return outline_col.child(
            el().key("outline-empty").w_full().py(16.0).center().child(
                text("No headings in this page yet")
                    .font(snippet_style)
                    .color(palette.fg_subtle),
            ),
        );
    };
    if items.is_empty() {
        return outline_col.child(
            el().key("outline-empty").w_full().py(16.0).center().child(
                text("No headings in this page yet")
                    .font(snippet_style)
                    .color(palette.fg_subtle),
            ),
        );
    }

    for item in items {
        let active = doc.focused_block == item.block_index;
        let indent = f32::from(item.level.saturating_sub(1)) * 10.0;
        let title_style = palette.ui_font(12.5, if active { 620.0 } else { 500.0 });
        let block_id = item.block_id.clone();
        let block_index = item.block_index;
        let label = format!("{} (heading {})", item.title, item.level);
        outline_col = outline_col.child(
            el().key(format!("outline-item-{}", item.block_id))
                .role("button")
                .label(label)
                .focusable(true)
                .press_on_return()
                .w_full()
                .min_w(0.0)
                .pl(6.0 + indent)
                .pr(6.0)
                .py(4.0)
                .min_h(26.0)
                .gap(4.0)
                .center_y()
                .radius(palette.control_radius)
                .fill(if active {
                    palette.accent_soft
                } else {
                    Color::TRANSPARENT
                })
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                    let block_id = block_id.clone();
                    if let Some(doc) = app.doc.as_mut() {
                        if block_index < doc.blocks.len() && doc.blocks[block_index].id == block_id
                        {
                            doc.focused_block = block_index;
                        } else if let Some(pos) =
                            doc.blocks.iter().position(|block| block.id == block_id)
                        {
                            doc.focused_block = pos;
                        }
                    }
                    let key = EditorDoc::block_key(&block_id);
                    tx.focus(key.clone(), false);
                    tx.scroll_into_view_in("editor-pane", key);
                })
                .child(
                    el().grow(1.0).min_w(0.0).clip_x().child(
                        text(item.title.clone())
                            .font(title_style)
                            .color(if active {
                                palette.accent
                            } else {
                                palette.fg_muted
                            })
                            .truncate(),
                    ),
                ),
        );
    }
    outline_col
}

/// Renders the 270 px right-hand inspector panel aligned to the unified top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let header_style = palette.ui_font(12.0, 650.0);
    let outline_items = state
        .doc
        .as_ref()
        .map(extract_page_outline)
        .unwrap_or_default();
    let outline_count = outline_items.len();
    let outline_label = if outline_count == 0 {
        "Outline".to_owned()
    } else {
        format!("Outline ({outline_count})")
    };
    let tab = state.right_panel_tab;

    let backlinks_tab = tab_button(
        palette,
        "inspector-tab-backlinks",
        "Backlinks".to_owned(),
        tab == RightPanelTab::Backlinks,
        RightPanelTab::Backlinks,
    );
    let outline_tab = tab_button(
        palette,
        "inspector-tab-outline",
        outline_label,
        tab == RightPanelTab::Outline,
        RightPanelTab::Outline,
    );

    let content = match tab {
        RightPanelTab::Backlinks => backlinks_content(state, palette),
        RightPanelTab::Outline => outline_content(state, palette, &outline_items),
    };

    let inset = if palette.floating_sidebar {
        palette.sidebar_inset
    } else {
        0.0
    };
    let bar_h = if palette.floating_sidebar {
        TITLEBAR_HEIGHT
    } else {
        chrome.bar_height
    };
    let panel = palette
        .style_sidebar(col().key("backlinks-panel").w_full().h_full().min_w(0.0))
        .child(
            row()
                .key("backlinks-topbar")
                .w_full()
                .h(bar_h)
                .px(12.0)
                .justify_between()
                .center_y()
                .window_drag()
                .child(text("Links").font(header_style).color(palette.fg))
                .child(
                    el().key("backlinks-close-btn")
                        .role("button")
                        .label("Close Backlinks")
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            app.set_backlinks_open(false);
                        })
                        .child(text("×").font(header_style).color(palette.fg_subtle)),
                ),
        )
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            row()
                .key("inspector-tabs")
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .padding(8.0)
                .child(backlinks_tab)
                .child(outline_tab),
        )
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            col()
                .key("inspector-body")
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .w_full()
                .padding(12.0)
                .scroll(ScrollSpec::default())
                .child(content),
        );

    if palette.floating_sidebar {
        el().key("backlinks-frame")
            .w(270.0 + inset)
            .min_w(270.0 + inset)
            .h_full()
            .pr(inset)
            .py(inset)
            .child(panel)
    } else {
        el().key("backlinks-frame")
            .w(270.0)
            .min_w(270.0)
            .h_full()
            .child(panel)
    }
}
