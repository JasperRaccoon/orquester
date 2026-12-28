//! Port of apps/daemon/src/knowledge/search/similarity.test.ts
use super::test_fakes::{edge, work_clock};
use super::test_kit::{DIMS, Setup, files_of, ke, on, only, setup, short, sorted, strings, typed};
use orq_api_5::api_pkg::{
    KnowledgeClusterRef, KnowledgeConceptPair, KnowledgeConceptRef, KnowledgeContradictionSource, KnowledgeDisagreement, KnowledgeEntryMeta,
    KnowledgeNovelty, KnowledgeRelatedReason, KnowledgeSimilarEntry, KnowledgeSimilarityCluster, KnowledgeSimilarityEdge,
    KnowledgeSimilarityGraphResponse, KnowledgeSimilarityGraphTotals, KnowledgeSimilarityNode, KnowledgeVisibility,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheckVerdict, KnowledgeVectorThresholds};
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{around, axis};
use orq_knowledge_search_1::knowledge::search::same_question::SameQuestionConcept;
use orq_knowledge_search_1::knowledge::search::visibility::KnowledgeScope;
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeEntrySimilarity, KnowledgeSimilarityGraphOptions};
use rt::json::{self, Value};
use std::rc::Rc;

// Thresholds of the fake index: minimum 0.3, good 0.5, strong 0.7, duplicate 0.9.

/// The shared text of the fixtures' bodies.
const COMMON_BODY: &str =
    "Write one comparison page per competitor, with an honest table of prices and features, and link it from the pricing page.";
const GUIDE: &str = "Buy a used iPhone, factory reset it, set the region to the United States, then warm the account up for two days before you post anything.";

type Meta = KnowledgeEntryMeta;
impl Setup {
    /// Save an entry whose title is its name. Every body is a near-copy of the others (only the name differs): meaning decides what is a duplicate,
    /// unless a test writes its own body.
    fn put(&self, name: &str, collections: &[&str], extra: impl FnOnce(&mut Meta)) {
        self.write(name, collections, extra, &format!("{COMMON_BODY} {name}"));
    }
    fn write(&self, name: &str, collections: &[&str], extra: impl FnOnce(&mut Meta), body: &str) {
        let change = |meta: &mut Meta| {
            meta.title = name.into();
            extra(meta);
        };
        self.store.put(&ke(name), body, collections, change, true);
    }
    /// Save entries that are not in a collection of their own choosing: SEO, no extras.
    fn put_all(&self, names: &[&str]) {
        for name in names {
            self.put(name, &["kc_seo"], |_| {});
        }
    }
    /// Unit vectors at this cosine to axis 0, each leaning towards its own axis.
    fn near(&self, vectors: &[(&str, usize, f64)]) {
        for (name, side, cos) in vectors {
            self.set(name, around(DIMS, 0, *side, *cos));
        }
    }
    fn entry(&self, name: &str, scope: &KnowledgeScope) -> KnowledgeEntrySimilarity {
        self.similarity.for_entry(&ke(name), scope)
    }
    async fn draw(&self, k: Option<i64>, limit: Option<i64>, scope: &KnowledgeScope) -> KnowledgeSimilarityGraphResponse {
        self.similarity.graph(KnowledgeSimilarityGraphOptions { k, limit }, scope).await
    }
    fn novelty(&self, name: &str, scope: &KnowledgeScope) -> KnowledgeNovelty {
        self.similarity.novelty(&ke(name), scope).unwrap()
    }
    /// The names of P1's new concepts.
    fn new_names(&self, scope: &KnowledgeScope) -> Vec<String> {
        self.novelty("p1", scope).new_concepts.into_iter().map(|concept| concept.name).collect()
    }
    /// Save an entry again with another title or collection, at the moment it was saved first.
    fn resave(&self, name: &str, collection: &str, title: &str) {
        let saved_at = self.store.entries.borrow()[&ke(name)].meta.saved_at.clone();
        let change = |meta: &mut Meta| {
            meta.title = title.into();
            meta.saved_at = saved_at;
        };
        self.store.put(&ke(name), &format!("body {name}"), &[collection], change, true);
    }
}

fn concept(id: &str, name: &str, r#type: &str) -> KnowledgeConceptRef {
    KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: r#type.into() }
}
fn meaning(similarity: f64) -> KnowledgeRelatedReason {
    KnowledgeRelatedReason::Meaning { similarity }
}
fn author(value: &str) -> KnowledgeRelatedReason {
    KnowledgeRelatedReason::Author { value: value.into() }
}
fn concepts(concepts: &[KnowledgeConceptRef], shared: i64, distinctive: Option<&[KnowledgeConceptRef]>) -> KnowledgeRelatedReason {
    KnowledgeRelatedReason::Concepts { concepts: concepts.to_vec(), shared, distinctive: distinctive.map(<[_]>::to_vec) }
}
fn disagrees(source: KnowledgeContradictionSource, pairs: &[KnowledgeConceptPair], note: Option<&str>) -> KnowledgeRelatedReason {
    KnowledgeRelatedReason::Contradicts { source, pairs: pairs.to_vec(), note: note.map(Into::into) }
}
fn is_contradiction(reason: &KnowledgeRelatedReason) -> bool {
    matches!(reason, KnowledgeRelatedReason::Contradicts { .. })
}
/// The listed entries, by short name.
fn names(list: &[KnowledgeSimilarEntry]) -> Vec<&str> {
    list.iter().map(|item| short(&item.entry.id)).collect()
}
fn find<'a>(list: &'a [KnowledgeSimilarEntry], name: &str) -> &'a KnowledgeSimilarEntry {
    list.iter().find(|item| item.entry.id == ke(name)).unwrap_or_else(|| panic!("{name} is not listed"))
}
fn labels(graph: &KnowledgeSimilarityGraphResponse) -> Vec<Option<&str>> {
    graph.clusters.iter().map(|cluster| cluster.label.as_deref()).collect()
}
fn drawn(graph: &KnowledgeSimilarityGraphResponse) -> Vec<&str> {
    graph.nodes.iter().map(|node| short(&node.id)).collect()
}
fn node_of<'a>(graph: &'a KnowledgeSimilarityGraphResponse, id: &str) -> &'a KnowledgeSimilarityNode {
    graph.nodes.iter().find(|node| node.id == id).unwrap_or_else(|| panic!("{id} is not drawn"))
}
fn cluster(label: &str, size: i64) -> Option<KnowledgeClusterRef> {
    Some(KnowledgeClusterRef { label: Some(label.into()), size })
}

/// A: the entry. B, C by meaning; D hidden from SEO but a duplicate; E, F by concepts; F, G, H by author.
async fn fixture() -> Setup {
    let s = setup();
    let om = |meta: &mut Meta| meta.handle = Some("om".into());
    s.put("a", &["kc_seo"], om);
    s.put_all(&["b", "c"]);
    s.put("d", &["kc_ads"], |_| {});
    s.put_all(&["e"]);
    s.put("h", &["kc_seo"], om);
    let named = |meta: &mut Meta| {
        om(meta);
        meta.author = Some("Om".into());
    };
    s.put("f", &["kc_seo"], named);
    s.put("g", &["kc_seo"], |meta| meta.handle = Some("@OM".into()));
    s.put("x", &["kc_seo"], |meta| meta.author = Some("Someone".into()));
    s.set("a", axis(DIMS, 0));
    s.near(&[("b", 1, 0.95), ("c", 2, 0.6), ("d", 3, 0.97), ("e", 4, 0.2), ("x", 5, 0.45)]);
    let nodes = [
        on("tactic-comparison", "Comparison pages", &["a", "e"]),
        on("tool-stripe", "Stripe", &["a", "e"]),
        on("topic-pricing", "Pricing", &["a", "e", "f"]),
        on("topic-seo", "SEO", &["a", "e"]),
    ];
    s.load(&nodes, &[]).await;
    s
}

