//! Port of apps/daemon/src/knowledge/search/graph.merges.test.ts
use super::test_fakes::{FakeStore, edge, load_graph, node};
use super::test_kit::{files, graph_over, only, sorted, strings};
use orq_api_5::api_pkg::{KnowledgeConcept, KnowledgeConceptRef, KnowledgeVisibility};
use orq_knowledge_search_1::knowledge::search::graph::{
    ConceptMergeOverlay, EffectiveConceptMerge, KnowledgeConceptRefDetail, KnowledgeConceptView, KnowledgeGraph, KnowledgeGraphWalkOptions,
    SimilarConceptHit, is_machine_slug,
};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use rt::json::{self, Value, with};
use rt::re;
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

// The concept-merge overlay: applied at every load and re-applied by `set_concept_merges`. Entries: E_A in A (visible
// to the profile), E_B in B (hidden from it), E_C in A.
const E_A: &str = "ke_aaaaaaaaaaaa";
const E_B: &str = "ke_bbbbbbbbbbbb";
const E_C: &str = "ke_cccccccccccc";
const E_D: &str = "ke_dddddddddddd";
const A: &str = "kc_aaaaaaaaaa";
const B: &str = "kc_bbbbbbbbbb";

fn plain(id: &str, name: &str, entries: &[&str]) -> Value {
    node(id, name, &files(entries), json!({}))
}
fn link(id: &str, from: &str, to: &str, entries: &[&str], r#type: &str) -> Value {
    edge(id, from, to, Some(&files(entries)), r#type)
}
fn nodes() -> Vec<Value> {
    let the = json!({
        "aliases": ["account warm up"],
        "attributes": { "description": { "value": "Days of normal use first", "confidence": 1 }, "period": { "value": "7 days", "confidence": 0.8 } }
    });
    vec![
        node("tactic-warm-up", "Warm up TikTok account", &files(&[E_A, E_C]), json!({ "aliases": ["TikTok warm-up"] })),
        node("tactic-warm-up-the", "Warm up the TikTok account", &files(&[E_B]), the),
        plain("tactic-warm-up-proper", "Proper warm-up of TikTok accounts", &[E_C]),
        plain("tool-tiktok", "TikTok", &[E_A, E_B]),
        plain("tactic-skip", "Skip the warm-up", &[E_A]),
    ]
}
fn edges() -> Vec<Value> {
    let context = json!({ "attributes": { "context": { "value": "One says skip it, the other insists", "confidence": 0.8 } } });
    vec![
        link("e1", "tactic-warm-up", "tool-tiktok", &[E_A], "uses"),
        link("e2", "tactic-warm-up-the", "tool-tiktok", &[E_B], "uses"),
        link("e3", "tactic-warm-up", "tactic-warm-up-the", &[E_A], "related_to"),
        edge("e4", "tactic-warm-up-proper", "tool-tiktok", None, "mentions"),
        with(link("e5", "tactic-skip", "tactic-warm-up-the", &[E_B], "contradicts"), context),
    ]
}

/// The fixture's merge under this id: `merged` folded into `into`.
fn overlay(id: &str, into: &str, merged: &[&str]) -> ConceptMergeOverlay {
    ConceptMergeOverlay {
        id: id.into(),
        r#type: "tactic".into(),
        into: into.into(),
        merged: strings(merged),
        similarity: 0.95,
        created_at: "2026-10-27T10:00:00.000Z".into(),
    }
}
fn merge() -> ConceptMergeOverlay {
    overlay("cm_warmup", "tactic-warm-up", &["tactic-warm-up-the", "tactic-warm-up-proper"])
}

struct Fixture {
    graph: Rc<KnowledgeGraph>,
    all: KnowledgeScope,
    profile: KnowledgeScope,
}
impl Fixture {
    /// Over these entries, each in one collection.
    async fn new(entries: &[(&str, &str, &str)], nodes: &[Value], edges: &[Value]) -> Self {
        let store = FakeStore::new();
        store.collection(A, "A");
        store.collection(B, "B");
        for (id, body, collection) in entries {
            store.put(id, body, &[collection], |_| {}, true);
        }
        let graph = graph_over(&store);
        load_graph(&graph, nodes, edges).await.unwrap();
        let scope = |visibility: &KnowledgeVisibility| knowledge_scope(visibility, [A, B], None);
        Self { graph, all: scope(&KnowledgeVisibility::All), profile: scope(&only(&[A])) }
    }
}
async fn fixture() -> Fixture {
    Fixture::new(&[(E_A, "a", A), (E_B, "b", B), (E_C, "c", A)], &nodes(), &edges()).await
}
/// A graph of these concepts over E_A alone.
async fn small(nodes: &[Value]) -> Fixture {
    Fixture::new(&[(E_A, "a", A)], nodes, &[]).await
}

fn ids(refs: &[KnowledgeConceptRef]) -> Vec<&str> {
    refs.iter().map(|concept| concept.id.as_str()).collect()
}
/// Each merge's id, kept concept and folded ones.
fn merges(merges: &[EffectiveConceptMerge]) -> Vec<(&str, &str, Vec<&str>)> {
    merges.iter().map(|merge| (merge.id.as_str(), merge.into.id.as_str(), ids(&merge.merged))).collect()
}
fn similar_names(view: &KnowledgeConceptView) -> Vec<&str> {
    view.similar_concepts.iter().map(|similar| similar.concept.name.as_str()).collect()
}
fn hits(hits: &[(&str, f64)]) -> Vec<SimilarConceptHit> {
    hits.iter().map(|(id, similarity)| SimilarConceptHit { id: (*id).into(), similarity: *similarity }).collect()
}
fn concept_ref(id: &str, name: &str) -> KnowledgeConceptRef {
    KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: "tactic".into() }
}

