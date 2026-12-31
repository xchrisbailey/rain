//! Pure-Rust Rune vector renderer for parsed Mermaid diagrams.

use std::f32::consts::{FRAC_PI_2, TAU};

use rune::{Align, Color, El, LineCap, Shape, TextStyle, canvas, col, el, text};

use crate::editor::mermaid::{
    EdgeStyle, FlowchartLayout, LayoutNode, MermaidDiagram, NodeShape, NotePlacement,
    ParticipantKind, PieDiagram, SequenceDiagram, SequenceItem, SequenceMessage, StateDiagram,
    layout_flowchart, layout_state, parse_mermaid,
};
use crate::ui::sheet_charts::chart_colors;
use crate::ui::theme::ThemePalette;

/// Parses `source` and renders a themed Rune diagram card (or an inline error card).
#[must_use]
pub fn view(source: &str, key: &str, palette: &ThemePalette) -> El {
    match parse_mermaid(source) {
        Ok(diagram) => match diagram {
            MermaidDiagram::Flowchart(flowchart) => {
                let layout = layout_flowchart(&flowchart);
                graph_card(&layout, key, palette, None)
            }
            MermaidDiagram::State(state) => {
                let layout = layout_state(&state);
                graph_card(&layout, key, palette, Some(&state))
            }
            MermaidDiagram::Sequence(sequence) => sequence_card(&sequence, key, palette),
            MermaidDiagram::Pie(pie) => pie_card(&pie, key, palette),
        },
        Err(message) => render_error(&message, key, palette),
    }
}

/// Renders a crisp warning banner for an invalid Mermaid source.
#[must_use]
pub fn render_error(message: &str, key: &str, palette: &ThemePalette) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(4.0)
        .radius(8.0)
        .fill(palette.warning_soft)
        .border(1.0, palette.warning)
        .child(
            text("Mermaid diagram error")
                .key(format!("{key}-title"))
                .font(palette.ui_font(12.0, 650.0))
                .color(palette.fg)
                .truncate(),
        )
        .child(
            text(message.to_owned())
                .key(format!("{key}-message"))
                .font(palette.ui_font(11.5, 450.0))
                .color(palette.fg_muted)
                .wrap(),
        )
}

fn card_shell(key: &str, palette: &ThemePalette, scroll_key: &str, stage: El) -> El {
    el().key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .fill(palette.surface)
        .border(1.0, palette.border)
        .padding(8.0)
        .child(
            el().key(scroll_key.to_owned())
                .w_full()
                .min_w(0.0)
                .clip_soft(0.0)
                .scroll_x()
                .child(stage),
        )
}

fn stage_box(key: &str, width: f32, height: f32) -> El {
    el().key(key.to_owned())
        .w(width)
        .h(height)
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
}

#[derive(Clone, Copy)]
struct LabelStyle {
    font: TextStyle,
    color: Color,
    wrap: bool,
    truncate: bool,
    align: Align,
}

fn label_overlay(key: String, rect: [f32; 4], content: String, style: LabelStyle) -> El {
    let [x, y, w, h] = rect;
    let mut label = text(content)
        .key(format!("{key}-text"))
        .font(style.font)
        .color(style.color);
    if style.wrap {
        label = label
            .w((w - 8.0).max(4.0))
            .min_w(0.0)
            .wrap()
            .align(style.align);
    } else if style.truncate {
        label = label
            .w((w - 6.0).max(4.0))
            .min_w(0.0)
            .truncate()
            .align(style.align);
    } else {
        label = label.align(style.align);
    }
    el().key(key)
        .absolute(x.max(0.0), y.max(0.0))
        .w(w.max(4.0))
        .h(h.max(4.0))
        .min_w(0.0)
        .min_h(0.0)
        .center()
        .child(label)
}

