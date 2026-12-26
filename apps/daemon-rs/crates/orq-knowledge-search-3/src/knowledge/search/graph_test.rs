//! Port of apps/daemon/src/knowledge/search/graph.test.ts
use super::test_fakes::{FakeStore, edge, load_graph, node, silent_logger};
use super::test_kit::{files, graph_over, only, sorted, strings};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConceptAttribute, KnowledgeEntryMeta, KnowledgeGraphResponse, KnowledgeGraphTotals, KnowledgeVisibility};
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions, KnowledgeGraphWalkOptions};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use rt::json::{self, Value};
use rt::testing::temp_dir;
use rt::{fs, path, process};
use serde_json::json;
use std::rc::Rc;

// Collections: A (visible to the profile), B (hidden from it). Entries:
//   E_A in A            E_B in B            E_AB in A and B        E_U Unfiled
// Concepts:
//   tactic-alt   ← E_A, E_B   (visible: E_A)
//   tool-hidden  ← E_B        (only hidden)
//   person-om    ← E_A
//   tool-shared  ← E_AB
//   metric-unf   ← E_U        (only Unfiled)
// Edges:
//   alt—om       provenance E_A        → visible
//   alt—hidden   provenance E_B        → hidden (an end is hidden)
//   hidden—shared provenance E_B       → hidden
//   alt—shared   provenance E_B only   → hidden although both ends are visible
//   om—shared    no provenance         → visible (both ends visible)
//   alt—unf      provenance E_U        → hidden for the profile, visible for `all`
const E_A: &str = "ke_aaaaaaaaaaaa";
const E_B: &str = "ke_bbbbbbbbbbbb";
const E_AB: &str = "ke_abababababab";
const E_U: &str = "ke_uuuuuuuuuuuu";
const A: &str = "kc_aaaaaaaaaa";
const B: &str = "kc_bbbbbbbbbb";
const POST: &str = "ke_pppppppppppp";
const SYNTHESIS: &str = "ke_ssssssssssss";

fn plain(id: &str, name: &str, entries: &[&str]) -> Value {
    node(id, name, &files(entries), json!({}))
}
/// A "related_to" edge backed by these entries.
fn link(id: &str, from: &str, to: &str, entries: &[&str]) -> Value {
    edge(id, from, to, Some(&files(entries)), "related_to")
}
fn recommends(id: &str, from: &str, to: &str, entries: &[&str]) -> Value {
    edge(id, from, to, Some(&files(entries)), "recommends")
}
fn everything(known: &[&str]) -> KnowledgeScope {
    knowledge_scope(&KnowledgeVisibility::All, known.iter().copied(), None)
}
fn node_ids(graph: &KnowledgeGraphResponse) -> Vec<String> {
    sorted(graph.nodes.iter().map(|node| &node.concept_ref.id))
}
fn edge_ids(graph: &KnowledgeGraphResponse) -> Vec<String> {
    sorted(graph.edges.iter().map(|edge| &edge.id))
}
fn neighbour_edges(graph: &KnowledgeGraph, id: &str, scope: &KnowledgeScope) -> Vec<String> {
    sorted(graph.concept(id, scope).unwrap().neighbors.iter().map(|neighbour| &neighbour.edge.id))
}
fn walk(focus: &str, depth: Option<i64>) -> KnowledgeGraphWalkOptions {
    KnowledgeGraphWalkOptions { focus: Some(focus.into()), depth, limit: None }
}

struct Fixture {
    store: Rc<FakeStore>,
    graph: Rc<KnowledgeGraph>,
    profile: KnowledgeScope,
    all: KnowledgeScope,
}
async fn fixture() -> Fixture {
    let store = FakeStore::new();
    store.collection(A, "SEO");
    store.collection(B, "SaaS");
    store.put(E_A, "alternatives pages", &[A], |_| {}, true);
    store.put(E_B, "billing", &[B], |_| {}, true);
    store.put(E_AB, "both", &[A, B], |_| {}, true);
    store.put(E_U, "unfiled note", &[], |_| {}, true);
    let graph = graph_over(&store);
    let nodes = [
        node("tactic-alt", "Alternatives pages", &files(&[E_A, E_B]), json!({ "aliases": ["vs pages"] })),
        plain("tool-hidden", "Stripe", &[E_B]),
        node("person-om", "Om Patel", &[format!("input/{E_A}.md")], json!({})),
        plain("tool-shared", "Ahrefs", &[E_AB]),
        plain("metric-unf", "Churn", &[E_U]),
    ];
    let edges = [
        link("e1", "tactic-alt", "person-om", &[E_A]),
        link("e2", "tactic-alt", "tool-hidden", &[E_B]),
        link("e3", "tool-hidden", "tool-shared", &[E_B]),
        link("e4", "tactic-alt", "tool-shared", &[E_B]),
        edge("e5", "person-om", "tool-shared", None, "related_to"),
        link("e6", "tactic-alt", "metric-unf", &[E_U]),
        link("e7", "tactic-alt", "nowhere-x", &[E_A]),
    ];
    load_graph(&graph, &nodes, &edges).await.unwrap();
    Fixture { store, graph, profile: knowledge_scope(&only(&[A]), [A, B], None), all: everything(&[A, B]) }
}

