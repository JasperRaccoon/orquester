//! Port of dagre/lib/util.ts.
use crate::graphlib::GraphOptions;
use crate::js::{Name, index, max_of, min_of, num};
use crate::types::{Dummy, EdgeLabel, Graph, NodeLabel, OldNodes, Point, Shared, label, node};
use rt_core::{Error, Result};
use std::cell::Cell;

/// A rank's nodes by order. A hole is a place no node has (dagre can lose one of three parallel edges).
pub type Layer = Vec<Option<Name>>;

thread_local!(static ID_COUNTER: Cell<u64> = const { Cell::new(0) });

/// `prefix` and a number never used before on this thread.
pub(crate) fn unique_id(prefix: &str) -> String {
    let id = ID_COUNTER.get() + 1;
    ID_COUNTER.set(id);
    format!("{prefix}{id}")
}

/// Adds a dummy node; returns its id.
pub(crate) fn add_dummy_node(graph: &mut Graph, dummy: Dummy, attrs: NodeLabel, name: &str) -> Name {
    let mut v = name.to_string();
    while graph.has_node(&v) {
        v = unique_id(name);
    }
    graph.set_node(&v, NodeLabel { dummy: Some(dummy), ..attrs });
    v.into()
}

/// A graph with one edge per pair of nodes: weights summed, the longest `minlen` kept.
pub(crate) fn simplify(graph: &Graph) -> Graph {
    let mut simplified = Graph::default();
    simplified.set_graph(label(graph));
    for v in graph.nodes() {
        simplified.put_node(&v, Some(graph.node(&v)));
    }
    for e in graph.edges() {
        let (weight, minlen) = simplified.edge(&e.v, &e.w).map_or((0.0, 1.0), |l| (num(l.get().weight), num(l.get().minlen)));
        let edge = crate::types::edge(graph, &e);
        let (weight, minlen) = (weight + num(edge.get().weight), crate::js::max(minlen, num(edge.get().minlen)));
        simplified.set_edge(&e.v, &e.w, EdgeLabel { weight: Some(weight), minlen: Some(minlen), ..Default::default() });
    }
    simplified
}

/// The graph without its clusters; labels stay shared.
pub(crate) fn as_non_compound_graph(graph: &Graph) -> Result<Graph> {
    let mut simplified = Graph::new(GraphOptions { multigraph: graph.is_multigraph(), ..Default::default() });
    simplified.set_graph(label(graph));
    for v in graph.nodes() {
        if graph.children(&v).is_empty() {
            simplified.put_node(&v, Some(graph.node(&v)));
        }
    }
    for e in graph.edges() {
        simplified.put_edge(&e.v, &e.w, e.name.as_deref(), Some(graph.edge_obj(&e)))?;
    }
    Ok(simplified)
}

/// Where the line from `point` to the centre of `rect` crosses its border.
pub(crate) fn intersect_rect(rect: &NodeLabel, point: Point) -> Result<Point> {
    let (x, y) = (num(rect.x), num(rect.y));
    let (dx, dy) = (point.x - x, point.y - y);
    let (mut w, mut h) = (num(rect.width) / 2.0, num(rect.height) / 2.0);
    let zero = |n: f64| n == 0.0 || n.is_nan();
    if zero(dx) && zero(dy) {
        return Err(Error::new("Not possible to find intersection inside of the rectangle"));
    }
    let (sx, sy);
    if dy.abs() * w > dx.abs() * h {
        if dy < 0.0 {
            h = -h;
        }
        sx = h * dx / dy;
        sy = h;
    } else {
        if dx < 0.0 {
            w = -w;
        }
        sx = w;
        sy = w * dy / dx;
    }
    Ok(Point { x: x + sx, y: y + sy })
}

/// `buildLayerMatrix(graph)`: the node ids by rank and order.
pub fn build_layer_matrix(graph: &Graph) -> Vec<Layer> {
    let mut layering: Vec<Layer> = vec![Vec::new(); index(max_rank(graph) + 1.0).unwrap_or(0)];
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = label.get();
        let (Some(rank), Some(order)) = (label.rank.and_then(index), label.order.and_then(index)) else { continue };
        if rank >= layering.len() {
            layering.resize(rank + 1, Vec::new());
        }
        let layer = &mut layering[rank];
        if order >= layer.len() {
            layer.resize(order + 1, None);
        }
        layer[order] = Some(v.clone());
    }
    layering
}

