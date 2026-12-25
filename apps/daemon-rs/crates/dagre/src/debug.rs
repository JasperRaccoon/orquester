//! Port of dagre/lib/debug.ts.
use crate::graphlib::{self, GraphOptions};
use crate::types::{Graph, node};
use crate::util::build_layer_matrix;
use rt_core::{Error, Result};
use serde_json::{Value, json};

/// `dagre.debug(graph)`: a laid out graph as clusters `layer0`, `layer1`, …, each layer's nodes chained in order.
pub fn debug_ordering(graph: &Graph) -> Result<graphlib::Graph<Value, Value, Value>> {
    let layers = build_layer_matrix(graph);
    let mut h = graphlib::Graph::new(GraphOptions { compound: true, multigraph: true, ..Default::default() });
    h.set_graph(json!({}));
    for v in graph.nodes() {
        h.set_node(&v, json!({ "label": &*v }));
        let rank = node(graph, &v).get().rank.map_or("undefined".to_string(), |rank| ryu_js::Buffer::new().format(rank).to_string());
        h.set_parent(&v, Some(&format!("layer{rank}")))?;
    }
    for edge in graph.edges() {
        h.set_edge_obj(&edge, json!({}))?;
    }
    for (i, layer) in layers.iter().enumerate() {
        h.set_node(&format!("layer{i}"), json!({ "rank": "same" }));
        let ids: Vec<_> = layer.iter().flatten().collect();
        if ids.is_empty() {
            return Err(Error::type_error("Reduce of empty array with no initial value"));
        }
        for pair in ids.windows(2) {
            h.set_edge(pair[0], pair[1], json!({ "style": "invis" }));
        }
    }
    Ok(h)
}