fn draw_dashed_line(
    mut shape: Shape,
    a: [f32; 2],
    b: [f32; 2],
    width: f32,
    color: Color,
    dash: f32,
    gap: f32,
) -> Shape {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.01 {
        return shape;
    }
    let ux = dx / len;
    let uy = dy / len;
    let mut pos = 0.0_f32;
    while pos < len {
        let end = (pos + dash).min(len);
        let start_pt = [a[0] + ux * pos, a[1] + uy * pos];
        let end_pt = [a[0] + ux * end, a[1] + uy * end];
        shape = shape.line(start_pt, end_pt, width, LineCap::Round, color);
        pos += dash + gap;
    }
    shape
}

fn draw_polyline(
    mut shape: Shape,
    points: &[[f32; 2]],
    style: EdgeStyle,
    color: Color,
    scale: f32,
) -> Shape {
    if points.len() < 2 {
        return shape;
    }
    let width = match style {
        EdgeStyle::Solid => 1.5 * scale,
        EdgeStyle::Dotted => 1.4 * scale,
        EdgeStyle::Thick => 2.6 * scale,
    };
    match style {
        EdgeStyle::Dotted => {
            for pair in points.windows(2) {
                shape = draw_dashed_line(
                    shape,
                    pair[0],
                    pair[1],
                    width,
                    color,
                    5.0 * scale,
                    4.0 * scale,
                );
            }
            shape
        }
        EdgeStyle::Solid | EdgeStyle::Thick => shape.stroke(points.to_vec(), width, color),
    }
}

fn arrowhead(shape: Shape, points: &[[f32; 2]], color: Color, scale: f32) -> Shape {
    if points.len() < 2 {
        return shape;
    }
    let tip = points[points.len() - 1];
    let prev = points[points.len() - 2];
    let dx = tip[0] - prev[0];
    let dy = tip[1] - prev[1];
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.01 {
        return shape;
    }
    let ux = dx / len;
    let uy = dy / len;
    let head = 8.5 * scale;
    let half = 4.0 * scale;
    let bx = tip[0] - ux * head;
    let by = tip[1] - uy * head;
    let left = [bx - uy * half, by + ux * half];
    let right = [bx + uy * half, by - ux * half];
    shape.fill(vec![tip, left, right], color)
}

fn circle_points(cx: f32, cy: f32, radius: f32) -> Vec<[f32; 2]> {
    let segments = 36usize;
    let mut points = Vec::with_capacity(segments);
    for step in 0..segments {
        let theta = TAU * step as f32 / segments as f32;
        points.push([cx + radius * theta.cos(), cy + radius * theta.sin()]);
    }
    points
}

fn draw_graph_node(
    mut shape: Shape,
    node: &LayoutNode,
    fill: Color,
    stroke: Color,
    background: Color,
    state: Option<&StateDiagram>,
) -> Shape {
    let x = node.x;
    let y = node.y;
    let w = node.w;
    let h = node.h;
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    if state.is_some() && node.id == "__start__" {
        return shape.fill(circle_points(cx, cy, 8.0), stroke);
    }
    if state.is_some() && node.id == "__end__" {
        shape = shape.fill(circle_points(cx, cy, 9.0), stroke);
        return shape.fill(circle_points(cx, cy, 5.4), background);
    }
    let border = 1.3_f32;
    match node.shape {
        NodeShape::Rect => {
            shape = shape.rounded_rect(
                [x - border, y - border, w + border * 2.0, h + border * 2.0],
                6.5,
                stroke,
            );
            shape.rounded_rect([x, y, w, h], 5.5, fill)
        }
        NodeShape::Rounded => {
            shape = shape.rounded_rect(
                [x - border, y - border, w + border * 2.0, h + border * 2.0],
                11.0,
                stroke,
            );
            shape.rounded_rect([x, y, w, h], 10.0, fill)
        }
        NodeShape::Stadium => {
            let r_outer = (h + border * 2.0) * 0.5;
            let r_inner = h * 0.5;
            shape = shape.rounded_rect(
                [x - border, y - border, w + border * 2.0, h + border * 2.0],
                r_outer,
                stroke,
            );
            shape.rounded_rect([x, y, w, h], r_inner, fill)
        }
        NodeShape::Diamond => {
            let outer = vec![
                [cx, y - border * 1.4],
                [x + w + border * 1.4, cy],
                [cx, y + h + border * 1.4],
                [x - border * 1.4, cy],
            ];
            shape = shape.fill(outer, stroke);
            let inner = vec![[cx, y], [x + w, cy], [cx, y + h], [x, cy]];
            shape.fill(inner, fill)
        }
        NodeShape::Circle => {
            let radius = w.min(h) * 0.5;
            shape = shape.fill(circle_points(cx, cy, radius + border), stroke);
            shape.fill(circle_points(cx, cy, radius), fill)
        }
    }
}

