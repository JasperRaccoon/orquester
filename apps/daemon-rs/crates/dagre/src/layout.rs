//! Port of dagre/lib/layout.ts.
use crate::graphlib::{Edge, GraphOptions};
use crate::js::{JsMap, Name, max, min, num, truthy};
use crate::types::{Dummy, EdgeLabel, Graph, GraphLabel, LayoutOptions, NodeLabel, OldNode, OldNodes, Point, PreviousLayout, Shared, edge, label, node};
use crate::util::{add_dummy_node, as_non_compound_graph, build_layer_matrix, intersect_rect, normalize_ranks, remove_empty_ranks};
use crate::{acyclic, add_border_segments, coordinate_system, nesting_graph, normalize, order, parent_dummy_chains, position, rank};
use rt_core::{Error, Result};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// `dagre.layout(graph, options)`: sets `x`, `y`, `rank` and `order` of the nodes, `points` (and `x`, `y`) of the edges
/// and `width` and `height` of the graph. Laying out the same graph again keeps to the order it had, unless
/// `use_dynamic` is `Some(false)`. After an error the graph may be left changed in part.
pub fn layout(graph: &mut Graph, options: &LayoutOptions) -> Result<()> {
    recursive_cluster_layout(graph, options)
}

/// The child of `cluster` that is `node` or an ancestor of it.
fn top_level_child_of(graph: &Graph, node: &Name, cluster: &Name) -> Option<Name> {
    let mut current = node.clone();
    loop {
        let parent = graph.parent(&current)?;
        if parent == *cluster {
            return Some(current);
        }
        current = parent;
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

struct IsolatedCluster {
    id: Name,
    removed_nodes: Vec<(Name, Shared<NodeLabel>, Option<Name>)>,
    removed_edges: Vec<(Edge, Option<Shared<EdgeLabel>>)>,
}

/// Lays out the clusters with a direction of their own, each as a graph of its own, and then the graph around them.
fn recursive_cluster_layout(graph: &mut Graph, options: &LayoutOptions) -> Result<()> {
    let cluster_nodes: Vec<Name> = graph.nodes().into_iter().filter(|v| !graph.children(v).is_empty()).collect();
    let mut clusters: HashMap<Name, (Graph, Bounds)> = HashMap::new();
    for v in &cluster_nodes {
        let Some(rankdir) = own_direction(graph, v) else { continue };
        let mut subgraph = cluster_graph(graph, v, rankdir)?;
        recursive_cluster_layout(&mut subgraph, options)?;
        let mut layout_graph = build_layout_graph(&subgraph)?;
        run_layout(&mut layout_graph, options, None)?;
        update_input_graph(&subgraph, &layout_graph)?;
        let bounds = bounds_of(&subgraph, v);
        clusters.insert(v.clone(), (subgraph, bounds));
    }

    // Step 1: the outermost clusters with all their descendants. One directly inside another comes with that one.
    let direct_children: HashSet<Name> = cluster_nodes.iter().filter(|v| clusters.contains_key(*v)).flat_map(|v| graph.children(v)).collect();
    let mut isolated: Vec<(Name, Vec<Name>)> = Vec::new();
    for v in cluster_nodes.iter().filter(|v| clusters.contains_key(*v) && !direct_children.contains(*v)) {
        let mut descendants = graph.children(v);
        let mut i = 0;
        while let Some(current) = descendants.get(i) {
            let children = graph.children(current);
            descendants.extend(children);
            i += 1;
        }
        isolated.push((v.clone(), descendants));
    }
    let isolated_children: indexmap::IndexSet<Name> = isolated.iter().flat_map(|(_, children)| children.iter().cloned()).collect();
    let top_level_node = |id: &Name| isolated.iter().find(|(_, children)| children.contains(id)).map_or_else(|| id.clone(), |(cluster, _)| cluster.clone());

    // Step 2: their edges, before any node goes.
    let saved_edges: Vec<(Edge, Option<Shared<EdgeLabel>>)> = graph
        .edges()
        .into_iter()
        .filter(|e| isolated_children.contains(&e.v) || isolated_children.contains(&e.w))
        .map(|e| {
            let label = graph.edge_obj(&e);
            (e, label)
        })
        .collect();

    // Step 3: take the descendants out.
    let saved_parents: HashMap<Name, Option<Name>> = isolated_children.iter().map(|id| (id.clone(), graph.parent(id))).collect();
    let mut isolated_clusters: Vec<IsolatedCluster> = Vec::new();
    for (v, children) in &isolated {
        let cluster_label = graph.node(v);
        let mut removed_nodes = Vec::new();
        for child in children {
            // Gone with another cluster already?
            let Some(label) = graph.node(child) else { continue };
            removed_nodes.push((child.clone(), label, saved_parents.get(child).cloned().flatten()));
            graph.remove_node(child);
        }
        let removed_edges = saved_edges.iter().filter(|(e, _)| children.contains(&e.v) || children.contains(&e.w)).cloned().collect();
        let (Some(cluster_label), Some((_, bounds))) = (cluster_label, clusters.get(v)) else { continue };
        let mut cluster_label = cluster_label.get_mut();
        cluster_label.width = Some(bounds.max_x - bounds.min_x);
        cluster_label.height = Some(bounds.max_y - bounds.min_y);
        isolated_clusters.push(IsolatedCluster { id: v.clone(), removed_nodes, removed_edges });
    }

    // Step 4: edges between the clusters in place of the ones between their nodes.
    let mut proxy_edges: indexmap::IndexSet<(Name, Name)> = Default::default();
    for (e, label) in &saved_edges {
        let ends = (top_level_node(&e.v), top_level_node(&e.w));
        if ends.0 != ends.1 && graph.has_node(&ends.0) && graph.has_node(&ends.1) && !proxy_edges.contains(&ends) {
            let label = label.as_ref().map(|label| label.get().clone()).unwrap_or_default();
            graph.set_edge(&ends.0, &ends.1, EdgeLabel { width: Some(0.0), height: Some(0.0), ..label });
            proxy_edges.insert(ends);
        }
    }

    // Step 5: the layout itself.
    let mut layout_graph = build_layout_graph(graph)?;
    let previous = graph.memo.borrow().clone().and_then(|memo| memo.downcast::<PreviousLayout>().ok());
    let nodes = run_layout(&mut layout_graph, options, previous.as_deref())?;
    let updated = update_input_graph(graph, &layout_graph);
    *graph.memo.borrow_mut() = Some(Rc::new(PreviousLayout { graph: layout_graph, nodes }));
    updated?;

    // Step 6: put everything back; the insides of a cluster move with it.
    for (v, w) in &proxy_edges {
        graph.remove_edge(v, w);
    }
    for cluster in isolated_clusters {
        let cluster_label = node(graph, &cluster.id);
        for (id, label, parent) in cluster.removed_nodes {
            graph.set_node(&id, label);
            if let Some(parent) = parent {
                graph.set_parent(&id, Some(&parent))?;
            }
        }
        for (e, label) in cluster.removed_edges {
            graph.put_edge(&e.v, &e.w, e.name.as_deref(), Some(label))?;
        }
        if let Some((subgraph, bounds)) = clusters.remove(&cluster.id) {
            move_inside(graph, &cluster.id, &cluster_label, &subgraph, bounds);
        }
    }
    for v in &cluster_nodes {
        let Some(cluster_label) = graph.node(v) else { continue };
        if let Some((subgraph, bounds)) = clusters.remove(v) {
            move_inside(graph, v, &cluster_label, &subgraph, bounds);
        }
    }
    Ok(())
}

fn own_direction(graph: &Graph, v: &str) -> Option<String> {
    graph.node(v)?.get().rankdir.clone().filter(|rankdir| !rankdir.is_empty())
}

/// The direct children of a cluster; an edge from or to something deeper counts as its child's.
fn cluster_graph(graph: &Graph, v: &Name, rankdir: String) -> Result<Graph> {
    let mut subgraph = Graph::new(GraphOptions { multigraph: true, compound: true, ..Default::default() });
    subgraph.set_graph(GraphLabel { rankdir: Some(rankdir), ..Default::default() });
    for child in graph.children(v) {
        let label = node(graph, &child).get().clone();
        subgraph.set_node(&child, label);
    }
    let mut proxied: HashSet<(Name, Name)> = HashSet::new();
    for e in graph.edges() {
        let (Some(source), Some(target)) = (top_level_child_of(graph, &e.v, v), top_level_child_of(graph, &e.w, v)) else { continue };
        if source != target && !source.is_empty() && !target.is_empty() && proxied.insert((source.clone(), target.clone())) {
            let label = edge(graph, &e).get().clone();
            subgraph.set_edge(&source, &target, label);
        }
    }
    Ok(subgraph)
}

/// The box around all nodes but `cluster`; at 0 when there is none.
fn bounds_of(graph: &Graph, cluster: &Name) -> Bounds {
    let mut bounds = Bounds { min_x: f64::INFINITY, min_y: f64::INFINITY, max_x: f64::NEG_INFINITY, max_y: f64::NEG_INFINITY };
    for v in graph.nodes().iter().filter(|v| *v != cluster) {
        let label = node(graph, v);
        let label = label.get();
        if let (Some(x), Some(y), Some(width), Some(height)) = (label.x, label.y, label.width, label.height) {
            bounds.min_x = min(bounds.min_x, x - width / 2.0);
            bounds.max_x = max(bounds.max_x, x + width / 2.0);
            bounds.min_y = min(bounds.min_y, y - height / 2.0);
            bounds.max_y = max(bounds.max_y, y + height / 2.0);
        }
    }
    if [bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y].iter().all(|n| n.is_finite()) {
        bounds
    } else {
        Bounds { min_x: 0.0, min_y: 0.0, max_x: 0.0, max_y: 0.0 }
    }
}

fn move_inside(graph: &Graph, id: &Name, cluster: &Shared<NodeLabel>, subgraph: &Graph, bounds: Bounds) {
    let (cluster_x, cluster_y) = (cluster.get().x.unwrap_or(0.0), cluster.get().y.unwrap_or(0.0));
    let (center_x, center_y) = ((bounds.min_x + bounds.max_x) / 2.0, (bounds.min_y + bounds.max_y) / 2.0);
    for v in subgraph.nodes().iter().filter(|v| *v != id) {
        let (Some(inside), Some(label)) = (subgraph.node(v), graph.node(v)) else { continue };
        let (Some(x), Some(y)) = (inside.get().x, inside.get().y) else { continue };
        let mut label = label.get_mut();
        label.x = Some(cluster_x + (x - center_x));
        label.y = Some(cluster_y + (y - center_y));
    }
}

/// Lays out a layout graph. Returns its nodes with the dummies, for the next layout.
fn run_layout(graph: &mut Graph, options: &LayoutOptions, previous: Option<&PreviousLayout>) -> Result<OldNodes> {
    let previous = previous.filter(|_| options.use_dynamic != Some(false));
    make_space_for_edge_labels(graph);
    remove_self_edges(graph);
    acyclic::run(graph, previous.map(|p| &p.graph))?;
    nesting_graph::run(graph)?;
    rank::rank(&mut as_non_compound_graph(graph)?)?;
    inject_edge_label_proxies(graph);
    remove_empty_ranks(graph);
    nesting_graph::cleanup(graph);
    normalize_ranks(graph);
    assign_rank_min_max(graph);
    remove_edge_label_proxies(graph);
    normalize::run(graph)?;
    parent_dummy_chains::parent_dummy_chains(graph)?;
    add_border_segments::add_border_segments(graph)?;
    order::order(graph, options, previous.map(|p| &p.nodes))?;
    insert_self_edges(graph);
    coordinate_system::adjust(graph);
    position::position(graph, options.core_path.as_deref())?;
    position_self_edges(graph)?;
    let nodes = old_nodes(graph);
    remove_border_nodes(graph)?;
    normalize::undo(graph)?;
    fixup_edge_label_coords(graph);
    coordinate_system::undo(graph);
    translate_graph(graph)?;
    assign_node_intersects(graph)?;
    reverse_points_for_reversed_edges(graph);
    acyclic::undo(graph)?;
    Ok(nodes)
}

/// The JS keeps a JSON copy, where numbers that are not finite become null.
fn old_nodes(graph: &Graph) -> OldNodes {
    let mut nodes = JsMap::new();
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = label.get();
        let finite = |n: Option<f64>| n.filter(|n| n.is_finite());
        nodes.insert(v, OldNode { rank: finite(label.rank), order: finite(label.order), edge_obj: label.edge_obj.clone() });
    }
    nodes
}

/// Copies the results to the graph the caller gave.
fn update_input_graph(input: &Graph, layout: &Graph) -> Result<()> {
    for v in input.nodes() {
        let Some(input_label) = input.node(&v) else { continue };
        let label = node(layout, &v);
        let (label, mut input_label) = (label.get(), input_label.get_mut());
        input_label.x = label.x;
        input_label.y = label.y;
        input_label.order = label.order;
        input_label.rank = label.rank;
        if !layout.children(&v).is_empty() {
            input_label.width = label.width;
            input_label.height = label.height;
        }
    }
    for e in input.edges() {
        let label = layout.edge_obj(&e).ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'points')"))?;
        let input_label = input.edge_obj(&e).ok_or_else(|| Error::type_error("Cannot set properties of undefined (setting 'points')"))?;
        let (label, mut input_label) = (label.get(), input_label.get_mut());
        input_label.points = label.points.clone();
        if label.x.is_some() {
            input_label.x = label.x;
            input_label.y = label.y;
        }
    }
    let input_label = input.graph().ok_or_else(|| Error::type_error("Cannot set properties of undefined (setting 'width')"))?;
    let label = label(layout);
    input_label.get_mut().width = label.get().width;
    input_label.get_mut().height = label.get().height;
    Ok(())
}

