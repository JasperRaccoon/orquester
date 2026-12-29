//! Port of apps/daemon/src/knowledge/search/similarity.perf.test.ts
//!
//! CPU budgets are relative to same-run independent scans, so host scheduling cannot fail them. Vectors come from a controlled embedder at the real
//! model's 384 dimensions (clustered, so neighbours and duplicates exist).
use super::insights::KnowledgeInsightsListOptions;
use super::search::{KnowledgeEntryDetailOptions, KnowledgeSearch, KnowledgeSearchOptions, KnowledgeSearchStore as _};
use super::test_fakes::{
    FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, FakeStore, edge, load_graph, node, silent_logger, thread_cpu, thread_cpu_floor, work_clock,
};
use super::test_kit::{graph_over, only, prng, record_id, strings};
use orq_api_5::api_pkg::{KnowledgeSearchFilters, KnowledgeSearchRequest, KnowledgeVisibility};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorThresholds;
use orq_knowledge_search_1::knowledge::search::facets::compute_knowledge_facets;
use orq_knowledge_search_1::knowledge::search::filters::{entry_matches_filter, parse_knowledge_filters};
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, entry_in_scope};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarityGraphOptions, KnowledgeSimilarityStore as _};
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedKind;
use rt::crypto::sha256;
use rt::re;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

const ENTRIES: usize = 5_000;
const DIMS: usize = 384;
const ALL: KnowledgeVisibility = KnowledgeVisibility::All;

struct Corpus<R> {
    store: Rc<FakeStore>,
    graph: Rc<KnowledgeGraph>,
    collections: Vec<String>,
    search: Rc<KnowledgeSearch>,
    entry_ids: Vec<String>,
    random: R,
    vectors: Rc<[Rc<[f32]>]>,
    _index: TempDir,
}

async fn corpus(count: usize) -> Corpus<impl FnMut() -> f64> {
    let mut random = prng(7);
    let store = FakeStore::new();
    let collections: Vec<String> = (0..8).map(|i| store.collection(&record_id("kc_", i, 10), &format!("Collection {i}")).id).collect();
    let mut vectors: Vec<Rc<[f32]>> = Vec::new();
    let centres: Vec<Vec<f64>> = (0..60).map(|_| (0..DIMS).map(|_| random() - 0.5).collect()).collect();
    let centre_texts: Vec<String> = (0..60).map(|c| (0..60).map(|w| format!("c{c}w{w}")).collect::<Vec<_>>().join(" ")).collect();
    let mut entry_ids: Vec<String> = Vec::new();
    for i in 0..count {
        let entry_id = record_id("ke_", i, 12);
        // Entries of one centre are near-copies (possible duplicates need both meaning and text).
        store.put(
            &entry_id,
            &format!("{} entry {i}", centre_texts[i % centre_texts.len()]),
            &[&collections[i % collections.len()]],
            |meta| {
                meta.title = format!("Title {} topic {}", i % 300, i % 17);
                meta.kind = ["thread", "article", "note", "post"][i % 4].into();
                meta.author = Some(format!("Author {}", i % 90));
                meta.handle = (i % 3 == 0).then(|| format!("handle{}", i % 90));
                meta.posted_at = (i % 2 == 0).then(|| format!("{}-05-01", 2018 + i % 9));
            },
            true,
        );
        entry_ids.push(entry_id);
        let vector: Vec<f32> = centres[i % centres.len()].iter().map(|x| (x + (random() - 0.5) * 0.3) as f32).collect();
        let norm = vector.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
        vectors.push(vector.iter().map(|x| (f64::from(*x) / norm) as f32).collect());
    }
    let graph = graph_over(&store);
    let nodes: Vec<_> = (0..count * 2 / 5)
        .map(|i| {
            let sources = 1 + (random() * 5.0) as usize;
            let sources: Vec<String> = (0..sources).map(|_| format!("{}.md", entry_ids[(random() * count as f64) as usize])).collect();
            node(&format!("concept-{i}"), &format!("Concept {i}"), &sources, json!({}))
        })
        .collect();
    load_graph(&graph, &nodes, &[]).await.unwrap();
    let vectors: Rc<[Rc<[f32]>]> = vectors.into();
    let index = temp_dir("kg-similarity-perf-");
    let embedder = FakeEmbedder::new(FakeEmbedderOptions {
        model_id: Some("similarity-perf-fixture".into()),
        dimensions: Some(DIMS),
        thresholds: Some(KnowledgeVectorThresholds { minimum: 0.3, good: 0.5, strong: 0.7, duplicate: 0.9 }),
        ..Default::default()
    });
    let known = vectors.clone();
    embedder.embed_with.replace(Some(Rc::new(move |texts, kind| {
        let vector = |text: &String| {
            if kind == KnowledgeEmbedKind::Query {
                return known[0].clone();
            }
            let entry = re!(r"\bentry (\d+)\s*$").exec(text).expect("fixture passage identifies its entry");
            known[entry.get(1).unwrap().parse::<usize>().unwrap()].clone()
        };
        let embedded = texts.iter().map(vector).collect();
        Box::pin(async move { Ok(embedded) })
    })));
    let search = KnowledgeSearch::new(KnowledgeSearchOptions {
        store: store.clone(),
        graph: graph.clone(),
        embedders: FakeEmbedderSource::new(Some(embedder)),
        index_dir: index.path().to_owned(),
        logger: Some(silent_logger()),
    });
    search.start().await;
    search.search(&KnowledgeSearchRequest { query: Some("warm up".into()), ..Default::default() }, &ALL).await.unwrap();
    search.idle().await;
    Corpus { store, graph, collections, search, entry_ids, random, vectors, _index: index }
}

