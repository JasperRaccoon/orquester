//! Port of apps/daemon/src/knowledge/search/concept-vectors.test.ts
use super::search::{KnowledgeSearch, KnowledgeSearchOptions};
use super::test_fakes::{FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, FakeStore, load_graph, node, silent_logger};
use super::test_kit::{files, graph_over, no_pause, strings, watch_embed};
use orq_api_5::api_pkg::{KnowledgeSearchRequest, KnowledgeVisibility};
use orq_config_3::config_pkg::knowledge_index_dir;
use orq_knowledge_search_1::knowledge::search::concept_merges::{ConceptMergeThresholds, KnowledgeConceptMerges, KnowledgeConceptMergesOptions};
use orq_knowledge_search_1::knowledge::search::concept_vectors::{
    CONCEPT_EMBED_BATCH, ConceptPause, ConceptText, ConceptVectors, ConceptVectorsOptions, concept_embedding_text,
};
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedKind;
use rt::testing::temp_dir;
use rt::{Deferred, path};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn concepts(n: usize) -> Vec<ConceptText> {
    let concept = |i: usize| ConceptText {
        id: format!("tactic-{i}"),
        r#type: "Tactic".into(),
        name: format!("Concept number {i}"),
        aliases: if i % 2 == 1 { vec![format!("alias {i}")] } else { Vec::new() },
        description: (i % 3 == 0).then(|| format!("About {i}")),
    };
    (0..n).map(concept).collect()
}
fn text(r#type: &str, name: &str, aliases: &[&str], description: Option<&str>) -> ConceptText {
    ConceptText { id: "x".into(), r#type: r#type.into(), name: name.into(), aliases: strings(aliases), description: description.map(Into::into) }
}

fn embedder(dimensions: usize, model_id: Option<&str>) -> Rc<FakeEmbedder> {
    FakeEmbedder::new(FakeEmbedderOptions {
        dimensions: Some(dimensions),
        model_id: model_id.map(Into::into),
        groups: Some(Vec::new()),
        ..Default::default()
    })
}
fn vectors(embedders: Rc<FakeEmbedderSource>, dir: &str, pause: Option<ConceptPause>) -> Rc<ConceptVectors> {
    ConceptVectors::new(ConceptVectorsOptions { embedders, dir: dir.into(), logger: Some(silent_logger()), pause })
}

/// the text of a concept: type, name, aliases, description
#[test]
fn the_text_of_a_concept() {
    let warm_up = text("Tactic", " Warm up ", &["warm-up", " "], Some("Use it first."));
    assert_eq!(concept_embedding_text(&warm_up), "Tactic: Warm up. warm-up. Use it first.");
    assert_eq!(concept_embedding_text(&text("Tool", "Ahrefs", &[], None)), "Tool: Ahrefs");
}

/// concepts are embedded as passages in batches of at most 16 with a pause between them, and cached on disk
#[rt::test]
async fn concepts_are_embedded_in_batches_and_cached() {
    let dir = temp_dir("kg-concept-vectors-");
    let embedder = embedder(16, None);
    let sizes: Rc<RefCell<Vec<usize>>> = Rc::default();
    let seen = sizes.clone();
    watch_embed(&embedder, move |texts, _| seen.borrow_mut().push(texts.len()));
    let pauses = Rc::new(Cell::new(0));
    let paused = pauses.clone();
    let pause: ConceptPause = Rc::new(move || {
        paused.set(paused.get() + 1);
        Box::pin(async {})
    });
    let first = vectors(FakeEmbedderSource::new(Some(embedder.clone())), dir.path(), Some(pause));
    let computed = Rc::new(Cell::new(0));
    let counted = computed.clone();
    first.on_computed(Rc::new(move || counted.set(counted.get() + 1)));
    first.update(concepts(40));
    first.idle().await;
    assert_eq!(*sizes.borrow(), [16, 16, 8]);
    assert!(sizes.borrow().iter().all(|size| *size <= CONCEPT_EMBED_BATCH));
    assert_eq!(pauses.get(), 2);
    assert!(embedder.kinds.borrow().iter().all(|kind| *kind == KnowledgeEmbedKind::Passage));
    assert_eq!(computed.get(), 1);
    let set = first.current().unwrap();
    assert_eq!(set.model_id, embedder.model_id);
    assert_eq!(set.vectors.len(), 40);
    first.stop().await;

    // Another instance over the same directory reads them back: nothing is embedded again.
    let again = vectors(FakeEmbedderSource::new(Some(embedder)), dir.path(), None);
    again.update(concepts(40));
    again.idle().await;
    assert_eq!(sizes.borrow().len(), 3);
    assert_eq!(again.current().unwrap().vectors.len(), 40);
    // One new concept: one call.
    let mut more = concepts(40);
    more.push(ConceptText { id: "tactic-new".into(), ..text("Tactic", "Brand new", &[], None) });
    again.update(more);
    again.idle().await;
    assert_eq!(sizes.borrow()[3..], [1]);
    again.stop().await;
}

/// another model recomputes every vector; vectors of a model no longer current are not answered
#[rt::test]
async fn another_model_recomputes_every_vector() {
    let dir = temp_dir("kg-concept-vectors-");
    let source = FakeEmbedderSource::new(Some(embedder(16, Some("fake/one"))));
    let vectors = vectors(source.clone(), dir.path(), Some(no_pause()));
    let model = || vectors.current().map(|set| set.model_id.clone());
    vectors.start();
    vectors.update(concepts(5));
    vectors.idle().await;
    assert_eq!(model().as_deref(), Some("fake/one"));
    let second = embedder(24, Some("fake/two"));
    source.embedder.replace(Some(second.clone())); // not announced yet
    assert_eq!(vectors.current(), None);
    source.set(Some(second.clone()));
    vectors.idle().await;
    assert_eq!(model().as_deref(), Some("fake/two"));
    assert_eq!(second.texts.get(), 5);
    assert_eq!(vectors.current().unwrap().vectors["tactic-0"].len(), 24);
    source.set(None);
    assert_eq!(vectors.current(), None);
    vectors.stop().await;
}

/// a newer graph during a computation restarts it; only complete sets are published
#[rt::test]
async fn a_newer_graph_restarts_the_computation() {
    let dir = temp_dir("kg-concept-vectors-");
    let release: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let entered: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let (held, enter, gate) = (Cell::new(false), entered.clone(), release.promise());
    let pause: ConceptPause = Rc::new(move || {
        if held.replace(true) {
            return Box::pin(async {});
        }
        enter.resolve(());
        Box::pin(gate.clone())
    });
    let vectors = vectors(FakeEmbedderSource::new(Some(embedder(16, None))), dir.path(), Some(pause));
    let published: Rc<RefCell<Vec<usize>>> = Rc::default();
    let (seen, own) = (published.clone(), Rc::downgrade(&vectors));
    vectors.on_computed(Rc::new(move || seen.borrow_mut().push(own.upgrade().unwrap().current().unwrap().vectors.len())));
    vectors.update(concepts(40));
    entered.promise().await;
    assert_eq!(vectors.current(), None, "nothing until complete");
    vectors.update(concepts(20));
    release.resolve(());
    vectors.idle().await;
    assert_eq!(*published.borrow(), [20]);
    vectors.stop().await;
}

/// concept embedding runs in the background: the graph loads and search answers while it is held
#[rt::test]
async fn concept_embedding_runs_in_the_background() {
    let appdir = temp_dir("kg-concept-bg-");
    let index_dir = knowledge_index_dir(appdir.path(), None);
    let store = FakeStore::new();
    store.collection("kc_aaaaaaaaaa", "A");
    let entry = "ke_aaaaaaaaaaaa";
    let body = "Alternatives pages convert well: one per competitor.";
    store.put(entry, body, &["kc_aaaaaaaaaa"], |meta| meta.title = "Alternatives pages".into(), true);
    let graph = graph_over(&store);
    let source = FakeEmbedderSource::new(Some(FakeEmbedder::new(FakeEmbedderOptions::default())));
    let search = KnowledgeSearch::new(KnowledgeSearchOptions {
        store,
        graph: graph.clone(),
        embedders: source.clone(),
        index_dir: index_dir.clone(),
        logger: Some(silent_logger()),
    });
    search.start().await;
    let entered: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let release: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let (enter, gate) = (entered.clone(), release.promise());
    let merges = KnowledgeConceptMerges::new(KnowledgeConceptMergesOptions {
        graph: graph.clone(),
        embedders: source,
        path: appdir.join("concept-merges.json"),
        vectors_dir: path::join(&[&index_dir, "concepts"]),
        logger: Some(silent_logger()),
        now: None,
        thresholds: Some(Rc::new(|_| Some(ConceptMergeThresholds { merge: 0.9, similar: 0.5, contained: None }))),
        pause: Some(Rc::new(move || {
            enter.resolve(());
            Box::pin(gate.clone())
        })),
    });
    merges.start().await;
    let nodes: Vec<_> =
        (0..40).map(|i| node(&format!("tactic-{i}"), &format!("Alternatives pages variant {i}"), &files(&[entry]), json!({}))).collect();
    load_graph(&graph, &nodes, &[]).await.unwrap();
    entered.promise().await;
    // Concept embedding is parked between two batches: search and concept details still answer.
    let request = KnowledgeSearchRequest { query: Some("alternatives pages".into()), ..Default::default() };
    let result = search.search(&request, &KnowledgeVisibility::All).await.unwrap();
    assert!(!result.hits.is_empty());
    let detail = search.concept_detail("tactic-1", &KnowledgeVisibility::All).await;
    assert_eq!(detail.unwrap().similar_concepts, Some(Vec::new()), "no similar concepts until the vectors are complete");
    release.resolve(());
    merges.idle().await;
    assert!(merges.vectors.current().is_some());
    merges.stop().await;
    search.stop().await;
}
