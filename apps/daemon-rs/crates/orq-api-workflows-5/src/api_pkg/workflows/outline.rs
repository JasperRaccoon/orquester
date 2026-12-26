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
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use indexmap::IndexSet;
use orq_api_workflows_2::api_pkg::workflows::types::{WorkflowNodeType, is_trigger_type};
use orq_api_workflows_3::api_pkg::workflows::graph::{
    EdgeLike, GraphLike, GraphView, NodeLike, is_loop_edge, output_handles, reachable_from_triggers,
};
use rt::sort;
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

/// The walk's state.
struct Walk<'a, E> {
    /// Children in handle order, then by the target's place on the canvas.
    children: HashMap<&'a str, Vec<&'a E>>,
    /// Edges from reachable blocks.
    incoming: HashMap<&'a str, Vec<&'a E>>,
    remaining: HashMap<&'a str, i64>,
    descendants: HashMap<&'a str, HashSet<&'a str>>,
    items: Vec<OutlineItem>,
    emitted: HashSet<&'a str>,
    ready_joins: Vec<&'a str>,
    keys: HashMap<String, usize>,
}
impl<'a, E: EdgeLike> Walk<'a, E> {
    /// A block with two or more edges from reachable blocks.
    fn is_join(&self, id: &str) -> bool {
        self.incoming.get(id).map_or(0, Vec::len) >= 2
    }

    fn key(&mut self, base: String) -> String {
        let count = self.keys.entry(base.clone()).or_default();
        *count += 1;
        match *count - 1 {
            0 => base,
            count => format!("{base}#{count}"),
        }
    }