/// A copy with the options that count and their defaults.
fn build_layout_graph(input: &Graph) -> Result<Graph> {
    let mut graph = Graph::new(GraphOptions { multigraph: true, compound: true, ..Default::default() });
    let options = label(input);
    let options = options.get();
    graph.set_graph(GraphLabel {
        ranksep: options.ranksep.or(Some(50.0)),
        edgesep: options.edgesep.or(Some(20.0)),
        nodesep: options.nodesep.or(Some(50.0)),
        marginx: options.marginx,
        marginy: options.marginy,
        rankdir: options.rankdir.clone().or_else(|| Some("TB".into())),
        rankalign: options.rankalign.clone().or_else(|| Some("center".into())),
        acyclicer: options.acyclicer.clone(),
        ranker: options.ranker.clone(),
        align: options.align.clone(),
        ..Default::default()
    });
    for v in input.nodes() {
        let label = node(input, &v);
        let label = label.get();
        graph.set_node(&v, NodeLabel { width: label.width.or(Some(0.0)), height: label.height.or(Some(0.0)), rank: label.rank, ..Default::default() });
        if let Some(parent) = input.parent(&v) {
            graph.set_parent(&v, Some(&parent))?;
        }
    }
    for e in input.edges() {
        let label = edge(input, &e);
        let label = label.get();
        let copy = EdgeLabel {
            minlen: label.minlen.or(Some(1.0)),
            weight: label.weight.or(Some(1.0)),
            width: label.width.or(Some(0.0)),
            height: label.height.or(Some(0.0)),
            labeloffset: label.labeloffset.or(Some(10.0)),
            labelpos: label.labelpos.clone().or_else(|| Some("r".into())),
            ..Default::default()
        };
        graph.set_edge_obj(&e, copy)?;
    }
    Ok(graph)
}

