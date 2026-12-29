//! Port of apps/daemon/src/knowledge/search/vector-index.test.ts
use super::test_fakes::{FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, SilentLogger, silent_logger};
use super::test_kit::{next_ms, strings, watch_embed};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeVectorIndex, KnowledgeVectorThresholds};
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder};
use orq_knowledge_transfer_1::knowledge::search::text::{embedding_header, embedding_passage};
use orq_knowledge_transfer_1::knowledge::search::vector_index::{InProcessVectorIndex, InProcessVectorIndexOptions, VectorEntryText};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, re, str16};
use std::cell::RefCell;
use std::rc::Rc;

const ADS_ID: &str = "ke_adsadsadsads";
const APP_ID: &str = "ke_appappappapp";
const AI_ID: &str = "ke_aiaiaiaiaiai";

fn ads() -> VectorEntryText {
    let (author, handle) = (Some("Ana".into()), Some("ana".into()));
    let body = "Cap the daily budget while a campaign learns.".into();
    VectorEntryText { title: "Ads learning phase".into(), author, handle, kind: "thread".into(), body }
}
fn note(title: &str, body: &str) -> VectorEntryText {
    VectorEntryText { title: title.into(), author: None, handle: None, kind: "note".into(), body: body.into() }
}
fn app() -> VectorEntryText {
    note("Store listing", "iOS app store screenshots sell the app.")
}
fn ai() -> VectorEntryText {
    note("AI answers", "ChatGPT and Perplexity cite original data.")
}

struct Harness {
    index: Rc<InProcessVectorIndex>,
    embedders: Rc<FakeEmbedderSource>,
    logger: Rc<SilentLogger>,
}
fn harness(dir: &TempDir, embedder: Option<&Rc<FakeEmbedder>>) -> Harness {
    harness_at(dir.path(), embedder)
}
fn harness_at(index_dir: &str, embedder: Option<&Rc<FakeEmbedder>>) -> Harness {
    let embedders = FakeEmbedderSource::new(embedder.map(|embedder| embedder.clone() as Rc<dyn KnowledgeEmbedder>));
    let logger = silent_logger();
    let index = InProcessVectorIndex::new(InProcessVectorIndexOptions {
        embedders: embedders.clone(),
        index_dir: index_dir.into(),
        logger: Some(logger.clone()),
    });
    index.start();
    Harness { index, embedders, logger }
}
fn dir() -> TempDir {
    temp_dir("kg-vindex-")
}
fn fake() -> Rc<FakeEmbedder> {
    FakeEmbedder::new(FakeEmbedderOptions::default())
}
/// Two dimensions, `vector` for every text.
fn planar(vector: impl Fn(&str) -> [f32; 2] + 'static) -> Rc<FakeEmbedder> {
    let embedder = FakeEmbedder::new(FakeEmbedderOptions { dimensions: Some(2), groups: Some(Vec::new()), ..Default::default() });
    embedder.vector_with.replace(Some(Rc::new(move |text| vector(text).to_vec())));
    embedder
}

