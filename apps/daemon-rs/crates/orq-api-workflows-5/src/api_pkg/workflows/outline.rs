//! Port of packages/api/src/workflows/outline.ts
//!
//! Automated workflows: the phone's Steps view (spec §7.4), the workflow as a vertical outline.
//!
//! A depth-first walk from each trigger (in definition order) following its outputs in handle order (success, error; true, false,
//! error; case:0 …, default, error), ties by the targets' position on the canvas. A straight line stays flat; a block with several
//! outputs, or one whose only output is not `success`, indents its children one level under the handle's label.
//!
//! A block several edges lead to (a join) appears ONCE, after every branch that leads to it, at the level of the block the branches
//! split from; each edge leading to it is a `join-ref` item where the edge is ("→ continues at Merge"). Blocks no trigger reaches
//! come last, flat, marked `unreachable`. Sticky notes are not steps.
use orq_api_workflows_3::api_pkg::workflows::graph::GraphLike;
use serde::{Deserialize, Serialize};

use super::layout::LayoutNode;

rt::string_enum! {
    /// What an outline row is.
    pub enum OutlineItemKind {
        Node = "node",
        JoinRef = "join-ref",
    }
}

/// One row of the outline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineItem {
    /// Unique within the outline (a block can have several `join-ref` items).
    pub key: String,
    /// The block this row shows (for a `join-ref`, the block it points to).
    pub node_id: String,
    pub depth: usize,
    pub kind: OutlineItemKind,
    /// The output of `parent_id` this row hangs from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// `join-ref` only: the block the edge continues at (= `node_id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joins_node_id: Option<String>,
    /// A join's own row: every block with an edge into it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join_of: Option<Vec<String>>,
    /// No trigger reaches this block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreachable: Option<bool>,
}

/// The workflow's blocks as outline rows, top to bottom.
pub fn build_step_outline<G>(workflow: &G) -> Vec<OutlineItem>
where
    G: GraphLike + ?Sized,
    G::Node: LayoutNode,
{
    todo!()
}
