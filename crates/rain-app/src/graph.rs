//! Deterministic pure-Rust force-directed layout engine for the Knowledge Graph view.

use std::collections::{BTreeMap, HashSet, VecDeque};

use rain_core::{GraphNode, PagePath, VaultGraph};

/// Number of deterministic force-simulation iterations.
pub const LAYOUT_ITERATIONS: usize = 60;
/// Minimum rendered node radius (isolated nodes).
pub const MIN_NODE_RADIUS: f32 = 6.0;
/// Maximum rendered node radius (highest-degree nodes).
pub const MAX_NODE_RADIUS: f32 = 14.0;
/// Normalized canvas coordinate padded into `0.08..=0.92`.
pub const MIN_NORM: f32 = 0.08;
/// Upper normalized canvas coordinate bound.
pub const MAX_NORM: f32 = 0.92;

/// One positioned graph node.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphLayoutNode {
    /// Backing graph node.
    pub node: GraphNode,
    /// Normalized horizontal coordinate in `0.08..=0.92`.
    pub x: f32,
    /// Normalized vertical coordinate in `0.08..=0.92`.
    pub y: f32,
    /// Rendered node radius in points, scaled smoothly by degree.
    pub radius: f32,
}

/// Computed graph layout: filtered nodes plus edge indices into `nodes`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphLayout {
    /// Filtered, positioned nodes.
    pub nodes: Vec<GraphLayoutNode>,
    /// Directed edges `(source_idx, target_idx, resolved)` between retained nodes.
    pub edges: Vec<(usize, usize, bool)>,
}

/// Filters and local-graph controls applied to a [`VaultGraph`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphFilter {
    /// Center Page for local BFS mode; `None` shows the global graph.
    pub local_center: Option<PagePath>,
    /// BFS hop depth around `local_center` (`1` or `2`).
    pub local_depth: u8,
    /// Optional tag filter (matches nested tags such as `work/rain` for `work`).
    pub tag: Option<String>,
    /// Optional parent folder filter (matches descendant folders).
    pub folder: Option<String>,
    /// Case-insensitive title/path/tag search query.
    pub query: String,
    /// Whether unresolved wikilink target nodes are retained.
    pub show_unresolved: bool,
}

impl Default for GraphFilter {
    fn default() -> Self {
        Self {
            local_center: None,
            local_depth: 1,
            tag: None,
            folder: None,
            query: String::new(),
            show_unresolved: true,
        }
    }
}

