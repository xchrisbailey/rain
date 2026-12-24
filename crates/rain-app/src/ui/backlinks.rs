//! Collapsible right-hand Backlinks and Outgoing Links panel (`Cmd+Shift+B`).

use rain_core::{Backlink, OutgoingLink, PagePath};
use rune::{El, ScrollSpec, Tx, col, el, row, text};

use crate::app::{RainApp, TITLEBAR_HEIGHT, WindowChrome};
use crate::ui::theme::ThemePalette;

/// Cached backlinks and outgoing links for the active page.
#[derive(Clone, Debug, Default)]
pub struct BacklinksState {
    pub for_path: Option<PagePath>,
    pub backlinks: Vec<Backlink>,
    pub outgoing: Vec<OutgoingLink>,
}

/// Renders the 270 px right-hand Backlinks panel aligned to the unified top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let header_style = palette.ui_font(12.0, 650.0);
    let title_style = palette.ui_font(13.0, 550.0);
    let snippet_style = palette.ui_font(11.5, 400.0);

    let mut content = col().w_full().gap(14.0);

    // Incoming Backlinks
    let mut incoming_col = col().w_full().gap(6.0).child(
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
                            .w_full()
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
    let mut outgoing_col = col().w_full().gap(6.0).child(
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
            let sheet_notice = resolved_sheet.as_ref().map(|path| {
                format!(
                    "{} is a Spreadsheet (opening Spreadsheets comes later)",
                    path.as_str()
                )
            });
            outgoing_col = outgoing_col.child(
                palette
                    .style_well(
                        row()
                            .key(format!("outgoing-item-{i}"))
                            .role("button")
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
                        } else if let Some(notice) = sheet_notice.clone() {
                            app.status_notice = Some(notice);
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
        .style_sidebar(col().key("backlinks-panel").w_full().h_full())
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
                            app.backlinks_open = false;
                        })
                        .child(text("×").font(header_style).color(palette.fg_subtle)),
                ),
        )
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            col()
                .grow(1.0)
                .min_h(0.0)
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