/// Shifts all ranks so that the lowest is 0.
pub(crate) fn normalize_ranks(graph: &Graph) {
    let nodes: Vec<Shared<NodeLabel>> = graph.nodes().iter().map(|v| node(graph, v)).collect();
    let min = min_of(nodes.iter().map(|n| n.get().rank.unwrap_or(f64::MAX)));
    for node in nodes {
        let mut node = node.get_mut();
        node.rank = node.rank.map(|rank| rank - min);
    }
}

/// Drops the empty ranks the nesting graph left between node ranks.
pub(crate) fn remove_empty_ranks(graph: &Graph) {
    let nodes: Vec<Shared<NodeLabel>> = graph.nodes().iter().map(|v| node(graph, v)).collect();
    let offset = min_of(nodes.iter().filter_map(|n| n.get().rank));
    let mut layers: std::collections::BTreeMap<usize, Vec<Shared<NodeLabel>>> = Default::default();
    for node in nodes {
        let rank = node.get().rank.and_then(|rank| index(rank - offset));
        if let Some(rank) = rank {
            layers.entry(rank).or_default().push(node);
        }
    }
    let mut delta = 0.0;
    let factor = num(label(graph).get().node_rank_factor);
    let last = layers.keys().next_back().copied();
    for i in 0..last.map_or(0, |last| last + 1) {
        match layers.get(&i) {
            None if i as f64 % factor != 0.0 => delta -= 1.0,
            Some(nodes) if delta != 0.0 => {
                for node in nodes {
                    let mut node = node.get_mut();
                    node.rank = Some(num(node.rank) + delta);
                }
            }
            _ => {}
        }
    }
}

/// A border node of no size.
pub(crate) fn add_border_node(graph: &mut Graph, prefix: &str) -> Name {
    add_dummy_node(graph, Dummy::Border, NodeLabel { width: Some(0.0), height: Some(0.0), ..Default::default() }, prefix)
}

/// The highest rank; a node without one counts as (almost) 0.
pub(crate) fn max_rank(graph: &Graph) -> f64 {
    max_of(graph.nodes().iter().map(|v| node(graph, v).get().rank.unwrap_or(5e-324)))
}

/// `util.time(name, fn)`: runs `f` and prints how long it took.
pub fn time<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let start = std::time::Instant::now();
    let result = f();
    println!("{name} time: {}ms", start.elapsed().as_millis());
    result
}
/// `util.notime(name, fn)`: runs `f`.
pub fn notime<T>(_name: &str, f: impl FnOnce() -> T) -> T {
    f()
}

/// The order two edges leaving (or entering) one node had in the previous layout; 0 when it is not known.
pub(crate) fn compare_by_old_order(old: Option<&OldNodes>, a: Option<&Shared<NodeLabel>>, b: Option<&Shared<NodeLabel>>) -> f64 {
    let (Some(old), Some(a), Some(b)) = (old, a, b) else { return 0.0 };
    let (a, b) = (a.get(), b.get());
    let (Some(Dummy::Edge), Some(Dummy::Edge), Some(a), Some(b)) = (a.dummy, b.dummy, &a.edge_obj, &b.edge_obj) else { return 0.0 };
    if ![&a.v, &b.v, &a.w, &b.w].iter().all(|v| old.contains_key(v)) {
        return 0.0;
    }
    // One target: they are compared next to it, else next to their source.
    let shared = if a.w == b.w { &a.w } else { &a.v };
    let Some(rank) = old.get(shared).and_then(|n| n.rank) else { return 0.0 };
    let order = |e: &crate::graphlib::Edge| {
        let found = old.values().find(|n| n.rank == Some(rank) && n.edge_obj.as_ref().is_some_and(|o| o.v == e.v && o.w == e.w));
        found.map(|n| num(n.order))
    };
    let (Some(a), Some(b)) = (order(a), order(b)) else { return 0.0 };
    if (a - b).is_nan() { 0.0 } else { a - b }
}