/// Halves the ranks: an edge's label gets one between the nodes. Its width gets room for the offset.
fn make_space_for_edge_labels(graph: &Graph) {
    let graph_label = label(graph);
    let mut graph_label = graph_label.get_mut();
    graph_label.ranksep = graph_label.ranksep.map(|n| n / 2.0);
    let vertical = matches!(graph_label.rankdir.as_deref(), Some("TB" | "BT"));
    for e in graph.edges() {
        let label = edge(graph, &e);
        let label = &mut *label.get_mut();
        label.minlen = label.minlen.map(|n| n * 2.0);
        if label.labelpos.as_deref().unwrap_or("r").to_lowercase() != "c" {
            let size = if vertical { &mut label.width } else { &mut label.height };
            *size = Some(num(*size) + num(label.labeloffset));
        }
    }
}

/// A dummy at the rank of each label with a size: that rank must not count as empty.
fn inject_edge_label_proxies(graph: &mut Graph) {
    for e in graph.edges() {
        let label = edge(graph, &e);
        if truthy(label.get().width) && truthy(label.get().height) {
            let (v, w) = (num(node(graph, &e.v).get().rank), num(node(graph, &e.w).get().rank));
            add_dummy_node(graph, Dummy::EdgeProxy, NodeLabel { rank: Some((w - v) / 2.0 + v), e: Some(e), ..Default::default() }, "_ep");
        }
    }
}

