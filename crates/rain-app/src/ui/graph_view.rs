//! Interactive Knowledge Graph view: global and local wikilink graph.

use std::collections::HashSet;

use rain_core::{GraphNode, VaultGraph};
use rune::{
    Color, El, LineCap, ScrollSpec, Shape, TextEdit, TextStyle, Tx, canvas_with, col, el, icon,
    row, text, text_input,
};

use crate::app::{RainApp, WindowChrome};
use crate::graph::{GraphFilter, GraphLayout, compute_graph_layout};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;

/// Interactive state for the Knowledge Graph view.
#[derive(Clone, Debug)]
pub struct GraphViewState {
    pub graph: VaultGraph,
    pub layout: GraphLayout,
    pub filter: GraphFilter,
    pub search_edit: TextEdit,
    pub selected_node: Option<String>,
    pub hovered_node: Option<String>,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub loading: bool,
}

impl Default for GraphViewState {
    fn default() -> Self {
        let filter = GraphFilter::default();
        let graph = VaultGraph::default();
        let layout = compute_graph_layout(&graph, &filter);
        Self {
            graph,
            layout,
            filter,
            search_edit: TextEdit::new(""),
            selected_node: None,
            hovered_node: None,
            zoom: 1.0,
            pan: [0.0, 0.0],
            loading: false,
        }
    }
}

/// Minimum and maximum zoom factors for the graph canvas.
pub const GRAPH_MIN_ZOOM: f32 = 0.5;
/// Maximum zoom factor for the graph canvas.
pub const GRAPH_MAX_ZOOM: f32 = 2.5;

fn pill_button(
    palette: &ThemePalette,
    key: impl Into<String>,
    label: impl Into<String>,
    active: bool,
    on_press: impl Fn(&mut RainApp, &mut Tx) + 'static,
) -> El {
    let style = palette.ui_font(11.5, 540.0);
    let key = key.into();
    let label = label.into();
    palette
        .style_control(
            el().key(key)
                .role("button")
                .label(label.clone())
                .px(8.5)
                .py(4.0)
                .fill(if active {
                    palette.surface_active
                } else {
                    palette.well
                })
                .border(
                    1.0,
                    if active {
                        palette.accent
                    } else {
                        palette.border
                    },
                )
                .hover(palette.surface_hover),
        )
        .on_press(on_press)
        .child(
            text(label)
                .font(style)
                .color(if active { palette.fg } else { palette.fg_muted }),
        )
}

fn node_label(node: &GraphNode) -> String {
    if node.unresolved {
        format!("{} (unresolved)", node.title)
    } else {
        node.title.clone()
    }
}