fn graph_card(
    layout: &FlowchartLayout,
    key: &str,
    palette: &ThemePalette,
    state: Option<&StateDiagram>,
) -> El {
    let width = layout.width.max(180.0);
    let height = layout.height.max(120.0);
    let node_fill = palette.well;
    let node_stroke = palette.border_strong;
    let edge_color = palette.fg_muted;
    let background = palette.surface;
    let sub_fill = palette.accent_soft;
    let sub_stroke = palette.border;
    let pill_fill = palette.surface;
    let pill_stroke = palette.border;

    let mut shape = Shape::new();
    for group in &layout.subgraphs {
        shape = shape.rounded_rect([group.x, group.y, group.w, group.h], 9.0, sub_stroke);
        shape = shape.rounded_rect(
            [
                group.x + 1.2,
                group.y + 1.2,
                (group.w - 2.4).max(1.0),
                (group.h - 2.4).max(1.0),
            ],
            8.0,
            sub_fill,
        );
    }
    for edge in &layout.edges {
        shape = draw_polyline(shape, &edge.points, edge.style, edge_color, 1.0);
        if edge.arrowhead {
            shape = arrowhead(shape, &edge.points, edge_color, 1.0);
        }
        if let Some(rect) = edge.label_rect {
            shape = shape.rounded_rect(
                [rect[0] - 1.0, rect[1] - 1.0, rect[2] + 2.0, rect[3] + 2.0],
                10.5,
                pill_stroke,
            );
            shape = shape.rounded_rect(rect, 9.5, pill_fill);
        }
    }
    for node in &layout.nodes {
        shape = draw_graph_node(shape, node, node_fill, node_stroke, background, state);
    }

    let stage_key = format!("{key}-stage");
    let mut stage = stage_box(&stage_key, width, height).child(
        canvas(shape)
            .key(format!("{stage_key}-canvas"))
            .absolute(0.0, 0.0)
            .w(width)
            .h(height),
    );
    let node_font = palette.ui_font(11.8, 550.0);
    for (index, node) in layout.nodes.iter().enumerate() {
        if node.label.is_empty() && (node.id == "__start__" || node.id == "__end__") {
            continue;
        }
        stage = stage.child(label_overlay(
            format!("{key}-node-{index}"),
            [node.x, node.y, node.w, node.h],
            node.label.clone(),
            LabelStyle {
                font: node_font,
                color: palette.fg,
                wrap: true,
                truncate: false,
                align: Align::Center,
            },
        ));
    }
    for (index, edge) in layout.edges.iter().enumerate() {
        let Some(label) = edge.label.as_ref() else {
            continue;
        };
        let Some(rect) = edge.label_rect else {
            continue;
        };
        stage = stage.child(label_overlay(
            format!("{key}-edge-label-{index}"),
            rect,
            label.clone(),
            LabelStyle {
                font: palette.ui_font(10.0, 550.0),
                color: palette.fg_muted,
                wrap: false,
                truncate: true,
                align: Align::Center,
            },
        ));
    }
    let sub_font = palette.ui_font(10.5, 600.0);
    for (index, group) in layout.subgraphs.iter().enumerate() {
        if group.title.is_empty() {
            continue;
        }
        stage = stage.child(label_overlay(
            format!("{key}-subgraph-{index}"),
            [
                group.x + 8.0,
                group.y + 5.0,
                (group.w - 16.0).max(20.0),
                16.0,
            ],
            group.title.clone(),
            LabelStyle {
                font: sub_font,
                color: palette.fg_muted,
                wrap: false,
                truncate: true,
                align: Align::Start,
            },
        ));
    }
    card_shell(key, palette, &format!("{key}-scroll"), stage)
}