fn assign_rank_min_max(graph: &Graph) {
    for v in graph.nodes() {
        let label = node(graph, &v);
        let mut label = label.get_mut();
        if let (Some(top), Some(bottom)) = (label.border_top.clone(), label.border_bottom.clone()) {
            label.min_rank = node(graph, &top).get().rank;
            label.max_rank = node(graph, &bottom).get().rank;
        }
    }
}

fn remove_edge_label_proxies(graph: &mut Graph) {
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = label.get();
        if let (Some(Dummy::EdgeProxy), Some(e)) = (label.dummy, &label.e) {
            edge(graph, e).get_mut().label_rank = label.rank;
            graph.remove_node(&v);
        }
    }
}

/// Moves everything so that the margins start at 0, and sets the graph's size.
fn translate_graph(graph: &Graph) -> Result<()> {
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f64::INFINITY, 0.0, f64::INFINITY, 0.0);
    let graph_label = label(graph);
    let mut graph_label = graph_label.get_mut();
    let margin = |n: Option<f64>| n.filter(|n| !n.is_nan()).unwrap_or(0.0);
    let (margin_x, margin_y) = (margin(graph_label.marginx), margin(graph_label.marginy));
    let mut extend = |x: Option<f64>, y: Option<f64>, width: Option<f64>, height: Option<f64>| {
        let (x, y, width, height) = (num(x), num(y), num(width), num(height));
        min_x = min(min_x, x - width / 2.0);
        max_x = max(max_x, x + width / 2.0);
        min_y = min(min_y, y - height / 2.0);
        max_y = max(max_y, y + height / 2.0);
    };
    let nodes: Vec<Shared<NodeLabel>> = graph.nodes().iter().map(|v| node(graph, v)).collect();
    let edges: Vec<Shared<EdgeLabel>> = graph.edges().iter().map(|e| edge(graph, e)).collect();
    for label in &nodes {
        let label = label.get();
        extend(label.x, label.y, label.width, label.height);
    }
    for label in &edges {
        let label = label.get();
        if label.x.is_some() {
            extend(label.x, label.y, label.width, label.height);
        }
    }
    min_x -= margin_x;
    min_y -= margin_y;
    for label in &nodes {
        let mut label = label.get_mut();
        label.x = Some(num(label.x) - min_x);
        label.y = Some(num(label.y) - min_y);
    }
    for label in &edges {
        let mut label = label.get_mut();
        let points = label.points.as_mut().ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'forEach')"))?;
        for point in points {
            point.x -= min_x;
            point.y -= min_y;
        }
        label.x = label.x.map(|x| x - min_x);
        label.y = label.y.map(|y| y - min_y);
    }
    graph_label.width = Some(max_x - min_x + margin_x);
    graph_label.height = Some(max_y - min_y + margin_y);
    Ok(())
}

