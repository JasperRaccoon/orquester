//! Port of apps/daemon/src/knowledge/search/insights.test.ts
use super::*;
use crate::knowledge::search::test_fakes::edge;
use crate::knowledge::search::test_kit::{DIMS, Setup, files_of, ke, on, setup as base, short, sorted, strings, typed};
use orq_api_5::api_pkg::{KnowledgeConceptPair, KnowledgeConceptRef, KnowledgeInsightsTotals, KnowledgeVisibility};
use orq_knowledge_linking_1::knowledge::ports::KnowledgePairCheckVerdict;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::around;
use orq_knowledge_search_1::knowledge::search::graph::{ConceptMergeOverlay, SimilarConceptHit};
use orq_knowledge_search_1::knowledge::search::same_question::SameQuestionConcept;
use orq_knowledge_search_2::knowledge::search::cluster_labels::{KnowledgeClusterLabel, KnowledgeClusterLabelsPort};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityGraphOptions;
use rt::json::Value;
use rt::re;
use std::cell::Cell;
use std::collections::BTreeMap;

// Insights (phase 2 spec, "Cross-graph derivations and insights") over three topic clusters in the fake index (minimum 0.3, good 0.5, strong 0.7):
// P1..P4, Q1..Q4 and R1..R3, each group 0.9 apart and orthogonal to the others; H is in the Ads collection (hidden from an SEO chat) beside R.

struct Fixture {
    s: Setup,
    insights: Rc<KnowledgeInsights>,
    queued: Rc<RefCell<HashSet<String>>>,
    /// Claim name → the entries whose text states its figure (`stating`).
    stated: Rc<RefCell<HashMap<String, Vec<String>>>>,
}

fn marketing() -> Value {
    on("topic-marketing", "Marketing", &["p1", "p2", "p3", "p4", "q1", "q2", "r1", "r2", "r3"])
}
/// An edge without provenance.
fn link(id: &str, from: &str, to: &str, r#type: &str) -> Value {
    edge(id, from, to, None, r#type)
}

async fn setup() -> Fixture {
    let s = base();
    let queued: Rc<RefCell<HashSet<String>>> = Rc::default();
    let stated: Rc<RefCell<HashMap<String, Vec<String>>>> = Rc::default();
    let (asked, texts) = (queued.clone(), stated.clone());
    let insights = KnowledgeInsights::new(KnowledgeInsightsOptions {
        store: s.store.clone(),
        graph: s.graph.clone(),
        similarity: s.similarity.clone(),
        index: s.options.index.clone(),
        summary: s.options.summary.clone(),
        pair_checks: s.options.pair_checks.clone(),
        pair_checks_revision: s.options.pair_checks_revision.clone(),
        link_gap_queued: Some(Rc::new(move |a, b| asked.borrow().contains(&format!("{a} {b}")))),
        stating: Some(Rc::new(move |claim| texts.borrow().get(claim).cloned().unwrap_or_default())),
    });
    for (prefix, base, side, size) in [("p", 0, 3, 4), ("q", 1, 7, 4), ("r", 2, 11, 3)] {
        for i in 1..=size {
            let name = format!("{prefix}{i}");
            let title = format!("{} note {i}", prefix.to_uppercase());
            s.store.put(&ke(&name), &format!("body {name}"), &["kc_seo"], |meta| meta.title = title, true);
            s.set(&name, around(DIMS, base, side + i - 1, 0.95));
        }
    }
    s.store.put(&ke("h"), "body h", &["kc_ads"], |meta| meta.title = "Hidden note".into(), true);
    s.set("h", around(DIMS, 2, 14, 0.95));
    let nodes = [
        marketing(),
        // Q1, Q2 share each of these with Q3 or Q4; Q3 and Q4 share nothing: a link gap.
        on("topic-qa", "Queues", &["q1", "q2", "q3"]),
        on("topic-qb", "Queue tooling", &["q1", "q2", "q4"]),
        // P1 ties its cluster to Q and to R through concepts only it and one other entry have.
        on("tactic-bq", "Bridge to Q", &["p1", "q1"]),
        on("tactic-br", "Bridge to R", &["p1", "r1"]),
        // P2 reaches Q only; P3 reaches Q through a person (never a bridge) and R through a tactic.
        on("tactic-pq", "P2 and Q2", &["p2", "q2"]),
        typed("person-x", "Someone", &["p3", "q3"], "Person"),
        on("tactic-p3r", "P3 and R2", &["p3", "r2"]),
        // P4 reaches Q, and R only through the hidden entry.
        on("tactic-p4q", "P4 and Q4", &["p4", "q4"]),
        on("tactic-p4h", "P4 and H", &["p4", "h"]),
        // Single-source claims, a topic that is not a claim, a hidden entry's own claim, one shared with it. Solo tactic and Solo metric are about
        // topics two of their cluster's other entries discuss.
        on("topic-pa", "Pricing tables", &["p2", "p3"]),
        on("topic-ra", "Retention", &["r2", "r3"]),
        on("tactic-solo1", "Solo tactic", &["p1"]),
        on("rule-solo2", "Solo rule", &["p1"]),
        on("metric-solo3", "Solo metric up 20%", &["r1"]),
        on("topic-solo", "Solo topic", &["q1"]),
        on("tactic-secret", "Secret claim", &["h"]),
        on("tactic-hidshare", "Shared with H", &["p2", "h"]),
        // Contradictions.
        on("tactic-c1", "Daily posting", &["q2"]),
        on("tactic-c2", "Weekly posting", &["r3"]),
        on("tactic-cs", "Hidden disagreement", &["h"]),
    ];
    let edges = [
        link("x1", "tactic-c1", "tactic-c2", "contradicts"),
        link("x2", "tactic-cs", "tactic-c1", "contradicts"),
        link("t1", "tactic-solo1", "topic-pa", "about"),
        link("t2", "metric-solo3", "topic-ra", "measures"),
    ];
    s.load(&nodes, &edges).await;
    Fixture { s, insights, queued, stated }
}
impl Fixture {
    async fn list(&self, scope: &KnowledgeScope) -> KnowledgeInsightsResponse {
        self.insights.list(KnowledgeInsightsListOptions::default(), scope).await
    }
    async fn seo(&self) -> KnowledgeInsightsResponse {
        self.list(&self.s.seo_only).await
    }
    async fn limited(&self, limit: i64, scope: &KnowledgeScope) -> KnowledgeInsightsResponse {
        self.insights.list(KnowledgeInsightsListOptions { limit: Some(limit) }, scope).await
    }
    /// The single-source claims a scope is shown.
    async fn listed(&self, scope: &KnowledgeScope) -> Vec<String> {
        self.list(scope).await.single_source.into_iter().map(|item| item.concept.id).collect()
    }
    /// The bridges an SEO chat is shown: each entry and the concepts that tie it.
    async fn bridges(&self) -> Vec<(String, Vec<String>)> {
        let bridges = self.seo().await.bridges;
        bridges.iter().map(|bridge| (short(&bridge.entry.id).to_owned(), strings(bridge.concepts.iter().map(|concept| &concept.id)))).collect()
    }
    /// Its cluster as insights name it, from the similarity graph insights read.
    async fn cluster_of(&self, name: &str) -> KnowledgeClusterRef {
        let query = KnowledgeSimilarityGraphOptions { limit: Some(2_000), ..Default::default() };
        let graph = self.s.similarity.graph(query, &self.s.seo_only).await;
        let cluster = &graph.clusters[graph.nodes.iter().find(|node| node.id == ke(name)).unwrap().cluster as usize];
        KnowledgeClusterRef { label: cluster.label.clone(), size: cluster.size }
    }
    /// Save P1 again (`body p1`) under this title and kind.
    fn resave(&self, name: &str, title: &str, kind: Option<&str>) {
        let change = |meta: &mut KnowledgeEntryMeta| {
            meta.title = title.into();
            if let Some(kind) = kind {
                meta.kind = kind.into();
            }
        };
        self.s.store.put(&ke(name), &format!("body {name}"), &["kc_seo"], change, true);
    }
}

fn tied(entry: &str, concepts: &[&str]) -> (String, Vec<String>) {
    (entry.into(), strings(concepts))
}
/// The two sides of each, by short name.
fn pairs(items: &[KnowledgeContradiction]) -> Vec<[&str; 2]> {
    items.iter().map(|item| [short(&item.a.id), short(&item.b.id)]).collect()
}
fn gap_pairs(response: &KnowledgeInsightsResponse) -> Vec<[&str; 2]> {
    response.gaps.iter().map(|gap| [short(&gap.a.id), short(&gap.b.id)]).collect()
}
fn names(entries: &[KnowledgeEntrySummary]) -> Vec<String> {
    strings(entries.iter().map(|entry| short(&entry.id)))
}
fn tactic(id: &str, name: &str) -> KnowledgeConceptRef {
    KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: "tactic".into() }
}
/// The two concepts are one, or these two.
fn answers(a: &SameQuestionConcept, b: &SameQuestionConcept, pair: [&str; 2]) -> bool {
    a.id == b.id || sorted([&a.id, &b.id]) == pair
}