/// similar: meaning, concepts and author reasons together, ordered by similarity, shared concepts, then newest
#[rt::test]
async fn similar_with_every_reason() {
    let s = fixture().await;
    let KnowledgeEntrySimilarity { similar, possible_duplicates, .. } = s.entry("a", &s.all);
    assert_eq!(names(&similar), ["d", "b", "c", "e", "f", "g"]);
    assert_eq!(find(&similar, "b").reasons, [meaning(0.95)]);
    assert_eq!(find(&similar, "b").similarity, Some(0.95));
    // X: below `good` with no other reason. E is here by concepts: a similarity below `good` orders it but gives no meaning reason; four shared
    // concepts, three named (the distinctive ones first); three of them on no other entry (distinctive: ≤ max(2, 3% of 9) entries).
    assert_eq!(find(&similar, "e").similarity, Some(0.2));
    let named =
        [concept("tactic-comparison", "Comparison pages", "tactic"), concept("tool-stripe", "Stripe", "tool"), concept("topic-seo", "SEO", "topic")];
    assert_eq!(find(&similar, "e").reasons, [concepts(&named, 4, Some(&named))]);
    // No vectors: similarity null, after every entry that has one; more shared concepts first.
    assert_eq!(find(&similar, "f").similarity, None);
    assert_eq!(find(&similar, "f").reasons, [concepts(&[concept("topic-pricing", "Pricing", "topic")], 1, None), author("om")]);
    // Handles compare without case or '@'. H: only the two most recent same-author entries. Never the entry itself.
    assert_eq!(find(&similar, "g").reasons, [author("OM")]);
    assert_eq!(names(&possible_duplicates), ["d", "b"]);
    assert_eq!(possible_duplicates[0].reasons, [meaning(0.97)]);
}

/// similar and duplicates never include an entry the caller cannot see
#[rt::test]
async fn similar_never_includes_a_hidden_entry() {
    let s = fixture().await;
    let KnowledgeEntrySimilarity { similar, possible_duplicates, .. } = s.entry("a", &s.seo_only);
    assert!(!names(&similar).contains(&"d"));
    assert_eq!(names(&possible_duplicates), ["b"]);
    for item in similar {
        assert_eq!(item.entry.collections, ["kc_seo"]);
    }
}

/// the author reason matches a display name when there is no handle
#[rt::test]
async fn the_author_reason_matches_a_display_name() {
    let s = setup();
    for (name, by) in [("a", "Om  Patel"), ("b", "om patel"), ("c", "Someone Else")] {
        s.put(name, &[], |meta| meta.author = Some(by.into()));
    }
    let similar = s.entry("a", &s.all).similar;
    assert_eq!(names(&similar), ["b"]);
    assert_eq!(similar[0].reasons, [author("om patel")]);
}

/// at most 8 similar entries, best first; at most 3 duplicates
#[rt::test]
async fn at_most_8_similar_and_3_duplicates() {
    let s = setup();
    s.put("a", &[], |_| {});
    s.set("a", axis(DIMS, 0));
    for i in 1..=12_usize {
        let name = format!("n{i}");
        s.put(&name, &[], |_| {});
        s.near(&[(&name, i, 1.0 - i as f64 * 0.02)]);
    }
    let KnowledgeEntrySimilarity { similar, possible_duplicates, .. } = s.entry("a", &s.all);
    assert_eq!(names(&similar), ["n1", "n2", "n3", "n4", "n5", "n6", "n7", "n8"]);
    assert_eq!(names(&possible_duplicates), ["n1", "n2", "n3"]);
}

/// a possible duplicate past the 8 nearest is listed for its meaning
#[rt::test]
async fn a_duplicate_past_the_8_nearest_is_listed() {
    let s = setup();
    s.put("a", &[], |_| {});
    s.set("a", axis(DIMS, 0));
    for i in 1..=8_usize {
        let name = format!("n{i}");
        let body = (0..20).map(|word| format!("topic{i}word{word}")).collect::<Vec<_>>().join(" ");
        s.write(&name, &[], |_| {}, &body);
        s.near(&[(&name, i, 0.97)]);
    }
    s.put("repost", &[], |_| {});
    s.near(&[("repost", 9, 0.96)]);
    let KnowledgeEntrySimilarity { similar, possible_duplicates, .. } = s.entry("a", &s.all);
    assert!(!names(&similar).contains(&"repost"));
    assert_eq!(names(&possible_duplicates), ["repost"]);
    assert_eq!(possible_duplicates[0].similarity, Some(0.96));
    assert_eq!(possible_duplicates[0].reasons, [KnowledgeRelatedReason::Meaning { similarity: 0.96 }]);
}

/// possible duplicates and near-duplicates on save are near-copies: close in meaning is not enough
#[rt::test]
async fn duplicates_are_near_copies() {
    let s = setup();
    s.write("a", &[], |_| {}, GUIDE);
    // A repost with light edits; another guide on the same topic, as close in meaning.
    s.write("repost", &[], |_| {}, &format!("{} Credit to the original author.", GUIDE.replacen("two days", "48 hours", 1)));
    let other = "Get a free Visible eSIM, spoof the location during setup and keep location services off: TikTok then shows US content from day one.";
    s.write("other", &[], |_| {}, other);
    s.set("a", axis(DIMS, 0));
    s.near(&[("repost", 1, 0.96), ("other", 2, 0.97)]);
    let KnowledgeEntrySimilarity { similar, possible_duplicates, .. } = s.entry("a", &s.all);
    assert_eq!(names(&possible_duplicates), ["repost"]);
    assert_eq!(names(&similar), ["other", "repost"], "both stay similar by meaning");
    let saved = s.similarity.similar_for_saved(&[ke("a")], &s.all);
    assert_eq!(saved[&ke("a")].iter().map(|similar| short(&similar.entry_id)).collect::<Vec<_>>(), ["repost"]);
}

/// every similar entry sharing a visible concept has the concepts reason, however it was found; distinctive concepts named first
#[rt::test]
async fn every_similar_entry_names_its_shared_concepts() {
    let s = setup();
    // The oldest entry is close in meaning and shares the common concept only; eight newer ones share it too (N1 also a distinctive one), so it is not
    // among the eight most related by concepts.
    let everyone = ["old", "a", "n1", "n2", "n3", "n4", "n5", "n6", "n7", "n8"];
    for name in everyone {
        s.put(name, &[], |_| {});
    }
    s.set("a", axis(DIMS, 0));
    s.near(&[("old", 1, 0.9)]);
    let nodes = [
        typed("channel-tiktok", "TikTok", &everyone, "Channel"),
        typed("platform-app-store", "App Store", &["a", "n1"], "Platform"),
    ];
    s.load(&nodes, &[]).await;
    let similar = s.entry("a", &s.all).similar;
    let tiktok = concept("channel-tiktok", "TikTok", "Channel");
    let app_store = concept("platform-app-store", "App Store", "Platform");
    assert_eq!(find(&similar, "old").reasons, [meaning(0.9), concepts(std::slice::from_ref(&tiktok), 1, None)]);
    assert_eq!(find(&similar, "n1").reasons, [concepts(&[app_store.clone(), tiktok], 2, Some(&[app_store]))]);
}

/// without an index or a model: concepts and author only, similarity null, no duplicates
#[rt::test]
async fn without_an_index_or_a_model() {
    let s = fixture().await;
    s.index.model.replace(None);
    let no_model = s.entry("a", &s.all);
    assert_eq!(names(&no_model.similar), ["e", "f", "g"]);
    let by_meaning = |reason: &KnowledgeRelatedReason| matches!(reason, KnowledgeRelatedReason::Meaning { .. });
    assert!(no_model.similar.iter().all(|item| item.similarity.is_none() && !item.reasons.iter().any(by_meaning)));
    assert_eq!(no_model.possible_duplicates, []);
    s.index_on.set(false);
    assert_eq!(names(&s.entry("a", &s.all).similar), ["e", "f", "g"]);
    assert_eq!(s.entry("zzz", &s.all), KnowledgeEntrySimilarity::default(), "unknown entry");
}

