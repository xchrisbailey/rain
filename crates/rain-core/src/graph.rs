//! Knowledge Graph types: vault-wide wikilink nodes and edges.

use serde::{Deserialize, Serialize};

use crate::domain::PagePath;

/// One node in the vault knowledge graph: either an existing Page or an unresolved wikilink target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    /// Stable node identifier: the Page path, or `unresolved:<normalized target>`.
    pub id: String,
    /// Vault-relative Page path for resolved nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PagePath>,
    /// Display title (Page title or raw unresolved wikilink target).
    pub title: String,
    /// Parent folder for resolved Pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Tags carried by the Page, sorted deterministically.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Number of incident graph edges.
    #[serde(default)]
    pub degree: usize,
    /// Whether this node is an unresolved wikilink target rather than an existing Page.
    #[serde(default)]
    pub unresolved: bool,
}

/// Directed wikilink edge between two graph nodes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    /// Source node identifier.
    pub source: String,
    /// Target node identifier.
    pub target: String,
    /// Whether the target resolves to an existing Page.
    #[serde(default)]
    pub resolved: bool,
}

/// Global wikilink graph for a Vault.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultGraph {
    /// Deterministically sorted graph nodes.
    #[serde(default)]
    pub nodes: Vec<GraphNode>,
    /// Deterministically sorted deduplicated graph edges.
    #[serde(default)]
    pub edges: Vec<GraphEdge>,
}
