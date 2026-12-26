//! Port of packages/api/src/workflows/layout.ts
//!
//! Automated workflows: automatic layout (the editor's "Tidy up", nodes an agent adds through the MCP without a position).
//! dagre, left to right. Positions are React Flow's: a node's TOP-LEFT corner, snapped to the editor's 16 px grid.
//!
//! In this port TS's structural `LayoutNode` is a trait: a block of a definition, or anything else with a place on the canvas.
//! Both functions return what dagre throws; with the graphs built here it throws nothing.
use std::collections::{HashMap, HashSet};

use dagre::{EdgeLabel, Graph, GraphLabel, GraphOptions, LayoutOptions, NodeLabel};
use indexmap::{IndexMap, IndexSet};
use orq_api_workflows_2::api_pkg::workflows::types::{WorkflowNode, WorkflowNodeType};
use orq_api_workflows_3::api_pkg::workflows::graph::{EdgeLike, GraphLike, GraphView, NodeLike, is_loop_edge, output_handles};
use orq_config_3::config_pkg::WorkflowPosition;
use rt::{num, sort};
use serde::{Deserialize, Serialize};

pub const LAYOUT_NODE_WIDTH: f64 = 240.0;
const LAYOUT_NODE_HEIGHT: f64 = 96.0;
/// Column gap: room for a branch's label ("case 2 · Feature") between a card and the next.
pub const LAYOUT_RANK_SEP: f64 = 112.0;
const LAYOUT_NODE_SEP: f64 = 48.0;
const LAYOUT_GRID: f64 = 16.0;
/// Extra room above a failure branch, so its dashed edges run clear of the cards above.
const FAILURE_GAP: f64 = 32.0;

/// A place on the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutPoint {
    pub x: f64,
    pub y: f64,
}
impl From<&WorkflowPosition> for LayoutPoint {
    fn from(position: &WorkflowPosition) -> Self {
        Self { x: position.x, y: position.y }
    }
}
impl From<LayoutPoint> for WorkflowPosition {
    fn from(point: LayoutPoint) -> Self {
        Self { x: point.x, y: point.y, ..Self::default() }
    }
}

/// A block with a place on the canvas, as the layout and the outline read it.
pub trait LayoutNode: NodeLike {
    /// `node.position`: the top-left corner.
    fn position(&self) -> LayoutPoint;
}
impl LayoutNode for WorkflowNode {
    fn position(&self) -> LayoutPoint {
        LayoutPoint::from(&self.position)
    }
}
impl<T: LayoutNode + ?Sized> LayoutNode for &T {
    fn position(&self) -> LayoutPoint {
        (**self).position()
    }
}

type Points = IndexMap<String, LayoutPoint>;

fn snap(value: f64) -> f64 {
    num::round(value / LAYOUT_GRID) * LAYOUT_GRID
}

/// `Math.min(...values)`.
fn min_of(values: impl IntoIterator<Item = f64>) -> f64 {
    values.into_iter().fold(f64::INFINITY, num::min)
}

/// `Math.max(...values)`.
fn max_of(values: impl IntoIterator<Item = f64>) -> f64 {
    values.into_iter().fold(f64::NEG_INFINITY, num::max)
}

/// A card's height for layout: taller when it has many labelled outputs (a switch).
fn layout_node_height(node: &(impl NodeLike + ?Sized)) -> f64 {
    LAYOUT_NODE_HEIGHT + output_handles(node).len().saturating_sub(2) as f64 * 24.0
}

/// The failure side of a graph: blocks only failures lead to. Every edge into them leaves by an `error` output, or comes from
/// another block of the failure side. They are laid out apart, below the success path, so its dashed edges never cross it.
fn failure_side<'a, N: NodeLike, E: EdgeLike>(nodes: &[&'a N], edges: &[&'a E]) -> IndexSet<&'a str> {
    let mut incoming: HashMap<&str, Vec<&E>> = HashMap::new();
    for &edge in edges {
        incoming.entry(edge.target()).or_default().push(edge);
    }
    let mut side: IndexSet<&str> = IndexSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for &node in nodes {
            if side.contains(node.id()) {
                continue;
            }
            let into = incoming.get(node.id()).map_or(&[][..], Vec::as_slice);
            if into.is_empty() {
                continue;
            }
            if into.iter().all(|edge| edge.source_handle() == "error" || side.contains(edge.source())) {
                side.insert(node.id());
                changed = true;
            }
        }
    }
    side
}

