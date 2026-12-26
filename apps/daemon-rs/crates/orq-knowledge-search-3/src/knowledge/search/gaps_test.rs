//! Port of apps/daemon/src/knowledge/search/gaps.test.ts
use super::super::test_kit::strings;
use super::*;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{FakeVectorIndex, around, axis};
use std::cell::RefCell;
use std::collections::HashMap;

const DIMS: usize = 8;

struct Setup {
    index: FakeVectorIndex,
    concepts: HashMap<String, IndexSet<String>>,
}
impl Setup {
    fn new(vectors: impl IntoIterator<Item = (String, Vec<f32>, &'static [&'static str])>) -> Self {
        let index = FakeVectorIndex::new();
        let mut concepts = HashMap::new();
        for (id, vector, linked) in vectors {
            index.set(&id, [vector]);
            concepts.insert(id, linked.iter().map(|concept| (*concept).to_owned()).collect());
        }
        Self { index, concepts }
    }
    async fn gaps(&self, ids: &[&str], minimum: f64, limit: usize, exclude: Option<&dyn Fn(&str, &str) -> bool>) -> Vec<KnowledgeLinkGapPair> {
        let concepts_of = |id: &str| self.concepts.get(id).cloned().unwrap_or_default();
        let (ids, index) = (strings(ids), &self.index);
        find_link_gaps(FindLinkGapsOptions { ids: &ids, index, concepts_of: &concepts_of, minimum, limit, exclude, neighbours: None, related: None }).await
    }
}

fn setup() -> Setup {
    Setup::new([
        ("ke_a".to_owned(), axis(DIMS, 0), &["tactic-x"] as &[_]),
        ("ke_b".to_owned(), around(DIMS, 0, 1, 0.95), &["tool-y"]), // close to a, shares nothing: a gap
        ("ke_c".to_owned(), around(DIMS, 0, 2, 0.9), &["tactic-x"]), // close to a, shares tactic-x: no gap
        ("ke_d".to_owned(), axis(DIMS, 3), &["tool-y"]),            // far from everything
        ("ke_e".to_owned(), around(DIMS, 0, 4, 0.97), &[]),         // not linked yet: never a gap
    ])
}

const ALL: [&str; 5] = ["ke_a", "ke_b", "ke_c", "ke_d", "ke_e"];

fn pairs(gaps: &[KnowledgeLinkGapPair]) -> Vec<(&str, &str)> {
    gaps.iter().map(|gap| (gap.a.as_str(), gap.b.as_str())).collect()
}

/// pairs close in meaning that share no concept, closest first; unlinked and far entries never count
#[rt::test]
async fn pairs_close_in_meaning_that_share_no_concept() {
    let gaps = setup().gaps(&ALL, 0.85, 10, None).await;
    assert_eq!(pairs(&gaps), [("ke_a", "ke_b"), ("ke_b", "ke_c")]);
    assert!(gaps[0].similarity >= gaps[1].similarity);
    assert!(gaps.iter().all(|gap| gap.a < gap.b));
}

/// exclude leaves pairs out before the limit applies
#[rt::test]
async fn exclude_leaves_pairs_out_before_the_limit() {
    let seen: RefCell<Vec<(String, String)>> = RefCell::default();
    let exclude = |a: &str, b: &str| {
        seen.borrow_mut().push((a.to_owned(), b.to_owned()));
        a == "ke_a" && b == "ke_b"
    };
    let next = setup().gaps(&ALL, 0.85, 1, Some(&exclude)).await;
    assert_eq!(pairs(&next), [("ke_b", "ke_c")], "the closest pair is excluded, so the next one fills the limit");
    assert!(seen.borrow().iter().all(|(a, b)| a < b), "asked with sorted ids");
}

/// scoped ids, the limit and the threshold are honoured
#[rt::test]
async fn scoped_ids_the_limit_and_the_threshold() {
    let setup = setup();
    assert!(setup.gaps(&["ke_a", "ke_c", "ke_d"], 0.85, 10, None).await.is_empty());
    assert_eq!(setup.gaps(&["ke_a", "ke_b", "ke_c"], 0.85, 1, None).await.len(), 1);
    assert!(setup.gaps(&["ke_a", "ke_b", "ke_c"], 0.999, 10, None).await.is_empty());
}

/// a hub close to everything is no gap with each of its neighbours; two entries as close as their usual neighbours are
#[rt::test]
async fn a_hub_is_no_gap_with_each_of_its_neighbours() {
    let vector = |parts: &[(usize, f64)]| -> Vec<f32> {
        let mut out = vec![0.0_f32; 32];
        for (dim, value) in parts {
            out[*dim] = *value as f32;
        }
        let norm = out.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
        out.iter().map(|x| (f64::from(*x) / norm) as f32).collect()
    };
    // Ten entries on one topic (0.97 apart), linked to it; a long guide near all of them (0.89) linked to something else; two short posts close to each
    // other (0.92) and to nothing else.
    let mut entries: Vec<(String, Vec<f32>, &[&str])> =
        (1..=10).map(|i| (format!("ke_g{i}"), vector(&[(0, 1.0), (i, 0.18)]), &["topic"] as &[_])).collect();
    entries.push(("ke_hub".to_owned(), vector(&[(0, 1.0), (20, 0.48)]), &["guide"]));
    entries.push(("ke_p".to_owned(), vector(&[(25, 1.0), (26, 0.3)]), &["sim swap"]));
    entries.push(("ke_q".to_owned(), vector(&[(25, 1.0), (27, 0.3)]), &["esim"]));
    let ids: Vec<String> = entries.iter().map(|(id, ..)| id.clone()).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let gaps = Setup::new(entries).gaps(&ids, 0.85, 50, None).await;
    assert_eq!(pairs(&gaps), [("ke_p", "ke_q")]);
}

/// link gaps compare concepts by name: one thing extracted under two types links its entries
#[test]
fn link_gaps_compare_concepts_by_name() {
    assert_eq!(link_gap_concept_key("App  Store"), link_gap_concept_key("app store"));
    assert_eq!(link_gap_concept_key("Café"), link_gap_concept_key("cafe"));
    assert_ne!(link_gap_concept_key("App Store"), link_gap_concept_key("Play Store"));
}