/// bridges: an entry whose distinctive topic concepts reach two other clusters; people and hidden entries never count
#[rt::test]
async fn bridges_reach_two_other_clusters() {
    let f = setup().await;
    let seo = f.seo().await;
    assert_eq!(seo.bridges.len(), 1);
    let bridge = &seo.bridges[0];
    assert_eq!(bridge.entry.id, ke("p1"));
    assert_eq!(bridge.clusters, [f.cluster_of("p1").await, f.cluster_of("q1").await, f.cluster_of("r1").await]);
    assert_eq!(bridge.concepts, [tactic("tactic-bq", "Bridge to Q"), tactic("tactic-br", "Bridge to R")]);
    assert_eq!(seo.totals.bridges, 1);
    // The whole base: P4 and P2 reach R through H too (as many clusters and concepts as P1: newest first).
    let all = f.list(&f.s.all).await;
    assert_eq!(all.bridges.iter().map(|bridge| short(&bridge.entry.id)).collect::<Vec<_>>(), ["p4", "p2", "p1"]);
    assert!(!format!("{:?}", seo.bridges).contains("P4 and H"), "a concept that only reaches a hidden entry ties nothing");
    let shown = format!("{seo:?}");
    assert!(!shown.contains(&ke("h")) && !shown.contains("Hidden note"));
}

/// bridges: never a survey, nor a cluster reached through one common concept alone (a one-word name, a metric, a name other entries use)
#[rt::test]
async fn bridges_are_never_surveys_nor_weak_ties() {
    let f = setup().await;
    let reload = async |extra: Vec<Value>| {
        let nodes: Vec<Value> = [marketing(), on("tactic-bq", "Bridge to Q", &["p1", "q1"])].into_iter().chain(extra).collect();
        f.s.load(&nodes, &[]).await;
    };
    reload(vec![on("tactic-br", "Bridge to R", &["p1", "r1"])]).await;
    assert_eq!(f.bridges().await, [tied("p1", &["tactic-bq", "tactic-br"])]);

    // P1, a synthesis, restates its sources.
    f.resave("p1", "P note 1", Some("synthesis"));
    assert!(f.bridges().await.is_empty());
    f.resave("p1", "P note 1", Some("post"));

    // R through a one-word tool, a metric, or a name a third entry uses as another type: no bridge.
    let ios = || typed("tool-ios", "iOS", &["p1", "r1"], "Tool");
    let cac = || typed("metric-cac", "CAC payback", &["p1", "r1"], "Metric");
    let ads = typed("channel-ads", "Paid ads", &["p1", "r1"], "Channel");
    let platform = typed("platform-ads", "Paid ads", &["q2", "q3", "q4"], "Platform");
    for weak in [vec![ios()], vec![cac()], vec![ads, platform]] {
        let id = weak[0]["id"].clone();
        reload(weak).await;
        assert!(f.bridges().await.is_empty(), "{id}");
    }
    // Two weak concepts together tie it.
    reload(vec![ios(), cac()]).await;
    assert_eq!(f.bridges().await, [tied("p1", &["tactic-bq", "tool-ios", "metric-cac"])]);
}

