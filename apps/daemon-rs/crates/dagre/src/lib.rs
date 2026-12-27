//! Literal port of `@dagrejs/dagre` 3.1.1 with its `@dagrejs/graphlib` 4.0.5 (MIT, © Chris Pettitt; see LICENSE).
//! A layout gives the same numbers as the JS one, down to the last bit.
//!
//! - Results can depend on the ids dagre makes up for its dummies ("_d12"), whose counter is per thread here, per
//!   process in JS.
//! - As in JS, `acyclicer: "greedy"` with weights of 0 can run forever. Fractional weights that would do so in its
//!   queue are an error instead.
//! - Not matched: a `minlen` that is no multiple of 0.5 (the JS then keys its layers by fractions), and node ids that
//!   are names of `Object.prototype` ("toString").
//!
//! ```
//! use dagre::{EdgeLabel, Graph, GraphLabel, GraphOptions, LayoutOptions, NodeLabel};
//! let mut graph = Graph::new(GraphOptions { multigraph: false, ..Default::default() });
//! graph.set_graph(GraphLabel { rankdir: Some("LR".into()), ranksep: Some(112.0), ..Default::default() });
//! graph.set_node("a", NodeLabel { width: Some(240.0), height: Some(96.0), ..Default::default() });
//! graph.set_node("b", NodeLabel { width: Some(240.0), height: Some(96.0), ..Default::default() });
//! if !graph.has_edge("a", "b") {
//!     graph.set_edge("a", "b", EdgeLabel { weight: Some(4.0), ..Default::default() });
//! }
//! dagre::layout(&mut graph, &LayoutOptions::default())?;
//! assert_eq!(graph.node("b").and_then(|n| n.get().x), Some(472.0));
//! # Ok::<(), rt_core::Error>(())
//! ```
mod acyclic;
mod add_border_segments;
mod coordinate_system;
mod debug;
pub mod graphlib;
mod greedy_fas;
pub mod js;
mod layout;
mod nesting_graph;
mod normalize;
mod order;
mod parent_dummy_chains;
mod position;
mod rank;
mod types;
pub mod util;

pub use debug::debug_ordering;
pub use graphlib::{Edge, GraphOptions};
pub use js::Name;
pub use layout::layout;
#[doc(hidden)]
pub use types::BorderSide;
pub use types::{CustomOrder, Dummy, EdgeLabel, Graph, GraphLabel, LayoutOptions, NodeLabel, OrderConstraint, Point, Ranker, Shared};

/// dagre's own version.
pub const VERSION: &str = "3.1.1";