/// a merge folds concepts: edges re-pointed, self-loops and repeated edges dropped, entries and aliases unioned
#[rt::test]
async fn a_merge_folds_concepts() {
    let Fixture { graph, all, .. } = fixture().await;
    let before = graph.revision();
    graph.set_concept_merges(vec![merge()]);
    assert!(graph.revision() > before, "the revision moves");
    assert_eq!((graph.counts().nodes, graph.counts().edges), (3, 3));
    let view = graph.concept("tactic-warm-up", &all).unwrap();
    assert_eq!(sorted(&view.entry_ids), [E_A, E_B, E_C]);
    let aliases = ["TikTok warm-up", "Warm up the TikTok account", "account warm up", "Proper warm-up of TikTok accounts"];
    assert_eq!(view.concept.aliases, aliases);
    let description = view.concept.description.as_deref();
    assert_eq!(description, Some("Days of normal use first"), "the kept concept had none: the first folded one's");
    assert_eq!(view.concept.attributes["period"].value, "7 days");
    assert_eq!(ids(&view.merged_from), ["tactic-warm-up-the", "tactic-warm-up-proper"]);
    let result = graph.graph(&all, Default::default()).unwrap();
    // e1 and e2 are now the same (uses, warm-up → tiktok): one edge, both sources; e3 became a self-loop.
    let uses: Vec<_> = result.edges.iter().filter(|edge| edge.r#type == "uses").map(|edge| [&edge.id, &edge.from, &edge.to]).collect();
    assert_eq!(uses, [["e1", "tactic-warm-up", "tool-tiktok"]]);
    let find = |id: &str| result.edges.iter().find(|edge| edge.id == id);
    assert!(find("e3").is_none());
    assert_eq!(find("e4").unwrap().from, "tactic-warm-up");
    assert_eq!(find("e5").unwrap().to, "tactic-warm-up");
    // The folded concepts are gone; their ids answer the kept concept.
    assert!(!graph.has_concept("tactic-warm-up-the"));
    assert_eq!(graph.concept("tactic-warm-up-the", &all).unwrap().concept.id, "tactic-warm-up");
    assert_eq!(graph.canonical_concept_id("tactic-warm-up-proper"), "tactic-warm-up");
    assert_eq!(merges(&graph.concept_merges()), [("cm_warmup", "tactic-warm-up", vec!["tactic-warm-up-the", "tactic-warm-up-proper"])]);
    assert_eq!(sorted(ids(&graph.concepts_of_entry(E_B, &all))), ["tactic-warm-up", "tool-tiktok"]);
}

/// a repeated edge keeps the union of its sources, so it shows wherever either did
#[rt::test]
async fn a_repeated_edge_keeps_the_union_of_its_sources() {
    let Fixture { graph, profile, .. } = fixture().await;
    graph.set_concept_merges(vec![merge()]);
    let view = graph.concept("tactic-warm-up", &profile).unwrap();
    let uses = view.neighbors.iter().filter(|neighbour| neighbour.edge.r#type == "uses").count();
    assert_eq!(uses, 1, "visible through E_A although the other copy came from hidden E_B");
}

/// a scoped caller sees only folded concepts a visible entry backs, as merged-from and aliases
#[rt::test]
async fn a_scoped_caller_sees_only_visible_folded_concepts() {
    let Fixture { graph, profile, .. } = fixture().await;
    graph.set_concept_merges(vec![merge()]);
    let view = graph.concept("tactic-warm-up", &profile).unwrap();
    assert_eq!(ids(&view.merged_from), ["tactic-warm-up-proper"]);
    assert_eq!(view.concept.aliases, ["TikTok warm-up", "Proper warm-up of TikTok accounts"]);
    assert_eq!(sorted(&view.entry_ids), [E_A, E_C]);
    let visible = graph.visible_concept_merges(&profile);
    assert_eq!(visible.iter().map(|merge| ids(&merge.merged)).collect::<Vec<_>>(), [["tactic-warm-up-proper"]]);
}

/// merges survive a reload of myKG's graph; a merge whose concepts are gone is ignored
#[rt::test]
async fn merges_survive_a_reload() {
    let Fixture { graph, all, .. } = fixture().await;
    graph.set_concept_merges(vec![merge(), overlay("cm_gone", "tactic-nowhere", &["tactic-skip"])]);
    let loads = graph.load_revision();
    let loaded = Rc::new(Cell::new(0));
    let seen = loaded.clone();
    graph.on_load(Rc::new(move || seen.set(seen.get() + 1)));
    let fewer: Vec<Value> = nodes().into_iter().filter(|node| node["id"] != "tactic-warm-up-proper").collect();
    load_graph(&graph, &fewer, &edges()).await.unwrap();
    assert_eq!(loaded.get(), 1);
    assert_eq!(graph.load_revision(), loads + 1);
    assert_eq!(merges(&graph.concept_merges()), [("cm_warmup", "tactic-warm-up", vec!["tactic-warm-up-the"])]);
    assert_eq!(graph.concept("tactic-skip", &all).unwrap().concept.id, "tactic-skip");
    assert_eq!(graph.base_concepts().len(), 4, "the base graph is myKG's, before merges");
    // Nothing left to fold: no merge in effect.
    graph.set_concept_merges(vec![overlay("cm_warmup", "tactic-warm-up", &["tactic-warm-up-proper"])]);
    assert!(graph.concept_merges().is_empty());
    assert_eq!(graph.counts().nodes, 4);
}

/// the content revision moves when the files loaded or the merges in effect change, not on a reload of the same files
#[rt::test]
async fn the_content_revision_moves_with_the_content() {
    let Fixture { graph, .. } = fixture().await;
    let first = graph.content_revision();
    let loads = graph.load_revision();
    load_graph(&graph, &nodes(), &edges()).await.unwrap();
    assert_eq!(graph.load_revision(), loads + 1);
    assert_eq!(graph.content_revision(), first, "the same files");
    let mut more = nodes();
    more.push(plain("tool-extra", "Extra", &[E_A]));
    load_graph(&graph, &more, &edges()).await.unwrap();
    assert_eq!(graph.content_revision(), first + 1);
    graph.set_concept_merges(vec![merge()]);
    assert_eq!(graph.content_revision(), first + 2, "a merge took effect");
    graph.set_concept_merges(vec![merge()]);
    assert_eq!(graph.content_revision(), first + 2, "the same merges");
    graph.set_concept_merges(vec![ConceptMergeOverlay { into: "tactic-nowhere".into(), ..merge() }]);
    assert_eq!(graph.content_revision(), first + 3, "none in effect any more");
}

/// merges apply in order: a concept claimed by an earlier merge stays there; types never mix
#[rt::test]
async fn merges_apply_in_order() {
    let Fixture { graph, .. } = fixture().await;
    graph.set_concept_merges(vec![
        overlay("cm_1", "tactic-warm-up", &["tactic-warm-up-the"]),
        overlay("cm_2", "tactic-warm-up-proper", &["tactic-warm-up-the", "tactic-skip"]),
        overlay("cm_3", "tactic-warm-up-proper", &["tool-tiktok"]),
    ]);
    let expected = [("cm_1", "tactic-warm-up", vec!["tactic-warm-up-the"]), ("cm_2", "tactic-warm-up-proper", vec!["tactic-skip"])];
    assert_eq!(merges(&graph.concept_merges()), expected);
}

/// a contradicts edge keeps its context (internal), re-pointed with the merge
#[rt::test]
async fn a_contradicts_edge_keeps_its_context() {
    let Fixture { graph, all, .. } = fixture().await;
    graph.set_concept_merges(vec![merge()]);
    let internal = graph.visible_edges_of_type("contradicts", &all, None);
    let internal = internal.iter().find(|edge| edge.id == "e5").unwrap();
    assert_eq!(internal.context.as_deref(), Some("One says skip it, the other insists"));
    assert_eq!(internal.to, "tactic-warm-up");
    let drawn = graph.graph(&all, Default::default()).unwrap();
    let wire = json::to_value(drawn.edges.iter().find(|edge| edge.id == "e5").unwrap());
    assert!(wire.get("context").is_none(), "the wire edge is the contract's");
}

/// similar concepts come from the provider, visible and in the current graph only, up to 5
#[rt::test]
async fn similar_concepts_come_from_the_provider() {
    let Fixture { graph, profile, all } = fixture().await;
    graph.set_concept_merges(vec![overlay("cm_warmup", "tactic-warm-up", &["tactic-warm-up-the"])]);
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("tactic-warm-up-the", 0.99), ("tactic-warm-up-proper", 0.95), ("tactic-skip", 0.94)]))));
    let view = graph.concept("tactic-warm-up", &all).unwrap();
    let similar: Vec<(&str, f64)> = view.similar_concepts.iter().map(|similar| (similar.concept.id.as_str(), similar.similarity)).collect();
    assert_eq!(similar, [("tactic-warm-up-proper", 0.95), ("tactic-skip", 0.94)]);
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("tool-tiktok", 0.97)]))));
    assert_eq!(graph.concept("tactic-warm-up", &profile).unwrap().similar_concepts.len(), 1);
    let more: Vec<String> = (0..6).map(|i| format!("tactic-more-{i}")).collect();
    let mut nodes = nodes();
    nodes.extend(more.iter().enumerate().map(|(i, id)| plain(id, &format!("Warm up TikTok, part {i}"), &[E_A])));
    load_graph(&graph, &nodes, &edges()).await.unwrap();
    let offered = more.clone();
    graph.set_similar_concepts(Some(Rc::new(move |_| offered.iter().map(|id| SimilarConceptHit { id: id.clone(), similarity: 0.98 }).collect())));
    let view = graph.concept("tactic-warm-up", &all).unwrap();
    assert_eq!(view.similar_concepts.iter().map(|similar| &similar.concept.id).collect::<Vec<_>>(), more.iter().take(5).collect::<Vec<_>>());
    graph.set_similar_concepts(None);
    assert_eq!(graph.concept("tactic-warm-up", &all).unwrap().similar_concepts, []);
}

