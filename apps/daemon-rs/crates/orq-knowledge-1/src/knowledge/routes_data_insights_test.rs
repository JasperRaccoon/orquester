//! Port of apps/daemon/src/knowledge/routes-data.insights.test.ts
//!
//! The phase 2 W3 routes: GET /insights (scoped like the similarity graph), `novelty` on entry details and `cluster` on save results, over the real store, index and
//! graph with controlled embeddings (minimum 0.3, good 0.5, strong 0.7, duplicate 0.9).
use super::routes_data_similarity_test::fixture_embedder;
use super::routes_data_test::{Harness, as_agent, files, ok, refused, sorted};
use super::*;
use fastify::Inject;
use orq_api_5::api_pkg::{KnowledgeInsightsResponse, KnowledgeSimilarityGraphResponse};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheck, KnowledgePairCheckVerdict, KnowledgePairChecksPort};
use orq_knowledge_search_3::knowledge::search::search::KnowledgeLinkingConnection;
use orq_knowledge_search_3::knowledge::search::test_fakes::{edge, load_graph, node};
use rt::events::{Emitter, Subscription};
use std::cell::RefCell;

struct Seeded {
    save: KnowledgeSaveResponse,
    saas: String,
    alt: String,
    billing: String,
    comparison: String,
    unrelated: String,
}

/// Alternatives (SEO), Annual billing (SaaS, hidden from "seo-chat"), Comparison (SEO + SaaS), Unrelated (SEO); each with a claim of its own, Annual billing's
/// contradicting Comparison's. Alternatives' claim is about pricing, which both other entries of its cluster discuss.
async fn seed(h: &Harness) -> Seeded {
    let save = h
        .save(json!({
            "entries": [
                { "body": "One page per competitor.", "title": "Alternatives pages", "collections": ["SEO"] },
                { "body": "Annual plans lift cash flow.", "title": "Annual billing", "collections": ["SaaS"] },
                { "body": "Comparison tables convert.", "title": "Comparison pages", "collections": ["SEO", "SaaS"] },
                { "body": "A recipe for sourdough bread.", "title": "Unrelated", "collections": ["SEO"] }
            ],
            "newCollections": [{ "name": "SEO", "description": "Search engines" }, { "name": "SaaS", "description": "Running SaaS" }]
        }))
        .await;
    h.state.sees_only("seo-chat", &save.created_collections[0].id);
    let [alt, billing, comparison, unrelated] = [0, 1, 2, 3].map(|at| save.results[at].entry_id.clone());
    let nodes = [
        node("tactic-solo", "One page per competitor", &files(&[&alt]), json!({})),
        node("tactic-annual", "Bill annually", &files(&[&billing]), json!({})),
        node("tactic-monthly", "Bill monthly", &files(&[&comparison]), json!({})),
        node("topic-pricing", "Pricing", &files(&[&billing, &comparison]), json!({})),
    ];
    let edges = [edge("x1", "tactic-annual", "tactic-monthly", None, "contradicts"), edge("t1", "tactic-solo", "topic-pricing", None, "about")];
    load_graph(&h.graph, &nodes, &edges).await.unwrap();
    Seeded { saas: save.created_collections[1].id.clone(), save, alt, billing, comparison, unrelated }
}

async fn harness() -> Harness {
    Harness::new(Some(fixture_embedder())).await
}

fn pair_of(a: &str, b: &str) -> Vec<String> {
    sorted([a.to_owned(), b.to_owned()])
}

/// The totals as the wire has them.
fn totals(insights: &KnowledgeInsightsResponse) -> Value {
    json::to_value(&insights.totals)
}

async fn insights(h: &Harness, query: &str) -> KnowledgeInsightsResponse {
    ok(&h.get(format!("{}{query}", knowledge_routes::INSIGHTS)).await)
}

