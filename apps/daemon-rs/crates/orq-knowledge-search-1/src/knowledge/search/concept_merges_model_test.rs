//! Port of apps/daemon/src/knowledge/search/concept-merges.model.test.ts
//!
//! The concept-merge calibration on the pinned model (see `E5_SMALL_CONCEPT_THRESHOLDS`), on concept names from the live graph of 2026-10-27. Runs only
//! with ORQUESTER_KG_MODEL_DIR (a dir holding the model), as in embedder.model.test.ts.
use super::{
    ConceptMergePlanInput, ConceptMergeRefusal, E5_SMALL_CONCEPT_THRESHOLDS, PlanConcept, concept_merge_refusal, concept_thresholds_for,
    plan_concept_merges,
};
use crate::knowledge::search::concept_vectors::{ConceptText, concept_embedding_text, dot};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder, OnnxEmbedderOptions, OnnxSentenceEmbedder};
use std::rc::Rc;

/// Same thing, two names: merged.
const SAME: &[(&str, &str, &str)] = &[
    ("Tactic", "Warm up TikTok account", "Warm up the TikTok account"),
    ("Tactic", "Set language and region to target country", "Set language and region to the target country"),
    ("Tactic", "Below the fold social proof", "Below-the-fold social proof"),
    ("Tactic", "Transparent upstream proxy on the router", "Upstream proxy on router"),
    ("Tactic", "Submit an MCP server to ChatGPT as a plugin", "Submit your MCP server as a plugin in ChatGPT"),
    ("Tactic", "Card-required trial", "Card-required trials"),
    ("Tactic", "Location services off", "Keep location services off"),
    ("Metric", "App Store rating", "Public App Store rating"),
];

/// Close in meaning (≥ the merge bar) but different things: refused, and why.
const DIFFERENT: &[(&str, &str, &str, ConceptMergeRefusal)] = &[
    ("Guideline", "Guideline 2.4.5(vii)", "Guideline 2.4.5(viii)", ConceptMergeRefusal::Numbers),
    ("Guideline", "Guideline 4.7.4", "Guideline 4.7.5", ConceptMergeRefusal::Numbers),
    ("Result", "Opt-in visitor-to-trial", "Opt-out visitor-to-trial", ConceptMergeRefusal::Lexical),
    ("Result", "Vercel citations on Gemini", "Replit citations on Gemini", ConceptMergeRefusal::Lexical),
    ("Channel", "App Store", "Mac App Store", ConceptMergeRefusal::Lexical),
    ("Regulation", "Utah age assurance / parental consent law", "Louisiana age assurance / parental consent law", ConceptMergeRefusal::Lexical),
    ("Tactic", "Fear words in headlines", "Sadness words in headlines", ConceptMergeRefusal::Lexical),
    ("Tactic", "App Store submission checklist", "App Store submission checklist to avoid rejections", ConceptMergeRefusal::Negation),
    (
        "Tactic",
        "US TikTok account via free Visible eSIM",
        "US TikTok account via free Visible eSIM + location spoofing",
        ConceptMergeRefusal::List,
    ),
    ("Person", "KCodes7777", "person-personkcodes7777", ConceptMergeRefusal::Person),
];

/// "concept merge calibration on the pinned model: duplicates merge, look-alikes do not"
#[rt::test]
async fn calibration_on_the_pinned_model() {
    assert_eq!(concept_thresholds_for(&EMBEDDING_MODEL.id), Some(E5_SMALL_CONCEPT_THRESHOLDS));
    let Ok(model_dir) = std::env::var("ORQUESTER_KG_MODEL_DIR") else {
        eprintln!("skipped: set ORQUESTER_KG_MODEL_DIR to a dir holding {} to run", EMBEDDING_MODEL.id);
        return;
    };
    let embedder = OnnxSentenceEmbedder::new(OnnxEmbedderOptions {
        model_dir,
        model_id: EMBEDDING_MODEL.id.clone(),
        dimensions: EMBEDDING_MODEL.dimensions as usize,
        max_tokens: Some(EMBEDDING_MODEL.max_tokens),
        query_prefix: Some(EMBEDDING_MODEL.query_prefix.clone()),
        passage_prefix: Some(EMBEDDING_MODEL.passage_prefix.clone()),
        thresholds: Some(EMBEDDING_MODEL.thresholds),
        ..OnnxEmbedderOptions::default()
    });
    let mut concepts: Vec<PlanConcept> = Vec::new();
    // The index of the concept added.
    let mut add = |r#type: &str, name: &str| {
        let id = format!("{}-{}", r#type.to_lowercase(), concepts.len());
        concepts.push(PlanConcept { id, r#type: r#type.to_owned(), name: name.to_owned(), entry_count: 1, handle: None });
        concepts.len() - 1
    };
    let same: Vec<(usize, usize)> = SAME.iter().map(|(r#type, a, b)| (add(r#type, a), add(r#type, b))).collect();
    let different: Vec<(usize, usize)> = DIFFERENT.iter().map(|(r#type, a, b, _)| (add(r#type, a), add(r#type, b))).collect();
    let text = |c: &PlanConcept| {
        concept_embedding_text(&ConceptText { id: c.id.clone(), r#type: c.r#type.clone(), name: c.name.clone(), aliases: vec![], description: None })
    };
    let texts: Vec<String> = concepts.iter().map(text).collect();
    let out = embedder.embed(&texts, KnowledgeEmbedKind::Passage).await.unwrap();
    let bars = E5_SMALL_CONCEPT_THRESHOLDS;

    for &(a, b) in &same {
        let similarity = dot(&out[a], &out[b]);
        let (a, b) = (&concepts[a], &concepts[b]);
        assert_eq!(concept_merge_refusal(a, b, similarity, &bars), None, "{} ~ {} ({similarity:.3})", a.name, b.name);
    }
    for (&(a, b), (_, _, _, why)) in different.iter().zip(DIFFERENT) {
        let similarity = dot(&out[a], &out[b]);
        let (a, b) = (&concepts[a], &concepts[b]);
        assert!(similarity >= bars.merge, "a near miss: {} ~ {} {similarity:.3}", a.name, b.name);
        assert_eq!(concept_merge_refusal(a, b, similarity, &bars), Some(*why), "{} ~ {}", a.name, b.name);
    }

    let sorted = |mut list: Vec<String>, separator: &str| {
        list.sort();
        list.join(separator)
    };
    let expected = same.iter().map(|&(a, b)| sorted(vec![concepts[a].id.clone(), concepts[b].id.clone()], " + ")).collect();
    let plan = plan_concept_merges(ConceptMergePlanInput {
        vectors: Rc::new(concepts.iter().map(|c| c.id.clone()).zip(out).collect()),
        concepts,
        thresholds: bars,
        now: "now".to_owned(),
        pause: Some(Rc::new(|| Box::pin(async {}))),
        ..ConceptMergePlanInput::default()
    })
    .await;
    let groups = plan.merges.iter().map(|merge| sorted([std::slice::from_ref(&merge.into), &merge.merged].concat(), " + ")).collect();
    assert_eq!(sorted(groups, "\n"), sorted(expected, "\n"));
    embedder.dispose().await;
}
