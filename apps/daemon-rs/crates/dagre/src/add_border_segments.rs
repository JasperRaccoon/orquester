//! Port of dagre/lib/add-border-segments.ts: a left and a right border node per rank of each cluster.
use crate::graphlib::GRAPH_NODE;
use crate::js::{Name, num};
use crate::types::{BorderSide, Dummy, EdgeLabel, Graph, NodeLabel, node};
use crate::util::add_dummy_node;
use rt_core::Result;
use std::collections::BTreeMap;

pub fn add_border_segments(graph: &mut Graph) -> Result<()> {
    for v in graph.children(GRAPH_NODE) {
        dfs(graph, &v)?;
    }
    Ok(())
}

fn dfs(graph: &mut Graph, v: &Name) -> Result<()> {
    for child in graph.children(v) {
        dfs(graph, &child)?;
    }
    let label = node(graph, v);
    let (Some(min), max) = (label.get().min_rank, num(label.get().max_rank) + 1.0) else { return Ok(()) };
    let (mut left, mut right) = (BTreeMap::new(), BTreeMap::new());
    let mut rank = min;
    while rank < max {
        add_border_node(graph, BorderSide::Left, "_bl", v, &mut left, rank)?;
        add_border_node(graph, BorderSide::Right, "_br", v, &mut right, rank)?;
        rank += 1.0;
    }
    let mut label = label.get_mut();
    label.border_left = Some(left);
    label.border_right = Some(right);
    Ok(())
}

fn add_border_node(graph: &mut Graph, side: BorderSide, prefix: &str, cluster: &Name, borders: &mut BTreeMap<i64, Name>, rank: f64) -> Result<()> {
    let label = NodeLabel { width: Some(0.0), height: Some(0.0), rank: Some(rank), border_type: Some(side), ..Default::default() };
    let current = add_dummy_node(graph, Dummy::Border, label, prefix);
    graph.set_parent(&current, Some(cluster))?;
    if let Some(previous) = borders.get(&(rank as i64 - 1)) {
        graph.set_edge(previous, &current, EdgeLabel { weight: Some(1.0), ..Default::default() });
    }
    borders.insert(rank as i64, current);
    Ok(())
}