/// Adds the points where an edge meets the borders of its nodes.
fn assign_node_intersects(graph: &Graph) -> Result<()> {
    for e in graph.edges() {
        if e.v == e.w {
            continue;
        }
        let label = edge(graph, &e);
        let mut label = label.get_mut();
        let (v, w) = (node(graph, &e.v), node(graph, &e.w));
        let points = label.points.get_or_insert_default();
        let (Some(first), Some(last)) = (points.first().copied(), points.last().copied()) else {
            return Err(Error::type_error("Cannot read properties of undefined (reading 'x')"));
        };
        points.insert(0, intersect_rect(&v.get(), first)?);
        points.push(intersect_rect(&w.get(), last)?);
    }
    Ok(())
}

fn fixup_edge_label_coords(graph: &Graph) {
    for e in graph.edges() {
        let label = edge(graph, &e);
        let mut label = label.get_mut();
        let left = label.labelpos.as_deref() == Some("l");
        if label.x.is_none() || !(left || label.labelpos.as_deref() == Some("r")) {
            continue;
        }
        let offset = num(label.labeloffset);
        let width = num(label.width) - offset;
        label.width = Some(width);
        let shift = width / 2.0 + offset;
        label.x = label.x.map(|x| if left { x - shift } else { x + shift });
    }
}

