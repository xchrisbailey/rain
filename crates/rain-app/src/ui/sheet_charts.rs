//! Pure-Rust vector chart rendering and @chart UI for Spreadsheets.

use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_2, TAU};

use rain_core::{
    CellRange, CellRef, CellValue, CellValueType, ChartKind, EditOp, MAX_SHEET_CHARTS, SheetCell,
    SheetChart,
};
use rune::{
    Color, El, Family, LineCap, Shape, TextStyle, Tx, canvas_with, col, el, oklch, row, text,
    text_input,
};

use crate::app::RainApp;
use crate::ui::theme::ThemePalette;

const CARD_WIDTH: f32 = 304.0;
const CARD_HEIGHT: f32 = 168.0;
const CANVAS_HEIGHT: f32 = 90.0;
const SERIES_COLORS: usize = 5;

/// One numeric series extracted from a chart range.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartSeries {
    /// Series name from the header row or a generated label.
    pub name: String,
    /// Values aligned with ChartData labels.
    pub values: Vec<f64>,
}

/// Data extracted from cells for one chart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartData {
    /// Category labels (or row indices for a single-column range).
    pub labels: Vec<String>,
    /// Numeric series in column order.
    pub series: Vec<ChartSeries>,
}

impl ChartData {
    /// True when there is nothing numeric to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.labels.is_empty() || self.series.is_empty()
    }
}

/// State for the Insert Chart popover.
pub struct SheetChartUi {
    /// Whether the popover is open.
    pub open: bool,
    /// Kind selected in the popover.
    pub kind: ChartKind,
    /// Chart title field.
    pub title: rune::TextEdit,
    /// Range field (for example A1:B6).
    pub range: rune::TextEdit,
    /// Validation message shown in the popover.
    pub error: Option<String>,
    /// Last measured bounds of the Chart toolbar button.
    pub rect: Option<[f32; 4]>,
}

impl Default for SheetChartUi {
    fn default() -> Self {
        Self {
            open: false,
            kind: ChartKind::Bar,
            title: rune::TextEdit::new(""),
            range: rune::TextEdit::new(""),
            error: None,
            rect: None,
        }
    }
}

impl SheetChartUi {
    /// Resets the popover for another Sheet or file while keeping measured bounds.
    pub fn reset(&mut self) {
        self.open = false;
        self.kind = ChartKind::Bar;
        self.title = rune::TextEdit::new("");
        self.range = rune::TextEdit::new("");
        self.error = None;
    }
}

fn numeric_value(cell: &SheetCell) -> Option<f64> {
    if let CellValue::Number(value) = &cell.contents {
        return value.is_finite().then_some(*value);
    }
    if matches!(cell.value_type, CellValueType::Number) {
        return parse_displayed_number(&cell.displayed);
    }
    None
}

fn parse_displayed_number(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (negative, trimmed) = if trimmed.starts_with('(') && trimmed.ends_with(')') {
        (true, &trimmed[1..trimmed.len() - 1])
    } else {
        (false, trimmed)
    };
    let mut cleaned = String::with_capacity(trimmed.len());
    for c in trimmed.chars() {
        match c {
            ',' | ' ' | '\u{a0}' | '$' | '£' | '€' | '¥' | '%' => {}
            other => cleaned.push(other),
        }
    }
    let value: f64 = cleaned.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(if negative { -value.abs() } else { value })
}