async fn embed_all(index: &InProcessVectorIndex, entries: impl IntoIterator<Item = (&'static str, VectorEntryText)>) {
    for (id, entry) in entries {
        index.set_entry(id, entry);
    }
    index.backfill();
    index.idle().await;
}

/// passages carry context and queries use the query embedding kind
#[rt::test]
async fn passages_carry_context() {
    let embedder = planar(|text| if text.contains("Ads learning phase") { [1.0, 0.0] } else { [0.0, 1.0] });
    let dir = dir();
    let Harness { index, .. } = harness(&dir, Some(&embedder));
    let texts: Rc<RefCell<Vec<(KnowledgeEmbedKind, String)>>> = Rc::default();
    let seen = texts.clone();
    watch_embed(&embedder, move |batch, kind| seen.borrow_mut().extend(batch.iter().map(|text| (kind, text.clone()))));
    embed_all(&index, [(ADS_ID, ads()), (APP_ID, app())]).await;
    let passages: Vec<String> =
        texts.borrow().iter().filter(|(kind, _)| *kind == KnowledgeEmbedKind::Passage).map(|(_, text)| text.clone()).collect();
    assert_eq!(passages.len(), 2);
    let passage = passages.iter().find(|text| text.ends_with(&*ads().body)).unwrap();
    let mut parts = passage.split("\n\n");
    let (header, body) = (parts.next().unwrap(), parts.next().unwrap());
    assert_eq!(body, &*ads().body);
    for context in ["Ads learning phase", "Ana", "@ana", "thread"] {
        assert!(header.contains(context), "{context}");
    }
    index.embed_query("budget").await.unwrap();
    assert_eq!(texts.borrow().last(), Some(&(KnowledgeEmbedKind::Query, "budget".to_owned())));
    let vector = index.entry_vector(ADS_ID).unwrap();
    assert_eq!(*vector, [1.0, 0.0]);
    assert!(Rc::ptr_eq(&index.entry_vector(ADS_ID).unwrap(), &vector), "mean cached until its vectors change");
    assert_eq!(index.entry_vector("ke_nosuchentry1"), None);
    index.stop().await;
}

/// long entries expose the normalized chunk mean and the best chunk's body span
#[rt::test]
async fn long_entries_expose_their_chunk_mean_and_best_span() {
    let emitted: Rc<RefCell<Vec<[f32; 2]>>> = Rc::default();
    let seen = emitted.clone();
    let embedder = planar(move |text| {
        let vector = if text.contains("cpc") { [0.0, 1.0] } else { [1.0, 0.0] };
        seen.borrow_mut().push(vector);
        vector
    });
    let dir = dir();
    let Harness { index, .. } = harness(&dir, Some(&embedder));
    let body = format!("{}budget campaign spend cpc", "alpha ".repeat(200));
    index.set_entry("ke_longlonglong", VectorEntryText { body: body.as_str().into(), ..ads() });
    index.embed_for_save(&strings(["ke_longlonglong"])).await;
    index.idle().await;
    assert_eq!(*emitted.borrow(), [[1.0, 0.0], [0.0, 1.0]], "two independently supplied chunk vectors");
    let mean = index.entry_vector("ke_longlonglong").unwrap();
    for x in [mean[0], mean[1]] {
        assert!((f64::from(x) - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    }
    let hits = index.search(&[0.0, 1.0], &|_| true, 5, None);
    let hit = &hits[0];
    assert_eq!((hit.chunks, hit.chunk), (2, 1));
    assert!(hit.span.start > 0 && hit.span.end <= str16::len(&body));
    assert!(re!("cpc$").test(&str16::slice(&body, hit.span.start as i64, hit.span.end as i64)));
    index.stop().await;
}

/// search excludes rejected entries before its limit and applies the score floor
#[rt::test]
async fn search_excludes_rejected_entries_before_its_limit() {
    let embedder = planar(|text| {
        if text.contains("Ads learning phase") {
            [1.0, 0.0]
        } else if text.contains("Store listing") {
            [0.6, 0.8]
        } else {
            [0.0, 1.0]
        }
    });
    let dir = dir();
    let Harness { index, .. } = harness(&dir, Some(&embedder));
    embed_all(&index, [(ADS_ID, ads()), (APP_ID, app()), (AI_ID, ai())]).await;
    let search = |query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>| -> Vec<String> {
        index.search(query, accept, limit, minimum).into_iter().map(|hit| hit.entry_id).collect()
    };
    let query = [1.0, 0.0];
    let not_ads = |id: &str| id != ADS_ID;
    assert_eq!(search(&query, &|_| true, 3, Some(-1.0)), [ADS_ID, APP_ID, AI_ID]);
    assert_eq!(search(&query, &|_| true, 1, None), [ADS_ID]);
    assert_eq!(search(&query, &not_ads, 1, Some(0.5)), [APP_ID]);
    assert!(search(&query, &not_ads, 10, Some(0.7)).is_empty());
    assert!(search(&[0.0; 3], &|_| true, 10, None).is_empty(), "a vector of the wrong size matches nothing");
    index.stop().await;
}

/// thresholds follow the current embedding model
#[rt::test]
async fn thresholds_follow_the_current_model() {
    let dir = dir();
    let Harness { index, embedders, .. } = harness(&dir, Some(&fake()));
    assert_eq!(index.thresholds(), Some(KnowledgeVectorThresholds { minimum: 0.25, good: 0.4, strong: 0.6, duplicate: 0.92 }));
    let other = KnowledgeVectorThresholds { minimum: 0.7, good: 0.8, strong: 0.85, duplicate: 0.95 };
    embedders.set(Some(FakeEmbedder::new(FakeEmbedderOptions { thresholds: Some(other), ..Default::default() })));
    assert_eq!(index.thresholds(), Some(other));
    index.stop().await;
}

/// generation moves on every vector change and only then
#[rt::test]
async fn generation_moves_on_every_vector_change() {
    let dir = dir();
    let Harness { index, embedders, .. } = harness(&dir, Some(&fake()));
    let g0 = index.generation();
    index.set_entry(ADS_ID, ads());
    assert_eq!(index.generation(), g0, "text alone is no vector change");
    index.embed_for_save(&strings([ADS_ID])).await;
    index.idle().await;
    let g1 = index.generation();
    assert!(g1 > g0);
    index.set_entry(ADS_ID, ads());
    assert_eq!(index.generation(), g1, "same header and body: kept");
    index.set_entry(ADS_ID, VectorEntryText { title: "Renamed".into(), ..ads() });
    let g2 = index.generation();
    assert!(g2 > g1);
    assert_eq!(index.entry_vector(ADS_ID), None, "stale vectors are dropped at once");
    index.embed_for_save(&strings([ADS_ID])).await;
    index.idle().await;
    let g3 = index.generation();
    assert!(g3 > g2);
    index.remove_entry(ADS_ID);
    assert!(index.generation() > g3);
    assert!(index.embedded_ids().is_empty());
    let g4 = index.generation();
    embedders.set(Some(FakeEmbedder::new(FakeEmbedderOptions { model_id: Some("fake/other".into()), ..Default::default() })));
    assert!(index.generation() > g4, "another model");
    index.stop().await;
}

/// cached vectors are reused across restarts by key; an edited header is embedded again
#[rt::test]
async fn cached_vectors_are_reused_across_restarts() {
    let dir = dir();
    let embedder = fake();
    let first = harness(&dir, Some(&embedder));
    embed_all(&first.index, [(ADS_ID, ads()), (APP_ID, app())]).await;
    first.index.stop().await;
    assert_eq!(embedder.texts.get(), 2);

    let embedder = fake();
    let Harness { index, .. } = harness(&dir, Some(&embedder));
    index.set_entry(ADS_ID, ads());
    index.set_entry(APP_ID, VectorEntryText { title: "Renamed listing".into(), ..app() });
    index.load_cached().await;
    assert_eq!(embedder.texts.get(), 0);
    assert!(index.entry_vector(ADS_ID).is_some());
    assert_eq!(index.entry_vector(APP_ID), None);
    index.backfill();
    index.idle().await;
    assert_eq!(embedder.texts.get(), 1, "only the renamed entry");
    assert!(index.entry_vector(APP_ID).is_some());
    index.stop().await;
}

/// a failing model: no query vector, one warning, nothing answered until the runtime changes
#[rt::test]
async fn a_failing_model_answers_nothing_until_the_runtime_changes() {
    let failing = fake();
    let dir = dir();
    let Harness { index, embedders, logger } = harness(&dir, Some(&failing));
    embed_all(&index, [(ADS_ID, ads())]).await;
    assert!(index.entry_vector(ADS_ID).is_some());
    let generation = index.generation();
    failing.fail_with.replace(Some(Error::new("model file missing")));
    assert_eq!(index.embed_query("budget").await.unwrap(), None);
    assert_eq!(index.embed_query("budget").await.unwrap(), None);
    assert_eq!(logger.lines.borrow().iter().filter(|line| line.contains("embeddings are unavailable")).count(), 1);
    assert_eq!(index.model_id(), None);
    assert_eq!(index.entry_vector(ADS_ID), None);
    assert!(index.generation() > generation);
    embedders.set(Some(fake()));
    assert_eq!(index.model_id().as_deref(), Some("fake/semantic"));
    assert!(index.entry_vector(ADS_ID).is_some(), "the same model's vectors are usable again");
    index.stop().await;
}

/// an embedding cache that cannot be written does not turn embeddings off
#[rt::test]
async fn an_unwritable_cache_does_not_turn_embeddings_off() {
    let dir = dir();
    let index_dir = dir.write("index", "a file where the directory belongs");
    let Harness { index, logger, .. } = harness_at(&index_dir, Some(&fake()));
    embed_all(&index, [(ADS_ID, ads())]).await;
    assert_eq!(index.model_id().as_deref(), Some("fake/semantic"));
    assert!(index.entry_vector(ADS_ID).is_some());
    let logged = |text: &str| logger.lines.borrow().iter().any(|line| line.contains(text));
    assert!(logged("embedding cache write failed"));
    assert!(!logged("embeddings are unavailable"));
    index.stop().await;
}

/// a query whose embedder was replaced meanwhile says nothing about the new one
#[rt::test]
async fn a_replaced_embedders_query_says_nothing_about_the_new_one() {
    let dir = dir();
    let embedder = fake();
    let Harness { index, embedders, logger } = harness(&dir, Some(&embedder));
    let gate: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let started: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let (held, entered) = (gate.promise(), started.clone());
    embedder.embed_with.replace(Some(Rc::new(move |_, _| {
        let (held, entered) = (held.clone(), entered.clone());
        Box::pin(async move {
            entered.resolve(());
            held.await;
            Err(Error::new("the embedder was disposed"))
        })
    })));
    let asked = index.clone();
    let query = rt::spawn(async move { asked.embed_query("budget").await.unwrap() });
    started.promise().await;
    embedders.set(Some(FakeEmbedder::new(FakeEmbedderOptions { model_id: Some("fake/other".into()), ..Default::default() })));
    let generation = index.generation();
    gate.resolve(());
    assert_eq!(query.await, None);
    assert!(logger.lines.borrow().is_empty());
    assert_eq!(index.generation(), generation);
    index.stop().await;
}

/// without an embedder everything is empty and nothing is queued
#[rt::test]
async fn without_an_embedder_everything_is_empty() {
    let dir = dir();
    let Harness { index, .. } = harness(&dir, None);
    index.set_entry(ADS_ID, ads());
    index.embed_for_save(&strings([ADS_ID])).await;
    index.backfill();
    index.idle().await;
    assert_eq!(index.model_id(), None);
    assert_eq!(index.thresholds(), None);
    assert_eq!(index.embed_query("x").await.unwrap(), None);
    assert!(index.embedded_ids().is_empty());
    assert_eq!(index.entry_vector(ADS_ID), None);
    index.stop().await;
}

fn model_a() -> Rc<FakeEmbedder> {
    FakeEmbedder::new(FakeEmbedderOptions { model_id: Some("fake/a".into()), ..Default::default() })
}
fn model_b() -> Rc<FakeEmbedder> {
    let groups = Some(vec![strings(["learning", "phase"])]);
    FakeEmbedder::new(FakeEmbedderOptions { model_id: Some("fake/b".into()), groups, ..Default::default() })
}
fn ads_passage() -> String {
    embedding_passage(&embedding_header(&ads()), &ads().body)
}

/// a model switch while a cache opens never attaches the old model's cached vectors to the new one
#[rt::test]
async fn a_model_switch_while_a_cache_opens() {
    let dir = dir();
    let a = model_a();
    let first = harness(&dir, Some(&a));
    embed_all(&first.index, [(ADS_ID, ads())]).await;
    first.index.stop().await;
    next_ms().await;

    // Model a's cache is on disk; the runtime switches to model b (same size) while a's cache opens.
    let b = model_b();
    let second = harness(&dir, Some(&a));
    second.index.set_entry(ADS_ID, ads());
    let index = second.index.clone();
    let loading = rt::spawn(async move { index.load_cached().await });
    second.embedders.set(Some(b.clone()));
    second.index.backfill();
    loading.await;
    second.index.idle().await;
    assert_eq!(b.texts.get(), 1, "model b embeds the entry itself");
    let passage = ads_passage();
    assert_ne!(a.vector(&passage), b.vector(&passage));
    assert_eq!(second.index.entry_vector(ADS_ID).unwrap().to_vec(), b.vector(&passage));
    second.index.stop().await;

    // The cache on disk is model b's now, holding b's vectors.
    let b2 = model_b();
    let third = harness(&dir, Some(&b2));
    third.index.set_entry(ADS_ID, ads());
    third.index.load_cached().await;
    assert_eq!(b2.texts.get(), 0);
    assert_eq!(third.index.entry_vector(ADS_ID).unwrap().to_vec(), b.vector(&passage));
    third.index.stop().await;
}

/// a batch the old model was embedding when the model changed is dropped, never filed or attached
#[rt::test]
async fn an_old_models_batch_in_flight_is_dropped() {
    let dir = dir();
    let a = model_a();
    let Harness { index, embedders, .. } = harness(&dir, Some(&a));
    let gate: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let started: Rc<Deferred<()>> = Rc::new(Deferred::new());
    let (own, held, entered) = (Rc::downgrade(&a), gate.promise(), started.clone());
    a.embed_with.replace(Some(Rc::new(move |texts, kind| {
        let (own, held, entered) = (own.clone(), held.clone(), entered.clone());
        Box::pin(async move {
            entered.resolve(());
            held.await;
            own.upgrade().unwrap().embed_texts(&texts, kind).await
        })
    })));
    index.set_entry(ADS_ID, ads());
    index.backfill();
    started.promise().await;

    // Model b arrives and its cache opens while a's batch is in flight.
    next_ms().await;
    let b = model_b();
    embedders.set(Some(b.clone()));
    index.load_cached().await;
    let generation = index.generation();
    gate.resolve(());
    index.idle().await;
    assert_eq!(index.generation(), generation, "a's vectors were not attached");
    assert_eq!(index.entry_vector(ADS_ID), None);

    index.backfill();
    index.idle().await;
    let passage = ads_passage();
    assert_eq!(index.entry_vector(ADS_ID).unwrap().to_vec(), b.vector(&passage));
    index.stop().await;
    // Only b's rows were filed: a restart on b reads them without embedding.
    let b2 = model_b();
    let again = harness(&dir, Some(&b2));
    again.index.set_entry(ADS_ID, ads());
    again.index.load_cached().await;
    assert_eq!(b2.texts.get(), 0);
    assert_eq!(again.index.entry_vector(ADS_ID).unwrap().to_vec(), b.vector(&passage));
    again.index.stop().await;
}

/// backfillAll embeds every tracked entry at once, and again for each new embedder
#[rt::test]
async fn backfill_all_embeds_every_tracked_entry() {
    let dir = dir();
    let Harness { index, embedders, .. } = harness(&dir, None);
    index.set_entry(ADS_ID, ads());
    index.set_entry(APP_ID, app());
    index.backfill_all().await;
    index.idle().await;
    assert!(index.embedded_ids().is_empty());
    let arriving = fake();
    embedders.set(Some(arriving.clone()));
    index.idle().await;
    let mut embedded = index.embedded_ids().to_vec();
    embedded.sort();
    assert_eq!(embedded, [ADS_ID, APP_ID]);
    assert_eq!(arriving.texts.get(), 2);
    // Another change event for the same embedder (a settings toggle): nothing is embedded twice.
    embedders.set(Some(arriving.clone()));
    index.idle().await;
    index.backfill();
    index.idle().await;
    assert_eq!(arriving.texts.get(), 2);
    index.stop().await;
}