/// the whole graph for a profile holds only visible concepts and edges, counted on the visible subgraph
#[rt::test]
async fn the_whole_graph_for_a_profile() {
    let Fixture { graph, profile, all, .. } = fixture().await;
    let result = graph.graph(&profile, Default::default()).unwrap();
    assert_eq!(node_ids(&result), ["person-om", "tactic-alt", "tool-shared"]);
    assert_eq!(edge_ids(&result), ["e1", "e5"]);
    assert_eq!(result.totals, KnowledgeGraphTotals { nodes: 3, edges: 2 });
    let find = |result: &KnowledgeGraphResponse, id: &str| result.nodes.iter().find(|node| node.concept_ref.id == id).cloned().unwrap();
    let alt = find(&result, "tactic-alt");
    assert_eq!(alt.concept_ref.name, "Alternatives pages");
    assert_eq!(alt.entry_count, 1);
    assert_eq!(alt.degree, 1);
    assert_eq!(alt.collections, [A]);
    assert_eq!(find(&result, "tool-shared").collections, [A], "the hidden collection is not shown");

    let whole = graph.graph(&all, Default::default()).unwrap();
    assert_eq!(whole.nodes.len(), 5);
    assert_eq!(edge_ids(&whole), ["e1", "e2", "e3", "e4", "e5", "e6"]);
    assert_eq!(find(&whole, "tactic-alt").entry_count, 2);
    assert_eq!(graph.counts().edges, 6, "an edge to an unknown concept is dropped");
}

/// a path through a hidden concept is not a path
#[rt::test]
async fn a_path_through_a_hidden_concept_is_not_a_path() {
    let Fixture { graph, profile, all, .. } = fixture().await;
    // From person-om at depth 3: om—alt (e1) and om—shared (e5); never tool-hidden, never via e3/e4.
    let result = graph.graph(&profile, walk("person-om", Some(3))).unwrap();
    assert_eq!(node_ids(&result), ["person-om", "tactic-alt", "tool-shared"]);
    assert!(!result.edges.iter().any(|edge| ["e2", "e3", "e4", "e6"].contains(&edge.id.as_str())));
    // The hidden concept itself cannot be a focus.
    assert_eq!(graph.graph(&profile, walk("tool-hidden", None)), None);
    assert_eq!(graph.graph(&profile, walk(E_B, None)), None);
    assert!(node_ids(&graph.graph(&all, walk("tool-hidden", Some(1))).unwrap()).contains(&"tactic-alt".to_owned()));
}

/// focus on an entry starts from its concepts; depth bounds the hops
#[rt::test]
async fn focus_on_an_entry_starts_from_its_concepts() {
    let Fixture { graph, all, .. } = fixture().await;
    let one = graph.graph(&all, walk(E_A, Some(1))).unwrap();
    assert_eq!(node_ids(&one), ["person-om", "tactic-alt"]);
    let two = graph.graph(&all, walk(E_A, Some(2))).unwrap();
    assert_eq!(node_ids(&two), ["metric-unf", "person-om", "tactic-alt", "tool-hidden", "tool-shared"]);
}