struct SequenceLayout {
    width: f32,
    height: f32,
    columns: Vec<f32>,
    pill_widths: Vec<f32>,
    header_y: f32,
    pill_h: f32,
    step_y: Vec<f32>,
    lifeline_top: f32,
    lifeline_bottom: f32,
}

fn sequence_layout(sequence: &SequenceDiagram) -> SequenceLayout {
    let count = sequence.participants.len().max(1);
    let mut pill_widths: Vec<f32> = sequence
        .participants
        .iter()
        .map(|participant| {
            let chars = participant.label.chars().count().max(1) as f32;
            (chars * 6.8 + 30.0).clamp(68.0, 190.0)
        })
        .collect();
    if pill_widths.is_empty() {
        pill_widths.push(100.0);
    }
    let max_pill = pill_widths.iter().copied().fold(68.0_f32, f32::max);
    let col_gap = (max_pill + 56.0).clamp(156.0, 232.0);
    let left_margin = max_pill * 0.5 + 26.0;
    let width = (left_margin * 2.0 + (count.saturating_sub(1)) as f32 * col_gap).max(220.0);
    let columns: Vec<f32> = (0..count)
        .map(|index| left_margin + index as f32 * col_gap)
        .collect();
    let header_y = 12.0_f32;
    let pill_h = 30.0_f32;
    let mut cursor = header_y + pill_h + 18.0;
    let mut step_y = Vec::with_capacity(sequence.items.len());
    for item in &sequence.items {
        step_y.push(cursor);
        cursor += match item {
            SequenceItem::Message(_) => 42.0,
            SequenceItem::Note(_) => 52.0,
        };
    }
    let lifeline_bottom = (cursor + 2.0).max(header_y + pill_h + 24.0);
    SequenceLayout {
        width,
        height: lifeline_bottom + 12.0,
        columns,
        pill_widths,
        header_y,
        pill_h,
        step_y,
        lifeline_top: header_y + pill_h,
        lifeline_bottom,
    }
}

fn participant_x(sequence: &SequenceDiagram, layout: &SequenceLayout, id: &str) -> f32 {
    sequence
        .participants
        .iter()
        .position(|participant| participant.id == id)
        .and_then(|index| layout.columns.get(index).copied())
        .unwrap_or(layout.columns.first().copied().unwrap_or(40.0))
}