/// similarForSaved: visible near-duplicates outside the save, closest first, at most 3
#[rt::test]
async fn similar_for_saved() {
    let s = setup();
    s.put_all(&["s1", "s2", "s3"]);
    let x = |meta: &mut Meta| {
        meta.title = "X".into();
        meta.handle = Some("xx".into());
    };
    s.put("x", &["kc_seo"], x);
    s.put("y", &["kc_ads"], |_| {});
    s.put_all(&["w", "v", "z"]);
    s.set("s1", axis(DIMS, 0));
    s.near(&[("s2", 1, 0.99), ("x", 2, 0.95), ("y", 3, 0.93), ("w", 4, 0.92), ("v", 5, 0.91), ("z", 6, 0.8)]);
    let saved = ["s1", "s2", "s3"].map(ke);
    let listed = |scope: &KnowledgeScope, name: &str| -> Vec<(String, f64)> {
        let similar = s.similarity.similar_for_saved(&saved, scope);
        similar[&ke(name)].iter().map(|item| (short(&item.entry_id).to_owned(), item.similarity)).collect()
    };
    let expected = [("x", 0.95), ("y", 0.93), ("w", 0.92)].map(|(name, similarity)| (name.to_owned(), similarity));
    assert_eq!(listed(&s.all, "s1"), expected, "s2 is in the same save; z is below the duplicate threshold");
    assert_eq!(s.similarity.similar_for_saved(&saved, &s.all)[&ke("s1")][0].title, "X");
    assert_eq!(listed(&s.all, "s3"), [], "not embedded yet");
    let seo = listed(&s.seo_only, "s1");
    assert_eq!(seo.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["x", "w", "v"]);
    s.index_on.set(false);
    let none = s.similarity.similar_for_saved(&saved, &s.all);
    assert!(none.keys().eq(&saved) && none.values().all(Vec::is_empty), "{none:?}");
}

// The similarity graph

/// P1..P3 close together (0.9, 0.8, 0.72), Q1–Q2 close (0.825), P1–Q1 a weak link (0.4) that only the spanning forest keeps, R related to nothing. Q1
/// is also 0.36 / 0.32 from P2 / P3.
fn graph_fixture() -> Setup {
    let s = setup();
    for (name, collection, title) in [
        ("r", "kc_seo", "Random note"),
        ("q2", "kc_seo", "Ads budget pacing"),
        ("q1", "kc_seo", "Ads budget tips"),
        ("p3", "kc_seo", "Writing comparison pages"),
        ("p2", "kc_seo", "Comparison pages that convert"),
        ("p1", "kc_seo", "Comparison page for SaaS"),
        ("hidden", "kc_ads", "Hidden"),
        ("plain", "kc_seo", "Not embedded"),
    ] {
        s.put(name, &[collection], |meta| meta.title = title.into());
    }
    s.set("p1", axis(DIMS, 0));
    s.near(&[("p2", 3, 0.9), ("p3", 4, 0.8), ("q1", 1, 0.4), ("hidden", 6, 0.99)]);
    s.set("q2", around(DIMS, 1, 5, 0.9));
    s.set("r", axis(DIMS, 2));
    s
}

fn edge_list(graph: &KnowledgeSimilarityGraphResponse) -> Vec<String> {
    let line = |edge: &KnowledgeSimilarityEdge| {
        format!("{}-{} {} {}", short(&edge.from), short(&edge.to), edge.similarity, if edge.tree { "tree" } else { "knn" })
    };
    graph.edges.iter().map(line).collect()
}
fn bare_cluster(id: i64, size: i64, label: Option<&str>) -> KnowledgeSimilarityCluster {
    KnowledgeSimilarityCluster { id, size, label: label.map(Into::into), concepts: None }
}

/// graph: k-NN edges, the spanning forest marked tree (one edge per pair), clusters and labels
#[rt::test]
async fn graph_edges_forest_and_clusters() {
    let s = graph_fixture();
    let g = s.draw(Some(1), None, &s.seo_only).await;
    assert_eq!(drawn(&g), ["p1", "p2", "p3", "q1", "q2", "r"], "most recent first; hidden and unembedded entries are not drawn");
    assert_eq!(edge_list(&g), ["p1-p2 0.9 tree", "q1-q2 0.8249 tree", "p1-p3 0.8 tree", "p1-q1 0.4 tree"]);
    let clusters = [bare_cluster(0, 3, Some("comparison pages")), bare_cluster(1, 2, Some("ads budget")), bare_cluster(2, 1, None)];
    assert_eq!(g.clusters, clusters);
    let placed: Vec<(i64, i64)> = g.nodes.iter().map(|node| (node.cluster, node.degree)).collect();
    assert_eq!(placed, [(0, 3), (0, 1), (0, 1), (1, 2), (1, 1), (2, 0)]);
    assert_eq!(g.totals, KnowledgeSimilarityGraphTotals { entries: 7, embedded: 6 });
    assert!(!g.truncated);
    let p1 = KnowledgeSimilarityNode {
        id: ke("p1"),
        title: "Comparison page for SaaS".into(),
        kind: "note".into(),
        author: None,
        handle: None,
        saved_at: s.store.entries.borrow()[&ke("p1")].meta.saved_at.clone(),
        collections: strings(["kc_seo"]),
        cluster: 0,
        degree: 3,
    };
    assert_eq!(g.nodes[0], p1);

    let k2 = s.draw(Some(2), None, &s.seo_only).await;
    assert_eq!(edge_list(&k2), ["p1-p2 0.9 tree", "q1-q2 0.8249 tree", "p1-p3 0.8 tree", "p2-p3 0.72 knn", "p1-q1 0.4 tree"]);
}

/// graph: an entry hidden from the caller is never a node or an edge end
#[rt::test]
async fn graph_never_draws_a_hidden_entry() {
    let s = graph_fixture();
    assert!(drawn(&s.draw(Some(2), None, &s.all).await).contains(&"hidden"));
    let seo = s.draw(Some(2), None, &s.seo_only).await;
    let nodes = drawn(&seo);
    assert!(!nodes.contains(&"hidden"));
    assert!(seo.edges.iter().all(|edge| nodes.contains(&short(&edge.from)) && nodes.contains(&short(&edge.to))));
    let narrowed = s.draw(None, None, &s.scope(&KnowledgeVisibility::All, Some(&["kc_ads"]))).await;
    assert_eq!(drawn(&narrowed), ["hidden"]);
    assert_eq!(narrowed.totals, KnowledgeSimilarityGraphTotals { entries: 1, embedded: 1 });
}

/// graph: a cluster is named by a concept two or more of its entries link to
#[rt::test]
async fn graph_a_cluster_is_named_by_a_shared_concept() {
    let s = graph_fixture();
    let nodes = [
        on("topic-alternatives", "Alternatives pages", &["p1", "p2"]),
        on("topic-writing", "Writing", &["p3"]),
        on("topic-noise", "Noise", &["r"]),
    ];
    s.load(&nodes, &[]).await;
    let g = s.draw(Some(1), None, &s.seo_only).await;
    assert_eq!(labels(&g), [Some("Alternatives pages"), Some("ads budget"), None]);
}

/// graph: the most recent embedded entries respect the limit and report truncation
#[rt::test]
async fn graph_respects_the_limit() {
    let s = graph_fixture();
    let g = s.draw(None, Some(3), &s.seo_only).await;
    assert_eq!(drawn(&g), ["p1", "p2", "p3"]);
    assert!(g.truncated);
    assert_eq!(g.totals, KnowledgeSimilarityGraphTotals { entries: 7, embedded: 6 });
    assert_eq!(s.draw(None, Some(0), &s.seo_only).await.nodes.len(), 1);
}

/// graph: changed vectors, graph concepts and entry metadata replace stale results
#[rt::test]
async fn graph_replaces_stale_results() {
    let s = graph_fixture();
    let first = s.draw(Some(1), None, &s.seo_only).await;
    // New vectors (generation): R moves next to Q2.
    s.set("r", around(DIMS, 1, 7, 0.95));
    let moved = s.draw(Some(1), None, &s.seo_only).await;
    assert_ne!(moved.edges, first.edges);
    assert!(moved.edges.iter().any(|edge| edge.to == ke("r")));

    // A graph load (revision) re-labels.
    s.load(&[on("topic-ads", "Ad budgets", &["q1", "q2"])], &[]).await;
    assert!(labels(&s.draw(Some(1), None, &s.seo_only).await).contains(&Some("Ad budgets")));

    // A title edit (the drawn entries) re-labels too.
    for name in ["p1", "p2", "p3"] {
        s.resave(name, "kc_seo", "Pricing research");
    }
    let renamed = s.draw(Some(1), None, &s.seo_only).await;
    let p1 = node_of(&renamed, &ke("p1"));
    assert_eq!(p1.title, "Pricing research");
    let own = renamed.clusters.iter().find(|cluster| cluster.id == p1.cluster).unwrap();
    assert_eq!(own.label.as_deref(), Some("pricing research"));
}

