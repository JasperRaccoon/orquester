//! Port of dagre/lib/rank/feasible-tree.ts.
use super::util::slack;
use crate::graphlib::{self, Edge, GraphOptions};
use crate::js::{Name, num};
use crate::types::{Graph, Shared, node};
use rt_core::{Error, Result};

#[derive(Debug, Default)]
pub struct TreeNode {
    pub low: usize,
    pub lim: usize,
    pub parent: Option<Name>,
}
/// An undirected tree; an edge's label is its cut value.
pub type Tree = graphlib::Graph<(), Shared<TreeNode>, Shared<Option<f64>>>;

/// Shifts the ranks until a spanning tree of tight edges (no slack) exists; returns that tree.
pub fn feasible_tree(graph: &Graph) -> Result<Tree> {
    let mut tree = Tree::new(GraphOptions { directed: false, ..Default::default() });
    let nodes = graph.nodes();
    let start = nodes.first().ok_or_else(|| Error::new("Graph must have at least one node"))?;
    tree.set_node(start, TreeNode::default());
    while tight_tree(&mut tree, graph) < nodes.len() {
        let Some(edge) = find_min_slack_edge(&tree, graph) else { break };
        let slack = slack(graph, &edge);
        let delta = if tree.has_node(&edge.v) { slack } else { -slack };
        for v in tree.nodes() {
            let label = node(graph, &v);
            let mut label = label.get_mut();
            label.rank = Some(num(label.rank) + delta);
        }
    }
    Ok(tree)
}

/// Grows the tree along tight edges; returns its size.
fn tight_tree(tree: &mut Tree, graph: &Graph) -> usize {
    for start in tree.nodes() {
        let mut stack = vec![(graph.node_edges(&start).unwrap_or_default().into_iter(), start)];
        while let Some((edges, v)) = stack.last_mut() {
            let Some(e) = edges.next() else {
                stack.pop();
                continue;
            };
            let w = if *v == e.v { e.w.clone() } else { e.v.clone() };
            let slack = slack(graph, &e);
            if !tree.has_node(&w) && (slack == 0.0 || slack.is_nan()) {
                tree.set_node(&w, TreeNode::default());
                tree.set_edge(v, &w, None);
                stack.push((graph.node_edges(&w).unwrap_or_default().into_iter(), w));
            }
        }
    }
    tree.node_count()
}

fn find_min_slack_edge(tree: &Tree, graph: &Graph) -> Option<Edge> {
    let mut best = (f64::INFINITY, None);
    for edge in graph.edges() {
        if tree.has_node(&edge.v) != tree.has_node(&edge.w) {
            let slack = slack(graph, &edge);
            if slack < best.0 {
                best = (slack, Some(edge));
            }
        }
    }
    best.1
}
