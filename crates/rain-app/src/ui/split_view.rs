//! Secondary Split View pane: side-by-side reading preview of a Page or Spreadsheet.

use rain_core::{Block, BlockKind, Page, SpreadsheetPath, column_letters};
use rune::{Color, El, Family, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};

use crate::app::{RainApp, WindowChrome};
use crate::tabs::{SplitContent, TabTarget};
use crate::ui::icons;
use crate::ui::theme::{ProseTypography, ThemePalette};

/// Wraps the primary workspace and the secondary Split pane side by side.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome, primary: El) -> El {
    let target = state.split_pane.target.as_ref();
    let title = target
        .map(|target| target.title(&state.pages, &state.spreadsheets))
        .unwrap_or_else(|| "Split View".to_owned());
    let is_sheet = matches!(target, Some(TabTarget::Spreadsheet(_)));
    let small_style = palette.ui_font(11.5, 550.0);

    let header = row()
        .key("split-pane-header")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(
            icon(
                if is_sheet {
                    &icons::SHEET
                } else {
                    &icons::FILE_TEXT
                },
                14.0,
            )
            .key("split-pane-icon")
            .color(palette.fg_muted),
        )
        .child(
            el().key("split-pane-title")
                .grow(1.0)
                .min_w(0.0)
                .clip_x()
                .child(
                    text(title)
                        .key("split-pane-title-text")
                        .font(palette.ui_font(12.5, 600.0))
                        .color(palette.fg)
                        .truncate(),
                ),
        )
        .child(
            palette
                .style_control(
                    el().key("split-pane-swap")
                        .role("button")
                        .label("Swap Split Panes")
                        .px(6.0)
                        .py(3.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.swap_split_pane();
                })
                .child(text("Swap").font(small_style).color(palette.fg_muted)),
        )
        .child(
            palette
                .style_control(
                    el().key("split-pane-promote")
                        .role("button")
                        .label("Open Primary")
                        .px(6.0)
                        .py(3.0)
                        .radius(5.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.promote_split_pane();
                })
                .child(
                    text("Open Primary")
                        .font(small_style)
                        .color(palette.fg_muted),
                ),
        )
        .child(
            palette
                .style_control(
                    el().key("split-pane-close")
                        .role("button")
                        .label("Close Split View")
                        .w(22.0)
                        .h(22.0)
                        .radius(5.0)
                        .center()
                        .fill(Color::TRANSPARENT)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.close_split_view();
                })
                .child(
                    text("×")
                        .font(TextStyle::new(14.0, 520.0))
                        .color(palette.fg_muted),
                ),
        );

    let body_content = match state.split_pane.content.as_ref() {
        Some(SplitContent::Page(page)) => page_body(page, state, palette),
        Some(SplitContent::Spreadsheet {
            path,
            sheet_name,
            columns,
            rows,
        }) => sheet_body(path, sheet_name, columns, rows, palette),
        Some(SplitContent::Error { message, .. }) => body_message(
            "split-pane-error",
            "Could not load Split View",
            message,
            palette,
        ),
        Some(SplitContent::Loading(target)) => body_message(
            "split-pane-loading",
            "Loading…",
            &target.title(&state.pages, &state.spreadsheets),
            palette,
        ),
        None => body_message(
            "split-pane-empty",
            "Split View",
            "Choose a Page or Spreadsheet to preview here.",
            palette,
        ),
    };

    let body = el()
        .key("split-pane-body")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec::default())
        .child(body_content);

    let secondary = col()
        .key("split-pane-secondary")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(palette.bg)
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.split_pane.focused = true;
        })
        .child(header)
        .child(
            el().key("split-pane-header-divider")
                .w_full()
                .h(1.0)
                .fill(palette.border),
        )
        .child(body);

    row()
        .key("split-pane-shell")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .child(
            el().key("split-pane-primary")
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .h_full()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.split_pane.focused = false;
                })
                .child(primary),
        )
        .child(
            el().key("split-pane-divider")
                .w(1.0)
                .h_full()
                .fill(palette.border),
        )
        .child(secondary)
}

