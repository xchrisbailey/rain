//! Reusable 2D spreadsheet grid built on Rune's `virtual_rows` and sticky edges.
//!
//! The caller supplies the number of rows and columns, cell contents and styles, column sizes,
//! row height, frozen row/column counts and the current selection. A `ColumnPlan` mounts frozen
//! leading columns and the columns near the viewport, filling the gaps with fixed-width spacers
//! so every column keeps its exact x position. Rows are virtualized vertically; frozen rows and
//! the column-heading row are built outside `virtual_rows` so they stay sticky while the body
//! scrolls underneath.

use std::cell::Cell;
use std::rc::Rc;

use rune::{
    Color, Cursor, Direction, Drag, El, GrowthSpec, Key, KeyEvent, Mods, Phase, PointerPress,
    ScrollSpec, Shadow, TextDecoration, TextStyle, Tx, col, el, row, text,
};
use rune_headless::TableRole;
use rune_headless::table::{
    aria_cell_selected, aria_column_header, aria_row, aria_row_header, aria_table,
};

use crate::ui::theme::ThemePalette;

type ColWidthFn<S> = Rc<dyn Fn(&S, usize) -> f32>;
type CellFn<S> = Rc<dyn Fn(&S, usize, usize) -> GridCell>;
type SelectionFn<S> = Rc<dyn Fn(&S) -> GridSelection>;
type OnSelectionFn<S> = Rc<dyn Fn(&mut S, GridSelection, &mut Tx)>;
type UsedBoundsFn<S> = Rc<dyn Fn(&S) -> Option<(usize, usize)>>;
type DataEdgeFn<S> = Rc<dyn Fn(&mut S, GridCellPos, GridDirection, bool) -> GridEdge>;
type OverlayFn<S> = Rc<dyn Fn(&S) -> Option<El>>;
type PointerPickFn<S> = Rc<dyn Fn(&mut S, GridPointerPick, &mut Tx) -> bool>;

/// Which pointer gesture is offering a selection to the caller's pick handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridPointerPhase {
    Down,
    Move,
}

/// Selection produced by a grid pointer press or drag, before the grid stores it.
#[derive(Clone, Copy, Debug)]
pub struct GridPointerPick {
    pub phase: GridPointerPhase,
    pub selection: GridSelection,
    pub mods: Mods,
}
type DoublePressFn<S> = Rc<dyn Fn(&mut S, &mut Tx)>;
type GateFn<S> = Rc<dyn Fn(&S) -> bool>;

/// Resize gesture phase reported by a column header's edge handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnResizePhase {
    Start,
    Move,
    End,
    Cancel,
}

type OnColumnResizeFn<S> = Rc<dyn Fn(&mut S, usize, ColumnResizePhase, f32, &mut Tx)>;
type OnColumnFitFn<S> = Rc<dyn Fn(&mut S, usize, &mut Tx)>;
type OnHeaderMenuFn<S> = Rc<dyn Fn(&mut S, usize, PointerPress, &mut Tx)>;
type RowLabelFn<S> = Rc<dyn Fn(&S, usize) -> usize>;
type RowHiddenFn<S> = Rc<dyn Fn(&S, usize) -> bool>;
type ColumnBadgeFn<S> = Rc<dyn Fn(&S, usize) -> Option<String>>;

const INITIAL_VIEW_W: f32 = 1280.0;
const INITIAL_VIEW_H: f32 = 600.0;

/// Narrowest rendered column width, leaving room for readable cells and bounded visible blocks.
pub const MIN_COLUMN_WIDTH: f32 = 24.0;
/// Scrolling rows kept visible below any frozen rows.
pub const MIN_SCROLLING_ROWS: usize = 4;
/// Scrolling columns kept visible beside any frozen columns.
pub const MIN_SCROLLING_COLS: usize = 3;
/// Cell grid line thickness in points.
pub const GRID_LINE_WIDTH: f32 = 0.5;

/// Result of asking for a keyboard data-edge jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridEdge {
    /// Jump immediately to this cell.
    Move(GridCellPos),
    /// A server answer is pending; leave the selection untouched for now.
    Deferred,
}

/// Widest row-number label needed for `rows` rows.
#[must_use]
pub fn heading_width_for_rows(rows: usize) -> f32 {
    let digits = rows.max(1).to_string().len() as f32;
    (16.0 + digits * 6.8).max(48.0)
}

/// Caps frozen rows so scrolling rows remain in the viewport.
#[must_use]
pub fn clamp_frozen_rows(
    rows: usize,
    requested: usize,
    row_height: f32,
    heading_height: f32,
    viewport_h: f32,
) -> usize {
    let usable = if viewport_h.is_finite() && viewport_h > 0.0 {
        viewport_h
    } else {
        INITIAL_VIEW_H
    };
    let fit = (((usable - heading_height) / row_height).floor() - MIN_SCROLLING_ROWS as f32)
        .max(0.0) as usize;
    requested.min(rows.saturating_sub(1)).min(fit)
}

/// Caps frozen columns so scrolling columns remain in the viewport.
pub fn clamp_frozen_cols(
    cols: usize,
    requested: usize,
    heading_width: f32,
    viewport_w: f32,
    width_at: impl Fn(usize) -> f32,
) -> usize {
    let usable = if viewport_w.is_finite() && viewport_w > 0.0 {
        viewport_w
    } else {
        INITIAL_VIEW_W
    };
    let available =
        (usable - heading_width - MIN_SCROLLING_COLS as f32 * MIN_COLUMN_WIDTH).max(0.0);
    let limit = requested.min(cols.saturating_sub(1));
    let mut used = 0.0f32;
    let mut count = 0usize;
    for col in 0..limit {
        let width = finite_positive(width_at(col), MIN_COLUMN_WIDTH).max(MIN_COLUMN_WIDTH);
        if used + width > available {
            break;
        }
        used += width;
        count += 1;
    }
    count
}
const OVERSCAN_RATIO: f32 = 0.5;
const MIN_OVERSCAN: f32 = 200.0;
const EDGE_RATIO: f32 = 0.5;

/// Zero-based cell coordinate used by the grid and its selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridCellPos {
    /// Zero-based row.
    pub row: usize,
    /// Zero-based column.
    pub col: usize,
}

impl GridCellPos {
    #[must_use]
    pub const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// Direction for keyboard data jumps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Shape of an active selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridSelectionKind {
    #[default]
    Cells,
    Rows,
    Columns,
}

/// Selection anchor (active cell) and focus (moving corner).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridSelection {
    pub anchor: GridCellPos,
    pub focus: GridCellPos,
    pub kind: GridSelectionKind,
}

impl GridSelection {
    #[must_use]
    pub const fn single(row: usize, col: usize) -> Self {
        Self {
            anchor: GridCellPos::new(row, col),
            focus: GridCellPos::new(row, col),
            kind: GridSelectionKind::Cells,
        }
    }

