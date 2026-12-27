//! Port of dagre/lib/order/init-order.ts: nodes in the order a depth-first search from the top meets them.
use crate::js::{Name, index, max_of, num, sort_by};
use crate::types::{Graph, OldNodes, node};
use crate::util::{Layer, compare_by_old_order};
use rt_core::{Error, Result};
use std::collections::HashSet;

pub fn init_order(graph: &Graph, old: Option<&OldNodes>) -> Result<Vec<Layer>> {
    let rank = |v: &Name| num(node(graph, v).get().rank);
    let mut starts: Vec<Name> = graph.nodes().into_iter().filter(|v| graph.children(v).is_empty()).collect();
    let mut layers: Vec<Layer> = vec![Vec::new(); index(max_of(starts.iter().map(rank)) + 1.0).unwrap_or(0)];
    let mut visited: HashSet<Name> = HashSet::new();
    sort_by(&mut starts, |a, b| rank(a) - rank(b));
    for start in starts {
        let mut stack = vec![start];
        while let Some(v) = stack.pop() {
            if !visited.insert(v.clone()) {
                continue;
            }
            let layer = index(rank(&v)).and_then(|rank| layers.get_mut(rank));
            layer.ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'push')"))?.push(Some(v.clone()));
            let mut successors = graph.successors(&v).unwrap_or_default();
            sort_by(&mut successors, |a, b| compare_by_old_order(old, graph.node(a).as_ref(), graph.node(b).as_ref()));
            stack.extend(successors.into_iter().rev());
        }
    }
    Ok(layers)
}