/// dagre over `nodes` (left to right), each node's TOP-LEFT relative to the drawing's own corner.
fn dagre_layout<N: NodeLike, E: EdgeLike>(nodes: &[&N], edges: &[&E]) -> rt::Result<Points> {
    let by_id: HashMap<&str, &N> = nodes.iter().map(|&node| (node.id(), node)).collect();
    let mut graph = Graph::new(GraphOptions { multigraph: false, ..Default::default() });
    graph.set_graph(GraphLabel {
        rankdir: Some("LR".into()),
        ranksep: Some(LAYOUT_RANK_SEP),
        nodesep: Some(LAYOUT_NODE_SEP),
        marginx: Some(0.0),
        marginy: Some(0.0),
        ..Default::default()
    });
    for &node in nodes {
        let label = NodeLabel { width: Some(LAYOUT_NODE_WIDTH), height: Some(layout_node_height(node)), ..Default::default() };
        graph.set_node(node.id(), label);
    }
    // Edges in handle order, so a block's first output (success, true, case:0) tends to sit on top; a failure edge weighs least
    // (it bends, the success path stays straight).
    let mut sorted: Vec<(&E, usize)> = edges
        .iter()
        .filter(|edge| by_id.contains_key(edge.target()) && edge.source() != edge.target())
        .filter_map(|&edge| {
            let handles = output_handles(*by_id.get(edge.source())?);
            Some((edge, handles.iter().position(|handle| handle == edge.source_handle()).unwrap_or(usize::MAX)))
        })
        .collect();
    sorted.sort_by_key(|&(_, rank)| rank);
    for (edge, _) in sorted {
        if !graph.has_edge(edge.source(), edge.target()) {
            let weight = if edge.source_handle() == "error" { 1.0 } else { 4.0 };
            graph.set_edge(edge.source(), edge.target(), EdgeLabel { weight: Some(weight), ..Default::default() });
        }
    }
    dagre::layout(&mut graph, &LayoutOptions::default())?;
    let mut out = Points::new();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    for &node in nodes {
        let (laid_x, laid_y) = graph.node(node.id()).map_or((None, None), |laid| (laid.get().x, laid.get().y));
        let x = laid_x.unwrap_or(0.0) - LAYOUT_NODE_WIDTH / 2.0;
        let y = laid_y.unwrap_or(0.0) - layout_node_height(node) / 2.0;
        out.insert(node.id().to_owned(), LayoutPoint { x, y });
        min_x = num::min(min_x, x);
        min_y = num::min(min_y, y);
    }
    for point in out.values_mut() {
        point.x -= min_x;
        point.y -= min_y;
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn boxes_overlap(a: &Area, b: &Area) -> bool {
    a.x < b.x + b.width + LAYOUT_NODE_SEP / 2.0
        && b.x < a.x + a.width + LAYOUT_NODE_SEP / 2.0
        && a.y < b.y + b.height + LAYOUT_NODE_SEP / 2.0
        && b.y < a.y + a.height + LAYOUT_NODE_SEP / 2.0
}

/// The point of a block the layout has placed (every id asked for is).
fn at(points: &Points, id: &str) -> LayoutPoint {
    points.get(id).copied().unwrap_or_default()
}

/// Options of [`auto_layout`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutoLayoutOptions {
    /// Lay out only these blocks; the whole graph when absent.
    pub only_node_ids: Option<Vec<String>>,
}

/// dagre positions for the workflow's nodes, by id (notes are never moved). With `only_node_ids`, only that subgraph is laid out
/// and it keeps its top-left corner where it was ("Tidy up" on a selection).
///
/// The success path is laid out first; each failure branch then goes one column right of the rightmost block that fails into it,
/// below the blocks it would otherwise sit among.
pub fn auto_layout<G>(workflow: &G, opts: &AutoLayoutOptions) -> rt::Result<IndexMap<String, LayoutPoint>>
where
    G: GraphLike + ?Sized,
    G::Node: LayoutNode,
{
    let only: Option<HashSet<&str>> = opts.only_node_ids.as_ref().map(|ids| ids.iter().map(String::as_str).collect());
    let nodes: Vec<&G::Node> = workflow
        .nodes()
        .iter()
        .filter(|node| node.node_type() != WorkflowNodeType::Note && only.as_ref().is_none_or(|only| only.contains(node.id())))
        .collect();
    if nodes.is_empty() {
        return Ok(Points::new());
    }
    let by_id: HashMap<&str, &G::Node> = nodes.iter().map(|&node| (node.id(), node)).collect();
    // Loop edges point back to an earlier block: ranked, they would pull it right of its own downstream.
    let edges: Vec<&G::Edge> = workflow
        .edges()
        .iter()
        .filter(|edge| {
            !is_loop_edge(*edge)
                && by_id.contains_key(edge.source())
                && by_id.contains_key(edge.target())
                && edge.source() != edge.target()
        })
        .collect();

    let failure = failure_side(&nodes, &edges);
    let main: Vec<&G::Node> = nodes.iter().copied().filter(|node| !failure.contains(node.id())).collect();
    let mut raw: Points;
    if main.is_empty() || failure.is_empty() {
        raw = dagre_layout(&nodes, &edges)?;
    } else {
        let main_edges: Vec<&G::Edge> =
            edges.iter().copied().filter(|edge| !failure.contains(edge.source()) && !failure.contains(edge.target())).collect();
        raw = dagre_layout(&main, &main_edges)?;
        let area = |point: LayoutPoint, node: &G::Node| Area {
            x: point.x,
            y: point.y,
            width: LAYOUT_NODE_WIDTH,
            height: layout_node_height(node),
        };
        let mut placed: Vec<Area> = main.iter().map(|&node| area(at(&raw, node.id()), node)).collect();

        // The failure side's connected parts, each laid out on its own.
        let mut parts: Vec<Vec<&str>> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for node in &nodes {
            if !failure.contains(node.id()) || !seen.insert(node.id()) {
                continue;
            }
            let mut part = Vec::new();
            let mut stack = vec![node.id()];
            while let Some(id) = stack.pop() {
                part.push(id);
                for edge in &edges {
                    let other = if edge.source() == id {
                        edge.target()
                    } else if edge.target() == id {
                        edge.source()
                    } else {
                        continue;
                    };
                    if failure.contains(other) && seen.insert(other) {
                        stack.push(other);
                    }
                }
            }
            parts.push(part);
        }
        let feeders = |part: &[&str]| -> IndexSet<&str> {
            let inside: HashSet<&str> = part.iter().copied().collect();
            let into = edges.iter().filter(|edge| inside.contains(edge.target()) && !failure.contains(edge.source()));
            into.map(|edge| edge.source()).collect()
        };
        let column_of = |raw: &Points, part: &[&str]| -> f64 {
            num::max(0.0, max_of(feeders(part).into_iter().map(|id| at(raw, id).x + LAYOUT_NODE_WIDTH + LAYOUT_RANK_SEP)))
        };
        sort::sort_by_num(&mut parts, |a, b| column_of(&raw, a) - column_of(&raw, b));

        let failure_edges: Vec<&G::Edge> =
            edges.iter().copied().filter(|edge| failure.contains(edge.source()) && failure.contains(edge.target())).collect();
        for part in &parts {
            let part_nodes: Vec<&G::Node> = part.iter().filter_map(|id| by_id.get(id).copied()).collect();
            let local = dagre_layout(&part_nodes, &failure_edges)?;
            let width = max_of(part_nodes.iter().map(|node| at(&local, node.id()).x)) + LAYOUT_NODE_WIDTH;
            let height = max_of(part_nodes.iter().map(|&node| at(&local, node.id()).y + layout_node_height(node)));
            let sources = feeders(part);
            let left = column_of(&raw, part);
            let from = if sources.is_empty() { left } else { min_of(sources.iter().map(|id| at(&raw, id).x)) };
            // Below every card between its leftmost feeder and its own right edge.
            let above: Vec<&Area> = placed.iter().filter(|area| area.x < left + width && area.x + area.width > from).collect();
            let mut top = if above.is_empty() {
                0.0
            } else {
                max_of(above.iter().map(|area| area.y + area.height)) + LAYOUT_NODE_SEP + FAILURE_GAP
            };
            let step = LAYOUT_NODE_HEIGHT / 2.0;
            let mut guard = 0;
            while guard < 1_000 && placed.iter().any(|area| boxes_overlap(area, &Area { x: left, y: top, width, height })) {
                top += step;
                guard += 1;
            }
            for &node in &part_nodes {
                let point = at(&local, node.id());
                let point = LayoutPoint { x: left + point.x, y: top + point.y };
                raw.insert(node.id().to_owned(), point);
                placed.push(area(point, node));
            }
        }
    }

    let min_x = min_of(raw.values().map(|point| point.x));
    let min_y = min_of(raw.values().map(|point| point.y));
    // A subgraph keeps its corner; a whole layout starts at the origin.
    let mut origin_x = 0.0;
    let mut origin_y = 0.0;
    if only.is_some() {
        origin_x = min_of(nodes.iter().map(|node| node.position().x));
        origin_y = min_of(nodes.iter().map(|node| node.position().y));
    }
    Ok(raw
        .into_iter()
        .map(|(id, point)| (id, LayoutPoint { x: snap(point.x - min_x + origin_x), y: snap(point.y - min_y + origin_y) }))
        .collect())
}

fn overlaps(a: LayoutPoint, b: LayoutPoint) -> bool {
    (a.x - b.x).abs() < LAYOUT_NODE_WIDTH + LAYOUT_NODE_SEP / 2.0 && (a.y - b.y).abs() < LAYOUT_NODE_HEIGHT + LAYOUT_NODE_SEP / 2.0
}

/// Positions for newly added nodes (`ids`), leaving every other node where it is. When nothing else has been placed the new nodes
/// get a full dagre layout; otherwise each goes one column right of a placed input (or left of a placed output, or below
/// everything), moved down until it overlaps no box. Nodes are placed in order, so a chain of new nodes extends to the right.
pub fn place_new_nodes<G, S>(workflow: &G, ids: impl IntoIterator<Item = S>) -> rt::Result<IndexMap<String, LayoutPoint>>
where
    G: GraphLike + ?Sized,
    G::Node: LayoutNode,
    S: AsRef<str>,
{
    let ids: Vec<S> = ids.into_iter().collect();
    let new_ids: HashSet<&str> = ids.iter().map(AsRef::as_ref).collect();
    // A new block goes beside its forward neighbours, never beside a block a loop edge points back to.
    let edges: Vec<&G::Edge> = workflow.edges().iter().filter(|edge| !is_loop_edge(*edge)).collect();
    let mut placed: IndexMap<&str, LayoutPoint> = IndexMap::new();
    for node in workflow.nodes() {
        if !new_ids.contains(node.id()) {
            placed.insert(node.id(), node.position());
        }
    }
    let fresh: Vec<&G::Node> = workflow.nodes().iter().filter(|node| new_ids.contains(node.id())).collect();
    if fresh.is_empty() {
        return Ok(Points::new());
    }
    if placed.is_empty() {
        let mut out = auto_layout(&GraphView::new(&fresh, &edges), &AutoLayoutOptions::default())?;
        // Notes are never laid out: stacked under the graph.
        let mut bottom = num::max(-LAYOUT_NODE_HEIGHT - LAYOUT_NODE_SEP, max_of(out.values().map(|point| point.y)));
        for node in &fresh {
            if out.contains_key(node.id()) {
                continue;
            }
            bottom = snap(bottom + LAYOUT_NODE_HEIGHT + LAYOUT_NODE_SEP);
            out.insert(node.id().to_owned(), LayoutPoint { x: 0.0, y: bottom });
        }
        return Ok(out);
    }

    let mut out = Points::new();
    let step_x = LAYOUT_NODE_WIDTH + LAYOUT_RANK_SEP;
    let step_y = LAYOUT_NODE_HEIGHT + LAYOUT_NODE_SEP;
    for node in fresh {
        let input = edges.iter().filter(|edge| edge.target() == node.id()).find_map(|edge| Some((edge, *placed.get(edge.source())?)));
        let output = edges.iter().filter(|edge| edge.source() == node.id()).find_map(|edge| placed.get(edge.target()).copied());
        let candidate = if let Some((input, from)) = input {
            // Beside what that block already feeds (the column the user made), else one column right.
            let siblings: Vec<LayoutPoint> = edges
                .iter()
                .filter(|edge| edge.source() == input.source() && edge.target() != node.id())
                .filter_map(|edge| placed.get(edge.target()).copied())
                .filter(|point| point.x > from.x)
                .collect();
            let x = if siblings.is_empty() { from.x + step_x } else { min_of(siblings.iter().map(|point| point.x)) };
            LayoutPoint { x, y: from.y }
        } else if let Some(to) = output {
            LayoutPoint { x: to.x - step_x, y: to.y }
        } else {
            LayoutPoint { x: min_of(placed.values().map(|point| point.x)), y: max_of(placed.values().map(|point| point.y)) + step_y }
        };
        let mut candidate = LayoutPoint { x: snap(candidate.x), y: snap(candidate.y) };
        let mut guard = 0;
        while guard < 10_000 && placed.values().any(|&point| overlaps(point, candidate)) {
            candidate.y = snap(candidate.y + step_y);
            guard += 1;
        }
        placed.insert(node.id(), candidate);
        out.insert(node.id().to_owned(), candidate);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "layout_test.rs"]
mod layout_test;
