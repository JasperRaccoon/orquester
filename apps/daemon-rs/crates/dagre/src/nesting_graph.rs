//! Port of dagre/lib/nesting-graph.ts: dummy nodes for the top and bottom of each cluster, and a root that connects
//! everything (Sander, "Layout of Compound Directed Graphs").
use crate::graphlib::GRAPH_NODE;
use crate::js::{Name, max_of, num};
use crate::types::{Dummy, EdgeLabel, Graph, NodeLabel, edge, label, node};
use crate::util::{add_border_node, add_dummy_node};
use rt_core::Result;
use std::collections::HashMap;

struct Nesting {
    root: Name,
    node_sep: f64,
    weight: f64,
    height: f64,
    depths: HashMap<Name, f64>,
}

pub fn run(graph: &mut Graph) -> Result<()> {
    let root = add_dummy_node(graph, Dummy::Root, NodeLabel::default(), "_root");
    let depths = tree_depths(graph);
    let height = max_of(depths.values().copied()) - 1.0;
    let node_sep = 2.0 * height + 1.0;
    label(graph).get_mut().nesting_root = Some(root.clone());

    // Nodes only on the ranks between those of the borders.
    let mut weight = 0.0;
    for e in graph.edges() {
        let label = edge(graph, &e);
        let mut label = label.get_mut();
        label.minlen = Some(num(label.minlen) * node_sep);
        weight += num(label.weight);
    }
    // More than everything else together: clusters stay compact.
    let nesting = Nesting { root, node_sep, weight: weight + 1.0, height, depths };
    for child in graph.children(GRAPH_NODE) {
        dfs(graph, &nesting, &child)?;
    }
    label(graph).get_mut().node_rank_factor = Some(node_sep);
    Ok(())
}

fn dfs(graph: &mut Graph, nesting: &Nesting, v: &Name) -> Result<()> {
    let children = graph.children(v);
    if children.is_empty() {
        if *v != nesting.root {
            graph.set_edge(&nesting.root, v, EdgeLabel { weight: Some(0.0), minlen: Some(nesting.node_sep), ..Default::default() });
        }
        return Ok(());
    }
    let top = add_border_node(graph, "_bt");
    let bottom = add_border_node(graph, "_bb");
    let label = node(graph, v);
    graph.set_parent(&top, Some(v))?;
    label.get_mut().border_top = Some(top.clone());
    graph.set_parent(&bottom, Some(v))?;
    label.get_mut().border_bottom = Some(bottom.clone());
    let depth = nesting.depths.get(v).copied().unwrap_or(0.0);
    for child in children {
        dfs(graph, nesting, &child)?;
        let child_node = node(graph, &child);
        let (child_top, child_bottom) = (child_node.get().border_top.clone(), child_node.get().border_bottom.clone());
        let weight = if child_top.is_some() { nesting.weight } else { 2.0 * nesting.weight };
        let (child_top, child_bottom) = (child_top.unwrap_or_else(|| child.clone()), child_bottom.unwrap_or_else(|| child.clone()));
        let minlen = if child_top != child_bottom { 1.0 } else { nesting.height - depth + 1.0 };
        let border = || EdgeLabel { weight: Some(weight), minlen: Some(minlen), nesting_edge: true, ..Default::default() };
        graph.set_edge(&top, &child_top, border());
        graph.set_edge(&child_bottom, &bottom, border());
    }
    if graph.parent(v).is_none() {
        graph.set_edge(&nesting.root, &top, EdgeLabel { weight: Some(0.0), minlen: Some(nesting.height + depth), ..Default::default() });
    }
    Ok(())
}

fn tree_depths(graph: &Graph) -> HashMap<Name, f64> {
    fn dfs(graph: &Graph, v: &Name, depth: f64, depths: &mut HashMap<Name, f64>) {
        graph.children(v).iter().for_each(|child| dfs(graph, child, depth + 1.0, depths));
        depths.insert(v.clone(), depth);
    }
    let mut depths = HashMap::new();
    graph.children(GRAPH_NODE).iter().for_each(|v| dfs(graph, v, 1.0, &mut depths));
    depths
}

pub fn cleanup(graph: &mut Graph) {
    let root = label(graph).get_mut().nesting_root.take();
    if let Some(root) = root {
        graph.remove_node(&root);
    }
    for e in graph.edges() {
        if edge(graph, &e).get().nesting_edge {
            graph.remove_edge_obj(&e);
        }
    }
}
