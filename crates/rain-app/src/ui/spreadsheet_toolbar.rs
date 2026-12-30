//! Spreadsheet formatting toolbar, its menus, and keyboard formatting actions.

use std::collections::HashMap;

use rain_core::{
    Alignment, CellFormat, CellRange, CellRef, ColorChoice, EditOp, FormatRange, MAX_COLUMNS,
    MAX_ROWS, NamedColor,
};
use rune::{Color, El, Tx, col, el, row, text};

use crate::app::RainApp;
use crate::spreadsheet::{HEADING_HEIGHT, HEADING_WIDTH, ROW_HEIGHT, named_fill, named_text};
use crate::ui::grid::{GridSelectionKind, clamp_frozen_cols, clamp_frozen_rows};
use crate::ui::theme::ThemePalette;

/// Currency number format code shown by the toolbar.
pub const CURRENCY_FORMAT: &str = "$#,##0.00";
/// Percentage number format code shown by the toolbar.
pub const PERCENT_FORMAT: &str = "0.0%";
/// Thousands-separated number format code shown by the toolbar.
pub const THOUSANDS_FORMAT: &str = "#,##0.00";

const DATE_OPTIONS: [(&str, &str, &str); 4] = [
    ("sheet-tool-date-iso", "yyyy-mm-dd", "Date 2026-03-14"),
    ("sheet-tool-date-slash", "yyyy/mm/dd", "Date 2026/03/14"),
    (
        "sheet-tool-date-datetime",
        "yyyy-mm-dd hh:mm",
        "Date and time 2026-03-14 14:30",
    ),
    ("sheet-tool-date-plain", "", "Plain (General)"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarMenu {
    More,
    TextColor,
    FillColor,
    Date,
    Align,
    Decimals,
    Freeze,
}

/// Which toolbar menu is open.
#[derive(Default)]
pub struct ToolbarState {
    pub menu: Option<ToolbarMenu>,
    pub focused: bool,
    pub rects: HashMap<String, [f32; 4]>,
    pub shell_rect: Option<[f32; 4]>,
}

#[derive(Clone, Copy, Debug)]
enum ToolbarAction {
    ToggleBold,
    ToggleItalic,
    ToggleUnderline,
    ToggleStrike,
    SetNumber(&'static str),
    DecimalsMore,
    DecimalsFewer,
    Align(Alignment),
    TextColor(Option<NamedColor>),
    FillColor(Option<NamedColor>),
    FreezeSelection,
    FreezeFirstRow,
    FreezeFirstColumn,
    Unfreeze,
    ToggleCondFmt,
    OpenMenu(ToolbarMenu),
}

fn color_name(color: NamedColor) -> &'static str {
    match color {
        NamedColor::Rose => "Rose",
        NamedColor::Amber => "Amber",
        NamedColor::Green => "Green",
        NamedColor::Blue => "Blue",
        NamedColor::Violet => "Violet",
        NamedColor::Grey => "Grey",
    }
}

const ALL_COLORS: [NamedColor; 6] = [
    NamedColor::Rose,
    NamedColor::Amber,
    NamedColor::Green,
    NamedColor::Blue,
    NamedColor::Violet,
    NamedColor::Grey,
];

/// Adjusts a number format's decimal places while keeping currency and percent affixes.
#[must_use]
pub fn adjust_decimals(current: Option<&str>, more: bool) -> String {
    let Some(raw) = current.filter(|value| !value.is_empty()) else {
        return if more {
            "0.0".to_owned()
        } else {
            "0".to_owned()
        };
    };
    let (first, rest) = raw
        .split_once(';')
        .map_or((raw, None), |(first, rest)| (first, Some(rest)));
    if !first.contains('0') && !first.contains('#') {
        return if more {
            "0.0".to_owned()
        } else {
            "0".to_owned()
        };
    }
    let chars: Vec<char> = first.chars().collect();
    let dot = chars.iter().position(|&c| c == '.');
    let adjusted = if let Some(dot) = dot {
        let mut frac_end = dot + 1;
        while frac_end < chars.len() && matches!(chars[frac_end], '0' | '#') {
            frac_end += 1;
        }
        let count = frac_end - dot - 1;
        let mut out = chars.clone();
        if more {
            out.insert(dot + 1 + count, '0');
        } else if count > 0 {
            out.remove(dot + 1 + count - 1);
        } else {
            return raw.to_owned();
        }
        if count == 1 && !more {
            out.remove(dot);
        }
        out.into_iter().collect::<String>()
    } else if more {
        let last_placeholder = chars
            .iter()
            .rposition(|&c| matches!(c, '0' | '#'))
            .unwrap_or(chars.len().saturating_sub(1));
        let mut out = chars.clone();
        out.insert(last_placeholder + 1, '0');
        out.insert(last_placeholder + 1, '.');
        out.into_iter().collect::<String>()
    } else {
        return raw.to_owned();
    };
    match rest {
        Some(rest) => format!("{adjusted};{rest}"),
        None => adjusted,
    }
}

fn format_target(app: &RainApp) -> Option<FormatRange> {
    if app.spreadsheet.edit.mode != crate::spreadsheet_edit::EditMode::Select {
        let cell = app
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| app.spreadsheet.selected_cell_ref());
        return Some(FormatRange::Cells(CellRange::single(cell)));
    }
    let selection = app.spreadsheet.selection;
    let (top, bottom, left, right) = selection.bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
    match selection.kind {
        GridSelectionKind::Cells => Some(FormatRange::Cells(
            crate::grid_coords::clamped_grid_range(top, bottom, left, right),
        )),
        GridSelectionKind::Rows => Some(FormatRange::Rows {
            from: crate::grid_coords::axis_index(top, MAX_ROWS)?,
            to: crate::grid_coords::axis_index(bottom, MAX_ROWS)?,
        }),
        GridSelectionKind::Columns => Some(FormatRange::Columns {
            from: crate::grid_coords::axis_index(left, MAX_COLUMNS)?,
            to: crate::grid_coords::axis_index(right, MAX_COLUMNS)?,
        }),
    }
}

fn active_cell(app: &RainApp) -> CellRef {
    if app.spreadsheet.edit.mode != crate::spreadsheet_edit::EditMode::Select {
        return app
            .spreadsheet
            .edit
            .edit_cell
            .unwrap_or_else(|| app.spreadsheet.selected_cell_ref());
    }
    app.spreadsheet.selected_cell_ref()
}

fn apply_format(app: &mut RainApp, format: CellFormat) {
    if !app.sheet_can_edit() {
        return;
    }
    let Some(path) = app.spreadsheet.path.clone() else {
        return;
    };
    let Some(sheet) = app.spreadsheet.active_sheet_name().map(str::to_owned) else {
        return;
    };
    let Some(range) = format_target(app) else {
        return;
    };
    app.enqueue_sheet_ops(
        path,
        vec![EditOp::Format {
            sheet,
            range,
            format,
            restore: None,
        }],
    );
}

pub(crate) fn handle_format_shortcut(app: &mut RainApp, letter: char, tx: &mut Tx) {
    let action = match letter {
        'b' => ToolbarAction::ToggleBold,
        'i' => ToolbarAction::ToggleItalic,
        'u' => ToolbarAction::ToggleUnderline,
        _ => return,
    };
    apply_action(app, action, tx);
}

fn apply_action(app: &mut RainApp, action: ToolbarAction, tx: &mut Tx) {
    if let ToolbarAction::ToggleCondFmt = action {
        app.toggle_condfmt_panel(tx);
        return;
    }
    if let ToolbarAction::OpenMenu(menu) = action {
        app.spreadsheet.chrome.menu = None;
        app.spreadsheet.chrome.rename = None;
        app.spreadsheet.condfmt.open = false;
        app.spreadsheet.condfmt.error = None;
        app.spreadsheet.toolbar.menu = if app.spreadsheet.toolbar.menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        return;
    }
    if !app.sheet_can_edit() {
        return;
    }
    let active = app.spreadsheet.prepared_formats.resolve(active_cell(app));
    match action {
        ToolbarAction::ToggleBold => apply_format(
            app,
            CellFormat {
                bold: Some(!active.bold),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::ToggleItalic => apply_format(
            app,
            CellFormat {
                italic: Some(!active.italic),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::ToggleUnderline => apply_format(
            app,
            CellFormat {
                underline: Some(!active.underline),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::ToggleStrike => apply_format(
            app,
            CellFormat {
                strike: Some(!active.strike),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::SetNumber(code) => apply_format(
            app,
            CellFormat {
                number_format: Some(code.to_owned()),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::DecimalsMore => {
            let code = adjust_decimals(active.number_format.as_deref(), true);
            apply_format(
                app,
                CellFormat {
                    number_format: Some(code),
                    ..CellFormat::default()
                },
            );
        }
        ToolbarAction::DecimalsFewer => {
            let code = adjust_decimals(active.number_format.as_deref(), false);
            apply_format(
                app,
                CellFormat {
                    number_format: Some(code),
                    ..CellFormat::default()
                },
            );
        }
        ToolbarAction::Align(alignment) => apply_format(
            app,
            CellFormat {
                align: Some(alignment),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::TextColor(color) => apply_format(
            app,
            CellFormat {
                text: Some(match color {
                    Some(color) => ColorChoice::Named(color),
                    None => ColorChoice::Auto,
                }),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::FillColor(color) => apply_format(
            app,
            CellFormat {
                fill: Some(match color {
                    Some(color) => ColorChoice::Named(color),
                    None => ColorChoice::Auto,
                }),
                ..CellFormat::default()
            },
        ),
        ToolbarAction::FreezeSelection
        | ToolbarAction::FreezeFirstRow
        | ToolbarAction::FreezeFirstColumn
        | ToolbarAction::Unfreeze => {
            let current = app
                .spreadsheet
                .active_sheet_overview()
                .map(|sheet| sheet.frozen)
                .unwrap_or_default();
            let (requested_rows, requested_columns) = match action {
                ToolbarAction::FreezeSelection => {
                    let (top, _, left, _) = app
                        .spreadsheet
                        .selection
                        .bounds(MAX_ROWS as usize, MAX_COLUMNS as usize);
                    (top as u32, left as u32)
                }
                ToolbarAction::FreezeFirstRow => (1, 0),
                ToolbarAction::FreezeFirstColumn => (0, 1),
                _ => (0, 0),
            };
            let (vp_w, vp_h) = app.spreadsheet.grid.viewport_size();
            let rows = clamp_frozen_rows(
                MAX_ROWS as usize,
                requested_rows as usize,
                ROW_HEIGHT,
                HEADING_HEIGHT,
                vp_h,
            ) as u32;
            let columns = clamp_frozen_cols(
                MAX_COLUMNS as usize,
                requested_columns as usize,
                HEADING_WIDTH,
                vp_w,
                |col| app.spreadsheet.column_width(col),
            ) as u32;
            if rows != requested_rows || columns != requested_columns {
                app.spreadsheet.edit.notice =
                    Some("Frozen panes were limited to what fits in the window.".to_owned());
            }
            if rows == current.rows && columns == current.columns {
                app.spreadsheet.toolbar.menu = None;
                return;
            }
            let Some(path) = app.spreadsheet.path.clone() else {
                return;
            };
            let Some(sheet) = app.spreadsheet.active_sheet_name().map(str::to_owned) else {
                return;
            };
            app.enqueue_sheet_ops(
                path,
                vec![EditOp::SetFrozen {
                    sheet,
                    frozen: rain_core::FrozenPanes { rows, columns },
                    restore: None,
                }],
            );
            app.spreadsheet.toolbar.menu = None;
        }
        ToolbarAction::ToggleCondFmt | ToolbarAction::OpenMenu(_) => {}
    }
    app.spreadsheet.toolbar.menu = None;
    let focus_key = if app.spreadsheet.edit.mode != crate::spreadsheet_edit::EditMode::Select {
        crate::spreadsheet_edit::SHEET_CELL_EDITOR_KEY
    } else {
        crate::spreadsheet::SHEET_GRID_KEY
    };
    app.spreadsheet.toolbar.focused = false;
    tx.focus_when_shown(focus_key, false);
}

struct ToolbarPainter<'a> {
    palette: &'a ThemePalette,
}

impl ToolbarPainter<'_> {
    fn button(
        &self,
        key: impl Into<String>,
        text: (impl Into<String>, impl Into<String>),
        width: f32,
        pressed: bool,
        action: ToolbarAction,
        child: El,
    ) -> El {
        let palette = self.palette;
        let key: String = key.into();
        let layout_key = key.clone();
        let label: String = text.0.into();
        let help: String = text.1.into();
        palette
            .style_control(
                el().key(key)
                    .role("button")
                    .label(label)
                    .help(help)
                    .focusable(true)
                    .press_on_return()
                    .w(width)
                    .h(26.0)
                    .center()
                    .fill(if pressed {
                        palette.accent_soft
                    } else {
                        Color::TRANSPARENT
                    })
                    .border(
                        1.0,
                        if pressed {
                            palette.accent
                        } else {
                            Color::TRANSPARENT
                        },
                    )
                    .hover(palette.surface_hover)
                    .on_focus_change(|app: &mut RainApp, focused: bool, _tx: &mut Tx| {
                        app.spreadsheet.toolbar.focused = focused;
                    })
                    .on_layout_tx(move |app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
                        let changed =
                            app.spreadsheet
                                .toolbar
                                .rects
                                .get(&layout_key)
                                .is_none_or(|old| {
                                    old.iter()
                                        .zip(rect.iter())
                                        .any(|(a, b)| (a - b).abs() > 0.25)
                                });
                        if changed {
                            app.spreadsheet
                                .toolbar
                                .rects
                                .insert(layout_key.clone(), rect);
                            tx.live_only();
                        }
                    })
                    .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                        apply_action(app, action, tx);
                    }),
            )
            .child(child)
    }
}

fn glyph(palette: &ThemePalette, value: &str, pressed: bool) -> El {
    text(value.to_owned())
        .font(palette.ui_font(11.5, if pressed { 700.0 } else { 560.0 }))
        .color(if pressed { palette.accent } else { palette.fg })
        .truncate()
        .shrink()
        .min_w(0.0)
}

fn separator(palette: &ThemePalette) -> El {
    el().w(1.0).h(16.0).mx(4.0).fill(palette.border)
}

fn menu_button(
    palette: &ThemePalette,
    key: &str,
    label: &str,
    help: &str,
    glyph_text: &str,
    pressed: bool,
    action: ToolbarAction,
) -> El {
    let ui = ToolbarPainter { palette };
    ui.button(
        key,
        (label, help),
        28.0,
        pressed,
        action,
        glyph(palette, glyph_text, pressed),
    )
}

impl ToolbarPainter<'_> {
    fn color_swatch(
        &self,
        key: impl Into<String>,
        title: (impl Into<String>, impl Into<String>),
        fill: Option<Color>,
        text_color: Option<Color>,
        selected: bool,
        action: ToolbarAction,
    ) -> El {
        let palette = self.palette;
        let key: String = key.into();
        let layout_key = key.clone();
        let label: String = title.0.into();
        let help: String = title.1.into();
        let mut swatch = palette.style_control(
            el().key(key)
                .role("button")
                .label(label.clone())
                .help(help)
                .focusable(true)
                .press_on_return()
                .w(26.0)
                .h(24.0)
                .center()
                .fill(fill.unwrap_or(Color::TRANSPARENT))
                .border(
                    1.0,
                    if selected {
                        palette.accent
                    } else {
                        palette.border
                    },
                )
                .radius(6.0)
                .hover(palette.surface_hover)
                .on_focus_change(|app: &mut RainApp, focused: bool, _tx: &mut Tx| {
                    app.spreadsheet.toolbar.focused = focused;
                })
                .on_layout_tx(move |app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
                    let changed =
                        app.spreadsheet
                            .toolbar
                            .rects
                            .get(&layout_key)
                            .is_none_or(|old| {
                                old.iter()
                                    .zip(rect.iter())
                                    .any(|(a, b)| (a - b).abs() > 0.25)
                            });
                    if changed {
                        app.spreadsheet
                            .toolbar
                            .rects
                            .insert(layout_key.clone(), rect);
                        tx.live_only();
                    }
                })
                .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                    apply_action(app, action, tx);
                }),
        );
        if let Some(color) = text_color {
            swatch = swatch.child(text("A").font(palette.ui_font(11.5, 650.0)).color(color));
        } else if fill.is_none() {
            swatch = swatch.child(
                text("—")
                    .font(palette.ui_font(11.5, 600.0))
                    .color(palette.fg_muted),
            );
        }
        swatch
    }
}

fn toolbar_is_compact(state: &RainApp) -> bool {
    let (width, _) = state.spreadsheet.grid.viewport_size();
    width <= 0.0 || width < 900.0
}

/// Builds the formatting toolbar row for the top bar.
#[must_use]
pub fn toolbar(state: &RainApp, palette: &ThemePalette) -> El {
    let ui = ToolbarPainter { palette };
    let active = state
        .spreadsheet
        .prepared_formats
        .resolve(active_cell(state));
    let menu_open = state.spreadsheet.toolbar.menu;
    let compact = toolbar_is_compact(state);
    let bold = active.bold;
    let italic = active.italic;
    let underline = active.underline;
    let strike = active.strike;
    let number = active.number_format.as_deref().unwrap_or("");
    let currency_on = number == CURRENCY_FORMAT;
    let percent_on = number.contains('%');
    let thousands_on = number == THOUSANDS_FORMAT;
    let date_on = number.starts_with("yyyy");
    let align_label = match active.align {
        Alignment::Auto => "Auto",
        Alignment::Left => "Left",
        Alignment::Center => "Center",
        Alignment::Right => "Right",
    };
    let text_glyph_color = active
        .text
        .map(|color| named_text(palette, color))
        .unwrap_or(palette.fg);
    let fill_color = active.fill.map(|color| named_fill(palette, color));

    let mut italic_style = palette.ui_font(11.5, if italic { 700.0 } else { 560.0 });
    italic_style = italic_style.italic();
    let mut bar = row().key("sheet-toolbar").gap(1.0).center_y().shrink();
    bar = bar.child(
        ui.button(
            "sheet-tool-bold",
            (if bold { "Bold, on" } else { "Bold, off" }, "Bold (⌘B)"),
            26.0,
            bold,
            ToolbarAction::ToggleBold,
            text("B")
                .font(palette.ui_font(12.5, if bold { 760.0 } else { 620.0 }))
                .color(if bold { palette.accent } else { palette.fg }),
        ),
    );
    bar = bar.child(
        ui.button(
            "sheet-tool-italic",
            (
                if italic { "Italic, on" } else { "Italic, off" },
                "Italic (⌘I)",
            ),
            26.0,
            italic,
            ToolbarAction::ToggleItalic,
            text("I")
                .font(italic_style)
                .color(if italic { palette.accent } else { palette.fg }),
        ),
    );
    if !compact {
        bar = bar
            .child(ui.button(
                "sheet-tool-underline",
                (
                    if underline {
                        "Underline, on"
                    } else {
                        "Underline, off"
                    },
                    "Underline (⌘U)",
                ),
                26.0,
                underline,
                ToolbarAction::ToggleUnderline,
                glyph(palette, "U", underline),
            ))
            .child(ui.button(
                "sheet-tool-strike",
                (
                    if strike {
                        "Strikethrough, on"
                    } else {
                        "Strikethrough, off"
                    },
                    "Strikethrough",
                ),
                26.0,
                strike,
                ToolbarAction::ToggleStrike,
                glyph(palette, "S", strike),
            ));
    }
    bar = bar.child(separator(palette));
    bar = bar
        .child(menu_button(
            palette,
            "sheet-tool-currency",
            "Currency",
            "Currency ($#,##0.00)",
            "$",
            currency_on,
            ToolbarAction::SetNumber(CURRENCY_FORMAT),
        ))
        .child(menu_button(
            palette,
            "sheet-tool-percent",
            "Percentage",
            "Percentage (0.0%)",
            "%",
            percent_on,
            ToolbarAction::SetNumber(PERCENT_FORMAT),
        ));
    if !compact {
        bar = bar
            .child(ui.button(
                "sheet-tool-thousands",
                (
                    "Number with thousands separators",
                    "Number with thousands separators (#,##0.00)",
                ),
                28.0,
                thousands_on,
                ToolbarAction::SetNumber(THOUSANDS_FORMAT),
                glyph(palette, "1k", thousands_on),
            ))
            .child(menu_button(
                palette,
                "sheet-tool-decimals-fewer",
                "Fewer decimals",
                "Fewer decimals",
                ".0",
                false,
                ToolbarAction::DecimalsFewer,
            ))
            .child(menu_button(
                palette,
                "sheet-tool-decimals-more",
                "More decimals",
                "More decimals",
                ".00",
                false,
                ToolbarAction::DecimalsMore,
            ));
    }
    if !compact {
        bar = bar
            .child(menu_button(
                palette,
                "sheet-tool-date",
                "Date format",
                "Date format",
                "Date",
                date_on,
                ToolbarAction::OpenMenu(ToolbarMenu::Date),
            ))
            .child(ui.button(
                "sheet-tool-align",
                (
                    format!("Alignment, {align_label}"),
                    format!("Alignment ({align_label})"),
                ),
                46.0,
                active.align != Alignment::Auto,
                ToolbarAction::OpenMenu(ToolbarMenu::Align),
                glyph(palette, align_label, active.align != Alignment::Auto),
            ));
    }
    bar = bar
        .child(ui.color_swatch(
            "sheet-tool-text-color".to_owned(),
            (
                format!(
                "Text colour{}",
                active
                    .text
                    .map(|color| format!(", {}", color_name(color)))
                    .unwrap_or_default()
            ),
                "Text colour",
            ),
            None,
            Some(text_glyph_color),
            active.text.is_some() || menu_open == Some(ToolbarMenu::TextColor),
            ToolbarAction::OpenMenu(ToolbarMenu::TextColor),
        ))
        .child(ui.color_swatch(
            "sheet-tool-fill-color".to_owned(),
            (
                format!(
                "Fill colour{}",
                active
                    .fill
                    .map(|color| format!(", {}", color_name(color)))
                    .unwrap_or_default()
            ),
                "Fill colour",
            ),
            fill_color,
            None,
            active.fill.is_some() || menu_open == Some(ToolbarMenu::FillColor),
            ToolbarAction::OpenMenu(ToolbarMenu::FillColor),
        ))
        .child(ui.button(
            "sheet-condfmt-btn",
            (
                "Conditional formatting rules",
                "Conditional formatting rules",
            ),
            46.0,
            state.spreadsheet.condfmt.open,
            ToolbarAction::ToggleCondFmt,
            glyph(palette, "Rules", state.spreadsheet.condfmt.open),
        ));
    if !compact {
        let frozen = !state
            .spreadsheet
            .active_sheet_overview()
            .map(|sheet| sheet.frozen)
            .unwrap_or_default()
            .is_empty();
        bar = bar.child(ui.button(
            "sheet-tool-freeze",
            ("Freeze panes", "Freeze rows and columns"),
            50.0,
            frozen,
            ToolbarAction::OpenMenu(ToolbarMenu::Freeze),
            glyph(palette, "Freeze", frozen),
        ));
    }
    bar = bar.child(menu_button(
        palette,
        "sheet-tool-more",
        "More formatting",
        "More formatting",
        "⋯",
        menu_open == Some(ToolbarMenu::More),
        ToolbarAction::OpenMenu(ToolbarMenu::More),
    ));
    bar
}

/// Builds the open toolbar menu panel, anchored over the grid, if any.
#[must_use]
pub fn menu_panel(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let menu = state.spreadsheet.toolbar.menu?;
    let active = state
        .spreadsheet
        .prepared_formats
        .resolve(active_cell(state));
    let content = match menu {
        ToolbarMenu::TextColor => color_row(palette, &active, false),
        ToolbarMenu::FillColor => color_row(palette, &active, true),
        ToolbarMenu::Date => date_row(palette, &active),
        ToolbarMenu::Align => align_row(palette, &active),
        ToolbarMenu::Decimals => decimals_row(palette),
        ToolbarMenu::Freeze => freeze_row(palette, state),
        ToolbarMenu::More => more_panel(palette, state, &active),
    };
    let anchor_key = match menu {
        ToolbarMenu::TextColor => "sheet-tool-text-color",
        ToolbarMenu::FillColor => "sheet-tool-fill-color",
        ToolbarMenu::Date => "sheet-tool-date",
        ToolbarMenu::Align => "sheet-tool-align",
        ToolbarMenu::Freeze => "sheet-tool-freeze",
        ToolbarMenu::More | ToolbarMenu::Decimals => "sheet-tool-more",
    };
    let shell = state
        .spreadsheet
        .toolbar
        .shell_rect
        .unwrap_or([0.0, 0.0, 1280.0, 820.0]);
    let anchor = state
        .spreadsheet
        .toolbar
        .rects
        .get(anchor_key)
        .copied()
        .unwrap_or([shell[0] + shell[2] - 70.0, shell[1] + 20.0, 44.0, 26.0]);
    let wanted_width: f32 = match menu {
        ToolbarMenu::TextColor | ToolbarMenu::FillColor => 286.0,
        ToolbarMenu::Date => 420.0,
        ToolbarMenu::Align => 300.0,
        ToolbarMenu::Freeze => 470.0,
        ToolbarMenu::More => 560.0,
        ToolbarMenu::Decimals => 170.0,
    };
    let width = wanted_width.min((shell[2] - 16.0).max(120.0));
    let x = (anchor[0] - shell[0]).clamp(8.0, (shell[2] - width - 8.0).max(8.0));
    let y = (anchor[1] - shell[1]) + anchor[3] + 4.0;
    Some(
        row()
            .key("sheet-toolbar-menu")
            .absolute(x, y)
            .w(width)
            .child(
                palette
                    .style_modal(content.padding(8.0).gap(6.0).w_full().min_w(0.0))
                    .w_full()
                    .min_w(0.0),
            ),
    )
}

fn color_row(palette: &ThemePalette, active: &rain_core::ResolvedCellFormat, fill: bool) -> El {
    let ui = ToolbarPainter { palette };
    let prefix = if fill {
        "sheet-tool-fill"
    } else {
        "sheet-tool-text"
    };
    let mut row_el = row()
        .key(format!("{prefix}-menu"))
        .gap(4.0)
        .center_y()
        .w_full()
        .min_w(0.0)
        .flex_wrap();
    let selected = if fill { active.fill } else { active.text };
    row_el = row_el.child(named_swatch(
        palette,
        ui.color_swatch(
            format!("{prefix}-none"),
            (
                if fill {
                    "No fill".to_owned()
                } else {
                    "Automatic text colour".to_owned()
                },
                if fill {
                    "No fill".to_owned()
                } else {
                    "Automatic text colour".to_owned()
                },
            ),
            None,
            None,
            selected.is_none(),
            if fill {
                ToolbarAction::FillColor(None)
            } else {
                ToolbarAction::TextColor(None)
            },
        ),
        if fill { "None" } else { "Auto" },
    ));
    for color in ALL_COLORS {
        let name = color_name(color);
        let label = if fill {
            format!("Fill {name}")
        } else {
            format!("Text {name}")
        };
        let action = if fill {
            ToolbarAction::FillColor(Some(color))
        } else {
            ToolbarAction::TextColor(Some(color))
        };
        row_el = row_el.child(named_swatch(
            palette,
            ui.color_swatch(
                format!("{prefix}-{}", color.as_str()),
                (label.clone(), label),
                fill.then(|| named_fill(palette, color)),
                (!fill).then(|| named_text(palette, color)),
                selected == Some(color),
                action,
            ),
            name,
        ));
    }
    row_el
}

fn named_swatch(palette: &ThemePalette, swatch: El, name: &str) -> El {
    col().gap(2.0).center().child(swatch).child(
        text(name.to_owned())
            .font(palette.ui_font(9.5, 500.0))
            .color(palette.fg_muted),
    )
}

fn date_row(palette: &ThemePalette, active: &rain_core::ResolvedCellFormat) -> El {
    let ui = ToolbarPainter { palette };
    let current = active.number_format.as_deref();
    let mut row_el = row()
        .key("sheet-tool-date-menu")
        .gap(4.0)
        .center_y()
        .w_full()
        .min_w(0.0)
        .flex_wrap();
    for (key, code, label) in DATE_OPTIONS {
        let selected = current == Some(code) || (code.is_empty() && current.is_none());
        let action = if code.is_empty() {
            ToolbarAction::SetNumber("")
        } else {
            ToolbarAction::SetNumber(code)
        };
        row_el = row_el.child(ui.button(
            key,
            (label, label),
            if code.is_empty() { 86.0 } else { 116.0 },
            selected,
            action,
            glyph(palette, label, selected),
        ));
    }
    row_el
}

fn align_row(palette: &ThemePalette, active: &rain_core::ResolvedCellFormat) -> El {
    let ui = ToolbarPainter { palette };
    let mut row_el = row().key("sheet-tool-align-menu").gap(4.0).center_y();
    for (key, label, alignment) in [
        ("sheet-tool-align-auto", "Auto", Alignment::Auto),
        ("sheet-tool-align-left", "Left", Alignment::Left),
        ("sheet-tool-align-center", "Center", Alignment::Center),
        ("sheet-tool-align-right", "Right", Alignment::Right),
    ] {
        let selected = active.align == alignment;
        row_el = row_el.child(ui.button(
            key,
            (label, label),
            62.0,
            selected,
            ToolbarAction::Align(alignment),
            glyph(palette, label, selected),
        ));
    }
    row_el
}

fn decimals_row(palette: &ThemePalette) -> El {
    row()
        .key("sheet-tool-decimals-menu")
        .gap(4.0)
        .center_y()
        .child(menu_button(
            palette,
            "sheet-tool-decimals-menu-fewer",
            "Fewer decimals",
            "Fewer decimals",
            ".0",
            false,
            ToolbarAction::DecimalsFewer,
        ))
        .child(menu_button(
            palette,
            "sheet-tool-decimals-menu-more",
            "More decimals",
            "More decimals",
            ".00",
            false,
            ToolbarAction::DecimalsMore,
        ))
}

fn freeze_row(palette: &ThemePalette, state: &RainApp) -> El {
    let ui = ToolbarPainter { palette };
    let frozen = state
        .spreadsheet
        .active_sheet_overview()
        .map(|sheet| sheet.frozen)
        .unwrap_or_default();
    row()
        .key("sheet-tool-freeze-menu")
        .gap(4.0)
        .center_y()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .child(ui.button(
            "sheet-tool-freeze-selection",
            (
                "Freeze at selection",
                "Freeze rows above and columns left of the selection",
            ),
            142.0,
            false,
            ToolbarAction::FreezeSelection,
            glyph(palette, "Freeze at selection", false),
        ))
        .child(ui.button(
            "sheet-tool-freeze-first-row",
            ("Freeze first row", "Freeze first row"),
            108.0,
            frozen.rows > 0 && frozen.columns == 0,
            ToolbarAction::FreezeFirstRow,
            glyph(palette, "First row", false),
        ))
        .child(ui.button(
            "sheet-tool-freeze-first-column",
            ("Freeze first column", "Freeze first column"),
            122.0,
            frozen.columns > 0 && frozen.rows == 0,
            ToolbarAction::FreezeFirstColumn,
            glyph(palette, "First column", false),
        ))
        .child(ui.button(
            "sheet-tool-unfreeze",
            ("Unfreeze", "Unfreeze panes"),
            78.0,
            frozen.is_empty(),
            ToolbarAction::Unfreeze,
            glyph(palette, "Unfreeze", false),
        ))
}

fn more_panel(
    palette: &ThemePalette,
    state: &RainApp,
    active: &rain_core::ResolvedCellFormat,
) -> El {
    let ui = ToolbarPainter { palette };
    let mut col_el = row()
        .key("sheet-tool-more-menu")
        .gap(10.0)
        .center_y()
        .w_full()
        .min_w(0.0)
        .flex_wrap();
    let mut style_row = row().gap(1.0).center_y();
    style_row = style_row
        .child(ui.button(
            "sheet-more-underline",
            (
                if active.underline {
                    "Underline, on"
                } else {
                    "Underline, off"
                },
                "Underline (⌘U)",
            ),
            26.0,
            active.underline,
            ToolbarAction::ToggleUnderline,
            glyph(palette, "U", active.underline),
        ))
        .child(ui.button(
            "sheet-more-strike",
            (
                if active.strike {
                    "Strikethrough, on"
                } else {
                    "Strikethrough, off"
                },
                "Strikethrough",
            ),
            26.0,
            active.strike,
            ToolbarAction::ToggleStrike,
            glyph(palette, "S", active.strike),
        ));
    col_el = col_el.child(style_row);

    let mut numbers = row().gap(2.0).center_y().w_full().min_w(0.0).flex_wrap();
    numbers = numbers
        .child(menu_button(
            palette,
            "sheet-more-currency",
            "Currency",
            "Currency ($#,##0.00)",
            "$",
            active.number_format.as_deref() == Some(CURRENCY_FORMAT),
            ToolbarAction::SetNumber(CURRENCY_FORMAT),
        ))
        .child(menu_button(
            palette,
            "sheet-more-percent",
            "Percentage",
            "Percentage (0.0%)",
            "%",
            active
                .number_format
                .as_deref()
                .is_some_and(|f| f.contains('%')),
            ToolbarAction::SetNumber(PERCENT_FORMAT),
        ))
        .child(menu_button(
            palette,
            "sheet-more-thousands",
            "Thousands",
            "Number with thousands separators (#,##0.00)",
            "1k",
            active.number_format.as_deref() == Some(THOUSANDS_FORMAT),
            ToolbarAction::SetNumber(THOUSANDS_FORMAT),
        ))
        .child(menu_button(
            palette,
            "sheet-more-plain",
            "Plain number",
            "Plain (General) number format",
            "Abc",
            active.number_format.is_none(),
            ToolbarAction::SetNumber(""),
        ))
        .child(menu_button(
            palette,
            "sheet-more-decimals-fewer",
            "Fewer decimals",
            "Fewer decimals",
            ".0",
            false,
            ToolbarAction::DecimalsFewer,
        ))
        .child(menu_button(
            palette,
            "sheet-more-decimals-more",
            "More decimals",
            "More decimals",
            ".00",
            false,
            ToolbarAction::DecimalsMore,
        ));
    col_el = col_el.child(numbers);

    let dates = date_row(palette, active);
    col_el = col_el.child(dates).child(align_row(palette, active));
    col_el = col_el.child(
        row()
            .key("sheet-more-colors")
            .gap(10.0)
            .center_y()
            .w_full()
            .min_w(0.0)
            .flex_wrap()
            .child(
                row()
                    .gap(2.0)
                    .center_y()
                    .child(
                        text("Text")
                            .font(palette.ui_font(11.0, 550.0))
                            .color(palette.fg_muted),
                    )
                    .child(menu_color_choices(palette, active, false)),
            )
            .child(
                row()
                    .gap(2.0)
                    .center_y()
                    .child(
                        text("Fill")
                            .font(palette.ui_font(11.0, 550.0))
                            .color(palette.fg_muted),
                    )
                    .child(menu_color_choices(palette, active, true)),
            ),
    );
    col_el = col_el.child(freeze_row(palette, state));
    col_el
}

fn menu_color_choices(
    palette: &ThemePalette,
    active: &rain_core::ResolvedCellFormat,
    fill: bool,
) -> El {
    let ui = ToolbarPainter { palette };
    let prefix = if fill {
        "sheet-more-fill"
    } else {
        "sheet-more-text"
    };
    let selected = if fill { active.fill } else { active.text };
    let mut row_el = row().gap(2.0).center_y();
    row_el = row_el.child(ui.color_swatch(
        format!("{prefix}-none"),
        (
            if fill {
                "No fill".to_owned()
            } else {
                "Automatic text colour".to_owned()
            },
            if fill {
                "No fill".to_owned()
            } else {
                "Automatic text colour".to_owned()
            },
        ),
        None,
        None,
        selected.is_none(),
        if fill {
            ToolbarAction::FillColor(None)
        } else {
            ToolbarAction::TextColor(None)
        },
    ));
    for color in ALL_COLORS {
        let name = color_name(color);
        let label = if fill {
            format!("Fill {name}")
        } else {
            format!("Text {name}")
        };
        row_el = row_el.child(ui.color_swatch(
            format!("{prefix}-{}", color.as_str()),
            (label.clone(), label),
            fill.then(|| named_fill(palette, color)),
            (!fill).then(|| named_text(palette, color)),
            selected == Some(color),
            if fill {
                ToolbarAction::FillColor(Some(color))
            } else {
                ToolbarAction::TextColor(Some(color))
            },
        ));
    }
    row_el
}

/// Handles keyboard navigation while a toolbar menu is open.
pub fn handle_menu_key(app: &mut RainApp, key: &rune::Key, _tx: &mut Tx) -> bool {
    if app.spreadsheet.toolbar.menu.is_none() {
        return false;
    }
    match key {
        rune::Key::Escape => {
            app.spreadsheet.toolbar.menu = None;
            true
        }
        _ => false,
    }
}

/// Convenience for tests: the current cell's resolved formats.
#[must_use]
pub fn active_format(app: &RainApp) -> rain_core::ResolvedCellFormat {
    app.spreadsheet.prepared_formats.resolve(active_cell(app))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_adjustment_keeps_currency_percent_and_thousands() {
        assert_eq!(adjust_decimals(Some("$#,##0.00"), true), "$#,##0.000");
        assert_eq!(adjust_decimals(Some("$#,##0.000"), false), "$#,##0.00");
        assert_eq!(adjust_decimals(Some("0.0%"), false), "0%");
        assert_eq!(adjust_decimals(Some("0%"), true), "0.0%");
        assert_eq!(adjust_decimals(Some("#,##0"), true), "#,##0.0");
        assert_eq!(adjust_decimals(None, true), "0.0");
        assert_eq!(adjust_decimals(None, false), "0");
    }
}