/// A plain, independent cosine scan: one query, or every pair, at the fixture's real dimensions.
fn vector_floor(rows: &[Rc<[f32]>], pairs: bool) -> f64 {
    thread_cpu_floor(|| {
        let mut sum = 0.0;
        for i in 0..if pairs { rows.len() } else { 1 } {
            for j in if pairs { i + 1 } else { 0 }..rows.len() {
                for d in 0..DIMS {
                    sum += f64::from(rows[i][d]) * f64::from(rows[j][d]);
                }
            }
        }
        sum
    })
}

fn p95(timings: &[f64]) -> f64 {
    let mut timings = timings.to_vec();
    timings.sort_by(f64::total_cmp);
    timings[(timings.len() as f64 * 0.95) as usize]
}

/// Counts the event loop's turns until it is stopped (TS: a `setImmediate` that sets the next one).
struct Turns {
    count: Rc<Cell<usize>>,
    running: Rc<Cell<bool>>,
}
impl Turns {
    fn start() -> Self {
        let turns = Self { count: Rc::default(), running: Rc::new(Cell::new(true)) };
        let (count, running) = (turns.count.clone(), turns.running.clone());
        rt::spawn(async move {
            loop {
                count.set(count.get() + 1);
                if !running.get() {
                    break;
                }
                rt::promise::tick().await;
            }
        });
        turns
    }
    /// How many so far; no more are counted.
    fn stop(&self) -> usize {
        self.running.set(false);
        self.count.get()
    }
}

/// entry detail with similar entries and duplicates, and facets, over 5,000 entries: bounded CPU per vector scan
#[rt::test]
async fn entry_detail_and_facets_have_a_bounded_cpu() {
    let Corpus { store, collections, search, entry_ids, mut random, vectors, _index, .. } = corpus(ENTRIES).await;
    let floor = vector_floor(&vectors, false);
    let visibilities = [ALL, only(&[&collections[0], &collections[1], &collections[2]])];

    let mut detail: Vec<f64> = Vec::new();
    for q in 0..60 {
        let visibility = &visibilities[q % 2];
        let scope = search.scope(visibility, None);
        let visible: Vec<&String> = entry_ids.iter().filter(|id| entry_in_scope(&store.get_meta(id).unwrap(), &scope)).collect();
        let target = visible[(random() * visible.len() as f64) as usize];
        let started = thread_cpu();
        let result = search.entry_detail(target, visibility, KnowledgeEntryDetailOptions::default()).await.unwrap().unwrap();
        detail.push(thread_cpu() - started);
        assert!(result.similar.is_some_and(|similar| !similar.is_empty()), "{target}");
        assert!(result.possible_duplicates.is_some_and(|duplicates| !duplicates.is_empty()), "{target}");
    }

    let mut facets: Vec<f64> = Vec::new();
    for q in 0..60 {
        let visibility = &visibilities[q % 2];
        let started = thread_cpu();
        let filters = (q % 3 == 0).then(|| KnowledgeSearchFilters {
            kinds: Some(strings(["thread", "note"])),
            years: Some(strings(["2020", "2026"])),
            ..Default::default()
        });
        let filter = parse_knowledge_filters(filters.as_ref()).unwrap();
        let scope = search.scope(visibility, (q % 4 == 0).then_some(&collections[..1]));
        let kept: Vec<_> =
            store.list_meta().iter().filter(|meta| entry_in_scope(meta, &scope) && entry_matches_filter(meta, &filter)).cloned().collect();
        let result = compute_knowledge_facets(&kept, &scope, &store.list_collections());
        facets.push(thread_cpu() - started);
        assert!(!result.kinds.is_empty());
    }

    let budget = floor * 12.0;
    assert!(p95(&detail) < budget, "entry detail p95 {:.1} ms (budget {budget:.1} ms)", p95(&detail));
    assert!(p95(&facets) < budget, "facets p95 {:.1} ms (budget {budget:.1} ms)", p95(&facets));
    search.stop().await;
}