/// Names P1's cluster once given a label.
#[derive(Default)]
struct OneLabel {
    label: RefCell<Option<String>>,
    revision: Cell<i64>,
}
impl KnowledgeClusterLabelsPort for OneLabel {
    fn label_for(&self, member_ids: &[String], _hidden: &dyn Fn(&str) -> bool) -> Option<KnowledgeClusterLabel> {
        let label = self.label.borrow().clone().filter(|_| member_ids.contains(&ke("p1")))?;
        Some(KnowledgeClusterLabel { label, sources: member_ids.into() })
    }
    fn request(&self, _clusters: &[Vec<String>]) {}
    fn revision(&self) -> i64 {
        self.revision.get()
    }
}

/// an LLM cluster name added after insights were computed shows in them: the labels' revision is part of the cache key
#[rt::test]
async fn a_cluster_name_added_later_shows() {
    let f = setup().await;
    let port = Rc::<OneLabel>::default();
    f.s.similarity.connect_cluster_labels(Some(port.clone()));
    let label = async || {
        let response = f.seo().await;
        let item = response.single_source.into_iter().find(|item| item.entry.id == ke("p1")).unwrap();
        item.cluster.and_then(|cluster| cluster.label)
    };
    assert_ne!(label().await.as_deref(), Some("Pricing pages"));
    port.label.replace(Some("Pricing pages".into()));
    port.revision.set(1);
    assert_eq!(label().await.as_deref(), Some("Pricing pages"));
}

/// single-source: claims on exactly one visible entry in a cluster of 3 or more whose topic its peers discuss, most discussed first
#[rt::test]
async fn single_source_claims_of_a_discussed_topic() {
    let f = setup().await;
    let seo = f.seo().await;
    // Solo metric: both of R1's peers link to Retention, which it measures (2 of 2); Solo tactic: two of P1's three peers link to Pricing tables (2 of
    // 3). Every other claim on one entry is about nothing its cluster discusses: Solo rule and the claims shared with the hidden entry have no topic,
    // Daily and Weekly posting only each other (in other clusters).
    let listed: Vec<(&str, &str)> = seo.single_source.iter().map(|item| (item.concept.id.as_str(), short(&item.entry.id))).collect();
    assert_eq!(listed, [("metric-solo3", "r1"), ("tactic-solo1", "p1")]);
    assert_eq!(seo.single_source[0].cluster, Some(f.cluster_of("r1").await));
    assert_eq!(seo.single_source[1].cluster, Some(f.cluster_of("p1").await));
    assert_eq!(seo.totals.single_source, 2);
    let one = f.limited(1, &f.s.seo_only).await;
    assert_eq!(one.single_source.iter().map(|item| item.concept.id.as_str()).collect::<Vec<_>>(), ["metric-solo3"]);
    assert!(!format!("{seo:?}").contains("Secret claim"), "a hidden entry's own claim is never listed");

    // A survey entry (a synthesis) restates its sources: never the single source of a claim.
    f.resave("p1", "P note 1", Some("synthesis"));
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3"]);
}

/// single-source: never a claim another visible entry backs in other words, nor a rule; saved posts before notes
#[rt::test]
async fn single_source_never_a_backed_claim() {
    let f = setup().await;
    // Solo rule is about Pricing tables too now: a claim of its cluster's topic, yet a rule.
    let nodes = [
        marketing(),
        on("topic-pa", "Pricing tables", &["p2", "p3"]),
        on("topic-ra", "Retention", &["r2", "r3"]),
        on("tactic-solo1", "Solo tactic", &["p1"]),
        on("rule-solo2", "Solo rule", &["p1"]),
        on("metric-solo3", "Solo metric up 20%", &["r1"]),
        on("tactic-solo1-reworded", "Solo tactic, reworded", &["q1"]),
        on("metric-solo3-hidden", "Solo metric, as H says it", &["h"]),
    ];
    let edges = [
        link("t1", "tactic-solo1", "topic-pa", "about"),
        link("t1r", "rule-solo2", "topic-pa", "about"),
        link("t2", "metric-solo3", "topic-ra", "measures"),
    ];
    f.s.load(&nodes, &edges).await;
    assert_eq!(f.listed(&f.s.all).await, ["metric-solo3", "tactic-solo1"], "a rule restates a policy: never listed");

    // Q1 says Solo tactic in other words; only H (hidden from SEO) says Solo metric in other words.
    let backing = |id: &str| match id {
        "tactic-solo1" => strings(["tactic-solo1-reworded"]).into(),
        "metric-solo3" => strings(["metric-solo3-hidden"]).into(),
        _ => Rc::default(),
    };
    f.s.graph.set_backing_concepts(Some(Rc::new(backing)), None);
    assert!(f.listed(&f.s.all).await.is_empty(), "backed elsewhere");
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3"], "a hidden entry backs nothing");

    // A saved post's claim comes before a research note's, however central the note's is.
    f.s.graph.set_backing_concepts(None, None);
    f.resave("r1", "R note 1", Some("research note"));
    f.resave("p1", "P note 1", Some("post"));
    assert_eq!(f.listed(&f.s.seo_only).await, ["tactic-solo1", "metric-solo3"]);
}

