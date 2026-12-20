//! Collapsible right-hand Backlinks and Outgoing Links panel (`Cmd+Shift+B`).

use rain_core::{Backlink, OutgoingLink, PagePath};
use rune::{El, Family, ScrollSpec, TextStyle, Tx, col, el, row, text};

use crate::app::{RainApp, WindowChrome};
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
    let header_style = TextStyle::new(12.0, 650.0).family(Family::Sans);
    let title_style = TextStyle::new(13.0, 550.0).family(Family::Sans);
    let snippet_style = TextStyle::new(11.5, 400.0).family(Family::Sans);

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
                col()
                    .key(format!("backlink-item-{i}"))
                    .role("button")
                    .w_full()
                    .padding(8.0)
                    .gap(3.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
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
            let is_resolved = resolved.is_some();
            outgoing_col = outgoing_col.child(
                row()
                    .key(format!("outgoing-item-{i}"))
                    .role("button")
                    .w_full()
                    .min_w(0.0)
                    .padding(7.0)
                    .gap(6.0)
                    .radius(6.0)
                    .fill(palette.surface)
                    .border(1.0, palette.border)
                    .justify_between()
                    .center_y()
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        if let Some(ref p) = resolved {
                            app.open_page(p.as_str());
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

    col()
        .key("backlinks-panel")
        .w(270.0)
        .min_w(270.0)
        .h_full()
        .fill(palette.sidebar_bg)
        .child(
            row()
                .key("backlinks-topbar")
                .w_full()
                .h(chrome.bar_height)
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
        )
}
