//! Pure-Rust inline SVG rendering for Mermaid diagrams in standalone HTML export.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::fmt::Write as _;

use crate::mermaid::{
    EdgeStyle, FlowchartLayout, LayoutNode, MermaidDiagram, NodeShape, NotePlacement, PieDiagram,
    SequenceDiagram, SequenceItem, StateDiagram, layout_flowchart, layout_state, parse_mermaid,
};

const GRAPH_NODE_FILL: &str = "#ffffff";
const GRAPH_NODE_STROKE: &str = "#57606a";
const GRAPH_EDGE: &str = "#57606a";
const GRAPH_TEXT: &str = "#1f2328";
const GRAPH_MUTED: &str = "#57606a";
const GRAPH_SUBGRAPH_FILL: &str = "#f0f6ff";
const GRAPH_SUBGRAPH_STROKE: &str = "#d0d7de";
const ACCENT: &str = "#0b63ce";
const ACCENT_SOFT: &str = "#eef4ff";
const NOTE_FILL: &str = "#fff7e6";
const NOTE_STROKE: &str = "#d4a72c";
const PIE_COLORS: [&str; 5] = ["#0b63ce", "#1b9a6b", "#d97706", "#c2417a", "#7c3aed"];

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Renders a parsed Mermaid source to an inline `<svg>` string, or `None` when invalid.
#[must_use]
pub fn render_mermaid_svg(source: &str) -> Option<String> {
    let diagram = parse_mermaid(source).ok()?;
    Some(match diagram {
        MermaidDiagram::Flowchart(flowchart) => {
            render_graph_svg(&layout_flowchart(&flowchart), None)
        }
        MermaidDiagram::State(state) => render_graph_svg(&layout_state(&state), Some(&state)),
        MermaidDiagram::Sequence(sequence) => render_sequence_svg(&sequence),
        MermaidDiagram::Pie(pie) => render_pie_svg(&pie),
    })
}

fn svg_open(width: f32, height: f32, label: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width:.1} {height:.1}\" width=\"{width:.1}\" height=\"{height:.1}\" role=\"img\" aria-label=\"{}\">\n",
        escape_xml(label)
    )
}

fn svg_text(
    x: f32,
    y: f32,
    content: &str,
    font_size: f32,
    fill: &str,
    anchor: &str,
    weight: u32,
) -> String {
    format!(
        "<text x=\"{x:.1}\" y=\"{y:.1}\" font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif\" font-size=\"{font_size:.1}\" font-weight=\"{weight}\" fill=\"{fill}\" text-anchor=\"{anchor}\" dominant-baseline=\"central\">{}</text>\n",
        escape_xml(content)
    )
}

fn arrow_polygon(points: &[[f32; 2]], fill: &str) -> String {
    if points.len() < 2 {
        return String::new();
    }
    let tip = points[points.len() - 1];
    let prev = points[points.len() - 2];
    let dx = tip[0] - prev[0];
    let dy = tip[1] - prev[1];
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.01 {
        return String::new();
    }
    let ux = dx / len;
    let uy = dy / len;
    let head = 8.5_f32;
    let half = 4.0_f32;
    let bx = tip[0] - ux * head;
    let by = tip[1] - uy * head;
    let left = [bx - uy * half, by + ux * half];
    let right = [bx + uy * half, by - ux * half];
    format!(
        "<polygon points=\"{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}\" fill=\"{fill}\"/>\n",
        tip[0], tip[1], left[0], left[1], right[0], right[1]
    )
}

fn polyline_points(points: &[[f32; 2]]) -> String {
    points
        .iter()
        .map(|point| format!("{:.1},{:.1}", point[0], point[1]))
        .collect::<Vec<_>>()
        .join(" ")
}

