//! Port of apps/daemon/src/knowledge/search/eval/harness.ts
//!
//! The retrieval evaluation harness (retrieval spec P0.4): the evaluation set in an in-memory store behind a real [`KnowledgeSearch`], recall@k and
//! MRR over its queries, and the calibration data the model's similarity thresholds are chosen from (`install/pins.rs`). Test support: never runs in
//! the daemon.
use super::super::search::{KnowledgeSearch, KnowledgeSearchOptions};
use super::super::test_fakes::{FakeEmbedderSource, FakeStore, silent_logger};
use super::corpus::{EvalEntry, EvalQuery};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeSearchHit, KnowledgeSearchRequest, KnowledgeSimilarityGraphResponse, KnowledgeVisibility};
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarityGraphOptions, dot};
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder};
use orq_knowledge_transfer_1::knowledge::search::text::{EmbeddingHeaderFields, chunk_body, embedding_header, embedding_passage};
use rt::{LocalBoxFuture, Result, fs, num, os, path, str16};
use std::rc::Rc;

/// Entry ids, best first, for a query.
pub type EvalRanker<'a> = &'a dyn Fn(&'static str) -> LocalBoxFuture<'a, Result<Vec<String>>>;

#[derive(Clone, Debug, PartialEq)]
pub struct EvalQueryResult {
    pub query: EvalQuery,
    /// The ranked entry ids the ranker returned.
    pub ranked: Vec<String>,
    /// Share of the expected entries in the top k.
    pub recall: f64,
    /// 1 / rank of the first expected entry (0 when none was returned).
    pub reciprocal_rank: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvalReport {
    pub k: usize,
    /// Mean recall@k over the queries.
    pub recall_at_k: f64,
    /// Mean reciprocal rank over the queries.
    pub mrr: f64,
    pub results: Vec<EvalQueryResult>,
}

/// recall@k (5 when `None`) and MRR of `rank` over `queries`.
pub async fn evaluate(rank: EvalRanker<'_>, queries: &[EvalQuery], k: Option<usize>) -> Result<EvalReport> {
    let k = k.unwrap_or(5);
    let mut results = Vec::with_capacity(queries.len());
    for query in queries {
        let ranked = rank(query.text).await?;
        let found = query.expected.iter().filter(|id| ranked.iter().take(k).any(|ranked| ranked == *id)).count();
        let first = ranked.iter().position(|id| query.expected.contains(&id.as_str()));
        results.push(EvalQueryResult {
            query: *query,
            ranked,
            recall: if query.expected.is_empty() { 1.0 } else { found as f64 / query.expected.len() as f64 },
            reciprocal_rank: first.map_or(0.0, |first| 1.0 / (first + 1) as f64),
        });
    }
    let mean = |value: fn(&EvalQueryResult) -> f64| {
        if results.is_empty() { 0.0 } else { results.iter().map(value).fold(0.0, |sum, value| sum + value) / results.len() as f64 }
    };
    Ok(EvalReport { k, recall_at_k: mean(|result| result.recall), mrr: mean(|result| result.reciprocal_rank), results })
}

/// What [`open_eval_search`] answers: searches with visibility `All`.
pub struct EvalSearch {
    search: Rc<KnowledgeSearch>,
    index_dir: String,
}
impl EvalSearch {
    /// Entry hits of a search, best first, up to `limit` (10 when `None`).
    pub async fn rank(&self, query: &str, limit: Option<i64>) -> Result<Vec<String>> {
        self.entries(&KnowledgeSearchRequest { query: Some(query.to_owned()), limit: Some(limit.unwrap_or(10)), ..Default::default() }).await
    }
    /// Entry hits of any search request, best first.
    pub async fn entries(&self, request: &KnowledgeSearchRequest) -> Result<Vec<String>> {
        let response = self.search.search(request, &KnowledgeVisibility::All).await?;
        let id = |hit| match hit {
            KnowledgeSearchHit::Entry(hit) => Some(hit.entry.meta.id),
            KnowledgeSearchHit::Concept(_) => None,
        };
        Ok(response.hits.into_iter().filter_map(id).collect())
    }
    /// The similarity graph over every entry.
    pub async fn similarity_graph(&self, query: KnowledgeSimilarityGraphOptions) -> KnowledgeSimilarityGraphResponse {
        self.search.similarity.graph(query, &self.search.scope(&KnowledgeVisibility::All, None)).await
    }
    /// Stops the search and removes its index directory.
    pub async fn close(&self) -> Result<()> {
        self.search.stop().await;
        fs::rm(&self.index_dir, fs::RmOptions::new().recursive(true).force(true)).await
    }
}

/// The entries in a store behind a [`KnowledgeSearch`] over `embedder` (`None`: text only), with every entry indexed and embedded before it returns.
pub async fn open_eval_search(entries: &[EvalEntry], embedder: Option<Rc<dyn KnowledgeEmbedder>>) -> Result<EvalSearch> {
    let index_dir = fs::mkdtemp(&path::join(&[&os::tmpdir(), "kg-eval-"])).await?;
    let store = FakeStore::new();
    for entry in entries {
        let described = |meta: &mut orq_api_5::api_pkg::KnowledgeEntryMeta| {
            meta.title = entry.title.to_owned();
            meta.author = entry.author.map(str::to_owned);
            meta.handle = entry.handle.map(str::to_owned);
            meta.kind = entry.kind.to_owned();
        };
        store.put(entry.id, entry.body, &[], described, true);
    }
    let graph = KnowledgeGraph::new(KnowledgeGraphOptions { entries: store.lookup(), logger: Some(silent_logger()) });
    let search = KnowledgeSearch::new(KnowledgeSearchOptions {
        store,
        graph,
        embedders: FakeEmbedderSource::new(embedder),
        index_dir: index_dir.clone(),
        logger: Some(silent_logger()),
    });
    search.start().await;
    search.idle().await;
    Ok(EvalSearch { search, index_dir })
}

/// Five-number summary of a sample (NaN for an empty one).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spread {
    pub n: usize,
    pub min: f64,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
    pub max: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CalibrationReport {
    /// Query → best chunk of an entry that answers it.
    pub matched: Spread,
    /// Query → best chunk of an entry that does not.
    pub unmatched: Spread,
    /// Query → the best-scoring entry that does not answer it (the hardest negative), per query.
    pub hardest_unmatched: Spread,
    /// Entry ↔ entry (L2-normalized mean of chunk vectors): near-copies.
    pub duplicates: Spread,
    /// Entry ↔ entry: same topic, not copies.
    pub same_topic: Spread,
    /// Entry ↔ entry: different topics.
    pub other_topic: Spread,
}

fn spread(mut values: Vec<f64>) -> Spread {
    values.sort_by(f64::total_cmp);
    let last = values.len().saturating_sub(1);
    let at = |q: f64| values.get((num::round(q * last as f64) as usize).min(last)).copied().unwrap_or(f64::NAN);
    Spread { n: values.len(), min: at(0.0), p10: at(0.1), p50: at(0.5), p90: at(0.9), max: at(1.0) }
}

fn mean_normalized(vectors: &[Rc<[f32]>]) -> Vec<f32> {
    let mut out = vec![0.0_f32; vectors.first().map_or(0, |vector| vector.len())];
    for vector in vectors {
        for (sum, x) in out.iter_mut().zip(vector.iter()) {
            *sum = (f64::from(*sum) + f64::from(*x)) as f32;
        }
    }
    let norm = dot(&out, &out).sqrt();
    let norm = if norm == 0.0 { 1.0 } else { norm };
    out.iter().map(|x| (f64::from(*x) / norm) as f32).collect()
}

/// The cosines the thresholds are calibrated from, embedding exactly as search does: queries as [`KnowledgeEmbedKind::Query`], every chunk as
/// `embedding_passage(embedding_header(meta), chunk)` of [`KnowledgeEmbedKind::Passage`].
///
/// [`KnowledgeEmbedKind::Query`]: orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedKind::Query
/// [`KnowledgeEmbedKind::Passage`]: orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedKind::Passage
pub async fn calibration_data(embedder: &dyn KnowledgeEmbedder, entries: &[EvalEntry], queries: &[EvalQuery]) -> Result<CalibrationReport> {
    let mut chunk_vectors: IndexMap<&str, Vec<Rc<[f32]>>> = IndexMap::new();
    for entry in entries {
        let header = embedding_header(EmbeddingHeaderFields { title: entry.title, author: entry.author, handle: entry.handle, kind: entry.kind });
        let passage = |span: &orq_knowledge_transfer_1::knowledge::search::text::TextSpan| {
            embedding_passage(&header, &str16::slice(entry.body, span.start as i64, span.end as i64))
        };
        let passages: Vec<String> = chunk_body(entry.body).iter().map(passage).collect();
        chunk_vectors.insert(entry.id, embedder.embed(&passages, KnowledgeEmbedKind::Passage).await?);
    }
    let texts: Vec<String> = queries.iter().map(|query| query.text.to_owned()).collect();
    let query_vectors = embedder.embed(&texts, KnowledgeEmbedKind::Query).await?;
    let (mut matched, mut unmatched, mut hardest) = (Vec::new(), Vec::new(), Vec::new());
    for (query, vector) in queries.iter().zip(&query_vectors) {
        let mut worst = -1.0_f64;
        for (id, chunks) in &chunk_vectors {
            let best = chunks.iter().map(|chunk| dot(vector, chunk)).fold(f64::NEG_INFINITY, f64::max);
            if query.expected.contains(id) {
                matched.push(best);
            } else {
                unmatched.push(best);
                worst = worst.max(best);
            }
        }
        hardest.push(worst);
    }
    let entry_vectors: Vec<Vec<f32>> = chunk_vectors.values().map(|chunks| mean_normalized(chunks)).collect();
    let (mut duplicates, mut same_topic, mut other_topic) = (Vec::new(), Vec::new(), Vec::new());
    for (i, a) in entries.iter().enumerate() {
        for (j, b) in entries.iter().enumerate().skip(i + 1) {
            let cosine = dot(&entry_vectors[i], &entry_vectors[j]);
            if a.duplicate_of == Some(b.id) || b.duplicate_of == Some(a.id) {
                duplicates.push(cosine);
            } else if a.topic == b.topic {
                same_topic.push(cosine);
            } else {
                other_topic.push(cosine);
            }
        }
    }
    Ok(CalibrationReport {
        matched: spread(matched),
        unmatched: spread(unmatched),
        hardest_unmatched: spread(hardest),
        duplicates: spread(duplicates),
        same_topic: spread(same_topic),
        other_topic: spread(other_topic),
    })
}

/// One line per query (rank of the first expected hit, the top 3), for a test's diagnostics.
pub fn describe_report(report: &EvalReport) -> Vec<String> {
    let line = |result: &EvalQueryResult| {
        let rank = if result.reciprocal_rank > 0.0 { num::to_string(num::round(1.0 / result.reciprocal_rank)) } else { "-".to_owned() };
        let top = result.ranked.iter().take(3).map(String::as_str).collect::<Vec<_>>().join(", ");
        format!("[{}] rank {rank} recall {} \"{}\" → {top}", result.query.lang.as_str(), num::to_fixed(result.recall, 2), result.query.text)
    };
    report.results.iter().map(line).collect()
}

/// One line for a [`Spread`], for a test's diagnostics.
pub fn describe_spread(name: &str, s: &Spread) -> String {
    let f = |x: f64| num::to_fixed(x, 3);
    let (name, n) = (str16::pad_end(name, 17, " "), str16::pad_start(&s.n.to_string(), 3, " "));
    format!("{name} n={n} min {} p10 {} p50 {} p90 {} max {}", f(s.min), f(s.p10), f(s.p50), f(s.p90), f(s.max))
}