/// concept detail, entries, related entries and concept search are all visibility-scoped
#[rt::test]
async fn concept_reads_are_visibility_scoped() {
    let Fixture { graph, profile, all, .. } = fixture().await;
    let alt = graph.concept("tactic-alt", &profile).unwrap();
    assert_eq!(alt.entry_ids, [E_A]);
    assert_eq!(alt.collections, [A]);
    assert_eq!(alt.neighbors.iter().map(|neighbour| neighbour.concept.id.as_str()).collect::<Vec<_>>(), ["person-om"]);
    assert_eq!(alt.concept.aliases, ["vs pages"]);
    assert_eq!(graph.concept("tool-hidden", &profile), None);
    assert_eq!(graph.concept("metric-unf", &profile), None);
    assert!(graph.concept("metric-unf", &all).is_some());

    let related = |id: &str, scope: &KnowledgeScope| -> Vec<String> { graph.related_entries(id, scope, 5).into_iter().map(|entry| entry.id).collect() };
    assert_eq!(related(E_A, &all), [E_B], "shared concepts, not edges");
    assert!(related(E_A, &profile).is_empty());
    assert!(related(E_B, &profile).is_empty(), "a hidden entry has no related entries");

    let search = |term: &str, scope: &KnowledgeScope| -> Vec<String> {
        graph.search_concepts(&strings([term]), scope, 5).into_iter().map(|hit| hit.id).collect()
    };
    assert!(search("stripe", &profile).is_empty());
    assert_eq!(search("stripe", &all), ["tool-hidden"]);
    assert_eq!(search("vs", &profile), ["tactic-alt"]);
    assert_eq!(graph.visible_entries_of("tactic-alt", &profile), [E_A]);
}

/// deleted entries stop making concepts visible before the graph is rebuilt
#[rt::test]
async fn deleted_entries_stop_making_concepts_visible() {
    let Fixture { store, graph, all, .. } = fixture().await;
    store.entries.borrow_mut().shift_remove(E_U);
    assert_eq!(graph.concept("metric-unf", &all), None);
    assert!(!edge_ids(&graph.graph(&all, Default::default()).unwrap()).contains(&"e6".to_owned()));
}

/// truncation keeps the most connected nodes and says so
#[rt::test]
async fn truncation_keeps_the_most_connected() {
    let store = FakeStore::new();
    store.collection(A, "SEO");
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    for i in 0..30 {
        let letters: String = format!("{i:a>12}").chars().map(|c| c.to_digit(10).map_or(c, |d| char::from(b'a' + d as u8))).collect();
        let id = format!("ke_{letters}");
        store.put(&id, &format!("entry {i}"), &[A], |_| {}, true);
        nodes.push(plain(&format!("c-{i}"), &format!("Concept {i}"), &[&id]));
        if i > 0 {
            edges.push(link(&format!("hub-{i}"), "c-0", &format!("c-{i}"), &[&id]));
        }
        if i > 1 {
            edges.push(edge(&format!("pair-{i}"), "c-1", &format!("c-{i}"), None, "related_to"));
        }
    }
    let graph = graph_over(&store);
    load_graph(&graph, &nodes, &edges).await.unwrap();
    let result = graph.graph(&everything(&[A]), KnowledgeGraphWalkOptions { limit: Some(2), ..Default::default() }).unwrap();
    assert!(result.truncated);
    assert_eq!(result.nodes.iter().map(|node| node.concept_ref.id.as_str()).collect::<Vec<_>>(), ["c-0", "c-1"]);
    assert_eq!(result.edges.iter().map(|edge| edge.id.as_str()).collect::<Vec<_>>(), ["hub-1"]);
    assert_eq!(result.totals.nodes, 30);
}

