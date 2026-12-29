//! Port of apps/daemon/src/knowledge/routes-data.similarity.test.ts
//!
//! The retrieval routes: POST /facets, GET /similarity-graph, `similar` and `possibleDuplicates` on entry details, and `similar` on save results.
//! Controlled embeddings exercise the real index and the routes' save/index synchronization.
use super::routes_data_test::{Harness, as_agent, ok, refused, sorted};
use super::*;
use async_trait::async_trait;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{KnowledgeFacetCount, KnowledgeSaveResult, KnowledgeSimilarEntry, KnowledgeSimilarityGraphResponse};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorThresholds;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{around, axis};
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder};

const DIMS: usize = 16;

/// The vector of every entry the tests save, by the title its passages start with (the longest first).
fn vector_of(text: &str) -> Vec<f32> {
    let vectors = [
        ("New alternatives twin", around(DIMS, 0, 5, 0.995)),
        ("Alternatives pages", axis(DIMS, 0)),
        ("Comparison pages", around(DIMS, 0, 2, 0.92)),
        ("New alternatives", around(DIMS, 0, 4, 0.99)),
        ("Annual billing", around(DIMS, 0, 1, 0.95)),
        ("Unrelated", axis(DIMS, 3)),
    ];
    let vector = vectors.into_iter().find(|(title, _)| text.starts_with(title));
    vector.unwrap_or_else(|| panic!("Unexpected fixture passage: {text}")).1
}

struct FixtureEmbedder;
#[async_trait(?Send)]
impl KnowledgeEmbedder for FixtureEmbedder {
    fn model_id(&self) -> &str {
        "retrieval-route-fixture"
    }
    fn dimensions(&self) -> usize {
        DIMS
    }
    fn thresholds(&self) -> KnowledgeVectorThresholds {
        KnowledgeVectorThresholds { minimum: 0.3, good: 0.5, strong: 0.7, duplicate: 0.9 }
    }
    async fn embed(&self, texts: &[String], _kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
        Ok(texts.iter().map(|text| vector_of(text).into()).collect())
    }
}
pub(super) fn fixture_embedder() -> Rc<dyn KnowledgeEmbedder> {
    Rc::new(FixtureEmbedder)
}

struct Seeded {
    seo: String,
    saas: String,
    alt: String,
    billing: String,
    comparison: String,
    unrelated: String,
}

/// Alternatives (SEO), Annual billing (SaaS, hidden from "seo-chat"), Comparison (SEO + SaaS), Unrelated (SEO).
async fn seed(h: &Harness) -> Seeded {
    let save = h
        .save(json!({
            "entries": [
                {
                    "body": "One page per competitor, [competitor] vs [you].",
                    "title": "Alternatives pages",
                    "kind": "thread",
                    "handle": "hridoy",
                    "author": "Hridoy",
                    "postedAt": "2025-02-01",
                    "collections": ["SEO"]
                },
                {
                    "body": "Annual plans lift cash flow; Stripe handles proration.",
                    "title": "Annual billing",
                    "kind": "article",
                    "author": "Jane",
                    "collections": ["SaaS"]
                },
                {
                    "body": "Comparison tables convert visitors who are already deciding.",
                    "title": "Comparison pages",
                    "kind": "Thread",
                    "handle": "hridoy",
                    "collections": ["SEO", "SaaS"]
                },
                { "body": "A recipe for sourdough bread with a long cold proof.", "title": "Unrelated", "kind": "note", "collections": ["SEO"] }
            ],
            "newCollections": [{ "name": "SEO", "description": "Search engines" }, { "name": "SaaS", "description": "Running SaaS" }]
        }))
        .await;
    let [seo, saas] = [0, 1].map(|at| save.created_collections[at].id.clone());
    h.state.sees_only("seo-chat", &seo);
    let [alt, billing, comparison, unrelated] = [0, 1, 2, 3].map(|at| save.results[at].entry_id.clone());
    Seeded { seo, saas, alt, billing, comparison, unrelated }
}

