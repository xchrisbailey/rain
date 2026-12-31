//! Pure-Rust Mermaid parser and deterministic layered layout engine.
//!
//! Supports flowcharts/graphs (shapes, labeled/dotted/thick edges, chained edges, subgraphs),
//! sequence diagrams, state diagrams and pie charts. No external dependencies and no I/O.

use std::collections::{BTreeMap, BTreeSet};

/// Parsed Mermaid diagram.
#[derive(Clone, Debug, PartialEq)]
pub enum MermaidDiagram {
    Flowchart(FlowchartDiagram),
    Sequence(SequenceDiagram),
    State(StateDiagram),
    Pie(PieDiagram),
}

impl MermaidDiagram {
    /// Human-readable kind badge for headers.
    #[must_use]
    pub const fn kind_label(&self) -> &'static str {
        match self {
            Self::Flowchart(_) => "Flowchart",
            Self::Sequence(_) => "Sequence",
            Self::State(_) => "State",
            Self::Pie(_) => "Pie",
        }
    }
}

/// Flow direction for layered graph layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowDirection {
    TopDown,
    BottomUp,
    LeftRight,
    RightLeft,
}

impl FlowDirection {
    /// True when layers stack vertically.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::TopDown | Self::BottomUp)
    }
}

/// Node outline shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeShape {
    Rect,
    Rounded,
    Stadium,
    Diamond,
    Circle,
}

/// One flowchart node.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowNode {
    pub id: String,
    pub label: String,
    pub shape: NodeShape,
}

/// Edge line style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeStyle {
    Solid,
    Dotted,
    Thick,
}

/// One directed flowchart edge.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub style: EdgeStyle,
    pub arrowhead: bool,
}

/// Grouped subgraph container.
#[derive(Clone, Debug, PartialEq)]
pub struct Subgraph {
    pub title: String,
    pub nodes: Vec<String>,
}

/// Parsed flowchart / graph diagram.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowchartDiagram {
    pub direction: FlowDirection,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    pub subgraphs: Vec<Subgraph>,
}

/// Sequence diagram participant or actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticipantKind {
    Participant,
    Actor,
}

/// One sequence diagram column.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceParticipant {
    pub id: String,
    pub label: String,
    pub kind: ParticipantKind,
}

/// Placement of a sequence note relative to participants.
#[derive(Clone, Debug, PartialEq)]
pub enum NotePlacement {
    LeftOf(String),
    RightOf(String),
    Over(String, Option<String>),
}

/// One sequence message.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceMessage {
    pub from: String,
    pub to: String,
    pub text: String,
    pub dotted: bool,
    pub arrowhead: bool,
    pub cross: bool,
}

/// One sequence note.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceNote {
    pub placement: NotePlacement,
    pub text: String,
}

/// Ordered sequence diagram item.
#[derive(Clone, Debug, PartialEq)]
pub enum SequenceItem {
    Message(SequenceMessage),
    Note(SequenceNote),
}

/// Parsed sequence diagram.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceDiagram {
    pub participants: Vec<SequenceParticipant>,
    pub items: Vec<SequenceItem>,
}

/// One state diagram state.
#[derive(Clone, Debug, PartialEq)]
pub struct StateNode {
    pub id: String,
    pub label: String,
}

/// One state transition.
#[derive(Clone, Debug, PartialEq)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
}

/// Parsed state diagram.
#[derive(Clone, Debug, PartialEq)]
pub struct StateDiagram {
    pub direction: FlowDirection,
    pub states: Vec<StateNode>,
    pub transitions: Vec<StateTransition>,
}

/// One pie chart slice.
#[derive(Clone, Debug, PartialEq)]
pub struct PieSlice {
    pub label: String,
    pub value: f64,
}

/// Parsed pie chart.
#[derive(Clone, Debug, PartialEq)]
pub struct PieDiagram {
    pub title: Option<String>,
    pub show_data: bool,
    pub slices: Vec<PieSlice>,
}

/// Positioned node box in logical diagram pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutNode {
    pub id: String,
    pub label: String,
    pub shape: NodeShape,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Positioned edge route in logical diagram pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutEdge {
    pub from: usize,
    pub to: usize,
    pub style: EdgeStyle,
    pub arrowhead: bool,
    pub label: Option<String>,
    pub label_rect: Option<[f32; 4]>,
    pub points: Vec<[f32; 2]>,
}

/// Positioned subgraph frame.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutSubgraph {
    pub title: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Complete layered graph layout.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowchartLayout {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<LayoutNode>,
    pub edges: Vec<LayoutEdge>,
    pub subgraphs: Vec<LayoutSubgraph>,
}

const PAD: f32 = 28.0;
const RANK_GAP: f32 = 64.0;
const CROSS_GAP: f32 = 40.0;

/// Parses Mermaid source into a diagram or a human-readable error.
pub fn parse_mermaid(source: &str) -> Result<MermaidDiagram, String> {
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let Some(header) = lines.next() else {
        return Err("Mermaid diagram is empty".to_owned());
    };
    let header = header.trim_end_matches(';').trim();
    let tokens: Vec<&str> = header.split_whitespace().collect();
    let first = tokens
        .first()
        .copied()
        .ok_or_else(|| "Mermaid diagram is empty".to_owned())?;
    let rest_lines: Vec<&str> = lines.collect();
    match first.to_ascii_lowercase().as_str() {
        "flowchart" | "graph" => {
            let direction = parse_direction(tokens.get(1).copied());
            parse_flowchart(direction, &rest_lines).map(MermaidDiagram::Flowchart)
        }
        "sequencediagram" => parse_sequence(&rest_lines).map(MermaidDiagram::Sequence),
        "statediagram" | "statediagram-v2" => parse_state(&rest_lines).map(MermaidDiagram::State),
        "pie" => parse_pie(header, &rest_lines).map(MermaidDiagram::Pie),
        _ => Err(format!(
            "Unsupported Mermaid diagram type '{first}'. Supported: flowchart/graph, sequenceDiagram, stateDiagram-v2, pie."
        )),
    }
}

