//! Port of apps/daemon/src/knowledge/search/eval/eval.test.ts
//!
//! The retrieval evaluation. The real-model tests run only with the pinned model's files: ORQUESTER_KG_MODEL_DIR is a
//! transformers.js `localModelPath` holding Xenova/multilingual-e5-small (as for embedder_model_test.rs; an installed runtime's
//! `versions/<mykg>/models` is one). They also print the calibration data the thresholds in install/pins.rs come from.
use super::super::test_fakes::{FakeEmbedder, FakeEmbedderOptions};
use super::super::test_kit::{model_dir, pinned, strings};
use super::corpus::{EVAL_ENTRIES, EVAL_QUERIES, EvalLang, EvalQuery};
use super::harness::{calibration_data, describe_report, describe_spread, evaluate, open_eval_search};
use indexmap::IndexSet;
use orq_api_5::api_pkg::KnowledgeSearchRequest;
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL;
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityGraphOptions;

/// recall@k and MRR count every expected entry in the top k and the first one's rank
#[rt::test]
async fn recall_and_mrr() {
    let query = |text, expected| EvalQuery { text, lang: EvalLang::En, expected };
    let queries = [query("a", &["x", "y"]), query("b", &["z"]), query("c", &["w"])];
    let ranked = |query: &'static str| -> rt::LocalBoxFuture<'_, rt::Result<Vec<String>>> {
        let ranking: &[&str] = match query {
            "a" => &["q", "y", "r", "s", "t", "x"],
            "b" => &["z"],
            _ => &["q", "r"],
        };
        Box::pin(async move { Ok(strings(ranking)) })
    };
    let report = evaluate(&ranked, &queries, Some(5)).await.unwrap();
    let scores: Vec<(f64, f64)> = report.results.iter().map(|result| (result.recall, result.reciprocal_rank)).collect();
    assert_eq!(scores, [(0.5, 0.5), (1.0, 1.0), (0.0, 0.0)]);
    assert_eq!((report.recall_at_k, report.mrr, report.k), (0.5, 0.5, 5));
    assert_eq!(evaluate(&|_| Box::pin(async { Ok(Vec::new()) }), &[], Some(5)).await.unwrap().recall_at_k, 0.0);
}

/// the evaluation harness retrieves known English and Spanish answers from the indexed corpus
#[rt::test]
async fn the_harness_retrieves_known_answers() {
    let embedder = FakeEmbedder::new(FakeEmbedderOptions { dimensions: Some(64), ..Default::default() });
    let eval_search = open_eval_search(EVAL_ENTRIES, Some(embedder)).await.unwrap();
    for (query, expected) in
        [("which app store screenshots convert best", "ke_app_aso_screenshots"), ("cuántos días debe durar la prueba gratis", "ke_paywall_trial")]
    {
        let ranked = eval_search.rank(query, None).await.unwrap();
        assert!(ranked.iter().take(5).any(|id| id == expected), "{query}: {ranked:?}");
    }
    eval_search.close().await.unwrap();
}

