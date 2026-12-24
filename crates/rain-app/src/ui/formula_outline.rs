//! Coloured reference highlights in formula text and outline boxes over the grid.

use rain_core::{CellRange, MAX_COLUMNS, MAX_ROWS};
use rune::{El, TextHighlight, el, text};

use crate::app::RainApp;
use crate::reference_pick::{outline_formula_references, reference_named_color};
use crate::spreadsheet::{HEADING_HEIGHT, HEADING_WIDTH, ROW_HEIGHT, named_fill, named_text};
use crate::spreadsheet_edit::EditMode;
use crate::ui::theme::ThemePalette;

/// Text highlights for every visible-Sheet reference in the formula being edited.
#[must_use]
pub fn formula_text_highlights(state: &RainApp, palette: &ThemePalette) -> Vec<TextHighlight> {
    let spreadsheet = &state.spreadsheet;
    let edit = &spreadsheet.edit;
    if edit.mode == EditMode::Select || !edit.buffer.text.starts_with('=') {
        return Vec::new();
    }
    let Some(visible) = spreadsheet.active_sheet_name() else {
        return Vec::new();
    };
    let edit_sheet = edit.edit_sheet.as_deref().unwrap_or(visible);
    let mut highlights = Vec::new();
    for outline in outline_formula_references(&edit.buffer.text, edit_sheet, visible) {
        let named = reference_named_color(outline.color_index);
        let fill = named_fill(palette, named);
        let fg = named_text(palette, named);
        for (index, span) in outline.occurrences.iter().enumerate() {
            highlights.push(
                TextHighlight::new(span.clone(), fill)
                    .color(fg)
                    .ring(fg, 1.0)
                    .key(format!("sheet-ref-text-{}-{index}", outline.ordinal)),
            );
        }
    }
    highlights
}

#[derive(Clone, Copy, Debug)]
struct RowSegment {
    start: usize,
    end: usize,
    frozen: bool,
}

#[derive(Clone, Copy, Debug)]
struct ColSegment {
    start: usize,
    end: usize,
    frozen: bool,
}

#[allow(clippy::too_many_arguments)]
struct Geometry<'a> {
    frozen_rows: usize,
    frozen_cols: usize,
    scroll_x: f64,
    scroll_y: f64,
    body_x0: f64,
    body_y0: f64,
    view_w: f64,
    view_h: f64,
    offsets: &'a [f32],
}