fn cell_text(cells: &BTreeMap<CellRef, SheetCell>, cell: CellRef) -> Option<String> {
    let cell = cells.get(&cell)?;
    let text = cell.displayed.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

/// Extracts labels and numeric series from cells within range.
///
/// In a multi-column range the first column supplies category labels and the
/// remaining columns supply numeric series. A first row whose value columns
/// are all non-numeric text acts as a header row and names the series. A
/// single-column range uses 1..N row indices as labels.
#[must_use]
pub fn extract_chart_data(range: &CellRange, cells: &BTreeMap<CellRef, SheetCell>) -> ChartData {
    let first_col = range.start.column;
    let series_cols: Vec<u32> = (first_col + 1..=range.end.column).collect();
    if series_cols.is_empty() {
        return extract_single_column(range, cells);
    }

    let header_row = range.start.row;
    let mut saw_text = false;
    let mut saw_number = false;
    for &col in &series_cols {
        if let Some(cell) = cells.get(&CellRef::new(header_row, col)) {
            if numeric_value(cell).is_some() {
                saw_number = true;
                saw_text = true;
            } else if !cell.displayed.trim().is_empty() {
                saw_text = true;
            }
        }
    }
    let has_header = saw_text && !saw_number;
    let data_start = if has_header {
        header_row.saturating_add(1)
    } else {
        header_row
    };

    let series_names: Vec<String> = series_cols
        .iter()
        .enumerate()
        .map(|(index, &col)| {
            if has_header && let Some(name) = cell_text(cells, CellRef::new(header_row, col)) {
                return name;
            }
            format!("Series {}", index + 1)
        })
        .collect();

    let mut labels = Vec::new();
    let mut values: Vec<Vec<f64>> = vec![Vec::new(); series_cols.len()];
    let mut has_numeric = vec![false; series_cols.len()];
    for row in data_start..=range.end.row {
        let mut row_values = Vec::with_capacity(series_cols.len());
        let mut any = false;
        for &col in &series_cols {
            let value = cells.get(&CellRef::new(row, col)).and_then(numeric_value);
            if value.is_some() {
                any = true;
            }
            row_values.push(value);
        }
        if !any {
            continue;
        }
        let label =
            cell_text(cells, CellRef::new(row, first_col)).unwrap_or_else(|| row.to_string());
        labels.push(label);
        for (index, value) in row_values.into_iter().enumerate() {
            if value.is_some() {
                has_numeric[index] = true;
            }
            values[index].push(value.unwrap_or(0.0));
        }
    }

    let series = series_names
        .into_iter()
        .zip(values)
        .zip(has_numeric)
        .filter_map(|((name, values), numeric)| numeric.then_some(ChartSeries { name, values }))
        .collect::<Vec<_>>();
    if labels.is_empty() || series.is_empty() {
        return ChartData::default();
    }
    ChartData { labels, series }
}

fn extract_single_column(range: &CellRange, cells: &BTreeMap<CellRef, SheetCell>) -> ChartData {
    let col = range.start.column;
    let first_row = range.start.row;
    let mut header: Option<String> = None;
    let mut start_row = first_row;
    if let Some(first) = cells.get(&CellRef::new(first_row, col))
        && numeric_value(first).is_none()
    {
        if let Some(name) = cell_text(cells, CellRef::new(first_row, col)) {
            header = Some(name);
        }
        start_row = first_row.saturating_add(1);
    }
    let mut values = Vec::new();
    for row in start_row..=range.end.row {
        if let Some(value) = cells.get(&CellRef::new(row, col)).and_then(numeric_value) {
            values.push(value);
        }
    }
    if values.is_empty() {
        return ChartData::default();
    }
    let labels = (1..=values.len()).map(|index| index.to_string()).collect();
    ChartData {
        labels,
        series: vec![ChartSeries {
            name: header.unwrap_or_else(|| "Value".to_owned()),
            values,
        }],
    }
}

/// Theme-aware five-colour series palette shared by every chart kind.
#[must_use]
pub fn chart_colors(palette: &ThemePalette) -> [Color; SERIES_COLORS] {
    let lightness = if palette.is_dark { 0.73 } else { 0.57 };
    let chroma = if palette.is_dark { 0.125 } else { 0.13 };
    [
        palette.accent,
        oklch(lightness, chroma, 152.0),
        oklch(lightness, chroma, 72.0),
        oklch(lightness, chroma, 340.0),
        oklch(lightness, chroma, 268.0),
    ]
}

fn plot_bounds(data: &ChartData, include_zero: bool) -> (f64, f64) {
    let mut min = if include_zero { 0.0 } else { f64::INFINITY };
    let mut max = if include_zero { 0.0 } else { f64::NEG_INFINITY };
    for series in &data.series {
        for &value in &series.values {
            if value.is_finite() {
                min = min.min(value);
                max = max.max(value);
            }
        }
    }
    if !min.is_finite() || !max.is_finite() {
        return (0.0, 1.0);
    }
    if (max - min).abs() <= f64::EPSILON {
        let pad = if max == 0.0 { 1.0 } else { max.abs() * 0.15 };
        return (min - pad, max + pad);
    }
    if include_zero {
        (min, max)
    } else {
        let pad = (max - min) * 0.12;
        (min - pad, max + pad)
    }
}

fn draw_grid(shape: Shape, x0: f32, x1: f32, y0: f32, y1: f32, color: Color) -> Shape {
    let mut shape = shape;
    for step in 0..=3 {
        let y = y0 + (y1 - y0) * step as f32 / 3.0;
        let width = if step == 3 { 1.0 } else { 0.75 };
        shape = shape.line([x0, y], [x1, y], width, LineCap::Butt, color);
    }
    shape
}

fn draw_bar_chart(
    shape: Shape,
    width: f32,
    height: f32,
    data: &ChartData,
    colors: [Color; SERIES_COLORS],
    grid: Color,
    baseline: Color,
) -> Shape {
    let mut shape = shape;
    let x0 = 8.0;
    let x1 = (width - 8.0).max(x0 + 1.0);
    let y0 = 8.0;
    let y1 = (height - 6.0).max(y0 + 1.0);
    let (min, max) = plot_bounds(data, true);
    let span = (max - min).max(f64::EPSILON);
    let map_y =
        |value: f64| -> f32 { y1 - ((value - min) / span).clamp(0.0, 1.0) as f32 * (y1 - y0) };
    shape = draw_grid(shape, x0, x1, y0, y1, grid);
    let zero_y = map_y(0.0);
    shape = shape.line([x0, zero_y], [x1, zero_y], 1.2, LineCap::Butt, baseline);
    let categories = data.labels.len().max(1);
    let series_count = data.series.len().max(1);
    let slot = (x1 - x0) / categories as f32;
    let group_width = (slot * 0.72).max(1.0);
    let gap = 1.5_f32;
    let bar_width = ((group_width - gap * series_count.saturating_sub(1) as f32)
        / series_count as f32)
        .max(1.0);
    for category in 0..data.labels.len() {
        let group_x = x0 + slot * category as f32 + (slot - group_width) * 0.5;
        for (series_index, series) in data.series.iter().enumerate() {
            let value = series.values.get(category).copied().unwrap_or(0.0);
            if !value.is_finite() {
                continue;
            }
            let value_y = map_y(value);
            let top = value_y.min(zero_y);
            let bar_height = (value_y - zero_y).abs().max(1.0);
            let bar_x = group_x + series_index as f32 * (bar_width + gap);
            let color = colors[series_index % SERIES_COLORS];
            shape = shape.rounded_rect(
                [bar_x, top, bar_width, bar_height],
                (bar_width * 0.25).min(2.5),
                color,
            );
        }
    }
    shape
}

fn draw_line_chart(
    shape: Shape,
    width: f32,
    height: f32,
    data: &ChartData,
    colors: [Color; SERIES_COLORS],
    grid: Color,
) -> Shape {
    let mut shape = shape;
    let x0 = 8.0;
    let x1 = (width - 8.0).max(x0 + 1.0);
    let y0 = 8.0;
    let y1 = (height - 6.0).max(y0 + 1.0);
    let (min, max) = plot_bounds(data, false);
    let span = (max - min).max(f64::EPSILON);
    let map_y =
        |value: f64| -> f32 { y1 - ((value - min) / span).clamp(0.0, 1.0) as f32 * (y1 - y0) };
    shape = draw_grid(shape, x0, x1, y0, y1, grid);
    let count = data.labels.len();
    if count == 0 {
        return shape;
    }
    for (series_index, series) in data.series.iter().enumerate() {
        let color = colors[series_index % SERIES_COLORS];
        let points: Vec<[f32; 2]> = (0..count)
            .filter_map(|index| {
                let value = series.values.get(index).copied()?;
                if !value.is_finite() {
                    return None;
                }
                let x = if count == 1 {
                    (x0 + x1) * 0.5
                } else {
                    x0 + (x1 - x0) * index as f32 / (count - 1) as f32
                };
                Some([x, map_y(value)])
            })
            .collect();
        if points.len() >= 2 {
            shape = shape.stroke(points.clone(), 2.2, color);
        }
        for point in points {
            shape = shape.rounded_rect([point[0] - 2.6, point[1] - 2.6, 5.2, 5.2], 2.6, color);
        }
    }
    shape
}

fn draw_pie_chart(
    shape: Shape,
    width: f32,
    height: f32,
    data: &ChartData,
    colors: [Color; SERIES_COLORS],
    hole: Color,
) -> Shape {
    let mut shape = shape;
    let values: Vec<(usize, f64)> = data
        .series
        .first()
        .map(|series| {
            series
                .values
                .iter()
                .enumerate()
                .filter_map(|(index, &value)| {
                    (value.is_finite() && value > 0.0).then_some((index, value))
                })
                .collect()
        })
        .unwrap_or_default();
    let total: f64 = values.iter().map(|(_, value)| *value).sum();
    if total <= 0.0 {
        return shape;
    }
    let cx = width * 0.5;
    let cy = height * 0.5;
    let outer = (width.min(height) * 0.5 - 4.0).max(4.0);
    let inner = outer * 0.56;
    let mut angle = -FRAC_PI_2;
    for (slice_index, (_, value)) in values.iter().enumerate() {
        let fraction = (*value / total) as f32;
        let sweep = fraction * TAU;
        let segments = ((fraction * 72.0).ceil() as usize).max(8);
        let mut points = Vec::with_capacity(segments + 2);
        points.push([cx, cy]);
        for step in 0..=segments {
            let theta = angle + sweep * step as f32 / segments as f32;
            points.push([cx + outer * theta.cos(), cy + outer * theta.sin()]);
        }
        let color = colors[slice_index % SERIES_COLORS];
        shape = shape.fill(points, color);
        angle += sweep;
    }
    let mut hole_points = Vec::with_capacity(40);
    for step in 0..40 {
        let theta = TAU * step as f32 / 40.0;
        hole_points.push([cx + inner * theta.cos(), cy + inner * theta.sin()]);
    }
    shape.fill(hole_points, hole)
}

fn chart_has_data(chart: &SheetChart, data: &ChartData) -> bool {
    if data.is_empty() {
        return false;
    }
    match chart.kind {
        ChartKind::Pie => data
            .series
            .first()
            .is_some_and(|series| series.values.iter().any(|value| *value > 0.0)),
        ChartKind::Bar | ChartKind::Line => data
            .series
            .iter()
            .any(|series| series.values.iter().any(|value| value.is_finite())),
    }
}

fn chart_canvas(chart: &SheetChart, data: &ChartData, palette: &ThemePalette) -> El {
    let canvas_key = format!("sheet-chart-canvas-{}", chart.id);
    if !chart_has_data(chart, data) {
        return el()
            .key(canvas_key)
            .w_full()
            .h(CANVAS_HEIGHT)
            .min_w(0.0)
            .min_h(0.0)
            .radius(6.0)
            .fill(palette.well)
            .border(1.0, palette.border)
            .center()
            .px(10.0)
            .child(
                text(format!(
                    "Add numeric values in {} to preview chart",
                    chart.range
                ))
                .key(format!("sheet-chart-empty-{}", chart.id))
                .font(palette.ui_font(11.0, 500.0))
                .color(palette.fg_muted)
                .wrap(),
            );
    }
    let kind = chart.kind;
    let data = data.clone();
    let colors = chart_colors(palette);
    let grid = palette.border;
    let baseline = palette.border_strong;
    let hole = palette.surface;
    let canvas = canvas_with(move |[width, height], _scale| {
        let shape = Shape::new();
        match kind {
            ChartKind::Bar => draw_bar_chart(shape, width, height, &data, colors, grid, baseline),
            ChartKind::Line => draw_line_chart(shape, width, height, &data, colors, grid),
            ChartKind::Pie => draw_pie_chart(shape, width, height, &data, colors, hole),
        }
    })
    .key(canvas_key)
    .w_full()
    .h(CANVAS_HEIGHT)
    .min_w(0.0)
    .min_h(0.0);
    el().key(format!("sheet-chart-canvas-frame-{}", chart.id))
        .w_full()
        .h(CANVAS_HEIGHT)
        .min_w(0.0)
        .min_h(0.0)
        .radius(6.0)
        .fill(palette.well)
        .border(1.0, palette.border)
        .clip_soft(0.0)
        .child(canvas)
}

fn labels_row(chart: &SheetChart, data: &ChartData, palette: &ThemePalette) -> El {
    let count = data.labels.len();
    let max_labels = 8usize;
    let indices: Vec<usize> = if count <= max_labels {
        (0..count).collect()
    } else {
        (0..max_labels)
            .map(|slot| slot * (count - 1) / (max_labels - 1))
            .collect()
    };
    let mut row_el = row()
        .key(format!("sheet-chart-labels-{}", chart.id))
        .w_full()
        .min_w(0.0)
        .h(12.0)
        .gap(2.0)
        .center_y()
        .clip_x();
    for index in indices {
        row_el = row_el.child(
            text(data.labels[index].clone())
                .font(palette.ui_font(9.0, 450.0))
                .color(palette.fg_subtle)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .shrink(),
        );
    }
    row_el
}

fn legend_row(chart: &SheetChart, data: &ChartData, palette: &ThemePalette) -> El {
    let colors = chart_colors(palette);
    let mut entries: Vec<(Color, String)> = Vec::new();
    match chart.kind {
        ChartKind::Pie => {
            let total: f64 = data
                .series
                .first()
                .map(|series| {
                    series
                        .values
                        .iter()
                        .filter(|value| value.is_finite() && **value > 0.0)
                        .sum()
                })
                .unwrap_or(0.0);
            if let Some(series) = data.series.first()
                && total > 0.0
            {
                for (index, value) in series.values.iter().enumerate() {
                    if !value.is_finite() || *value <= 0.0 {
                        continue;
                    }
                    let label = data
                        .labels
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| (index + 1).to_string());
                    let percent = (*value / total * 100.0).round() as i32;
                    entries.push((
                        colors[entries.len() % SERIES_COLORS],
                        format!("{label} {percent}%"),
                    ));
                }
            }
        }
        ChartKind::Bar | ChartKind::Line => {
            for (index, series) in data.series.iter().enumerate() {
                entries.push((colors[index % SERIES_COLORS], series.name.clone()));
            }
        }
    }
    let mut row_el = row()
        .key(format!("sheet-chart-legend-{}", chart.id))
        .w_full()
        .min_w(0.0)
        .h(16.0)
        .gap(8.0)
        .center_y()
        .clip_x();
    for (color, label) in entries {
        row_el = row_el.child(
            row()
                .gap(4.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .child(el().w(7.0).h(7.0).radius(3.5).fill(color))
                .child(
                    text(label)
                        .font(palette.ui_font(10.0, 500.0))
                        .color(palette.fg_muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }
    row_el
}

fn chart_card(chart: &SheetChart, state: &RainApp, palette: &ThemePalette) -> El {
    let cells: BTreeMap<CellRef, SheetCell> = state
        .spreadsheet
        .cells
        .iter()
        .filter(|(cell, _)| chart.range.contains(**cell))
        .map(|(cell, value)| (*cell, value.clone()))
        .collect();
    let data = extract_chart_data(&chart.range, &cells);
    let id = chart.id.clone();
    let remove_id = id.clone();
    let header = row()
        .key(format!("sheet-chart-header-{id}"))
        .w_full()
        .min_w(0.0)
        .h(20.0)
        .gap(6.0)
        .center_y()
        .child(
            text(chart.display_title())
                .key(format!("sheet-chart-title-{id}"))
                .font(palette.ui_font(12.5, 600.0))
                .color(palette.fg)
                .truncate()
                .shrink()
                .min_w(0.0)
                .grow(1.0),
        )
        .child(
            el().key(format!("sheet-chart-range-{id}"))
                .shrink()
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text(chart.range.to_string())
                        .font(TextStyle::new(9.5, 500.0).family(Family::Mono))
                        .color(palette.fg_muted),
                ),
        )
        .child(
            el().key(format!("sheet-chart-del-{id}"))
                .role("button")
                .label(format!("Remove chart {}", chart.display_title()))
                .help("Remove chart")
                .focusable(true)
                .press_on_return()
                .w(20.0)
                .h(20.0)
                .center()
                .radius(5.0)
                .fill(Color::TRANSPARENT)
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, tx: &mut Tx| {
                    app.remove_sheet_chart(remove_id.clone(), tx);
                })
                .child(
                    text("×")
                        .font(palette.ui_font(13.0, 500.0))
                        .color(palette.fg_muted),
                ),
        );
    let mut card = col()
        .key(format!("sheet-chart-card-{id}"))
        .w(CARD_WIDTH)
        .h(CARD_HEIGHT)
        .min_w(CARD_WIDTH)
        .min_h(CARD_HEIGHT)
        .padding(8.0)
        .gap(4.0)
        .radius(10.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .child(header)
        .child(chart_canvas(chart, &data, palette));
    if chart.kind != ChartKind::Pie && chart_has_data(chart, &data) {
        card = card.child(labels_row(chart, &data, palette));
    }
    if chart_has_data(chart, &data) {
        card = card.child(legend_row(chart, &data, palette));
    } else {
        card = card.child(
            el().key(format!("sheet-chart-legend-spacer-{id}"))
                .w_full()
                .h(16.0),
        );
    }
    card
}

/// Horizontally scrollable strip of vector chart cards for the active Sheet.
#[must_use]
pub fn charts_panel(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let charts = &state.spreadsheet.active_sheet_overview()?.charts;
    if charts.is_empty() {
        return None;
    }
    let mut strip = row()
        .key("sheet-charts-strip")
        .gap(10.0)
        .center_y()
        .h(CARD_HEIGHT);
    for chart in charts {
        strip = strip.child(chart_card(chart, state, palette));
    }
    Some(
        el().key("sheet-charts-panel")
            .w_full()
            .px(16.0)
            .pb(8.0)
            .child(
                el().key("sheet-charts-scroll")
                    .w_full()
                    .h(CARD_HEIGHT)
                    .scroll_x()
                    .child(strip),
            ),
    )
}

/// Compact footer toolbar button that toggles the Insert Chart popover.
#[must_use]
pub fn toolbar_button(state: &RainApp, palette: &ThemePalette) -> El {
    let open = state.spreadsheet.chart_ui.open;
    palette
        .style_control(
            el().key("sheet-chart-btn")
                .role("button")
                .label("Chart")
                .help("Insert chart")
                .focusable(true)
                .press_on_return()
                .px(8.0)
                .py(3.0)
                .fill(if open {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(1.0, if open { palette.accent } else { palette.border })
                .hover(palette.surface_hover)
                .on_layout_tx(|app: &mut RainApp, rect: [f32; 4], tx: &mut Tx| {
                    let changed = app.spreadsheet.chart_ui.rect.is_none_or(|old| {
                        old.iter()
                            .zip(rect.iter())
                            .any(|(a, b)| (a - b).abs() > 0.25)
                    });
                    if changed {
                        app.spreadsheet.chart_ui.rect = Some(rect);
                        tx.live_only();
                    }
                })
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.toggle_sheet_chart_popover(tx);
                }),
        )
        .child(
            text("Chart")
                .font(palette.ui_font(12.0, 550.0))
                .color(if open {
                    palette.accent
                } else {
                    palette.fg_muted
                }),
        )
}

/// Backdrop element that closes the chart popover on outside press.
#[must_use]
pub fn popover_backdrop(state: &RainApp, _palette: &ThemePalette) -> Option<El> {
    if !state.spreadsheet.chart_ui.open {
        return None;
    }
    Some(
        el().key("sheet-chart-backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .on_press(|app: &mut RainApp, tx: &mut Tx| {
                app.close_sheet_chart_popover(tx);
            }),
    )
}

/// Insert Chart popover, positioned above the Chart button.
#[must_use]
pub fn insert_popover(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let ui = &state.spreadsheet.chart_ui;
    if !ui.open {
        return None;
    }
    let mut content = col()
        .key("sheet-chart-popover")
        .w_full()
        .min_w(0.0)
        .gap(7.0)
        .child(
            text("Insert Chart")
                .key("sheet-chart-heading")
                .font(palette.ui_font(13.0, 650.0))
                .color(palette.fg),
        );
    let mut kinds = row().gap(6.0).w_full().min_w(0.0);
    for kind in ChartKind::ALL {
        let selected = ui.kind == kind;
        let key = match kind {
            ChartKind::Bar => "sheet-chart-kind-bar",
            ChartKind::Line => "sheet-chart-kind-line",
            ChartKind::Pie => "sheet-chart-kind-pie",
        };
        kinds = kinds.child(
            el().key(key)
                .role("button")
                .label(format!("{} chart", kind.label()))
                .a11y_selected(selected)
                .focusable(true)
                .press_on_return()
                .grow(1.0)
                .min_w(0.0)
                .py(4.0)
                .center()
                .radius(5.0)
                .fill(if selected {
                    palette.accent_soft
                } else {
                    palette.surface
                })
                .border(
                    1.0,
                    if selected {
                        palette.accent
                    } else {
                        palette.border
                    },
                )
                .hover(palette.surface_hover)
                .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                    app.set_sheet_chart_kind(kind);
                })
                .child(
                    text(kind.label())
                        .font(palette.ui_font(12.0, if selected { 600.0 } else { 500.0 }))
                        .color(if selected {
                            palette.accent
                        } else {
                            palette.fg_muted
                        }),
                ),
        );
    }
    content = content.child(kinds);
    content = content
        .child(
            text("Title")
                .key("sheet-chart-title-label")
                .font(palette.ui_font(11.0, 550.0))
                .color(palette.fg_muted),
        )
        .child(
            text_input(&ui.title, palette.ui_font(12.0, 450.0))
                .key("sheet-chart-title")
                .label("Chart title")
                .placeholder("Monthly Spend", palette.fg_subtle)
                .single_line()
                .w_full()
                .min_w(0.0)
                .px(7.0)
                .py(4.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .color(palette.fg)
                .caret(palette.accent, palette.accent_soft)
                .on_edit(|app: &mut RainApp| &mut app.spreadsheet.chart_ui.title)
                .on_input_change(|app: &mut RainApp, _tx| {
                    app.spreadsheet.chart_ui.error = None;
                }),
        )
        .child(
            text("Range")
                .key("sheet-chart-range-label")
                .font(palette.ui_font(11.0, 550.0))
                .color(palette.fg_muted),
        )
        .child(
            text_input(&ui.range, palette.ui_font(12.0, 450.0))
                .key("sheet-chart-range")
                .label("Chart range")
                .placeholder("A1:B6", palette.fg_subtle)
                .single_line()
                .w_full()
                .min_w(0.0)
                .px(7.0)
                .py(4.0)
                .radius(5.0)
                .fill(palette.surface)
                .border(1.0, palette.border)
                .color(palette.fg)
                .caret(palette.accent, palette.accent_soft)
                .on_edit(|app: &mut RainApp| &mut app.spreadsheet.chart_ui.range)
                .on_input_change(|app: &mut RainApp, _tx| {
                    app.spreadsheet.chart_ui.error = None;
                }),
        );
    if let Some(error) = &ui.error {
        content = content.child(
            text(error.clone())
                .key("sheet-chart-error")
                .font(palette.ui_font(11.5, 500.0))
                .color(palette.danger)
                .wrap(),
        );
    }
    content = content.child(
        row().gap(6.0).justify_end().w_full().min_w(0.0).child(
            el().key("sheet-chart-add")
                .role("button")
                .label("Add Chart")
                .focusable(true)
                .press_on_return()
                .px(10.0)
                .py(5.0)
                .radius(6.0)
                .fill(palette.accent_soft)
                .border(1.0, palette.accent)
                .hover(palette.surface_hover)
                .on_press(|app: &mut RainApp, tx: &mut Tx| {
                    app.add_sheet_chart_from_popover(tx);
                })
                .child(
                    text("Add Chart")
                        .font(palette.ui_font(12.0, 600.0))
                        .color(palette.accent),
                ),
        ),
    );
    let shell = state
        .spreadsheet
        .toolbar
        .shell_rect
        .unwrap_or([0.0, 0.0, 1280.0, 820.0]);
    let width = 300.0_f32.min((shell[2] - 16.0).max(200.0));
    let anchor = ui.rect;
    let x = anchor
        .map(|rect| {
            (rect[0] - shell[0] - width + rect[2]).clamp(8.0, (shell[2] - width - 8.0).max(8.0))
        })
        .unwrap_or((shell[2] - width - 16.0).max(8.0));
    let y = anchor
        .map(|rect| (rect[1] - shell[1] - 248.0).max(8.0))
        .unwrap_or((shell[3] - 270.0).max(8.0));
    Some(
        row()
            .key("sheet-chart-popover-anchor")
            .absolute(x, y)
            .w(width)
            .child(
                palette
                    .style_modal(content.padding(12.0).w_full().min_w(0.0))
                    .w_full()
                    .min_w(0.0),
            ),
    )
}

impl RainApp {
    /// Opens or closes the Insert Chart popover, prefilling the current selection.
    pub fn toggle_sheet_chart_popover(&mut self, _tx: &mut Tx) {
        if self.spreadsheet.chart_ui.open {
            self.spreadsheet.chart_ui.open = false;
            self.spreadsheet.chart_ui.error = None;
            return;
        }
        if !self.sheet_can_edit() || self.spreadsheet.active_sheet_overview().is_none() {
            return;
        }
        let range = self
            .spreadsheet
            .selection_range()
            .map(|range| range.to_string())
            .unwrap_or_default();
        let ui = &mut self.spreadsheet.chart_ui;
        ui.open = true;
        ui.kind = ChartKind::Bar;
        ui.title.replace_text("");
        ui.range.replace_text(&range);
        ui.error = None;
        self.spreadsheet.toolbar.menu = None;
        self.spreadsheet.chrome.menu = None;
    }

    /// Closes the Insert Chart popover.
    pub fn close_sheet_chart_popover(&mut self, _tx: &mut Tx) {
        self.spreadsheet.chart_ui.open = false;
        self.spreadsheet.chart_ui.error = None;
    }

    /// Selects the chart kind in the open popover.
    pub fn set_sheet_chart_kind(&mut self, kind: ChartKind) {
        self.spreadsheet.chart_ui.kind = kind;
        self.spreadsheet.chart_ui.error = None;
    }

    /// Validates the popover fields and saves a new chart through a server batch.
    pub fn add_sheet_chart_from_popover(&mut self, tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let range_text = self.spreadsheet.chart_ui.range.text.trim().to_owned();
        let range = match CellRange::parse_a1(&range_text) {
            Ok(range) => range,
            Err(reason) => {
                self.spreadsheet.chart_ui.error =
                    Some(format!("Range must look like A1:B6 ({reason})."));
                return;
            }
        };
        let mut charts = self
            .spreadsheet
            .active_sheet_overview()
            .map(|sheet| sheet.charts.clone())
            .unwrap_or_default();
        if charts.len() >= MAX_SHEET_CHARTS {
            self.spreadsheet.chart_ui.error = Some(format!(
                "A Sheet may have at most {MAX_SHEET_CHARTS} charts."
            ));
            return;
        }
        let mut next = 1u32;
        let id = loop {
            let candidate = format!("c{next}");
            if !charts.iter().any(|chart| chart.id == candidate) {
                break candidate;
            }
            next = next.saturating_add(1);
        };
        let chart = SheetChart {
            id,
            kind: self.spreadsheet.chart_ui.kind,
            range,
            title: self.spreadsheet.chart_ui.title.text.trim().to_owned(),
        };
        if let Err(reason) = chart.validate() {
            self.spreadsheet.chart_ui.error = Some(reason);
            return;
        }
        charts.push(chart);
        self.spreadsheet.chart_ui.open = false;
        self.spreadsheet.chart_ui.error = None;
        self.enqueue_sheet_ops(path, vec![EditOp::SetCharts { sheet, charts }]);
        self.focus_sheet_surface(tx);
    }

    /// Removes a chart from the active Sheet through a server batch.
    pub fn remove_sheet_chart(&mut self, id: String, tx: &mut Tx) {
        if !self.sheet_can_edit() {
            return;
        }
        let Some(path) = self.spreadsheet.path.clone() else {
            return;
        };
        let Some(sheet) = self.spreadsheet.active_sheet_name().map(str::to_owned) else {
            return;
        };
        let mut charts = self
            .spreadsheet
            .active_sheet_overview()
            .map(|sheet| sheet.charts.clone())
            .unwrap_or_default();
        let before = charts.len();
        charts.retain(|chart| chart.id != id);
        if charts.len() == before {
            return;
        }
        self.enqueue_sheet_ops(path, vec![EditOp::SetCharts { sheet, charts }]);
        self.focus_sheet_surface(tx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rain_core::CellValueType;

    fn cell(
        a1: &str,
        contents: CellValue,
        displayed: &str,
        value_type: CellValueType,
    ) -> (CellRef, SheetCell) {
        let cell_ref = CellRef::parse_a1(a1).unwrap();
        (
            cell_ref,
            SheetCell {
                cell: cell_ref,
                contents,
                displayed: displayed.to_owned(),
                value_type,
                error: None,
                error_origin: None,
                error_detail: None,
                live: true,
                calculated: true,
                spilled: false,
            },
        )
    }

    fn text_cell(a1: &str, text: &str) -> (CellRef, SheetCell) {
        cell(
            a1,
            CellValue::Text(text.to_owned()),
            text,
            CellValueType::Text,
        )
    }

    fn number_cell(a1: &str, value: f64) -> (CellRef, SheetCell) {
        let displayed = if value.fract() == 0.0 {
            format!("{value:.0}")
        } else {
            value.to_string()
        };
        cell(
            a1,
            CellValue::Number(value),
            &displayed,
            CellValueType::Number,
        )
    }

    fn formula_number_cell(a1: &str, displayed: &str) -> (CellRef, SheetCell) {
        cell(
            a1,
            CellValue::Formula("=SUM(A1:A2)".to_owned()),
            displayed,
            CellValueType::Number,
        )
    }

    #[test]
    fn extract_chart_data_reads_header_labels_and_numeric_series() {
        let cells: BTreeMap<CellRef, SheetCell> = [
            text_cell("A1", "Month"),
            text_cell("B1", "Spent"),
            text_cell("A2", "Jan"),
            number_cell("B2", 10.0),
            text_cell("A3", "Feb"),
            number_cell("B3", 20.0),
            text_cell("A4", "Mar"),
            number_cell("B4", 30.0),
        ]
        .into_iter()
        .collect();
        let range = CellRange::parse_a1("A1:B4").unwrap();
        let data = extract_chart_data(&range, &cells);
        assert_eq!(data.labels, vec!["Jan", "Feb", "Mar"]);
        assert_eq!(data.series.len(), 1);
        assert_eq!(data.series[0].name, "Spent");
        assert_eq!(data.series[0].values, vec![10.0, 20.0, 30.0]);
    }

    #[test]
    fn extract_chart_data_reads_multiple_formula_series_and_formatted_numbers() {
        let cells: BTreeMap<CellRef, SheetCell> = [
            text_cell("A1", "Month"),
            text_cell("B1", "Spend"),
            text_cell("C1", "Saved"),
            text_cell("A2", "Jan"),
            formula_number_cell("B2", "$1,450.00"),
            formula_number_cell("C2", "5.0%"),
            text_cell("A3", "Feb"),
            number_cell("B3", 600.0),
            number_cell("C3", 0.0),
        ]
        .into_iter()
        .collect();
        let range = CellRange::parse_a1("A1:C3").unwrap();
        let data = extract_chart_data(&range, &cells);
        assert_eq!(data.labels, vec!["Jan", "Feb"]);
        assert_eq!(data.series.len(), 2);
        assert_eq!(data.series[0].name, "Spend");
        assert_eq!(data.series[0].values, vec![1450.0, 600.0]);
        assert_eq!(data.series[1].name, "Saved");
        assert_eq!(data.series[1].values, vec![5.0, 0.0]);
    }

    #[test]
    fn extract_chart_data_handles_single_column_ranges() {
        let cells: BTreeMap<CellRef, SheetCell> = [
            text_cell("A1", "Value"),
            number_cell("A2", 5.0),
            number_cell("A3", 7.0),
        ]
        .into_iter()
        .collect();
        let range = CellRange::parse_a1("A1:A3").unwrap();
        let data = extract_chart_data(&range, &cells);
        assert_eq!(data.labels, vec!["1", "2"]);
        assert_eq!(data.series.len(), 1);
        assert_eq!(data.series[0].name, "Value");
        assert_eq!(data.series[0].values, vec![5.0, 7.0]);

        let no_header: BTreeMap<CellRef, SheetCell> =
            [number_cell("B1", 4.0), number_cell("B2", 8.0)]
                .into_iter()
                .collect();
        let data = extract_chart_data(&CellRange::parse_a1("B1:B2").unwrap(), &no_header);
        assert_eq!(data.labels, vec!["1", "2"]);
        assert_eq!(data.series[0].values, vec![4.0, 8.0]);
    }

    #[test]
    fn extract_chart_data_returns_empty_for_empty_or_non_numeric_ranges() {
        let empty = extract_chart_data(&CellRange::parse_a1("A1:B4").unwrap(), &BTreeMap::new());
        assert!(empty.is_empty());

        let cells: BTreeMap<CellRef, SheetCell> = [
            text_cell("A1", "Month"),
            text_cell("B1", "Spent"),
            text_cell("A2", "Jan"),
            text_cell("B2", "n/a"),
            text_cell("A3", "Feb"),
            number_cell("B3", 30.0),
            text_cell("A4", "Mar"),
            text_cell("B4", "pending"),
        ]
        .into_iter()
        .collect();
        let data = extract_chart_data(&CellRange::parse_a1("A1:B4").unwrap(), &cells);
        assert_eq!(data.labels, vec!["Feb"]);
        assert_eq!(data.series.len(), 1);
        assert_eq!(data.series[0].values, vec![30.0]);

        let only_text: BTreeMap<CellRef, SheetCell> = [
            text_cell("A1", "Label"),
            text_cell("A2", "One"),
            text_cell("A3", "Two"),
        ]
        .into_iter()
        .collect();
        assert!(extract_chart_data(&CellRange::parse_a1("A1:A3").unwrap(), &only_text).is_empty());
    }
}