/// load reads myKG's jsonl from a session output dir, tolerating bad lines and null attributes
#[rt::test]
async fn load_reads_mykgs_jsonl() {
    let dir = temp_dir("kg-graph-");
    fs::mkdir(&dir.join("output"), Default::default()).await.unwrap();
    let acme = json!({
        "id": "organization-acme-corp",
        "type": "Organization",
        "confidence": 1.0,
        "attributes": {
            "name": { "value": "Acme Corp", "confidence": 1.0 },
            "industry": { "value": null, "confidence": 0.0 },
            "founding_year": { "value": "2015", "confidence": 1.0 },
            "description": { "value": "Makes anvils", "confidence": 0.8 }
        },
        "source_files": [format!("session_a/input/{E_A}.md::3"), "team.md"]
    });
    let alice =
        json!({ "id": "person-alice", "type": "Person", "confidence": "0.5", "attributes": {}, "source_files": files(&[E_A]), "aliases": ["Al"] });
    let nodes = [json::stringify(&acme), "{not json".to_owned(), json::stringify(&alice)];
    fs::write_file(&path::join(&[dir.path(), "output", "nodes.jsonl"]), format!("{}\n", nodes.join("\n"))).await.unwrap();
    let known = json!({ "id": "edge-1", "type": "works_at", "from": "person-alice", "to": "organization-acme-corp", "confidence": 0.9, "source_files": files(&[E_A]) });
    let unknown = json!({ "id": "edge-2", "type": "works_at", "from": "person-bob", "to": "organization-acme-corp", "confidence": 0.9 });
    let edges = format!("{}\n{}\n", json::stringify(&known), json::stringify(&unknown));
    fs::write_file(&path::join(&[dir.path(), "output", "edges.jsonl"]), edges).await.unwrap();
    let store = FakeStore::new();
    store.collection(A, "SEO");
    store.put(E_A, "x", &[A], |_| {}, true);
    let logger = silent_logger();
    let graph = KnowledgeGraph::new(KnowledgeGraphOptions { entries: store.lookup(), logger: Some(logger.clone()) });
    let totals = KnowledgeGraphTotals { nodes: 2, edges: 1 };
    assert_eq!(graph.load(dir.path()).await.unwrap(), totals);
    assert!(logger.lines.borrow().iter().any(|line| line.contains("unreadable")));
    let all = everything(&[A]);
    let acme = graph.concept("organization-acme-corp", &all).unwrap();
    assert_eq!(acme.concept.name, "Acme Corp");
    assert_eq!(acme.concept.description.as_deref(), Some("Makes anvils"));
    let year = KnowledgeConceptAttribute { value: "2015".into(), confidence: 1.0 };
    assert_eq!(acme.concept.attributes, IndexMap::from([("founding_year".to_owned(), year)]));
    assert_eq!(acme.entry_ids, [E_A]);
    assert_eq!(graph.concept_ref("person-alice", &all).unwrap().concept_ref.name, "person-alice", "no name attribute: the id is the name");
    assert!(graph.load(&dir.join("missing")).await.is_err());
    assert_eq!(graph.counts(), totals, "a failed load keeps the old graph");
}

/// an edge whose source_files list is empty has no visible support
#[rt::test]
async fn an_edge_with_no_source_files_has_no_support() {
    let Fixture { graph, profile, .. } = fixture().await;
    let nodes = [plain("tactic-alt", "Alternatives pages", &[E_A, E_B]), plain("tool-shared", "Ahrefs", &[E_AB])];
    load_graph(&graph, &nodes, &[link("e-empty", "tactic-alt", "tool-shared", &[])]).await.unwrap();
    assert_eq!(graph.graph(&profile, Default::default()).unwrap().edges, []);
    assert_eq!(graph.concept("tactic-alt", &profile).unwrap().neighbors, []);
}

/// overlapping loads: the graph ends up as the one loaded last, never an older one
#[rt::test]
async fn overlapping_loads_end_up_as_the_one_loaded_last() {
    let dir = temp_dir("kg-graph-race-");
    let store = FakeStore::new();
    store.collection(A, "SEO");
    store.put(E_A, "x", &[A], |_| {}, true);
    let (big, small) = (dir.join("big"), dir.join("small"));
    fs::mkdir(&big, Default::default()).await.unwrap();
    fs::mkdir(&small, Default::default()).await.unwrap();
    let record = |id: &str, name: &str| format!("{}\n", json::stringify(&plain(id, name, &[E_A])));
    fs::write_file(&path::join(&[&small, "nodes.jsonl"]), record("tool-latest", "Latest")).await.unwrap();
    let graph = graph_over(&store);
    let output = path::join(&[&big, "output"]);
    fs::mkdir(&output, Default::default()).await.unwrap();
    let pipe = path::join(&[&output, "nodes.jsonl"]);
    process::exec_file_sync("mkfifo", &[&pipe], Default::default()).unwrap();
    let loading = graph.clone();
    let older = rt::spawn(async move { loading.load(&big).await });
    // Opening the writer waits until the older reader opens its end. Keep it open without bytes so the newer load necessarily publishes first, even on
    // a busy host.
    let writer = fs::open(&pipe, "w").await.unwrap();
    graph.load(&small).await.unwrap();
    writer.write_file(record("tool-older", "Older")).await.unwrap();
    writer.close().await.unwrap();
    older.await.unwrap();
    assert_eq!(graph.counts(), KnowledgeGraphTotals { nodes: 1, edges: 0 });
    assert!(graph.has_concept("tool-latest"), "a late older load must not overwrite the newest graph");
}