fn wrap_label(label: &str, shape: NodeShape) -> Vec<String> {
    let chars_per_line = match shape {
        NodeShape::Circle => 9,
        NodeShape::Diamond => 13,
        _ => 22,
    };
    let mut lines = Vec::new();
    let mut current = String::new();
    for ch in label.chars() {
        current.push(ch);
        if current.chars().count() >= chars_per_line {
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn render_node_svg(node: &LayoutNode, state: Option<&StateDiagram>, out: &mut String) {
    let x = node.x;
    let y = node.y;
    let w = node.w;
    let h = node.h;
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    if state.is_some() && node.id == "__start__" {
        let _ = writeln!(
            out,
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"8\" fill=\"{GRAPH_NODE_STROKE}\"/>"
        );
        return;
    }
    if state.is_some() && node.id == "__end__" {
        let _ = writeln!(
            out,
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"9\" fill=\"{GRAPH_NODE_STROKE}\"/>"
        );
        let _ = writeln!(
            out,
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"5.4\" fill=\"{GRAPH_NODE_FILL}\"/>"
        );
        return;
    }
    match node.shape {
        NodeShape::Rect => {
            let _ = writeln!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"5.5\" fill=\"{GRAPH_NODE_FILL}\" stroke=\"{GRAPH_NODE_STROKE}\" stroke-width=\"1.3\"/>"
            );
        }
        NodeShape::Rounded => {
            let _ = writeln!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"10\" fill=\"{GRAPH_NODE_FILL}\" stroke=\"{GRAPH_NODE_STROKE}\" stroke-width=\"1.3\"/>"
            );
        }
        NodeShape::Stadium => {
            let r = h * 0.5;
            let _ = writeln!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"{r:.1}\" fill=\"{GRAPH_NODE_FILL}\" stroke=\"{GRAPH_NODE_STROKE}\" stroke-width=\"1.3\"/>"
            );
        }
        NodeShape::Diamond => {
            let _ = writeln!(
                out,
                "<polygon points=\"{cx:.1},{y:.1} {:.1},{cy:.1} {cx:.1},{:.1} {x:.1},{cy:.1}\" fill=\"{GRAPH_NODE_FILL}\" stroke=\"{GRAPH_NODE_STROKE}\" stroke-width=\"1.3\"/>",
                x + w,
                y + h
            );
        }
        NodeShape::Circle => {
            let r = w.min(h) * 0.5;
            let _ = writeln!(
                out,
                "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{r:.1}\" fill=\"{GRAPH_NODE_FILL}\" stroke=\"{GRAPH_NODE_STROKE}\" stroke-width=\"1.3\"/>"
            );
        }
    }
    if node.label.is_empty() {
        return;
    }
    let lines = wrap_label(&node.label, node.shape);
    let line_h = 14.0_f32;
    let start_y = cy - (lines.len().saturating_sub(1)) as f32 * line_h * 0.5;
    for (index, line) in lines.iter().enumerate() {
        let ty = start_y + index as f32 * line_h;
        let _ = writeln!(
            out,
            "<text x=\"{cx:.1}\" y=\"{ty:.1}\" font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif\" font-size=\"11.8\" font-weight=\"550\" fill=\"{GRAPH_TEXT}\" text-anchor=\"middle\" dominant-baseline=\"central\">{}</text>",
            escape_xml(line)
        );
    }
}

