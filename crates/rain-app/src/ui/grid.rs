//! Reusable 2D spreadsheet grid built on Rune's `virtual_rows` and sticky edges.
//!
//! The caller supplies the number of rows and columns, cell contents, column sizes,
//! row height and frozen row/column counts. A `ColumnPlan` mounts frozen leading columns
//! and the columns near the viewport, filling the gaps with fixed-width spacers so every
//! column keeps its exact x position. Rows are virtualized vertically; frozen rows and the
//! column-heading row are built outside `virtual_rows` so they stay sticky while the body
//! scrolls underneath.

use std::cell::Cell;
use std::rc::Rc;

use rune::{
    Color, Direction, El, GrowthSpec, ScrollSpec, Shadow, TextStyle, Tx, col, el, row, text,
};
use rune_headless::TableRole;
use rune_headless::table::{aria_cell, aria_column_header, aria_row, aria_row_header, aria_table};

use crate::ui::theme::ThemePalette;

type ColWidthFn<S> = Rc<dyn Fn(&S, usize) -> f32>;
type CellFn<S> = Rc<dyn Fn(&S, usize, usize) -> String>;

const INITIAL_VIEW_W: f32 = 1280.0;
const OVERSCAN_RATIO: f32 = 0.5;
const MIN_OVERSCAN: f32 = 200.0;
const EDGE_RATIO: f32 = 0.5;

/// Shared scroll-window state owned by the grid's caller.
///
/// Cloning the handle lets layout callbacks update the window anchor without needing
/// mutable access to the caller's state during layout.
#[derive(Clone)]
pub struct GridState {
    inner: Rc<GridStateInner>,
}

struct GridStateInner {
    viewport_x: Cell<f32>,
    viewport_w: Cell<f32>,
    anchor_x: Cell<f32>,
    rtl: Cell<bool>,
}

impl Default for GridState {
    fn default() -> Self {
        Self::new()
    }
}

impl GridState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Rc::new(GridStateInner {
                viewport_x: Cell::new(0.0),
                viewport_w: Cell::new(0.0),
                anchor_x: Cell::new(0.0),
                rtl: Cell::new(false),
            }),
        }
    }

    fn viewport_w(&self) -> f32 {
        self.inner.viewport_w.get()
    }

    fn anchor_x(&self) -> f32 {
        self.inner.anchor_x.get()
    }
}

pub fn viewport_key(prefix: &str) -> String {
    format!("{prefix}-viewport")
}

pub fn content_key(prefix: &str) -> String {
    format!("{prefix}-content")
}

pub fn header_key(prefix: &str) -> String {
    format!("{prefix}-header")
}

pub fn corner_key(prefix: &str) -> String {
    format!("{prefix}-corner")
}

pub fn column_header_key(prefix: &str, col: usize) -> String {
    format!("{prefix}-colhead-{col}")
}

pub fn row_header_key(prefix: &str, row: usize) -> String {
    format!("{prefix}-rowhead-{row}")
}

pub fn cell_key(prefix: &str, row: usize, col: usize) -> String {
    format!("{prefix}-cell-{row}-{col}")
}

fn row_key(prefix: &str, row: usize) -> String {
    format!("{prefix}-row-{row}")
}

fn spacer_el(key: String, width: f32) -> El {
    el().key(key).w(width).min_w(width).h(0.0).a11y_hidden()
}

fn opaque(c: Color) -> Color {
    Color { a: 1.0, ..c }
}

fn finite_positive(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        fallback
    }
}