    #[must_use]
    pub const fn cells(anchor: GridCellPos, focus: GridCellPos) -> Self {
        Self {
            anchor,
            focus,
            kind: GridSelectionKind::Cells,
        }
    }

    /// Inclusive `(top, bottom, left, right)` bounds clamped to the given grid size.
    #[must_use]
    pub fn bounds(self, rows: usize, cols: usize) -> (usize, usize, usize, usize) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let (a, f) = (self.anchor, self.focus);
        match self.kind {
            GridSelectionKind::Cells => (
                a.row.min(f.row).min(rows - 1),
                a.row.max(f.row).min(rows - 1),
                a.col.min(f.col).min(cols - 1),
                a.col.max(f.col).min(cols - 1),
            ),
            GridSelectionKind::Rows => (
                a.row.min(f.row).min(rows - 1),
                a.row.max(f.row).min(rows - 1),
                0,
                cols - 1,
            ),
            GridSelectionKind::Columns => (
                0,
                rows - 1,
                a.col.min(f.col).min(cols - 1),
                a.col.max(f.col).min(cols - 1),
            ),
        }
    }

    #[must_use]
    pub fn contains(self, row: usize, col: usize, rows: usize, cols: usize) -> bool {
        let (top, bottom, left, right) = self.bounds(rows, cols);
        row >= top && row <= bottom && col >= left && col <= right
    }
}

/// Horizontal alignment of grid cell text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Visible non-colour state marker drawn in a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridMark {
    Error,
    Kept,
    NotCalculated,
    Unsaved,
    Conflict,
}

impl GridMark {
    fn glyph(self) -> &'static str {
        match self {
            Self::Error => "▲",
            Self::Kept => "K",
            Self::NotCalculated => "…",
            Self::Unsaved => "•",
            Self::Conflict => "!",
        }
    }

    fn a11y(self) -> &'static str {
        match self {
            Self::Error => ", error",
            Self::Kept => ", Kept Value",
            Self::NotCalculated => ", not calculated",
            Self::Unsaved => ", not saved yet",
            Self::Conflict => ", changed by someone else",
        }
    }
}

/// Visual styling for one grid cell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridCellStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub align: GridAlign,
    pub color: Option<Color>,
    pub fill: Option<Color>,
    pub mark: Option<GridMark>,
}

/// One cell returned by the caller's cell function.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridCell {
    pub text: String,
    /// Full value for screen readers when the drawn text is abbreviated.
    pub a11y_text: Option<String>,
    pub style: GridCellStyle,
}