/// graph: an entry deleted while the graph is computed is left out with its edges
#[rt::test]
async fn graph_leaves_out_an_entry_deleted_meanwhile() {
    let s = graph_fixture();
    let (similarity, scope) = (s.similarity.clone(), s.seo_only.clone());
    // Every pause of the computation yields: the entry goes while it is under way.
    let _clock = work_clock(1);
    let query = KnowledgeSimilarityGraphOptions { k: Some(2), limit: None };
    let pending = rt::spawn(async move { similarity.graph(query, &scope).await });
    s.store.remove(&ke("p1"));
    let g = pending.await;
    assert!(!drawn(&g).contains(&"p1"));
    assert!(!g.edges.is_empty());
    assert!(g.edges.iter().all(|edge| edge.from != ke("p1") && edge.to != ke("p1")));
}

/// graph: no index or no model answers the visible total and nothing drawn
#[rt::test]
async fn graph_without_an_index_or_a_model() {
    let s = graph_fixture();
    s.index.model.replace(None);
    let nothing = |entries: i64| KnowledgeSimilarityGraphResponse {
        totals: KnowledgeSimilarityGraphTotals { entries, embedded: 0 },
        ..Default::default()
    };
    assert_eq!(s.draw(None, None, &s.seo_only).await, nothing(7));
    s.index_on.set(false);
    assert_eq!(s.draw(None, None, &s.all).await.totals, nothing(8).totals);
}

// Clusters in a narrow cone (multilingual-e5-small puts any two entries at 0.73–0.99)

/// The pinned e5 model's thresholds (install/pins.rs).
const CONE_THRESHOLDS: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.78, good: 0.83, strong: 0.87, duplicate: 0.95 };

struct Cone {
    s: Setup,
    /// Topic → its entries' short names.
    members: Vec<(&'static str, Vec<String>)>,
    dims: usize,
}
/// Topic groups in a narrow cone, saved group by group: two entries of one group are 0.93 apart, of two groups 0.84 — every pair above `good`. Entry
/// names are `<topic><i>`, titles "<Topic> note <i>".
fn cone(topics: &[(&'static str, usize)]) -> Cone {
    let s = setup();
    s.index.limits.set(Some(CONE_THRESHOLDS));
    let total: usize = topics.iter().map(|(_, size)| size).sum();
    let dims = 1 + topics.len() + total + 1; // the last one free for an unrelated entry
    let mut own = 1 + topics.len();
    let mut members = Vec::new();
    for (t, (topic, size)) in topics.iter().enumerate() {
        let mut names = Vec::new();
        for i in 0..*size {
            let mut v = vec![0.0_f32; dims];
            v[0] = 0.84_f64.sqrt() as f32;
            v[1 + t] = 0.09_f64.sqrt() as f32;
            v[own] = 0.07_f64.sqrt() as f32;
            own += 1;
            let name = format!("{topic}{i}");
            s.put(&name, &[], |meta| meta.title = format!("{}{} note {i}", topic[..1].to_uppercase(), &topic[1..]));
            s.set(&name, v);
            names.push(name);
        }
        members.push((*topic, names));
    }
    Cone { s, members, dims }
}
impl Cone {
    /// The short names of a topic's entries, the first `count` of them.
    fn first(&self, topic: &str, count: usize) -> Vec<&str> {
        self.members.iter().find(|(name, _)| *name == topic).unwrap().1.iter().take(count).map(String::as_str).collect()
    }
    fn everyone(&self) -> Vec<&str> {
        self.members.iter().flat_map(|(_, names)| names).map(String::as_str).collect()
    }
    /// The cluster of a topic's first entry.
    fn cluster<'a>(&self, g: &'a KnowledgeSimilarityGraphResponse, topic: &str) -> &'a KnowledgeSimilarityCluster {
        &g.clusters[node_of(g, &ke(self.first(topic, 1)[0])).cluster as usize]
    }
    /// The names of a topic's cluster's concepts.
    fn concepts(&self, g: &KnowledgeSimilarityGraphResponse, topic: &str) -> Vec<String> {
        strings(self.cluster(g, topic).concepts.iter().flatten().map(|concept| &concept.name))
    }
    /// Topic → its cluster's label, asserting every topic is exactly one cluster.
    fn labels_by_topic<'a>(&self, g: &'a KnowledgeSimilarityGraphResponse) -> Vec<(&'static str, &'a str)> {
        let label = |(topic, names): &(&'static str, Vec<String>)| {
            let own = self.cluster(g, topic);
            assert!(names.iter().all(|name| node_of(g, &ke(name)).cluster == own.id), "{topic} is split");
            assert_eq!(own.size, names.len() as i64, "{topic} shares its cluster");
            (*topic, own.label.as_deref().unwrap_or_default())
        };
        self.members.iter().map(label).collect()
    }
}
const FOUR_TOPICS: &[(&str, usize)] = &[("pricing", 5), ("tiktok", 4), ("seo", 4), ("ads", 3)];
const THREE_TOPICS: &[(&str, usize)] = &[("pricing", 5), ("tiktok", 5), ("seo", 5)];

/// graph: topic groups inside a narrow cone, every pair above `good`, are separate clusters
#[rt::test]
async fn graph_topic_groups_in_a_narrow_cone() {
    let cone = cone(FOUR_TOPICS);
    let g = cone.s.draw(Some(8), None, &cone.s.all).await;
    assert!(g.edges.iter().all(|edge| edge.similarity >= CONE_THRESHOLDS.good), "one component over edges ≥ good");
    assert!(g.edges.iter().any(|edge| edge.similarity < 0.9), "edges across groups are drawn");
    assert_eq!(g.clusters.iter().map(|cluster| cluster.size).collect::<Vec<_>>(), [5, 4, 4, 3]);
    let expected = [("pricing", "pricing note"), ("tiktok", "tiktok note"), ("seo", "seo note"), ("ads", "ads note")];
    assert_eq!(cone.labels_by_topic(&g), expected);
}

/// graph: a survey close to two topics joins one of them; it never glues them into one cluster
#[rt::test]
async fn graph_a_survey_never_glues_two_topics() {
    let s = setup();
    // Two loose topics (each entry 0.36 from its own topic's others) and two surveys of both (0.42 from each entry).
    for (topic, base, sides) in [("x", 0, [3, 4, 5]), ("y", 1, [6, 7, 8])] {
        for (i, side) in (1..).zip(sides) {
            let name = format!("{topic}{i}");
            s.put(&name, &["kc_seo"], |meta| meta.title = format!("{topic} {i}"));
            s.set(&name, around(DIMS, base, side, 0.6));
        }
    }
    for (name, noise) in [("map", 12), ("audit", 13)] {
        let survey = |meta: &mut Meta| {
            meta.kind = "synthesis".into();
            meta.title = format!("{name} of x and y");
        };
        s.put(name, &["kc_seo"], survey);
        let mut vector = vec![0.0_f32; DIMS];
        (vector[0], vector[1], vector[noise]) = (1.0, 1.0, 0.1);
        s.set(name, vector);
    }
    let g = s.draw(None, None, &s.all).await;
    let cluster_of = |name: &str| node_of(&g, &ke(name)).cluster;
    let (x, y) = (cluster_of("x1"), cluster_of("y1"));
    assert_eq!(["x2", "x3", "y1", "y2", "y3"].map(cluster_of), [x, x, y, y, y]);
    assert_ne!(x, y, "the surveys do not glue the two topics");
    for survey in ["map", "audit"] {
        assert!([x, y].contains(&cluster_of(survey)), "{survey} joins a topic");
    }
}

/// graph: the same entries always give the same clusters, whatever k is drawn
#[rt::test]
async fn graph_the_same_entries_give_the_same_clusters() {
    let draw = async |k: i64| {
        let cone = cone(FOUR_TOPICS);
        cone.s.draw(Some(k), None, &cone.s.all).await
    };
    let first = draw(3).await;
    assert_eq!(draw(3).await, first);
    let wider = draw(8).await;
    assert_eq!(wider.clusters, first.clusters);
    assert!(wider.nodes.iter().map(|node| node.cluster).eq(first.nodes.iter().map(|node| node.cluster)));
}

