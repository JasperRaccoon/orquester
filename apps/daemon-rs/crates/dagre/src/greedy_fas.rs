//! Port of dagre/lib/greedy-fas.ts and dagre/lib/data/list.ts: a feedback arc set by Eades, Lin and Smyth's
//! heuristic, weighted.
use crate::graphlib::{Edge, Graph as AnyGraph};
use crate::js::{Name, index, max};
use crate::types::Graph;
use indexmap::IndexSet;
use rt_core::{Error, Result};
use std::collections::HashMap;

#[derive(Default)]
struct Entry {
    incoming: f64,
    outgoing: f64,
    bucket: Option<usize>,
}

/// First-in, first-out buckets of nodes; a node is in one at most.
struct State {
    graph: AnyGraph<(), (), f64>,
    entries: HashMap<Name, Entry>,
    buckets: Vec<IndexSet<Name>>,
    zero: f64,
}
impl State {
    fn assign_bucket(&mut self, v: &Name) {
        let last = self.buckets.len() - 1;
        let Some(entry) = self.entries.get_mut(v) else { return };
        let zero = |n: f64| n == 0.0 || n.is_nan();
        let to = if zero(entry.outgoing) {
            Some(0)
        } else if zero(entry.incoming) {
            Some(last)
        } else {
            index(entry.outgoing - entry.incoming + self.zero).filter(|i| *i <= last)
        };
        if let Some(to) = to {
            if let Some(from) = entry.bucket.replace(to) {
                self.buckets[from].shift_remove(v);
            }
            self.buckets[to].insert(v.clone());
        }
    }
    fn dequeue(&mut self, bucket: usize) -> Option<Name> {
        let v = self.buckets[bucket].shift_remove_index(0)?;
        if let Some(entry) = self.entries.get_mut(&v) {
            entry.bucket = None;
        }
        Some(v)
    }
    fn remove_node(&mut self, v: &Name) -> Vec<Edge> {
        let incoming = self.graph.in_edges(v).unwrap_or_default();
        for edge in &incoming {
            let weight = self.graph.edge_obj(edge).unwrap_or(f64::NAN);
            if let Some(entry) = self.entries.get_mut(&edge.v) {
                entry.outgoing -= weight;
            }
            self.assign_bucket(&edge.v);
        }
        for edge in self.graph.out_edges(v).unwrap_or_default() {
            let weight = self.graph.edge_obj(&edge).unwrap_or(f64::NAN);
            if let Some(entry) = self.entries.get_mut(&edge.w) {
                entry.incoming -= weight;
            }
            self.assign_bucket(&edge.w);
        }
        self.graph.remove_node(v);
        incoming
    }
}

pub fn greedy_fas(graph: &Graph, weight: impl Fn(&Edge) -> f64) -> Result<Vec<Edge>> {
    if graph.node_count() <= 1 {
        return Ok(Vec::new());
    }
    let mut state = build_state(graph, weight);
    let last = state.buckets.len() - 1;
    let mut results = Vec::new();
    while state.graph.node_count() > 0 {
        while let Some(v) = state.dequeue(0) {
            state.remove_node(&v);
        }
        while let Some(v) = state.dequeue(last) {
            state.remove_node(&v);
        }
        if state.graph.node_count() > 0 {
            // The JS loops forever here, on a node whose fractional weights fit no bucket.
            let v = (1..last).rev().find_map(|i| state.dequeue(i)).ok_or_else(|| Error::new("greedy acyclicer: edge weights must be integers"))?;
            results.extend(state.remove_node(&v));
        }
    }
    // Back to every parallel edge.
    Ok(results.iter().flat_map(|e| Graph::edges_between(graph.out_edges(&e.v), &e.v, &e.w).unwrap_or_default()).collect())
}

fn build_state(graph: &Graph, weight_of: impl Fn(&Edge) -> f64) -> State {
    let mut fas = AnyGraph::default();
    let mut entries: HashMap<Name, Entry> = HashMap::new();
    let (mut max_in, mut max_out) = (0.0, 0.0);
    for v in graph.nodes() {
        fas.ensure_node(&v);
        entries.insert(v, Entry::default());
    }
    for edge in graph.edges() {
        let weight = weight_of(&edge);
        let previous = fas.edge(&edge.v, &edge.w).unwrap_or(0.0);
        fas.set_edge(&edge.v, &edge.w, previous + weight);
        if let Some(entry) = entries.get_mut(&edge.v) {
            entry.outgoing += weight;
            max_out = max(max_out, entry.outgoing);
        }
        if let Some(entry) = entries.get_mut(&edge.w) {
            entry.incoming += weight;
            max_in = max(max_in, entry.incoming);
        }
    }
    let count = (max_out + max_in + 3.0).ceil().max(3.0) as usize;
    let nodes = fas.nodes();
    let mut state = State { graph: fas, entries, buckets: vec![IndexSet::new(); count], zero: max_in + 1.0 };
    for v in &nodes {
        state.assign_bucket(v);
    }
    state
}