fn sequence_card(sequence: &SequenceDiagram, key: &str, palette: &ThemePalette) -> El {
    let layout = sequence_layout(sequence);
    let width = layout.width;
    let height = layout.height;
    let edge_color = palette.fg_muted;
    let dash_color = palette.border_strong;
    let pill_fill = palette.accent_soft;
    let pill_stroke = palette.accent;
    let note_fill = palette.warning_soft;
    let note_stroke = palette.warning;

    let mut shape = Shape::new();
    // Dashed vertical lifelines.
    for &cx in &layout.columns {
        shape = draw_dashed_line(
            shape,
            [cx, layout.lifeline_top],
            [cx, layout.lifeline_bottom],
            1.2,
            dash_color,
            4.5,
            4.5,
        );
    }
    for (index, item) in sequence.items.iter().enumerate() {
        let y = layout.step_y[index];
        match item {
            SequenceItem::Message(message) => {
                let fx = participant_x(sequence, &layout, &message.from);
                let tx = participant_x(sequence, &layout, &message.to);
                let line_y = y + 25.0;
                if (fx - tx).abs() < 1.0 {
                    let loop_x = (fx + 26.0).min(width - 8.0);
                    let points = vec![
                        [fx, line_y - 8.0],
                        [loop_x, line_y - 8.0],
                        [loop_x, line_y + 8.0],
                        [fx, line_y + 8.0],
                    ];
                    shape = draw_message_line(shape, &points, message, edge_color);
                } else {
                    let points = vec![[fx, line_y], [tx, line_y]];
                    shape = draw_message_line(shape, &points, message, edge_color);
                }
            }
            SequenceItem::Note(note) => {
                let rect = note_rect(sequence, &layout, &note.placement, y);
                shape = shape.rounded_rect(
                    [rect[0] - 1.0, rect[1] - 1.0, rect[2] + 2.0, rect[3] + 2.0],
                    6.0,
                    note_stroke,
                );
                shape = shape.rounded_rect(rect, 5.0, note_fill);
            }
        }
    }
    for index in 0..sequence.participants.len() {
        let cx = layout.columns[index];
        let w = layout.pill_widths[index];
        let rect = [cx - w * 0.5, layout.header_y, w, layout.pill_h];
        shape = shape.rounded_rect(
            [rect[0] - 1.2, rect[1] - 1.2, rect[2] + 2.4, rect[3] + 2.4],
            layout.pill_h * 0.5 + 1.2,
            pill_stroke,
        );
        shape = shape.rounded_rect(rect, layout.pill_h * 0.5, pill_fill);
    }

    let stage_key = format!("{key}-stage");
    let mut stage = stage_box(&stage_key, width, height).child(
        canvas(shape)
            .key(format!("{stage_key}-canvas"))
            .absolute(0.0, 0.0)
            .w(width)
            .h(height),
    );
    for (index, participant) in sequence.participants.iter().enumerate() {
        let cx = layout.columns[index];
        let w = layout.pill_widths[index];
        stage = stage.child(label_overlay(
            format!("{key}-participant-{index}"),
            [cx - w * 0.5, layout.header_y, w, layout.pill_h],
            participant.label.clone(),
            LabelStyle {
                font: palette.ui_font(11.5, 600.0),
                color: if participant.kind == ParticipantKind::Actor {
                    palette.fg
                } else {
                    palette.fg_muted
                },
                wrap: false,
                truncate: true,
                align: Align::Center,
            },
        ));
    }
    for (index, item) in sequence.items.iter().enumerate() {
        let y = layout.step_y[index];
        let (rect, content, font, color) = match item {
            SequenceItem::Message(message) => {
                let fx = participant_x(sequence, &layout, &message.from);
                let tx = participant_x(sequence, &layout, &message.to);
                let line_y = y + 25.0;
                let span = (fx - tx).abs();
                let est_w =
                    (message.text.chars().count().max(1) as f32 * 6.2 + 16.0).clamp(60.0, 220.0);
                let label_w = if span > 40.0 {
                    span.max(est_w).min(width - 12.0)
                } else {
                    // Self-message label sits to the right of the loop.
                    est_w
                };
                let mid = if span > 40.0 {
                    (fx + tx) * 0.5
                } else {
                    (fx + 34.0 + label_w * 0.5).min(width - label_w * 0.5 - 6.0)
                };
                let x = (mid - label_w * 0.5).clamp(4.0, (width - label_w - 4.0).max(4.0));
                (
                    [x, line_y - 25.0, label_w, 18.0],
                    message.text.clone(),
                    palette.ui_font(11.0, 500.0),
                    palette.fg,
                )
            }
            SequenceItem::Note(note) => {
                let rect = note_rect(sequence, &layout, &note.placement, y);
                (
                    rect,
                    note.text.clone(),
                    palette.ui_font(10.8, 500.0),
                    palette.fg,
                )
            }
        };
        stage = stage.child(label_overlay(
            format!("{key}-item-{index}"),
            rect,
            content,
            LabelStyle {
                font,
                color,
                wrap: false,
                truncate: true,
                align: Align::Center,
            },
        ));
    }
    card_shell(key, palette, &format!("{key}-scroll"), stage)
}

