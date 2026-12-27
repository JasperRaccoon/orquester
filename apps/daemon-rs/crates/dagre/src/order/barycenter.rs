//! Port of dagre/lib/order/barycenter.ts.
use crate::js::{Name, num};
use crate::types::{Graph, edge, node};

/// Nodes with the weighted mean position of their neighbours: (barycenter, weight), or `None` without neighbours.
#[derive(Clone, Debug)]
pub struct Barycenter {
    pub v: Name,
    pub center: Option<(f64, f64)>,
}

pub fn barycenter(graph: &Graph, movable: &[Name]) -> Vec<Barycenter> {
    let center = |v: &Name| {
        let edges = graph.in_edges(v).filter(|edges| !edges.is_empty())?;
        let (mut sum, mut total) = (0.0, 0.0);
        for e in edges {
            let weight = num(edge(graph, &e).get().weight);
            sum += weight * num(node(graph, &e.v).get().order);
            total += weight;
        }
        Some((sum / total, total))
    };
    movable.iter().map(|v| Barycenter { v: v.clone(), center: center(v) }).collect()
}