/// single-source: never a claim another visible entry answers the same question of, a compound whose main step another names, or one naming its
/// cluster's topic
#[rt::test]
async fn single_source_never_an_answered_claim() {
    let f = setup().await;
    let load = async |solo: &str, extra: Option<Value>| {
        let nodes = [
            marketing(),
            on("topic-pa", "Pricing tables", &["p2", "p3"]),
            on("topic-ra", "Retention", &["r2", "r3"]),
            on("tactic-solo1", solo, &["p1"]),
            on("metric-solo3", "Solo metric up 20%", &["r1"]),
            on("tactic-warm-q3", "3-5 days of warming up", &["q3"]),
            on("tactic-warm-h", "Two days of warming up", &["h"]),
            on("tactic-nosim-q3", "No SIM card in the phone", &["q3"]),
        ];
        let nodes: Vec<Value> = nodes.into_iter().chain(extra).collect();
        let edges = [link("t1", "tactic-solo1", "topic-pa", "about"), link("t2", "metric-solo3", "topic-ra", "measures")];
        f.s.load(&nodes, &edges).await;
    };
    load("Warm up for 48 hours", None).await;
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3", "tactic-solo1"]);
    // Concept families (or the fallback) say the 48 hours and the 3-5 days answer one question.
    f.s.graph.set_same_question(Some(Rc::new(|a, b| answers(a, b, ["tactic-solo1", "tactic-warm-q3"]))));
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3"], "Q3 answers the same question");
    f.s.graph.set_same_question(Some(Rc::new(|a, b| answers(a, b, ["tactic-solo1", "tactic-warm-h"]))));
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3", "tactic-solo1"], "only the hidden entry does");
    assert_eq!(f.listed(&f.s.all).await, ["metric-solo3"]);
    f.s.graph.set_same_question(None);

    // A compound: its main step said elsewhere is enough; a detail only it adds is not worth checking.
    load("Remove the SIM card and stay on VPN 24/7", None).await;
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3"], "Q3 has no SIM card either");
    load("Stay on VPN 24/7 and remove the SIM card", None).await;
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3", "tactic-solo1"], "its main step, staying on a VPN, is its own");

    // The cluster's topic: what most of P1's cluster links to is no claim P1 makes alone.
    load("Pricing tables for every plan", Some(on("topic-pricing", "Pricing tables for plans", &["p2", "p3", "p4"]))).await;
    assert_eq!(f.listed(&f.s.seo_only).await, ["metric-solo3"]);
}

/// contradictions: graph and checked, checked first; a hidden entry is never on either side
#[rt::test]
async fn contradictions_graph_and_checked() {
    let f = setup().await;
    f.s.checks.contradicts("p1", "p2", "P1 says annual, P2 monthly");
    f.s.checks.contradicts("h", "p1", "hidden note");
    let seo = f.seo().await;
    assert_eq!(pairs(&seo.contradictions), [["p1", "p2"], ["q2", "r3"]]);
    let [checked, graph] = &seo.contradictions[..] else { panic!("{seo:?}") };
    assert_eq!((checked.similarity, checked.source, &checked.pairs), (Some(0.9025), KnowledgeContradictionSource::Checked, &vec![]));
    assert_eq!(checked.note.as_deref(), Some("P1 says annual, P2 monthly"));
    let posting = KnowledgeConceptPair { from: tactic("tactic-c1", "Daily posting"), to: tactic("tactic-c2", "Weekly posting") };
    assert_eq!((graph.similarity, graph.source, &graph.pairs), (Some(0.0), KnowledgeContradictionSource::Graph, &vec![posting]));
    assert_eq!(graph.note, None);
    let shown = format!("{seo:?}");
    assert!(!shown.contains("hidden note") && !shown.contains("Hidden disagreement"));
    assert_eq!(f.list(&f.s.all).await.totals.contradictions, 4);
}

/// link gaps: very close linked entries that share no concept, `queued` from the re-linker; hidden entries never
#[rt::test]
async fn link_gaps() {
    let f = setup().await;
    f.queued.borrow_mut().insert(format!("{} {}", ke("q3"), ke("q4")));
    let seo = f.seo().await;
    assert_eq!(gap_pairs(&seo), [["q3", "q4"]]);
    assert_eq!((seo.gaps[0].similarity, seo.gaps[0].queued), (0.9025, true));
    let all = f.list(&f.s.all).await;
    assert!(gap_pairs(&all).as_flattened().contains(&"h"));
    assert!(!gap_pairs(&seo).as_flattened().contains(&"h"));
    // `queued` is read per response, not cached.
    f.queued.borrow_mut().clear();
    assert!(!f.seo().await.gaps[0].queued);
}

