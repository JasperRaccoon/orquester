//! Port of dagre/lib/position/bk.ts (Brandes and Köpf, "Fast and Simple Horizontal Coordinate Assignment").
use crate::graphlib;
use crate::js::{Name, greater, max, max_of, min, min_of, num, sort_by, truthy};
use crate::types::{BorderSide, Dummy, Graph, NodeLabel, label, node};
use crate::util::{Layer, build_layer_matrix};
use rt_core::{Error, Result};
use std::collections::{HashMap, HashSet};

type Conflicts = HashMap<Name, HashSet<Name>>;
type Positions = HashMap<Name, f64>;

pub fn position_x(graph: &Graph, core_path: Option<&[String]>) -> Result<Positions> {
    let layering = build_layer_matrix(graph);
    let mut conflicts = find_type1_conflicts(graph, &layering);
    // `Object.assign`: a node with both kinds keeps the second only.
    conflicts.extend(find_type2_conflicts(graph, &layering));

    // The four extreme alignments, in this order: ul, ur, dl, dr.
    let mut xss: Vec<Positions> = Vec::with_capacity(4);
    for up in [true, false] {
        let mut adjusted = layering.clone();
        if !up {
            adjusted.reverse();
        }
        for left in [true, false] {
            if !left {
                adjusted = adjusted.into_iter().map(|layer| layer.into_iter().rev().filter(Option::is_some).collect()).collect();
            }
            let neighbors = |v: &str| {
                let found = if up { graph.predecessors(v) } else { graph.successors(v) };
                found.unwrap_or_default()
            };
            let root = vertical_alignment(graph, &adjusted, &conflicts, neighbors, core_path);
            let mut xs = horizontal_compaction(graph, &adjusted, &root, !left);
            if !left {
                xs.values_mut().for_each(|x| *x = -*x);
            }
            xss.push(xs);
        }
    }
    let smallest = find_smallest_width_alignment(graph, &xss)?;
    align_coordinates(&mut xss, smallest);
    Ok(balance(&xss, label(graph).get().align.as_deref()))
}

fn is_dummy(graph: &Graph, v: &str) -> bool {
    node(graph, v).get().dummy.is_some()
}
fn order(graph: &Graph, v: &str) -> f64 {
    num(node(graph, v).get().order)
}

/// Type 1: an ordinary segment crosses an inner one (between two dummies).
fn find_type1_conflicts(graph: &Graph, layering: &[Layer]) -> Conflicts {
    let mut conflicts = Conflicts::new();
    for pair in layering.windows(2) {
        let (previous, layer) = (&pair[0], &pair[1]);
        let mut k0 = 0.0;
        let mut scan_from = 0;
        for (i, v) in layer.iter().enumerate() {
            let Some(v) = v else { continue };
            let inner = is_dummy(graph, v).then(|| graph.predecessors(v).unwrap_or_default().into_iter().find(|u| is_dummy(graph, u))).flatten();
            if inner.is_none() && layer.last().and_then(Option::as_ref) != Some(v) {
                continue;
            }
            let k1 = inner.map_or(previous.len() as f64, |w| order(graph, &w));
            for scanned in layer[scan_from..=i].iter().flatten() {
                for u in graph.predecessors(scanned).unwrap_or_default() {
                    let position = order(graph, &u);
                    if (position < k0 || k1 < position) && !(is_dummy(graph, &u) && is_dummy(graph, scanned)) {
                        add_conflict(&mut conflicts, &u, scanned);
                    }
                }
            }
            scan_from = i + 1;
            k0 = k1;
        }
    }
    conflicts
}

/// Type 2: an inner segment crosses a cluster's border.
fn find_type2_conflicts(graph: &Graph, layering: &[Layer]) -> Conflicts {
    let mut conflicts = Conflicts::new();
    let mut scan = |south: &[Option<Name>], previous_border: f64, next_border: f64| {
        for v in south.iter().flatten().filter(|v| is_dummy(graph, v)) {
            for u in graph.predecessors(v).unwrap_or_default() {
                let position = order(graph, &u);
                if is_dummy(graph, &u) && (position < previous_border || position > next_border) {
                    add_conflict(&mut conflicts, &u, v);
                }
            }
        }
    };
    for pair in layering.windows(2) {
        let (north, south) = (&pair[0], &pair[1]);
        let (mut previous_north, mut next_north, mut from) = (-1.0, -1.0, 0);
        for (i, v) in south.iter().enumerate() {
            let Some(v) = v else { continue };
            if node(graph, v).get().dummy == Some(Dummy::Border) {
                if let Some(first) = graph.predecessors(v).unwrap_or_default().first() {
                    next_north = order(graph, first);
                    scan(&south[from..i], previous_north, next_north);
                    from = i;
                    previous_north = next_north;
                }
            }
            scan(&south[from..], next_north, north.len() as f64);
        }
    }
    conflicts
}