/// conceptTypes counts the concepts of each type in the whole graph
#[rt::test]
async fn concept_types_counts_the_whole_graph() {
    let Fixture { graph, .. } = fixture().await;
    // tactic, tool ×2, person, metric
    let expected = [("tactic", 1), ("tool", 2), ("person", 1), ("metric", 1)].map(|(name, count)| (name.to_owned(), count));
    assert_eq!(graph.concept_types(), IndexMap::from(expected));
    load_graph(&graph, &[], &[]).await.unwrap();
    assert_eq!(graph.concept_types().len(), 0);
}

fn described(title: &str, kind: &str) -> impl FnOnce(&mut KnowledgeEntryMeta) {
    move |meta| {
        meta.title = title.into();
        meta.kind = kind.into();
    }
}

/// a person's links that only surveys make are not its own position: left out of both concepts' neighbours
#[rt::test]
async fn a_persons_survey_only_links_are_left_out() {
    const AUDIT: &str = "ke_tttttttttttt";
    let store = FakeStore::new();
    store.collection(A, "TikTok");
    store.collection(B, "SEO");
    store.put(POST, "jason's guide", &[A], described("Make any phone hit a US audience", "post"), true);
    store.put(SYNTHESIS, "blend", &[A, B], described("US TikTok setup across guides", "synthesis"), true);
    store.put(AUDIT, "claims", &[A], described("Claims audit", "research note"), true);
    let graph = graph_over(&store);
    let nodes = [
        node("person-jason", "jason", &files(&[POST, SYNTHESIS]), json!({ "type": "Person" })),
        plain("tactic-setup", "US TikTok account setup (organic)", &[SYNTHESIS]),
        plain("tactic-proxy", "ISP proxy", &[POST, SYNTHESIS]),
        plain("tactic-gmail", "Gmail only", &[AUDIT]),
    ];
    let edges = [
        recommends("e1", "person-jason", "tactic-setup", &[SYNTHESIS]), // a synthesis only: left out
        recommends("e2", "person-jason", "tactic-proxy", &[POST, SYNTHESIS]), // his own post too: kept
        recommends("e3", "person-jason", "tactic-gmail", &[AUDIT]),     // an audit note only: left out
        link("e4", "tactic-setup", "tactic-proxy", &[SYNTHESIS]),       // no person: kept
        edge("e5", "person-jason", "tactic-gmail", None, "mentions"),   // no provenance: kept
    ];
    load_graph(&graph, &nodes, &edges).await.unwrap();
    let all = everything(&[A, B]);
    let ids = |id: &str| neighbour_edges(&graph, id, &all);
    assert_eq!(ids("person-jason"), ["e2", "e5"]);
    assert_eq!(ids("tactic-setup"), ["e4"]);
    assert_eq!(ids("tactic-gmail"), ["e5"]);
    // Only the visible provenance counts: without his post, the proxy link is a survey's too.
    let seo_only = knowledge_scope(&only(&[B]), [A, B], None);
    assert!(neighbour_edges(&graph, "person-jason", &seo_only).is_empty());
}