/// graph: an entry related to nothing is a singleton without a label; the groups are unchanged
#[rt::test]
async fn graph_an_unrelated_entry_is_a_singleton() {
    let Cone { s, dims, .. } = cone(&[("pricing", 4), ("seo", 4)]);
    s.put("odd", &[], |meta| meta.title = "Sourdough starter".into());
    s.set("odd", axis(dims, dims - 1)); // orthogonal to every other entry: no edge at all
    let g = s.draw(None, None, &s.all).await;
    assert_eq!(g.clusters, [bare_cluster(0, 4, Some("seo note")), bare_cluster(1, 4, Some("pricing note")), bare_cluster(2, 1, None)]);
    assert_eq!(node_of(&g, &ke("odd")).cluster, 2);
    assert!(!g.edges.iter().any(|edge| edge.from == ke("odd") || edge.to == ke("odd")));
}

/// Concepts of every kind over [`THREE_TOPICS`].
fn cone_concepts(cone: &Cone) -> Vec<Value> {
    let all = cone.everyone();
    vec![
        // On every entry: the author of research notes, and a channel everything mentions.
        typed("person-claude", "Claude (research)", &all, "Person"),
        typed("channel-tiktok", "TikTok", &all, "Channel"),
        // On every pricing entry and nowhere else: as distinctive as it gets, but a publisher.
        typed("organization-apple", "Apple", &cone.first("pricing", 5), "Organization"),
        typed("topic-paywalls", "Paywalls", &cone.first("pricing", 4), "Topic"),
        typed("tactic-us", "US accounts", &cone.first("tiktok", 4), "Tactic"),
        typed("tactic-alternatives", "Alternatives pages", &cone.first("seo", 3), "Tactic"),
        // One entry's concept does not name its group.
        typed("tool-ahrefs", "Ahrefs", &cone.first("seo", 1), "Tool"),
    ]
}
/// Every cluster's best concept alike, and a next-best one for pricing.
fn growth(cone: &Cone) -> [Value; 2] {
    [on("topic-growth", "Growth", &cone.everyone()), on("topic-budgets", "Budgets", &cone.first("pricing", 3))]
}

/// graph: labels never name a person or organization, and prefer a concept distinctive of the cluster
#[rt::test]
async fn graph_labels_prefer_a_distinctive_concept() {
    let cone = cone(THREE_TOPICS);
    let mut nodes = cone_concepts(&cone);
    nodes.push(typed("company-revenuecat", "RevenueCat Inc", &cone.first("pricing", 5), "Company"));
    cone.s.load(&nodes, &[]).await;
    let g = cone.s.draw(None, None, &cone.s.all).await;
    // "TikTok" is on every entry of each cluster, but only a third of its entries are in any one.
    assert_eq!(cone.labels_by_topic(&g), [("pricing", "Paywalls"), ("tiktok", "US accounts"), ("seo", "Alternatives pages")]);
}

/// graph: two clusters never share a label when another one fits
#[rt::test]
async fn graph_two_clusters_never_share_a_label() {
    let cone = cone(THREE_TOPICS);
    cone.s.load(&growth(&cone), &[]).await;
    let g = cone.s.draw(None, None, &cone.s.all).await;
    // Pricing has a next-best concept; of the other two (tied, the newest cluster first) one gets "Growth" and the other its title words.
    assert_eq!(cone.labels_by_topic(&g), [("pricing", "Budgets"), ("tiktok", "tiktok note"), ("seo", "Growth")]);
    assert_eq!(g.clusters.len(), 3);
}

// Crossed with the concept graph

fn contradicts(id: &str, from: &str, to: &str) -> Value {
    edge(id, from, to, None, "contradicts")
}

/// similar: each distinctive shared concept adds a small capped bonus; meaning still dominates; a common concept adds none
#[rt::test]
async fn similar_distinctive_concepts_add_a_bonus() {
    let s = setup();
    s.put_all(&["a", "b", "c", "d", "e", "f", "x", "y"]);
    s.set("a", axis(DIMS, 0));
    s.near(&[("d", 1, 0.95), ("b", 2, 0.8), ("e", 3, 0.79), ("c", 4, 0.78), ("f", 5, 0.7)]);
    let mut nodes = vec![on("tactic-c1", "Annual plans", &["a", "c"]), on("tactic-c2", "Price anchoring", &["a", "c"])];
    nodes.extend((1..=5).map(|i| on(&format!("tactic-f{i}"), &format!("Tactic {i}"), &["a", "f"])));
    // On half of the entries: shared, never distinctive (at most max(2, 3% of 8) entries are).
    nodes.push(on("topic-seo", "SEO", &["a", "e", "x", "y"]));
    s.load(&nodes, &[]).await;
    let similar = s.entry("a", &s.all).similar;
    // By meaning alone: d .95, b .80, e .79, c .78, f .70. With the fake model's band (good .5, strong .7) a distinctive concept adds .05, at most
    // three of them: c .88, f .85 pass b; d stays first.
    assert_eq!(names(&similar), ["d", "c", "f", "b", "e", "y", "x"]);
    let reason = |name: &str| {
        let reasons = &find(&similar, name).reasons;
        reasons.iter().find(|reason| matches!(reason, KnowledgeRelatedReason::Concepts { .. })).cloned().unwrap()
    };
    let two = [concept("tactic-c1", "Annual plans", "tactic"), concept("tactic-c2", "Price anchoring", "tactic")];
    assert_eq!(reason("c"), concepts(&two, 2, Some(&two)));
    let KnowledgeRelatedReason::Concepts { distinctive: Some(distinctive), .. } = reason("f") else { panic!("{similar:?}") };
    assert_eq!(distinctive.len(), 3, "named up to three");
    assert_eq!(reason("e"), concepts(&[concept("topic-seo", "SEO", "topic")], 1, None), "no `distinctive` when none is");
    assert_eq!(similar[0].similarity, Some(0.95), "the bonus orders; `similarity` stays the cosine");
}

/// A (SEO) with tactic-short; Z (SEO) and H (Ads) hold the concepts that contradict it; N1..N10 close in meaning.
async fn contradiction_fixture() -> Setup {
    let s = setup();
    s.put_all(&["a", "z"]);
    s.put("h", &["kc_ads"], |_| {});
    s.set("a", axis(DIMS, 0));
    s.near(&[("z", 1, 0.1), ("h", 2, 0.2)]);
    for i in 1..=10_usize {
        let name = format!("n{i}");
        s.put_all(&[&name]);
        s.near(&[(&name, 2 + i, 0.99 - i as f64 * 0.01)]);
    }
    let nodes = [
        on("tactic-short", "3-day trials", &["a"]),
        on("tactic-long", "14-day trials", &["z"]),
        on("tactic-secret", "Hidden pricing claim", &["h"]),
    ];
    s.load(&nodes, &[contradicts("c1", "tactic-short", "tactic-long"), contradicts("c2", "tactic-secret", "tactic-short")]).await;
    s
}
fn short_ref() -> KnowledgeConceptRef {
    concept("tactic-short", "3-day trials", "tactic")
}
fn trials() -> KnowledgeConceptPair {
    KnowledgeConceptPair { from: short_ref(), to: concept("tactic-long", "14-day trials", "tactic") }
}

/// possible duplicates compare the body read now: shingles are cached by that text, not by the entry's content hash
#[rt::test]
async fn duplicates_compare_the_body_read_now() {
    let s = setup();
    s.write("a", &[], |_| {}, GUIDE);
    s.write("repost", &[], |_| {}, &format!("{GUIDE} Credit to the original author."));
    s.set("a", axis(DIMS, 0));
    s.near(&[("repost", 1, 0.96)]);
    assert_eq!(names(&s.entry("a", &s.all).possible_duplicates), ["repost"]);
    // The indexed body changed while the entry's content hash did not (yet): the cache must not answer for a text it was not made from.
    s.store.entries.borrow_mut()[&ke("repost")].body =
        "Get a free Visible eSIM, spoof the location during setup and keep location services off from day one.".into();
    assert_eq!(s.entry("a", &s.all).possible_duplicates, []);
}

