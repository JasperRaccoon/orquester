//! Port of dagre/lib/coordinate-system.ts: the layout runs top to bottom, whatever `rankdir` says.
use crate::types::{Graph, edge, label, node};

fn rank_dir(graph: &Graph) -> String {
    label(graph).get().rankdir.as_deref().unwrap_or("").to_lowercase()
}

pub fn adjust(graph: &Graph) {
    if matches!(rank_dir(graph).as_str(), "lr" | "rl") {
        swap_width_height(graph);
    }
}

pub fn undo(graph: &Graph) {
    let dir = rank_dir(graph);
    if matches!(dir.as_str(), "bt" | "rl") {
        reverse_y(graph);
    }
    if matches!(dir.as_str(), "lr" | "rl") {
        swap_xy(graph);
        swap_width_height(graph);
    }
}

fn swap_width_height(graph: &Graph) {
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = &mut *label.get_mut();
        std::mem::swap(&mut label.width, &mut label.height);
    }
    for e in graph.edges() {
        let label = edge(graph, &e);
        let label = &mut *label.get_mut();
        std::mem::swap(&mut label.width, &mut label.height);
    }
}

fn reverse_y(graph: &Graph) {
    for v in graph.nodes() {
        let label = node(graph, &v);
        let mut label = label.get_mut();
        label.y = label.y.map(|y| -y);
    }
    for e in graph.edges() {
        let label = edge(graph, &e);
        let mut label = label.get_mut();
        for point in label.points.iter_mut().flatten() {
            point.y = -point.y;
        }
        label.y = label.y.map(|y| -y);
    }
}

fn swap_xy(graph: &Graph) {
    for v in graph.nodes() {
        let label = node(graph, &v);
        let label = &mut *label.get_mut();
        std::mem::swap(&mut label.x, &mut label.y);
    }
    for e in graph.edges() {
        let label = edge(graph, &e);
        let label = &mut *label.get_mut();
        for point in label.points.iter_mut().flatten() {
            std::mem::swap(&mut point.x, &mut point.y);
        }
        std::mem::swap(&mut label.x, &mut label.y);
    }
}
