//! Port of dagre/lib/order/add-subgraph-constraints.ts: clusters keep their order from one layer to the next.
use super::ConstraintGraph;
use crate::js::Name;
use crate::types::Graph;
use std::collections::HashMap;

pub fn add_subgraph_constraints(graph: &Graph, constraints: &mut ConstraintGraph, vs: &[Name]) {
    // The last cluster seen under each parent; `None` is the root.
    let mut previous: HashMap<Option<Name>, Name> = HashMap::new();
    for v in vs {
        let mut child = graph.parent(v);
        while let Some(cluster) = child {
            let parent = graph.parent(&cluster);
            if let Some(before) = previous.insert(parent.clone(), cluster.clone()).filter(|before| *before != cluster) {
                constraints.ensure_edge(&before, &cluster);
                break;
            }
            child = parent;
        }
    }
}