/// link gaps: once concept vectors are ready, only pairs where a claim of one is close to a claim of the other; never a survey
#[rt::test]
async fn link_gaps_with_concept_vectors() {
    let f = setup().await;
    let nodes = [
        on("topic-qa", "Queues", &["q1", "q2", "q3"]),
        on("topic-qb", "Queue tooling", &["q1", "q2", "q4"]),
        on("tactic-retry", "Retry with backoff", &["q3"]),
        on("tactic-backoff", "Back off, then retry", &["q4"]),
        typed("tool-redis", "Redis", &["q4"], "Tool"),
    ];
    f.s.load(&nodes, &[]).await;
    let close: Rc<RefCell<HashMap<&str, &str>>> = Rc::default();
    let near = close.clone();
    f.s.graph.set_similar_concepts(Some(Rc::new(move |id| {
        near.borrow().get(id).map(|other| SimilarConceptHit { id: (*other).into(), similarity: 0.95 }).into_iter().collect()
    })));
    f.s.graph.set_backing_concepts(Some(Rc::new(|_| Rc::default())), Some(Rc::new(|| true)));
    assert!(gap_pairs(&f.seo().await).is_empty(), "close in meaning, no claim of theirs close: no gap");
    close.borrow_mut().insert("tool-redis", "tactic-retry");
    f.s.graph.backing_moved(); // as a complete vector computation announces
    assert!(gap_pairs(&f.seo().await).is_empty(), "only claims count");
    close.borrow_mut().insert("tactic-retry", "tactic-backoff");
    f.s.graph.backing_moved();
    assert_eq!(gap_pairs(&f.seo().await), [["q3", "q4"]]);
    f.resave("q3", "Q note 3", Some("synthesis"));
    assert!(gap_pairs(&f.seo().await).is_empty(), "a survey is never a side");
}

/// limit applies to every list after totals are counted; a pair-check change or a narrower scope is computed anew
#[rt::test]
async fn limit_applies_after_the_totals() {
    let f = setup().await;
    let full = f.list(&f.s.all).await;
    let one = f.limited(1, &f.s.all).await;
    assert_eq!(one.totals, full.totals);
    let lengths = [one.contradictions.len(), one.bridges.len(), one.single_source.len(), one.gaps.len()];
    let totals = [full.totals.contradictions, full.totals.bridges, full.totals.single_source, full.totals.gaps];
    assert_eq!(lengths.map(|length| length as i64), totals.map(|total| total.min(1)));
    assert!(full.totals.single_source > 1 && full.totals.contradictions > 1);

    let before = f.seo().await;
    f.s.checks.push("q2", "r3", KnowledgePairCheckVerdict::Consistent, None);
    assert_eq!(f.seo().await, before, "cached until the pair checks' revision moves");
    f.s.checks.changed();
    assert_eq!(f.seo().await.totals.contradictions, before.totals.contradictions - 1);

    let narrowed = f.list(&f.s.scope(&KnowledgeVisibility::All, Some(&["kc_ads"]))).await;
    assert_eq!(narrowed, KnowledgeInsightsResponse::default());
}

/// without vectors or concepts: contradictions and checks still count, the rest is empty
#[rt::test]
async fn without_vectors_or_concepts() {
    let f = setup().await;
    f.s.index.model.replace(None);
    let result = f.seo().await;
    assert_eq!(pairs(&result.contradictions), [["q2", "r3"]]);
    assert_eq!(result.contradictions[0].similarity, None);
    assert!(result.bridges.is_empty() && result.single_source.is_empty() && result.gaps.is_empty());
    f.s.load(&[], &[]).await;
    f.s.index.model.replace(Some("fake/model".into()));
    assert_eq!(f.seo().await.totals, KnowledgeInsightsTotals::default());
}

/// concept merges into a hidden concept never name it: insights, clusters, similar entries and novelty
#[rt::test]
async fn merges_into_a_hidden_concept_never_name_it() {
    let f = setup().await;
    // Both kept concepts come from the hidden entry only; the visible ones are folded into them.
    let fold = |id: &str, into: &str, merged: &str| ConceptMergeOverlay {
        id: id.into(),
        r#type: "tactic".into(),
        into: into.into(),
        merged: strings([merged]),
        similarity: 0.95,
        created_at: "2026-10-27T10:00:00.000Z".into(),
    };
    f.s.graph.set_concept_merges(vec![fold("cm_solo", "tactic-secret", "tactic-solo1"), fold("cm_weekly", "tactic-cs", "tactic-c2")]);
    let assert_no_leak = |shown: String| assert!(!re!("Secret claim|Hidden disagreement|tactic-secret|tactic-cs").test(&shown), "{shown}");
    let seo = f.seo().await;
    assert_no_leak(format!("{seo:?}"));
    // x2 (no provenance) is visible now that both its ends are; it shows the visible concept's name.
    let (daily, weekly) = (tactic("tactic-c1", "Daily posting"), tactic("tactic-c2", "Weekly posting"));
    let q2 = seo.contradictions.iter().find(|item| item.a.id == ke("q2")).unwrap();
    let expected = [KnowledgeConceptPair { from: daily.clone(), to: weekly.clone() }, KnowledgeConceptPair { from: weekly, to: daily }];
    assert_eq!(q2.pairs, expected);
    assert!(format!("{:?}", seo.single_source).contains("Solo tactic"));
    let (similarity, scope) = (&f.s.similarity, &f.s.seo_only);
    let query = KnowledgeSimilarityGraphOptions { limit: Some(2_000), ..Default::default() };
    assert_no_leak(format!("{:?}", similarity.graph(query, scope).await));
    assert_no_leak(format!("{:?}", similarity.for_entry(&ke("p1"), scope)));
    let novelty = similarity.novelty(&ke("p1"), scope).unwrap();
    assert_no_leak(format!("{novelty:?}"));
    assert!(novelty.new_concepts.contains(&tactic("tactic-solo1", "Solo tactic")));
    // Everything visible: the kept concepts as they are.
    assert!(format!("{:?}", f.list(&f.s.all).await).contains("Hidden disagreement"));
}