fn parse_direction(raw: Option<&str>) -> FlowDirection {
    match raw.map(str::to_ascii_uppercase).as_deref() {
        Some("LR") => FlowDirection::LeftRight,
        Some("RL") => FlowDirection::RightLeft,
        Some("BT") => FlowDirection::BottomUp,
        _ => FlowDirection::TopDown,
    }
}

fn clean_label(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    stripped.trim().to_owned()
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn skip_ws(s: &str, mut pos: usize) -> usize {
    while let Some(ch) = s[pos..].chars().next() {
        if !ch.is_whitespace() {
            break;
        }
        pos += ch.len_utf8();
    }
    pos
}

fn scan_ident(s: &str, pos: usize) -> Option<(String, usize)> {
    let mut idx = pos;
    let mut out = String::new();
    let mut first = true;
    while let Some(ch) = s[idx..].chars().next() {
        let accept = if first {
            is_ident_char(ch)
        } else if is_ident_char(ch) {
            true
        } else if ch == '-' {
            let mut chars = s[idx + 1..].chars();
            matches!(chars.next(), Some(next) if is_ident_char(next))
        } else {
            false
        };
        if !accept {
            break;
        }
        out.push(ch);
        idx += ch.len_utf8();
        first = false;
    }
    if out.is_empty() {
        None
    } else {
        Some((out, idx))
    }
}

type ParsedNodeToken = (String, Option<(NodeShape, String)>, usize);

fn parse_node_token(s: &str, pos: usize) -> Result<Option<ParsedNodeToken>, String> {
    let pos = skip_ws(s, pos);
    if pos >= s.len() {
        return Ok(None);
    }
    let Some((id, mut idx)) = scan_ident(s, pos) else {
        return Ok(None);
    };
    let save = idx;
    idx = skip_ws(s, idx);
    let rest = &s[idx..];
    let shape = if rest.starts_with("((") {
        let body_start = idx + 2;
        let Some(close_rel) = s[body_start..].find("))") else {
            return Err(format!("unclosed circle node shape for '{id}'"));
        };
        let label = clean_label(&s[body_start..body_start + close_rel]);
        idx = body_start + close_rel + 2;
        Some((NodeShape::Circle, label))
    } else if rest.starts_with("([") {
        let body_start = idx + 2;
        let Some(close_rel) = s[body_start..].find("])") else {
            return Err(format!("unclosed stadium node shape for '{id}'"));
        };
        let label = clean_label(&s[body_start..body_start + close_rel]);
        idx = body_start + close_rel + 2;
        Some((NodeShape::Stadium, label))
    } else if rest.starts_with('[') {
        let body_start = idx + 1;
        let Some(close_rel) = s[body_start..].find(']') else {
            return Err(format!("unclosed rect node shape for '{id}'"));
        };
        let label = clean_label(&s[body_start..body_start + close_rel]);
        idx = body_start + close_rel + 1;
        Some((NodeShape::Rect, label))
    } else if rest.starts_with('(') {
        let body_start = idx + 1;
        let Some(close_rel) = s[body_start..].find(')') else {
            return Err(format!("unclosed rounded node shape for '{id}'"));
        };
        let label = clean_label(&s[body_start..body_start + close_rel]);
        idx = body_start + close_rel + 1;
        Some((NodeShape::Rounded, label))
    } else if rest.starts_with('{') {
        let body_start = idx + 1;
        let Some(close_rel) = s[body_start..].find('}') else {
            return Err(format!("unclosed diamond node shape for '{id}'"));
        };
        let label = clean_label(&s[body_start..body_start + close_rel]);
        idx = body_start + close_rel + 1;
        Some((NodeShape::Diamond, label))
    } else {
        idx = save;
        None
    };
    Ok(Some((id, shape, idx)))
}

fn parse_edge_operator(s: &str, pos: usize) -> Option<(EdgeStyle, bool, Option<String>, usize)> {
    let rest = &s[pos..];
    if rest.starts_with("-->") {
        return Some((EdgeStyle::Solid, true, None, pos + 3));
    }
    if rest.starts_with("---") {
        return Some((EdgeStyle::Solid, false, None, pos + 3));
    }
    if rest.starts_with("-.->") {
        return Some((EdgeStyle::Dotted, true, None, pos + 4));
    }
    if rest.starts_with("-.-") {
        return Some((EdgeStyle::Dotted, false, None, pos + 3));
    }
    if rest.starts_with("==>") {
        return Some((EdgeStyle::Thick, true, None, pos + 3));
    }
    if rest.starts_with("===") {
        return Some((EdgeStyle::Thick, false, None, pos + 3));
    }
    if let Some(body) = rest.strip_prefix("--") {
        let end = body.find("--")?;
        let label = clean_label(&body[..end]);
        let mut after = pos + 2 + end + 2;
        let arrow = s[after..].starts_with('>');
        if arrow || s[after..].starts_with('-') {
            after += 1;
        }
        return Some((EdgeStyle::Solid, arrow, Some(label), after));
    }
    if let Some(body) = rest.strip_prefix("==") {
        let end = body.find("==")?;
        let label = clean_label(&body[..end]);
        let mut after = pos + 2 + end + 2;
        let arrow = s[after..].starts_with('>');
        if arrow || s[after..].starts_with('=') {
            after += 1;
        }
        return Some((EdgeStyle::Thick, arrow, Some(label), after));
    }
    if let Some(body) = rest.strip_prefix("-.") {
        let end = body.find(".-")?;
        let label = clean_label(&body[..end]);
        let mut after = pos + 2 + end + 2;
        let arrow = s[after..].starts_with('>');
        if arrow {
            after += 1;
        }
        return Some((EdgeStyle::Dotted, arrow, Some(label), after));
    }
    None
}

fn upsert_flow_node(nodes: &mut Vec<FlowNode>, id: &str, def: Option<(NodeShape, String)>) {
    if let Some(existing) = nodes.iter_mut().find(|node| node.id == id) {
        if let Some((shape, label)) = def {
            existing.shape = shape;
            existing.label = label;
        }
    } else {
        let (shape, label) = def.unwrap_or((NodeShape::Rect, id.to_owned()));
        nodes.push(FlowNode {
            id: id.to_owned(),
            label,
            shape,
        });
    }
}

fn add_to_subgraphs(subgraphs: &mut [Subgraph], active: &[usize], id: &str) {
    for &index in active {
        if let Some(group) = subgraphs.get_mut(index)
            && !group.nodes.iter().any(|node| node == id)
        {
            group.nodes.push(id.to_owned());
        }
    }
}

fn parse_flowchart(direction: FlowDirection, lines: &[&str]) -> Result<FlowchartDiagram, String> {
    let mut nodes: Vec<FlowNode> = Vec::new();
    let mut edges: Vec<FlowEdge> = Vec::new();
    let mut subgraphs: Vec<Subgraph> = Vec::new();
    let mut active: Vec<usize> = Vec::new();

    for (line_no, raw_line) in lines.iter().enumerate() {
        let line_no = line_no + 2;
        let raw = raw_line.trim_end_matches(';').trim();
        if raw.is_empty() || raw.starts_with("%%") {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("subgraph") {
            let rest = raw["subgraph".len()..].trim();
            let title = if let Some(open) = rest.find('[') {
                rest[open + 1..]
                    .rsplit_once(']')
                    .map_or(rest, |(inner, _)| inner)
                    .trim()
                    .to_owned()
            } else if rest.is_empty() {
                "Group".to_owned()
            } else {
                clean_label(rest)
            };
            subgraphs.push(Subgraph {
                title,
                nodes: Vec::new(),
            });
            active.push(subgraphs.len() - 1);
            continue;
        }
        if lower == "end" {
            active.pop();
            continue;
        }
        if lower.starts_with("style ")
            || lower.starts_with("classdef ")
            || lower.starts_with("class ")
            || lower.starts_with("click ")
            || lower.starts_with("linkstyle ")
            || lower.starts_with("direction ")
        {
            continue;
        }

        let mut cursor = 0usize;
        let Some((mut prev_id, def, next_cursor)) =
            parse_node_token(raw, cursor).map_err(|err| format!("Line {line_no}: {err}"))?
        else {
            return Err(format!(
                "Line {line_no}: expected a node definition or edge, found '{raw}'"
            ));
        };
        cursor = next_cursor;
        upsert_flow_node(&mut nodes, &prev_id, def);
        add_to_subgraphs(&mut subgraphs, &active, &prev_id);

        loop {
            cursor = skip_ws(raw, cursor);
            if cursor >= raw.len() {
                break;
            }
            let Some((style, arrowhead, inline_label, after_op)) = parse_edge_operator(raw, cursor)
            else {
                return Err(format!(
                    "Line {line_no}: expected an edge operator after node '{prev_id}', found '{}'",
                    &raw[cursor..]
                ));
            };
            cursor = skip_ws(raw, after_op);
            let mut label = inline_label;
            if raw[cursor..].starts_with('|') {
                let body = &raw[cursor + 1..];
                let Some(end) = body.find('|') else {
                    return Err(format!(
                        "Line {line_no}: unclosed edge label starting with '|'"
                    ));
                };
                let text = clean_label(&body[..end]);
                if !text.is_empty() {
                    label = Some(text);
                }
                cursor += 1 + end + 1;
            }
            cursor = skip_ws(raw, cursor);
            let Some((next_id, next_def, next_pos)) =
                parse_node_token(raw, cursor).map_err(|err| format!("Line {line_no}: {err}"))?
            else {
                return Err(format!(
                    "Line {line_no}: expected a target node after edge from '{prev_id}'"
                ));
            };
            upsert_flow_node(&mut nodes, &next_id, next_def);
            add_to_subgraphs(&mut subgraphs, &active, &next_id);
            edges.push(FlowEdge {
                from: prev_id,
                to: next_id.clone(),
                label,
                style,
                arrowhead,
            });
            prev_id = next_id;
            cursor = next_pos;
        }
    }

    if nodes.is_empty() {
        return Err("Flowchart contains no nodes".to_owned());
    }
    subgraphs.retain(|group| !group.nodes.is_empty());
    Ok(FlowchartDiagram {
        direction,
        nodes,
        edges,
        subgraphs,
    })
}

fn parse_sequence(lines: &[&str]) -> Result<SequenceDiagram, String> {
    let mut participants: Vec<SequenceParticipant> = Vec::new();
    let mut items: Vec<SequenceItem> = Vec::new();

    fn ensure_participant(
        participants: &mut Vec<SequenceParticipant>,
        id: &str,
        label: Option<String>,
        kind: Option<ParticipantKind>,
    ) {
        if let Some(existing) = participants.iter_mut().find(|p| p.id == id) {
            if let Some(label) = label {
                existing.label = label;
            }
            if let Some(kind) = kind {
                existing.kind = kind;
            }
        } else {
            participants.push(SequenceParticipant {
                id: id.to_owned(),
                label: label.unwrap_or_else(|| id.to_owned()),
                kind: kind.unwrap_or(ParticipantKind::Participant),
            });
        }
    }

    for (line_no, raw_line) in lines.iter().enumerate() {
        let line_no = line_no + 2;
        let raw = raw_line.trim().trim_end_matches(';').trim();
        if raw.is_empty() || raw.starts_with("%%") {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("participant ") || lower.starts_with("actor ") {
            let is_actor = lower.starts_with("actor ");
            let rest = raw[if is_actor {
                "actor".len()
            } else {
                "participant".len()
            }..]
                .trim();
            let (id_part, label_part) = match rest.split_once(" as ") {
                Some((id, label)) => (id.trim(), Some(clean_label(label))),
                None => (rest, None),
            };
            if id_part.is_empty() {
                return Err(format!("Line {line_no}: missing participant id"));
            }
            ensure_participant(
                &mut participants,
                id_part,
                label_part,
                Some(if is_actor {
                    ParticipantKind::Actor
                } else {
                    ParticipantKind::Participant
                }),
            );
            continue;
        }
        if lower.starts_with("note ") || lower == "note" {
            let rest = raw["note".len()..].trim();
            let lower_rest = rest.to_ascii_lowercase();
            let (placement_kind, after_kind) = if lower_rest.starts_with("right of") {
                ("right", &rest["right of".len()..])
            } else if lower_rest.starts_with("left of") {
                ("left", &rest["left of".len()..])
            } else if lower_rest.starts_with("over") {
                ("over", &rest["over".len()..])
            } else {
                return Err(format!(
                    "Line {line_no}: expected 'Note right of', 'Note left of' or 'Note over'"
                ));
            };
            let Some((targets, text)) = after_kind.split_once(':') else {
                return Err(format!("Line {line_no}: note is missing ':' before text"));
            };
            let target_list: Vec<&str> = targets
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let Some(first) = target_list.first().copied() else {
                return Err(format!(
                    "Line {line_no}: note is missing a participant target"
                ));
            };
            ensure_participant(&mut participants, first, None, None);
            let placement = match placement_kind {
                "left" => NotePlacement::LeftOf(first.to_owned()),
                "right" => NotePlacement::RightOf(first.to_owned()),
                _ => {
                    let second = target_list.get(1).copied();
                    if let Some(second) = second {
                        ensure_participant(&mut participants, second, None, None);
                    }
                    NotePlacement::Over(first.to_owned(), second.map(str::to_owned))
                }
            };
            items.push(SequenceItem::Note(SequenceNote {
                placement,
                text: clean_label(text),
            }));
            continue;
        }
        if is_ignored_sequence_directive(&lower) {
            continue;
        }

        let mut found: Option<(usize, &'static str)> = None;
        for (idx, ch) in raw.char_indices() {
            if ch != '-' {
                continue;
            }
            let rest = &raw[idx..];
            let op = if rest.starts_with("-->>") {
                Some("-->>")
            } else if rest.starts_with("->>") {
                Some("->>")
            } else if rest.starts_with("--x") {
                Some("--x")
            } else if rest.starts_with("-x") {
                Some("-x")
            } else if rest.starts_with("-->") {
                Some("-->")
            } else if rest.starts_with("->") {
                Some("->")
            } else {
                None
            };
            if let Some(op) = op {
                found = Some((idx, op));
                break;
            }
        }
        let Some((arrow_idx, op)) = found else {
            return Err(format!(
                "Line {line_no}: expected a participant, message arrow, or Note, found '{raw}'"
            ));
        };
        let left = raw[..arrow_idx].trim();
        if left.is_empty() {
            return Err(format!(
                "Line {line_no}: message is missing a source participant"
            ));
        }
        let right = raw[arrow_idx + op.len()..].trim();
        let (target, text) = match right.split_once(':') {
            Some((target, text)) => (target.trim(), clean_label(text)),
            None => (right, String::new()),
        };
        if target.is_empty() {
            return Err(format!(
                "Line {line_no}: message is missing a target participant"
            ));
        }
        ensure_participant(&mut participants, left, None, None);
        ensure_participant(&mut participants, target, None, None);
        items.push(SequenceItem::Message(SequenceMessage {
            from: left.to_owned(),
            to: target.to_owned(),
            text,
            dotted: op.starts_with("--"),
            arrowhead: op.ends_with(">>"),
            cross: op.ends_with('x'),
        }));
    }

    if participants.is_empty() && items.is_empty() {
        return Err("Sequence diagram is empty".to_owned());
    }
    Ok(SequenceDiagram {
        participants,
        items,
    })
}

fn is_ignored_sequence_directive(lower: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "autonumber",
        "activate",
        "deactivate",
        "loop",
        "alt",
        "else",
        "opt",
        "par",
        "and",
        "critical",
        "option",
        "break",
        "rect",
        "end",
        "box",
        "create",
        "destroy",
        "link",
        "links",
        "properties",
    ];
    KEYWORDS.iter().any(|keyword| {
        lower == *keyword
            || lower
                .strip_prefix(keyword)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    })
}

fn parse_state(lines: &[&str]) -> Result<StateDiagram, String> {
    let mut direction = FlowDirection::TopDown;
    let mut states: Vec<StateNode> = Vec::new();
    let mut transitions: Vec<StateTransition> = Vec::new();

    fn ensure_state(states: &mut Vec<StateNode>, id: &str, label: Option<String>) {
        if let Some(existing) = states.iter_mut().find(|state| state.id == id) {
            if let Some(label) = label
                && !label.is_empty()
            {
                existing.label = label;
            }
        } else {
            states.push(StateNode {
                id: id.to_owned(),
                label: label.unwrap_or_else(|| id.to_owned()),
            });
        }
    }

    for (line_no, raw_line) in lines.iter().enumerate() {
        let line_no = line_no + 2;
        let raw = raw_line.trim().trim_end_matches(';').trim();
        if raw.is_empty()
            || raw.starts_with("%%")
            || raw == "}"
            || raw.starts_with("note")
            || raw.starts_with("end note")
        {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("direction ") {
            direction = parse_direction(raw["direction ".len()..].split_whitespace().next());
            continue;
        }
        if lower.starts_with("state ") {
            let rest = raw["state".len()..].trim();
            let rest = rest.trim_end_matches('{').trim();
            if let Some((label_part, id_part)) = rest.split_once(" as ") {
                let label = clean_label(label_part);
                let id = id_part.trim();
                if !id.is_empty() {
                    ensure_state(&mut states, id, Some(label));
                }
            } else if let Some((id, desc)) = rest.split_once(" : ") {
                ensure_state(&mut states, id.trim(), Some(clean_label(desc)));
            } else if !rest.is_empty() && !rest.contains(' ') {
                ensure_state(&mut states, rest, None);
            }
            continue;
        }
        if lower.starts_with("classdef ")
            || lower.starts_with("class ")
            || lower.starts_with("style ")
            || lower.starts_with("<<")
        {
            continue;
        }
        if let Some((id, desc)) = raw.split_once(" : ")
            && !raw.contains("-->")
            && !raw.contains("->")
        {
            let id = id.trim();
            if !id.is_empty() && id != "[*]" {
                ensure_state(&mut states, id, Some(clean_label(desc)));
            }
            continue;
        }
        let Some((arrow_idx, op_len)) = find_state_arrow(raw) else {
            return Err(format!(
                "Line {line_no}: expected a state definition or transition, found '{raw}'"
            ));
        };
        let left = raw[..arrow_idx].trim();
        let right = raw[arrow_idx + op_len..].trim();
        let (target, label) = match right.split_once(':') {
            Some((target, text)) => (target.trim(), Some(clean_label(text))),
            None => (right, None),
        };
        if left.is_empty() || target.is_empty() {
            return Err(format!("Line {line_no}: incomplete state transition"));
        }
        let from_id = if left == "[*]" {
            "__start__".to_owned()
        } else {
            ensure_state(&mut states, left, None);
            left.to_owned()
        };
        let to_id = if target == "[*]" {
            "__end__".to_owned()
        } else {
            ensure_state(&mut states, target, None);
            target.to_owned()
        };
        transitions.push(StateTransition {
            from: from_id,
            to: to_id,
            label: label.filter(|value| !value.is_empty()),
        });
    }

    if states.is_empty() && transitions.is_empty() {
        return Err("State diagram contains no states or transitions".to_owned());
    }
    Ok(StateDiagram {
        direction,
        states,
        transitions,
    })
}

fn find_state_arrow(s: &str) -> Option<(usize, usize)> {
    for (idx, ch) in s.char_indices() {
        if ch == '-' {
            let rest = &s[idx..];
            if rest.starts_with("-->") {
                return Some((idx, 3));
            }
            if rest.starts_with("->") {
                return Some((idx, 2));
            }
        }
    }
    None
}

fn parse_pie(header: &str, lines: &[&str]) -> Result<PieDiagram, String> {
    let mut title: Option<String> = None;
    let mut show_data = false;
    let rest = header["pie".len()..].trim();
    let mut rest = rest;
    if rest.to_ascii_lowercase().starts_with("showdata") {
        show_data = true;
        rest = rest["showdata".len()..].trim();
    }
    if rest.to_ascii_lowercase().starts_with("title") {
        let text = rest["title".len()..].trim().trim_start_matches(':').trim();
        if !text.is_empty() {
            title = Some(text.to_owned());
        }
    }

    let mut slices: Vec<PieSlice> = Vec::new();
    for (line_no, raw_line) in lines.iter().enumerate() {
        let line_no = line_no + 2;
        let raw = raw_line.trim().trim_end_matches(';').trim();
        if raw.is_empty() || raw.starts_with("%%") {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("title") {
            let text = raw["title".len()..].trim().trim_start_matches(':').trim();
            if !text.is_empty() {
                title = Some(text.to_owned());
            }
            continue;
        }
        if lower.starts_with("showdata") {
            show_data = true;
            continue;
        }
        let Some(colon) = raw.rfind(':') else {
            return Err(format!(
                "Line {line_no}: expected '\"Slice Label\" : value', found '{raw}'"
            ));
        };
        let label = clean_label(&raw[..colon]);
        if label.is_empty() {
            return Err(format!("Line {line_no}: pie slice label is empty"));
        }
        let value_raw = raw[colon + 1..].trim();
        let value: f64 = value_raw
            .parse()
            .map_err(|_| format!("Line {line_no}: invalid pie slice value '{value_raw}'"))?;
        if !value.is_finite() || value < 0.0 {
            return Err(format!(
                "Line {line_no}: pie slice value must be a finite non-negative number"
            ));
        }
        slices.push(PieSlice { label, value });
    }
    if slices.is_empty() {
        return Err("Pie chart has no slices".to_owned());
    }
    Ok(PieDiagram {
        title,
        show_data,
        slices,
    })
}

fn node_size(shape: NodeShape, label: &str) -> (f32, f32) {
    if label.is_empty() && shape == NodeShape::Circle {
        return (18.0, 18.0);
    }
    let chars = label.chars().count().max(1) as f32;
    let chars_per_line = match shape {
        NodeShape::Circle => 9.0,
        NodeShape::Diamond => 13.0,
        _ => 22.0,
    };
    let lines = (chars / chars_per_line).ceil().max(1.0);
    let visible_chars = chars.min(chars_per_line);
    let text_w = (visible_chars * 7.2).max(20.0);
    let line_h = 15.0;
    match shape {
        NodeShape::Rect | NodeShape::Rounded => (
            (text_w + 28.0).clamp(76.0, 196.0),
            (lines * line_h + 22.0).max(42.0),
        ),
        NodeShape::Stadium => (
            (text_w + 42.0).clamp(88.0, 206.0),
            (lines * line_h + 22.0).max(44.0),
        ),
        NodeShape::Diamond => (
            (text_w + 58.0).clamp(112.0, 226.0),
            (lines * line_h + 58.0).max(72.0),
        ),
        NodeShape::Circle => {
            let diameter = (text_w + 26.0)
                .max(lines * line_h + 26.0)
                .clamp(64.0, 132.0);
            (diameter, diameter)
        }
    }
}

fn visit_layers(
    node: usize,
    adj: &[Vec<usize>],
    state: &mut [u8],
    back_edges: &mut BTreeSet<(usize, usize)>,
    postorder: &mut Vec<usize>,
) {
    state[node] = 1;
    for &next in &adj[node] {
        if next == node {
            back_edges.insert((node, next));
            continue;
        }
        match state[next] {
            1 => {
                back_edges.insert((node, next));
            }
            0 => visit_layers(next, adj, state, back_edges, postorder),
            _ => {}
        }
    }
    state[node] = 2;
    postorder.push(node);
}

/// Computes a deterministic layered layout for any flowchart.
#[must_use]
pub fn layout_flowchart(diagram: &FlowchartDiagram) -> FlowchartLayout {
    let count = diagram.nodes.len();
    if count == 0 {
        return FlowchartLayout {
            width: 0.0,
            height: 0.0,
            nodes: Vec::new(),
            edges: Vec::new(),
            subgraphs: Vec::new(),
        };
    }
    let mut index_of: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, node) in diagram.nodes.iter().enumerate() {
        index_of.insert(node.id.as_str(), index);
    }
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut edge_pairs: Vec<(usize, usize)> = Vec::new();
    for edge in &diagram.edges {
        if let (Some(&from), Some(&to)) = (
            index_of.get(edge.from.as_str()),
            index_of.get(edge.to.as_str()),
        ) {
            adjacency[from].push(to);
            edge_pairs.push((from, to));
        }
    }

    // DFS reverse-postorder topological ordering ignoring back edges breaks cycles cleanly.
    let mut state = vec![0u8; count];
    let mut back_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut postorder: Vec<usize> = Vec::with_capacity(count);
    for node in 0..count {
        if state[node] == 0 {
            visit_layers(
                node,
                &adjacency,
                &mut state,
                &mut back_edges,
                &mut postorder,
            );
        }
    }
    let mut layer = vec![0usize; count];
    for &node in postorder.iter().rev() {
        for &next in &adjacency[node] {
            if back_edges.contains(&(node, next)) {
                continue;
            }
            let candidate = layer[node] + 1;
            if layer[next] < candidate {
                layer[next] = candidate;
            }
        }
    }
    let max_layer = layer.iter().copied().max().unwrap_or(0);
    let mut groups: Vec<Vec<usize>> = vec![Vec::new(); max_layer + 1];
    for node in 0..count {
        groups[layer[node]].push(node);
    }

    let sizes: Vec<(f32, f32)> = diagram
        .nodes
        .iter()
        .map(|node| node_size(node.shape, &node.label))
        .collect();
    let vertical = diagram.direction.is_vertical();
    let cross_size = |node: usize| -> f32 {
        if vertical {
            sizes[node].0
        } else {
            sizes[node].1
        }
    };
    let main_size = |node: usize| -> f32 {
        if vertical {
            sizes[node].1
        } else {
            sizes[node].0
        }
    };

    let mut layer_cross_total: Vec<f32> = Vec::with_capacity(groups.len());
    for group in &groups {
        let total: f32 = group.iter().map(|&n| cross_size(n)).sum::<f32>()
            + CROSS_GAP * group.len().saturating_sub(1) as f32;
        layer_cross_total.push(total);
    }
    let max_cross = layer_cross_total.iter().copied().fold(0.0_f32, f32::max);

    let mut layer_main_start: Vec<f32> = Vec::with_capacity(groups.len());
    let mut layer_thickness: Vec<f32> = Vec::with_capacity(groups.len());
    let mut main_cursor = 0.0_f32;
    for group in &groups {
        let thickness = group.iter().map(|&n| main_size(n)).fold(0.0_f32, f32::max);
        layer_main_start.push(main_cursor);
        layer_thickness.push(thickness);
        main_cursor += thickness + RANK_GAP;
    }
    let total_main = (main_cursor - RANK_GAP).max(0.0);

    let mut layout_nodes: Vec<LayoutNode> = Vec::with_capacity(count);
    for (idx, node) in diagram.nodes.iter().enumerate() {
        let (w, h) = sizes[idx];
        layout_nodes.push(LayoutNode {
            id: node.id.clone(),
            label: node.label.clone(),
            shape: node.shape,
            x: 0.0,
            y: 0.0,
            w,
            h,
        });
    }
    for (layer_idx, group) in groups.iter().enumerate() {
        let total = layer_cross_total[layer_idx];
        let mut cross_cursor = (max_cross - total) * 0.5;
        let thickness = layer_thickness[layer_idx];
        for &node in group {
            let (w, h) = sizes[node];
            let cross = cross_cursor;
            cross_cursor += cross_size(node) + CROSS_GAP;
            let main = layer_main_start[layer_idx] + (thickness - main_size(node)) * 0.5;
            let (x, y) = match diagram.direction {
                FlowDirection::TopDown => (PAD + cross, PAD + main),
                FlowDirection::BottomUp => (PAD + cross, PAD + (total_main - main - h)),
                FlowDirection::LeftRight => (PAD + main, PAD + cross),
                FlowDirection::RightLeft => (PAD + (total_main - main - w), PAD + cross),
            };
            layout_nodes[node].x = x;
            layout_nodes[node].y = y;
        }
    }

    let width = if vertical {
        PAD * 2.0 + max_cross
    } else {
        PAD * 2.0 + total_main
    };
    let height = if vertical {
        PAD * 2.0 + total_main
    } else {
        PAD * 2.0 + max_cross
    };
    let width = width.max(180.0);
    let height = height.max(120.0);

    let mut layout_subgraphs: Vec<LayoutSubgraph> = Vec::new();
    for group in &diagram.subgraphs {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut any = false;
        for id in &group.nodes {
            let Some(&idx) = index_of.get(id.as_str()) else {
                continue;
            };
            let node = &layout_nodes[idx];
            any = true;
            min_x = min_x.min(node.x);
            min_y = min_y.min(node.y);
            max_x = max_x.max(node.x + node.w);
            max_y = max_y.max(node.y + node.h);
        }
        if !any {
            continue;
        }
        let x = (min_x - 14.0).max(3.0);
        let y = (min_y - 14.0).max(3.0);
        let right = (max_x + 14.0).min(width - 3.0);
        let bottom = (max_y + 14.0).min(height - 3.0);
        layout_subgraphs.push(LayoutSubgraph {
            title: group.title.clone(),
            x,
            y,
            w: (right - x).max(20.0),
            h: (bottom - y).max(20.0),
        });
    }

    let mut layout_edges: Vec<LayoutEdge> = Vec::new();
    for (edge_index, edge) in diagram.edges.iter().enumerate() {
        let Some((from, to)) = edge_pairs.get(edge_index).copied() else {
            continue;
        };
        let (points, default_mid) = route_edge(&layout_nodes, from, to, diagram.direction);
        let label_rect = edge.label.as_ref().map(|label| {
            let chars = label.chars().count().max(1) as f32;
            let pill_w = (chars * 6.4 + 16.0).clamp(30.0, 172.0);
            let pill_h = 20.0;
            let x = (default_mid[0] - pill_w * 0.5).clamp(4.0, (width - pill_w - 4.0).max(4.0));
            let y = (default_mid[1] - pill_h * 0.5).clamp(4.0, (height - pill_h - 4.0).max(4.0));
            [x, y, pill_w, pill_h]
        });
        layout_edges.push(LayoutEdge {
            from,
            to,
            style: edge.style,
            arrowhead: edge.arrowhead,
            label: edge.label.clone(),
            label_rect,
            points,
        });
    }

    FlowchartLayout {
        width,
        height,
        nodes: layout_nodes,
        edges: layout_edges,
        subgraphs: layout_subgraphs,
    }
}

/// Layout for a state diagram, reusing the layered flowchart engine.
#[must_use]
pub fn layout_state(diagram: &StateDiagram) -> FlowchartLayout {
    let mut flowchart = FlowchartDiagram {
        direction: diagram.direction,
        nodes: Vec::new(),
        edges: Vec::new(),
        subgraphs: Vec::new(),
    };
    let mut has_start = false;
    let mut has_end = false;
    for state in &diagram.states {
        flowchart.nodes.push(FlowNode {
            id: state.id.clone(),
            label: state.label.clone(),
            shape: match state.id.as_str() {
                "__start__" | "__end__" => NodeShape::Circle,
                _ => NodeShape::Rounded,
            },
        });
    }
    for transition in &diagram.transitions {
        if transition.from == "__start__" {
            has_start = true;
        }
        if transition.to == "__end__" {
            has_end = true;
        }
        flowchart.edges.push(FlowEdge {
            from: transition.from.clone(),
            to: transition.to.clone(),
            label: transition.label.clone(),
            style: EdgeStyle::Solid,
            arrowhead: true,
        });
    }
    if has_start && !flowchart.nodes.iter().any(|node| node.id == "__start__") {
        flowchart.nodes.push(FlowNode {
            id: "__start__".to_owned(),
            label: String::new(),
            shape: NodeShape::Circle,
        });
    }
    if has_end && !flowchart.nodes.iter().any(|node| node.id == "__end__") {
        flowchart.nodes.push(FlowNode {
            id: "__end__".to_owned(),
            label: String::new(),
            shape: NodeShape::Circle,
        });
    }
    for node in &mut flowchart.nodes {
        if node.id == "__start__" || node.id == "__end__" {
            node.label.clear();
        }
    }
    layout_flowchart(&flowchart)
}

fn polyline_midpoint(points: &[[f32; 2]]) -> [f32; 2] {
    if points.is_empty() {
        return [0.0, 0.0];
    }
    if points.len() == 1 {
        return points[0];
    }
    let mut lengths: Vec<f32> = Vec::with_capacity(points.len() - 1);
    let mut total = 0.0_f32;
    for pair in points.windows(2) {
        let dx = pair[1][0] - pair[0][0];
        let dy = pair[1][1] - pair[0][1];
        let len = (dx * dx + dy * dy).sqrt();
        lengths.push(len);
        total += len;
    }
    if total <= f32::EPSILON {
        return points[0];
    }
    let target = total * 0.5;
    let mut walked = 0.0_f32;
    for (seg_idx, &len) in lengths.iter().enumerate() {
        if walked + len >= target || seg_idx + 1 == lengths.len() {
            let t = if len <= f32::EPSILON {
                0.0
            } else {
                ((target - walked) / len).clamp(0.0, 1.0)
            };
            let a = points[seg_idx];
            let b = points[seg_idx + 1];
            return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        }
        walked += len;
    }
    points[points.len() / 2]
}

fn route_edge(
    nodes: &[LayoutNode],
    from: usize,
    to: usize,
    direction: FlowDirection,
) -> (Vec<[f32; 2]>, [f32; 2]) {
    let Some(a) = nodes.get(from) else {
        return (Vec::new(), [0.0, 0.0]);
    };
    let Some(b) = nodes.get(to) else {
        return (Vec::new(), [0.0, 0.0]);
    };
    let (ax, ay, aw, ah) = (a.x, a.y, a.w, a.h);
    let (bx, by, bw, bh) = (b.x, b.y, b.w, b.h);
    let (acx, acy) = (ax + aw * 0.5, ay + ah * 0.5);
    let (bcx, bcy) = (bx + bw * 0.5, by + bh * 0.5);

    if from == to {
        let points = vec![
            [ax + aw, ay + ah * 0.32],
            [ax + aw + 18.0, ay + ah * 0.32],
            [ax + aw + 18.0, ay + ah * 0.68],
            [ax + aw, ay + ah * 0.68],
        ];
        let mid = [ax + aw + 26.0, acy];
        return (points, mid);
    }

    let vertical = direction.is_vertical();
    let points: Vec<[f32; 2]>;
    if vertical {
        if bcy > acy + ah * 0.5 {
            let start = [acx, ay + ah];
            let end = [bcx, by];
            if (start[0] - end[0]).abs() < 0.5 || end[1] <= start[1] + 4.0 {
                points = vec![start, end];
            } else {
                let mid_y = (start[1] + end[1]) * 0.5;
                points = vec![start, [start[0], mid_y], [end[0], mid_y], end];
            }
        } else if bcy < acy - ah * 0.5 {
            let start = [acx, ay];
            let end = [bcx, by + bh];
            if (start[0] - end[0]).abs() < 0.5 || start[1] <= end[1] + 4.0 {
                points = vec![start, end];
            } else {
                let mid_y = (start[1] + end[1]) * 0.5;
                points = vec![start, [start[0], mid_y], [end[0], mid_y], end];
            }
        } else if bcx >= acx {
            let start = [ax + aw, acy];
            let end = [bx, bcy];
            let mid_x = (start[0] + end[0]) * 0.5;
            points = vec![start, [mid_x, start[1]], [mid_x, end[1]], end];
        } else {
            let start = [ax, acy];
            let end = [bx + bw, bcy];
            let mid_x = (start[0] + end[0]) * 0.5;
            points = vec![start, [mid_x, start[1]], [mid_x, end[1]], end];
        }
    } else if bcx > acx + aw * 0.5 {
        let start = [ax + aw, acy];
        let end = [bx, bcy];
        if (start[1] - end[1]).abs() < 0.5 || end[0] <= start[0] + 4.0 {
            points = vec![start, end];
        } else {
            let mid_x = (start[0] + end[0]) * 0.5;
            points = vec![start, [mid_x, start[1]], [mid_x, end[1]], end];
        }
    } else if bcx < acx - aw * 0.5 {
        let start = [ax, acy];
        let end = [bx + bw, bcy];
        if (start[1] - end[1]).abs() < 0.5 || start[0] <= end[0] + 4.0 {
            points = vec![start, end];
        } else {
            let mid_x = (start[0] + end[0]) * 0.5;
            points = vec![start, [mid_x, start[1]], [mid_x, end[1]], end];
        }
    } else if bcy >= acy {
        let start = [acx, ay + ah];
        let end = [bcx, by];
        let mid_y = (start[1] + end[1]) * 0.5;
        points = vec![start, [start[0], mid_y], [end[0], mid_y], end];
    } else {
        let start = [acx, ay];
        let end = [bcx, by + bh];
        let mid_y = (start[1] + end[1]) * 0.5;
        points = vec![start, [start[0], mid_y], [end[0], mid_y], end];
    }
    let mut deduped: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for point in points {
        if deduped.last().is_none_or(|last| {
            (last[0] - point[0]).abs() > 0.25 || (last[1] - point[1]).abs() > 0.25
        }) {
            deduped.push(point);
        }
    }
    if deduped.len() < 2 {
        deduped = vec![[acx, acy], [bcx, bcy]];
    }
    let mid = polyline_midpoint(&deduped);
    (deduped, mid)
}