fn body_message(key: &'static str, title: &str, message: &str, palette: &ThemePalette) -> El {
    el().key(key)
        .w_full()
        .min_w(0.0)
        .padding(24.0)
        .center()
        .child(
            col()
                .key(format!("{key}-card"))
                .max_w(280.0)
                .gap(6.0)
                .items_center()
                .child(
                    text(title)
                        .key(format!("{key}-title"))
                        .font(palette.ui_font(14.0, 650.0))
                        .color(palette.fg)
                        .wrap(),
                )
                .child(
                    text(message)
                        .key(format!("{key}-message"))
                        .font(palette.ui_font(12.5, 420.0))
                        .color(palette.fg_muted)
                        .wrap(),
                ),
        )
}

fn is_split_list_kind(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Bullet { .. } | BlockKind::Numbered { .. } | BlockKind::Todo { .. }
    )
}

fn split_block_spacing(
    kind: &BlockKind,
    index: usize,
    prev_kind: Option<&BlockKind>,
    next_kind: Option<&BlockKind>,
) -> (f32, f32) {
    match kind {
        BlockKind::Heading { level: 1, .. } => (if index == 0 { 8.0 } else { 26.0 }, 6.0),
        BlockKind::Heading { level: 2, .. } => (if index == 0 { 6.0 } else { 22.0 }, 4.0),
        BlockKind::Heading { level: 3, .. } => (if index == 0 { 4.0 } else { 16.0 }, 3.0),
        BlockKind::Heading { .. } => (if index == 0 { 4.0 } else { 12.0 }, 2.0),
        BlockKind::Paragraph { .. } => (4.0, 8.0),
        BlockKind::Bullet { .. } | BlockKind::Numbered { .. } | BlockKind::Todo { .. } => {
            let prev_is_list = prev_kind.is_some_and(is_split_list_kind);
            let next_is_list = next_kind.is_some_and(is_split_list_kind);
            (
                if prev_is_list { 2.0 } else { 6.0 },
                if next_is_list { 2.0 } else { 8.0 },
            )
        }
        BlockKind::Quote { .. }
        | BlockKind::Code { .. }
        | BlockKind::Divider
        | BlockKind::Image { .. }
        | BlockKind::RawExtension { .. } => (8.0, 10.0),
    }
}

fn page_body(page: &Page, state: &RainApp, palette: &ThemePalette) -> El {
    let typo = palette.prose_typography(state.settings.prose_font, state.settings.prose_size);
    let mut content = col()
        .key("split-pane-page")
        .w_full()
        .min_w(0.0)
        .padding(18.0)
        .gap(2.0)
        .child(
            text(&page.title)
                .key("split-page-title")
                .font(typo.page_title)
                .color(palette.fg)
                .wrap(),
        )
        .child(
            text(page.path.as_str())
                .key("split-page-path")
                .font(TextStyle::new(11.0, 420.0).family(Family::Mono))
                .color(palette.fg_subtle)
                .truncate(),
        );
    if page.blocks.is_empty() {
        content = content.child(
            text("This Page is empty.")
                .key("split-page-empty")
                .font(palette.ui_font(12.5, 420.0))
                .color(palette.fg_subtle),
        );
    } else {
        for (index, block) in page.blocks.iter().enumerate() {
            let prev_kind = index
                .checked_sub(1)
                .and_then(|prev| page.blocks.get(prev))
                .map(|b| &b.kind);
            let next_kind = page.blocks.get(index + 1).map(|b| &b.kind);
            content = content.child(render_block(
                block, index, state, palette, &typo, prev_kind, next_kind,
            ));
        }
    }
    content.child(el().key("split-page-spacer").w_full().h(24.0))
}