fn finite_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ColumnItem {
    Spacer {
        width: f32,
    },
    Col {
        index: usize,
        frozen_left: Option<f32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BandParams {
    total: f32,
    frozen_w: f32,
    effective_w: f32,
    anchor_x: f32,
    win_start_x: f32,
    win_end_x: f32,
    at_start: bool,
    at_end: bool,
    margin: f32,
}

impl BandParams {
    fn contains(self, scroll_x: f32) -> bool {
        if !scroll_x.is_finite() || (scroll_x - self.anchor_x).abs() < 1.0 {
            return true;
        }
        let visible_right = self.effective_w.max(self.frozen_w);
        let left_ok =
            self.at_start || self.win_start_x <= scroll_x + self.frozen_w - self.margin + 0.5;
        let right_ok =
            self.at_end || self.win_end_x >= scroll_x + visible_right + self.margin - 0.5;
        left_ok && right_ok
    }
}

#[derive(Clone, Debug)]
struct ColumnPlan {
    items: Vec<ColumnItem>,
    total_width: f32,
    frozen_active: bool,
    band: Option<BandParams>,
}

impl ColumnPlan {
    fn compute(sizes: &[f32], frozen_leading: usize, view_w: f32, anchor_x: f32) -> Self {
        let n = sizes.len();
        let mut xs = Vec::with_capacity(n + 1);
        xs.push(0.0f32);
        for &w in sizes {
            let next = xs.last().copied().unwrap_or(0.0) + w;
            xs.push(if next.is_finite() { next } else { f32::MAX });
        }
        let total = xs[n];
        let effective_w = if view_w.is_finite() && view_w > 0.0 {
            view_w
        } else {
            INITIAL_VIEW_W
        };
        let overflowing = total > effective_w + 0.5;
        let lead = frozen_leading.min(n);
        let frozen_active = overflowing && lead > 0;
        let windowing_active = overflowing && lead < n;

        if !windowing_active {
            let items = (0..n)
                .map(|index| ColumnItem::Col {
                    index,
                    frozen_left: (frozen_active && index < lead).then(|| xs[index]),
                })
                .collect();
            return Self {
                items,
                total_width: total,
                frozen_active,
                band: None,
            };
        }

        let overscan = finite_non_neg(effective_w * OVERSCAN_RATIO).max(MIN_OVERSCAN);
        let edge = overscan * EDGE_RATIO;
        let margin = (overscan - edge).max(0.0);
        let max_scroll = finite_non_neg(total - effective_w);
        let clamped_anchor = finite_non_neg(anchor_x).min(max_scroll);
        let frozen_w = xs[lead];
        let win_left = (clamped_anchor + frozen_w - overscan).clamp(frozen_w, total);
        let win_right = (clamped_anchor + effective_w + overscan)
            .min(total)
            .max(win_left);
        let win_start =
            (lead + xs[lead + 1..=n].partition_point(|&right| right <= win_left)).min(n);
        let win_end =
            (lead + xs[lead..n].partition_point(|&left| left < win_right)).clamp(win_start, n);

        let mut items = Vec::with_capacity(lead + (win_end - win_start) + 4);
        for (index, &left) in xs[..lead].iter().enumerate() {
            items.push(ColumnItem::Col {
                index,
                frozen_left: Some(left),
            });
        }
        let mut cur_x = frozen_w;
        for index in win_start..win_end {
            let gap = xs[index] - cur_x;
            if gap.is_finite() && gap > 0.01 {
                items.push(ColumnItem::Spacer { width: gap });
            }
            items.push(ColumnItem::Col {
                index,
                frozen_left: None,
            });
            cur_x = xs[index + 1];
        }
        let tail = total - cur_x;
        if tail.is_finite() && tail > 0.01 {
            items.push(ColumnItem::Spacer { width: tail });
        }

        let band = BandParams {
            total,
            frozen_w,
            effective_w,
            anchor_x: clamped_anchor,
            win_start_x: xs[win_start],
            win_end_x: xs[win_end],
            at_start: win_start == lead,
            at_end: win_end == n,
            margin,
        };
        Self {
            items,
            total_width: total,
            frozen_active,
            band: Some(band),
        }
    }
}

struct RowRender<S: 'static> {
    key: String,
    palette: ThemePalette,
    plan: Rc<ColumnPlan>,
    sizes: Rc<[f32]>,
    row_height: f32,
    heading_width: f32,
    frozen_cols: usize,
    cell_font: TextStyle,
    heading_font: TextStyle,
    cell: CellFn<S>,
}

impl<S: 'static> RowRender<S> {
    fn divider_shadow(&self) -> Shadow {
        Shadow {
            x: 1.0,
            y: 0.0,
            blur: 0.0,
            spread: 0.0,
            color: self.palette.border_strong,
            inset: false,
        }
    }

    fn heading_cell(&self, r: usize) -> El {
        let label = (r + 1).to_string();
        let mut cell = aria_row_header(row(), label.clone(), Some(1))
            .key(row_header_key(&self.key, r))
            .w(self.heading_width)
            .min_w(self.heading_width)
            .h_full()
            .px(5.0)
            .justify_end()
            .center_y()
            .clip_soft(0.0)
            .fill(opaque(self.palette.well))
            .border(1.0, self.palette.border);
        if self.plan.frozen_active {
            cell = cell.sticky_left(0.0).fill(opaque(self.palette.well));
            if self.frozen_cols == 0 {
                cell = cell.stuck_shadow(self.divider_shadow());
            }
        }
        cell.child(
            text(label)
                .font(self.heading_font)
                .color(self.palette.fg_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
    }

    fn data_cell(&self, s: &S, r: usize, col: usize, width: f32, frozen_left: Option<f32>) -> El {
        let value = (self.cell)(s, r, col);
        let mut cell = aria_cell(row(), true, Some(col + 2), None)
            .key(cell_key(&self.key, r, col))
            .w(width)
            .min_w(width)
            .h_full()
            .px(6.0)
            .center_y()
            .clip_soft(0.0)
            .fill(opaque(self.palette.bg))
            .border(1.0, self.palette.border);
        if let Some(inset) = frozen_left {
            cell = cell.sticky_left(inset).fill(opaque(self.palette.bg));
            if col + 1 == self.frozen_cols {
                cell = cell.stuck_shadow(self.divider_shadow());
            }
        }
        cell.child(
            text(value)
                .font(self.cell_font)
                .color(self.palette.fg)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
    }

    fn row(&self, s: &S, r: usize, sticky_top: Option<f32>) -> El {
        let mut r_el = aria_row(
            row().key(row_key(&self.key, r)).w_full().h(self.row_height),
            None,
            Some(r + 2),
            None,
        );
        if let Some(inset) = sticky_top {
            r_el = r_el.fill(opaque(self.palette.bg)).sticky_top(inset);
        }
        let mut spacer_idx = 0usize;
        for item in &self.plan.items {
            match *item {
                ColumnItem::Spacer { width } => {
                    r_el = r_el.child(spacer_el(format!("{}-sp-{spacer_idx}", self.key), width));
                    spacer_idx += 1;
                }
                ColumnItem::Col { index, frozen_left } => {
                    if index == 0 {
                        r_el = r_el.child(self.heading_cell(r));
                    } else {
                        let col = index - 1;
                        let width = self.sizes.get(index).copied().unwrap_or(80.0);
                        r_el = r_el.child(self.data_cell(s, r, col, width, frozen_left));
                    }
                }
            }
        }
        r_el
    }
}

fn column_label(mut col: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    chars.reverse();
    String::from_utf8(chars).unwrap_or_default()
}

struct HeaderSpec<'a> {
    key: &'a str,
    palette: ThemePalette,
    plan: &'a Rc<ColumnPlan>,
    sizes: &'a Rc<[f32]>,
    heading_width: f32,
    heading_height: f32,
    frozen_cols: usize,
    header_font: TextStyle,
}

fn header_row(spec: HeaderSpec<'_>) -> El {
    let HeaderSpec {
        key,
        palette,
        plan,
        sizes,
        heading_width,
        heading_height,
        frozen_cols,
        header_font,
    } = spec;
    let mut h = aria_row(
        row()
            .key(header_key(key))
            .w_full()
            .h(heading_height)
            .fill(opaque(palette.well))
            .sticky_top(0.0),
        None,
        Some(1),
        None,
    );
    let divider = Shadow {
        x: 1.0,
        y: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: palette.border_strong,
        inset: false,
    };
    let mut spacer_idx = 0usize;
    for item in &plan.items {
        match *item {
            ColumnItem::Spacer { width } => {
                h = h.child(spacer_el(format!("{key}-hsp-{spacer_idx}"), width));
                spacer_idx += 1;
            }
            ColumnItem::Col { index, frozen_left } => {
                if index == 0 {
                    let mut corner = aria_column_header(row(), "Row numbers", None, Some(1))
                        .key(corner_key(key))
                        .w(heading_width)
                        .min_w(heading_width)
                        .h_full()
                        .fill(opaque(palette.well))
                        .border(1.0, palette.border);
                    if plan.frozen_active {
                        corner = corner.sticky_left(0.0).fill(opaque(palette.well));
                        if frozen_cols == 0 {
                            corner = corner.stuck_shadow(divider);
                        }
                    }
                    h = h.child(corner);
                } else {
                    let col = index - 1;
                    let label = column_label(col);
                    let width = sizes.get(index).copied().unwrap_or(80.0);
                    let mut cell = aria_column_header(row(), label.clone(), None, Some(col + 2))
                        .key(column_header_key(key, col))
                        .w(width)
                        .min_w(width)
                        .h_full()
                        .px(6.0)
                        .justify_center()
                        .center_y()
                        .clip_soft(0.0)
                        .fill(opaque(palette.well))
                        .border(1.0, palette.border);
                    if let Some(inset) = frozen_left {
                        cell = cell.sticky_left(inset).fill(opaque(palette.well));
                        if col + 1 == frozen_cols {
                            cell = cell.stuck_shadow(divider);
                        }
                    }
                    h = h.child(
                        cell.child(
                            text(label)
                                .font(header_font)
                                .color(palette.fg_muted)
                                .truncate()
                                .shrink()
                                .min_w(0.0),
                        ),
                    );
                }
            }
        }
    }
    h
}

/// A virtualized spreadsheet grid whose contents, sizes and frozen counts come from the caller.
pub struct Grid<S: 'static> {
    key: String,
    rows: usize,
    cols: usize,
    palette: ThemePalette,
    heading_width: f32,
    heading_height: f32,
    row_height: f32,
    frozen_rows: usize,
    frozen_cols: usize,
    col_width: ColWidthFn<S>,
    cell: CellFn<S>,
}

impl<S: 'static> Grid<S> {
    pub fn new(key: impl Into<String>, rows: usize, cols: usize, palette: ThemePalette) -> Self {
        Self {
            key: key.into(),
            rows,
            cols,
            palette,
            heading_width: 48.0,
            heading_height: 26.0,
            row_height: 26.0,
            frozen_rows: 0,
            frozen_cols: 0,
            col_width: Rc::new(|_: &S, _| 100.0),
            cell: Rc::new(|_: &S, _, _| String::new()),
        }
    }

    #[must_use]
    pub fn heading_width(mut self, width: f32) -> Self {
        self.heading_width = finite_positive(width, 48.0);
        self
    }

    #[must_use]
    pub fn heading_height(mut self, height: f32) -> Self {
        self.heading_height = finite_positive(height, 26.0);
        self
    }

    #[must_use]
    pub fn row_height(mut self, height: f32) -> Self {
        self.row_height = finite_positive(height, 26.0);
        self
    }

    #[must_use]
    pub fn frozen_rows(mut self, count: usize) -> Self {
        self.frozen_rows = count;
        self
    }

    #[must_use]
    pub fn frozen_cols(mut self, count: usize) -> Self {
        self.frozen_cols = count;
        self
    }

    #[must_use]
    pub fn col_width(mut self, f: impl Fn(&S, usize) -> f32 + 'static) -> Self {
        self.col_width = Rc::new(f);
        self
    }

    #[must_use]
    pub fn cell(mut self, f: impl Fn(&S, usize, usize) -> String + 'static) -> Self {
        self.cell = Rc::new(f);
        self
    }

    pub fn build(self, grid_state: &GridState, s: &S) -> El {
        let Grid {
            key,
            rows,
            cols,
            palette,
            heading_width,
            heading_height,
            row_height,
            frozen_rows,
            frozen_cols,
            col_width,
            cell,
        } = self;
        let frozen_rows = frozen_rows.min(rows);
        let frozen_cols = frozen_cols.min(cols);
        let heading_width = finite_positive(heading_width, 48.0);
        let heading_height = finite_positive(heading_height, 26.0);
        let row_height = finite_positive(row_height, 26.0);

        let mut sizes = Vec::with_capacity(cols + 1);
        sizes.push(heading_width);
        for c in 0..cols {
            sizes.push(finite_positive((col_width)(s, c), 100.0));
        }
        let sizes: Rc<[f32]> = Rc::from(sizes);
        let frozen_leading = (1 + frozen_cols).min(sizes.len());
        let view_w = grid_state.viewport_w();
        let plan = Rc::new(ColumnPlan::compute(
            &sizes,
            frozen_leading,
            view_w,
            grid_state.anchor_x(),
        ));

        let cell_font = palette.ui_font(12.0, 450.0);
        let header_font = palette.ui_font(11.0, 600.0);
        let heading_font = palette.ui_font(11.0, 500.0);
        let render = Rc::new(RowRender {
            key: key.clone(),
            palette,
            plan: Rc::clone(&plan),
            sizes: Rc::clone(&sizes),
            row_height,
            heading_width,
            frozen_cols,
            cell_font,
            heading_font,
            cell,
        });

        let header = header_row(HeaderSpec {
            key: &key,
            palette,
            plan: &plan,
            sizes: &sizes,
            heading_width,
            heading_height,
            frozen_cols,
            header_font,
        });

        let body_rows = rows.saturating_sub(frozen_rows);
        let row_prefix = key.clone();
        let body_render = Rc::clone(&render);
        let key_fn = move |_: &S, i: usize, emit: &mut dyn FnMut(&str)| {
            let r = frozen_rows + i;
            emit(&row_key(&row_prefix, r));
        };
        let build_row = move |s: &S, i: usize| -> El { body_render.row(s, frozen_rows + i, None) };
        let rows_stack = col()
            .key(format!("{key}-rows"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(body_rows, row_height, key_fn, build_row);

        let total_width = plan.total_width;
        let content_w = total_width.max(view_w);
        let mut content = col()
            .key(content_key(&key))
            .w(if content_w > 0.0 {
                content_w
            } else {
                total_width
            })
            .child(header);
        for r in 0..frozen_rows {
            let inset = heading_height + r as f32 * row_height;
            content = content.child(render.row(s, r, Some(inset)));
        }
        content = content.child(rows_stack);

        if let Some(band) = plan.band {
            let st = grid_state.clone();
            content = content.on_layout_tx(move |_: &mut S, rect: [f32; 4], tx: &mut Tx| {
                let content_x = rect[0];
                if !content_x.is_finite() {
                    tx.live_only();
                    return;
                }
                let vp_x = st.inner.viewport_x.get();
                let vp_w = st.inner.viewport_w.get();
                let effective_w = if vp_w.is_finite() && vp_w > 0.0 {
                    vp_w
                } else {
                    band.effective_w
                };
                let max_scroll = finite_non_neg(band.total - effective_w);
                let raw = (vp_x - content_x).clamp(0.0, max_scroll);
                let rtl = st.inner.rtl.get();
                let scroll_x = if rtl {
                    finite_non_neg(max_scroll - raw).min(max_scroll)
                } else {
                    raw
                };
                if band.contains(scroll_x) {
                    tx.live_only();
                } else {
                    st.inner.anchor_x.set(scroll_x);
                    tx.instant();
                }
            });
        }

        let st_bounds = grid_state.clone();
        let st_scroll = grid_state.clone();
        let viewport = col()
            .key(viewport_key(&key))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_xy()
            .on_scroll_offset(move |pos| {
                st_scroll.inner.rtl.set(pos.direction == Direction::Rtl);
            })
            .on_layout_tx(move |_: &mut S, rect: [f32; 4], tx: &mut Tx| {
                let x = rect[0];
                let w = finite_non_neg(rect[2]);
                let changed = (st_bounds.inner.viewport_x.get() - x).abs() > 0.001
                    || (st_bounds.inner.viewport_w.get() - w).abs() > 0.001;
                st_bounds.inner.viewport_x.set(x);
                st_bounds.inner.viewport_w.set(w);
                if !changed {
                    tx.live_only();
                }
            })
            .child(content);

        aria_table(
            col().key(key).w_full().grow(1.0).min_h(0.0).clip_soft(0.0),
            TableRole::Grid,
            Some("Sheet"),
            Some(rows.saturating_add(1)),
            Some(cols.saturating_add(1)),
        )
        .child(viewport)
    }
}