/// a survey-only link stays when the person's own saved post backs it (behind its other end); a survey the person wrote never counts
#[rt::test]
async fn a_survey_only_link_stays_when_the_persons_post_backs_it() {
    const OTHER: &str = "ke_oooooooooooo";
    let store = FakeStore::new();
    store.collection(A, "TikTok");
    store.collection(B, "SEO");
    let by = |title: &'static str, kind: &'static str, author: &'static str, handle: Option<&'static str>| {
        move |meta: &mut KnowledgeEntryMeta| {
            described(title, kind)(meta);
            meta.author = Some(author.into());
            meta.handle = handle.map(Into::into);
        }
    };
    store.put(POST, "warm up for 48 hours", &[A], by("Make any phone hit a US audience", "post", "jason", Some("jasonugc")), true);
    // Another account under the same display name is someone else.
    store.put(OTHER, "warm up for a week", &[A], by("Another jason", "post", "jason", Some("otherjason")), true);
    store.put(SYNTHESIS, "blend", &[B], by("US TikTok setup across guides", "synthesis", "Claude (research)", None), true);
    let graph = graph_over(&store);
    let jason = json!({ "type": "Person", "attributes": { "handle": { "value": "jasonugc", "confidence": 1 } } });
    let nodes = [
        node("person-jason", "jason", &files(&[POST, SYNTHESIS]), jason),
        node("person-claude", "Claude (research)", &files(&[SYNTHESIS]), json!({ "type": "Person" })),
        plain("tactic-warm-48", "Warm up the account for 48 hours before posting", &[POST, SYNTHESIS]),
        plain("tactic-warm-week", "Warm up for a week", &[OTHER, SYNTHESIS]),
        plain("tactic-setup", "US TikTok account setup (organic)", &[SYNTHESIS]),
    ];
    let edges = [
        recommends("e1", "person-jason", "tactic-warm-48", &[SYNTHESIS]), // his own post is behind it: kept
        recommends("e2", "person-jason", "tactic-setup", &[SYNTHESIS]),   // a synthesis only: left out
        recommends("e3", "person-jason", "tactic-warm-week", &[SYNTHESIS]), // another jason's post: left out
        recommends("e4", "person-claude", "tactic-setup", &[SYNTHESIS]),  // Claude wrote the synthesis, but a survey is no saved post: left out
    ];
    load_graph(&graph, &nodes, &edges).await.unwrap();
    let all = everything(&[A, B]);
    let ids = |id: &str| neighbour_edges(&graph, id, &all);
    assert_eq!(ids("person-jason"), ["e1"]);
    assert_eq!(ids("tactic-warm-48"), ["e1"], "both ends");
    assert!(ids("person-claude").is_empty(), "its own synthesis restates others: not its own position");
    assert!(ids("tactic-setup").is_empty());
    // Only visible entries count: a caller who cannot see his post sees the synthesis's word alone.
    assert!(neighbour_edges(&graph, "person-jason", &knowledge_scope(&only(&[B]), [A, B], None)).is_empty());
    // Authorship: by handle, or by name when the entry has no other handle.
    let jason = graph.person_authorship("person-jason").unwrap();
    let wrote = |author: &str, handle: Option<&str>| {
        jason(&KnowledgeEntryMeta { author: Some(author.into()), handle: handle.map(Into::into), ..Default::default() })
    };
    assert!(wrote("someone", Some("@JasonUGC")));
    assert!(wrote("Jason", None));
    assert!(!wrote("jason", Some("otherjason")));
    assert!(graph.person_authorship("tactic-setup").is_none(), "not a Person");
}

/// a concept's collections leave out surveys when another entry has it: an all-collection synthesis does not tag it everywhere
#[rt::test]
async fn a_concepts_collections_leave_out_surveys() {
    const C: &str = "kc_cccccccccc";
    const MAP: &str = "ke_mmmmmmmmmmmm";
    let store = FakeStore::new();
    store.collection(A, "TikTok");
    store.collection(B, "SEO");
    store.collection(C, "Agents");
    store.put(POST, "proxy check", &[A], |meta| meta.kind = "post".into(), true);
    store.put(SYNTHESIS, "everything", &[A, B, C], |meta| meta.kind = "synthesis".into(), true);
    store.put(MAP, "a map", &[C], described("Knowledge map of the base", "note"), true);
    let graph = graph_over(&store);
    let nodes = [
        plain("tool-ipqs", "IPQualityScore", &[POST, SYNTHESIS, MAP]),
        plain("term-everything", "Cross-domain patterns", &[SYNTHESIS, MAP]),
    ];
    load_graph(&graph, &nodes, &[]).await.unwrap();
    let all = everything(&[A, B, C]);
    let ipqs = graph.concept("tool-ipqs", &all).unwrap();
    assert_eq!(ipqs.collections, [A], "its own entry's collections only");
    let drawn = graph.graph(&all, Default::default()).unwrap();
    let drawn = drawn.nodes.iter().find(|node| node.concept_ref.id == "tool-ipqs").unwrap();
    assert_eq!(drawn.collections, [A], "the graph's colouring too");
    let surveyed = graph.concept("term-everything", &all).unwrap();
    assert_eq!(sorted(&surveyed.collections), sorted([A, B, C]), "only surveys have it: theirs");
    // A caller who cannot see the post sees the surveys' collections (as visible to it).
    let seo = knowledge_scope(&only(&[B]), [A, B, C], None);
    assert_eq!(graph.concept("tool-ipqs", &seo).unwrap().collections, [B]);
    assert_eq!(ipqs.entry_ids.len(), 3, "its entries are all still behind it");
}