/// background draws for more scopes than the latest graphs kept are bounded: a scope drawn lately waits until the vectors, the graph or a few minutes
/// move
#[rt::test]
async fn background_draws_are_bounded() {
    let s = graph_fixture();
    s.load(&[on("topic-shared", "Comparison pages", &["p1", "p2", "p3"])], &[]).await;
    let extra: Vec<String> = (0..40).map(|i| format!("kc_x{i:0>8}")).collect();
    for (i, id) in extra.iter().enumerate() {
        s.store.collection(id, &format!("X {i}"));
    }
    let scopes: Vec<KnowledgeScope> = extra.iter().map(|id| s.scope(&only(&["kc_seo", id]), None)).collect();
    // The graphs drawn since the start (novelty reads the index's ids for nothing else).
    let start = s.drawn.get();
    let draws = || s.drawn.get() - start;
    let pass = async || {
        let read = |scope: &&KnowledgeScope| s.novelty("p1", scope).cluster.is_some();
        let found = scopes.iter().filter(read).count();
        s.similarity.idle().await;
        found
    };
    assert_eq!(pass().await, 0, "nothing drawn yet");
    assert_eq!(draws(), 40);
    // More scopes than the latest graphs kept: the evicted ones are not drawn again right away.
    let found = pass().await;
    assert!(found >= 30, "{found} scopes read their latest graph");
    assert_eq!(draws(), 40, "no scope drawn twice within minutes");
    pass().await;
    assert_eq!(draws(), 40);
    // A few minutes later, an evicted scope is drawn again, at most once each: the reads settle.
    s.now.set(s.now.get() + 6 * 60_000);
    let (mut passes, mut before) = (0, None);
    while before != Some(draws()) && passes < 10 {
        before = Some(draws());
        pass().await;
        passes += 1;
    }
    let later = draws();
    assert!(later > 40 && later <= 80, "{} drawn again", later - 40);
    assert!(passes < 10, "the background draws stop");
    // New vectors: drawn again at once.
    s.near(&[("p3", 4, 0.81)]);
    pass().await;
    assert!(draws() > later);
}

/// similar: entries that contradict it (graph, either direction) are listed even below the meaning bar, among the 8
#[rt::test]
async fn similar_lists_contradicting_entries() {
    let s = contradiction_fixture().await;
    let similar = s.entry("a", &s.all).similar;
    // The closest six, then the two that disagree.
    assert_eq!(names(&similar), ["n1", "n2", "n3", "n4", "n5", "n6", "h", "z"]);
    assert_eq!(find(&similar, "z").similarity, Some(0.1));
    assert_eq!(find(&similar, "z").reasons, [disagrees(KnowledgeContradictionSource::Graph, &[trials()], None)]);
    let secret = KnowledgeConceptPair { from: concept("tactic-secret", "Hidden pricing claim", "tactic"), to: short_ref() };
    assert_eq!(find(&similar, "h").reasons, [disagrees(KnowledgeContradictionSource::Graph, &[secret], None)]);
}

fn disagreeing(items: &[KnowledgeDisagreement]) -> Vec<&str> {
    items.iter().map(|item| short(&item.entry.id)).collect()
}

/// disagreements: every contradicting entry, checked first then closest, past the 3 `similar` keeps; each side lists the other
#[rt::test]
async fn disagreements_list_every_contradicting_entry() {
    let s = contradiction_fixture().await;
    s.near(&[("h", 2, 0.995)]); // The graph guess is closer than every checked disagreement.
    for name in ["n1", "n4", "n7", "n9"] {
        s.checks.contradicts("a", name, &format!("{name} disagrees"));
    }
    let KnowledgeEntrySimilarity { similar, disagreements, disagreements_total, .. } = s.entry("a", &s.all);
    assert_eq!(disagreeing(&disagreements), ["n1", "n4", "n7", "n9", "h", "z"]);
    assert_eq!(disagreements_total, 6);
    let expected = |at: usize, similarity: f64, source: KnowledgeContradictionSource, pairs: Vec<KnowledgeConceptPair>, note: Option<&str>| {
        let entry = disagreements[at].entry.clone();
        KnowledgeDisagreement { entry, similarity: Some(similarity), source, pairs, note: note.map(Into::into) }
    };
    assert_eq!(disagreements[0], expected(0, 0.98, KnowledgeContradictionSource::Checked, vec![], Some("n1 disagrees")));
    assert_eq!(disagreements[5], expected(5, 0.1, KnowledgeContradictionSource::Graph, vec![trials()], None));
    let contradicting = similar.iter().filter(|item| item.reasons.iter().any(is_contradiction)).count();
    assert_eq!(contradicting, 3, "similar keeps its 3, as older clients read them");
    for other in disagreeing(&disagreements) {
        assert!(disagreeing(&s.entry(other, &s.all).disagreements).contains(&"a"), "{other} lists a back");
    }
    // Only the hidden-aware view: H (Ads) is neither listed nor counted.
    let seo = s.entry("a", &s.seo_only);
    assert!(!disagreeing(&seo.disagreements).contains(&"h"));
    assert_eq!(seo.disagreements_total, 5);
}

/// disagreements: at most 20 listed, every one counted
#[rt::test]
async fn disagreements_at_most_20_listed() {
    let s = contradiction_fixture().await;
    s.near(&[("h", 2, 0.995)]); // The graph guess is closer than every checked disagreement.
    for i in 1..=21 {
        let name = format!("{}{i}", if i > 10 { "m" } else { "n" });
        if i > 10 {
            s.put_all(&[&name]);
            s.near(&[(&name, 1, 0.3)]);
        }
        s.checks.push("a", &name, KnowledgePairCheckVerdict::Contradicts, None);
    }
    let KnowledgeEntrySimilarity { disagreements, disagreements_total, .. } = s.entry("a", &s.all);
    assert_eq!(disagreements.len(), 20);
    assert_eq!(disagreements_total, 23);
    assert!(disagreements.iter().all(|item| item.source == KnowledgeContradictionSource::Checked), "checked ones first");
}

/// similar: a hidden entry or its concepts never show through a contradiction
#[rt::test]
async fn similar_never_leaks_through_a_contradiction() {
    let s = contradiction_fixture().await;
    s.checks.contradicts("a", "h", "the hidden one disagrees");
    let similar = s.entry("a", &s.seo_only).similar;
    assert!(!names(&similar).contains(&"h"));
    let shown = format!("{similar:?}");
    assert!(!shown.contains("Hidden pricing claim"));
    assert!(!shown.contains("the hidden one disagrees"));
    assert!(names(&similar).contains(&"z"));
}

/// similar: a contradiction only a hidden entry recorded (the edge's provenance) is not shown
#[rt::test]
async fn similar_a_contradiction_only_a_hidden_entry_recorded() {
    let s = contradiction_fixture().await;
    let nodes = [
        on("tactic-short", "3-day trials", &["a"]),
        on("tactic-long", "14-day trials", &["z"]),
        on("tactic-other", "Other", &["h"]),
    ];
    s.load(&nodes, &[edge("c1", "tactic-short", "tactic-long", Some(&files_of(&["h"])), "contradicts")]).await;
    assert!(!s.entry("a", &s.seo_only).similar.iter().any(|item| item.reasons.iter().any(is_contradiction)));
    assert!(is_contradiction(&find(&s.entry("a", &s.all).similar, "z").reasons[0]));
}

/// similar: a `contradicts` pair check confirms (its note first) or adds a pair; `consistent` overrides the graph
#[rt::test]
async fn similar_pair_checks_confirm_add_and_override() {
    let s = contradiction_fixture().await;
    s.checks.contradicts("a", "z", "Z recommends 14 days");
    s.checks.contradicts("a", "n10", "N10 says the opposite");
    s.checks.push("a", "h", KnowledgePairCheckVerdict::Consistent, Some("they agree"));
    let similar = s.entry("a", &s.all).similar;
    let checked = |pairs: &[KnowledgeConceptPair], note: &str| disagrees(KnowledgeContradictionSource::Checked, pairs, Some(note));
    assert_eq!(find(&similar, "z").reasons, [checked(&[trials()], "Z recommends 14 days")]);
    assert_eq!(find(&similar, "n10").reasons, [checked(&[], "N10 says the opposite"), meaning(0.89)]);
    assert!(!names(&similar).contains(&"h"), "the checker found them consistent");
}

