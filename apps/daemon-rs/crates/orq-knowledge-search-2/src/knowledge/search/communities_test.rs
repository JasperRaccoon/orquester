//! Port of apps/daemon/src/knowledge/search/communities.test.ts
use super::{WeightedEdge, communities};
use indexmap::IndexMap;
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptPause;
use rt::Deferred;
use std::cell::Cell;
use std::rc::Rc;

fn edge(a: usize, b: usize, weight: f64) -> WeightedEdge {
    WeightedEdge { a, b, weight }
}

/// Every pair of `nodes`, at `weight`.
fn clique(nodes: &[usize], weight: f64) -> Vec<WeightedEdge> {
    let mut out = Vec::new();
    for (i, a) in nodes.iter().enumerate() {
        for b in &nodes[i + 1..] {
            out.push(edge(*a, *b, weight));
        }
    }
    out
}

fn groups_of(labels: &[usize]) -> Vec<Vec<usize>> {
    let mut groups: IndexMap<usize, Vec<usize>> = IndexMap::new();
    for (node, label) in labels.iter().enumerate() {
        groups.entry(*label).or_default().push(node);
    }
    groups.into_values().collect()
}

/// two dense groups joined by a weak link are two communities, numbered by their first node
#[rt::test]
async fn two_dense_groups_joined_by_a_weak_link_are_two_communities() {
    let edges = [clique(&[0, 2, 4, 6], 1.0), clique(&[1, 3, 5, 7], 0.8), vec![edge(6, 7, 0.1)]].concat();
    assert_eq!(communities(8, &edges, None).await, [0, 1, 0, 1, 0, 1, 0, 1]);
}

/// a ring of six cliques is six communities, not one
#[rt::test]
async fn a_ring_of_six_cliques_is_six_communities() {
    let mut edges = Vec::new();
    for c in 0..6 {
        edges.extend(clique(&[c * 5, c * 5 + 1, c * 5 + 2, c * 5 + 3, c * 5 + 4], 0.5));
        edges.push(edge(c * 5, ((c + 1) % 6) * 5 + 1, 0.5));
    }
    let groups = groups_of(&communities(30, &edges, None).await);
    let expected: Vec<Vec<usize>> = (0..6).map(|c| (c * 5..c * 5 + 5).collect()).collect();
    assert_eq!(groups, expected);
}

/// a lone tight group stays whole
#[rt::test]
async fn a_lone_tight_group_stays_whole() {
    assert_eq!(communities(3, &clique(&[0, 1, 2], 0.9), None).await, [0, 0, 0]);
    let uneven = [edge(0, 1, 0.86), edge(0, 2, 0.78), edge(1, 2, 0.67)];
    assert_eq!(communities(3, &uneven, None).await, [0, 0, 0]);
}

/// nodes without a positive edge are alone; no nodes, no communities
#[rt::test]
async fn nodes_without_a_positive_edge_are_alone() {
    let edges = [clique(&[1, 2, 3], 1.0), vec![edge(0, 4, 0.0), edge(4, 5, -1.0), edge(5, 5, 1.0)]].concat();
    assert_eq!(communities(6, &edges, None).await, [0, 1, 1, 1, 2, 3]);
    assert_eq!(communities(3, &[], None).await, [0, 1, 2]);
    assert_eq!(communities(0, &[], None).await, Vec::<usize>::new());
}

/// deterministic: the same graph, its edges in any order, gives the same communities
#[rt::test]
async fn deterministic_whatever_the_order_of_the_edges() {
    let mut seed: u32 = 11;
    let mut random = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(seed) / 2f64.powi(32)
    };
    // 60 nodes in 6 noisy groups (node i in group i % 6), plus weak links across.
    let mut edges = Vec::new();
    for a in 0..60 {
        for b in a + 1..60 {
            let same = a % 6 == b % 6;
            if random() < if same { 0.6 } else { 0.05 } {
                let weight = if same { 0.3 + random() * 0.5 } else { random() * 0.2 };
                edges.push(edge(a, b, weight));
            }
        }
    }
    let first = communities(60, &edges, None).await;
    // The same edges shuffled, about half of them with their ends swapped.
    let mut keyed: Vec<(WeightedEdge, f64)> = edges.iter().map(|edge| (*edge, random())).collect();
    keyed.sort_by(|x, y| x.1.total_cmp(&y.1));
    let shuffled: Vec<WeightedEdge> = keyed.into_iter().map(|(e, _)| if random() < 0.5 { e } else { edge(e.b, e.a, e.weight) }).collect();
    assert_eq!(communities(60, &shuffled, None).await, first);
    assert_eq!(communities(60, &edges, None).await, first);
    let expected: Vec<Vec<usize>> = (0..6).map(|g| (0..10).map(|i| g + i * 6).collect()).collect();
    assert_eq!(groups_of(&first), expected);
}

/// awaits the pause between passes
#[rt::test]
async fn awaits_the_pause_between_passes() {
    let entered = Deferred::<()>::new();
    let release = Deferred::<()>::new();
    let finished = Rc::new(Cell::new(false));
    let edges = [clique(&[0, 1, 2, 3], 1.0), clique(&[4, 5, 6, 7], 1.0), vec![edge(3, 4, 0.1)]].concat();
    let pause: ConceptPause = Rc::new({
        let (entered, release) = (entered.clone(), release.clone());
        move || {
            entered.resolve(());
            Box::pin(release.promise())
        }
    });
    let result = rt::spawn({
        let finished = finished.clone();
        async move {
            let labels = communities(8, &edges, Some(&pause)).await;
            finished.set(true);
            labels
        }
    });
    entered.promise().await;
    rt::promise::tick().await;
    assert!(!finished.get(), "clustering waits for the caller's pause");
    release.resolve(());
    assert_eq!(result.await, [0, 0, 0, 0, 1, 1, 1, 1]);
}
