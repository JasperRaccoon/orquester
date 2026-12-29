//! Port of dagre/lib/order/index.ts: the order within each rank, by sweeps that sort by barycenter and keep the
//! layering with the fewest crossings.
mod add_subgraph_constraints;
mod barycenter;
mod build_layer_graph;
mod cross_count;
mod init_order;
mod resolve_conflicts;
mod sort;
mod sort_subgraph;

use crate::graphlib;
use crate::js::Name;
use crate::types::{Graph, OldNodes, label, node};
use crate::util::{Layer, build_layer_matrix, max_rank};
use build_layer_graph::{Relationship, build_layer_graph};
use rt_core::{Error, Result};
use std::collections::HashMap;

/// "left before right", as edges.
pub(crate) type ConstraintGraph = graphlib::Graph<(), (), ()>;

pub fn order(graph: &mut Graph, old: Option<&OldNodes>) -> Result<()> {
    let max_rank = max_rank(graph);
    let mut ranks = Vec::new();
    let mut rank = 1.0;
    while rank < max_rank + 1.0 {
        ranks.push(rank);
        rank += 1.0;
    }
    let down = build_layer_graphs(graph, &ranks, Relationship::InEdges)?;
    ranks.clear();
    rank = max_rank - 1.0;
    while rank > -1.0 {
        ranks.push(rank);
        rank -= 1.0;
    }
    let up = build_layer_graphs(graph, &ranks, Relationship::OutEdges)?;
    assign_order(graph, &init_order::init_order(graph, old)?);

    let mut best = (f64::INFINITY, None);
    let (mut i, mut last_best) = (0, 0);
    while last_best < 4 {
        sweep_layer_graphs(if i % 2 == 1 { &down } else { &up }, i % 4 >= 2, old);
        let layering = build_layer_matrix(graph);
        let crossings = cross_count::cross_count(graph, &layering);
        if crossings < best.0 {
            last_best = 0;
            best = (crossings, Some(layering));
        } else if crossings == best.0 {
            best.1 = Some(layering);
        }
        i += 1;
        last_best += 1;
    }
    let best = best.1.ok_or_else(|| Error::type_error("Cannot convert undefined or null to object"))?;
    assign_order(graph, &best);
    Ok(())
}

fn build_layer_graphs(graph: &Graph, ranks: &[f64], relationship: Relationship) -> Result<Vec<Graph>> {
    let mut by_rank: HashMap<u64, Vec<Name>> = HashMap::new();
    // -0 and 0 are one Map key.
    let key = |rank: f64| (rank + 0.0).to_bits();
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = label.get();
        if let Some(rank) = label.rank {
            by_rank.entry(key(rank)).or_default().push(v.clone());
        }
        if let (Some(min), Some(max)) = (label.min_rank, label.max_rank) {
            let mut rank = min;
            while rank <= max {
                if Some(rank) != label.rank {
                    by_rank.entry(key(rank)).or_default().push(v.clone());
                }
                rank += 1.0;
            }
        }
    }
    ranks.iter().map(|rank| build_layer_graph(graph, *rank, relationship, by_rank.get(&key(*rank)).map_or(&[], Vec::as_slice))).collect()
}

fn sweep_layer_graphs(layer_graphs: &[Graph], switch_bias: bool, old: Option<&OldNodes>) {
    let mut bias_right = true;
    let mut constraint_graph = ConstraintGraph::default();
    for graph in layer_graphs {
        let root = label(graph).get().root.clone().unwrap_or_else(|| "".into());
        let (sorted, used_bias) = sort_subgraph::sort_subgraph(graph, &root, &constraint_graph, old, bias_right);
        if switch_bias && used_bias {
            bias_right = !bias_right;
        }
        for (i, v) in sorted.vs.iter().enumerate() {
            node(graph, v).get_mut().order = Some(i as f64);
        }
        add_subgraph_constraints::add_subgraph_constraints(graph, &mut constraint_graph, &sorted.vs);
    }
}

fn assign_order(graph: &Graph, layering: &[Layer]) {
    for layer in layering {
        for (i, v) in layer.iter().enumerate() {
            if let Some(v) = v {
                node(graph, v).get_mut().order = Some(i as f64);
            }
        }
    }
}