/// a short name's similar concepts: only related names (a shared word, one name in the other) or a very high similarity
#[rt::test]
async fn a_short_names_similar_concepts() {
    let channel = |id: &str, name: &str| node(id, name, &files(&[E_A]), json!({ "type": "Channel" }));
    let Fixture { graph, all, .. } = small(&[
        channel("channel-tiktok", "TikTok"),
        channel("channel-tiktok-ads", "TikTok Ads"),
        channel("channel-chatgpt", "ChatGPT"),
        channel("channel-snapchat", "Snapchat"),
        node("channel-douyin", "Douyin", &files(&[E_A]), json!({ "type": "Channel", "aliases": ["Chinese TikTok"] })),
        channel("channel-tiktokshop", "TikTokShop"),
        channel("channel-twin", "Musical.ly"),
        channel("channel-x", "X"),
        channel("channel-x-ads", "X Ads"),
        channel("channel-netflix", "Netflix"),
        channel("channel-ai", "AI"),
        channel("channel-ai-overviews", "AI Overviews"),
        channel("channel-ai-ads-jp", "AI広告"),
        channel("channel-gmail", "Gmail"),
        channel("channel-ads-jp", "広告"),
        channel("channel-ad-costs-jp", "広告費"),
        plain("tactic-long", "Post three times a day on TikTok", &[E_A]),
        plain("tactic-longer", "Post three times a day on Reels", &[E_A]),
        plain("tactic-other", "Answer every comment within the hour", &[E_A]),
    ])
    .await;
    graph.set_similar_concepts(Some(Rc::new(|_| {
        hits(&[
            ("channel-tiktok-ads", 0.97),
            ("channel-chatgpt", 0.96),
            ("channel-snapchat", 0.95),
            ("channel-twin", 0.99),
            ("channel-douyin", 0.94),
            ("channel-tiktokshop", 0.93),
        ])
    })));
    // Kept: a shared word, an alias's word, one name inside the other, a similarity of 0.985 or more.
    let tiktok = graph.concept("channel-tiktok", &all).unwrap();
    assert_eq!(similar_names(&tiktok), ["TikTok Ads", "Musical.ly", "Douyin", "TikTokShop"]);
    // A name of one or two letters is in another only as a word of it, except in a script without spaces.
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("channel-netflix", 0.95), ("channel-x-ads", 0.94)]))));
    assert_eq!(similar_names(&graph.concept("channel-x", &all).unwrap()), ["X Ads"]);
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("channel-gmail", 0.95), ("channel-ai-overviews", 0.94), ("channel-ai-ads-jp", 0.94)]))));
    assert_eq!(similar_names(&graph.concept("channel-ai", &all).unwrap()), ["AI Overviews", "AI広告"]);
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("channel-ad-costs-jp", 0.94)]))));
    assert_eq!(similar_names(&graph.concept("channel-ads-jp", &all).unwrap()), ["広告費"]);
    // Two long names: a shared topic word, or 0.97 and more ("Answer every comment within the hour" shares none with "Post three times a day on
    // TikTok").
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("tactic-longer", 0.96), ("tactic-other", 0.95)]))));
    assert_eq!(similar_names(&graph.concept("tactic-long", &all).unwrap()), ["Post three times a day on Reels"]);
    graph.set_similar_concepts(Some(Rc::new(|_| hits(&[("tactic-other", 0.97)]))));
    assert_eq!(similar_names(&graph.concept("tactic-long", &all).unwrap()), ["Answer every comment within the hour"]);
}