/// conceptCentrality: the share of an entry's concepts that are the concept or its neighbours
#[test]
fn concept_centrality_of_an_entry() {
    let neighbours = |id: &str| -> Rc<[String]> {
        if id == "tactic-warm-up" { strings(["tool-proxy", "channel-tiktok", "tool-elsewhere"]).into() } else { Rc::default() }
    };
    let share = |concepts: Vec<String>| concept_centrality("tactic-warm-up", &concepts.into_iter().collect(), &neighbours);
    assert_eq!(share(strings(["tactic-warm-up", "tool-proxy", "channel-tiktok", "topic-other"])), 3.0 / 4.0);
    let guide = (0..99).map(|i| format!("topic-{i}")).chain(["tactic-warm-up".into()]).collect();
    assert_eq!(share(guide), 1.0 / 100.0, "a side remark of a long guide");
    assert_eq!(share(Vec::new()), 0.0);
}

/// bridges: a named example (a product, an app) ties nothing, nor one rule or a figureless result; advice or a result with a figure does
#[rt::test]
async fn a_named_example_ties_nothing() {
    let f = setup().await;
    let reload = async |extra: Vec<Value>| {
        let nodes: Vec<Value> = [marketing(), on("tactic-bq", "Bridge to Q", &["p1", "q1"])].into_iter().chain(extra).collect();
        f.s.load(&nodes, &[]).await;
    };
    let r = &["p1", "r1"];
    for weak in [
        typed("product-app", "Penelope's pregnancy app", r, "Product"),
        typed("app-x", "Some tracker app", r, "App"),
        typed("rule-gating", "Custom review prompts / review gating prohibited", r, "Rule"),
        typed("result-views", "Views on a new IG account", r, "Result"),
    ] {
        let id = weak["id"].clone();
        reload(vec![weak]).await;
        assert!(f.bridges().await.is_empty(), "{id}");
    }
    reload(vec![typed("result-figure", "1.3M views on a new IG account", r, "Result")]).await;
    assert_eq!(f.bridges().await, [tied("p1", &["tactic-bq", "result-figure"])]);
    // Two weak ones together still tie a cluster.
    reload(vec![typed("rule-gating", "Review gating prohibited", r, "Rule"), typed("tool-sdk", "Review SDK", r, "Tool")]).await;
    assert_eq!(f.bridges().await, [tied("p1", &["tactic-bq", "rule-gating", "tool-sdk"])]);
}

fn found(a: &str, b: &str, pairs: &[KnowledgeConceptPair], note: Option<&str>) -> KnowledgeContradictionFound {
    KnowledgeContradictionFound { a: a.into(), b: b.into(), pairs: pairs.to_vec(), note: note.map(Into::into), ..Default::default() }
}
fn same(x: &KnowledgeContradictionFound, y: &KnowledgeContradictionFound, agreed: bool) -> bool {
    same_point(x, y, &|_| None, SamePointOptions { agreed })
}

/// contradictions that make the same point against one entry are shown once, the others as `also`
#[rt::test]
async fn contradictions_making_one_point_are_shown_once() {
    let f = setup().await;
    let checks = &f.s.checks;
    let q2 = "P1 claims a self-hosted Hetzner VPS makes TikTok see a normal home user. Q2 claims such an IP is labelled datacenter by IP vendors.";
    checks.contradicts("p1", "q2", q2);
    let r2 = "R2 says a residential IP beats a datacenter one. P1 says a self-hosted Hetzner VPS makes TikTok see a normal home user.";
    checks.contradicts("p1", "r2", r2);
    checks.contradicts("p1", "q1", "P1 says to post daily; Q1 says weekly is enough.");
    checks.changed();
    let seo = f.seo().await;
    let p1s: Vec<_> = seo.contradictions.iter().filter(|item| item.a.id == ke("p1") || item.b.id == ke("p1")).cloned().collect();
    assert_eq!(pairs(&p1s), [["p1", "q1"], ["p1", "q2"]]);
    let also: Vec<_> = p1s.iter().map(|item| names(item.also.as_deref().unwrap_or_default())).collect();
    assert_eq!(also, [strings::<&str>([]), strings(["r2"])]);
    assert_eq!(p1s[0].also_joins, None);
    let joins = p1s[1].also_joins.as_ref().unwrap();
    assert_eq!((names(&joins.a), names(&joins.b)), (vec![], strings(["r2"])), "R2 makes Q2's point against P1: it joins Q2's side");
    assert_eq!(seo.totals.contradictions, seo.contradictions.len() as i64, "counted once");
    // Unit: one side in common, and the same note words or a concept pair in common.
    let concept = |id: &str, name: &str| KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: "Tactic".into() };
    let pair = KnowledgeConceptPair { from: concept("c1", "C1"), to: concept("c2", "C2") };
    let turned = KnowledgeConceptPair { from: pair.to.clone(), to: pair.from.clone() };
    let x = found("x", "y", &[pair.clone()], None);
    assert!(same(&x, &found("x", "z", &[turned], None), false), "the same concept pair, either way round");
    assert!(!same(&x, &found("w", "z", &[pair], None), false), "no side in common");
    assert!(!same(&found("x", "y", &[], Some("x says daily")), &found("x", "z", &[], None), false));
}

/// A contradiction between two of the three positions, and who joins each of its sides.
#[derive(Debug)]
struct Position {
    pair: Vec<String>,
    joins: Option<BTreeMap<String, Vec<String>>>,
}
const THREE: [&str; 3] = ["p1", "q2", "q3"];

/// Three positions on one question, as checks between P1, Q2 and Q3 (each a pair check with its verdict).
async fn three_positions(checks: &[(&str, &str, KnowledgePairCheckVerdict, &str)]) -> Vec<Position> {
    let f = setup().await;
    for (a, b, verdict, note) in checks {
        f.s.checks.push(a, b, *verdict, Some(note));
    }
    f.s.checks.changed();
    let position = |item: &KnowledgeContradiction| {
        let (a, b) = (short(&item.a.id).to_owned(), short(&item.b.id).to_owned());
        let pair = sorted([&a, &b]);
        Position { pair, joins: item.also_joins.as_ref().map(|joins| BTreeMap::from([(a, names(&joins.a)), (b, names(&joins.b))])) }
    };
    let all: Vec<Position> = f.seo().await.contradictions.iter().map(position).collect();
    all.into_iter().filter(|position| position.pair.iter().all(|name| THREE.contains(&name.as_str()))).collect()
}

