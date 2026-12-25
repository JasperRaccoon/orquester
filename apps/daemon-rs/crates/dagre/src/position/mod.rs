//! Port of dagre/lib/position/index.ts.
mod bk;

use crate::js::num;
use crate::types::{Graph, label, node};
use crate::util::{as_non_compound_graph, build_layer_matrix};
use rt_core::Result;

pub fn position(graph: &Graph, core_path: Option<&[String]>) -> Result<()> {
    let graph = as_non_compound_graph(graph)?;
    position_y(&graph);
    for (v, x) in bk::position_x(&graph, core_path)? {
        node(&graph, &v).get_mut().x = Some(x);
    }
    Ok(())
}

fn position_y(graph: &Graph) {
    let label = label(graph);
    let label = label.get();
    let rank_sep = num(label.ranksep);
    let mut previous = 0.0;
    for layer in build_layer_matrix(graph) {
        let nodes: Vec<_> = layer.iter().flatten().map(|v| node(graph, v)).collect();
        let max_height = nodes.iter().fold(0.0, |acc, node| {
            let height = node.get().height.unwrap_or(0.0);
            if acc > height { acc } else { height }
        });
        for node in nodes {
            let mut node = node.get_mut();
            node.y = Some(match label.rankalign.as_deref() {
                Some("top") => previous + num(node.height) / 2.0,
                Some("bottom") => previous + max_height - num(node.height) / 2.0,
                _ => previous + max_height / 2.0,
            });
        }
        previous += max_height + rank_sep;
    }
}
