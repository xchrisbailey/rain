//! Mermaid parser and layout API (re-exported from `rain-core` so HTML export shares it).

pub use rain_core::mermaid::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flowchart_with_shapes_subgraphs_and_edges() {
        let src = r#"
%% comment
flowchart TD
  A[Start] --> B{Ready?}
  B -->|Yes| C([Ship it])
  B -. No .-> D((Iterate))
  C == hot ==> E(Rounded)
  D --- E
  subgraph Core
    A --> D
  end
  classDef hot fill:#f00
  click A callback
"#;
        let diagram = parse_mermaid(src).expect("valid flowchart");
        let MermaidDiagram::Flowchart(fc) = diagram else {
            panic!("expected flowchart");
        };
        assert_eq!(fc.direction, FlowDirection::TopDown);
        assert_eq!(fc.nodes.len(), 5);
        let shape_of = |id: &str| {
            fc.nodes
                .iter()
                .find(|node| node.id == id)
                .map(|node| node.shape)
        };
        assert_eq!(shape_of("A"), Some(NodeShape::Rect));
        assert_eq!(shape_of("B"), Some(NodeShape::Diamond));
        assert_eq!(shape_of("C"), Some(NodeShape::Stadium));
        assert_eq!(shape_of("D"), Some(NodeShape::Circle));
        assert_eq!(shape_of("E"), Some(NodeShape::Rounded));
        assert_eq!(fc.edges.len(), 6);
        let yes = fc
            .edges
            .iter()
            .find(|e| e.from == "B" && e.to == "C")
            .unwrap();
        assert_eq!(yes.label.as_deref(), Some("Yes"));
        assert_eq!(yes.style, EdgeStyle::Solid);
        assert!(yes.arrowhead);
        let no = fc
            .edges
            .iter()
            .find(|e| e.from == "B" && e.to == "D")
            .unwrap();
        assert_eq!(no.style, EdgeStyle::Dotted);
        assert_eq!(no.label.as_deref(), Some("No"));
        let hot = fc
            .edges
            .iter()
            .find(|e| e.from == "C" && e.to == "E")
            .unwrap();
        assert_eq!(hot.style, EdgeStyle::Thick);
        let plain = fc
            .edges
            .iter()
            .find(|e| e.from == "D" && e.to == "E")
            .unwrap();
        assert!(!plain.arrowhead);
        assert_eq!(fc.subgraphs.len(), 1);
        assert_eq!(fc.subgraphs[0].title, "Core");
        assert_eq!(fc.subgraphs[0].nodes, vec!["A", "D"]);
    }

    #[test]
    fn flowcharts_support_directions_quoted_labels_and_chains() {
        for (header, expected) in [
            ("graph LR", FlowDirection::LeftRight),
            ("flowchart RL", FlowDirection::RightLeft),
            ("flowchart BT", FlowDirection::BottomUp),
            ("graph TB", FlowDirection::TopDown),
        ] {
            let src = format!("{header}\n  A[\"Quoted (label)\"] --> B --> C");
            let MermaidDiagram::Flowchart(fc) = parse_mermaid(&src).unwrap() else {
                panic!("expected flowchart");
            };
            assert_eq!(fc.direction, expected);
            assert_eq!(fc.nodes.len(), 3);
            assert_eq!(fc.nodes[0].label, "Quoted (label)");
            assert_eq!(fc.edges.len(), 2);
            assert_eq!(fc.edges[0].to, "B");
            assert_eq!(fc.edges[1].from, "B");
            assert_eq!(fc.edges[1].to, "C");
        }
    }

    #[test]
    fn layout_breaks_cycles_and_never_overlaps() {
        let src = "flowchart TD\n A --> B\n B --> C\n C --> A\n C --> D";
        let MermaidDiagram::Flowchart(fc) = parse_mermaid(src).unwrap() else {
            panic!("expected flowchart");
        };
        let layout = layout_flowchart(&fc);
        assert_eq!(layout.nodes.len(), 4);
        assert!(layout.width > 0.0 && layout.height > 0.0);
        for i in 0..layout.nodes.len() {
            for j in i + 1..layout.nodes.len() {
                let a = &layout.nodes[i];
                let b = &layout.nodes[j];
                let overlap_x = a.x < b.x + b.w && b.x < a.x + a.w;
                let overlap_y = a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!(overlap_x && overlap_y), "nodes {i} and {j} overlap");
            }
        }
        for edge in &layout.edges {
            assert!(edge.points.len() >= 2);
            for point in &edge.points {
                assert!(point[0].is_finite() && point[1].is_finite());
            }
        }
    }

    #[test]
    fn layout_produces_subgraph_bounds_for_members() {
        let src = "flowchart TD\n subgraph S[Group One]\n A[One] --> B[Two]\n end\n B --> C[Three]";
        let MermaidDiagram::Flowchart(fc) = parse_mermaid(src).unwrap() else {
            panic!("expected flowchart");
        };
        let layout = layout_flowchart(&fc);
        assert_eq!(layout.subgraphs.len(), 1);
        let frame = &layout.subgraphs[0];
        assert_eq!(frame.title, "Group One");
        for id in ["A", "B"] {
            let node = layout.nodes.iter().find(|n| n.id == id).unwrap();
            assert!(node.x >= frame.x && node.y >= frame.y);
            assert!(node.x + node.w <= frame.x + frame.w);
            assert!(node.y + node.h <= frame.y + frame.h);
        }
    }

    #[test]
    fn parses_sequence_diagram_participants_arrows_and_notes() {
        let src = r#"
sequenceDiagram
  autonumber
  participant A as Alice
  actor B as Bob
  A->>B: Hello Bob
  B-->>A: Hi Alice
  A->B: Solid
  B-->A: Dotted
  A-xB: Cross
  B--xA: Dotted cross
  Note right of A: Remember this
  Note left of B: Side note
  Note over A,B: Shared note
  loop Every day
    A->>B: Ping
  end
  activate B
  deactivate B
"#;
        let MermaidDiagram::Sequence(seq) = parse_mermaid(src).unwrap() else {
            panic!("expected sequence");
        };
        assert_eq!(seq.participants.len(), 2);
        assert_eq!(seq.participants[0].label, "Alice");
        assert_eq!(seq.participants[1].kind, ParticipantKind::Actor);
        let messages: Vec<&SequenceMessage> = seq
            .items
            .iter()
            .filter_map(|item| match item {
                SequenceItem::Message(message) => Some(message),
                SequenceItem::Note(_) => None,
            })
            .collect();
        assert_eq!(messages.len(), 7);
        assert!(messages[0].arrowhead && !messages[0].dotted);
        assert!(messages[1].arrowhead && messages[1].dotted);
        assert!(!messages[2].arrowhead && !messages[2].dotted);
        assert!(!messages[3].arrowhead && messages[3].dotted);
        assert!(messages[4].cross && !messages[4].dotted);
        assert!(messages[5].cross && messages[5].dotted);
        let notes: Vec<&SequenceNote> = seq
            .items
            .iter()
            .filter_map(|item| match item {
                SequenceItem::Note(note) => Some(note),
                SequenceItem::Message(_) => None,
            })
            .collect();
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0].placement, NotePlacement::RightOf("A".to_owned()));
        assert_eq!(
            notes[2].placement,
            NotePlacement::Over("A".to_owned(), Some("B".to_owned()))
        );
    }

    #[test]
    fn parses_state_diagram_and_layouts_it() {
        let src = r#"
stateDiagram-v2
  [*] --> Idle
  state "Loading data" as Load
  Idle --> Load : Start
  Load --> Done : Finish
  Done --> [*]
  state Idle {
    [*] --> Idle
  }
"#;
        let MermaidDiagram::State(state) = parse_mermaid(src).unwrap() else {
            panic!("expected state");
        };
        assert!(
            state
                .states
                .iter()
                .any(|s| s.id == "Load" && s.label == "Loading data")
        );
        assert_eq!(state.transitions.len(), 5);
        assert_eq!(state.transitions[0].from, "__start__");
        assert_eq!(state.transitions[3].to, "__end__");
        let layout = layout_state(&state);
        assert!(layout.nodes.iter().any(|n| n.id == "__start__"));
        assert!(layout.nodes.iter().any(|n| n.id == "__end__"));
        assert!(!layout.edges.is_empty());
    }

    #[test]
    fn parses_pie_chart() {
        let src = "pie showData\n title Favourite pets\n \"Dogs\" : 42.5\n \"Cats\" : 30\n";
        let MermaidDiagram::Pie(pie) = parse_mermaid(src).unwrap() else {
            panic!("expected pie");
        };
        assert!(pie.show_data);
        assert_eq!(pie.title.as_deref(), Some("Favourite pets"));
        assert_eq!(pie.slices.len(), 2);
        assert_eq!(pie.slices[0].label, "Dogs");
        assert!((pie.slices[0].value - 42.5).abs() < f64::EPSILON);
        let inline = "pie\n\"Alpha\" : 1\n\"Beta\" : 3";
        let MermaidDiagram::Pie(pie) = parse_mermaid(inline).unwrap() else {
            panic!("expected pie");
        };
        assert!(!pie.show_data);
        assert_eq!(pie.slices.len(), 2);
    }

    #[test]
    fn rejects_empty_malformed_and_unsupported_diagrams() {
        assert!(parse_mermaid("").is_err());
        assert!(parse_mermaid("   \n%% only comment").is_err());
        assert!(parse_mermaid("gantt\n title A").is_err());
        assert!(parse_mermaid("erDiagram\n A ||--o{ B : has").is_err());
        assert!(parse_mermaid("flowchart TD\n A -->").is_err());
        assert!(parse_mermaid("flowchart TD\n A[unclosed --> B").is_err());
        assert!(parse_mermaid("sequenceDiagram\n A ->").is_err());
        assert!(parse_mermaid("sequenceDiagram\n nonsense line").is_err());
        assert!(parse_mermaid("pie\nnot a slice").is_err());
        assert!(parse_mermaid("pie\n\"X\" : nope").is_err());
        assert!(parse_mermaid("stateDiagram-v2\n bogus line").is_err());
    }
}