/// GET /insights: every list with totals before the limit, scoped to the caller and narrowed by collections
#[rt::test]
async fn insights_every_list_with_totals_scoped_and_narrowed() {
    let h = harness().await;
    let Seeded { saas, alt, billing, comparison, .. } = seed(&h).await;
    let contradiction = pair_of(&billing, &comparison);
    let all = insights(&h, "").await;
    // Billing and Comparison share Pricing; Alternatives shares nothing with either (two gaps). The claims about nothing their cluster discusses are not listed: only
    // Alternatives' is.
    assert_eq!(totals(&all), json!({ "contradictions": 1, "bridges": 0, "singleSource": 1, "gaps": 2 }));
    assert_eq!(all.contradictions.iter().map(|c| pair_of(&c.a.id, &c.b.id)).collect::<Vec<_>>(), [contradiction.clone()]);
    assert_eq!(json::to_value(&all.contradictions[0].source), json!("graph"));
    assert_eq!(all.single_source.iter().map(|item| item.concept.id.as_str()).collect::<Vec<_>>(), ["tactic-solo"]);
    assert!(all.single_source.iter().all(|item| item.cluster.as_ref().is_some_and(|cluster| cluster.size == 3)));
    assert_eq!(all.gaps.iter().map(|gap| gap.queued).collect::<Vec<_>>(), [false, false]);

    let one = insights(&h, "?limit=1").await;
    assert_eq!(totals(&one), totals(&all));
    assert_eq!([one.contradictions.len(), one.bridges.len(), one.single_source.len(), one.gaps.len()], [1, 0, 1, 1]);

    // A profile chat, by sessionId or as an agent principal: Annual billing and its claim are gone.
    let by_session = Inject::get(format!("{}?sessionId=seo-chat", knowledge_routes::INSIGHTS));
    for request in [by_session, as_agent(Inject::get(knowledge_routes::INSIGHTS), "seo-chat")] {
        let response = h.send(request).await;
        let scoped: KnowledgeInsightsResponse = ok(&response);
        let expected = json!({ "contradictions": 0, "bridges": 0, "singleSource": 0, "gaps": 1 });
        assert_eq!(totals(&scoped), expected, "a cluster of two backs nothing alone");
        assert_eq!(scoped.gaps.iter().map(|gap| pair_of(&gap.a.id, &gap.b.id)).collect::<Vec<_>>(), [pair_of(&alt, &comparison)]);
        assert!(!response.body().contains(&billing) && !response.body().contains("Bill annually"));
    }

    let narrowed = insights(&h, &format!("?collections={saas}")).await;
    assert_eq!(narrowed.contradictions.iter().map(|c| pair_of(&c.a.id, &c.b.id)).collect::<Vec<_>>(), [contradiction]);
    let unfiled = insights(&h, "?collections=unfiled").await;
    assert_eq!(totals(&unfiled), json!({ "contradictions": 0, "bridges": 0, "singleSource": 0, "gaps": 0 }));
    h.close().await;
}

