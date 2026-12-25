//! Port of dagre/lib/order/build-layer-graph.ts: the nodes of one rank in their hierarchy, under one root, with their
//! edges to the rank before (or after) as edges into them.
use crate::graphlib::{Edge, GraphOptions};
use crate::js::{Name, num};
use crate::types::{EdgeLabel, Graph, GraphLabel, NodeLabel, edge, node};
use crate::util::unique_id;
use rt_core::Result;

#[derive(Clone, Copy)]
pub enum Relationship {
    InEdges,
    OutEdges,
}

pub fn build_layer_graph(graph: &Graph, rank: f64, relationship: Relationship, nodes_with_rank: &[Name]) -> Result<Graph> {
    let root = create_root_node(graph);
    let mut result = Graph::new(GraphOptions { compound: true, ..Default::default() });
    result.set_graph(GraphLabel { root: Some(root.clone()), ..Default::default() });
    for v in nodes_with_rank {
        let label = node(graph, v);
        let label = label.get();
        let spans = matches!((label.min_rank, label.max_rank), (Some(min), Some(max)) if min <= rank && rank <= max);
        if label.rank != Some(rank) && !spans {
            continue;
        }
        ensure(&mut result, graph, v);
        let parent = graph.parent(v).unwrap_or_else(|| root.clone());
        ensure(&mut result, graph, &parent);
        result.set_parent(v, Some(&parent))?;

        // This takes all edges to be one rank long.
        let edges: Option<Vec<Edge>> = match relationship {
            Relationship::InEdges => graph.in_edges(v),
            Relationship::OutEdges => graph.out_edges(v),
        };
        for e in edges.unwrap_or_default() {
            let u = if e.v == *v { &e.w } else { &e.v };
            let weight = result.edge(u, v).map_or(0.0, |label| num(label.get().weight));
            ensure(&mut result, graph, u);
            result.set_edge(u, v, EdgeLabel { weight: Some(num(edge(graph, &e).get().weight) + weight), ..Default::default() });
        }

        if label.min_rank.is_some() {
            let at = |borders: &Option<std::collections::BTreeMap<i64, Name>>| borders.as_ref().and_then(|b| b.get(&(rank as i64)).cloned());
            result.set_node(v, NodeLabel { layer_border: Some((at(&label.border_left), at(&label.border_right))), ..Default::default() });
        }
    }
    Ok(result)
}

/// A new node of the layer graph shares its label with `graph`.
fn ensure(result: &mut Graph, graph: &Graph, v: &Name) {
    if !result.has_node(v) {
        result.put_node(v, Some(graph.node(v)));
    }
}

fn create_root_node(graph: &Graph) -> Name {
    loop {
        let v = unique_id("_root");
        if !graph.has_node(&v) {
            return v.into();
        }
    }
}