/// One contradiction against `against`: its other side is joined by the third entry, its own side by none.
fn assert_folded_against(result: &[Position], against: &str) {
    let [Position { pair, joins }] = result else { panic!("{result:?}") };
    assert!(pair.iter().any(|name| name == against), "{pair:?}");
    let side = pair.iter().find(|name| *name != against).unwrap();
    let third = THREE.into_iter().find(|name| !pair.iter().any(|side| side == name)).unwrap();
    assert_eq!(*joins, Some(BTreeMap::from([(against.to_owned(), vec![]), (side.clone(), strings([third]))])));
}

/// `also`, three positions: an entry that disagrees with both sides joins neither; one that agrees with a side joins it, once
#[rt::test]
async fn also_three_positions() {
    use KnowledgePairCheckVerdict::{Consistent, Contradicts};
    // Warm up for 5–7 days (Q2), 3–5 days (P1) and 48 hours (Q3): every pair disagrees. Q3 is with neither Q2 nor P1, so no pair lists it as "also";
    // each of its disagreements is shown.
    let q2_p1 = ("q2", "p1", Contradicts, "Q2 says to warm up the account for 5-7 days; P1 says 3-5 days of warming up.");
    let triangle = three_positions(&[
        q2_p1,
        ("q3", "q2", Contradicts, "Q3 says to warm up the account for 48 hours; Q2 says to warm up for 5-7 days."),
        ("q3", "p1", Contradicts, "Q3 says to warm up the account for 48 hours; P1 says 3-5 days of warming up."),
    ])
    .await;
    assert_eq!(triangle.len(), 3, "three disagreements, none folded");
    assert!(triangle.iter().all(|item| item.joins.is_none()), "{triangle:?}");

    // Q3 warms up for 3 days: with P1 (3–5 days; checked consistent), against Q2's 5–7. It joins P1's side against Q2 (or P1 joins Q3's, whichever pair
    // ranks first), and only that side.
    let q3_q2 = ("q3", "q2", Contradicts, "Q3 says to warm up the account for 3 days; Q2 says to warm up for 5-7 days.");
    let agreeing = three_positions(&[q2_p1, q3_q2, ("q3", "p1", Consistent, "Both warm up for about three days.")]).await;
    assert_folded_against(&agreeing, "q2");

    // Unchecked between Q3 and P1: Q3 still disagrees only with Q2, so it joins P1 the same way.
    assert_folded_against(&three_positions(&[q2_p1, q3_q2]).await, "q2");
}

/// `also`: the same point against one entry made in fewer common words folds when a pair check found the two others consistent
#[rt::test]
async fn also_when_a_check_found_the_others_consistent() {
    use KnowledgePairCheckVerdict::{Consistent, Contradicts};
    // Q2 (2–3 accounts per device, and a warm-up point) and Q3 (a research note backing 2–3 per device) against P1's 5 accounts per device: their notes
    // share under half their words.
    const P1_Q2: &str = "Q2 says to create only 2-3 TikTok accounts maximum per device, while P1 recommends 5 accounts on each iPhone. They also differ on warm-up: Q2 says to start posting after 1-2 days, P1 says to warm up for 3 days.";
    const P1_Q3: &str =
        "Q3 backs the rule of 2-3 accounts per device, since a ban follows the device. P1 says to run 5 TikTok accounts on each used iPhone.";
    let (q2, q3) = (("q2", "p1", Contradicts, P1_Q2), ("q3", "p1", Contradicts, P1_Q3));
    assert_eq!(three_positions(&[q2, q3]).await.len(), 2, "not checked as agreeing: two points");
    // Q3 agrees with Q2: the same point against P1.
    let folded = three_positions(&[q2, q3, ("q3", "q2", Consistent, "Both say 2-3 accounts per device.")]).await;
    assert_folded_against(&folded, "p1");
    // same_point itself: under the usual overlap, over the agreed one.
    let x = found(&ke("p1"), &ke("q2"), &[], Some(P1_Q2));
    let y = found(&ke("p1"), &ke("q3"), &[], Some(P1_Q3));
    assert!(!same(&x, &y, false));
    assert!(same(&x, &y, true));
}

/// single-source: never the entry's own title restated, a metric that states nothing, or a figure another visible entry states
#[rt::test]
async fn single_source_never_a_restated_title_or_figure() {
    let f = setup().await;
    let listed = async || f.listed(&f.s.seo_only).await;
    let state = |entries: [&str; 2]| f.stated.borrow_mut().insert("Solo metric up 20%".into(), entries.map(ke).to_vec());
    assert_eq!(listed().await, ["metric-solo3", "tactic-solo1"]);
    f.resave("p1", "The solo tactic, explained", None);
    assert_eq!(listed().await, ["metric-solo3"], "Solo tactic restates P1's title");
    f.resave("p1", "P note 1", None);
    state(["r1", "q3"]);
    assert_eq!(listed().await, ["tactic-solo1"], "Q3's text states the figure");
    state(["r1", "h"]);
    f.s.checks.changed();
    assert_eq!(listed().await, ["metric-solo3", "tactic-solo1"], "a hidden entry states nothing");

    assert!(states_no_claim("Payment conversion rate", "Metric"));
    assert!(!states_no_claim("Payment conversion up 20%", "Metric"));
    assert!(!states_no_claim("Churn lower on annual plans", "Metric"));
    assert!(!states_no_claim("Payment conversion rate", "Result"), "metrics only");
    let start = "Start an app from zero with $300 using used iPhones and TikTok accounts";
    assert!(names_topic(start, "Starting an app from zero with $300: 3 used iPhones × 5 TikTok accounts"));
    let title = "How to create a US TikTok account and target only the US (7 steps)";
    assert!(names_topic("Making a US-based TikTok account", title));
    assert!(!names_topic("Get keywords from 1-2 star reviews", "SEO playbook for mobile app founders"));
}