/// Applies `filter` and computes a deterministic Fruchterman-Reingold spring layout.
///
/// Coordinates are normalized into `0.08..=0.92` on both axes so the graph scales cleanly
/// to any canvas size. A single node is centered; zero nodes yield an empty layout; values
/// never contain `NaN` or infinity.
#[must_use]
pub fn compute_graph_layout(graph: &VaultGraph, filter: &GraphFilter) -> GraphLayout {
    if graph.nodes.is_empty() {
        return GraphLayout::default();
    }

    let mut by_id: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, node) in graph.nodes.iter().enumerate() {
        by_id.insert(node.id.as_str(), idx);
    }

    // Undirected adjacency for local neighborhood BFS.
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); graph.nodes.len()];
    for edge in &graph.edges {
        if let (Some(&source), Some(&target)) = (
            by_id.get(edge.source.as_str()),
            by_id.get(edge.target.as_str()),
        ) && source != target
        {
            adjacency[source].push(target);
            adjacency[target].push(source);
        }
    }

    let local_set: Option<HashSet<usize>> = match filter.local_center.as_ref() {
        Some(center) => {
            let Some(&center_idx) = by_id.get(center.as_str()) else {
                return GraphLayout::default();
            };
            let depth = usize::from(filter.local_depth.max(1));
            let mut visited = HashSet::new();
            let mut queue = VecDeque::new();
            visited.insert(center_idx);
            queue.push_back((center_idx, 0usize));
            while let Some((idx, dist)) = queue.pop_front() {
                if dist >= depth {
                    continue;
                }
                for &next in &adjacency[idx] {
                    if visited.insert(next) {
                        queue.push_back((next, dist + 1));
                    }
                }
            }
            Some(visited)
        }
        None => None,
    };

    let query = filter.query.trim().to_ascii_lowercase();
    let tag = filter
        .tag
        .as_deref()
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty());
    let folder = filter
        .folder
        .as_deref()
        .map(|f| f.trim().trim_matches('/').to_owned())
        .filter(|f| !f.is_empty());

    let keep_node = |idx: usize, node: &GraphNode| -> bool {
        if let Some(ref local) = local_set
            && !local.contains(&idx)
        {
            return false;
        }
        if node.unresolved && !filter.show_unresolved {
            return false;
        }
        if let Some(ref tag) = tag {
            let prefix = format!("{tag}/");
            let matches = node.tags.iter().any(|t| {
                let lower = t.to_ascii_lowercase();
                lower == *tag || lower.starts_with(&prefix)
            });
            if !matches {
                return false;
            }
        }
        if let Some(ref folder) = folder {
            let prefix = format!("{folder}/");
            let matches = node
                .folder
                .as_deref()
                .is_some_and(|f| f == folder.as_str() || f.starts_with(&prefix));
            if !matches {
                return false;
            }
        }
        if !query.is_empty() {
            let matches = node.title.to_ascii_lowercase().contains(&query)
                || node.id.to_ascii_lowercase().contains(&query)
                || node
                    .tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&query));
            if !matches {
                return false;
            }
        }
        true
    };

    let mut old_to_new: Vec<Option<usize>> = vec![None; graph.nodes.len()];
    let mut retained: Vec<&GraphNode> = Vec::new();
    for (idx, node) in graph.nodes.iter().enumerate() {
        if keep_node(idx, node) {
            old_to_new[idx] = Some(retained.len());
            retained.push(node);
        }
    }
    if retained.is_empty() {
        return GraphLayout::default();
    }

    let mut edges: Vec<(usize, usize, bool)> = Vec::new();
    for edge in &graph.edges {
        let (Some(&source_old), Some(&target_old)) = (
            by_id.get(edge.source.as_str()),
            by_id.get(edge.target.as_str()),
        ) else {
            continue;
        };
        let (Some(source), Some(target)) = (old_to_new[source_old], old_to_new[target_old]) else {
            continue;
        };
        if source == target {
            continue;
        }
        edges.push((source, target, edge.resolved));
    }

    let n = retained.len();
    let mut pos = vec![[0.0f32; 2]; n];
    if n == 1 {
        pos[0] = [0.0, 0.0];
    } else {
        // Deterministic golden-angle spiral seed keyed only by sorted node index.
        let golden_angle = 2.399_963_2_f32;
        let nf = n as f32;
        for (idx, slot) in pos.iter_mut().enumerate() {
            let fi = idx as f32;
            let angle = fi * golden_angle + 0.35;
            let radius = ((fi + 1.0) / nf).sqrt() * 0.55;
            *slot = [radius * angle.cos(), radius * angle.sin()];
        }
    }

    if n > 1 {
        let k = 0.85 / (n as f32).sqrt();
        for iteration in 0..LAYOUT_ITERATIONS {
            let mut disp = vec![[0.0f32; 2]; n];
            for i in 0..n {
                for j in (i + 1)..n {
                    let mut dx = pos[i][0] - pos[j][0];
                    let mut dy = pos[i][1] - pos[j][1];
                    let mut dist = (dx * dx + dy * dy).sqrt();
                    if dist < 1e-4 || !dist.is_finite() {
                        let angle = ((i * 31 + j * 17) % 360) as f32 * std::f32::consts::PI / 180.0;
                        dx = angle.cos();
                        dy = angle.sin();
                        dist = 1.0;
                    }
                    let unit_x = dx / dist;
                    let unit_y = dy / dist;
                    let force = k * k / dist.max(0.05);
                    disp[i][0] += unit_x * force;
                    disp[i][1] += unit_y * force;
                    disp[j][0] -= unit_x * force;
                    disp[j][1] -= unit_y * force;
                }
            }
            for &(a, b, _resolved) in &edges {
                if a == b {
                    continue;
                }
                let dx = pos[a][0] - pos[b][0];
                let dy = pos[a][1] - pos[b][1];
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < 1e-4 || !dist.is_finite() {
                    continue;
                }
                let unit_x = dx / dist;
                let unit_y = dy / dist;
                let force = dist * dist / k;
                disp[a][0] -= unit_x * force;
                disp[a][1] -= unit_y * force;
                disp[b][0] += unit_x * force;
                disp[b][1] += unit_y * force;
            }
            let gravity = 0.08f32;
            let progress = iteration as f32 / LAYOUT_ITERATIONS as f32;
            let max_step = 0.12 * (1.0 - progress) + 0.002;
            for i in 0..n {
                disp[i][0] -= pos[i][0] * gravity;
                disp[i][1] -= pos[i][1] * gravity;
                let len = (disp[i][0] * disp[i][0] + disp[i][1] * disp[i][1]).sqrt();
                if len > max_step && len > 0.0 {
                    let scale = max_step / len;
                    disp[i][0] *= scale;
                    disp[i][1] *= scale;
                }
                if disp[i][0].is_finite() && disp[i][1].is_finite() {
                    pos[i][0] += disp[i][0];
                    pos[i][1] += disp[i][1];
                }
            }
        }
    }

    let max_degree = retained.iter().map(|node| node.degree).max().unwrap_or(0) as f32;
    let radius_for = |degree: usize| -> f32 {
        if degree == 0 || max_degree <= 0.0 {
            MIN_NODE_RADIUS
        } else {
            let ratio = (degree as f32 / max_degree).clamp(0.0, 1.0).sqrt();
            (MIN_NODE_RADIUS + (MAX_NODE_RADIUS - MIN_NODE_RADIUS) * ratio)
                .clamp(MIN_NODE_RADIUS, MAX_NODE_RADIUS)
        }
    };

    let mut nodes = Vec::with_capacity(n);
    if n == 1 {
        nodes.push(GraphLayoutNode {
            node: retained[0].clone(),
            x: 0.5,
            y: 0.5,
            radius: radius_for(retained[0].degree),
        });
    } else {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in &pos {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let span_x = max_x - min_x;
        let span_y = max_y - min_y;
        for (idx, node) in retained.iter().enumerate() {
            let x = if span_x > 1e-5 {
                MIN_NORM + (MAX_NORM - MIN_NORM) * ((pos[idx][0] - min_x) / span_x)
            } else {
                0.5
            };
            let y = if span_y > 1e-5 {
                MIN_NORM + (MAX_NORM - MIN_NORM) * ((pos[idx][1] - min_y) / span_y)
            } else {
                0.5
            };
            nodes.push(GraphLayoutNode {
                node: (*node).clone(),
                x: x.clamp(MIN_NORM, MAX_NORM),
                y: y.clamp(MIN_NORM, MAX_NORM),
                radius: radius_for(node.degree),
            });
        }
    }

    GraphLayout { nodes, edges }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rain_core::GraphEdge;

    fn page_node(id: &str, folder: Option<&str>, tags: &[&str], degree: usize) -> GraphNode {
        GraphNode {
            id: id.to_owned(),
            path: PagePath::new(id).ok(),
            title: id.trim_end_matches(".md").to_owned(),
            folder: folder.map(str::to_owned),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            degree,
            unresolved: false,
        }
    }

    fn edge(source: &str, target: &str, resolved: bool) -> GraphEdge {
        GraphEdge {
            source: source.to_owned(),
            target: target.to_owned(),
            resolved,
        }
    }

    fn sample_graph() -> VaultGraph {
        VaultGraph {
            nodes: vec![
                page_node("A.md", None, &["alpha"], 2),
                page_node("Work/B.md", Some("Work"), &["beta"], 2),
                page_node("Work/Sub/C.md", Some("Work/Sub"), &["beta/deep"], 2),
                page_node("D.md", None, &[], 1),
                GraphNode {
                    id: "unresolved:ghost".to_owned(),
                    path: None,
                    title: "Ghost".to_owned(),
                    folder: None,
                    tags: Vec::new(),
                    degree: 1,
                    unresolved: true,
                },
            ],
            edges: vec![
                edge("A.md", "Work/B.md", true),
                edge("Work/B.md", "Work/Sub/C.md", true),
                edge("Work/Sub/C.md", "D.md", true),
                edge("A.md", "unresolved:ghost", false),
            ],
        }
    }

    #[test]
    fn layout_is_deterministic_and_finite_for_sizes() {
        let empty = VaultGraph::default();
        assert!(
            compute_graph_layout(&empty, &GraphFilter::default())
                .nodes
                .is_empty()
        );

        for count in [1usize, 2, 20] {
            let mut nodes = Vec::new();
            let mut edges = Vec::new();
            for idx in 0..count {
                nodes.push(page_node(
                    &format!("P{idx}.md"),
                    None,
                    &[],
                    if idx == 0 { 2 } else { 1 },
                ));
                if idx > 0 {
                    edges.push(edge("P0.md", &format!("P{idx}.md"), true));
                }
            }
            nodes[0].degree = edges.len();
            let graph = VaultGraph { nodes, edges };
            let first = compute_graph_layout(&graph, &GraphFilter::default());
            let second = compute_graph_layout(&graph, &GraphFilter::default());
            assert_eq!(first, second);
            assert_eq!(first.nodes.len(), count);
            for node in &first.nodes {
                assert!(node.x.is_finite() && node.y.is_finite());
                assert!(node.x >= MIN_NORM && node.x <= MAX_NORM, "x={}", node.x);
                assert!(node.y >= MIN_NORM && node.y <= MAX_NORM, "y={}", node.y);
                assert!(node.radius >= MIN_NODE_RADIUS && node.radius <= MAX_NODE_RADIUS);
            }
            if count == 1 {
                assert_eq!((first.nodes[0].x, first.nodes[0].y), (0.5, 0.5));
            }
        }
    }

    #[test]
    fn local_graph_bfs_narrows_by_hop_depth() {
        let graph = sample_graph();
        let center = PagePath::new("A.md").unwrap();
        let filter_1 = GraphFilter {
            local_center: Some(center.clone()),
            local_depth: 1,
            ..GraphFilter::default()
        };
        let one = compute_graph_layout(&graph, &filter_1);
        let ids: HashSet<&str> = one.nodes.iter().map(|n| n.node.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains("A.md"));
        assert!(ids.contains("Work/B.md"));
        assert!(ids.contains("unresolved:ghost"));
        assert!(!ids.contains("Work/Sub/C.md"));
        assert!(!ids.contains("D.md"));

        let filter_2 = GraphFilter {
            local_center: Some(center),
            local_depth: 2,
            show_unresolved: false,
            ..GraphFilter::default()
        };
        let two = compute_graph_layout(&graph, &filter_2);
        let ids: HashSet<&str> = two.nodes.iter().map(|n| n.node.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains("A.md"));
        assert!(ids.contains("Work/B.md"));
        assert!(ids.contains("Work/Sub/C.md"));
        assert!(!ids.contains("D.md"));
        assert!(!ids.contains("unresolved:ghost"));
    }

    #[test]
    fn filters_by_tag_folder_query_and_unresolved() {
        let graph = sample_graph();

        let tag = compute_graph_layout(
            &graph,
            &GraphFilter {
                tag: Some("beta".to_owned()),
                ..GraphFilter::default()
            },
        );
        let ids: Vec<&str> = tag.nodes.iter().map(|n| n.node.id.as_str()).collect();
        assert_eq!(ids, vec!["Work/B.md", "Work/Sub/C.md"]);

        let folder = compute_graph_layout(
            &graph,
            &GraphFilter {
                folder: Some("Work".to_owned()),
                ..GraphFilter::default()
            },
        );
        let ids: Vec<&str> = folder.nodes.iter().map(|n| n.node.id.as_str()).collect();
        assert_eq!(ids, vec!["Work/B.md", "Work/Sub/C.md"]);

        let query = compute_graph_layout(
            &graph,
            &GraphFilter {
                query: "ghost".to_owned(),
                ..GraphFilter::default()
            },
        );
        assert_eq!(query.nodes.len(), 1);
        assert!(query.nodes[0].node.unresolved);

        let resolved_only = compute_graph_layout(
            &graph,
            &GraphFilter {
                show_unresolved: false,
                ..GraphFilter::default()
            },
        );
        assert!(!resolved_only.nodes.iter().any(|n| n.node.unresolved));
        assert!(resolved_only.edges.iter().all(|(_, _, resolved)| *resolved));
    }

    #[test]
    fn radius_scales_with_degree() {
        let graph = sample_graph();
        let layout = compute_graph_layout(&graph, &GraphFilter::default());
        let a = layout.nodes.iter().find(|n| n.node.id == "A.md").unwrap();
        let d = layout.nodes.iter().find(|n| n.node.id == "D.md").unwrap();
        assert!(a.radius > d.radius);
        assert_eq!(a.radius, MAX_NODE_RADIUS);
    }
}
