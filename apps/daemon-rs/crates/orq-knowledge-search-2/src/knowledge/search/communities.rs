//! Port of apps/daemon/src/knowledge/search/communities.ts
//!
//! Communities of an undirected weighted graph by modularity (Louvain: local moving, then aggregation, repeated until nothing moves), made
//! deterministic — nodes are visited in index order, a node stays put unless another community is strictly better, and ties between other
//! communities go to the lowest id — so the same graph always gives the same communities. A last pass splits any community that is not connected
//! (Louvain can leave one) into its components.
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptPause;
use std::collections::HashMap;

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

/// One level's graph in adjacency (CSR) form; self-loop weights are kept apart.
struct Level {
    n: usize,
    offsets: Vec<usize>,
    targets: Vec<usize>,
    weights: Vec<f64>,
    self_loops: Vec<f64>,
    /// Weighted degree: Σ incident weights + 2 · self-loop.
    degree: Vec<f64>,
}

fn build_level(n: usize, pairs: &HashMap<usize, f64>, self_loops: Vec<f64>) -> Level {
    let mut sorted: Vec<(usize, f64)> = pairs.iter().map(|(key, weight)| (*key, *weight)).collect();
    sorted.sort_unstable_by_key(|(key, _)| *key);
    let mut offsets = vec![0; n + 1];
    for (key, _) in &sorted {
        offsets[key / n + 1] += 1;
        offsets[key % n + 1] += 1;
    }
    for i in 0..n {
        offsets[i + 1] += offsets[i];
    }
    let mut fill = offsets.clone();
    let mut targets = vec![0; sorted.len() * 2];
    let mut weights = vec![0.0; sorted.len() * 2];
    let mut degree: Vec<f64> = self_loops.iter().map(|weight| 2.0 * weight).collect();
    for (key, w) in sorted {
        let (a, b) = (key / n, key % n);
        for (from, to) in [(a, b), (b, a)] {
            targets[fill[from]] = to;
            weights[fill[from]] = w;
            fill[from] += 1;
            degree[from] += w;
        }
    }
    Level { n, offsets, targets, weights, self_loops, degree }
}

async fn pass_done(pause: Option<&ConceptPause>) {
    if let Some(pause) = pause {
        pause().await;
    }
}

/// Moves nodes between communities while modularity rises; true when any node moved. Moving u into community c gains w(u, c) − deg(u)·Σdeg(c) / 2m
/// (up to a common factor), with u taken out first.
async fn local_moving(level: &Level, community: &mut [usize], total: f64, pause: Option<&ConceptPause>) -> bool {
    let Level { n, offsets, targets, weights, degree, .. } = level;
    // Σ degree per community (each node starts alone).
    let mut sum = degree.clone();
    // -1: not a neighbouring community of the node at hand.
    let mut to_community = vec![-1.0; *n];
    let mut touched: Vec<usize> = Vec::with_capacity(*n);
    let mut moved_any = false;
    for _ in 0..MAX_PASSES {
        let mut moved = false;
        for u in 0..*n {
            let own = community[u];
            let ku = degree[u];
            touched.clear();
            to_community[own] = 0.0;
            touched.push(own);
            for e in offsets[u]..offsets[u + 1] {
                let c = community[targets[e]];
                if to_community[c] == -1.0 {
                    to_community[c] = 0.0;
                    touched.push(c);
                }
                to_community[c] += weights[e];
            }
            sum[own] -= ku;
            let mut best = own;
            let mut best_gain = to_community[own] - (ku * sum[own]) / total;
            for &c in &touched[1..] {
                let gain = to_community[c] - (ku * sum[c]) / total;
                if gain > best_gain + EPSILON || (best != own && gain > best_gain - EPSILON && c < best) {
                    best = c;
                    best_gain = gain;
                }
            }
            sum[best] += ku;
            if best != own {
                community[u] = best;
                moved = true;
            }
            for &c in &touched {
                to_community[c] = -1.0;
            }
        }
        if !moved {
            break;
        }
        moved_any = true;
        pass_done(pause).await;
    }
    moved_any
}

/// Renumbers labels 0.. in order of first appearance; returns the count.
fn renumber(labels: &mut [usize]) -> usize {
    let mut ids: HashMap<usize, usize> = HashMap::new();
    for label in labels {
        let next = ids.len();
        *label = *ids.entry(*label).or_insert(next);
    }
    ids.len()
}

/// Each of the `n` nodes' community, numbered 0.. by its first node; nodes without a positive edge are alone. Edges may come in any order and
/// repeat a pair (their weights add up). `pause` is awaited between passes (the caller's event-loop yield; `None`: no yield).
pub async fn communities(n: usize, edges: &[WeightedEdge], pause: Option<&ConceptPause>) -> Vec<usize> {
    let mut membership: Vec<usize> = (0..n).collect();
    if n == 0 {
        return membership;
    }

    let mut pairs: HashMap<usize, f64> = HashMap::new();
    for &WeightedEdge { a, b, weight } in edges {
        if weight.is_nan() || weight <= 0.0 || a == b {
            continue;
        }
        let key = if a < b { a * n + b } else { b * n + a };
        *pairs.entry(key).or_insert(0.0) += weight;
    }
    let base = build_level(n, &pairs, vec![0.0; n]);
    let total = base.degree.iter().fold(0.0, |total, degree| total + degree);
    if total == 0.0 {
        return membership;
    }

    let mut aggregated: Option<Level> = None;
    loop {
        let level = aggregated.as_ref().unwrap_or(&base);
        let mut community: Vec<usize> = (0..level.n).collect();
        if !local_moving(level, &mut community, total, pause).await {
            break;
        }
        let count = renumber(&mut community);
        for own in &mut membership {
            *own = community[*own];
        }
        if count == level.n {
            break;
        }
        // Aggregate: one node per community, edges summed, inner edges as self-loops.
        let mut next: HashMap<usize, f64> = HashMap::new();
        let mut self_loops = vec![0.0; count];
        for u in 0..level.n {
            let cu = community[u];
            self_loops[cu] += level.self_loops[u];
            for e in level.offsets[u]..level.offsets[u + 1] {
                let v = level.targets[e];
                if v < u {
                    continue; // each edge once
                }
                let cv = community[v];
                let w = level.weights[e];
                if cu == cv {
                    self_loops[cu] += w;
                } else {
                    let key = if cu < cv { cu * count + cv } else { cv * count + cu };
                    *next.entry(key).or_insert(0.0) += w;
                }
            }
        }
        aggregated = Some(build_level(count, &next, self_loops));
        pass_done(pause).await;
    }

    // Connected parts of each community (on the original graph), numbered by first node.
    let mut out: Vec<Option<usize>> = vec![None; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut id = 0;
    for start in 0..n {
        if out[start].is_some() {
            continue;
        }
        out[start] = Some(id);
        stack.push(start);
        while let Some(u) = stack.pop() {
            for &v in &base.targets[base.offsets[u]..base.offsets[u + 1]] {
                if out[v].is_none() && membership[v] == membership[u] {
                    out[v] = Some(id);
                    stack.push(v);
                }
            }
        }
        id += 1;
    }
    out.into_iter().flatten().collect()
}

#[cfg(test)]
#[path = "communities_test.rs"]
mod communities_test;