/// similar concepts of longer names: a generic word in common is no relation (the live look-alike)
#[rt::test]
async fn a_generic_word_in_common_is_no_relation() {
    let Fixture { graph, all, .. } = small(&[
        plain("tactic-use-an-erased-iphone", "Use an erased iPhone", &[E_A]),
        plain("tactic-remove-entitlements", "Remove entitlements you don't actively use", &[E_A]),
        plain("tactic-factory-reset-the-iphone", "Factory reset the iPhone", &[E_A]),
    ])
    .await;
    graph.set_similar_concepts(Some(Rc::new(|_| {
        hits(&[("tactic-remove-entitlements", 0.931), ("tactic-factory-reset-the-iphone", 0.93)])
    })));
    // "use" is generic; "iPhone" a topic word ("erased" and "reset" one too).
    assert_eq!(similar_names(&graph.concept("tactic-use-an-erased-iphone", &all).unwrap()), ["Factory reset the iPhone"]);
}

/// A merge must never show a scope what only hidden entries say (the review's reproduction): the kept concept `tactic-secret` comes from E_B and E_D
/// (collection B, hidden from the profile), with a description, an attribute and a `contradicts` edge whose context only E_B backs; `tactic-public`
/// (E_A, collection A) is folded into it.
async fn secret_fixture() -> Fixture {
    let secret = json!({
        "aliases": ["codename falcon"],
        "attributes": { "description": { "value": "The confidential roadmap", "confidence": 1 }, "budget": { "value": "two million", "confidence": 0.9 } }
    });
    let nodes = [
        node("tactic-secret", "Secret launch plan", &files(&[E_B, E_D]), secret),
        node("tactic-public", "Public launch plan", &files(&[E_A]), json!({ "aliases": ["launch plan"] })),
        plain("rule-x", "Launch only on Tuesdays", &[E_C]),
    ];
    let hidden = json!({ "confidence": 0.99, "attributes": { "context": { "value": "the secret note", "confidence": 1 } } });
    let edges = [
        with(link("c1", "rule-x", "tactic-secret", &[E_B], "contradicts"), hidden),
        with(link("c2", "rule-x", "tactic-public", &[E_C], "contradicts"), json!({ "confidence": 0.5 })),
    ];
    let fixture = Fixture::new(&[(E_A, "a", A), (E_B, "b", B), (E_C, "c", A), (E_D, "d", B)], &nodes, &edges).await;
    fixture.graph.set_concept_merges(vec![ConceptMergeOverlay { similarity: 0.93, ..overlay("cm_secret", "tactic-secret", &["tactic-public"]) }]);
    fixture
}