fn add_conflict(conflicts: &mut Conflicts, v: &Name, w: &Name) {
    let (v, w) = if greater(v, w) { (w, v) } else { (v, w) };
    conflicts.entry(v.clone()).or_default().insert(w.clone());
}
fn has_conflict(conflicts: &Conflicts, v: &Name, w: &Name) -> bool {
    let (v, w) = if greater(v, w) { (w, v) } else { (v, w) };
    conflicts.get(v).is_some_and(|with| with.contains(w))
}

/// Aligns each node with a median neighbour where nothing is in the way. Returns the topmost node of each node's block.
fn vertical_alignment(graph: &Graph, layering: &[Layer], conflicts: &Conflicts, neighbors: impl Fn(&str) -> Vec<Name>, core_path: Option<&[String]>) -> HashMap<Name, Name> {
    let mut root: HashMap<Name, Name> = HashMap::new();
    let mut align: HashMap<Name, Name> = HashMap::new();
    let mut position: HashMap<Name, f64> = HashMap::new();
    for layer in layering {
        for (i, v) in layer.iter().enumerate() {
            if let Some(v) = v {
                root.insert(v.clone(), v.clone());
                align.insert(v.clone(), v.clone());
                position.insert(v.clone(), i as f64);
            }
        }
    }
    let on_core_path = |v: &str| core_path.is_some_and(|path| path.iter().any(|p| **p == *v));
    for layer in layering {
        let mut previous = -1.0;
        let mut already_aligned = -1.0;
        let mut nodes: Vec<&Name> = layer.iter().flatten().collect();
        let core = nodes.iter().position(|v| on_core_path(v) || is_in_core_path(v, graph, core_path));
        // Holes count: the JS shifts when the index in the layer is not 0.
        let mut has_shifted = core.is_some() && layer.first().and_then(Option::as_ref) != core.map(|i| nodes[i]);
        if let Some(core) = core {
            nodes[..=core].rotate_right(1);
        }
        for v in nodes {
            let mut ws = neighbors(v);
            if on_core_path(v) && !ws.is_empty() {
                ws.retain(|w| is_in_core_path(w, graph, core_path));
            }
            let at = |v: &Name| position.get(v).copied().unwrap_or(0.0);
            sort_by(&mut ws, |a, b| at(a) - at(b));
            if ws.is_empty() {
                continue;
            }
            for i in (ws.len() - 1) / 2..=ws.len() / 2 {
                let w = &ws[i];
                let (Some(position), Some(root_w)) = (position.get(w).copied(), root.get(w).cloned()) else { continue };
                if align.get(v) == Some(v) && previous < position && position != already_aligned && !has_conflict(conflicts, v, w) {
                    align.insert(w.clone(), v.clone());
                    align.insert(v.clone(), root_w.clone());
                    root.insert(v.clone(), root_w);
                    previous = position;
                    if has_shifted {
                        // The core node came first: the others start over, but not onto the same neighbour.
                        previous = -1.0;
                        already_aligned = position;
                        has_shifted = false;
                    }
                }
            }
        }
    }
    root
}

/// Places the blocks: first as far left as they can go, then to the right as far as their neighbours let them.
fn horizontal_compaction(graph: &Graph, layering: &[Layer], root: &HashMap<Name, Name>, reverse_sep: bool) -> Positions {
    let blocks = build_block_graph(graph, layering, root, reverse_sep);
    let border = if reverse_sep { BorderSide::Left } else { BorderSide::Right };
    let mut xs = Positions::new();
    iterate(&blocks, |v| blocks.predecessors(v), |v| {
        let edges = blocks.in_edges(v).unwrap_or_default();
        let x = edges.iter().fold(0.0, |acc, e| max(acc, xs.get(&e.v).copied().unwrap_or(0.0) + blocks.edge_obj(e).unwrap_or(0.0)));
        xs.insert(v.clone(), x);
    });
    iterate(&blocks, |v| blocks.successors(v), |v| {
        let edges = blocks.out_edges(v).unwrap_or_default();
        let limit = edges.iter().fold(f64::INFINITY, |acc, e| min(acc, xs.get(&e.w).copied().unwrap_or(0.0) - blocks.edge_obj(e).unwrap_or(0.0)));
        if limit != f64::INFINITY && node(graph, v).get().border_type != Some(border) {
            let x = max(xs.get(v).copied().unwrap_or(0.0), limit);
            xs.insert(v.clone(), x);
        }
    });
    root.iter().map(|(v, root)| (v.clone(), xs.get(root).copied().unwrap_or(0.0))).collect()
}

type BlockGraph = graphlib::Graph<(), (), f64>;

/// Visits each block after the ones `next` gives for it.
fn iterate(blocks: &BlockGraph, next: impl Fn(&str) -> Option<Vec<Name>>, mut visit: impl FnMut(&Name)) {
    let mut stack = blocks.nodes();
    let mut visited: HashSet<Name> = HashSet::new();
    // The JS stops at the falsy id "".
    while let Some(v) = stack.pop().filter(|v| !v.is_empty()) {
        if visited.insert(v.clone()) {
            let next = next(&v).unwrap_or_default();
            stack.push(v);
            stack.extend(next);
        } else {
            visit(&v);
        }
    }
}

