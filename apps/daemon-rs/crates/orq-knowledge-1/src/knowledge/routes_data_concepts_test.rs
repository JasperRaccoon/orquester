//! Port of apps/daemon/src/knowledge/routes-data.concepts.test.ts
//!
//! The concept merge routes: GET list scoped to what the caller sees, DELETE undoes (KNOWLEDGE_NOT_FOUND for unknown or hidden ones)
//! and publishes `knowledge.changed {graph: true}`; concept details carry `mergedFrom` and `similarConcepts`.
use super::routes_data_test::{Harness, files, ok, refused, sorted};
use super::*;
use orq_api_5::api_pkg::KnowledgeConceptMerge;
use orq_config_3::config_pkg::{knowledge_concept_merges_path, knowledge_index_dir};
use orq_knowledge_search_1::knowledge::search::concept_merges::{ConceptMergeThresholds, KnowledgeConceptMergesOptions};
use orq_knowledge_search_3::knowledge::search::test_fakes::{FakeEmbedder, FakeEmbedderOptions, load_graph, node, silent_logger};
use rt::date::Date;
use rt::fs::read_file_to_string;
use rt::path::join;

struct Merged {
    h: Harness,
    merges: Rc<KnowledgeConceptMerges>,
}
impl Merged {
    async fn close(self) {
        self.h.app.close().await.unwrap();
        self.merges.stop().await;
        self.h.close().await;
    }
}

async fn harness() -> Merged {
    let embedder = FakeEmbedder::new(FakeEmbedderOptions { dimensions: Some(64), groups: Some(Vec::new()), ..FakeEmbedderOptions::default() });
    let mut made = None;
    let h = Harness::with_merges(Some(embedder), |graph, source, appdir| {
        let merges = KnowledgeConceptMerges::new(KnowledgeConceptMergesOptions {
            graph: graph.clone(),
            embedders: source.clone(),
            path: knowledge_concept_merges_path(appdir, None),
            vectors_dir: join(&[&knowledge_index_dir(appdir, None), "concepts"]),
            logger: Some(silent_logger()),
            now: None,
            thresholds: Some(Rc::new(|_| Some(ConceptMergeThresholds { merge: 0.85, similar: 0.3, contained: None }))),
            pause: Some(Rc::new(|| Box::pin(async {}))),
        });
        made = Some(merges.clone());
        Some(merges)
    })
    .await;
    let merges = made.unwrap();
    let save = h
        .save(json!({
            "entries": [
                { "body": "Warm up the account for a week.", "title": "Warm-up", "collections": ["SEO"] },
                { "body": "Warm up TikTok accounts before posting.", "title": "TikTok", "collections": ["SaaS"] }
            ],
            "newCollections": [{ "name": "SEO", "description": "Search engines" }, { "name": "SaaS", "description": "Running SaaS" }]
        }))
        .await;
    let (a, b) = (save.results[0].entry_id.as_str(), save.results[1].entry_id.as_str());
    h.state.sees_only("seo-chat", &save.created_collections[0].id);
    merges.start().await;
    let nodes = [
        node("tactic-warm-up", "Warm up TikTok account", &files(&[a, b]), json!({})),
        node("tactic-warm-up-the", "Warm up the TikTok account", &files(&[b]), json!({})),
        node("tactic-pages", "Alternatives pages", &files(&[a]), json!({})),
        node("tactic-pages-the", "The alternatives pages", &files(&[a]), json!({})),
        node("tactic-account", "Warm up account on TikTok daily", &files(&[a]), json!({})),
    ];
    load_graph(&h.graph, &nodes, &[]).await.unwrap();
    merges.idle().await;
    h.state.events.borrow_mut().clear();
    Merged { h, merges }
}

async fn merges_of(h: &Harness, query: &str) -> Vec<KnowledgeConceptMerge> {
    let response: KnowledgeConceptMergesResponse = ok(&h.get(format!("{}{query}", knowledge_routes::CONCEPT_MERGES)).await);
    response.merges
}

fn kept(merges: &[KnowledgeConceptMerge]) -> Vec<&str> {
    merges.iter().map(|merge| merge.into.id.as_str()).collect()
}