impl Geometry<'_> {
    fn column_x(&self, col0: usize, frozen: bool) -> f64 {
        let offset = f64::from(self.offsets.get(col0).copied().unwrap_or(0.0));
        if frozen {
            f64::from(HEADING_WIDTH) + offset
        } else {
            f64::from(HEADING_WIDTH) + offset - self.scroll_x
        }
    }

    fn column_end_x(&self, col0: usize, frozen: bool) -> f64 {
        let offset = f64::from(self.offsets.get(col0 + 1).copied().unwrap_or(0.0));
        if frozen {
            f64::from(HEADING_WIDTH) + offset
        } else {
            f64::from(HEADING_WIDTH) + offset - self.scroll_x
        }
    }

    fn row_y(&self, row0: usize, frozen: bool) -> f64 {
        let raw = f64::from(HEADING_HEIGHT) + row0 as f64 * f64::from(ROW_HEIGHT);
        if frozen { raw } else { raw - self.scroll_y }
    }

    fn row_end_y(&self, row0: usize, frozen: bool) -> f64 {
        self.row_y(row0 + 1, frozen)
    }

    fn row_segments(&self, top0: usize, bottom0: usize) -> Vec<RowSegment> {
        let max_row = (MAX_ROWS - 1) as usize;
        let mut segments = Vec::with_capacity(2);
        if self.frozen_rows > 0 && top0 < self.frozen_rows {
            let end = bottom0.min(self.frozen_rows - 1);
            if top0 <= end {
                segments.push(RowSegment {
                    start: top0,
                    end,
                    frozen: true,
                });
            }
        }
        let body_start = self.frozen_rows;
        if bottom0 >= body_start && body_start <= max_row {
            let first_guess = ((self.body_y0 + self.scroll_y - f64::from(HEADING_HEIGHT))
                / f64::from(ROW_HEIGHT))
            .floor() as i64
                - 1;
            let last_guess = ((self.view_h + self.scroll_y - f64::from(HEADING_HEIGHT))
                / f64::from(ROW_HEIGHT))
            .ceil() as i64
                + 1;
            let first = (first_guess.max(body_start as i64)).max(0) as usize;
            let last = (last_guess.min(max_row as i64)).max(0) as usize;
            let start = top0.max(body_start).max(first);
            let end = bottom0.min(last);
            if start <= end && start <= max_row {
                segments.push(RowSegment {
                    start,
                    end: end.min(max_row),
                    frozen: false,
                });
            }
        }
        segments
    }

    fn column_segments(&self, left0: usize, right0: usize) -> Vec<ColSegment> {
        let max_col = (MAX_COLUMNS - 1) as usize;
        let mut segments = Vec::with_capacity(2);
        if self.frozen_cols > 0 && left0 < self.frozen_cols {
            let end = right0.min(self.frozen_cols - 1);
            if left0 <= end {
                segments.push(ColSegment {
                    start: left0,
                    end,
                    frozen: true,
                });
            }
        }
        let body_start = self.frozen_cols;
        if right0 >= body_start && body_start <= max_col {
            let content_left = self.body_x0 - f64::from(HEADING_WIDTH) + self.scroll_x;
            let content_right = self.view_w - f64::from(HEADING_WIDTH) + self.scroll_x;
            let mut lo = body_start;
            let mut hi = max_col + 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let end_x = f64::from(self.offsets.get(mid + 1).copied().unwrap_or(0.0));
                if end_x <= content_left {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let first = lo.max(body_start).min(max_col + 1);
            let mut lo = body_start;
            let mut hi = max_col + 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let start_x = f64::from(self.offsets.get(mid).copied().unwrap_or(0.0));
                if start_x < content_right {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let last = lo.saturating_sub(1).min(max_col);
            let start = left0.max(body_start).max(first);
            let end = right0.min(last);
            if start <= end && start <= max_col {
                segments.push(ColSegment {
                    start,
                    end: end.min(max_col),
                    frozen: false,
                });
            }
        }
        segments
    }
}

#[derive(Clone, Copy, Debug)]
struct OutlineBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    top: bool,
    right: bool,
    bottom: bool,
    left: bool,
}

fn outline_boxes(geometry: &Geometry<'_>, range: CellRange) -> Vec<OutlineBox> {
    let top0 = range.start.row.min(range.end.row).saturating_sub(1) as usize;
    let bottom0 = range.start.row.max(range.end.row).saturating_sub(1) as usize;
    let left0 = range.start.column.min(range.end.column).saturating_sub(1) as usize;
    let right0 = range.start.column.max(range.end.column).saturating_sub(1) as usize;
    let rows = geometry.row_segments(top0, bottom0);
    let cols = geometry.column_segments(left0, right0);
    let mut boxes = Vec::with_capacity(4);
    for &row in &rows {
        let y0_raw = geometry.row_y(row.start, row.frozen);
        let y1_raw = geometry.row_end_y(row.end, row.frozen);
        let (pane_y0, pane_y1) = if row.frozen {
            (
                f64::from(HEADING_HEIGHT),
                geometry.body_y0.min(geometry.view_h),
            )
        } else {
            (geometry.body_y0, geometry.view_h)
        };
        for &col in &cols {
            let x0_raw = geometry.column_x(col.start, col.frozen);
            let x1_raw = geometry.column_end_x(col.end, col.frozen);
            let (pane_x0, pane_x1) = if col.frozen {
                (
                    f64::from(HEADING_WIDTH),
                    geometry.body_x0.min(geometry.view_w),
                )
            } else {
                (geometry.body_x0, geometry.view_w)
            };
            let x0 = x0_raw.max(pane_x0).max(f64::from(HEADING_WIDTH));
            let x1 = x1_raw.min(pane_x1).min(geometry.view_w);
            let y0 = y0_raw.max(pane_y0).max(f64::from(HEADING_HEIGHT));
            let y1 = y1_raw.min(pane_y1).min(geometry.view_h);
            if x1 - x0 < 0.5 || y1 - y0 < 0.5 {
                continue;
            }
            let top = row.start == top0 && y0_raw >= pane_y0 - 0.5;
            let bottom = row.end == bottom0 && y1_raw <= pane_y1 + 0.5;
            let left = col.start == left0 && x0_raw >= pane_x0 - 0.5;
            let right = col.end == right0 && x1_raw <= pane_x1 + 0.5;
            boxes.push(OutlineBox {
                x0: x0 as f32,
                y0: y0 as f32,
                x1: x1 as f32,
                y1: y1 as f32,
                top,
                right,
                bottom,
                left,
            });
        }
    }
    boxes
}

