//! Port of dagre/lib/rank/network-simplex.ts (Gansner et al., "A Technique for Drawing Directed Graphs").
use super::feasible_tree::{Tree, TreeNode, feasible_tree};
use super::util::{longest_path, slack};
use crate::graphlib::Edge;
use crate::graphlib::alg::{postorder, preorder};
use crate::js::{Name, num};
use crate::types::{Graph, Shared, edge, node};
use crate::util::simplify;
use rt_core::{Error, Result};
use std::collections::HashSet;

/// Ranks that make the weighted sum of the edge lengths minimal.
pub fn network_simplex(graph: &Graph) -> Result<()> {
    let graph = simplify(graph);
    longest_path(&graph)?;
    let mut tree = feasible_tree(&graph)?;
    init_low_lim_values(&tree);
    init_cut_values(&tree, &graph)?;
    while let Some(leaving) = tree.edges().into_iter().find(|e| tree.edge_obj(e).is_some_and(|cut| cut.get().is_some_and(|cut| cut < 0.0))) {
        let entering = enter_edge(&tree, &graph, &leaving)?;
        tree.remove_edge(&leaving.v, &leaving.w);
        tree.set_edge(&entering.v, &entering.w, None);
        init_low_lim_values(&tree);
        init_cut_values(&tree, &graph)?;
        update_ranks(&tree, &graph)?;
    }
    Ok(())
}

fn tree_node(tree: &Tree, v: &str) -> Shared<TreeNode> {
    tree.node(v).unwrap_or_default()
}
/// The parent, unless it is the falsy id "".
fn parent(tree: &Tree, v: &str) -> Option<Name> {
    tree_node(tree, v).get().parent.clone().filter(|parent| !parent.is_empty())
}

fn init_cut_values(tree: &Tree, graph: &Graph) -> Result<()> {
    let mut visited = postorder(tree, &tree.nodes())?;
    visited.pop();
    for child in visited {
        let parent = parent(tree, &child).unwrap_or_else(|| "undefined".into());
        let value = calc_cut_value(tree, graph, &child, &parent);
        if let Some(cut) = tree.edge(&child, &parent) {
            *cut.get_mut() = Some(value);
        }
    }
    Ok(())
}

/// The cut value of the tree edge between a child and its parent.
fn calc_cut_value(tree: &Tree, graph: &Graph, child: &Name, parent: &Name) -> f64 {
    let up = graph.edge(child, parent);
    let child_is_tail = up.is_some();
    let graph_edge = up.or_else(|| graph.edge(parent, child)).unwrap_or_default();
    let mut cut_value = num(graph_edge.get().weight);
    for e in graph.node_edges(child).unwrap_or_default() {
        let is_out_edge = e.v == *child;
        let other = if is_out_edge { &e.w } else { &e.v };
        if other == parent {
            continue;
        }
        let points_to_head = is_out_edge == child_is_tail;
        let weight = num(edge(graph, &e).get().weight);
        cut_value += if points_to_head { weight } else { -weight };
        if let Some(cut) = tree.edge(child, other) {
            let other_value = num(*cut.get());
            cut_value += if points_to_head { -other_value } else { other_value };
        }
    }
    cut_value
}

fn init_low_lim_values(tree: &Tree) {
    let Some(root) = tree.nodes().into_iter().next() else { return };
    let mut visited: HashSet<Name> = HashSet::from([root.clone()]);
    let mut next_lim = 1;
    let open = |v: Name, parent: Option<Name>, low: usize| (tree.neighbors(&v).unwrap_or_default().into_iter(), v, parent, low);
    let mut stack = vec![open(root, None, 1)];
    while let Some((neighbors, v, _, _)) = stack.last_mut() {
        match neighbors.find(|w| !visited.contains(w)) {
            Some(w) => {
                visited.insert(w.clone());
                let next = open(w, Some(v.clone()), next_lim);
                stack.push(next);
            }
            None => {
                if let Some((_, v, parent, low)) = stack.pop() {
                    *tree_node(tree, &v).get_mut() = TreeNode { low, lim: next_lim, parent };
                    next_lim += 1;
                }
            }
        }
    }
}

fn enter_edge(tree: &Tree, graph: &Graph, leaving: &Edge) -> Result<Edge> {
    // The tree's edge has no direction: v is the graph's tail, w its head.
    let (v, w) = if graph.has_edge(&leaving.v, &leaving.w) { (&leaving.v, &leaving.w) } else { (&leaving.w, &leaving.v) };
    let (v, w) = (tree_node(tree, v), tree_node(tree, w));
    let flip = v.get().lim > w.get().lim;
    let tail = if flip { w } else { v };
    let (low, lim) = (tail.get().low, tail.get().lim);
    let is_descendant = |v: &Name| {
        let own = tree_node(tree, v).get().lim;
        low <= own && own <= lim
    };
    let candidates = graph.edges().into_iter().filter(|e| flip == is_descendant(&e.v) && flip != is_descendant(&e.w));
    candidates
        .reduce(|best, e| if slack(graph, &e) < slack(graph, &best) { e } else { best })
        .ok_or_else(|| Error::type_error("Reduce of empty array with no initial value"))
}

fn update_ranks(tree: &Tree, graph: &Graph) -> Result<()> {
    let Some(root) = tree.nodes().into_iter().find(|v| parent(tree, v).is_none()).filter(|root| !root.is_empty()) else { return Ok(()) };
    for v in preorder(tree, &[root])?.into_iter().skip(1) {
        let Some(parent) = parent(tree, &v) else { continue };
        let length = match graph.edge(&v, &parent) {
            Some(edge) => -num(edge.get().minlen),
            None => num(graph.edge(&parent, &v).unwrap_or_default().get().minlen),
        };
        let rank = num(node(graph, &parent).get().rank) + length;
        node(graph, &v).get_mut().rank = Some(rank);
    }
    Ok(())
}
