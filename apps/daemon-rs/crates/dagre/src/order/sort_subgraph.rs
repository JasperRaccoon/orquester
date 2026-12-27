//! Port of dagre/lib/order/sort-subgraph.ts.
use super::ConstraintGraph;
use super::barycenter::barycenter;
use super::resolve_conflicts::{Entry, resolve_conflicts};
use super::sort::{Sorted, sort};
use crate::js::{JsMap, Name, num};
use crate::types::{Dummy, Graph, OldNodes, node};
use std::collections::HashMap;

/// The nodes under `v` in order, and whether a tie was broken by the bias.
pub fn sort_subgraph(graph: &Graph, v: &str, constraints: &ConstraintGraph, old: Option<&OldNodes>, bias_right: bool) -> (Sorted, bool) {
    let mut movable = graph.children(v);
    let (left, right) = graph.node(v).and_then(|label| label.get().layer_border.clone()).unwrap_or_default();
    if left.is_some() {
        movable.retain(|w| Some(w) != left.as_ref() && Some(w) != right.as_ref());
    }

    let mut subgraphs: HashMap<Name, Sorted> = HashMap::new();
    let mut barycenters = barycenter(graph, &movable);
    for entry in &mut barycenters {
        if graph.children(&entry.v).is_empty() {
            continue;
        }
        let (sorted, _) = sort_subgraph(graph, &entry.v, constraints, old, bias_right);
        if let Some((center, weight)) = sorted.center {
            entry.center = Some(match entry.center {
                Some((own, own_weight)) => ((own * own_weight + center * weight) / (own_weight + weight), own_weight + weight),
                None => (center, weight),
            });
        }
        subgraphs.insert(entry.v.clone(), sorted);
    }

    let mut entries = resolve_conflicts(&barycenters, constraints);
    for entry in &mut entries {
        let expand = |v: &Name| subgraphs.get(v).map_or_else(|| vec![v.clone()], |sorted| sorted.vs.clone());
        entry.vs = entry.vs.iter().flat_map(expand).collect();
    }
    let (reversed_pairs, used_bias) = take_reversed_pairs(graph, &mut entries);
    let mut result = sort(entries, &reversed_pairs, old, graph, bias_right);

    if let (Some(left), Some(right)) = (left, right) {
        let first_order = |v: &Name| {
            let first = graph.predecessors(v)?.first()?.clone();
            Some(num(node(graph, &first).get().order))
        };
        if let Some(left) = first_order(&left) {
            let right = first_order(&right).unwrap_or(f64::NAN);
            let (center, weight) = result.center.unwrap_or_default();
            result.center = Some(((center * weight + left + right) / (weight + 2.0), weight + 2.0));
        }
        result.vs.insert(0, left);
        result.vs.push(right);
    }
    (result, used_bias)
}

/// Of two dummies in the same place on one pair of edges a→b and b→a, takes the reversed one out: by the node it goes
/// next to.
fn take_reversed_pairs(graph: &Graph, entries: &mut Vec<Entry>) -> (JsMap<Entry>, bool) {
    let mut reversed_pairs = JsMap::new();
    let mut used_bias = false;
    let first = |entry: &Entry| entry.vs.first().cloned().unwrap_or_else(|| "".into());
    let mut i = 0;
    'outer: while i < entries.len() {
        let mut j = i + 1;
        while j < entries.len() {
            let center = |i: usize| num(entries[i].center.map(|c| c.0));
            let tie = center(i) == center(j) && center(i) != 0.0;
            if !tie {
                j += 1;
                continue;
            }
            let (name_i, name_j) = (first(&entries[i]), first(&entries[j]));
            let (node_i, node_j) = (node(graph, &name_i), node(graph, &name_j));
            let (node_i, node_j) = (node_i.get(), node_j.get());
            let ends = |label: &crate::types::NodeLabel| label.edge_obj.as_ref().map(|e| (e.v.clone(), e.w.clone()));
            if node_i.dummy == Some(Dummy::Edge) && node_j.dummy == Some(Dummy::Edge) && ends(&node_i) == ends(&node_j) {
                if node_i.edge_label.as_ref().is_some_and(|label| label.get().reversed) {
                    reversed_pairs.insert(name_j, entries.remove(i));
                    continue 'outer;
                }
                reversed_pairs.insert(name_i, entries.remove(j));
                continue;
            }
            used_bias = true;
            j += 1;
        }
        i += 1;
    }
    (reversed_pairs, used_bias)
}