/// graph: edges carry shared concepts; contradicting drawn entries get an edge marked `contradicts`, added outside the forest when absent
#[rt::test]
async fn graph_edges_carry_concepts_and_contradictions() {
    fn between<'a>(g: &'a KnowledgeSimilarityGraphResponse, x: &str, y: &str) -> &'a KnowledgeSimilarityEdge {
        g.edges.iter().find(|edge| sorted([short(&edge.from), short(&edge.to)]) == sorted([x, y])).unwrap_or_else(|| panic!("no {x}-{y}"))
    }
    let s = graph_fixture();
    let nodes = [
        on("tactic-x", "Comparison tables", &["p1", "p2"]),
        on("topic-y", "Pages", &["p1", "p2", "p3"]),
        on("tactic-z", "Sourdough", &["r"]),
        on("tactic-secret", "Ads claim", &["hidden"]),
    ];
    s.load(&nodes, &[contradicts("c1", "tactic-x", "tactic-z"), contradicts("c2", "tactic-secret", "tactic-x")]).await;
    let g = s.draw(Some(1), None, &s.seo_only).await;
    assert_eq!(between(&g, "p1", "p2").shared_concepts, Some(2));
    assert_eq!(between(&g, "p1", "p3").shared_concepts, Some(1));
    assert!(json::to_value(between(&g, "q1", "q2")).get("sharedConcepts").is_none(), "absent when they share none");
    for name in ["p1", "p2"] {
        let edge = KnowledgeSimilarityEdge { from: String::new(), to: String::new(), ..between(&g, name, "r").clone() };
        assert_eq!(edge, KnowledgeSimilarityEdge { similarity: 0.0, tree: false, contradicts: Some(true), ..Default::default() });
    }
    let marked = g.edges.iter().filter(|edge| edge.contradicts == Some(true)).count();
    assert_eq!(marked, 2, "the hidden entry's contradiction is not drawn");
    assert_eq!(node_of(&g, &ke("r")).degree, 2);
    assert_ne!(between(&g, "p1", "p3").contradicts, Some(true));

    // A new pair check (its revision moves) redraws: the existing p1–p3 edge is marked.
    s.checks.contradicts("p1", "p3", "they disagree");
    s.checks.changed();
    let redrawn = s.draw(Some(1), None, &s.seo_only).await;
    let p1p3 = between(&redrawn, "p1", "p3");
    assert_eq!((p1p3.tree, p1p3.contradicts, p1p3.similarity), (true, Some(true), 0.8));
}

/// graph: cluster concepts are the label's scoring, best first with the label's own concept leading; never a person or organization
#[rt::test]
async fn graph_cluster_concepts_best_first() {
    let cone = cone(THREE_TOPICS);
    cone.s.load(&cone_concepts(&cone), &[]).await;
    let g = cone.s.draw(None, None, &cone.s.all).await;
    let pricing = [concept("topic-paywalls", "Paywalls", "Topic"), concept("channel-tiktok", "TikTok", "Channel")];
    assert_eq!(cone.cluster(&g, "pricing").concepts.as_deref(), Some(&pricing[..]));
    assert_eq!(cone.concepts(&g, "tiktok"), ["US accounts", "TikTok"]);
    assert_eq!(cone.concepts(&g, "seo"), ["Alternatives pages", "TikTok"]);
    for cluster in &g.clusters {
        assert_eq!(Some(&cluster.concepts.as_ref().unwrap()[0].name), cluster.label.as_ref());
    }
}

/// graph: a cluster labelled by its second-best concept or by title words still lists its concepts, the label's first when it is one
#[rt::test]
async fn graph_cluster_concepts_under_another_label() {
    let cone = cone(THREE_TOPICS);
    cone.s.load(&growth(&cone), &[]).await;
    let g = cone.s.draw(None, None, &cone.s.all).await;
    assert_eq!(cone.concepts(&g, "pricing"), ["Budgets", "Growth"]);
    assert_eq!(cone.concepts(&g, "seo"), ["Growth"]);
    assert_eq!(cone.cluster(&g, "tiktok").label.as_deref(), Some("tiktok note"));
    assert_eq!(cone.concepts(&g, "tiktok"), ["Growth"]);
}

/// novelty: concepts no other visible entry has (claims first, people last), and its cluster from the graph already drawn, else drawn in the background
#[rt::test]
async fn novelty_concepts_and_cluster() {
    let s = graph_fixture();
    let nodes = [
        typed("person-om", "Om", &["p1"], "Person"),
        on("topic-shared", "Comparison pages", &["p1", "p2"]),
        on("tactic-hiddenshare", "Shared with a hidden entry", &["p1", "hidden"]),
        on("tactic-unique", "Only here", &["p1"]),
    ];
    s.load(&nodes, &[]).await;
    let unique = concept("tactic-unique", "Only here", "tactic");
    let om = concept("person-om", "Om", "Person");
    let hidden_share = concept("tactic-hiddenshare", "Shared with a hidden entry", "tactic");
    // Nothing drawn yet: no cluster (it never waits for a graph), and one is drawn in the background.
    let before = s.novelty("p1", &s.all);
    assert_eq!(before, KnowledgeNovelty { new_concepts: vec![unique.clone(), om.clone()], cluster: None });
    s.similarity.idle().await;
    let named = s.novelty("p1", &s.all).cluster.and_then(|cluster| cluster.label);
    assert_eq!(named.as_deref(), Some("Comparison pages"), "the background graph is read next time");
    // Among what an SEO chat sees, the concept it shares with a hidden entry is new; the hidden entry is never named.
    assert_eq!(s.novelty("p1", &s.seo_only).new_concepts, [hidden_share, unique, om]);

    s.draw(None, None, &s.seo_only).await;
    assert_eq!(s.novelty("p1", &s.seo_only).cluster, cluster("Comparison pages", 3));
    assert_eq!(s.novelty("r", &s.seo_only).cluster, None, "a singleton");
    let both = s.scope(&KnowledgeVisibility::All, Some(&["kc_seo", "kc_ads"]));
    assert_eq!(s.novelty("p1", &both).cluster, None, "no graph drawn for this scope yet");
    assert_eq!(s.similarity.novelty(&ke("plain"), &s.seo_only), None, "no vectors yet");
    // An entry embedded after the graph was drawn: the cluster of its nearest drawn neighbours.
    s.put_all(&["late"]);
    s.near(&[("late", 9, 0.97)]);
    assert_eq!(s.novelty("late", &s.seo_only), KnowledgeNovelty { new_concepts: vec![], cluster: cluster("Comparison pages", 3) });
    // A drawn entry moved out of the caller's view: the old graph is not used; a new one is drawn.
    s.resave("p2", "kc_ads", "Comparison pages that convert");
    assert_eq!(s.novelty("p1", &s.seo_only).cluster, None);
    s.similarity.idle().await;
    assert_eq!(s.novelty("p1", &s.seo_only).cluster.map(|cluster| cluster.size), Some(3), "P1, P3 and the late entry");
}

/// novelty: a concept another visible entry says in other words (a backing concept) is not new
#[rt::test]
async fn novelty_never_a_backed_concept() {
    let s = graph_fixture();
    let nodes = [
        on("tactic-unique", "Create a US Apple ID verified with a US number", &["p1"]),
        on("tactic-reworded", "Create a US Apple ID using the US phone number", &["p2"]),
        on("tactic-hidden-reworded", "Only here, as a hidden entry says it", &["hidden"]),
        on("tactic-other", "Only here", &["p1"]),
    ];
    s.load(&nodes, &[]).await;
    let backing = |id: &str| match id {
        "tactic-unique" => strings(["tactic-reworded"]).into(),
        "tactic-other" => strings(["tactic-hidden-reworded"]).into(),
        _ => Rc::default(),
    };
    s.graph.set_backing_concepts(Some(Rc::new(backing)), None);
    assert_eq!(s.new_names(&s.seo_only), ["Only here"], "a hidden entry backs nothing");
    assert!(s.new_names(&s.all).is_empty());
}