fn reverse_points_for_reversed_edges(graph: &Graph) {
    for e in graph.edges() {
        let label = edge(graph, &e);
        let mut label = label.get_mut();
        if label.reversed {
            if let Some(points) = &mut label.points {
                points.reverse();
            }
        }
    }
}

/// Sizes each cluster by its border nodes, and removes those.
fn remove_border_nodes(graph: &mut Graph) -> Result<()> {
    for v in graph.nodes() {
        if graph.children(&v).is_empty() {
            continue;
        }
        let label = node(graph, &v);
        let mut label = label.get_mut();
        let last = |borders: &Option<std::collections::BTreeMap<i64, Name>>| borders.as_ref()?.values().next_back().and_then(|v| graph.node(v));
        let at = |border: &Option<Name>| border.as_ref().and_then(|v| graph.node(v));
        let (Some(left), Some(right)) = (last(&label.border_left), last(&label.border_right)) else {
            return Err(Error::type_error("Cannot read properties of undefined (reading 'x')"));
        };
        let (Some(top), Some(bottom)) = (at(&label.border_top), at(&label.border_bottom)) else {
            return Err(Error::type_error("Cannot read properties of undefined (reading 'y')"));
        };
        let (left, right) = (num(left.get().x), num(right.get().x));
        let (top, bottom) = (num(top.get().y), num(bottom.get().y));
        let (width, height) = ((right - left).abs(), (bottom - top).abs());
        label.width = Some(width);
        label.height = Some(height);
        label.x = Some(left + width / 2.0);
        label.y = Some(top + height / 2.0);
    }
    for v in graph.nodes() {
        if node(graph, &v).get().dummy == Some(Dummy::Border) {
            graph.remove_node(&v);
        }
    }
    Ok(())
}

fn remove_self_edges(graph: &mut Graph) {
    for e in graph.edges() {
        if e.v == e.w {
            node(graph, &e.v).get_mut().self_edges.get_or_insert_default().push((e.clone(), edge(graph, &e)));
            graph.remove_edge_obj(&e);
        }
    }
}

/// A dummy next to the node for each of its self-loops.
fn insert_self_edges(graph: &mut Graph) {
    for layer in build_layer_matrix(graph) {
        let mut shift = 0;
        for (i, v) in layer.iter().enumerate() {
            let Some(v) = v else { continue };
            let label = node(graph, v);
            let mut label = label.get_mut();
            label.order = Some((i + shift) as f64);
            for (e, edge_label) in label.self_edges.take().unwrap_or_default() {
                shift += 1;
                let attrs = NodeLabel {
                    width: edge_label.get().width,
                    height: edge_label.get().height,
                    rank: label.rank,
                    order: Some((i + shift) as f64),
                    e: Some(e),
                    edge_label: Some(edge_label.clone()),
                    ..Default::default()
                };
                add_dummy_node(graph, Dummy::SelfEdge, attrs, "_se");
            }
        }
    }
}

/// Turns each dummy of a self-loop into the loop's seven points. (A loop whose node got no dummy, as on a cluster, is
/// lost: `update_input_graph` then fails, as in the JS.)
fn position_self_edges(graph: &mut Graph) -> Result<()> {
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = label.get();
        let (Some(Dummy::SelfEdge), Some(e), Some(edge_label)) = (label.dummy, &label.e, &label.edge_label) else { continue };
        let owner = node(graph, &e.v);
        let owner = owner.get();
        let valid = |n: Option<f64>| n.filter(|n| n.is_finite());
        let x = valid(label.x).or(valid(owner.x)).unwrap_or(0.0);
        let y = valid(label.y).or(valid(owner.y)).unwrap_or(0.0);
        let dx = valid(owner.width).unwrap_or(0.0) / 2.0;
        let dy = valid(owner.height).unwrap_or(0.0) / 2.0;
        let (start, center, end) = (Point { x: x + dx, y: y - dy }, Point { x, y }, Point { x: x - dx, y: y + dy });
        {
            let mut edge_label = edge_label.get_mut();
            edge_label.points = Some(vec![start, start, center, end, end, center, center]);
            edge_label.x = Some(x);
            edge_label.y = Some(y);
        }
        graph.set_edge_obj(e, edge_label.clone())?;
        graph.remove_node(&v);
    }
    Ok(())
}
