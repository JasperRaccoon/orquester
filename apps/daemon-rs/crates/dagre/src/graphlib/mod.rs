//! Literal port of `@dagrejs/graphlib` 4.0.5.
pub mod alg;
mod graph;
pub mod json;
mod priority_queue;

pub use graph::{Edge, GRAPH_NODE, Graph, GraphOptions};
pub use priority_queue::PriorityQueue;

/// graphlib's own version.
pub const VERSION: &str = "4.0.5";