fn assert_no_leak(shown: &str) {
    assert!(!re!("secret|falcon|confidential|two million", "i").test(shown), "{shown}");
}
fn found(graph: &KnowledgeGraph, terms: &[&str], scope: &KnowledgeScope) -> Vec<String> {
    graph.search_concepts(&strings(terms), scope, 10).into_iter().map(|hit| hit.id).collect()
}

/// a merge into a hidden concept: the scope sees the visible folded concept, under its own id and name, and nothing hidden
#[rt::test]
async fn a_merge_into_a_hidden_concept() {
    let Fixture { graph, profile, all } = secret_fixture().await;
    let public = concept_ref("tactic-public", "Public launch plan");
    let view = graph.concept("tactic-public", &profile).unwrap();
    let expected = KnowledgeConcept {
        concept_ref: public.clone(),
        confidence: 0.9,
        description: None,
        aliases: strings(["launch plan"]),
        attributes: Default::default(),
    };
    assert_eq!(view.concept, expected);
    assert_eq!(view.merged_from, []);
    assert_eq!(view.entry_ids, [E_A]);
    let neighbour = |neighbour: &orq_api_5::api_pkg::KnowledgeConceptNeighbor| {
        let edge = &neighbour.edge;
        json!([edge.id, edge.from, edge.to, edge.confidence, neighbour.concept.id])
    };
    let neighbours: Vec<Value> = view.neighbors.iter().map(neighbour).collect();
    assert_eq!(neighbours, [json!(["c2", "rule-x", "tactic-public", 0.5, "rule-x"])], "the folded edge shows as its visible source");
    assert_no_leak(&format!("{view:?}"));
    assert_eq!(graph.concept("tactic-secret", &profile), None, "a hidden source's id names nothing");
    assert_eq!(graph.visible_concept_merges(&profile), [], "one visible concept is no merge");
    assert_eq!(graph.concepts_of_entry(E_A, &profile), std::slice::from_ref(&public));
    assert_eq!(graph.concept_ref("tactic-secret", &profile), Some(KnowledgeConceptRefDetail { concept_ref: public, description: None }));
    for hidden in ["secret", "falcon", "confidential"] {
        assert!(found(&graph, &[hidden], &profile).is_empty(), "{hidden}");
    }
    let matched = found(&graph, &["public"], &profile);
    assert_eq!(matched, ["tactic-secret"], "the visible source matches (the graph's own id; callers present it)");
    let drawn = graph.graph(&profile, Default::default()).unwrap();
    assert_no_leak(&json::stringify(&json::to_value(&drawn)));
    assert_eq!(sorted(drawn.nodes.iter().map(|node| &node.concept_ref.id)), ["rule-x", "tactic-public"]);
    let focus = |id: &str| graph.graph(&profile, KnowledgeGraphWalkOptions { focus: Some(id.into()), ..Default::default() });
    assert_eq!(focus("tactic-secret"), None);
    assert_eq!(sorted(focus("tactic-public").unwrap().nodes.iter().map(|node| &node.concept_ref.id)), ["rule-x", "tactic-public"]);
    let edges = graph.visible_edges_of_type("contradicts", &profile, None);
    let edges: Vec<_> = edges.iter().map(|edge| (edge.id.as_str(), edge.context.as_deref(), edge.confidence)).collect();
    assert_eq!(edges, [("c2", None, 0.5)], "a context only a hidden source backs is not shown");

    // Everything visible: the kept concept as before, with what every source says.
    let whole = graph.concept("tactic-public", &all).unwrap();
    assert_eq!(whole.concept.id, "tactic-secret");
    assert_eq!(whole.concept.description.as_deref(), Some("The confidential roadmap"));
    assert_eq!(ids(&whole.merged_from), ["tactic-public"]);
    assert_eq!(graph.visible_edges_of_type("contradicts", &all, None)[0].context.as_deref(), Some("the secret note"));
    assert_eq!(merges(&graph.visible_concept_merges(&all)), [("cm_secret", "tactic-secret", vec!["tactic-public"])]);
}