/// The two warm-ups of the test below.
fn warm_ups(a: &str, b: &str) -> bool {
    sorted([a, b]) == ["tactic-warm35", "tactic-warm48"]
}

/// novelty: a claim another visible entry answers the same question of, or names the main step of, is not new; a hidden entry answers nothing
#[rt::test]
async fn novelty_never_an_answered_claim() {
    let s = graph_fixture();
    let nodes = [
        on("tactic-warm48", "Warm up for 48 hours", &["p1"]),
        on("tactic-warm35", "3-5 days of warming up", &["p2"]),
        on("tactic-simvpn", "Remove the SIM card and stay on VPN 24/7", &["p1"]),
        on("tactic-nosim", "No SIM card in the phone", &["hidden"]),
        on("tactic-gmail", "Create a new iCloud account with fresh Gmail and Apple ID", &["p1"]),
        on("tactic-textme", "Create a new US iCloud account via TextMe", &["p3"]),
        typed("tool-shadowrocket", "Shadowrocket", &["p1"], "Tool"),
    ];
    s.load(&nodes, &[]).await;
    let first = ["Warm up for 48 hours", "Remove the SIM card and stay on VPN 24/7", "Shadowrocket"];
    assert_eq!(s.new_names(&s.seo_only), first, "no rule yet; P3 names the iCloud account step");
    // Injected (concept families): the two warm-up lengths answer one question; a tool is asked nothing.
    let rule = |a: &SameQuestionConcept, b: &SameQuestionConcept| a.id == b.id || warm_ups(&a.id, &b.id) || a.r#type == "Tool";
    s.graph.set_same_question(Some(Rc::new(rule)));
    assert_eq!(s.new_names(&s.seo_only), first[1..], "the hidden entry's no-SIM step answers nothing");
    assert_eq!(s.new_names(&s.all), ["Shadowrocket"]);
    // The two warm-ups' vectors make the same answer without the rule (the fallback: close, "warm" in common).
    s.graph.set_same_question(None);
    s.graph.set_concept_similarity(Some(Rc::new(|a, b| Some(if warm_ups(a, b) { 0.95 } else { 0.5 }))));
    assert_eq!(s.new_names(&s.seo_only), first[1..]);
}

/// novelty: a concept that names the entry's title or its cluster's topic is not new
#[rt::test]
async fn novelty_never_the_topic() {
    let s = graph_fixture();
    let nodes = [
        on("topic-tables", "Competitor tables", &["p1", "p2", "p3"]),
        on("tactic-title", "Build a comparison page for SaaS tools", &["p1"]),
        on("tactic-tables", "Competitor tables in every review", &["p1"]),
        on("tactic-claim", "Warm up for 48 hours", &["p1"]),
    ];
    s.load(&nodes, &[]).await;
    // P1's title, "Comparison page for SaaS"; no cluster drawn yet.
    assert_eq!(s.new_names(&s.seo_only), ["Competitor tables in every review", "Warm up for 48 hours"]);
    s.draw(None, None, &s.seo_only).await;
    assert_eq!(s.novelty("p1", &s.seo_only).cluster, cluster("Competitor tables", 3));
    assert_eq!(s.new_names(&s.seo_only), ["Warm up for 48 hours"], "the cluster's topic, on all of its entries");
}

/// novelty reads the latest graph drawn for the scope at any k and limit (insights' graph counts)
#[rt::test]
async fn novelty_reads_the_latest_graph_at_any_k() {
    let s = graph_fixture();
    s.load(&[on("topic-shared", "Comparison pages", &["p1", "p2", "p3"])], &[]).await;
    s.draw(Some(2), Some(2_000), &s.seo_only).await;
    assert_eq!(s.novelty("p1", &s.seo_only).cluster, cluster("Comparison pages", 3));
}

/// clustersForSaved: the cluster of the saved entry's nearest drawn neighbours, from the graph already drawn, never other entries of the save
#[rt::test]
async fn clusters_for_saved() {
    let s = graph_fixture();
    s.put_all(&["s1", "s2", "s3"]);
    let saved = ["s1", "s2", "s3"].map(ke);
    let clusters = || -> Vec<Option<KnowledgeClusterRef>> { s.similarity.clusters_for_saved(&saved, &s.seo_only).into_values().collect() };
    assert_eq!(clusters(), [None, None, None], "answered at once: no graph drawn yet");

    // The graph drawn before the save's entries were embedded (they are not among its nodes).
    s.draw(None, None, &s.seo_only).await;
    s.near(&[("s1", 10, 0.97)]); // beside P1..P3
    s.set("s2", around(DIMS, 10, 11, 0.99)); // beside S1 only
    // S2's only close neighbour is in the same save; S3 is not embedded.
    assert_eq!(clusters(), [cluster("comparison pages", 3), None, None]);
    s.index_on.set(false);
    assert_eq!(clusters(), [None, None, None]);
}

/// similar: an entry close in meaning alone, sharing no concept though both are linked, is listed only at the two entries' usual closeness
#[rt::test]
async fn similar_close_in_meaning_alone() {
    let s = setup();
    // A hub: ten entries sit around it (0.97), so its usual closeness is high; it is 0.85 from A.
    let away = |cos: f64| (1.0 - cos * cos).sqrt();
    let mut hub = vec![0.0_f64; DIMS];
    (hub[0], hub[1]) = (0.85, away(0.85));
    let single = |vector: &[f64]| vector.iter().map(|x| *x as f32).collect::<Vec<f32>>();
    s.put_all(&["a", "hub", "k", "n1", "n2", "s"]);
    s.set("a", axis(DIMS, 0));
    s.set("hub", single(&hub));
    for j in 0..10 {
        let name = format!("m{j}");
        s.put_all(&[&name]);
        let mut vector: Vec<f64> = hub.iter().map(|x| 0.97 * x).collect();
        vector[2 + j] += away(0.97);
        s.set(&name, single(&vector));
    }
    s.near(&[
        ("k", 12, 0.88), // close to A, near nothing else: above both usual closenesses
        ("n1", 13, 0.89),
        ("n2", 14, 0.89),
        ("s", 15, 0.85), // as close as the hub, but shares a concept
    ]);
    let nodes = [
        on("tactic-a", "Warm up the account", &["a", "s"]),
        on("tactic-k", "Self-host a VPN", &["k"]),
        on("tactic-hub", "Earn third-party coverage", &["hub"]),
    ];
    s.load(&nodes, &[]).await;
    let similar = s.entry("a", &s.all).similar;
    let listed = names(&similar);
    assert!(!listed.contains(&"hub"), "{listed:?}");
    assert!(listed.contains(&"k") && listed.contains(&"s"), "{listed:?}");
    assert!(listed.contains(&"n1"), "an unlinked entry is no sign of another topic");
    // Unlinked, the hub is listed as before.
    s.load(&nodes[..2], &[]).await;
    let similar = s.entry("a", &s.all).similar;
    assert!(names(&similar).contains(&"hub"), "{:?}", names(&similar));
}

/// novelty: a tool another visible entry names in its text is not new; one only a hidden entry names is
#[rt::test]
async fn novelty_never_a_tool_named_elsewhere() {
    let s = graph_fixture();
    s.load(&[typed("tool-findmy", "Find My iPhone", &["p1"], "Tool"), on("tactic-findmy", "Find My iPhone off", &["p1"])], &[]).await;
    let name = |phrase: &str, entries: &[&str]| s.named.borrow_mut().insert(phrase.into(), entries.iter().map(|entry| ke(entry)).collect());
    let names = || s.new_names(&s.seo_only);
    assert_eq!(names(), ["Find My iPhone off", "Find My iPhone"]);
    name("Find My iPhone", &["p1", "hidden"]);
    assert_eq!(names(), ["Find My iPhone off", "Find My iPhone"], "a hidden entry names nothing; the entry itself does not count");
    name("Find My iPhone", &["p1", "p2"]);
    assert_eq!(names(), ["Find My iPhone off"], "a tool, not a claim, is backed by a mention");
    name("Find My iPhone off", &["p2"]);
    assert_eq!(names(), ["Find My iPhone off"]);
}