#[allow(clippy::too_many_arguments)]
fn render_block(
    block: &Block,
    index: usize,
    state: &RainApp,
    palette: &ThemePalette,
    typo: &ProseTypography,
    prev_kind: Option<&BlockKind>,
    next_kind: Option<&BlockKind>,
) -> El {
    let key = format!("split-block-{index}");
    let (pt, pb) = split_block_spacing(&block.kind, index, prev_kind, next_kind);
    let inner = match &block.kind {
        BlockKind::Heading { level, text: raw } => {
            let style = match level {
                1 => typo.h1,
                2 => typo.h2,
                3 => typo.h3,
                _ => typo.h4_plus,
            };
            render_inline(raw, style, palette.fg, palette, state, &key)
        }
        BlockKind::Paragraph { text: raw } => {
            render_inline(raw, typo.body, palette.fg, palette, state, &key)
        }
        BlockKind::Todo { checked, text: raw } => row()
            .key(key.clone())
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .items_start()
            .child(
                text(if *checked { "☑" } else { "☐" })
                    .key(format!("{key}-marker"))
                    .font(typo.list_marker)
                    .color(if *checked {
                        palette.success
                    } else {
                        palette.fg_subtle
                    }),
            )
            .child(
                el().key(format!("{key}-body"))
                    .grow(1.0)
                    .min_w(0.0)
                    .child(render_inline(
                        raw,
                        typo.list_item,
                        if *checked {
                            palette.fg_subtle
                        } else {
                            palette.fg
                        },
                        palette,
                        state,
                        &format!("{key}-inline"),
                    )),
            ),
        BlockKind::Bullet { text: raw } => list_item("•", raw, &key, state, palette, typo),
        BlockKind::Numbered { number, text: raw } => {
            list_item(&format!("{number}."), raw, &key, state, palette, typo)
        }
        BlockKind::Quote { text: raw } => palette
            .style_well(
                row()
                    .key(key.clone())
                    .w_full()
                    .min_w(0.0)
                    .gap(10.0)
                    .px(14.0)
                    .py(10.0),
            )
            .child(
                el().key(format!("{key}-bar"))
                    .w(3.0)
                    .min_h(24.0)
                    .radius(2.0)
                    .fill(palette.accent),
            )
            .child(
                el().key(format!("{key}-body"))
                    .grow(1.0)
                    .min_w(0.0)
                    .child(render_inline(
                        raw,
                        typo.quote,
                        palette.fg_muted,
                        palette,
                        state,
                        &format!("{key}-inline"),
                    )),
            ),
        BlockKind::Code { language, code } => {
            if language
                .as_deref()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
            {
                crate::ui::mermaid_render::view(code, &format!("split-mermaid-{index}"), palette)
            } else {
                let mut code_col = col()
                    .key(key.clone())
                    .w_full()
                    .min_w(0.0)
                    .px(16.0)
                    .py(12.0)
                    .gap(4.0)
                    .radius(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.border);
                if let Some(language) = language.as_deref().filter(|lang| !lang.trim().is_empty()) {
                    code_col = code_col.child(
                        text(language.trim())
                            .key(format!("{key}-lang"))
                            .font(TextStyle::new(10.0, 600.0).family(Family::Mono))
                            .color(palette.fg_subtle),
                    );
                }
                code_col.child(
                    el().key(format!("{key}-scroll"))
                        .w_full()
                        .min_w(0.0)
                        .scroll_x()
                        .child(
                            text(code.as_str())
                                .key(format!("{key}-code"))
                                .font(typo.code)
                                .color(palette.fg),
                        ),
                )
            }
        }
        BlockKind::Divider => el().key(key.clone()).w_full().h(1.0).fill(palette.border),
        BlockKind::Image { alt, url } => text(format!("[Image: {alt} — {url}]"))
            .key(key.clone())
            .font(typo.callout)
            .color(palette.fg_muted)
            .wrap(),
        BlockKind::RawExtension { kind, body } => {
            if kind == "table" {
                render_table(body, index, palette)
            } else {
                col()
                    .key(key.clone())
                    .w_full()
                    .min_w(0.0)
                    .px(12.0)
                    .py(10.0)
                    .gap(4.0)
                    .radius(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.border)
                    .child(
                        text(kind)
                            .key(format!("{key}-kind"))
                            .font(TextStyle::new(10.0, 600.0).family(Family::Mono))
                            .color(palette.fg_subtle),
                    )
                    .child(
                        text(body.as_str())
                            .key(format!("{key}-raw"))
                            .font(typo.code)
                            .color(palette.fg_muted)
                            .wrap(),
                    )
            }
        }
    };
    col()
        .key(format!("{key}-rhythm"))
        .w_full()
        .min_w(0.0)
        .pt(pt)
        .pb(pb)
        .child(inner)
}