impl GridCell {
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self {
            text: value.into(),
            a11y_text: None,
            style: GridCellStyle::default(),
        }
    }

    #[must_use]
    pub fn styled(value: impl Into<String>, style: GridCellStyle) -> Self {
        Self {
            text: value.into(),
            a11y_text: None,
            style,
        }
    }
}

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
    viewport_y: Cell<f32>,
    viewport_w: Cell<f32>,
    viewport_h: Cell<f32>,
    scroll_x: Cell<f32>,
    scroll_y: Cell<f32>,
    scroll_x_f64: Cell<f64>,
    scroll_y_f64: Cell<f64>,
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
                viewport_y: Cell::new(0.0),
                viewport_w: Cell::new(0.0),
                viewport_h: Cell::new(0.0),
                scroll_x: Cell::new(0.0),
                scroll_y: Cell::new(0.0),
                scroll_x_f64: Cell::new(0.0),
                scroll_y_f64: Cell::new(0.0),
                anchor_x: Cell::new(0.0),
                rtl: Cell::new(false),
            }),
        }
    }

    /// Current scroll offsets `(x, y)` in content points, last reported by layout.
    #[must_use]
    pub fn scroll_offset(&self) -> (f32, f32) {
        (self.inner.scroll_x.get(), self.inner.scroll_y.get())
    }

    /// Current scroll offsets as `f64`, preserving precision near the last rows.
    #[must_use]
    pub fn scroll_offset_f64(&self) -> (f64, f64) {
        (self.inner.scroll_x_f64.get(), self.inner.scroll_y_f64.get())
    }

    #[cfg(test)]
    pub(crate) fn set_viewport_for_test(&self, width: f32, height: f32) {
        self.inner.viewport_w.set(width);
        self.inner.viewport_h.set(height);
    }

    #[cfg(test)]
    pub(crate) fn set_scroll_for_test(&self, x: f64, y: f64) {
        self.inner.scroll_x_f64.set(x);
        self.inner.scroll_y_f64.set(y);
        self.inner.scroll_x.set(x as f32);
        self.inner.scroll_y.set(y as f32);
    }

    /// Last laid-out viewport size `(width, height)`.
    #[must_use]
    pub fn viewport_size(&self) -> (f32, f32) {
        (self.inner.viewport_w.get(), self.inner.viewport_h.get())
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

pub fn column_resize_key(prefix: &str, col: usize) -> String {
    format!("{prefix}-resize-{col}")
}

/// Element key for a column heading's extra badge (for example a filter mark).
pub fn column_badge_key(prefix: &str, col: usize) -> String {
    format!("{prefix}-col-badge-{col}")
}

pub fn cell_key(prefix: &str, row: usize, col: usize) -> String {
    format!("{prefix}-cell-{row}-{col}")
}

fn row_key(prefix: &str, row: usize) -> String {
    format!("{prefix}-row-{row}")
}

fn emit_row_key(prefix: &str, row: usize, emit: &mut dyn FnMut(&str)) {
    let mut buf = [0u8; 64];
    let prefix = prefix.as_bytes();
    let mut digits = [0u8; 20];
    let mut value = row;
    let mut digits_len = 0usize;
    loop {
        digits[digits_len] = b'0' + (value % 10) as u8;
        digits_len += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let total = prefix.len() + 5 + digits_len;
    if total <= buf.len() {
        buf[..prefix.len()].copy_from_slice(prefix);
        buf[prefix.len()..prefix.len() + 5].copy_from_slice(b"-row-");
        for index in 0..digits_len {
            buf[prefix.len() + 5 + index] = digits[digits_len - 1 - index];
        }
        if let Ok(text) = std::str::from_utf8(&buf[..total]) {
            emit(text);
            return;
        }
    }
    let key = row_key(&String::from_utf8_lossy(prefix), row);
    emit(&key);
}

fn spacer_el(key: String, width: f32) -> El {
    el().key(key).w(width).min_w(width).h(0.0).a11y_hidden()
}

fn opaque(c: Color) -> Color {
    Color { a: 1.0, ..c }
}

fn blend(base: Color, tint: Color) -> Color {
    let base = opaque(base);
    let a = tint.a.clamp(0.0, 1.0);
    Color {
        r: base.r * (1.0 - a) + tint.r * a,
        g: base.g * (1.0 - a) + tint.g * a,
        b: base.b * (1.0 - a) + tint.b * a,
        a: 1.0,
    }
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
    fn compute(xs: &[f32], frozen_leading: usize, view_w: f32, anchor_x: f32) -> Self {
        let n = xs.len().saturating_sub(1);
        let total = xs.get(n).copied().unwrap_or(0.0);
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

#[derive(Clone)]
struct GridGeometry {
    viewport_key: String,
    xs: Rc<[f32]>,
    row_count: usize,
    col_count: usize,
    row_height: f32,
    heading_width: f32,
    heading_height: f32,
    frozen_rows: usize,
    frozen_cols: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridHit {
    Cell(usize, usize),
    RowHeader(usize),
    ColumnHeader(usize),
    Corner,
}

impl GridGeometry {
    fn sticky_left_width(&self) -> f32 {
        let idx = (1 + self.frozen_cols).min(self.col_count);
        self.xs.get(idx + 1).copied().unwrap_or(self.total_width())
    }

    fn sticky_top_height(&self) -> f32 {
        self.heading_height + self.frozen_rows as f32 * self.row_height
    }

    fn total_width(&self) -> f32 {
        self.xs.last().copied().unwrap_or(0.0)
    }

    fn total_height_f64(&self) -> f64 {
        f64::from(self.heading_height) + self.row_count as f64 * f64::from(self.row_height)
    }

    fn cell_left_f64(&self, col: usize) -> f64 {
        let col = col.min(self.col_count.saturating_sub(1));
        self.xs
            .get(col + 1)
            .map_or(f64::from(self.heading_width), |x| f64::from(*x))
    }

    fn column_at_content_x(&self, content_x: f32) -> usize {
        if content_x < 0.0 || self.col_count == 0 {
            return 0;
        }
        let idx = self
            .xs
            .partition_point(|&edge| edge <= content_x)
            .saturating_sub(1);
        idx.saturating_sub(1).min(self.col_count - 1)
    }

    fn column_at_header_x(&self, state: &GridState, x: f32) -> usize {
        let heading = self.heading_width;
        let frozen_w = self.sticky_left_width();
        if self.frozen_cols > 0 && x < frozen_w {
            return self.column_at_content_x(x);
        }
        let scroll_x = state.scroll_offset().0;
        let content_x = if x < heading {
            heading
        } else if self.frozen_cols > 0 && x < frozen_w {
            x
        } else {
            scroll_x + x
        };
        self.column_at_content_x(content_x.max(heading))
    }

    fn row_at_content_y(&self, content_y: f32) -> usize {
        if self.row_count == 0 {
            return 0;
        }
        let raw = ((content_y - self.heading_height) / self.row_height).floor();
        if raw < 0.0 {
            0
        } else {
            (raw as usize).min(self.row_count - 1)
        }
    }

    fn row_at_header_y(&self, state: &GridState, y: f32) -> usize {
        let sticky_top = self.sticky_top_height();
        if self.frozen_rows > 0 && y < sticky_top {
            return self.row_at_content_y(y.max(self.heading_height));
        }
        let scroll_y = state.scroll_offset().1;
        let content_y = if y < self.heading_height {
            self.heading_height
        } else if self.frozen_rows > 0 && y < sticky_top {
            y
        } else {
            scroll_y + y
        };
        self.row_at_content_y(content_y.max(self.heading_height))
    }

    fn hit(&self, state: &GridState, x: f32, y: f32) -> GridHit {
        if y < self.heading_height {
            if x < self.heading_width {
                return GridHit::Corner;
            }
            return GridHit::ColumnHeader(self.column_at_header_x(state, x));
        }
        if x < self.heading_width {
            return GridHit::RowHeader(self.row_at_header_y(state, y));
        }
        GridHit::Cell(
            self.row_at_header_y(state, y),
            self.column_at_header_x(state, x),
        )
    }

    fn cell_at(&self, state: &GridState, x: f32, y: f32) -> GridCellPos {
        GridCellPos::new(
            self.row_at_header_y(state, y),
            self.column_at_header_x(state, x),
        )
    }

    fn cell_width(&self, col: usize) -> f32 {
        let idx = col.min(self.col_count.saturating_sub(1));
        let left = self.xs.get(idx + 1).copied().unwrap_or(0.0);
        let right = self.xs.get(idx + 2).copied().unwrap_or(left + 100.0);
        (right - left).max(1.0)
    }

    fn reveal(&self, state: &GridState, cell: GridCellPos, tx: &mut Tx) {
        let (vp_w, vp_h) = state.viewport_size();
        if !(vp_w > 0.0 && vp_h > 0.0) {
            return;
        }
        let (vp_w, vp_h) = (f64::from(vp_w), f64::from(vp_h));
        let (ox, oy) = state.scroll_offset_f64();
        let mut nx = ox;
        let mut ny = oy;
        let sticky_left = f64::from(self.sticky_left_width());
        let sticky_top = f64::from(self.sticky_top_height());
        let max_scroll_x = (f64::from(self.total_width()) - vp_w).max(0.0);
        let max_scroll_y = (self.total_height_f64() - vp_h).max(0.0);
        if cell.col >= self.frozen_cols {
            let left = self.cell_left_f64(cell.col);
            let right = left + f64::from(self.cell_width(cell.col));
            if left - ox < sticky_left {
                nx = left - sticky_left;
            } else if right - ox > vp_w {
                nx = right - vp_w;
            }
            nx = nx.clamp(0.0, max_scroll_x);
        }
        if cell.row >= self.frozen_rows {
            let top = f64::from(self.heading_height) + cell.row as f64 * f64::from(self.row_height);
            let bottom = top + f64::from(self.row_height);
            if top - oy < sticky_top {
                ny = top - sticky_top;
            } else if bottom - oy > vp_h {
                ny = bottom - vp_h;
            }
            ny = ny.clamp(0.0, max_scroll_y);
        }
        if (nx - ox).abs() > 0.01 || (ny - oy).abs() > 0.01 {
            tx.scroll_to_instant_f64(self.viewport_key.clone(), nx, ny);
        }
    }
}

fn commit_selection<S>(
    s: &mut S,
    selection: GridSelection,
    on_selection: &OnSelectionFn<S>,
    geom: &GridGeometry,
    state: &GridState,
    tx: &mut Tx,
) {
    (on_selection)(s, selection, tx);
    geom.reveal(state, selection.focus, tx);
}

struct RowRender<S: 'static> {
    key: String,
    palette: ThemePalette,
    plan: Rc<ColumnPlan>,
    sizes: Rc<[f32]>,
    selection: GridSelection,
    bounds: (usize, usize, usize, usize),
    show_selection: bool,
    row_count: usize,
    col_count: usize,
    row_height: f32,
    heading_width: f32,
    frozen_cols: usize,
    cell_font: TextStyle,
    heading_font: TextStyle,
    cell: CellFn<S>,
    on_row_header_menu: Option<OnHeaderMenuFn<S>>,
    row_label: Option<RowLabelFn<S>>,
    row_hidden: Option<RowHiddenFn<S>>,
}

impl<S: 'static> RowRender<S> {
    fn grid_line(&self) -> Color {
        blend(self.palette.surface, self.palette.border.alpha(0.45))
    }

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

    fn heading_cell(&self, s: &S, r: usize) -> El {
        let hidden = self
            .row_hidden
            .as_ref()
            .is_some_and(|is_hidden| is_hidden(s, r));
        let real_row = self.row_label.as_ref().map_or(r, |label| label(s, r));
        let label = if hidden {
            String::new()
        } else {
            (real_row + 1).to_string()
        };
        let (top, bottom, _, _) = self.bounds;
        let hit = r >= top && r <= bottom;
        let fill = if hit {
            blend(opaque(self.palette.well), self.palette.accent_soft)
        } else {
            opaque(self.palette.well)
        };
        let mut cell = aria_row_header(row(), label.clone(), Some(1))
            .key(row_header_key(&self.key, r))
            .w(self.heading_width)
            .min_w(self.heading_width)
            .h_full()
            .px(5.0)
            .justify_end()
            .center_y()
            .clip_soft(0.0)
            .fill(fill)
            .border(GRID_LINE_WIDTH, self.grid_line());
        if self.plan.frozen_active {
            cell = cell.sticky_left(0.0).fill(fill);
            if self.frozen_cols == 0 {
                cell = cell.stuck_shadow(self.divider_shadow());
            }
        }
        if let Some(menu) = self.on_row_header_menu.clone() {
            cell = cell.on_secondary_press(move |s: &mut S, p: PointerPress, tx: &mut Tx| {
                menu(s, r, p, tx);
            });
        }
        cell.child(
            text(label)
                .font(self.heading_font)
                .color(if hit {
                    self.palette.accent
                } else {
                    self.palette.fg_muted
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        )
    }

    fn data_cell(&self, s: &S, r: usize, col: usize, width: f32, frozen_left: Option<f32>) -> El {
        let cell = (self.cell)(s, r, col);
        let style = &cell.style;
        let pos = GridCellPos::new(r, col);
        let is_active = self.show_selection && self.selection.anchor == pos;
        let is_selected = self.show_selection
            && self
                .selection
                .contains(r, col, self.row_count, self.col_count);
        let base_fill = style
            .fill
            .map(opaque)
            .unwrap_or_else(|| opaque(self.palette.surface));
        let fill = if is_active {
            base_fill
        } else if is_selected {
            blend(base_fill, self.palette.accent_soft)
        } else {
            base_fill
        };
        let text_color = if style.mark == Some(GridMark::Error) {
            self.palette.danger
        } else {
            style.color.unwrap_or(self.palette.fg)
        };
        let mut font = self.cell_font;
        font.weight = if style.bold { 650.0 } else { 450.0 };
        if style.italic {
            font = font.italic();
        }
        let real_row = self.row_label.as_ref().map_or(r, |label| label(s, r));
        let address = format!("{}{}", column_label(col), real_row + 1);
        let displayed = if let Some(value) = cell.a11y_text.as_ref() {
            value.clone()
        } else if cell.text.is_empty() {
            "empty".to_owned()
        } else {
            cell.text.clone()
        };
        let mut a11y_label = format!("{address}, {displayed}");
        if let Some(mark) = style.mark {
            a11y_label.push_str(mark.a11y());
        }
        let mut el_cell = aria_cell_selected(row(), true, Some(col + 2), None, Some(is_selected))
            .key(cell_key(&self.key, r, col))
            .label(a11y_label)
            .w(width)
            .min_w(width)
            .h_full()
            .px(6.0)
            .center_y()
            .clip_soft(0.0)
            .fill(fill)
            .border(
                if is_active { 2.0 } else { GRID_LINE_WIDTH },
                if is_active {
                    self.palette.accent
                } else {
                    self.grid_line()
                },
            );
        el_cell = match style.align {
            GridAlign::Left => el_cell.justify_start(),
            GridAlign::Center => el_cell.justify_center(),
            GridAlign::Right => el_cell.justify_end(),
        };
        if let Some(inset) = frozen_left {
            el_cell = el_cell.sticky_left(inset).fill(fill);
            if col + 1 == self.frozen_cols {
                el_cell = el_cell.stuck_shadow(self.divider_shadow());
            }
        }
        if let Some(mark) = style.mark {
            let mark_color = match mark {
                GridMark::Error => self.palette.danger,
                GridMark::Kept => self.palette.warning,
                GridMark::NotCalculated => self.palette.fg_muted,
                GridMark::Unsaved => self.palette.accent,
                GridMark::Conflict => self.palette.danger,
            };
            let mark_font = self.palette.ui_font(10.0, 700.0).features("'tnum' 1");
            el_cell = el_cell.child(
                text(cell.text.clone())
                    .font(font)
                    .color(text_color)
                    .truncate()
                    .shrink()
                    .min_w(0.0)
                    .cond(style.strike, |t| t.strike(0, cell.text.len(), None))
                    .cond(style.underline, |t| {
                        t.text_decoration(
                            TextDecoration::underline(0..cell.text.len()).color(text_color),
                        )
                    }),
            );
            el_cell = el_cell.child(
                text(mark.glyph())
                    .key(format!("{}-mark", cell_key(&self.key, r, col)))
                    .font(mark_font)
                    .color(mark_color)
                    .ml(3.0)
                    .shrink_by(0.0),
            );
        } else {
            el_cell = el_cell.child(
                text(cell.text.clone())
                    .font(font)
                    .color(text_color)
                    .truncate()
                    .shrink()
                    .min_w(0.0)
                    .cond(style.strike, |t| t.strike(0, cell.text.len(), None))
                    .cond(style.underline, |t| {
                        t.text_decoration(
                            TextDecoration::underline(0..cell.text.len()).color(text_color),
                        )
                    }),
            );
        }
        el_cell
    }

    fn row(&self, s: &S, r: usize, sticky_top: Option<f32>) -> El {
        let mut r_el = aria_row(
            row().key(row_key(&self.key, r)).w_full().h(self.row_height),
            None,
            Some(r + 2),
            None,
        );
        if let Some(inset) = sticky_top {
            r_el = r_el.fill(opaque(self.palette.surface)).sticky_top(inset);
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
                        r_el = r_el.child(self.heading_cell(s, r));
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

// Small extension trait used only to keep cell text decoration conditional without branching
// into duplicated builder chains.
trait ElCond: Sized {
    fn cond(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self;
}

impl ElCond for El {
    fn cond(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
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

struct HeaderSpec<'a, S: 'static> {
    key: &'a str,
    palette: ThemePalette,
    plan: &'a Rc<ColumnPlan>,
    sizes: &'a Rc<[f32]>,
    bounds: (usize, usize, usize, usize),
    heading_width: f32,
    heading_height: f32,
    frozen_cols: usize,
    header_font: TextStyle,
    on_resize: Option<OnColumnResizeFn<S>>,
    on_fit: Option<OnColumnFitFn<S>>,
    on_column_header_menu: Option<OnHeaderMenuFn<S>>,
    column_badge: Option<ColumnBadgeFn<S>>,
}

fn header_row<S: 'static>(s: &S, spec: HeaderSpec<'_, S>) -> El {
    let HeaderSpec {
        key,
        palette,
        plan,
        sizes,
        bounds,
        heading_width,
        heading_height,
        frozen_cols,
        header_font,
        on_resize,
        on_fit,
        on_column_header_menu,
        column_badge,
    } = spec;
    let (_, _, left, right) = bounds;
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
                    let grid_line = blend(palette.surface, palette.border.alpha(0.45));
                    let mut corner = aria_column_header(row(), "Row numbers", None, Some(1))
                        .key(corner_key(key))
                        .w(heading_width)
                        .min_w(heading_width)
                        .h_full()
                        .fill(opaque(palette.well))
                        .border(GRID_LINE_WIDTH, grid_line);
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
                    let hit = col >= left && col <= right;
                    let fill = if hit {
                        blend(opaque(palette.well), palette.accent_soft)
                    } else {
                        opaque(palette.well)
                    };
                    let mut cell = aria_column_header(row(), label.clone(), None, Some(col + 2))
                        .key(column_header_key(key, col))
                        .w(width)
                        .min_w(width)
                        .h_full()
                        .px(6.0)
                        .justify_center()
                        .center_y()
                        .clip_soft(0.0)
                        .fill(fill)
                        .border(
                            GRID_LINE_WIDTH,
                            blend(palette.surface, palette.border.alpha(0.45)),
                        );
                    if let Some(inset) = frozen_left {
                        cell = cell.sticky_left(inset).fill(fill);
                        if col + 1 == frozen_cols {
                            cell = cell.stuck_shadow(divider);
                        }
                    }
                    if let Some(menu) = on_column_header_menu.clone() {
                        cell = cell.on_secondary_press(
                            move |s: &mut S, p: PointerPress, tx: &mut Tx| {
                                menu(s, col, p, tx);
                            },
                        );
                    }
                    let mut handle = el()
                        .key(column_resize_key(key, col))
                        .role("separator")
                        .label(format!("Resize column {label}"))
                        .help(format!(
                            "Drag to resize column {label}; double-click to fit"
                        ))
                        .absolute(width - 8.0, 0.0)
                        .w(8.0)
                        .h_full()
                        .cursor(Cursor::ResizeColumn);
                    let resize_cb = on_resize.clone();
                    handle = handle.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                        let Some(cb) = resize_cb.as_ref() else {
                            return;
                        };
                        if d.clicks >= 2 {
                            return;
                        }
                        match d.phase {
                            Phase::Down => cb(s, col, ColumnResizePhase::Start, 0.0, tx),
                            Phase::Move => cb(s, col, ColumnResizePhase::Move, d.dx, tx),
                            Phase::Up => {
                                if d.cancelled() {
                                    cb(s, col, ColumnResizePhase::Cancel, 0.0, tx);
                                } else {
                                    cb(s, col, ColumnResizePhase::End, d.dx, tx);
                                }
                            }
                        }
                    });
                    if let Some(fit) = on_fit.clone() {
                        handle = handle.on_double_press(move |s: &mut S, tx: &mut Tx| {
                            fit(s, col, tx);
                        });
                    }
                    let badge = column_badge.as_ref().and_then(|badge| badge(s, col));
                    let mut content = row().gap(3.0).center_y().child(
                        text(label)
                            .font(header_font)
                            .color(if hit {
                                palette.accent
                            } else {
                                palette.fg_muted
                            })
                            .truncate()
                            .shrink()
                            .min_w(0.0),
                    );
                    if let Some(badge) = badge {
                        content = content.child(
                            text(badge)
                                .key(column_badge_key(key, col))
                                .font(palette.ui_font(10.0, 700.0))
                                .color(palette.accent)
                                .shrink(),
                        );
                    }
                    h = h.child(cell.child(content).child(handle));
                }
            }
        }
    }
    h
}

/// A virtualized spreadsheet grid whose contents, sizes, selection and frozen counts come from
/// the caller.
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
    selection: SelectionFn<S>,
    on_selection: Option<OnSelectionFn<S>>,
    used_bounds: UsedBoundsFn<S>,
    data_edge: Option<DataEdgeFn<S>>,
    overlay: Option<OverlayFn<S>>,
    cell_editor: Option<OverlayFn<S>>,
    cell_editor_on_top: bool,
    reference_layer: Option<OverlayFn<S>>,
    pointer_pick: Option<PointerPickFn<S>>,
    hide_selection: Option<GateFn<S>>,
    double_press: Option<DoublePressFn<S>>,
    keyboard_when: Option<GateFn<S>>,
    column_resize: Option<OnColumnResizeFn<S>>,
    column_fit: Option<OnColumnFitFn<S>>,
    row_header_menu: Option<OnHeaderMenuFn<S>>,
    col_header_menu: Option<OnHeaderMenuFn<S>>,
    row_label: Option<RowLabelFn<S>>,
    row_hidden: Option<RowHiddenFn<S>>,
    column_badge: Option<ColumnBadgeFn<S>>,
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
            cell: Rc::new(|_: &S, _, _| GridCell::default()),
            selection: Rc::new(|_: &S| GridSelection::default()),
            on_selection: None,
            used_bounds: Rc::new(|_: &S| None),
            data_edge: None,
            overlay: None,
            cell_editor: None,
            cell_editor_on_top: false,
            reference_layer: None,
            pointer_pick: None,
            hide_selection: None,
            double_press: None,
            keyboard_when: None,
            column_resize: None,
            column_fit: None,
            row_header_menu: None,
            col_header_menu: None,
            row_label: None,
            row_hidden: None,
            column_badge: None,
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
    pub fn cell(mut self, f: impl Fn(&S, usize, usize) -> GridCell + 'static) -> Self {
        self.cell = Rc::new(f);
        self
    }

    #[must_use]
    pub fn selection(mut self, f: impl Fn(&S) -> GridSelection + 'static) -> Self {
        self.selection = Rc::new(f);
        self
    }

    #[must_use]
    pub fn on_selection(mut self, f: impl Fn(&mut S, GridSelection, &mut Tx) + 'static) -> Self {
        self.on_selection = Some(Rc::new(f));
        self
    }

    /// Positions an absolutely laid-out editor over the active cell.
    #[must_use]
    pub fn overlay(mut self, f: impl Fn(&S) -> Option<El> + 'static) -> Self {
        self.overlay = Some(Rc::new(f));
        self
    }

    /// Text field of the active cell, placed over the grid only when `on_top`.
    ///
    /// Below the grid it still receives typing, while clicks and drags on its cell
    /// reach the grid.
    #[must_use]
    pub fn cell_editor(mut self, on_top: bool, f: impl Fn(&S) -> Option<El> + 'static) -> Self {
        self.cell_editor = Some(Rc::new(f));
        self.cell_editor_on_top = on_top;
        self
    }

    /// Adds a non-interactive layer above the grid (for example formula reference outlines).
    #[must_use]
    pub fn reference_layer(mut self, f: impl Fn(&S) -> Option<El> + 'static) -> Self {
        self.reference_layer = Some(Rc::new(f));
        self
    }

    /// Intercepts a pointer press or drag selection before the grid stores it.
    ///
    /// Returning true keeps the caller's selection handling and skips the normal selection
    /// callback for that pointer event.
    #[must_use]
    pub fn on_pointer_pick(
        mut self,
        f: impl Fn(&mut S, GridPointerPick, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.pointer_pick = Some(Rc::new(f));
        self
    }

    /// Hides the drawn selection and heading highlight while still reporting pointer selections.
    #[must_use]
    pub fn hide_selection(mut self, f: impl Fn(&S) -> bool + 'static) -> Self {
        self.hide_selection = Some(Rc::new(f));
        self
    }

    /// Called on a double press inside the grid (selection is already on the pressed cell).
    #[must_use]
    pub fn on_cell_double_press(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.double_press = Some(Rc::new(f));
        self
    }

    /// Lets the caller disable keyboard navigation while an editor owns caret keys.
    #[must_use]
    pub fn keyboard_when(mut self, f: impl Fn(&S) -> bool + 'static) -> Self {
        self.keyboard_when = Some(Rc::new(f));
        self
    }

    /// Inclusive zero-based bottom-right of used cells, used by End and Cmd+End.
    #[must_use]
    pub fn used_bounds(mut self, f: impl Fn(&S) -> Option<(usize, usize)> + 'static) -> Self {
        self.used_bounds = Rc::new(f);
        self
    }

    /// Where Cmd+Arrow jumps from a cell in a direction.
    #[must_use]
    pub fn data_edge(
        mut self,
        f: impl Fn(&mut S, GridCellPos, GridDirection, bool) -> GridEdge + 'static,
    ) -> Self {
        self.data_edge = Some(Rc::new(f));
        self
    }

    /// Called while dragging a column header edge; the app applies widths and saves once on End.
    #[must_use]
    pub fn on_column_resize(
        mut self,
        f: impl Fn(&mut S, usize, ColumnResizePhase, f32, &mut Tx) + 'static,
    ) -> Self {
        self.column_resize = Some(Rc::new(f));
        self
    }

    /// Called when a column header edge is double-clicked to fit its contents.
    #[must_use]
    pub fn on_column_fit(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.column_fit = Some(Rc::new(f));
        self
    }

    /// Called on a right-click (or Menu key) over a row heading with its zero-based row.
    #[must_use]
    pub fn on_row_header_menu(
        mut self,
        f: impl Fn(&mut S, usize, PointerPress, &mut Tx) + 'static,
    ) -> Self {
        self.row_header_menu = Some(Rc::new(f));
        self
    }

    /// Maps a displayed (zero-based) grid row to its real Sheet row number for headings and labels.
    #[must_use]
    pub fn row_label(mut self, f: impl Fn(&S, usize) -> usize + 'static) -> Self {
        self.row_label = Some(Rc::new(f));
        self
    }

    /// True for trailing placeholder rows that are not real Sheet rows.
    #[must_use]
    pub fn row_hidden(mut self, f: impl Fn(&S, usize) -> bool + 'static) -> Self {
        self.row_hidden = Some(Rc::new(f));
        self
    }

    /// Extra mark shown in a column heading, such as a filter indicator.
    #[must_use]
    pub fn column_badge(mut self, f: impl Fn(&S, usize) -> Option<String> + 'static) -> Self {
        self.column_badge = Some(Rc::new(f));
        self
    }

    /// Called on a right-click (or Menu key) over a column heading with its zero-based column.
    #[must_use]
    pub fn on_column_header_menu(
        mut self,
        f: impl Fn(&mut S, usize, PointerPress, &mut Tx) + 'static,
    ) -> Self {
        self.col_header_menu = Some(Rc::new(f));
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
            selection: selection_fn,
            on_selection: on_selection_fn,
            used_bounds,
            data_edge,
            overlay,
            cell_editor,
            cell_editor_on_top,
            reference_layer,
            pointer_pick,
            hide_selection,
            double_press,
            keyboard_when,
            column_resize,
            column_fit,
            row_header_menu,
            col_header_menu,
            row_label,
            row_hidden,
            column_badge,
        } = self;
        let heading_width = finite_positive(heading_width, 48.0).max(heading_width_for_rows(rows));
        let heading_height = finite_positive(heading_height, 26.0);
        let row_height = finite_positive(row_height, 26.0);

        let mut sizes = Vec::with_capacity(cols + 1);
        sizes.push(heading_width);
        for c in 0..cols {
            sizes.push(finite_positive((col_width)(s, c), 100.0).max(MIN_COLUMN_WIDTH));
        }
        let (vp_w, vp_h) = grid_state.viewport_size();
        let frozen_rows = clamp_frozen_rows(rows, frozen_rows, row_height, heading_height, vp_h);
        let frozen_cols = clamp_frozen_cols(cols, frozen_cols, heading_width, vp_w, |c| {
            sizes.get(c + 1).copied().unwrap_or(100.0)
        });
        let sizes: Rc<[f32]> = Rc::from(sizes);
        let mut xs = Vec::with_capacity(sizes.len() + 1);
        xs.push(0.0f32);
        for &w in sizes.iter() {
            let next = xs.last().copied().unwrap_or(0.0) + w;
            xs.push(if next.is_finite() { next } else { f32::MAX });
        }
        let xs: Rc<[f32]> = Rc::from(xs);
        let frozen_leading = (1 + frozen_cols).min(sizes.len());
        let view_w = grid_state.viewport_w();
        let plan = Rc::new(ColumnPlan::compute(
            &xs,
            frozen_leading,
            view_w,
            grid_state.anchor_x(),
        ));

        let selection = (selection_fn)(s);
        let bounds = selection.bounds(rows, cols);
        let show_selection = hide_selection.as_ref().is_none_or(|hide| !hide(s));
        let highlight_bounds = if show_selection { bounds } else { (1, 0, 1, 0) };
        let cell_font = palette.ui_font(12.0, 450.0);
        let header_font = palette.ui_font(11.0, 600.0);
        let heading_font = palette.ui_font(11.0, 500.0);
        let render = Rc::new(RowRender {
            key: key.clone(),
            palette,
            plan: Rc::clone(&plan),
            sizes: Rc::clone(&sizes),
            selection,
            bounds: highlight_bounds,
            show_selection,
            row_count: rows,
            col_count: cols,
            row_height,
            heading_width,
            frozen_cols,
            cell_font,
            heading_font,
            cell,
            on_row_header_menu: row_header_menu,
            row_label,
            row_hidden,
        });

        let header = header_row(
            s,
            HeaderSpec {
                key: &key,
                palette,
                plan: &plan,
                sizes: &sizes,
                bounds: highlight_bounds,
                heading_width,
                heading_height,
                frozen_cols,
                header_font,
                on_resize: column_resize,
                on_fit: column_fit,
                on_column_header_menu: col_header_menu,
                column_badge,
            },
        );

        let body_rows = rows.saturating_sub(frozen_rows);
        let row_prefix = key.clone();
        let body_render = Rc::clone(&render);
        let key_fn = move |_: &S, i: usize, emit: &mut dyn FnMut(&str)| {
            emit_row_key(&row_prefix, frozen_rows + i, emit);
        };
        let build_row = move |s: &S, i: usize| -> El { body_render.row(s, frozen_rows + i, None) };
        let rows_stack = col()
            .key(format!("{key}-rows"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(body_rows, row_height, key_fn, build_row)
            .virtual_rows_version((rows, frozen_rows))
            .virtual_overscan(0.25, 0.1);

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

        let geom = Rc::new(GridGeometry {
            viewport_key: viewport_key(&key),
            xs,
            row_count: rows,
            col_count: cols,
            row_height,
            heading_width,
            heading_height,
            frozen_rows,
            frozen_cols,
        });

        let st_bounds = grid_state.clone();
        let st_scroll = grid_state.clone();
        let double_press_viewport = double_press.clone();
        let pointer_pick_drag = pointer_pick.clone();
        let geom_drag = Rc::clone(&geom);
        let state_drag = grid_state.clone();
        let root_key_drag = key.clone();
        let selection_fn_drag = Rc::clone(&selection_fn);
        let selection_fn_key = Rc::clone(&selection_fn);
        let on_selection_drag = on_selection_fn.clone();
        let on_selection_key = on_selection_fn;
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
                st_scroll.inner.scroll_x.set(finite_non_neg(pos.offset[0]));
                st_scroll.inner.scroll_y.set(finite_non_neg(pos.offset[1]));
                st_scroll
                    .inner
                    .scroll_x_f64
                    .set(f64::from(finite_non_neg(pos.offset[0])));
                st_scroll
                    .inner
                    .scroll_y_f64
                    .set(f64::from(finite_non_neg(pos.offset[1])));
            })
            .on_layout_tx(move |_: &mut S, rect: [f32; 4], tx: &mut Tx| {
                let x = rect[0];
                let y = rect[1];
                let w = finite_non_neg(rect[2]);
                let h = finite_non_neg(rect[3]);
                let changed = (st_bounds.inner.viewport_x.get() - x).abs() > 0.001
                    || (st_bounds.inner.viewport_y.get() - y).abs() > 0.001
                    || (st_bounds.inner.viewport_w.get() - w).abs() > 0.001
                    || (st_bounds.inner.viewport_h.get() - h).abs() > 0.001;
                st_bounds.inner.viewport_x.set(x);
                st_bounds.inner.viewport_y.set(y);
                st_bounds.inner.viewport_w.set(w);
                st_bounds.inner.viewport_h.set(h);
                if !changed {
                    tx.live_only();
                }
            })
            .on_double_press(move |s: &mut S, tx: &mut Tx| {
                if let Some(cb) = &double_press_viewport {
                    cb(s, tx);
                }
            })
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                let Some(on_selection) = on_selection_drag.as_ref() else {
                    return;
                };
                let root_focus = root_key_drag.clone();
                let current = (selection_fn_drag)(s);
                match d.phase {
                    Phase::Down => {
                        let hit = geom_drag.hit(&state_drag, d.x, d.y);
                        let mods = d.press_mods();
                        let next = match hit {
                            GridHit::Cell(row, col) => {
                                let pos = GridCellPos::new(row, col);
                                if mods.shift {
                                    GridSelection::cells(current.anchor, pos)
                                } else {
                                    GridSelection::single(row, col)
                                }
                            }
                            GridHit::RowHeader(row) => {
                                let anchor =
                                    if mods.shift && current.kind == GridSelectionKind::Rows {
                                        current.anchor
                                    } else {
                                        GridCellPos::new(row, 0)
                                    };
                                GridSelection {
                                    anchor,
                                    focus: GridCellPos::new(row, 0),
                                    kind: GridSelectionKind::Rows,
                                }
                            }
                            GridHit::ColumnHeader(col) => {
                                let anchor =
                                    if mods.shift && current.kind == GridSelectionKind::Columns {
                                        current.anchor
                                    } else {
                                        GridCellPos::new(0, col)
                                    };
                                GridSelection {
                                    anchor,
                                    focus: GridCellPos::new(0, col),
                                    kind: GridSelectionKind::Columns,
                                }
                            }
                            GridHit::Corner => GridSelection::cells(
                                GridCellPos::new(0, 0),
                                GridCellPos::new(
                                    geom_drag.row_count.saturating_sub(1),
                                    geom_drag.col_count.saturating_sub(1),
                                ),
                            ),
                        };
                        if let Some(pick) = &pointer_pick_drag
                            && pick(
                                s,
                                GridPointerPick {
                                    phase: GridPointerPhase::Down,
                                    selection: next,
                                    mods,
                                },
                                tx,
                            )
                        {
                            return;
                        }
                        tx.focus(root_focus, false);
                        commit_selection(s, next, on_selection, &geom_drag, &state_drag, tx);
                    }
                    Phase::Move => {
                        if d.cancelled() {
                            return;
                        }
                        let pos = geom_drag.cell_at(&state_drag, d.x, d.y);
                        let next = match current.kind {
                            GridSelectionKind::Cells => {
                                let anchor = current.anchor;
                                GridSelection::cells(anchor, pos)
                            }
                            GridSelectionKind::Rows => GridSelection {
                                anchor: current.anchor,
                                focus: GridCellPos::new(pos.row, 0),
                                kind: GridSelectionKind::Rows,
                            },
                            GridSelectionKind::Columns => GridSelection {
                                anchor: current.anchor,
                                focus: GridCellPos::new(0, pos.col),
                                kind: GridSelectionKind::Columns,
                            },
                        };
                        if next != current {
                            let mods = d.press_mods();
                            if let Some(pick) = &pointer_pick_drag
                                && pick(
                                    s,
                                    GridPointerPick {
                                        phase: GridPointerPhase::Move,
                                        selection: next,
                                        mods,
                                    },
                                    tx,
                                )
                            {
                                return;
                            }
                            commit_selection(s, next, on_selection, &geom_drag, &state_drag, tx);
                        }
                    }
                    Phase::Up => {}
                }
            })
            .child(content);

        let geom_apply = Rc::clone(&geom);
        let state_apply = grid_state.clone();
        let apply_selection =
            move |s: &mut S, next: GridSelection, on_selection: &OnSelectionFn<S>, tx: &mut Tx| {
                commit_selection(s, next, on_selection, &geom_apply, &state_apply, tx);
            };
        let geom_key = Rc::clone(&geom);
        let state_key = grid_state.clone();
        let root_focusable = keyboard_when.as_ref().is_none_or(|gate| gate(s));
        let nav = Rc::new(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| -> bool {
            if let Some(gate) = &keyboard_when
                && !gate(s)
            {
                return false;
            }
            let Some(on_selection) = on_selection_key.as_ref() else {
                return false;
            };
            let current = (selection_fn_key)(s);
            let cols_n = geom_key.col_count.max(1);
            let rows_n = geom_key.row_count.max(1);
            let shift = ev.mods.shift;
            let cmd = ev.mods.cmd;
            let clamp = |pos: GridCellPos| {
                GridCellPos::new(pos.row.min(rows_n - 1), pos.col.min(cols_n - 1))
            };
            let base = if shift { current.focus } else { current.anchor };
            let extend_cells = |target: GridCellPos, keep: GridCellPos| {
                let target = clamp(target);
                if shift {
                    GridSelection::cells(keep, target)
                } else {
                    GridSelection::single(target.row, target.col)
                }
            };
            let step = |pos: GridCellPos, dr: isize, dc: isize| -> GridCellPos {
                let row = (pos.row as isize + dr).clamp(0, rows_n as isize - 1) as usize;
                let col = (pos.col as isize + dc).clamp(0, cols_n as isize - 1) as usize;
                GridCellPos::new(row, col)
            };
            let arrow_target = |s: &mut S, dir: GridDirection| -> Option<GridCellPos> {
                let (dr, dc) = match dir {
                    GridDirection::Up => (-1, 0),
                    GridDirection::Down => (1, 0),
                    GridDirection::Left => (0, -1),
                    GridDirection::Right => (0, 1),
                };
                if !cmd {
                    return Some(step(base, dr, dc));
                }
                if let Some(edge) = &data_edge {
                    return match edge(s, base, dir, shift) {
                        GridEdge::Move(target) => Some(clamp(target)),
                        GridEdge::Deferred => None,
                    };
                }
                let (dr, dc) = match dir {
                    GridDirection::Up => (-(base.row as isize), 0),
                    GridDirection::Down => (rows_n as isize - 1 - base.row as isize, 0),
                    GridDirection::Left => (0, -(base.col as isize)),
                    GridDirection::Right => (0, cols_n as isize - 1 - base.col as isize),
                };
                Some(step(base, dr, dc))
            };
            let select_all = ev.is_command('a')
                || (cmd && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("a")));
            let next = if select_all {
                GridSelection::cells(
                    GridCellPos::new(0, 0),
                    GridCellPos::new(rows_n - 1, cols_n - 1),
                )
            } else {
                match &ev.key {
                    Key::Left => match arrow_target(s, GridDirection::Left) {
                        Some(target) => extend_cells(target, current.anchor),
                        None => return true,
                    },
                    Key::Right => match arrow_target(s, GridDirection::Right) {
                        Some(target) => extend_cells(target, current.anchor),
                        None => return true,
                    },
                    Key::Up => match arrow_target(s, GridDirection::Up) {
                        Some(target) => extend_cells(target, current.anchor),
                        None => return true,
                    },
                    Key::Down => match arrow_target(s, GridDirection::Down) {
                        Some(target) => extend_cells(target, current.anchor),
                        None => return true,
                    },
                    Key::Tab => {
                        let target = step(base, 0, if shift { -1 } else { 1 });
                        extend_cells(target, current.anchor)
                    }
                    Key::Enter => {
                        let target = step(base, if shift { -1 } else { 1 }, 0);
                        extend_cells(target, current.anchor)
                    }
                    Key::PageUp | Key::PageDown => {
                        let sticky_top = geom_key.sticky_top_height();
                        let (_, vp_h) = state_key.viewport_size();
                        let page = (((vp_h - sticky_top).max(geom_key.row_height)
                            / geom_key.row_height)
                            .floor()
                            .max(1.0)) as usize;
                        let delta = if matches!(ev.key, Key::PageUp) {
                            -(page as isize)
                        } else {
                            page as isize
                        };
                        let target = step(base, delta, 0);
                        extend_cells(target, current.anchor)
                    }
                    Key::Home => {
                        if cmd {
                            GridSelection::single(0, 0)
                        } else {
                            extend_cells(GridCellPos::new(base.row, 0), current.anchor)
                        }
                    }
                    Key::End => {
                        let end_col =
                            (used_bounds)(s).map_or(cols_n - 1, |(_, col)| col.min(cols_n - 1));
                        if cmd {
                            let (end_row, end_col) = (used_bounds)(s)
                                .map(|(row, col)| (row.min(rows_n - 1), col.min(cols_n - 1)))
                                .unwrap_or((rows_n - 1, cols_n - 1));
                            extend_cells(GridCellPos::new(end_row, end_col), current.anchor)
                        } else {
                            extend_cells(GridCellPos::new(base.row, end_col), current.anchor)
                        }
                    }
                    _ => return false,
                }
            };
            apply_selection(s, next, on_selection, tx);
            true
        });
        let nav_key_preview = Rc::clone(&nav);
        let editor = cell_editor.and_then(|build| build(s));
        let (editor_below, editor_above) = if cell_editor_on_top {
            (None, editor)
        } else {
            (editor, None)
        };
        let mut root = aria_table(
            col()
                .key(key)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .clip_soft(0.0)
                .fill(palette.bg),
            TableRole::Grid,
            Some("Sheet"),
            Some(rows.saturating_add(1)),
            Some(cols.saturating_add(1)),
        )
        .focusable(root_focusable)
        .on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| nav_key_preview(s, ev, tx))
        .on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| nav(s, ev, tx));
        if let Some(editor) = editor_below {
            root = root.child(editor);
        }
        root = root.child(viewport);
        if let Some(layer) = reference_layer
            && let Some(extra) = layer(s)
        {
            root = root.child(extra);
        }
        if let Some(overlay) = overlay
            && let Some(extra) = overlay(s)
        {
            root = root.child(extra);
        }
        if let Some(editor) = editor_above {
            root = root.child(editor);
        }
        root
    }
}