/// Draws outline boxes and numbered badges for visible-Sheet formula references.
#[must_use]
pub fn reference_layer(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let spreadsheet = &state.spreadsheet;
    let edit = &spreadsheet.edit;
    if edit.mode == EditMode::Select || !edit.buffer.text.starts_with('=') {
        return None;
    }
    let visible = spreadsheet.active_sheet_name()?;
    let edit_sheet = edit.edit_sheet.as_deref().unwrap_or(visible);
    let outlines = outline_formula_references(&edit.buffer.text, edit_sheet, visible);
    if outlines.is_empty() {
        return None;
    }
    let (view_w, view_h) = spreadsheet.grid.viewport_size();
    if !(view_w > 0.0 && view_h > 0.0) {
        return None;
    }
    let frozen = spreadsheet.frozen();
    let (scroll_x, scroll_y) = spreadsheet.grid.scroll_offset_f64();
    let offsets = spreadsheet.col_offsets.as_slice();
    let frozen_cols = frozen.columns as usize;
    let frozen_rows = frozen.rows as usize;
    let body_x0 =
        f64::from(HEADING_WIDTH) + f64::from(offsets.get(frozen_cols).copied().unwrap_or(0.0));
    let body_y0 = f64::from(HEADING_HEIGHT) + frozen_rows as f64 * f64::from(ROW_HEIGHT);
    let geometry = Geometry {
        frozen_rows,
        frozen_cols,
        scroll_x,
        scroll_y,
        body_x0,
        body_y0,
        view_w: f64::from(view_w),
        view_h: f64::from(view_h),
        offsets,
    };
    let mut layer = el()
        .key("sheet-ref-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .inert();
    let mut any = false;
    for outline in &outlines {
        let named = reference_named_color(outline.color_index);
        let color = named_text(palette, named);
        let boxes = outline_boxes(&geometry, outline.range);
        let inset = outline.ordinal.min(3) as f32 * 1.5;
        for (index, item) in boxes.iter().enumerate() {
            any = true;
            let x0 = item.x0 + inset;
            let y0 = item.y0 + inset;
            let width = (item.x1 - item.x0 - inset * 2.0).max(1.0);
            let height = (item.y1 - item.y0 - inset * 2.0).max(1.0);
            let widths = [
                if item.top { 2.0 } else { 0.0 },
                if item.right { 2.0 } else { 0.0 },
                if item.bottom { 2.0 } else { 0.0 },
                if item.left { 2.0 } else { 0.0 },
            ];
            layer = layer.child(
                el().key(format!("sheet-ref-outline-{}-{index}", outline.ordinal))
                    .absolute(x0, y0)
                    .w(width)
                    .h(height)
                    .fill(color.alpha(0.05))
                    .border_sides(widths, color)
                    .inert(),
            );
            layer = layer.child(
                el().key(format!("sheet-ref-badge-{}-{index}", outline.ordinal))
                    .absolute(x0 + 2.0, y0 + 2.0)
                    .w(14.0)
                    .h(14.0)
                    .radius(3.0)
                    .center()
                    .fill(palette.surface)
                    .border(1.0, color)
                    .child(
                        text((outline.ordinal + 1).to_string())
                            .font(palette.ui_font(9.0, 700.0))
                            .color(color),
                    )
                    .inert(),
            );
        }
    }
    any.then_some(layer)
}