    fn descendants(&mut self, id: &'a str) -> &HashSet<&'a str> {
        let children = &self.children;
        self.descendants.entry(id).or_insert_with(|| {
            let targets = |id: &str| children.get(id).into_iter().flatten().copied().map(E::target);
            let mut set = HashSet::new();
            let mut stack: Vec<&'a str> = targets(id).collect();
            while let Some(next) = stack.pop() {
                if set.insert(next) {
                    stack.extend(targets(next));
                }
            }
            set
        })
    }

    fn flush_joins(&mut self, frame_id: Option<&'a str>, depth: usize) {
        let mut found = true;
        while found {
            found = false;
            for index in 0..self.ready_joins.len() {
                let Some(&join_id) = self.ready_joins.get(index) else { break };
                let parents: IndexSet<&'a str> = self.incoming.get(join_id).into_iter().flatten().copied().map(E::source).collect();
                let covered = frame_id.is_none_or(|frame_id| {
                    let below = self.descendants(frame_id);
                    parents.iter().all(|&parent| parent == frame_id || below.contains(parent))
                });
                if !covered {
                    continue;
                }
                self.ready_joins.remove(index);
                if !self.emitted.contains(join_id) {
                    self.visit(join_id, depth, None, Some(parents.into_iter().map(str::to_owned).collect()));
                }
                found = true;
                break;
            }
        }
    }

    /// `from`: the edge this block hangs from.
    fn visit(&mut self, id: &'a str, depth: usize, from: Option<&'a E>, join_of: Option<Vec<String>>) {
        self.emitted.insert(id);
        let key = self.key(format!("node:{id}"));
        self.items.push(OutlineItem {
            key,
            node_id: id.to_owned(),
            depth,
            kind: OutlineItemKind::Node,
            via_handle: from.map(|edge| edge.source_handle().to_owned()),
            parent_id: from.map(|edge| edge.source().to_owned()),
            joins_node_id: None,
            join_of,
            unreachable: None,
        });
        let outs = self.children.get(id).cloned().unwrap_or_default();
        let branching = outs.len() > 1 || outs.first().is_some_and(|edge| edge.source_handle() != "success");
        let child_depth = if branching { depth + 1 } else { depth };
        for edge in outs {
            let target = edge.target();
            *self.remaining.entry(target).or_insert(1) -= 1;
            if self.emitted.contains(target) || self.is_join(target) {
                let key = self.key(format!("join:{id}:{}:{target}", edge.source_handle()));
                self.items.push(OutlineItem {
                    key,
                    node_id: target.to_owned(),
                    depth: child_depth,
                    kind: OutlineItemKind::JoinRef,
                    via_handle: Some(edge.source_handle().to_owned()),
                    parent_id: Some(id.to_owned()),
                    joins_node_id: Some(target.to_owned()),
                    join_of: None,
                    unreachable: None,
                });
                let arrived = self.remaining.get(target).is_none_or(|&left| left <= 0);
                if !self.emitted.contains(target) && arrived && !self.ready_joins.contains(&target) {
                    self.ready_joins.push(target);
                }
                continue;
            }
            self.visit(target, child_depth, Some(edge), None);
        }
        self.flush_joins(Some(id), depth);
    }
}

/// The workflow's blocks as outline rows, top to bottom.
pub fn build_step_outline<G>(workflow: &G) -> Vec<OutlineItem>
where
    G: GraphLike + ?Sized,
    G::Node: LayoutNode,
{
    let nodes: Vec<&G::Node> = workflow.nodes().iter().filter(|node| node.node_type() != WorkflowNodeType::Note).collect();
    let by_id: HashMap<&str, &G::Node> = nodes.iter().map(|&node| (node.id(), node)).collect();
    // The outline follows forward edges only: a loop edge back to an earlier block (spec 2026-11-10 §7.1) is neither a child nor
    // a join of its target.
    let edges: Vec<&G::Edge> = workflow
        .edges()
        .iter()
        .filter(|edge| {
            !is_loop_edge(*edge)
                && by_id.contains_key(edge.source())
                && by_id.contains_key(edge.target())
                && edge.source() != edge.target()
        })
        .collect();
    let reachable = reachable_from_triggers(&GraphView::new(&nodes, &edges));

    let mut children: HashMap<&str, Vec<&G::Edge>> = HashMap::new();
    for &node in &nodes {
        let handles = output_handles(node);
        let rank = |edge: &G::Edge| handles.iter().position(|handle| handle == edge.source_handle()).unwrap_or(handles.len());
        let place = |edge: &G::Edge| by_id.get(edge.target()).map(|target| target.position()).unwrap_or_default();
        let compare = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(Ordering::Equal);
        let mut outs: Vec<&G::Edge> = edges.iter().copied().filter(|edge| edge.source() == node.id()).collect();
        sort::sort_by(&mut outs, |a, b| {
            let (from, to) = (place(a), place(b));
            rank(a).cmp(&rank(b)).then_with(|| compare(from.y, to.y)).then_with(|| compare(from.x, to.x))
        });
        children.insert(node.id(), outs);
    }

    let mut incoming: HashMap<&str, Vec<&G::Edge>> = HashMap::new();
    for &edge in &edges {
        if reachable.contains(edge.source()) {
            incoming.entry(edge.target()).or_default().push(edge);
        }
    }
    let mut walk = Walk {
        remaining: incoming.iter().map(|(&id, list)| (id, list.len() as i64)).collect(),
        children,
        incoming,
        descendants: HashMap::new(),
        items: Vec::new(),
        emitted: HashSet::new(),
        ready_joins: Vec::new(),
        keys: HashMap::new(),
    };
    for trigger in nodes.iter().filter(|node| is_trigger_type(node.node_type())) {
        if !walk.emitted.contains(trigger.id()) {
            walk.visit(trigger.id(), 0, None, None);
        }
        walk.flush_joins(None, 0);
    }
    // Whatever a trigger reaches but the walk could not place (a cycle keeps a join waiting).
    for node in &nodes {
        if !reachable.contains(node.id()) || walk.emitted.contains(node.id()) {
            continue;
        }
        walk.visit(node.id(), 0, None, None);
        walk.flush_joins(None, 0);
    }
    for node in &nodes {
        if walk.emitted.contains(node.id()) {
            continue;
        }
        let key = walk.key(format!("node:{}", node.id()));
        walk.items.push(OutlineItem {
            key,
            node_id: node.id().to_owned(),
            depth: 0,
            kind: OutlineItemKind::Node,
            via_handle: None,
            parent_id: None,
            joins_node_id: None,
            join_of: None,
            unreachable: Some(true),
        });
    }
    walk.items
}

#[cfg(test)]
#[path = "outline_test.rs"]
mod outline_test;