/// a merge into a visible concept: a hidden folded concept's names, attributes and description never show
#[rt::test]
async fn a_merge_into_a_visible_concept() {
    let Fixture { graph, profile, .. } = secret_fixture().await;
    // The other way round: the public concept is kept, the secret one folded into it.
    graph.set_concept_merges(vec![ConceptMergeOverlay { similarity: 0.93, ..overlay("cm_public", "tactic-public", &["tactic-secret"]) }]);
    let view = graph.concept("tactic-public", &profile).unwrap();
    assert_eq!(view.concept.description, None);
    assert!(view.concept.attributes.is_empty());
    assert_eq!(view.concept.aliases, ["launch plan"]);
    assert_eq!(view.concept.confidence, 0.9);
    assert_no_leak(&format!("{view:?}"));
    assert!(found(&graph, &["secret"], &profile).is_empty());
    assert!(found(&graph, &["budget", "two", "million"], &profile).is_empty());
    assert_eq!(graph.concept("tactic-secret", &profile), None);
}

/// a merge never shows an edge without source files of a hidden concept, folded into the visible one or kept
#[rt::test]
async fn a_merge_never_shows_an_edge_without_source_files_of_a_hidden_concept() {
    let nodes = [
        plain("tactic-secret", "Secret launch plan", &[E_B]),
        plain("tactic-public", "Public launch plan", &[E_A]),
        plain("rule-x", "Launch only on Tuesdays", &[E_C]),
        plain("rule-y", "Launch at noon", &[E_C]),
    ];
    let bare = |id: &str, from: &str, to: &str| edge(id, from, to, None, "contradicts");
    let note = json!({ "attributes": { "context": { "value": "the secret note", "confidence": 1 } } });
    let edges = [
        with(bare("n1", "tactic-secret", "rule-x"), note),
        link("n2", "tactic-public", "rule-x", &[E_C], "contradicts"),
        bare("n3", "tactic-secret", "rule-y"),
        bare("n4", "rule-y", "tactic-public"),
    ];
    let Fixture { graph, profile, all } = Fixture::new(&[(E_A, "a", A), (E_B, "b", B), (E_C, "c", A)], &nodes, &edges).await;
    let shown = |scope: &KnowledgeScope| -> Vec<(String, Option<String>)> {
        graph.visible_edges_of_type("contradicts", scope, None).iter().map(|edge| (edge.id.clone(), edge.context.clone())).collect()
    };
    let plain_edge = |id: &str| (id.to_owned(), None);
    for (into, merged) in [("tactic-public", "tactic-secret"), ("tactic-secret", "tactic-public")] {
        graph.set_concept_merges(vec![overlay("cm", into, &[merged])]);
        assert_eq!(shown(&profile), [plain_edge("n2"), plain_edge("n4")], "into {into}");
        let view = graph.concept("tactic-public", &profile).unwrap();
        assert_eq!(view.neighbors.iter().map(|neighbour| neighbour.edge.id.as_str()).collect::<Vec<_>>(), ["n2", "n4"], "into {into}");
        assert_eq!(shown(&all), [("n1".to_owned(), Some("the secret note".to_owned())), plain_edge("n3"), plain_edge("n4")]);
    }
}