/// Renders the Knowledge Graph view beneath a unified draggable top bar.
pub fn view(state: &RainApp, palette: &ThemePalette, chrome: WindowChrome) -> El {
    let title_style = palette.ui_font(13.5, 600.0);
    let body_style = palette.ui_font(12.5, 450.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let muted_style = palette.ui_font(11.0, 450.0);
    let section_style = palette.ui_font(10.5, 620.0).tracking(0.7);
    let g = &state.graph;
    let layout = &g.layout;
    let active_id = g.hovered_node.as_deref().or(g.selected_node.as_deref());
    let active_idx =
        active_id.and_then(|id| layout.nodes.iter().position(|node| node.node.id == id));

    let leading_pad = if !state.sidebar_open && chrome.leading_inset > 0.0 {
        chrome.leading_inset + 16.0
    } else {
        16.0
    };
    let mut top_left = row().grow(1.0).min_w(0.0).gap(10.0).center_y();
    if !state.sidebar_open {
        top_left = top_left.child(
            palette
                .style_control(
                    el().key("topbar-sidebar-btn")
                        .role("button")
                        .label("Show Sidebar")
                        .px(8.0)
                        .py(3.0)
                        .fill(palette.surface)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.set_sidebar_open(true);
                })
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(icon(&icons::PANEL_LEFT, 13.0).color(palette.fg_muted))
                        .child(text("Sidebar").font(small_style).color(palette.fg_muted)),
                ),
        );
    }
    top_left = top_left
        .child(crate::ui::nav_history_buttons(state, palette))
        .child(
            row()
                .key("graph-title-row")
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    el().min_w(0.0).clip_x().child(
                        text("Knowledge Graph")
                            .font(title_style)
                            .color(palette.fg)
                            .truncate(),
                    ),
                )
                .child(
                    row()
                        .key("graph-stats")
                        .role("status")
                        .label(format!(
                            "{} nodes, {} edges",
                            layout.nodes.len(),
                            layout.edges.len()
                        ))
                        .px(7.0)
                        .py(2.0)
                        .radius(palette.badge_radius)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .child(
                            text(format!(
                                "{} nodes · {} edges",
                                layout.nodes.len(),
                                layout.edges.len()
                            ))
                            .font(muted_style)
                            .color(palette.fg_muted),
                        ),
                ),
        );

    let zoom_label = format!("{:.0}%", (g.zoom * 100.0).round());
    let top_right = row()
        .key("graph-zoom-controls")
        .gap(4.0)
        .center_y()
        .child(pill_button(
            palette,
            "graph-zoom-out",
            "−",
            false,
            |app, _tx| app.zoom_graph_by(-0.25),
        ))
        .child(
            palette
                .style_control(
                    el().key("graph-zoom-reset")
                        .role("button")
                        .label("Reset zoom")
                        .px(8.0)
                        .py(4.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .hover(palette.surface_hover),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.reset_graph_zoom();
                })
                .child(
                    text(zoom_label)
                        .key("graph-zoom-label")
                        .font(muted_style)
                        .color(palette.fg_muted),
                ),
        )
        .child(pill_button(
            palette,
            "graph-zoom-in",
            "+",
            false,
            |app, _tx| app.zoom_graph_by(0.25),
        ));

    let topbar = row()
        .key("graph-topbar")
        .w_full()
        .h(chrome.bar_height)
        .pt(chrome.content_top_pad)
        .pl(leading_pad)
        .pr(16.0)
        .gap(10.0)
        .justify_between()
        .center_y()
        .window_drag()
        .child(top_left)
        .child(top_right);

    let local_active = g.filter.local_center.is_some();
    let mut filter_bar = row()
        .key("graph-filter-bar")
        .w_full()
        .px(16.0)
        .py(7.0)
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .child(pill_button(
            palette,
            "graph-mode-global",
            "Global",
            !local_active,
            |app, _tx| app.set_graph_global(),
        ))
        .child(pill_button(
            palette,
            "graph-mode-local",
            "Local",
            local_active,
            |app, _tx| app.set_graph_local(),
        ));
    if local_active {
        filter_bar = filter_bar
            .child(
                el().key("graph-mode-divider")
                    .w(1.0)
                    .h(18.0)
                    .fill(palette.border),
            )
            .child(pill_button(
                palette,
                "graph-depth-1",
                "1-hop",
                g.filter.local_depth <= 1,
                |app, _tx| app.set_graph_local_depth(1),
            ))
            .child(pill_button(
                palette,
                "graph-depth-2",
                "2-hop",
                g.filter.local_depth >= 2,
                |app, _tx| app.set_graph_local_depth(2),
            ));
    }
    let search_input = palette
        .style_well(
            text_input(&g.search_edit, body_style)
                .key("graph-search-input")
                .label("Filter graph nodes")
                .w(190.0)
                .px(9.0)
                .py(5.5),
        )
        .color(palette.fg)
        .placeholder("Filter nodes...", palette.fg_subtle)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut RainApp| &mut app.graph.search_edit);
    let tag_label = match g.filter.tag.as_deref() {
        Some(tag) => format!("#{tag}"),
        None => "Tag: All".to_owned(),
    };
    let folder_label = match g.filter.folder.as_deref() {
        Some(folder) => format!("Folder: {folder}"),
        None => "Folder: All".to_owned(),
    };
    filter_bar = filter_bar
        .child(search_input)
        .child(pill_button(
            palette,
            "graph-filter-tag",
            tag_label,
            g.filter.tag.is_some(),
            |app, _tx| app.cycle_graph_tag_filter(),
        ))
        .child(pill_button(
            palette,
            "graph-filter-folder",
            folder_label,
            g.filter.folder.is_some(),
            |app, _tx| app.cycle_graph_folder_filter(),
        ))
        .child(pill_button(
            palette,
            "graph-toggle-unresolved",
            "Unresolved",
            g.filter.show_unresolved,
            |app, _tx| app.toggle_graph_unresolved(),
        ));
    if g.loading {
        filter_bar = filter_bar.child(
            text("Loading...")
                .key("graph-loading")
                .font(muted_style)
                .color(palette.fg_subtle),
        );
    }

    // Precompute canvas draw data so the closure is `'static`.
    let mut neighbor_indices: HashSet<usize> = HashSet::new();
    if let Some(active) = active_idx {
        neighbor_indices.insert(active);
        for &(source, target, _resolved) in &layout.edges {
            if source == active {
                neighbor_indices.insert(target);
            }
            if target == active {
                neighbor_indices.insert(source);
            }
        }
    }
    let mut draw_edges: Vec<(usize, usize, f32, Color)> = Vec::with_capacity(layout.edges.len());
    for &(source, target, resolved) in &layout.edges {
        let highlighted = active_idx.is_some_and(|active| source == active || target == active);
        let (width, color) = if active_idx.is_some() {
            if highlighted {
                (2.0, palette.accent)
            } else {
                (1.0, palette.border)
            }
        } else if resolved {
            (1.2, palette.border_strong)
        } else {
            (1.0, palette.warning.alpha(0.55))
        };
        draw_edges.push((source, target, width, color));
    }
    let mut draw_nodes: Vec<(f32, f32, f32, Color, Option<Color>)> =
        Vec::with_capacity(layout.nodes.len());
    for (idx, node) in layout.nodes.iter().enumerate() {
        let selected = g.selected_node.as_deref() == Some(node.node.id.as_str());
        let hovered = g.hovered_node.as_deref() == Some(node.node.id.as_str());
        let dimmed = active_idx.is_some() && !neighbor_indices.contains(&idx);
        let base = if node.node.unresolved {
            palette.warning
        } else {
            palette.accent
        };
        let fill = if dimmed {
            base.alpha(0.28)
        } else if selected {
            palette.accent
        } else {
            base
        };
        let ring = if selected {
            Some(palette.fg)
        } else if hovered {
            Some(palette.accent)
        } else {
            None
        };
        draw_nodes.push((node.x, node.y, node.radius, fill, ring));
    }
    let zoom = g.zoom;
    let pan = g.pan;
    let canvas = canvas_with(move |[width, height], _scale| {
        let mut shape = Shape::new();
        let map = |x: f32, y: f32| -> [f32; 2] {
            let base_x = x * width;
            let base_y = y * height;
            let cx = width * 0.5 + pan[0];
            let cy = height * 0.5 + pan[1];
            [
                cx + (base_x - width * 0.5) * zoom,
                cy + (base_y - height * 0.5) * zoom,
            ]
        };
        for &(source, target, line_width, color) in &draw_edges {
            let (Some(a), Some(b)) = (draw_nodes.get(source), draw_nodes.get(target)) else {
                continue;
            };
            let p0 = map(a.0, a.1);
            let p1 = map(b.0, b.1);
            shape = shape.line(p0, p1, line_width, LineCap::Round, color);
        }
        let radius_scale = zoom.clamp(0.6, 1.6);
        for &(x, y, radius, fill, ring) in &draw_nodes {
            let p = map(x, y);
            let r = (radius * radius_scale).max(3.0);
            if let Some(ring_color) = ring {
                let outer = r + 2.5;
                shape = shape.rounded_rect(
                    [p[0] - outer, p[1] - outer, outer * 2.0, outer * 2.0],
                    outer,
                    ring_color,
                );
            }
            shape = shape.rounded_rect([p[0] - r, p[1] - r, r * 2.0, r * 2.0], r, fill);
        }
        shape
    })
    .key("graph-canvas")
    .w_full()
    .h_full()
    .min_w(0.0)
    .min_h(0.0);

    let stage = col()
        .key("graph-stage")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .px(12.0)
        .py(12.0)
        .child(
            el().key("graph-canvas-frame")
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .radius(palette.card_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(canvas),
        );

    // Inspector + node list sidebar.
    let mut scroll = col()
        .key("graph-inspector-scroll")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec::default());

    let selected = g.selected_node.as_deref().and_then(|id| {
        layout
            .nodes
            .iter()
            .enumerate()
            .find(|(_, node)| node.node.id == id)
    });
    if let Some((selected_idx, selected_node)) = selected {
        let node = &selected_node.node;
        let mut card = col()
            .key("graph-selected-card")
            .w_full()
            .gap(6.0)
            .px(10.0)
            .py(10.0)
            .radius(palette.card_radius)
            .fill(palette.surface)
            .border(1.0, palette.border)
            .child(
                text(node_label(node))
                    .key("graph-selected-title")
                    .font(palette.ui_font(13.0, 620.0))
                    .color(palette.fg)
                    .truncate(),
            )
            .child(
                text(format!(
                    "{} · {} degree",
                    node.folder.as_deref().unwrap_or("Vault root"),
                    node.degree
                ))
                .key("graph-selected-folder")
                .font(muted_style)
                .color(palette.fg_muted)
                .truncate(),
            );
        if node.unresolved {
            card = card.child(
                text("Unresolved wikilink target")
                    .key("graph-selected-unresolved")
                    .font(muted_style)
                    .color(palette.warning)
                    .truncate(),
            );
        }
        if !node.tags.is_empty() {
            let mut tags_row = row()
                .key("graph-selected-tags")
                .w_full()
                .flex_wrap()
                .gap(4.0);
            for tag in &node.tags {
                tags_row = tags_row.child(
                    text(format!("#{tag}"))
                        .key(format!("graph-selected-tag-{tag}"))
                        .px(5.0)
                        .py(1.5)
                        .radius(4.0)
                        .fill(palette.accent_soft)
                        .font(TextStyle::new(10.5, 520.0).family(rune::Family::Sans))
                        .color(palette.accent),
                );
            }
            card = card.child(tags_row);
        }

        let mut neighbors: Vec<(usize, &'static str, String, String)> = Vec::new();
        for (edge_idx, &(source, target, _resolved)) in layout.edges.iter().enumerate() {
            if source == selected_idx
                && let Some(other) = layout.nodes.get(target)
            {
                neighbors.push((
                    edge_idx * 2,
                    "→",
                    other.node.id.clone(),
                    other.node.title.clone(),
                ));
            }
            if target == selected_idx
                && let Some(other) = layout.nodes.get(source)
            {
                neighbors.push((
                    edge_idx * 2 + 1,
                    "←",
                    other.node.id.clone(),
                    other.node.title.clone(),
                ));
            }
        }
        if neighbors.is_empty() {
            card = card.child(
                text("No links")
                    .key("graph-selected-no-links")
                    .font(muted_style)
                    .color(palette.fg_subtle),
            );
        } else {
            let mut links = col().key("graph-selected-links").w_full().gap(2.0);
            for (slot, arrow, other_id, other_title) in neighbors.into_iter().take(40) {
                links = links.child(
                    palette
                        .style_control(
                            el().key(format!("graph-neighbor-{selected_idx}-{slot}"))
                                .role("button")
                                .label(format!("Select {other_title}"))
                                .w_full()
                                .min_w(0.0)
                                .px(6.0)
                                .py(3.0)
                                .fill(Color::TRANSPARENT)
                                .border(1.0, Color::TRANSPARENT)
                                .hover(palette.surface_hover),
                        )
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.select_graph_node(other_id.clone());
                        })
                        .child(
                            text(format!("{arrow} {other_title}"))
                                .font(muted_style)
                                .color(palette.fg_muted)
                                .truncate(),
                        ),
                );
            }
            card = card.child(links);
        }

        card = card.child(
            palette
                .style_cta(
                    el().key("graph-open-selected")
                        .role("button")
                        .label("Open Page")
                        .w_full()
                        .px(10.0)
                        .py(6.0)
                        .justify_center()
                        .center_y(),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.open_selected_graph_node();
                })
                .child(text("Open Page").font(small_style).color(palette.cta_fg)),
        );
        scroll = scroll.child(card);
    } else {
        scroll = scroll.child(
            col()
                .key("graph-selected-hint")
                .w_full()
                .gap(4.0)
                .px(10.0)
                .py(10.0)
                .radius(palette.card_radius)
                .fill(palette.well)
                .border(1.0, palette.border)
                .child(
                    text("Select a node")
                        .w_full()
                        .font(palette.ui_font(12.5, 600.0))
                        .color(palette.fg)
                        .truncate(),
                )
                .child(
                    text("Pick a node below to inspect its links.")
                        .w_full()
                        .font(muted_style)
                        .color(palette.fg_muted)
                        .truncate(),
                ),
        );
    }

    let mut node_list = col().key("graph-node-list").w_full().gap(3.0);
    node_list = node_list.child(
        row()
            .key("graph-node-list-header")
            .w_full()
            .justify_between()
            .center_y()
            .child(text("NODES").font(section_style).color(palette.fg_subtle))
            .child(
                text(layout.nodes.len().to_string())
                    .key("graph-node-list-count")
                    .font(muted_style)
                    .color(palette.fg_subtle),
            ),
    );
    if layout.nodes.is_empty() {
        node_list = node_list.child(
            text("No nodes match these filters.")
                .key("graph-list-empty")
                .font(muted_style)
                .color(palette.fg_subtle),
        );
    } else {
        for (idx, layout_node) in layout.nodes.iter().enumerate() {
            let node = &layout_node.node;
            let selected = g.selected_node.as_deref() == Some(node.id.as_str());
            let node_id = node.id.clone();
            let hover_id = node.id.clone();
            let dot_color = if node.unresolved {
                palette.warning
            } else {
                palette.accent
            };
            node_list = node_list.child(
                palette
                    .style_control(
                        el().key(format!("graph-node-{idx}"))
                            .role("button")
                            .label(format!("Select {}", node_label(node)))
                            .w_full()
                            .min_w(0.0)
                            .px(7.0)
                            .py(4.5)
                            .fill(if selected {
                                palette.surface_active
                            } else {
                                Color::TRANSPARENT
                            })
                            .border(
                                1.0,
                                if selected {
                                    palette.accent
                                } else {
                                    Color::TRANSPARENT
                                },
                            )
                            .hover(palette.surface_hover),
                    )
                    .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                        app.select_graph_node(node_id.clone());
                    })
                    .on_hover_change(move |app: &mut RainApp, inside, _tx: &mut Tx| {
                        if inside {
                            app.graph.hovered_node = Some(hover_id.clone());
                        } else if app.graph.hovered_node.as_deref() == Some(hover_id.as_str()) {
                            app.graph.hovered_node = None;
                        }
                    })
                    .child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .gap(6.0)
                            .center_y()
                            .justify_between()
                            .child(
                                row()
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .gap(6.0)
                                    .center_y()
                                    .child(el().w(7.0).h(7.0).radius(3.5).fill(dot_color))
                                    .child(
                                        el().grow(1.0).min_w(0.0).clip_x().child(
                                            text(node_label(node))
                                                .font(body_style)
                                                .color(if selected {
                                                    palette.fg
                                                } else {
                                                    palette.fg_muted
                                                })
                                                .truncate(),
                                        ),
                                    ),
                            )
                            .child(
                                text(node.degree.to_string())
                                    .font(muted_style)
                                    .color(palette.fg_subtle),
                            ),
                    ),
            );
        }
    }
    scroll = scroll.child(node_list);

    let inspector = col()
        .key("graph-inspector")
        .w(232.0)
        .min_w(232.0)
        .h_full()
        .min_h(0.0)
        .px(10.0)
        .py(10.0)
        .child(scroll);

    let body = row()
        .key("graph-body")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .gap(8.0)
        .pr(10.0)
        .child(stage)
        .child(inspector);

    col()
        .key("graph-view")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(topbar)
        .child(
            el().key("graph-toolbar-divider")
                .w_full()
                .h(1.0)
                .fill(palette.border),
        )
        .child(filter_bar)
        .child(
            el().key("graph-filter-divider")
                .w_full()
                .h(1.0)
                .fill(palette.border),
        )
        .child(body)
}