fn render_graph_svg(layout: &FlowchartLayout, state: Option<&StateDiagram>) -> String {
    let width = layout.width.max(180.0);
    let height = layout.height.max(120.0);
    let mut out = svg_open(width, height, "Mermaid diagram");
    for group in &layout.subgraphs {
        let _ = writeln!(
            out,
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"9\" fill=\"{GRAPH_SUBGRAPH_FILL}\" stroke=\"{GRAPH_SUBGRAPH_STROKE}\" stroke-width=\"1.2\"/>",
            group.x, group.y, group.w, group.h
        );
        if !group.title.is_empty() {
            let _ = writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif\" font-size=\"10.5\" font-weight=\"600\" fill=\"{GRAPH_MUTED}\" dominant-baseline=\"central\">{}</text>",
                group.x + 10.0,
                group.y + 12.0,
                escape_xml(&group.title)
            );
        }
    }
    for edge in &layout.edges {
        if edge.points.len() < 2 {
            continue;
        }
        let width_attr = match edge.style {
            EdgeStyle::Solid => "1.5",
            EdgeStyle::Dotted => "1.4",
            EdgeStyle::Thick => "2.6",
        };
        let dash = if edge.style == EdgeStyle::Dotted {
            " stroke-dasharray=\"5 4\""
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "<polyline points=\"{}\" fill=\"none\" stroke=\"{GRAPH_EDGE}\" stroke-width=\"{width_attr}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"{dash}/>",
            polyline_points(&edge.points)
        );
        if edge.arrowhead {
            out.push_str(&arrow_polygon(&edge.points, GRAPH_EDGE));
        }
        if let Some(rect) = edge.label_rect {
            let _ = writeln!(
                out,
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"9.5\" fill=\"#ffffff\" stroke=\"{GRAPH_SUBGRAPH_STROKE}\" stroke-width=\"1\"/>",
                rect[0], rect[1], rect[2], rect[3]
            );
        }
    }
    for node in &layout.nodes {
        render_node_svg(node, state, &mut out);
    }
    for edge in &layout.edges {
        if let (Some(label), Some(rect)) = (&edge.label, edge.label_rect) {
            let _ = writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif\" font-size=\"10\" font-weight=\"550\" fill=\"{GRAPH_MUTED}\" text-anchor=\"middle\" dominant-baseline=\"central\">{}</text>",
                rect[0] + rect[2] * 0.5,
                rect[1] + rect[3] * 0.5,
                escape_xml(label)
            );
        }
    }
    out.push_str("</svg>\n");
    out
}