fn draw_message_line(
    mut shape: Shape,
    points: &[[f32; 2]],
    message: &SequenceMessage,
    color: Color,
) -> Shape {
    if message.dotted {
        for pair in points.windows(2) {
            shape = draw_dashed_line(shape, pair[0], pair[1], 1.4, color, 5.0, 4.0);
        }
    } else {
        shape = shape.stroke(points.to_vec(), 1.5, color);
    }
    if message.arrowhead && points.len() >= 2 {
        shape = arrowhead(shape, points, color, 1.0);
    }
    if message.cross && points.len() >= 2 {
        let tip = points[points.len() - 1];
        let prev = points[points.len() - 2];
        let dx = tip[0] - prev[0];
        let dy = tip[1] - prev[1];
        let len = (dx * dx + dy * dy).sqrt();
        if len > 0.01 {
            let ux = dx / len;
            let uy = dy / len;
            let px = -uy;
            let py = ux;
            let c = 4.0_f32;
            shape = shape.line(
                [tip[0] - ux * c - px * c, tip[1] - uy * c - py * c],
                [tip[0] + ux * c + px * c, tip[1] + uy * c + py * c],
                1.5,
                LineCap::Round,
                color,
            );
            shape = shape.line(
                [tip[0] - ux * c + px * c, tip[1] - uy * c + py * c],
                [tip[0] + ux * c - px * c, tip[1] + uy * c - py * c],
                1.5,
                LineCap::Round,
                color,
            );
        }
    }
    shape
}

fn note_rect(
    sequence: &SequenceDiagram,
    layout: &SequenceLayout,
    placement: &NotePlacement,
    y: f32,
) -> [f32; 4] {
    let col_gap = layout
        .columns
        .windows(2)
        .next()
        .map(|pair| pair[1] - pair[0])
        .unwrap_or(160.0)
        .max(120.0);
    let note_h = 34.0_f32;
    let (x, w) = match placement {
        NotePlacement::LeftOf(id) => {
            let cx = participant_x(sequence, layout, id);
            let w = (col_gap * 0.72).min(cx - 10.0).max(70.0);
            ((cx - w - 10.0).max(4.0), w)
        }
        NotePlacement::RightOf(id) => {
            let cx = participant_x(sequence, layout, id);
            let x = cx + 10.0;
            let w = (col_gap * 0.72).min(layout.width - x - 4.0).max(70.0);
            (x.min((layout.width - w - 4.0).max(4.0)), w)
        }
        NotePlacement::Over(first, second) => {
            let fx = participant_x(sequence, layout, first);
            let tx = second
                .as_deref()
                .map(|id| participant_x(sequence, layout, id))
                .unwrap_or(fx);
            let min_x = fx.min(tx) - col_gap * 0.32;
            let max_x = fx.max(tx) + col_gap * 0.32;
            let x = min_x.max(4.0);
            let w = (max_x - x).min(layout.width - x - 4.0).max(70.0);
            (x, w)
        }
    };
    let y = (y + 8.0).min(layout.height - note_h - 4.0).max(4.0);
    [x, y, w, note_h]
}