/// GET lists the merges in effect, scoped to the concepts the caller can see
#[rt::test]
async fn get_lists_the_merges_in_effect() {
    let world = harness().await;
    let all = merges_of(&world.h, "").await;
    let folded = |merge: &KnowledgeConceptMerge| merge.merged.iter().map(|concept| concept.id.clone()).collect::<Vec<_>>();
    let expected = [
        ("tactic-pages".to_owned(), vec!["tactic-pages-the".to_owned()]),
        ("tactic-warm-up".to_owned(), vec!["tactic-warm-up-the".to_owned()]),
    ];
    assert_eq!(sorted(all.iter().map(|merge| (merge.into.id.clone(), folded(merge)))), expected);
    let merge = &all[0];
    assert!(re!(r"^cm_[0-9a-f]{12}$").test(&merge.id));
    assert!((0.85..=1.0).contains(&merge.similarity));
    assert!(Date::parse(&merge.created_at).to_iso_string().is_ok());
    let into = json::to_value(&merge.into);
    assert_eq!(sorted(into.as_object().unwrap().keys().map(String::as_str)), ["id", "name", "type"]);
    // The SEO chat sees entry a only: the warm-up merge folded a concept only b backs.
    assert_eq!(kept(&merges_of(&world.h, "?sessionId=seo-chat").await), ["tactic-pages"]);
    world.close().await;
}

/// DELETE undoes a merge, publishes knowledge.changed {graph: true}, and the pair is never merged again
#[rt::test]
async fn delete_undoes_a_merge() {
    let world = harness().await;
    let h = &world.h;
    let merges = merges_of(h, "").await;
    let warm_up = merges.iter().find(|merge| merge.into.id == "tactic-warm-up").unwrap().id.as_str();
    // Unknown, or hidden from the caller: like an unknown one.
    refused(&h.delete(knowledge_routes::concept_merge("cm_000000000000")).await, 404, "KNOWLEDGE_NOT_FOUND");
    let hidden = h.delete(format!("{}?sessionId=seo-chat", knowledge_routes::concept_merge(warm_up))).await;
    refused(&hidden, 404, "KNOWLEDGE_NOT_FOUND");
    assert!(h.state.events.borrow().is_empty());

    let before = h.graph.revision();
    let undone = h.delete(knowledge_routes::concept_merge(warm_up)).await;
    assert_eq!(undone.status_code, 204, "{}", undone.body());
    assert!(h.graph.revision() > before);
    assert_eq!(*h.state.events.borrow(), [("knowledge".to_owned(), "knowledge.changed".to_owned(), json!({ "graph": true }))]);
    assert_eq!(kept(&merges_of(h, "").await), ["tactic-pages"]);
    let file = json::parse(&read_file_to_string(&knowledge_concept_merges_path(h.appdir.path(), None)).await.unwrap()).unwrap();
    let rejected: Vec<_> = file["rejected"].as_array().unwrap().iter().map(|merge| &merge["id"]).collect();
    assert_eq!(rejected, [warm_up]);
    // A second undo of the same merge: gone.
    assert_eq!(h.delete(knowledge_routes::concept_merge(warm_up)).await.status_code, 404);
    world.close().await;
}

async fn concept(h: &Harness, id: &str, query: &str) -> Value {
    let mut item: Value = ok(&h.get(format!("{}{query}", knowledge_routes::item(id))).await);
    assert_eq!(item["kind"], "concept");
    item["concept"].take()
}

/// a concept detail lists what was merged into it and similar concepts
#[rt::test]
async fn a_concept_detail_lists_what_was_merged_into_it() {
    let world = harness().await;
    let h = &world.h;
    let item = concept(h, "tactic-warm-up", "").await;
    let folded = json!("Warm up the TikTok account");
    assert_eq!(item["mergedFrom"], json!([{ "id": "tactic-warm-up-the", "name": folded, "type": "tactic" }]));
    assert!(item["concept"]["aliases"].as_array().unwrap().contains(&folded));
    let similar = item["similarConcepts"].as_array().unwrap();
    assert!((1..=5).contains(&similar.len()));
    assert_eq!(similar[0]["concept"]["id"], "tactic-account");
    assert!(similar.iter().all(|s| s["concept"]["id"] != "tactic-warm-up-the" && s["concept"]["id"] != "tactic-warm-up"));
    assert!(similar.is_sorted_by(|a, b| a["similarity"].as_f64() >= b["similarity"].as_f64()));
    // The folded id answers the kept concept; a scoped caller sees no folded concept it cannot back.
    assert_eq!(concept(h, "tactic-warm-up-the", "").await["concept"]["id"], "tactic-warm-up");
    let scoped = concept(h, "tactic-warm-up", "?sessionId=seo-chat").await;
    assert_eq!(scoped["mergedFrom"], json!([]));
    assert!(!scoped["concept"]["aliases"].as_array().unwrap().contains(&folded));
    world.close().await;
}

/// without concept merges wired the list is empty and DELETE answers KNOWLEDGE_NOT_FOUND
#[rt::test]
async fn without_concept_merges_wired_the_list_is_empty() {
    let h = Harness::new(None).await;
    assert_eq!(ok::<Value>(&h.get(knowledge_routes::CONCEPT_MERGES).await), json!({ "merges": [] }));
    assert_eq!(h.delete(knowledge_routes::concept_merge("cm_x")).await.status_code, 404);
    h.close().await;
}