fn list_item(
    marker: &str,
    raw: &str,
    key: &str,
    state: &RainApp,
    palette: &ThemePalette,
    typo: &ProseTypography,
) -> El {
    row()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_start()
        .child(
            text(marker)
                .key(format!("{key}-marker"))
                .font(typo.list_marker)
                .color(palette.fg_subtle),
        )
        .child(
            el().key(format!("{key}-body"))
                .grow(1.0)
                .min_w(0.0)
                .child(render_inline(
                    raw,
                    typo.list_item,
                    palette.fg,
                    palette,
                    state,
                    &format!("{key}-inline"),
                )),
        )
}

enum InlineToken {
    Text(String),
    Link { target: String, label: String },
}

fn parse_wikilinks(raw: &str) -> Vec<InlineToken> {
    let mut tokens = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("[[") {
        if start > 0 {
            tokens.push(InlineToken::Text(rest[..start].to_owned()));
        }
        let after = &rest[start + 2..];
        if let Some(end) = after.find("]]") {
            let inner = &after[..end];
            let (target, label) = match inner.split_once('|') {
                Some((target, label)) => (target.trim(), label.trim()),
                None => (inner.trim(), inner.trim()),
            };
            if !target.is_empty() {
                tokens.push(InlineToken::Link {
                    target: target.to_owned(),
                    label: if label.is_empty() {
                        target.to_owned()
                    } else {
                        label.to_owned()
                    },
                });
            }
            rest = &after[end + 2..];
        } else {
            tokens.push(InlineToken::Text(rest.to_owned()));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        tokens.push(InlineToken::Text(rest.to_owned()));
    }
    tokens
}

fn render_inline(
    raw: &str,
    font: TextStyle,
    color: rune::Color,
    palette: &ThemePalette,
    _state: &RainApp,
    key: &str,
) -> El {
    let tokens = parse_wikilinks(raw);
    let has_link = tokens
        .iter()
        .any(|token| matches!(token, InlineToken::Link { .. }));
    if !has_link {
        let cleaned = clean_inline(raw);
        let body = if cleaned.is_empty() {
            raw.to_owned()
        } else {
            cleaned
        };
        return text(body)
            .key(key.to_owned())
            .w_full()
            .min_w(0.0)
            .font(font)
            .color(color)
            .wrap();
    }

    let mut line = row()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gap(4.0);
    let mut token_index = 0usize;
    for token in tokens {
        match token {
            InlineToken::Link { target, label } => {
                line = line.child(
                    el().key(format!("{key}-link-{token_index}"))
                        .role("button")
                        .label(label.clone())
                        .max_w_full()
                        .min_w(0.0)
                        .px(5.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(palette.pill_bg)
                        .hover(palette.accent_soft)
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.open_wikilink_in_split(&target);
                        })
                        .child(text(label).font(font).color(palette.pill_fg).truncate()),
                );
                token_index += 1;
            }
            InlineToken::Text(chunk) => {
                let cleaned = clean_inline(&chunk);
                for word in cleaned.split_whitespace() {
                    line = line.child(
                        text(word)
                            .key(format!("{key}-word-{token_index}"))
                            .max_w_full()
                            .font(font)
                            .color(color)
                            .truncate(),
                    );
                    token_index += 1;
                }
            }
        }
    }
    line
}

fn clean_inline(raw: &str) -> String {
    let mut text = raw
        .replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace(['`', '*'], "");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find("](")
            && let Some(end) = after[close + 2..].find(')')
        {
            let label = &after[..close];
            let url = &after[close + 2..close + 2 + end];
            out.push_str(if label.is_empty() { url } else { label });
            rest = &after[close + 2 + end + 1..];
            continue;
        }
        out.push('[');
        rest = after;
    }
    out.push_str(rest);
    text = out;
    text
}

