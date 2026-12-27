//! Port of dagre/lib/normalize.ts: long edges become chains of one-rank segments through dummy nodes.
use crate::graphlib::Edge;
use crate::js::num;
use crate::types::{Dummy, EdgeLabel, Graph, NodeLabel, Point, edge, label, node};
use crate::util::add_dummy_node;
use rt_core::Result;

pub fn run(graph: &mut Graph) -> Result<()> {
    label(graph).get_mut().dummy_chains = Some(Vec::new());
    for e in graph.edges() {
        normalize_edge(graph, &e)?;
    }
    Ok(())
}

fn normalize_edge(graph: &mut Graph, e: &Edge) -> Result<()> {
    let mut v = e.v.clone();
    let mut rank = num(node(graph, &v).get().rank);
    let last = num(node(graph, &e.w).get().rank);
    let edge_label = edge(graph, e);
    let label_rank = edge_label.get().label_rank;
    if last == rank + 1.0 {
        return Ok(());
    }
    graph.remove_edge_obj(e);
    let segment = EdgeLabel { weight: edge_label.get().weight, ..Default::default() };
    let mut first = true;
    rank += 1.0;
    while rank < last {
        edge_label.get_mut().points = Some(Vec::new());
        let mut attrs = NodeLabel {
            width: Some(0.0),
            height: Some(0.0),
            edge_label: Some(edge_label.clone()),
            edge_obj: Some(e.clone()),
            rank: Some(rank),
            ..Default::default()
        };
        let mut dummy = Dummy::Edge;
        if Some(rank) == label_rank {
            let label = edge_label.get();
            attrs.width = label.width;
            attrs.height = label.height;
            attrs.labelpos = label.labelpos.clone();
            dummy = Dummy::EdgeLabel;
        }
        let id = add_dummy_node(graph, dummy, attrs, "_d");
        graph.put_edge(&v, &id, e.name.as_deref(), Some(Some(segment.clone().into())))?;
        if first {
            if let Some(chains) = &mut label(graph).get_mut().dummy_chains {
                chains.push(id.clone());
            }
        }
        first = false;
        v = id;
        rank += 1.0;
    }
    graph.put_edge(&v, &e.w, e.name.as_deref(), Some(Some(segment.into())))?;
    Ok(())
}

/// Puts the long edges back, their points where the dummies ended up.
pub fn undo(graph: &mut Graph) -> Result<()> {
    let chains = label(graph).get().dummy_chains.clone().unwrap_or_default();
    for mut v in chains {
        let mut current = node(graph, &v);
        let (Some(original), Some(edge_obj)) = (current.get().edge_label.clone(), current.get().edge_obj.clone()) else { continue };
        graph.set_edge_obj(&edge_obj, original.clone())?;
        loop {
            let label = current.get().clone();
            let Some(dummy) = label.dummy else { break };
            let next = graph.successors(&v).and_then(|s| s.first().cloned());
            graph.remove_node(&v);
            let mut original = original.get_mut();
            original.points.get_or_insert_default().push(Point { x: num(label.x), y: num(label.y) });
            if dummy == Dummy::EdgeLabel {
                original.x = label.x;
                original.y = label.y;
                original.width = label.width;
                original.height = label.height;
            }
            let Some(next) = next else { break };
            v = next;
            current = node(graph, &v);
        }
    }
    Ok(())
}