fn count_of(facets: &[KnowledgeFacetCount], value: &str) -> Option<i64> {
    facets.iter().find(|facet| facet.value == value).map(|facet| facet.count)
}

/// POST /facets counts what the caller sees, narrowed by collections and filters
#[rt::test]
async fn facets_count_what_the_caller_sees() {
    let h = Harness::new(None).await;
    let Seeded { seo, saas, .. } = seed(&h).await;
    let facets = async |payload: Value| ok::<KnowledgeFacetsResponse>(&h.post(knowledge_routes::FACETS, payload).await);
    let all = facets(json!({})).await;
    assert_eq!(all.total, 4);
    assert_eq!(count_of(&all.facets.kinds, "thread"), Some(2));
    assert_eq!(count_of(&all.facets.authors, "hridoy"), Some(2));
    assert_eq!(count_of(&all.facets.collections, &seo), Some(3));
    assert_eq!(count_of(&all.facets.collections, &saas), Some(2));

    // A profile chat, by sessionId or as an agent principal: SaaS-only entries and labels are gone.
    let post = |payload: Value| Inject::post(knowledge_routes::FACETS).json(&payload);
    for request in [post(json!({ "sessionId": "seo-chat" })), as_agent(post(json!({})), "seo-chat")] {
        let scoped: KnowledgeFacetsResponse = ok(&h.send(request).await);
        assert_eq!(scoped.total, 3);
        assert_eq!(json::to_value(&scoped.facets.collections), json!([{ "value": seo, "label": "SEO", "count": 3 }]));
        assert_eq!(count_of(&scoped.facets.authors, "Jane"), None);
    }

    assert_eq!(facets(json!({ "filters": { "kinds": ["Article"] } })).await.total, 1);
    assert_eq!(facets(json!({ "filters": { "authors": ["@Hridoy"], "postedAfter": "2025-01-01" } })).await.total, 1);
    assert_eq!(facets(json!({ "collections": ["SaaS"], "filters": null })).await.total, 2);
    assert_eq!(facets(json!({ "collections": ["unfiled"] })).await.total, 0);
    h.close().await;
}