/// noteStrength: figures apart or opposing words are concrete; figures that meet or a vague amount are vague (real notes)
#[test]
fn note_strength_of_real_notes() {
    // The live knowledge base's checked notes (2026-10-28).
    for note in [
        "jason says to create the TikTok account with an Outlook or Proton email, while Alex Nguyen says to use only Gmail and that Outlook, Yahoo and ProtonMail carry a significantly higher risk of the account being flagged or banned.",
        "Emanuele Totaro recommends using NordVPN (connected to Los Angeles or San Francisco) for a US TikTok account, while daniel says not to use NordVPN because it gets you shadow banned instantly, and to self-host Outline VPN instead.",
        "Alex Nguyen says to create only 2-3 TikTok accounts maximum per device, while yanme recommends 5 accounts on each iPhone.",
        "jason says to warm up an account for 48 hours before posting, while yanme says to warm up each account for 3 days.",
        "Evgeniy Mikholap says to warm up the account for 3-5 days before filling the profile and posting daily; Alex Nguyen says not to post on day one and to start posting your first video after 1-2 days of casual usage.",
        "Erikas Mališauskas says to post no more than 1 video per day in the first week, and only then up to 3 per day. yanme says to post 2 videos per account per day after a 3-day warm-up, which is during that first week.",
    ] {
        assert_eq!(note_strength(Some(note)), NoteStrength::Concrete, "{note}");
    }
    for note in [
        "Alex Nguyen says to post nothing on day one and start posting the first video after 1–2 days of casual use. Erikas Mališauskas says to wait a few days before uploading the first video.",
        "Emanuele Totaro says to warm up the account for 5-7 days; Evgeniy Mikholap says 3-5 days of warming up before filling the profile and posting.",
        "One says 2-4 accounts per device, the other 3 to 5 accounts.",
        "One posts several videos a day, the other some days.",
    ] {
        assert_eq!(note_strength(Some(note)), NoteStrength::Vague, "{note}");
    }
    let plain = "daniel says a self-hosted Outline VPN on a Hetzner VPS makes TikTok see a normal US home user, while Claude (research) says that IP is labelled datacenter/hosting, not residential, so the VPS swaps one red flag for another.";
    assert_eq!(note_strength(Some(plain)), NoteStrength::Plain);
    assert_eq!(note_strength(None), NoteStrength::Plain);
    // Numbers of different units, or not of a unit, are no figures to compare ("App Store 2.3.14", "up to 3 per day").
    let units = "Swipe 15-30 minutes a day; warm up for 3 days. App Store 2.3.14 forbids it.";
    assert_eq!(note_strength(Some(units)), NoteStrength::Plain);
}

/// contradictions rank by strength: saved posts by different authors with concrete claims first, a note's side after, vague figures last
#[rt::test]
async fn contradictions_rank_by_strength() {
    let f = setup().await;
    let authors = [
        ("q1", "Alex Nguyen", "post"),
        ("q2", "Erikas", "post"),
        ("q3", "jason", "post"),
        ("q4", "Alex Nguyen", "post"),
        ("p1", "Claude (research)", "research note"),
        ("p2", "daniel", "post"),
        ("p3", "Emanuele Totaro", "post"),
        ("p4", "Evgeniy Mikholap", "post"),
        ("r1", "jason", "post"),
        ("r2", "yanme", "post"),
    ];
    for (name, author, kind) in authors {
        let by = |meta: &mut KnowledgeEntryMeta| {
            meta.title = format!("{name} guide");
            meta.author = Some(author.into());
            meta.kind = kind.into();
        };
        f.s.store.put(&ke(name), &format!("body {name}"), &["kc_seo"], by, true);
    }
    // Weakest first as asked: the vague and the meeting figures, the note's side, then the clear ones.
    let checks = &f.s.checks;
    checks.contradicts("q1", "q2", "Alex Nguyen says to start posting after 1–2 days. Erikas says to wait a few days.");
    checks.contradicts("p3", "p4", "Emanuele Totaro says to warm up for 5-7 days; Evgeniy Mikholap says 3-5 days.");
    checks.contradicts("p1", "p2", "daniel says a VPS looks like a home user; Claude (research) says that IP is labelled datacenter.");
    checks.contradicts("q3", "q4", "jason says to sign up with Outlook; Alex Nguyen says to use only Gmail.");
    checks.contradicts("r1", "r2", "jason says to warm up for 48 hours; yanme says to warm up for 3 days.");
    checks.changed();
    let ranked = async || -> Vec<String> {
        let contradictions = f.seo().await.contradictions;
        let ours = |name: &&str| authors.iter().any(|(ours, ..)| ours == name);
        pairs(&contradictions).iter().filter(|pair| pair.iter().all(|name| ours(&name))).map(|pair| sorted(pair).join(" ")).collect()
    };
    let order = ranked().await;
    assert_eq!(order.len(), 5);
    assert_eq!(sorted(&order[..2]), ["q3 q4", "r1 r2"], "two saved posts, concrete opposing claims");
    assert_eq!(order[2], "p1 p2", "a research note's side");
    assert_eq!(sorted(&order[3..]), ["p3 p4", "q1 q2"], "vague, or figures that meet");
    // Deterministic: the same order again, from a fresh computation.
    f.s.checks.changed();
    assert_eq!(ranked().await, order);
}