fn build_block_graph(graph: &Graph, layering: &[Layer], root: &HashMap<Name, Name>, reverse_sep: bool) -> BlockGraph {
    let mut blocks = BlockGraph::default();
    let (node_sep, edge_sep) = (num(label(graph).get().nodesep), num(label(graph).get().edgesep));
    for layer in layering {
        let mut previous: Option<&Name> = None;
        for v in layer.iter().flatten() {
            let Some(v_root) = root.get(v) else { continue };
            blocks.ensure_node(v_root);
            if let Some((u, u_root)) = previous.and_then(|u| Some((u, root.get(u)?))) {
                let before = blocks.edge(u_root, v_root).filter(|sep| truthy(Some(*sep))).unwrap_or(0.0);
                let sep = sep(&node(graph, v).get(), &node(graph, u).get(), node_sep, edge_sep, reverse_sep);
                blocks.set_edge(u_root, v_root, max(sep, before));
            }
            previous = Some(v);
        }
    }
    blocks
}

fn sep(v: &NodeLabel, w: &NodeLabel, node_sep: f64, edge_sep: f64, reverse_sep: bool) -> f64 {
    let (v_width, w_width) = (num(v.width), num(w.width));
    let toward = |label: &NodeLabel, left: f64, right: f64| {
        let delta = match label.labelpos.as_deref().map(str::to_lowercase).as_deref() {
            Some("l") => Some(left),
            Some("r") => Some(right),
            _ => None,
        };
        delta.filter(|delta| truthy(Some(*delta))).map_or(0.0, |delta| if reverse_sep { delta } else { -delta })
    };
    let own = |label: &NodeLabel| (if label.dummy.is_some() { edge_sep } else { node_sep }) / 2.0;
    let mut sum = v_width / 2.0;
    sum += toward(v, -v_width / 2.0, v_width / 2.0);
    sum += own(v);
    sum += own(w);
    sum += w_width / 2.0;
    sum += toward(w, w_width / 2.0, -w_width / 2.0);
    sum
}

/// The index of the narrowest alignment.
fn find_smallest_width_alignment(graph: &Graph, xss: &[Positions]) -> Result<usize> {
    let mut best = (f64::INFINITY, None);
    for (i, xs) in xss.iter().enumerate() {
        let (mut highest, mut lowest) = (f64::NEG_INFINITY, f64::INFINITY);
        for (v, x) in xs {
            let half = num(node(graph, v).get().width) / 2.0;
            highest = max(x + half, highest);
            lowest = min(x - half, lowest);
        }
        if highest - lowest < best.0 {
            best = (highest - lowest, Some(i));
        }
    }
    best.1.ok_or_else(|| Error::type_error("Cannot convert undefined or null to object"))
}

/// Moves the alignments to the narrowest one: the left ones to its left end, the right ones to its right end.
fn align_coordinates(xss: &mut [Positions], smallest: usize) {
    let ends = |xs: &Positions| (min_of(xs.values().copied()), max_of(xs.values().copied()));
    let (to_min, to_max) = xss.get(smallest).map(ends).unwrap_or_default();
    for (i, xs) in xss.iter_mut().enumerate() {
        if i == smallest {
            continue;
        }
        let (lowest, highest) = ends(xs);
        let delta = if i % 2 == 0 { to_min - lowest } else { to_max - highest };
        if truthy(Some(delta)) {
            xs.values_mut().for_each(|x| *x += delta);
        }
    }
}

/// The mean of each node's two middle positions, or its position in the alignment asked for.
fn balance(xss: &[Positions], align: Option<&str>) -> Positions {
    let Some(first) = xss.first() else { return Positions::new() };
    let wanted = align.map(str::to_lowercase).and_then(|align| ["ul", "ur", "dl", "dr"].iter().position(|name| *name == align));
    let x = |v: &Name| {
        if let Some(x) = wanted.and_then(|i| xss.get(i)?.get(v)) {
            return *x;
        }
        let mut xs: Vec<f64> = xss.iter().map(|xs| xs.get(v).copied().unwrap_or(0.0)).collect();
        sort_by(&mut xs, |a, b| a - b);
        (xs.get(1).copied().unwrap_or(0.0) + xs.get(2).copied().unwrap_or(0.0)) / 2.0
    };
    first.keys().map(|v| (v.clone(), x(v))).collect()
}

/// A dummy of an edge between two neighbours on the core path.
fn is_in_core_path(v: &str, graph: &Graph, core_path: Option<&[String]>) -> bool {
    let Some(path) = core_path else { return false };
    let label = node(graph, v);
    let label = label.get();
    let Some(edge) = &label.edge_obj else { return false };
    if label.edge_label.as_ref().is_some_and(|edge| edge.get().reversed) {
        return false;
    }
    let find = |v: &str| path.iter().position(|p| **p == *v).map_or(-1, |i| i as i64);
    let (source, target, length) = (find(&edge.v), find(&edge.w), path.len() as i64);
    if length == 0 {
        return false;
    }
    // As the JS reads: (both on it, and source after target) or source before target.
    (source != -1 && target != -1 && source == (target + 1) % length) || source == (target - 1) % length
}