fn render_sequence_svg(sequence: &SequenceDiagram) -> String {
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
    let height = lifeline_bottom + 12.0;
    let participant_x = |id: &str| -> f32 {
        sequence
            .participants
            .iter()
            .position(|participant| participant.id == id)
            .and_then(|index| columns.get(index).copied())
            .unwrap_or(columns.first().copied().unwrap_or(40.0))
    };

    let mut out = svg_open(width, height, "Mermaid sequence diagram");
    for &cx in &columns {
        let _ = writeln!(
            out,
            "<line x1=\"{cx:.1}\" y1=\"{:.1}\" x2=\"{cx:.1}\" y2=\"{lifeline_bottom:.1}\" stroke=\"#8c959f\" stroke-width=\"1.2\" stroke-dasharray=\"4.5 4.5\"/>",
            header_y + pill_h
        );
    }
    for (index, item) in sequence.items.iter().enumerate() {
        let y = step_y[index];
        match item {
            SequenceItem::Message(message) => {
                let fx = participant_x(&message.from);
                let tx = participant_x(&message.to);
                let line_y = y + 25.0;
                let points = if (fx - tx).abs() < 1.0 {
                    let loop_x = (fx + 26.0).min(width - 8.0);
                    vec![
                        [fx, line_y - 8.0],
                        [loop_x, line_y - 8.0],
                        [loop_x, line_y + 8.0],
                        [fx, line_y + 8.0],
                    ]
                } else {
                    vec![[fx, line_y], [tx, line_y]]
                };
                let dash = if message.dotted {
                    " stroke-dasharray=\"5 4\""
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "<polyline points=\"{}\" fill=\"none\" stroke=\"{GRAPH_EDGE}\" stroke-width=\"1.5\" stroke-linecap=\"round\"{dash}/>",
                    polyline_points(&points)
                );
                if message.arrowhead {
                    out.push_str(&arrow_polygon(&points, GRAPH_EDGE));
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
                        let (px, py) = (-uy, ux);
                        let c = 4.0_f32;
                        let _ = writeln!(
                            out,
                            "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{GRAPH_EDGE}\" stroke-width=\"1.5\" stroke-linecap=\"round\"/>",
                            tip[0] - ux * c - px * c,
                            tip[1] - uy * c - py * c,
                            tip[0] + ux * c + px * c,
                            tip[1] + uy * c + py * c
                        );
                        let _ = writeln!(
                            out,
                            "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{GRAPH_EDGE}\" stroke-width=\"1.5\" stroke-linecap=\"round\"/>",
                            tip[0] - ux * c + px * c,
                            tip[1] - uy * c + py * c,
                            tip[0] + ux * c - px * c,
                            tip[1] + uy * c - py * c
                        );
                    }
                }
                if !message.text.is_empty() {
                    let span = (fx - tx).abs();
                    let mid = if span > 40.0 {
                        (fx + tx) * 0.5
                    } else {
                        (fx + 70.0).min(width - 40.0)
                    };
                    out.push_str(&svg_text(
                        mid,
                        line_y - 13.0,
                        &message.text,
                        11.0,
                        GRAPH_TEXT,
                        "middle",
                        500,
                    ));
                }
            }
            SequenceItem::Note(note) => {
                let col_gap_local = columns
                    .windows(2)
                    .next()
                    .map(|pair| pair[1] - pair[0])
                    .unwrap_or(160.0)
                    .max(120.0);
                let (x, w) = match &note.placement {
                    NotePlacement::LeftOf(id) => {
                        let cx = participant_x(id);
                        let w = (col_gap_local * 0.72).min(cx - 10.0).max(70.0);
                        ((cx - w - 10.0).max(4.0), w)
                    }
                    NotePlacement::RightOf(id) => {
                        let cx = participant_x(id);
                        let x = cx + 10.0;
                        let w = (col_gap_local * 0.72).min(width - x - 4.0).max(70.0);
                        (x.min((width - w - 4.0).max(4.0)), w)
                    }
                    NotePlacement::Over(first, second) => {
                        let fx = participant_x(first);
                        let tx = second.as_deref().map(participant_x).unwrap_or(fx);
                        let min_x = fx.min(tx) - col_gap_local * 0.32;
                        let max_x = fx.max(tx) + col_gap_local * 0.32;
                        let x = min_x.max(4.0);
                        let w = (max_x - x).min(width - x - 4.0).max(70.0);
                        (x, w)
                    }
                };
                let ry = (y + 8.0).min(height - 38.0).max(4.0);
                let _ = writeln!(
                    out,
                    "<rect x=\"{x:.1}\" y=\"{ry:.1}\" width=\"{w:.1}\" height=\"34\" rx=\"5\" fill=\"{NOTE_FILL}\" stroke=\"{NOTE_STROKE}\" stroke-width=\"1.2\"/>"
                );
                out.push_str(&svg_text(
                    x + w * 0.5,
                    ry + 17.0,
                    &note.text,
                    10.8,
                    GRAPH_TEXT,
                    "middle",
                    500,
                ));
            }
        }
    }
    for (index, participant) in sequence.participants.iter().enumerate() {
        let cx = columns[index];
        let w = pill_widths[index];
        let stroke = if participant.kind == crate::mermaid::ParticipantKind::Actor {
            GRAPH_NODE_STROKE
        } else {
            ACCENT
        };
        let _ = writeln!(
            out,
            "<rect x=\"{:.1}\" y=\"{header_y:.1}\" width=\"{w:.1}\" height=\"{pill_h:.1}\" rx=\"{:.1}\" fill=\"{ACCENT_SOFT}\" stroke=\"{stroke}\" stroke-width=\"1.2\"/>",
            cx - w * 0.5,
            pill_h * 0.5
        );
        out.push_str(&svg_text(
            cx,
            header_y + pill_h * 0.5,
            &participant.label,
            11.5,
            GRAPH_TEXT,
            "middle",
            600,
        ));
    }
    out.push_str("</svg>\n");
    out
}