/// similarity graph over 1,000 entries: bounded CPU per pair scan and yielding to the event loop
#[rt::test]
async fn the_similarity_graph_has_a_bounded_cpu_and_yields() {
    let Corpus { search, vectors, _index, .. } = corpus(1_001).await;
    let floor = vector_floor(&vectors[..1_000], true);
    let clock = work_clock(32);
    let scope = search.scope(&ALL, None);
    let turns = Turns::start();
    let started = thread_cpu();
    let graph = search.similarity.graph(KnowledgeSimilarityGraphOptions { limit: Some(1_000), k: Some(3) }, &scope).await;
    let cold = thread_cpu() - started;
    let turns = turns.stop();
    assert_eq!(graph.nodes.len(), 1_000);
    assert!(graph.truncated);
    assert!(cold < floor * 8.0, "cold {cold:.0} ms (budget {:.0} ms)", floor * 8.0);
    assert!(turns > 1, "the event loop ran while the graph was computed");
    drop(clock);
    search.stop().await;
}

/// This process's CPU, right now, for one pass insights cannot avoid: every visible entry's concepts read from the graph and its metadata hashed
/// (median of 3).
fn insights_floor(graph: &KnowledgeGraph, store: &FakeStore, ids: &[String], scope: &KnowledgeScope) -> f64 {
    thread_cpu_floor(|| {
        let mut hash = sha256();
        let mut sink = 0;
        for id in ids {
            sink += graph.concepts_of_entry(id, scope).len();
            let meta = store.get_meta(id).unwrap();
            hash = hash.update(format!("{}\0{}\0{}\n", meta.id, meta.updated_at, meta.collections.join(",")));
        }
        (sink + hash.digest().len()) as f64
    })
}

// Insights may use at most 64× the same-run visible-concept scan CPU, with similarity/gaps cached.
/// insights over 2,000 entries: bounded CPU per visible-entry scan (link gaps aside), yielding while gaps compute
#[rt::test]
async fn insights_have_a_bounded_cpu_and_yield() {
    let Corpus { store, graph, search, entry_ids, mut random, _index, .. } = corpus(2_000).await;
    let types = ["Tactic", "Rule", "Metric", "Topic", "Tool", "Person"];
    let mut nodes: Vec<_> = (0..4_000)
        .map(|i| {
            let sources = 1 + (random().powi(2) * 6.0) as usize;
            let sources: Vec<String> =
                (0..sources).map(|_| format!("{}.md", entry_ids[(random() * entry_ids.len() as f64) as usize])).collect();
            node(&format!("concept-{i}"), &format!("Concept {i}"), &sources, json!({ "type": types[i % types.len()] }))
        })
        .collect();
    let mut edges: Vec<_> = (0..200)
        .map(|i| edge(&format!("x-{i}"), &format!("concept-{}", (i * 6) % 4_000), &format!("concept-{}", (i * 6 + 3_006) % 4_000), None, "contradicts"))
        .collect();
    // A topic per vector centre on its entries, and a claim of one entry about it per 4 entries: single-source claims whose topic their cluster
    // discusses.
    for c in 0..60 {
        let sources: Vec<String> = entry_ids.iter().skip(c).step_by(60).map(|id| format!("{id}.md")).collect();
        nodes.push(node(&format!("topic-{c}"), &format!("Topic {c}"), &sources, json!({ "type": "Topic" })));
    }
    for (n, id) in entry_ids.iter().step_by(4).enumerate() {
        nodes.push(node(&format!("claim-{id}"), &format!("Claim of {id}"), &[format!("{id}.md")], json!({ "type": "Tactic" })));
        edges.push(edge(&format!("about-{n}"), &format!("claim-{id}"), &format!("topic-{}", (n * 4) % 60), None, "about"));
    }
    load_graph(&graph, &nodes, &edges).await.unwrap();
    let scope = search.scope(&ALL, None);

    let clock = work_clock(32);
    let turns = Turns::start();
    let first = search.insights.list(KnowledgeInsightsListOptions { limit: Some(20) }, &scope).await;
    assert!(turns.stop() > 1, "the event loop ran while the graph and gaps were computed");

    let floor = insights_floor(&graph, &store, &entry_ids, &scope);
    let mut timings: Vec<f64> = Vec::new();
    for limit in (1..=50).filter(|limit| *limit != 20) {
        let at = thread_cpu();
        let result = search.insights.list(KnowledgeInsightsListOptions { limit: Some(limit) }, &scope).await;
        timings.push(thread_cpu() - at);
        assert_eq!(result.totals, first.totals);
    }
    let budget = floor * 64.0;
    let totals = &first.totals;
    assert!(totals.contradictions > 0 && totals.bridges > 0 && totals.single_source > 0, "{totals:?}");
    assert!(p95(&timings) < budget, "insights p95 {:.1} ms (budget {budget:.0} ms)", p95(&timings));
    drop(clock);
    search.stop().await;
}
