//! Port of apps/daemon/src/knowledge/service.concepts.test.ts
//!
//! `KnowledgeService` wiring of concept merges (phase 2 spec, "Concept merges"): the overlay file is applied before linking loads the graph, the status counts the
//! merges in effect, and undoing one through the routes announces the graph change once. Linking gets the LLM quality sources.
use super::service_test::{Harness, Module, ok};
use super::*;
use orq_api_5::api_pkg::{KnowledgeConceptMergesResponse, KnowledgeSaveRequest, knowledge_routes};
use orq_config_3::config_pkg::knowledge_graph_plugin_dir;
use orq_knowledge_search_3::knowledge::search::test_fakes::{load_graph, node};
use rt::fs::{read_file_to_string, write_file};
use rt::json::Value;
use rt::testing::temp_dir;

/// Linking whose start saves two entries and loads a graph over them, as a run's graph load would.
fn graph_linking() -> Rc<Module> {
    Module::starting(Rc::new(|ports| {
        Box::pin(async move {
            let request: KnowledgeSaveRequest = json::from_value(json!({
                "entries": [
                    { "body": "Warm up the account for a week.", "collections": ["SEO"] },
                    { "body": "Warm up TikTok accounts first.", "collections": ["SEO"] },
                ],
                "newCollections": [{ "name": "SEO", "description": "Search engines" }],
            }))?;
            let results = ports.store.save(request).await?.results;
            let concept = |id, name, entry: usize| node(id, name, &[format!("{}.md", results[entry].entry_id)], json!({}));
            let nodes = [concept("tactic-warm-up", "Warm up TikTok account", 0), concept("tactic-warm-up-the", "Warm up the TikTok account", 1)];
            load_graph(&ports.graph, &nodes, &[]).await
        })
    }))
}

/// The started service over an appdir whose merges file merges the graph's two concepts.
async fn harness() -> (Harness, Rc<Module>) {
    let dir = temp_dir("kg-service-concepts-");
    mkdir(&knowledge_graph_plugin_dir(dir.path()), MkdirOptions::RECURSIVE).await.unwrap();
    let merges = json!({
        "version": 1,
        "merges": [{
            "id": "cm_warmup",
            "type": "tactic",
            "into": "tactic-warm-up",
            "merged": ["tactic-warm-up-the"],
            "similarity": 0.95,
            "createdAt": "2026-10-27T10:00:00.000Z",
        }],
        "rejected": [],
    });
    write_file(&knowledge_concept_merges_path(dir.path(), None), json::stringify(&merges)).await.unwrap();
    let linking = graph_linking();
    let h = Harness::on(dir, true, KnowledgeRoutesMode::Local, |over| over.linking = Some(linking.factory()));
    h.start().await;
    (h, linking)
}

/// the merges file applies to the graph linking loads; the status counts the merges in effect
#[rt::test]
async fn the_merges_file_applies_to_the_graph_linking_loads() {
    let (h, _) = harness().await;
    let status = h.knowledge.status(None);
    assert_eq!((status.concept_merges, status.concepts), (Some(1), 1));
    assert_eq!(h.status().await.concept_merges, Some(1));
    h.close().await;
}

/// undoing a merge through the routes announces the graph change once and the status follows
#[rt::test]
async fn undoing_a_merge_announces_the_graph_change_once() {
    let (h, _) = harness().await;
    let list: KnowledgeConceptMergesResponse = ok(&h.get(knowledge_routes::CONCEPT_MERGES).await);
    assert_eq!(list.merges.iter().map(|merge| merge.id.as_str()).collect::<Vec<_>>(), ["cm_warmup"]);
    let before = h.graph_changes();
    let response = h.delete(knowledge_routes::concept_merge("cm_warmup")).await;
    assert_eq!(response.status_code, 204, "{}", response.body());
    h.knowledge.settled().await;
    assert_eq!(h.graph_changes() - before, 1);
    let status = h.knowledge.status(None);
    assert_eq!((status.concept_merges, status.concepts), (Some(0), 2));
    h.close().await;
}

/// an undo publishes the status (the merges count) and exactly one graph change; linking's next status adds none
#[rt::test]
async fn an_undo_publishes_the_status_and_exactly_one_graph_change() {
    let (h, _) = harness().await;
    let (before, statuses_before) = (h.graph_changes(), h.statuses().len());
    assert_eq!(h.delete(knowledge_routes::concept_merge("cm_warmup")).await.status_code, 204);
    h.knowledge.settled().await;
    // The status goes out on a microtask after the route's change.
    rt::promise::tick().await;
    let statuses = h.statuses().split_off(statuses_before);
    let last = statuses.last().expect("a status after the undo");
    assert_eq!(last.concept_merges, Some(0), "it counts the merge gone");
    assert_eq!(h.graph_changes() - before, 1);
    // A linking status change later (a run's progress): the graph the undo announced is not announced again.
    h.emit_linking_status();
    h.emit_linking_status();
    h.knowledge.settled().await;
    assert_eq!(h.graph_changes() - before, 1);
    h.close().await;
}

/// linking is handed the LLM quality sources; a cluster name recorded through one is persisted and redraws the graph
#[rt::test]
async fn linking_is_handed_the_llm_quality_sources() {
    let (h, linking) = harness().await;
    let sources = linking.ports.borrow()[0].round_tasks.clone();
    assert_eq!(sources.iter().map(|source| source.step()).collect::<Vec<_>>(), ["concept-check", "cluster-name", "concept-summary", "family-summary"]);
    let source = |step: &str| sources.iter().find(|source| source.step() == step).unwrap().clone();
    let record = async |step: &str, payload: Value, answer: Value| source(step).record(&payload, &json::stringify(&answer)).await.unwrap();
    let written = async |path: String| json::parse(&read_file_to_string(&path).await.unwrap()).unwrap();

    let before = h.graph_changes();
    let payload = json!({ "key": "k", "members": ["ke_a", "ke_b", "ke_c"], "forbidden": [] });
    record("cluster-name", payload, json!({ "label": "Account warm-up" })).await;
    assert_eq!(h.graph_changes() - before, 1);
    let labels = written(knowledge_cluster_labels_path(&h.appdir, None)).await["labels"].clone();
    assert_eq!(labels.as_array().unwrap().iter().map(|label| &label["label"]).collect::<Vec<_>>(), ["Account warm-up"]);
    // A concept summary recorded through its source is persisted and announced (concept details change).
    let before = h.graph_changes();
    let payload = json!({ "conceptId": "tactic-x", "hash": "h", "members": [{ "id": "ke_a", "contentHash": "c" }], "inputs": ["ke_a"], "names": ["X"] });
    let answer = json!({ "text": "A thing.", "positions": [{ "entryId": "ke_a", "claim": "It works." }] });
    record("concept-summary", payload, answer).await;
    assert_eq!(h.graph_changes() - before, 1);
    let summaries = written(knowledge_concept_summaries_path(&h.appdir, None)).await["summaries"].clone();
    let summaries: Vec<_> = summaries.as_array().unwrap().iter().map(|summary| (summary["conceptId"].clone(), summary["text"].clone())).collect();
    assert_eq!(summaries, [(json!("tactic-x"), json!("A thing."))]);
    h.close().await;
}
