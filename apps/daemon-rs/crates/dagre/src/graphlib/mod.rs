//! Literal port of `@dagrejs/graphlib` 4.0.5.
pub mod alg;
mod graph;
pub mod json;

pub use graph::{Edge, GRAPH_NODE, Graph, GraphOptions};

/// graphlib's own version.
pub const VERSION: &str = "4.0.5";