fn format_value(value: f64) -> String {
    if (value.fract()).abs() < f64::EPSILON {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

fn render_pie_svg(pie: &PieDiagram) -> String {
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

    let mut out = svg_open(width, height, "Mermaid pie chart");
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
            let color = PIE_COLORS[index % PIE_COLORS.len()];
            let _ = writeln!(
                out,
                "<polygon points=\"{}\" fill=\"{color}\"/>",
                polyline_points(&points)
            );
            angle += sweep;
        }
    } else {
        let _ = writeln!(
            out,
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{outer:.1}\" fill=\"#f6f8fa\"/>"
        );
    }
    let _ = writeln!(
        out,
        "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{inner:.1}\" fill=\"#ffffff\"/>"
    );
    if total <= 0.0 {
        out.push_str(&svg_text(
            cx,
            cy,
            "No values",
            11.0,
            GRAPH_MUTED,
            "middle",
            550,
        ));
    }
    if let Some(title) = &pie.title {
        let _ = writeln!(
            out,
            "<text x=\"12\" y=\"13\" font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif\" font-size=\"12\" font-weight=\"650\" fill=\"{GRAPH_TEXT}\" dominant-baseline=\"central\">{}</text>",
            escape_xml(title)
        );
    }
    let legend_x = 176.0_f32;
    let legend_y = title_h + 18.0_f32;
    for (index, slice) in pie.slices.iter().enumerate() {
        let y = legend_y + index as f32 * 22.0;
        let color = PIE_COLORS[index % PIE_COLORS.len()];
        let _ = writeln!(
            out,
            "<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"4.5\" fill=\"{color}\"/>",
            legend_x + 4.5,
            y + 9.5
        );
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
        let _ = writeln!(
            out,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif\" font-size=\"11\" font-weight=\"500\" fill=\"{GRAPH_TEXT}\" dominant-baseline=\"central\">{}</text>",
            legend_x + 16.0,
            y + 9.5,
            escape_xml(&content)
        );
    }
    out.push_str("</svg>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Block, BlockKind, Frontmatter, Page, PagePath, PageRevision};
    use crate::export::{PageExportOptions, export_page_html};

    #[test]
    fn renders_inline_svg_for_every_supported_diagram() {
        let flowchart = "
flowchart TD
  A[Start] --> B{Ready?}
  B -->|Yes| C([Ship it])
  subgraph Core
    A --> C
  end
";
        let svg = render_mermaid_svg(flowchart).expect("flowchart svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("Ready?"));
        assert!(svg.contains("Core"));
        assert!(svg.contains("<polygon"));

        let sequence =
            "sequenceDiagram\n  participant A as Alice\n  A->>A: Ping\n  Note over A: Remember\n";
        let svg = render_mermaid_svg(sequence).expect("sequence svg");
        assert!(svg.contains("Alice"));
        assert!(svg.contains("Remember"));
        assert!(svg.contains("stroke-dasharray"));

        let state = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Done : Go\n  Done --> [*]\n";
        let svg = render_mermaid_svg(state).expect("state svg");
        assert!(svg.contains("Idle"));
        assert!(svg.contains("Go"));
        assert!(svg.contains("<circle"));

        let pie = "pie showData\n  title Pets\n  \"Dogs\" : 3\n  \"Cats\" : 1\n";
        let svg = render_mermaid_svg(pie).expect("pie svg");
        assert!(svg.contains("Pets"));
        assert!(svg.contains("Dogs"));
        assert!(svg.contains("75%"));

        assert!(render_mermaid_svg("gantt\n title Nope").is_none());
        assert!(render_mermaid_svg("flowchart TD\n A -->").is_none());
    }

    #[test]
    fn html_export_embeds_inline_mermaid_svg_and_escapes_labels() {
        let page = Page {
            path: PagePath::new("Diagram.md").unwrap(),
            title: "Diagram".into(),
            rev: PageRevision::new(1),
            frontmatter: Frontmatter::default(),
            blocks: vec![
                Block {
                    id: "b0".into(),
                    indent: 0,
                    kind: BlockKind::Code {
                        language: Some("mermaid".into()),
                        code: "flowchart TD\n  A[\"<script>\"] --> B[End]\n".into(),
                    },
                },
                Block {
                    id: "b1".into(),
                    indent: 0,
                    kind: BlockKind::Code {
                        language: Some("mermaid".into()),
                        code: "flowchart TD\n  A -->\n".into(),
                    },
                },
            ],
        };
        let html = export_page_html(&page, &PageExportOptions::default());
        assert!(html.contains("<figure class=\"mermaid-diagram\"><svg"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script>"));
        assert_eq!(html.matches("language-mermaid").count(), 1);
        assert!(html.contains("<pre><code class=\"language-mermaid\">"));
    }
}
