//! Port of graphlib/lib/alg: the depth-first traversals.
use super::graph::Graph;
use crate::js::Name;
use rt_core::{Error, Result};
use std::collections::HashSet;

/// `reduce(graph, vs, order, fn, acc)`: a depth-first traversal from `vs` (post-order when `postorder`).
pub fn reduce<G, N, E, T>(graph: &Graph<G, N, E>, vs: &[Name], postorder: bool, mut f: impl FnMut(T, &Name) -> T, mut acc: T) -> Result<T> {
    let next = |v: &Name| {
        let next = if graph.is_directed() { graph.successors(v) } else { graph.neighbors(v) };
        next.unwrap_or_default().into_iter()
    };
    let mut visited = HashSet::new();
    for v in vs {
        if !graph.has_node(v) {
            return Err(Error::new(format!("Graph does not have node: {v}")));
        }
        if !visited.insert(v.clone()) {
            continue;
        }
        if !postorder {
            acc = f(acc, v);
        }
        let mut stack = vec![(next(v), v.clone())];
        while let Some((rest, v)) = stack.last_mut() {
            if let Some(w) = rest.next() {
                if visited.insert(w.clone()) {
                    if !postorder {
                        acc = f(acc, &w);
                    }
                    stack.push((next(&w), w));
                }
            } else {
                if postorder {
                    acc = f(acc, v);
                }
                stack.pop();
            }
        }
    }
    Ok(acc)
}
fn traverse<G, N, E>(graph: &Graph<G, N, E>, vs: &[Name], postorder: bool) -> Result<Vec<Name>> {
    reduce(
        graph,
        vs,
        postorder,
        |mut acc: Vec<Name>, v| {
            acc.push(v.clone());
            acc
        },
        Vec::new(),
    )
}
/// `preorder(graph, vs)`.
pub fn preorder<G, N, E>(graph: &Graph<G, N, E>, vs: &[Name]) -> Result<Vec<Name>> {
    traverse(graph, vs, false)
}
/// `postorder(graph, vs)`.
pub fn postorder<G, N, E>(graph: &Graph<G, N, E>, vs: &[Name]) -> Result<Vec<Name>> {
    traverse(graph, vs, true)
}
