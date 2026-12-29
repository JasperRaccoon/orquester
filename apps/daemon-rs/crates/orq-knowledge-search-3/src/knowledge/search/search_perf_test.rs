//! Port of apps/daemon/src/knowledge/search/search.perf.test.ts
//!
//! Search CPU is bounded against an independent same-run lexical/vector scan over the same corpus. A fake embedder uses the real model's 384 dimensions;
//! real inference has its own model gate.
use super::search::{KnowledgeSearch, KnowledgeSearchOptions};
use super::test_fakes::{
    FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, FakeStore, edge, load_graph, node, silent_logger, thread_cpu, thread_cpu_floor,
};
use super::test_kit::{graph_over, only, prng, record_id, strings};
use orq_api_5::api_pkg::{KnowledgeSearchFilters, KnowledgeSearchRequest, KnowledgeSearchSort, KnowledgeVisibility};
use rt::testing::temp_dir;
use rt::{date, num, re};
use serde_json::json;

const ENTRIES: usize = 5_000;
const CONCEPTS: usize = 3_000;
const KINDS: [&str; 4] = ["post", "thread", "article", "note"];

/// hybrid search over 5,000 entries with filters, MMR, facets and paging: bounded CPU per corpus scan
#[rt::test]
async fn hybrid_search_has_a_bounded_cpu() {
    let mut random = prng(42);
    let vocabulary: Vec<String> = (0..3_000).map(|i| format!("w{}", num::to_string_radix(f64::from(i), 36))).collect();
    let store = FakeStore::new();
    let collections: Vec<String> = (0..8).map(|i| store.collection(&record_id("kc_", i, 10), &format!("Collection {i}")).id).collect();
    let mut entry_ids: Vec<String> = Vec::new();
    for i in 0..ENTRIES {
        let count = 40 + (random() * 200.0) as usize;
        let words: Vec<&str> = (0..count).map(|_| vocabulary[(random().powi(2) * vocabulary.len() as f64) as usize].as_str()).collect();
        let entry_id = record_id("ke_", i, 12);
        let posted = if random() < 0.5 {
            None
        } else {
            let day = (random() * 1_000.0).floor();
            Some(date::iso((date::parse("2024-01-01") + day * 86_400_000.0) as i64))
        };
        store.put(
            &entry_id,
            &words.join(" "),
            &[&collections[i % collections.len()]],
            |meta| {
                meta.title = words[..6].join(" ");
                meta.kind = KINDS[i % KINDS.len()].into();
                meta.author = Some(format!("Author {}", i % 40));
                meta.handle = (i % 3 == 0).then(|| format!("handle{}", i % 40));
                meta.posted_at = posted;
            },
            true,
        );
        entry_ids.push(entry_id);
    }
    let mut below = |count: usize| (random() * count as f64) as usize;
    let nodes: Vec<_> = (0..CONCEPTS)
        .map(|i| {
            let name = format!("{} {}", vocabulary[i], vocabulary[(i * 7) % vocabulary.len()]);
            let sources: Vec<String> = (0..1 + below(4)).map(|_| format!("{}.md", entry_ids[below(ENTRIES)])).collect();
            node(&format!("concept-{i}"), &name, &sources, json!({}))
        })
        .collect();
    let edges: Vec<_> = (0..CONCEPTS * 3)
        .map(|i| {
            let a = below(CONCEPTS);
            let b = (a + 1 + below(CONCEPTS - 1)) % CONCEPTS;
            let source = format!("{}.md", entry_ids[below(ENTRIES)]);
            edge(&format!("edge-{i}"), &format!("concept-{a}"), &format!("concept-{b}"), Some(&[source]), "related_to")
        })
        .collect();
    let graph = graph_over(&store);
    load_graph(&graph, &nodes, &edges).await.unwrap();

    let index_dir = temp_dir("kg-perf-");
    let embedder = FakeEmbedder::new(FakeEmbedderOptions { dimensions: Some(384), ..Default::default() });
    let search = KnowledgeSearch::new(KnowledgeSearchOptions {
        store: store.clone(),
        graph,
        embedders: FakeEmbedderSource::new(Some(embedder)),
        index_dir: index_dir.path().to_owned(),
        logger: Some(silent_logger()),
    });
    search.start().await;
    search.idle().await;
    let index = search.vector_index();
    assert_eq!(index.embedded_ids().len(), ENTRIES, "the benchmark must index all 5,000 distinct entries");

    let rows: Vec<_> = entry_ids.iter().map(|id| (store.entries.borrow()[id].body.clone(), index.entry_vector(id).unwrap())).collect();
    let budget = thread_cpu_floor(|| {
        let mut sink = 0.0;
        for (body, vector) in &rows {
            for word in re!(r"\s+").split(body) {
                if word == vocabulary[0] {
                    sink += 1.0;
                }
            }
            for d in 0..384 {
                sink += f64::from(vector[d]) * f64::from(rows[0].1[d]);
            }
        }
        sink
    }) * 8.0;
    let visibilities = [KnowledgeVisibility::All, only(&[&collections[0], &collections[1], &collections[2]])];
    let mut timings: Vec<f64> = Vec::new();
    // Every request diversifies (MMR is the default); most also filter,
    // count facets, sort by recency, page, or search by example.
    for q in 0..80 {
        let query = (0..2 + q % 4).map(|_| vocabulary[below(400)].as_str()).collect::<Vec<_>>().join(" ");
        let visibility = &visibilities[q % 2];
        let variant = q % 5;
        let plain = KnowledgeSearchRequest { query: Some(query.clone()), limit: Some(8), ..Default::default() };
        let request = match variant {
            0 => plain,
            1 => {
                let filters = KnowledgeSearchFilters {
                    kinds: Some(strings(["thread", "post"])),
                    years: Some(strings(["2024", "2025", "2026"])),
                    ..Default::default()
                };
                KnowledgeSearchRequest { filters: Some(filters), facets: Some(true), ..plain }
            }
            2 => {
                let filters = KnowledgeSearchFilters { saved_after: Some("2026-01-01".into()), ..Default::default() };
                KnowledgeSearchRequest { sort: Some(KnowledgeSearchSort::Recent), facets: Some(true), filters: Some(filters), ..plain }
            }
            3 => {
                // Entry q·8 is in the first collection, visible to both callers.
                let filters = KnowledgeSearchFilters { authors: Some((0..20).map(|i| format!("Author {i}")).collect()), ..Default::default() };
                KnowledgeSearchRequest { similar_to: Some(vec![entry_ids[q * 8].clone()]), filters: Some(filters), ..plain }
            }
            _ => KnowledgeSearchRequest { limit: Some(25), facets: Some(true), ..plain },
        };
        let mut started = thread_cpu();
        let result = search.search(&request, visibility).await.unwrap();
        timings.push(thread_cpu() - started);
        assert!(result.total.is_some() && (variant != 0 || !result.hits.is_empty()), "{query}");
        assert!(request.facets != Some(true) || result.facets.is_some());
        if let Some(cursor) = result.next_cursor.flatten() {
            started = thread_cpu();
            search.search(&KnowledgeSearchRequest { cursor: Some(cursor), ..request }, visibility).await.unwrap();
            timings.push(thread_cpu() - started);
        }
    }
    timings.sort_by(f64::total_cmp);
    let p95 = timings[(timings.len() as f64 * 0.95) as usize];
    assert!(p95 < budget, "p95 {p95:.1} ms (budget {budget:.1} ms)");
    search.stop().await;
}