fn render_table(body: &str, index: usize, palette: &ThemePalette) -> El {
    let rows: Vec<Vec<String>> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| clean_inline(cell.trim()))
                .collect::<Vec<_>>()
        })
        .filter(|cells: &Vec<String>| {
            !cells.iter().all(|cell| {
                !cell.is_empty() && cell.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
            })
        })
        .collect();
    let mut table = col()
        .key(format!("split-table-{index}"))
        .w_full()
        .min_w(0.0)
        .gap(0.0)
        .radius(6.0)
        .border(1.0, palette.border);
    for (row_index, cells) in rows.into_iter().enumerate() {
        let mut row_el = row()
            .key(format!("split-table-row-{index}-{row_index}"))
            .w_full()
            .min_w(0.0)
            .gap(0.0);
        for (col_index, cell) in cells.into_iter().enumerate() {
            row_el = row_el.child(
                el().key(format!("split-table-cell-{index}-{row_index}-{col_index}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .px(6.0)
                    .py(4.0)
                    .border(1.0, palette.border)
                    .child(
                        text(cell)
                            .font(palette.ui_font(12.0, if row_index == 0 { 620.0 } else { 420.0 }))
                            .color(if row_index == 0 {
                                palette.fg
                            } else {
                                palette.fg_muted
                            })
                            .truncate(),
                    ),
            );
        }
        table = table.child(row_el);
    }
    table
}

fn sheet_body(
    path: &SpreadsheetPath,
    sheet_name: &str,
    columns: &[String],
    rows: &[Vec<String>],
    palette: &ThemePalette,
) -> El {
    let open_path = path.clone();
    let open_button = palette
        .style_control(
            el().key("split-sheet-open-full")
                .role("button")
                .label("Open Full Sheet")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.border)
                .hover(palette.surface_hover),
        )
        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
            app.open_spreadsheet(open_path.clone());
        })
        .child(
            text("Open Full Sheet")
                .font(palette.ui_font(11.5, 550.0))
                .color(palette.accent),
        );

    let mut content = col()
        .key("split-pane-sheet")
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0);
    let mut toolbar = row()
        .key("split-sheet-toolbar")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y();
    if sheet_name.is_empty() {
        toolbar = toolbar.child(el().key("split-sheet-name-spacer").grow(1.0).min_w(0.0));
    } else {
        toolbar = toolbar.child(
            el().key("split-sheet-name-wrap")
                .grow(1.0)
                .min_w(0.0)
                .clip_x()
                .child(
                    text(format!("Sheet: {sheet_name}"))
                        .key("split-sheet-name")
                        .font(palette.ui_font(12.0, 550.0))
                        .color(palette.fg_muted)
                        .truncate(),
                ),
        );
    }
    toolbar = toolbar.child(open_button);
    content = content.child(toolbar);

    if rows.is_empty() {
        return content.child(
            el().key("split-sheet-empty")
                .w_full()
                .padding(16.0)
                .center()
                .child(
                    text("No cells in this preview range.")
                        .font(palette.ui_font(12.5, 420.0))
                        .color(palette.fg_subtle),
                ),
        );
    }

    let col_count = columns
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut grid = col().key("split-sheet-grid").gap(0.0).min_w(0.0);
    let mut header = row().key("split-sheet-header-row").gap(0.0).center_y();
    for col_index in 0..col_count {
        let label = columns.get(col_index).cloned().unwrap_or_else(|| {
            let number = u32::try_from(col_index + 1).unwrap_or(1);
            column_letters(number)
        });
        header = header.child(
            el().key(format!("split-sheet-header-{col_index}"))
                .w(96.0)
                .min_w(96.0)
                .h(24.0)
                .px(6.0)
                .center_y()
                .border(1.0, palette.border)
                .child(
                    text(label)
                        .font(palette.ui_font(11.0, 650.0))
                        .color(palette.fg_subtle)
                        .truncate(),
                ),
        );
    }
    grid = grid.child(header);
    for (row_index, cells) in rows.iter().enumerate() {
        let mut row_el = row()
            .key(format!("split-sheet-row-{row_index}"))
            .gap(0.0)
            .center_y();
        for col_index in 0..col_count {
            let value = cells.get(col_index).cloned().unwrap_or_default();
            row_el = row_el.child(
                el().key(format!("split-sheet-cell-{row_index}-{col_index}"))
                    .w(96.0)
                    .min_w(96.0)
                    .h(24.0)
                    .px(6.0)
                    .center_y()
                    .border(1.0, palette.border)
                    .child(
                        text(value)
                            .font(palette.ui_font(11.5, 430.0))
                            .color(palette.fg)
                            .truncate(),
                    ),
            );
        }
        grid = grid.child(row_el);
    }
    content = content.child(
        el().key("split-sheet-scroll")
            .w_full()
            .min_w(0.0)
            .scroll_x()
            .child(grid),
    );
    content
}