fn pie_card(pie: &PieDiagram, key: &str, palette: &ThemePalette) -> El {
    let colors = chart_colors(palette);
    let slice_count = pie.slices.len().max(1);
    let title_h = if pie.title.is_some() { 22.0 } else { 0.0 };
    let rows_h = slice_count as f32 * 22.0;
    let height = (176.0_f32)
        .max(title_h + rows_h + 30.0)
        .max(title_h + 150.0);
    let width = 470.0_f32;
    let cx = 88.0_f32;
    let cy = title_h + (height - title_h) * 0.5;
    let outer = 62.0_f32.min((height - title_h - 20.0) * 0.5).max(36.0);
    let inner = outer * 0.56;
    let total: f64 = pie
        .slices
        .iter()
        .filter(|slice| slice.value.is_finite() && slice.value > 0.0)
        .map(|slice| slice.value)
        .sum();
    let hole = palette.surface;

    let mut shape = Shape::new();
    if total > 0.0 {
        let mut angle = -FRAC_PI_2;
        for (index, slice) in pie.slices.iter().enumerate() {
            if !slice.value.is_finite() || slice.value <= 0.0 {
                continue;
            }
            let fraction = (slice.value / total) as f32;
            let sweep = fraction * TAU;
            let segments = ((fraction * 72.0).ceil() as usize).max(8);
            let mut points = Vec::with_capacity(segments + 2);
            points.push([cx, cy]);
            for step in 0..=segments {
                let theta = angle + sweep * step as f32 / segments as f32;
                points.push([cx + outer * theta.cos(), cy + outer * theta.sin()]);
            }
            let color = colors[index % colors.len()];
            shape = shape.fill(points, color);
            angle += sweep;
        }
        shape = shape.fill(circle_points(cx, cy, inner), hole);
    } else {
        shape = shape.fill(circle_points(cx, cy, outer), palette.well);
        shape = shape.fill(circle_points(cx, cy, inner), hole);
    }

    let legend_x = 176.0_f32;
    let legend_y = title_h + 18.0_f32;
    for index in 0..pie.slices.len() {
        let y = legend_y + index as f32 * 22.0;
        let color = colors[index % colors.len()];
        shape = shape.rounded_rect([legend_x, y + 5.0, 9.0, 9.0], 4.5, color);
    }

    let stage_key = format!("{key}-stage");
    let mut stage = stage_box(&stage_key, width, height).child(
        canvas(shape)
            .key(format!("{stage_key}-canvas"))
            .absolute(0.0, 0.0)
            .w(width)
            .h(height),
    );
    if let Some(title) = &pie.title {
        stage = stage.child(label_overlay(
            format!("{key}-title"),
            [12.0, 4.0, width - 24.0, 18.0],
            title.clone(),
            LabelStyle {
                font: palette.ui_font(12.0, 650.0),
                color: palette.fg,
                wrap: false,
                truncate: true,
                align: Align::Start,
            },
        ));
    }
    if total <= 0.0 {
        stage = stage.child(label_overlay(
            format!("{key}-empty"),
            [cx - 48.0, cy - 10.0, 96.0, 20.0],
            "No values".to_owned(),
            LabelStyle {
                font: palette.ui_font(11.0, 550.0),
                color: palette.fg_muted,
                wrap: false,
                truncate: true,
                align: Align::Center,
            },
        ));
    }
    let legend_w = (width - legend_x - 22.0).max(40.0);
    for (index, slice) in pie.slices.iter().enumerate() {
        let y = legend_y + index as f32 * 22.0;
        let pct = if total > 0.0 {
            (slice.value / total * 100.0).round() as i32
        } else {
            0
        };
        let content = if pie.show_data {
            format!("{}  {pct}%  ({})", slice.label, format_value(slice.value))
        } else {
            format!("{}  {pct}%", slice.label)
        };
        stage = stage.child(label_overlay(
            format!("{key}-legend-{index}"),
            [legend_x + 16.0, y, legend_w - 16.0, 20.0],
            content,
            LabelStyle {
                font: palette.ui_font(11.0, 500.0),
                color: palette.fg,
                wrap: false,
                truncate: true,
                align: Align::Start,
            },
        ));
    }
    card_shell(key, palette, &format!("{key}-scroll"), stage)
}

fn format_value(value: f64) -> String {
    if (value.fract()).abs() < f64::EPSILON {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}