/// POST /facets refusals: bad shapes and filters are KNOWLEDGE_INVALID; hidden collections are unknown; the plugin gate
#[rt::test]
async fn facets_refusals() {
    let h = Harness::new(None).await;
    seed(&h).await;
    let post = async |payload: Value| h.post(knowledge_routes::FACETS, payload).await;
    refused(&post(json!({ "filters": { "kinds": "thread" } })).await, 400, "KNOWLEDGE_INVALID");
    refused(&post(json!({ "collections": "SEO" })).await, 400, "KNOWLEDGE_INVALID");
    refused(&post(json!({ "filters": { "years": ["20x6"] } })).await, 400, "KNOWLEDGE_INVALID");
    refused(&post(json!({ "filters": { "postedAfter": "yesterday" } })).await, 400, "KNOWLEDGE_INVALID");
    let kinds: Vec<String> = (0..=KNOWLEDGE_FILTER_MAX_VALUES).map(|i| format!("k{i}")).collect();
    refused(&post(json!({ "filters": { "kinds": kinds } })).await, 400, "KNOWLEDGE_INVALID");
    refused(&post(json!({ "collections": ["Marketing"] })).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    let saas = as_agent(Inject::post(knowledge_routes::FACETS).json(&json!({ "collections": ["SaaS"] })), "seo-chat");
    let hidden = refused(&h.send(saas).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    assert!(!re!(r"Collections:.*SaaS").test(&hidden), "the refusal lists only visible collections");
    refused(&post(json!({ "collections": ["unfiled"], "sessionId": "seo-chat" })).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    h.state.disabled.set(true);
    refused(&post(json!({})).await, 409, "KNOWLEDGE_DISABLED");
    h.close().await;
}

fn similar_ids(similar: &Option<Vec<KnowledgeSimilarEntry>>) -> Vec<&str> {
    similar.as_ref().unwrap().iter().map(|similar| similar.entry.id.as_str()).collect()
}

/// entry details carry similar entries and possible duplicates (near-copies only), scoped to the caller
#[rt::test]
async fn entry_details_carry_similar_entries_and_possible_duplicates() {
    let h = Harness::new(Some(fixture_embedder())).await;
    let Seeded { alt, billing, comparison, .. } = seed(&h).await;
    let detail: KnowledgeEntryDetail = ok(&h.get(knowledge_routes::entry(&alt)).await);
    // (Neither the unrelated entry nor the entry itself.)
    assert_eq!(similar_ids(&detail.similar), [billing.as_str(), comparison.as_str()]);
    assert!(similar_ids(&detail.possible_duplicates).is_empty(), "close in meaning (0.95, 0.92), other texts: not duplicates");

    // A repost of it, lightly edited, in SEO; another in SaaS (hidden from the SEO chat).
    let reposts = h
        .save(json!({
            "entries": [
                { "body": "One page per competitor, [competitor] vs [you]. Reposted.", "title": "New alternatives", "collections": ["SEO"] },
                { "body": "Write one page per competitor, [competitor] vs [you].", "title": "New alternatives twin", "collections": ["SaaS"] }
            ]
        }))
        .await;
    let (repost, twin) = (reposts.results[0].entry_id.as_str(), reposts.results[1].entry_id.as_str());
    let after: KnowledgeEntryDetail = ok(&h.get(knowledge_routes::entry(&alt)).await);
    assert_eq!(similar_ids(&after.possible_duplicates), [twin, repost]);

    let mut scoped: Value = ok(&h.send(as_agent(Inject::get(knowledge_routes::item(&alt)), "seo-chat")).await);
    assert_eq!(scoped["kind"], "entry");
    let scoped: KnowledgeEntryDetail = json::from_value(scoped["entry"].take()).unwrap();
    assert_eq!(similar_ids(&scoped.similar), [repost, comparison.as_str()]);
    assert_eq!(similar_ids(&scoped.possible_duplicates), [repost]);
    assert!(!json::stringify(&scoped.similar).contains("Annual billing"));
    h.close().await;
}

/// save: each saved entry lists visible near-duplicates outside the same save; duplicates of the request carry none
#[rt::test]
async fn each_saved_entry_lists_visible_near_duplicates() {
    let h = Harness::new(Some(fixture_embedder())).await;
    let Seeded { alt, .. } = seed(&h).await;
    let batch = json!({
        "entries": [
            { "body": "One page per competitor, [competitor] vs [you], honestly written.", "title": "New alternatives", "collections": ["SEO"] },
            { "body": "One page per competitor, [competitor] vs [you], honestly written, always.", "title": "New alternatives twin", "collections": ["SEO"] },
            { "body": "One page per competitor, [competitor] vs [you].", "collections": ["SEO"] }
        ]
    });
    let as_profile: KnowledgeSaveResponse = ok(&h.send(as_agent(Inject::post(knowledge_routes::SAVE).json(&batch), "seo-chat")).await);
    let [first, second, dup] = &as_profile.results[..] else { panic!("three results") };
    let ids = |result: &KnowledgeSaveResult| result.similar.as_ref().unwrap().iter().map(|similar| similar.entry_id.clone()).collect::<Vec<_>>();
    // Close in meaning to Alternatives and Comparison pages, a near-copy of Alternatives only.
    assert_eq!(ids(first), [alt.clone()], "the twin is in the same save; Comparison pages is another text");
    let near = &first.similar.as_ref().unwrap()[0];
    assert_eq!(near.title, "Alternatives pages");
    assert!(near.citation.contains(&format!("orquester-knowledge:entry/{alt}")));
    assert_eq!(ids(second), [alt]);
    assert_eq!(dup.status, KnowledgeSaveStatus::Duplicate);
    assert!(dup.similar.is_none());
    h.close().await;
}

/// without an embedding model: no meaning or duplicates (concepts and author still apply); save similar is []
#[rt::test]
async fn similarity_without_an_embedding_model() {
    let h = Harness::new(None).await;
    let Seeded { alt, comparison, .. } = seed(&h).await;
    let detail: Value = ok(&h.get(knowledge_routes::entry(&alt)).await);
    let similar = detail["similar"].as_array().unwrap();
    assert_eq!(similar.len(), 1);
    assert_eq!((&similar[0]["entry"]["id"], similar[0].get("similarity")), (&json!(comparison), Some(&Value::Null)));
    assert_eq!(similar[0]["reasons"], json!([{ "kind": "author", "value": "hridoy" }]));
    assert_eq!(detail["possibleDuplicates"], json!([]));
    let save = json::to_value(&h.save(json!({ "entries": [{ "body": "Something new entirely.", "collections": ["SEO"] }] })).await);
    assert_eq!(save["results"][0]["similar"], json!([]));
    let graph: Value = ok(&h.get(knowledge_routes::SIMILARITY_GRAPH).await);
    let empty = json!({ "nodes": [], "edges": [], "clusters": [], "truncated": false, "totals": { "entries": 5, "embedded": 0 } });
    assert_eq!(graph, empty);
    h.close().await;
}

/// GET /similarity-graph: visible nodes only, narrowing, and query validation
#[rt::test]
async fn the_similarity_graph_shows_visible_nodes_only() {
    let h = Harness::new(Some(fixture_embedder())).await;
    let Seeded { seo, saas, alt, billing, comparison, unrelated } = seed(&h).await;
    let url = knowledge_routes::SIMILARITY_GRAPH;
    let graph = |response: &InjectResponse| ok::<KnowledgeSimilarityGraphResponse>(response);
    let ids = |graph: &KnowledgeSimilarityGraphResponse| sorted(graph.nodes.iter().map(|node| node.id.clone()));
    let all = graph(&h.get(format!("{url}?k=2")).await);
    assert_eq!(ids(&all), sorted([alt.clone(), billing.clone(), comparison.clone(), unrelated.clone()]));
    assert_eq!(json::to_value(&all.totals), json!({ "entries": 4, "embedded": 4 }));
    assert!(all.edges.iter().any(|edge| edge.from == billing || edge.to == billing));

    for request in [Inject::get(format!("{url}?sessionId=seo-chat")), as_agent(Inject::get(url), "seo-chat")] {
        let scoped = graph(&h.send(request).await);
        assert_eq!(ids(&scoped), sorted([alt.clone(), comparison.clone(), unrelated.clone()]));
        assert!(scoped.edges.iter().all(|edge| edge.from != billing && edge.to != billing));
        let compared = scoped.nodes.iter().find(|node| node.id == comparison).unwrap();
        assert_eq!(compared.collections, [seo.clone()], "hidden collections are not named");
    }

    let narrowed = graph(&h.get(format!("{url}?collections={saas}&limit=1")).await);
    assert_eq!((narrowed.nodes.len(), narrowed.truncated), (1, true));
    assert_eq!(json::to_value(&narrowed.totals), json!({ "entries": 2, "embedded": 2 }));
    assert!(graph(&h.get(format!("{url}?collections=unfiled")).await).nodes.is_empty());

    for bad in ["k=0", "k=9", "k=abc", "limit=0", "limit=2001", "limit=1.5"] {
        refused(&h.get(format!("{url}?{bad}")).await, 400, "KNOWLEDGE_INVALID");
    }
    refused(&h.get(format!("{url}?collections=nope")).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    refused(&h.get(format!("{url}?collections={saas}&sessionId=seo-chat")).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    h.state.disabled.set(true);
    refused(&h.get(url).await, 409, "KNOWLEDGE_DISABLED");
    h.close().await;
}