/// GET /insights refusals: bad limits are KNOWLEDGE_INVALID; unknown or hidden collections; the plugin gate
#[rt::test]
async fn insights_refusals() {
    let h = harness().await;
    let Seeded { saas, .. } = seed(&h).await;
    let url = knowledge_routes::INSIGHTS;
    for bad in ["limit=0", "limit=51", "limit=abc", "limit=1.5"] {
        refused(&h.get(format!("{url}?{bad}")).await, 400, "KNOWLEDGE_INVALID");
    }
    insights(&h, "?limit=50").await;
    refused(&h.get(format!("{url}?collections=nope")).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    refused(&h.get(format!("{url}?collections={saas}&sessionId=seo-chat")).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    let unfiled = as_agent(Inject::get(url), "seo-chat").query("collections", "unfiled");
    refused(&h.send(unfiled).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    h.state.disabled.set(true);
    refused(&h.get(url).await, 409, "KNOWLEDGE_DISABLED");
    h.close().await;
}

#[derive(Default)]
struct Checks {
    checks: RefCell<Vec<KnowledgePairCheck>>,
    changed: Emitter<()>,
}
impl KnowledgePairChecksPort for Checks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        self.checks.borrow().clone()
    }
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck> {
        self.checks.borrow().iter().find(|check| check.a == a && check.b == b).cloned()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
}

/// GET /insights: linking's pair checks and re-link queue, connected through the search; a pair-check change recomputes
#[rt::test]
async fn insights_read_linkings_pair_checks_and_re_link_queue() {
    const NOTE: &str = "Alternatives say one page each; Comparison says one table";
    let h = harness().await;
    let Seeded { alt, comparison, .. } = seed(&h).await;
    let port = Rc::new(Checks::default());
    let pair = pair_of(&alt, &comparison);
    let queued = pair.clone();
    h.search.connect_linking(KnowledgeLinkingConnection {
        pair_checks: Some(port.clone()),
        link_gap_queued: Some(Rc::new(move |x, y| x == queued[0] && y == queued[1])),
    });
    let before = insights(&h, "").await;
    assert_eq!(before.totals.contradictions, 1);
    let queued: Vec<_> = before.gaps.iter().filter(|gap| gap.queued).map(|gap| pair_of(&gap.a.id, &gap.b.id)).collect();
    assert_eq!(queued, [pair.clone()]);

    port.checks.borrow_mut().push(KnowledgePairCheck {
        a: pair[0].clone(),
        b: pair[1].clone(),
        verdict: KnowledgePairCheckVerdict::Contradicts,
        note: Some(NOTE.to_owned()),
        checked_at: "2026-10-27T00:00:00.000Z".to_owned(),
    });
    assert_eq!(insights(&h, "").await, before, "cached until linking says the checks changed");
    port.changed.emit(&());
    let after = insights(&h, "").await;
    assert_eq!(after.totals.contradictions, 2);
    let first = &after.contradictions[0];
    let shown = json::to_value(first);
    assert_eq!((&shown["source"], &shown["pairs"], &shown["note"]), (&json!("checked"), &json!([]), &json!(NOTE)));
    assert_eq!(pair_of(&first.a.id, &first.b.id), pair);

    // The entry panel and the similarity graph read the same checks.
    let detail: Value = ok(&h.get(knowledge_routes::entry(&alt)).await);
    let similar = detail["similar"].as_array().unwrap().iter().find(|similar| similar["entry"]["id"] == comparison.as_str()).unwrap();
    assert_eq!(similar["reasons"][0]["kind"], "contradicts");
    let graph: KnowledgeSimilarityGraphResponse = ok(&h.get(knowledge_routes::SIMILARITY_GRAPH).await);
    let drawn = graph.edges.iter().find(|edge| pair_of(&edge.from, &edge.to) == pair).unwrap();
    assert_eq!(json::to_value(drawn)["contradicts"], true);

    // Disconnected (as on stop): no checks, nothing queued.
    h.search.connect_linking(KnowledgeLinkingConnection::default());
    let disconnected = insights(&h, "").await;
    assert_eq!(disconnected.totals.contradictions, 1);
    assert!(disconnected.gaps.iter().all(|gap| !gap.queued));
    h.close().await;
}

/// entry details carry novelty; a save names the cluster it joins from a graph already drawn, else one is drawn in the background
#[rt::test]
async fn entry_details_carry_novelty_and_a_save_names_its_cluster() {
    let h = harness().await;
    let Seeded { save, alt, unrelated, .. } = seed(&h).await;
    assert!(save.results.iter().all(|result| result.cluster == Some(None)), "no graph drawn yet: the save does not wait for one");
    // The save started drawing one: the next reads have it.
    h.search.similarity.idle().await;
    let graph: Value = ok(&h.get(knowledge_routes::SIMILARITY_GRAPH).await);
    let at = graph["nodes"].as_array().unwrap().iter().find(|node| node["id"] == alt.as_str()).unwrap()["cluster"].as_u64().unwrap();
    let drawn = &graph["clusters"][at as usize];
    let cluster = json!({ "label": drawn["label"], "size": drawn["size"] });
    let detail: Value = ok(&h.get(knowledge_routes::entry(&alt)).await);
    let new_concepts = json!([{ "id": "tactic-solo", "name": "One page per competitor", "type": "tactic" }]);
    assert_eq!(detail["novelty"], json!({ "newConcepts": new_concepts, "cluster": cluster }));
    let other: Value = ok(&h.get(knowledge_routes::entry(&unrelated)).await);
    assert_eq!(other["novelty"].get("cluster"), Some(&Value::Null));

    let entry = json!({ "body": "Write one alternatives page per rival.", "title": "New alternatives", "collections": ["SEO"] });
    let later = json::to_value(&h.save(json!({ "entries": [entry] })).await);
    assert_eq!(later["results"][0]["status"], "saved");
    assert_eq!(later["results"][0]["cluster"], cluster);
    h.close().await;
}

/// without an embedding model: no novelty, save cluster null, insights from the concept graph only
#[rt::test]
async fn insights_without_an_embedding_model() {
    let h = Harness::new(None).await;
    let Seeded { alt, billing, comparison, .. } = seed(&h).await;
    let detail: KnowledgeEntryDetail = ok(&h.get(knowledge_routes::entry(&alt)).await);
    assert!(detail.novelty.is_none());
    let save = h.save(json!({ "entries": [{ "body": "Something new.", "collections": ["SEO"] }] })).await;
    assert_eq!(save.results[0].cluster, Some(None));
    let insights = insights(&h, "").await;
    assert_eq!(totals(&insights), json!({ "contradictions": 1, "bridges": 0, "singleSource": 0, "gaps": 0 }));
    let found = &insights.contradictions[0];
    assert_eq!(pair_of(&found.a.id, &found.b.id), pair_of(&billing, &comparison));
    assert_eq!(found.similarity, None);
    h.close().await;
}