/// person-merge leftovers: a machine slug (a nameless Person's id) is never an alias, whether myKG wrote it or a merge folded it in
#[rt::test]
async fn a_machine_slug_is_never_an_alias() {
    assert!(is_machine_slug("person-personematotaro", "Person"));
    assert!(is_machine_slug("tactic-warm-up", "Tactic"));
    assert!(!is_machine_slug("ema_totaro", "Person"));
    assert!(!is_machine_slug("Emanuele Totaro", "Person"));
    assert!(!is_machine_slug("person-to-person referrals", "Tactic"), "a phrase, and another type's prefix");
    assert!(!is_machine_slug("Person-Ema", "Person"), "not a slug: capitals");
    let named = json!({ "type": "Person", "aliases": ["Ema", "ema_totaro", "person-personematotaro"] });
    let nodes = [
        node("person-ema-totaro", "Ema Totaro", &files(&[E_A]), named),
        // A Person myKG gave no name: the graph names it by its id.
        json!({ "id": "person-personematotaro", "type": "Person", "confidence": 0.9, "attributes": {}, "source_files": files(&[E_B]) }),
    ];
    let Fixture { graph, all, .. } = Fixture::new(&[(E_A, "a", A), (E_B, "b", A)], &nodes, &[]).await;
    assert_eq!(graph.concept("person-ema-totaro", &all).unwrap().concept.aliases, ["Ema", "ema_totaro"]);
    let fold = overlay("cm_ema", "person-ema-totaro", &["person-personematotaro"]);
    graph.set_concept_merges(vec![ConceptMergeOverlay { r#type: "Person".into(), similarity: 1.0, ..fold }]);
    let merged = graph.concept("person-ema-totaro", &all).unwrap();
    assert_eq!(merged.concept.aliases, ["Ema", "ema_totaro"]);
    assert_eq!(ids(&merged.merged_from), ["person-personematotaro"], "still listed as merged from");
}
