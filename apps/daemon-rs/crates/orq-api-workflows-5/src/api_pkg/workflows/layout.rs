//! Port of packages/api/src/workflows/layout.ts
//!
//! Automated workflows: automatic layout (the editor's "Tidy up", nodes an agent adds through the MCP without a position).
//! dagre, left to right. Positions are React Flow's: a node's TOP-LEFT corner, snapped to the editor's 16 px grid.
//!
//! In this port TS's structural `LayoutNode` is a trait: a block of a definition, or anything else with a place on the canvas.
//! Both functions return what dagre throws; with the graphs built here it throws nothing.
use indexmap::IndexMap;
use orq_api_workflows_2::api_pkg::workflows::types::WorkflowNode;
use orq_api_workflows_3::api_pkg::workflows::graph::{GraphLike, NodeLike};
use orq_config_3::config_pkg::WorkflowPosition;
use serde::{Deserialize, Serialize};

pub const LAYOUT_NODE_WIDTH: f64 = 240.0;
/// Column gap: room for a branch's label ("case 2 · Feature") between a card and the next.
pub const LAYOUT_RANK_SEP: f64 = 112.0;

/// A place on the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutPoint {
    pub x: f64,
    pub y: f64,
}
impl From<&WorkflowPosition> for LayoutPoint {
    fn from(position: &WorkflowPosition) -> Self {
        Self { x: position.x, y: position.y }
    }
}
impl From<LayoutPoint> for WorkflowPosition {
    fn from(point: LayoutPoint) -> Self {
        Self { x: point.x, y: point.y, ..Self::default() }
    }
}

/// A block with a place on the canvas, as the layout and the outline read it.
pub trait LayoutNode: NodeLike {
    /// `node.position`: the top-left corner.
    fn position(&self) -> LayoutPoint;
}
impl LayoutNode for WorkflowNode {
    fn position(&self) -> LayoutPoint {
        LayoutPoint::from(&self.position)
    }
}
impl<T: LayoutNode + ?Sized> LayoutNode for &T {
    fn position(&self) -> LayoutPoint {
        (**self).position()
    }
}

/// Options of [`auto_layout`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutoLayoutOptions {
    /// Lay out only these blocks; the whole graph when absent.
    pub only_node_ids: Option<Vec<String>>,
}

/// dagre positions for the workflow's nodes, by id (notes are never moved). With `only_node_ids`, only that subgraph is laid out
/// and it keeps its top-left corner where it was ("Tidy up" on a selection).
///
/// The success path is laid out first; each failure branch then goes one column right of the rightmost block that fails into it,
/// below the blocks it would otherwise sit among.
pub fn auto_layout<G>(workflow: &G, opts: &AutoLayoutOptions) -> rt::Result<IndexMap<String, LayoutPoint>>
where
    G: GraphLike + ?Sized,
    G::Node: LayoutNode,
{
    todo!()
}

/// Positions for newly added nodes (`ids`), leaving every other node where it is. When nothing else has been placed the new nodes
/// get a full dagre layout; otherwise each goes one column right of a placed input (or left of a placed output, or below
/// everything), moved down until it overlaps no box. Nodes are placed in order, so a chain of new nodes extends to the right.
pub fn place_new_nodes<G, S>(workflow: &G, ids: impl IntoIterator<Item = S>) -> rt::Result<IndexMap<String, LayoutPoint>>
where
    G: GraphLike + ?Sized,
    G::Node: LayoutNode,
    S: AsRef<str>,
{
    todo!()
}
