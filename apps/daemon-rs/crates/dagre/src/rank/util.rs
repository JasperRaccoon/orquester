//! Port of dagre/lib/rank/util.ts.
use crate::graphlib::Edge;
use crate::js::{Name, min_of, num};
use crate::types::{Graph, edge, node};
use rt_core::{Error, Result};
use std::collections::HashSet;

/// Ranks by the longest path to a sink: as low as possible, so wide at the bottom.
pub fn longest_path(graph: &Graph) -> Result<()> {
    struct Frame {
        v: Name,
        edges: Vec<Edge>,
        lengths: Vec<f64>,
    }
    let mut visited: HashSet<Name> = HashSet::new();
    let open = |v: Name| Frame { edges: graph.out_edges(&v).unwrap_or_default(), v, lengths: Vec::new() };
    for source in graph.sources() {
        if !visited.insert(source.clone()) {
            continue;
        }
        let mut stack = vec![open(source)];
        while let Some(frame) = stack.last_mut() {
            let Some(e) = frame.edges.get(frame.lengths.len()) else {
                let rank = min_of(frame.lengths.iter().copied());
                // No label: an edge led to a cluster.
                let label = graph.node(&frame.v).ok_or_else(|| Error::type_error("Cannot set properties of undefined (setting 'rank')"))?;
                label.get_mut().rank = Some(if rank == f64::INFINITY { 0.0 } else { rank });
                stack.pop();
                continue;
            };
            if visited.insert(e.w.clone()) {
                let next = open(e.w.clone());
                stack.push(next);
            } else {
                let length = num(node(graph, &e.w).get().rank) - num(edge(graph, e).get().minlen);
                frame.lengths.push(length);
            }
        }
    }
    Ok(())
}

/// How much longer an edge is than its `minlen`.
pub fn slack(graph: &Graph, e: &Edge) -> f64 {
    num(node(graph, &e.w).get().rank) - num(node(graph, &e.v).get().rank) - num(edge(graph, e).get().minlen)
}
