//! Port of apps/daemon/src/knowledge/search/communities.ts
//!
//! Communities of an undirected weighted graph by modularity (Louvain: local moving, then aggregation, repeated until nothing moves), made
//! deterministic — nodes are visited in index order, a node stays put unless another community is strictly better, and ties between other
//! communities go to the lowest id — so the same graph always gives the same communities. A last pass splits any community that is not connected
//! (Louvain can leave one) into its components.
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptPause;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WeightedEdge {
    pub a: usize,
    pub b: usize,
    /// Positive; an edge with weight ≤ 0 is ignored.
    pub weight: f64,
}

/// Gains closer than this are ties (floating-point noise must not decide a move).
const EPSILON: f64 = 1e-12;
/// Local-moving passes per level; Louvain settles in far fewer.
const MAX_PASSES: usize = 64;

/// Each of the `n` nodes' community, numbered 0.. by its first node; nodes without a positive edge are alone. Edges may come in any order and
/// repeat a pair (their weights add up). `pause` is awaited between passes (the caller's event-loop yield; `None`: no yield).
pub async fn communities(n: usize, edges: &[WeightedEdge], pause: Option<&ConceptPause>) -> Vec<usize> {
    todo!()
}
