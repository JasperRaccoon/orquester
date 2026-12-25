//! Port of dagre/lib/rank/index.ts.
mod feasible_tree;
mod network_simplex;
mod util;

use crate::types::{Graph, Ranker, label};
use rt_core::Result;

/// Gives each node a rank that respects the edges' `minlen`.
pub fn rank(graph: &mut Graph) -> Result<()> {
    let ranker = label(graph).get().ranker.clone();
    match ranker {
        Some(Ranker::With(f)) => f(graph),
        Some(Ranker::Named(name)) if name == "none" => Ok(()),
        Some(Ranker::Named(name)) if name == "longest-path" => util::longest_path(graph),
        Some(Ranker::Named(name)) if name == "tight-tree" => {
            util::longest_path(graph)?;
            feasible_tree::feasible_tree(graph).map(|_| ())
        }
        _ => network_simplex::network_simplex(graph),
    }
}