/// the pinned model: recall@5 ≥ 0.8 on the evaluation set, and thresholds that fit its calibration
#[rt::test]
#[ignore = "needs ORQUESTER_KG_MODEL_DIR"]
async fn the_pinned_models_recall_and_thresholds() {
    let dir = model_dir();
    let embedder = pinned(dir);
    let eval_search = open_eval_search(EVAL_ENTRIES, Some(embedder.clone())).await.unwrap();
    let report = evaluate(&|query| Box::pin(eval_search.rank(query, None)), EVAL_QUERIES, Some(5)).await.unwrap();
    for line in describe_report(&report) {
        eprintln!("{line}");
    }
    eprintln!("{}: recall@5 {:.3}, MRR {:.3}", EMBEDDING_MODEL.id, report.recall_at_k, report.mrr);
    assert!(report.recall_at_k >= 0.8, "recall@5 {:.3}", report.recall_at_k);

    let calibration = calibration_data(&*embedder, EVAL_ENTRIES, EVAL_QUERIES).await.unwrap();
    for (name, spread) in [
        ("matched", &calibration.matched),
        ("unmatched", &calibration.unmatched),
        ("hardestUnmatched", &calibration.hardest_unmatched),
        ("duplicates", &calibration.duplicates),
        ("sameTopic", &calibration.same_topic),
        ("otherTopic", &calibration.other_topic),
    ] {
        eprintln!("{}", describe_spread(name, spread));
    }
    let thresholds = EMBEDDING_MODEL.thresholds;
    eprintln!("thresholds: {thresholds:?}");
    // Every answer clears `minimum`; most of them `good`; few non-answers reach `good`, `strong` is above nearly every non-answer; `duplicate` sits
    // between related entries and near-copies.
    assert!(calibration.matched.min >= thresholds.minimum, "an answer falls under minimum");
    assert!(calibration.matched.p50 >= thresholds.good, "most answers are at least good");
    assert!(calibration.unmatched.p90 < thresholds.good, "too many non-answers are good");
    assert!(calibration.unmatched.max < thresholds.strong + 0.02, "a non-answer is far into strong");
    assert!(calibration.duplicates.min >= thresholds.duplicate, "a near-copy is not a duplicate");
    assert!(calibration.same_topic.max.max(calibration.other_topic.max) < thresholds.duplicate, "related entries count as duplicates");

    // "Less like this" on this model's narrow cone (any two entries score 0.73–0.99): it reorders a search by example, never empties it, and moves the
    // unlike entry's repost down.
    let by_example = |unlike: Option<Vec<String>>| KnowledgeSearchRequest {
        similar_to: Some(strings(["ke_tiktok_posting"])),
        unlike,
        limit: Some(25),
        ..Default::default()
    };
    let like = eval_search.entries(&by_example(None)).await.unwrap();
    let steered = eval_search.entries(&by_example(Some(strings(["ke_tiktok_hooks"])))).await.unwrap();
    eprintln!("more like ke_tiktok_posting: {}", like.join(", "));
    eprintln!("… less like ke_tiktok_hooks: {}", steered.join(", "));
    let rank = |ids: &[String]| ids.iter().position(|id| id == "ke_tiktok_hooks_repost");
    let like_rank = rank(&like).expect("the repost is like the example");
    let steered_rank = rank(&steered).expect("the known matching repost remains available");
    assert!(steered_rank > like_rank, "the unlike entry's repost moves down");
    eval_search.close().await.unwrap();
    embedder.dispose().await;
}

/// the pinned model: the similarity graph over the evaluation set has several topic clusters, none holding half of it
#[rt::test]
#[ignore = "needs ORQUESTER_KG_MODEL_DIR"]
async fn the_pinned_models_topic_clusters() {
    let dir = model_dir();
    let embedder = pinned(dir);
    let eval_search = open_eval_search(EVAL_ENTRIES, Some(embedder.clone())).await.unwrap();
    let graph = eval_search.similarity_graph(KnowledgeSimilarityGraphOptions::default()).await;
    let topic = |id: &str| EVAL_ENTRIES.iter().find(|entry| entry.id == id).map(|entry| format!("{}/{}", entry.topic.as_str(), entry.lang.as_str()));
    for cluster in &graph.clusters {
        let members = graph.nodes.iter().filter(|node| node.cluster == cluster.id);
        let members: Vec<String> = members.map(|node| format!("{} ({})", node.id, topic(&node.id).unwrap_or_default())).collect();
        eprintln!("cluster {} {:?} ({}): {}", cluster.id, cluster.label, cluster.size, members.join(", "));
    }
    assert_eq!(graph.nodes.len(), EVAL_ENTRIES.len());
    // Any two entries score 0.73–0.99 on this model: the old rule (components over edges ≥ good) drew one cluster.
    assert!(graph.clusters.len() >= 4, "{} clusters", graph.clusters.len());
    assert!(graph.clusters[0].size as usize <= EVAL_ENTRIES.len() / 2, "largest cluster {}", graph.clusters[0].size);
    let labels: Vec<Option<&str>> = graph.clusters.iter().filter(|cluster| cluster.size > 1).map(|cluster| cluster.label.as_deref()).collect();
    assert!(labels.iter().all(Option::is_some), "every cluster of two or more is named");
    assert_eq!(labels.iter().collect::<IndexSet<_>>().len(), labels.len(), "no two clusters share a label");
    eval_search.close().await.unwrap();
    embedder.dispose().await;
}
