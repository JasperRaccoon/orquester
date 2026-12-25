//! Port of dagre/lib/order/cross-count.ts (Barth et al., "Bilayer Cross Counting").
use crate::js::{num, sort_by};
use crate::types::{Graph, edge};
use crate::util::Layer;
use std::collections::HashMap;

/// The number of crossings, each times the weights of its two edges.
pub fn cross_count(graph: &Graph, layering: &[Layer]) -> f64 {
    layering.windows(2).fold(0.0, |sum, pair| sum + two_layer_cross_count(graph, &pair[0], &pair[1]))
}

fn two_layer_cross_count(graph: &Graph, north: &Layer, south: &Layer) -> f64 {
    let positions: HashMap<&str, usize> = south.iter().enumerate().filter_map(|(i, v)| Some((&**v.as_ref()?, i))).collect();
    let mut entries: Vec<(Option<usize>, f64)> = Vec::new();
    for v in north.iter().flatten() {
        let edges = graph.out_edges(v).unwrap_or_default();
        let mut of_v: Vec<_> = edges.iter().map(|e| (positions.get(&*e.w).copied(), num(edge(graph, e).get().weight))).collect();
        sort_by(&mut of_v, |a, b| num(a.0.map(|n| n as f64)) - num(b.0.map(|n| n as f64)));
        entries.extend(of_v);
    }
    let mut first = 1;
    while first < south.len() {
        first <<= 1;
    }
    let mut tree = vec![0.0; 2 * first - 1];
    first -= 1;
    let mut crossings = 0.0;
    for (position, weight) in entries {
        let mut sum = 0.0;
        if let Some(position) = position {
            let mut index = position + first;
            tree[index] += weight;
            while index > 0 {
                if index % 2 == 1 {
                    sum += tree[index + 1];
                }
                index = (index - 1) >> 1;
                tree[index] += weight;
            }
        }
        crossings += weight * sum;
    }
    crossings
}
