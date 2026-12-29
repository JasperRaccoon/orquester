//! Port of apps/daemon/src/knowledge/search/concept-merges.test.ts
use super::test_fakes::{FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, FakeStore, SilentLogger, load_graph, node, silent_logger};
use super::test_kit::{files, graph_over, no_pause, only, strings};
use indexmap::IndexSet;
use orq_api_5::api_pkg::KnowledgeVisibility;
use orq_config_3::config_pkg::{KnowledgeConceptMergeRecord, KnowledgeConceptMergeRejection};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_search_1::knowledge::search::concept_merges::{
    CheckedConceptPair, CompoundBackingCandidate, ConceptMergePlan, ConceptMergePlanInput, ConceptMergeRefusal, ConceptMergeThresholds,
    KnowledgeConceptMerges, KnowledgeConceptMergesOptions, PlanConcept, common_name_words, compound_backing, compound_parts, concept_backs,
    concept_merge_id, concept_merge_refusal, concept_name_numbers, concept_thresholds_for, kept_concept, plan_concept_merges,
};
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{date, fs, path, re};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const BARS: ConceptMergeThresholds = ConceptMergeThresholds { merge: 0.91, similar: 0.93, contained: None };

// The rule

/// the rule: same type, the merge bar, and the name guards
#[test]
fn the_rule() {
    use ConceptMergeRefusal::{Lexical, List, Negation, Numbers, Person, Similarity, Type};
    let ok = |a: &str, b: &str, r#type: &str| concept_merge_refusal((r#type, a), (r#type, b), 0.95, &BARS);
    let tactic = |a: &str, b: &str| ok(a, b, "Tactic");
    // Live-graph pairs it merges.
    assert_eq!(tactic("Warm up TikTok account", "Warm up the TikTok account"), None);
    assert_eq!(tactic("Card-required trial", "Card-required trials"), None);
    assert_eq!(tactic("Transparent upstream proxy on the router", "Upstream proxy on router"), None);
    assert_eq!(tactic("Submit an MCP server to ChatGPT as a plugin", "Submit your MCP server as a plugin in ChatGPT"), None);
    // Type and similarity.
    assert_eq!(concept_merge_refusal(("Tool", "Stripe"), ("Organization", "Stripe"), 0.99, &BARS), Some(Type));
    let (a, b) = (("Tactic", "Warm up TikTok account"), ("Tactic", "Warm up the TikTok account"));
    assert_eq!(concept_merge_refusal(a, b, 0.909, &BARS), Some(Similarity));
    // Lexical: a name inside a longer one that says more, word swaps, little overlap.
    assert_eq!(ok("App Store", "Mac App Store", "Channel"), Some(Lexical));
    assert_eq!(ok("TikTok", "TikTok slideshows", "Channel"), Some(Lexical));
    assert_eq!(ok("Vercel citations on Gemini", "Replit citations on Gemini", "Result"), Some(Lexical));
    let (utah, louisiana) = ("Utah age assurance / parental consent law", "Louisiana age assurance / parental consent law");
    assert_eq!(ok(utah, louisiana, "Regulation"), Some(Lexical));
    assert_eq!(ok("Opt-in visitor-to-trial", "Opt-out visitor-to-trial", "Result"), Some(Lexical));
    assert_eq!(ok("Toyota", "Tabari", "Organization"), Some(Lexical));
    // Numbers and item marks.
    assert_eq!(tactic("48-hour trial", "72-hour trial"), Some(Numbers));
    assert_eq!(ok("Guideline 2.4.5(v)", "Guideline 2.4.5(ix)", "Guideline"), Some(Numbers));
    assert_eq!(ok("App Completeness (b)", "App Completeness", "Guideline"), Some(Numbers));
    assert_eq!(ok("Rejection under 5.1.1", "Rejection under 5.1.1(iii)", "Rejection"), Some(Numbers));
    // Negations and lists.
    assert_eq!(tactic("Paywall placement with blurred preview", "Paywall placement without blurred preview"), Some(Negation));
    assert_eq!(tactic("Offer a free trial", "Do not offer a free trial"), Some(Negation));
    assert_eq!(tactic("Backtrack reminder upsell", "Backtrack reminder and upsell"), Some(List));
    assert_eq!(ok("AI Overviews", "AI Overviews and AI Mode", "Channel"), Some(Lexical));
    // Person: only equal names after normalization.
    assert_eq!(ok("Om Patel", "om  patel", "Person"), None);
    assert_eq!(ok("Om Patel", "Om Patel Jr", "Person"), Some(Person));
    assert_eq!(ok("KCodes7777", "person-personkcodes7777", "Person"), Some(Person));
}

/// the rule reads names in any script, and the marks that tell two of them apart
#[test]
fn the_rule_reads_names_in_any_script() {
    use ConceptMergeRefusal::{Lexical, Person};
    let ok = |a: &str, b: &str, r#type: &str| concept_merge_refusal((r#type, a), (r#type, b), 0.95, &BARS);
    assert_eq!(ok("Реклама у блогеров", "реклама  у блогеров", "Tactic"), None);
    assert_eq!(ok("Реклама у блогеров", "Отзывы в магазине", "Tactic"), Some(Lexical));
    assert_eq!(ok("広告", "広告", "Tactic"), None);
    assert_eq!(ok("バス", "パス", "Tactic"), Some(Lexical), "only the voicing mark differs");
    assert_eq!(ok("Иван Петров", "ИВАН ПЕТРОВ", "Person"), None);
    assert_eq!(ok("Иван Петров", "Мария Орлова", "Person"), Some(Person));
    assert_eq!(ok("राम", "रमा", "Person"), Some(Person), "only the place of a vowel sign differs");
    let (part, whole) = (("Tactic", "Прогрев нового аккаунта"), ("Tactic", "Прогрев нового аккаунта перед публикацией"));
    assert!(concept_backs(part, whole, 0.95, &BARS, &IndexSet::new()));
}

/// numbers and item marks are read from names
#[test]
fn numbers_and_item_marks() {
    let numbers = |name: &str| {
        let mut numbers: Vec<String> = concept_name_numbers(name).into_iter().collect();
        numbers.sort();
        numbers
    };
    assert_eq!(numbers("Guideline 2.4.5(iii)"), ["(iii)", "2.4.5"]);
    assert_eq!(numbers("Warm up for 5-7 days"), ["5", "7"]);
    assert!(numbers("Parasite SEO (free)").is_empty());
}

/// thresholds exist for the calibrated model only
#[test]
fn thresholds_exist_for_the_calibrated_model_only() {
    assert_eq!(concept_thresholds_for(EMBEDDING_MODEL_ID), Some(ConceptMergeThresholds { contained: Some(0.85), ..BARS }));
    assert_eq!(concept_thresholds_for("Xenova/all-MiniLM-L6-v2"), None);
}

// Planning

/// A unit vector at `similarity` to axis 0, leaning towards `axis`.
fn around(similarity: f64, axis: usize) -> Rc<[f32]> {
    let mut v = [0.0_f32; 8];
    v[0] = similarity as f32;
    v[axis] = (1.0 - similarity * similarity).sqrt() as f32;
    Rc::new(v)
}
fn typed(id: &str, name: &str, entry_count: usize, r#type: &str) -> PlanConcept {
    PlanConcept { id: id.into(), r#type: r#type.into(), name: name.into(), entry_count, handle: None }
}
fn c(id: &str, name: &str, entry_count: usize) -> PlanConcept {
    typed(id, name, entry_count, "Tactic")
}
fn record(id: &str, into: &str, merged: &[&str], similarity: f64, created_at: &str) -> KnowledgeConceptMergeRecord {
    KnowledgeConceptMergeRecord {
        id: id.into(),
        r#type: "Tactic".into(),
        into: into.into(),
        merged: strings(merged),
        similarity,
        created_at: created_at.into(),
        ..Default::default()
    }
}
async fn plan(
    concepts: &[PlanConcept],
    vector: impl Fn(&str) -> Rc<[f32]>,
    existing: &[KnowledgeConceptMergeRecord],
    rejected: &[KnowledgeConceptMergeRejection],
    now: &str,
) -> ConceptMergePlan {
    plan_concept_merges(ConceptMergePlanInput {
        concepts: concepts.to_vec(),
        vectors: Rc::new(concepts.iter().map(|concept| (concept.id.clone(), vector(&concept.id))).collect()),
        thresholds: BARS,
        existing: existing.to_vec(),
        rejected: rejected.to_vec(),
        now: now.into(),
        pause: Some(no_pause()),
        ..Default::default()
    })
    .await
}

/// merges are transitive within a type; the kept concept has the most entries, then the shortest name, then the smallest id
#[rt::test]
async fn merges_are_transitive_within_a_type() {
    let concepts = [
        c("tactic-a", "Warm up the TikTok account", 1),
        c("tactic-b", "Warm up TikTok account", 1),
        c("tactic-c", "Warm up the TikTok account for days", 2),
        typed("tool-x", "Warm up TikTok account", 5, "Tool"),
    ];
    // a·b and b·c pass, a·c is below the bar: one group through b. The Tool never joins.
    let vb = around(0.97, 1);
    // c is 0.95 from b and 0.9 from a.
    let mut vc = [0.0_f32; 8];
    vc[0] = 0.9;
    vc[1] = ((0.95 - 0.9 * f64::from(vb[0])) / f64::from(vb[1])) as f32;
    vc[2] = (1.0 - f64::from(vc[0]).powi(2) - f64::from(vc[1]).powi(2)).sqrt() as f32;
    let vc: Rc<[f32]> = Rc::new(vc);
    let vector = |id: &str| match id {
        "tactic-b" => vb.clone(),
        "tactic-c" => vc.clone(),
        _ => around(1.0, 1),
    };
    let planned = plan(&concepts, vector, &[], &[], "2026-10-27T12:00:00.000Z").await;
    assert!(planned.changed);
    assert_eq!(planned.merges.len(), 1);
    let merge = &planned.merges[0];
    assert_eq!(merge.into, "tactic-c", "the most entries");
    assert_eq!(merge.merged, ["tactic-b", "tactic-a"]);
    assert_eq!(merge.r#type, "Tactic");
    assert_eq!(merge.id, concept_merge_id("Tactic", &strings(["tactic-a", "tactic-b", "tactic-c"])));
    assert!((merge.similarity - 0.95).abs() < 1e-3, "lowest joining similarity {}", merge.similarity);
    assert_eq!(merge.created_at, "2026-10-27T12:00:00.000Z");

    assert_eq!(kept_concept(&[c("tactic-z", "Longer name", 2), c("tactic-y", "Short", 2)]).unwrap().id, "tactic-y");
    assert_eq!(kept_concept(&[c("tactic-z", "Same", 2), c("tactic-y", "Same", 2)]).unwrap().id, "tactic-y");
}

/// an undone merge is never made again, not even through a third concept; existing merges stay as they are
#[rt::test]
async fn an_undone_merge_is_never_made_again() {
    let concepts = [
        c("tactic-a", "Warm up TikTok account", 1),
        c("tactic-b", "Warm up the TikTok account", 1),
        c("tactic-c", "Warm up TikTok accounts", 1),
        c("tactic-d", "Card-required trial", 1),
        c("tactic-e", "Card-required trials", 1),
    ];
    let vector = |id: &str| if id == "tactic-d" || id == "tactic-e" { around(0.2, 3) } else { around(1.0, 1) };
    let existing = [
        record("cm_old", "tactic-d", &["tactic-e"], 0.97, "2026-10-01T00:00:00.000Z"),
        record("cm_gone", "tactic-x", &["tactic-y"], 0.95, "2026-10-02T00:00:00.000Z"),
    ];
    let rejected = [KnowledgeConceptMergeRejection {
        id: "cm_undone".into(),
        r#type: "Tactic".into(),
        concepts: strings(["tactic-a", "tactic-b"]),
        rejected_at: "t".into(),
        ..Default::default()
    }];
    let planned = plan(&concepts, vector, &existing, &rejected, "now").await;
    assert!(planned.changed);
    assert_eq!(planned.merges[0], existing[0], "an unchanged merge keeps its record");
    assert!(!planned.merges.contains(&existing[1]), "a merge whose concepts are gone goes while the graph has concepts");
    assert_eq!(planned.merges.len(), 2);
    // a·c merge (or b·c), but never a and b together.
    let group: Vec<&String> = planned.merges[1].merged.iter().chain([&planned.merges[1].into]).collect();
    let holds = |id: &str| group.iter().any(|member| *member == id);
    assert!(!(holds("tactic-a") && holds("tactic-b")), "group {group:?}");
    assert_eq!(group.len(), 2);

    // Planning again changes nothing.
    let again = plan(&concepts, vector, &planned.merges, &rejected, "later").await;
    assert!(!again.changed);
    assert_eq!(again.merges, planned.merges);
}

/// with no concept loaded, a merge whose concepts are gone is kept for when they are back
#[rt::test]
async fn with_no_concept_loaded_merges_are_kept() {
    let existing = [record("cm_gone", "tactic-x", &["tactic-y"], 0.95, "t")];
    assert_eq!(plan(&[], |_| around(1.0, 1), &existing, &[], "now").await.merges, existing);
}

/// a pair a check confirmed is merged again after myKG renamed its concepts, found by type and name
#[rt::test]
async fn a_checked_pair_is_found_again_by_type_and_name() {
    // Checked as "obligation-confidentiality" / "obligation-keep-confidential"; a later run named them anew (accents, ids).
    let concepts = vec![
        c("obligation-confidencialidad", "Confidencialidad", 1),
        c("obligation-mantener-la-confidencialidad", "Mantener la confidencialidad", 1),
    ];
    let vectors = [around(0.1, 2), Rc::new([1.1, 0.0, f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0])];
    let checked = vec![CheckedConceptPair {
        a: "obligation-old-a".into(),
        b: "obligation-old-b".into(),
        similarity: 0.9,
        keep: Some("obligation-old-b".into()),
        r#type: Some("Tactic".into()),
        name_a: Some("Confidencialidad".into()),
        name_b: Some("Mantener la Confidencialidad".into()),
    }];
    let planned = plan_concept_merges(ConceptMergePlanInput {
        vectors: Rc::new(concepts.iter().map(|concept| concept.id.clone()).zip(vectors).collect()),
        concepts,
        thresholds: BARS,
        checked,
        now: "now".into(),
        pause: Some(no_pause()),
        ..Default::default()
    })
    .await;
    assert_eq!(planned.merges.len(), 1);
    assert_eq!(planned.merges[0].source.as_deref(), Some("checked"));
    assert_eq!(planned.merges[0].into, "obligation-mantener-la-confidencialidad", "the kept one, by name");
    assert_eq!(planned.merges[0].merged, ["obligation-confidencialidad"]);
}

/// an undone merge stays undone after myKG renamed its concepts' ids, checked pair or not
#[rt::test]
async fn an_undone_merge_stays_undone_under_new_ids() {
    let concepts = vec![
        c("tactic-go-to-market", "Go to market", 1),
        c("tactic-launch-plan", "Launch plan", 1),
        c("tactic-trial-new", "Card-required trial", 1),
        c("tactic-trials-new", "Card-required trials", 1),
        c("tactic-cold-e-mail", "Cold e-mail", 1),
        c("tactic-cold-email-2", "Cold E-mail", 1),
    ];
    let vectors = [around(0.1, 2), around(0.1, 3), around(1.0, 2), around(1.0, 2), around(0.0, 4), around(0.0, 4)];
    let undone = |id: &str, concepts: &[&str], names: Option<Vec<String>>| KnowledgeConceptMergeRejection {
        id: id.into(),
        r#type: "Tactic".into(),
        concepts: strings(concepts),
        names,
        rejected_at: "t".into(),
        ..Default::default()
    };
    let input = ConceptMergePlanInput {
        vectors: Rc::new(concepts.iter().map(|concept| concept.id.clone()).zip(vectors).collect()),
        concepts,
        thresholds: BARS,
        checked: vec![CheckedConceptPair {
            a: "tactic-gotomarket".into(),
            b: "tactic-launchplan".into(),
            similarity: 0.9,
            keep: None,
            r#type: Some("Tactic".into()),
            name_a: Some("Go-to-market".into()),
            name_b: Some("Launch plan".into()),
        }],
        now: "now".into(),
        pause: Some(no_pause()),
        ..Default::default()
    };
    let rejected = vec![
        // Undone by a build that stored no names: they come from the pair's check.
        undone("cm_checked", &["tactic-gotomarket", "tactic-launchplan"], None),
        undone("cm_rule", &["tactic-trial", "tactic-trials"], Some(strings(["Card-required trial", "Card-required trials"]))),
        // Two spellings of one name: each new concept answers to both.
        undone("cm_spelling", &["tactic-e", "tactic-e-2"], Some(strings(["Cold e-mail", "Cold E-mail"]))),
    ];
    assert_eq!(plan_concept_merges(input.clone()).await.merges.len(), 3);
    assert_eq!(plan_concept_merges(ConceptMergePlanInput { rejected, ..input }).await.merges, []);
}

/// a merge that grows becomes a new merge replacing the old one
#[rt::test]
async fn a_merge_that_grows_replaces_the_old_one() {
    let concepts = [
        c("tactic-a", "Warm up TikTok account", 3),
        c("tactic-b", "Warm up the TikTok account", 1),
        c("tactic-c", "Warm up TikTok accounts", 1),
    ];
    let existing = [record("cm_old", "tactic-a", &["tactic-b"], 0.93, "t0")];
    let planned = plan(&concepts, |_| around(1.0, 1), &existing, &[], "t1").await;
    assert_eq!(planned.merges.len(), 1);
    let merge = &planned.merges[0];
    let mut merged = merge.merged.clone();
    merged.sort();
    assert_eq!((merge.into.as_str(), merge.similarity, merge.created_at.as_str()), ("tactic-a", 0.93, "t1"));
    assert_eq!(merged, ["tactic-b", "tactic-c"]);
}

// The service part: plan after a load, apply, list, undo

const E_A: &str = "ke_aaaaaaaaaaaa";
const E_B: &str = "ke_bbbbbbbbbbbb";
const A: &str = "kc_aaaaaaaaaa";
const B: &str = "kc_bbbbbbbbbb";

fn plain(id: &str, name: &str, entries: &[&str]) -> Value {
    node(id, name, &files(entries), json!({}))
}
fn nodes() -> Vec<Value> {
    vec![
        plain("tactic-warm-up", "Warm up TikTok account", &[E_A, E_B]),
        plain("tactic-warm-up-the", "Warm up the TikTok account", &[E_B]),
        plain("tactic-alternatives", "Alternatives pages", &[E_A]),
        plain("tactic-alternative", "The alternatives pages", &[E_A]),
        plain("tactic-annual", "Annual billing discount", &[E_B]),
    ]
}

/// Bars that merge the fixture's near-equal names.
const MERGING: ConceptMergeThresholds = ConceptMergeThresholds { merge: 0.85, similar: 0.5, contained: None };

struct Coordinator {
    dir: TempDir,
    path: String,
    graph: Rc<KnowledgeGraph>,
    merges: Rc<KnowledgeConceptMerges>,
    embedder: Rc<FakeEmbedder>,
    logger: Rc<SilentLogger>,
    changes: Rc<RefCell<Vec<i64>>>,
    all: KnowledgeScope,
    profile: KnowledgeScope,
}
impl Coordinator {
    /// Started over a file with this text (`None`: no file), at these thresholds (`None`: the model is not calibrated).
    async fn start(file: Option<&str>, thresholds: Option<ConceptMergeThresholds>) -> Self {
        let dir = temp_dir("kg-concept-merges-");
        if let Some(file) = file {
            fs::write_file(&dir.join("concept-merges.json"), file).await.unwrap();
        }
        Self::start_in(dir, thresholds).await
    }
    /// Started over what is in `dir`.
    async fn start_in(dir: TempDir, thresholds: Option<ConceptMergeThresholds>) -> Self {
        let path = dir.join("concept-merges.json");
        let store = FakeStore::new();
        store.collection(A, "A");
        store.collection(B, "B");
        store.put(E_A, "a", &[A], |_| {}, true);
        store.put(E_B, "b", &[B], |_| {}, true);
        let logger = silent_logger();
        let graph = graph_over(&store);
        let embedder = FakeEmbedder::new(FakeEmbedderOptions { dimensions: Some(64), groups: Some(Vec::new()), ..Default::default() });
        let clock = Cell::new(date::parse("2026-10-27T12:00:00.000Z") as i64);
        let merges = KnowledgeConceptMerges::new(KnowledgeConceptMergesOptions {
            graph: graph.clone(),
            embedders: FakeEmbedderSource::new(Some(embedder.clone())),
            path: path.clone(),
            vectors_dir: path::join(&[dir.path(), "index", "concepts"]),
            logger: Some(logger.clone()),
            now: Some(Rc::new(move || {
                clock.set(clock.get() + 1000);
                clock.get()
            })),
            thresholds: Some(Rc::new(move |_| thresholds)),
            pause: Some(no_pause()),
        });
        let changes: Rc<RefCell<Vec<i64>>> = Rc::default();
        let (seen, moved) = (changes.clone(), graph.clone());
        merges.on_change(Rc::new(move || seen.borrow_mut().push(moved.revision())));
        merges.start().await;
        let scope = |visibility: &KnowledgeVisibility| knowledge_scope(visibility, [A, B], None);
        let (all, profile) = (scope(&KnowledgeVisibility::All), scope(&only(&[A])));
        Self { dir, path, graph, merges, embedder, logger, changes, all, profile }
    }
    /// At [`MERGING`].
    async fn merging(file: Option<&str>) -> Self {
        Self::start(file, Some(MERGING)).await
    }
    async fn load(&self, nodes: &[Value]) {
        load_graph(&self.graph, nodes, &[]).await.unwrap();
    }
    async fn read(&self) -> Value {
        json::parse(&fs::read_file_to_string(&self.path).await.unwrap()).unwrap()
    }
}

/// after a load the concepts are embedded and merged: written to the file, applied to the graph, announced
#[rt::test]
async fn after_a_load_the_concepts_are_merged() {
    let h = Coordinator::merging(None).await;
    h.load(&nodes()).await;
    h.merges.idle().await;
    let file = h.read().await;
    let mut merges: Vec<String> = file["merges"].as_array().unwrap().iter().map(|merge| format!("{} ← {}", merge["into"], merge["merged"])).collect();
    merges.sort();
    assert_eq!(merges, ["\"tactic-alternatives\" ← [\"tactic-alternative\"]", "\"tactic-warm-up\" ← [\"tactic-warm-up-the\"]"]);
    assert_eq!(h.merges.count(), 2);
    assert_eq!(h.changes.borrow().len(), 1, "one change for the plan");
    assert!(!h.graph.has_concept("tactic-warm-up-the"));
    assert!(h.embedder.calls.get() >= 1);
    // The kept concept lists what was folded into it, and similar (unmerged) concepts.
    let view = h.graph.concept("tactic-warm-up", &h.all).unwrap();
    assert_eq!(view.merged_from.iter().map(|concept| concept.id.as_str()).collect::<Vec<_>>(), ["tactic-warm-up-the"]);
    assert!(view.similar_concepts.iter().all(|similar| similar.concept.id != "tactic-warm-up-the" && similar.similarity >= 0.5));
    // A reload re-applies the merges at once, before any vector is recomputed.
    let calls = h.embedder.calls.get();
    h.load(&nodes()).await;
    assert!(!h.graph.has_concept("tactic-warm-up-the"));
    h.merges.idle().await;
    assert_eq!(h.embedder.calls.get(), calls, "cached vectors: nothing embedded again");
    assert_eq!(h.changes.borrow().len(), 1);
    h.merges.stop().await;
}

/// list is scoped; undo takes the merge apart, records it as rejected, and it is never made again
#[rt::test]
async fn list_is_scoped_and_undo_takes_a_merge_apart() {
    let h = Coordinator::merging(None).await;
    h.load(&nodes()).await;
    h.merges.idle().await;
    assert_eq!(h.merges.list(&h.all).len(), 2);
    // The profile sees E_A only: the warm-up merge folded a concept only E_B backs.
    let seen: Vec<String> = h.merges.list(&h.profile).into_iter().map(|merge| merge.into.id).collect();
    assert_eq!(seen, ["tactic-alternatives"]);
    let warm_up = h.merges.list(&h.all).into_iter().find(|merge| merge.into.id == "tactic-warm-up").unwrap().id;
    assert!(!h.merges.undo(&warm_up, &h.profile).await.unwrap(), "not visible to the profile");
    assert!(!h.merges.undo("cm_nope", &h.all).await.unwrap());
    let before = h.graph.revision();
    assert!(h.merges.undo(&warm_up, &h.all).await.unwrap());
    assert!(h.graph.revision() > before);
    assert!(h.graph.has_concept("tactic-warm-up-the"));
    assert_eq!(h.merges.count(), 1);
    let file = h.read().await;
    let rejected: Vec<Value> = file["rejected"].as_array().unwrap().iter().map(|undone| json!([undone["id"], undone["concepts"], undone["names"]])).collect();
    let names = ["Warm up TikTok account", "Warm up the TikTok account"];
    assert_eq!(rejected, [json!([warm_up, ["tactic-warm-up", "tactic-warm-up-the"], names])]);
    // Another load and plan: still apart.
    let mut more = nodes();
    more.push(plain("tactic-annual-2", "The annual billing discount", &[E_B]));
    h.load(&more).await;
    h.merges.idle().await;
    assert!(h.graph.has_concept("tactic-warm-up-the"));
    assert!(!h.graph.has_concept("tactic-annual-2"), "new duplicates still merge");
    h.merges.stop().await;
}

/// merges from the file apply before the first load; stale ones stay on disk; no calibrated model, no new merges
#[rt::test]
async fn merges_from_the_file_apply_before_the_first_load() {
    let file = json!({
        "version": 1,
        "merges": [
            { "id": "cm_file", "type": "tactic", "into": "tactic-annual", "merged": ["tactic-alternatives"], "similarity": 0.95, "createdAt": "t", "extra": 1 },
            { "id": "cm_stale", "type": "tactic", "into": "tactic-gone", "merged": ["tactic-alternative"], "similarity": 0.95, "createdAt": "t" },
        ],
        "rejected": [],
        "future": true
    });
    let h = Coordinator::start(Some(&json::stringify(&file)), None).await;
    h.load(&nodes()).await;
    h.merges.idle().await;
    assert_eq!(h.graph.concept_merges().iter().map(|merge| merge.id.as_str()).collect::<Vec<_>>(), ["cm_file"]);
    assert!(h.graph.has_concept("tactic-warm-up-the"), "no thresholds for the model: nothing new is merged");
    assert_eq!(h.graph.concept("tactic-annual", &h.all).unwrap().similar_concepts, []);
    assert_eq!(h.read().await, file);
    h.merges.stop().await;
}

/// a newer build's file is left alone: nothing applies, nothing is written, undo refuses
#[rt::test]
async fn a_newer_builds_file_is_left_alone() {
    let raw = r#"{"version":2,"merges":[{"id":"cm_x","type":"tactic","into":"tactic-annual","merged":["tactic-alternatives"]}]}"#;
    let h = Coordinator::merging(Some(raw)).await;
    h.load(&nodes()).await;
    h.merges.idle().await;
    assert_eq!(h.merges.count(), 0);
    assert!(!h.merges.undo("cm_x", &h.all).await.unwrap());
    assert_eq!(fs::read_file_to_string(&h.path).await.unwrap(), raw);
    assert!(h.logger.lines.borrow().iter().any(|line| line.contains("newer version")));
    h.merges.stop().await;
}

/// a file that cannot be read is not written over: nothing is merged
#[rt::test]
async fn a_file_that_cannot_be_read_is_not_written_over() {
    let dir = temp_dir("kg-concept-merges-");
    let path = dir.join("concept-merges.json");
    // A link to itself: reading it fails (ELOOP) whoever runs the test, renaming a file over it does not.
    fs::symlink(&path, &path).await.unwrap();
    let h = Coordinator::start_in(dir, Some(MERGING)).await;
    h.load(&nodes()).await;
    h.merges.idle().await;
    assert_eq!(h.merges.count(), 0);
    assert_eq!(fs::readlink(&path).await.unwrap(), path);
    let lines = h.logger.lines.borrow().clone();
    assert!(lines.iter().any(|line| re!(r"concept-merges\.json could not be read.*ELOOP").test(line)), "{lines:?}");
    h.merges.stop().await;
}

/// an unreadable file is moved aside and merging starts afresh
#[rt::test]
async fn an_unreadable_file_is_moved_aside() {
    let h = Coordinator::merging(Some("{not json")).await;
    h.load(&nodes()).await;
    h.merges.idle().await;
    assert_eq!(h.merges.count(), 2);
    let names = fs::sync::readdir(h.dir.path()).unwrap();
    let aside = names.iter().find(|name| name.starts_with("concept-merges.json.corrupt-")).unwrap();
    assert_eq!(fs::read_file_to_string(&h.dir.join(aside)).await.unwrap(), "{not json");
    h.merges.stop().await;
}

/// backing: the same claim in other words on the graph's concepts; never a different number, a one-word swap or another type
#[rt::test]
async fn backing_is_the_same_claim_in_other_words() {
    // Cosine bars that let every pair through, so only the name rules decide.
    let h = Coordinator::start(None, Some(ConceptMergeThresholds { merge: 0.9999, similar: 0.01, contained: Some(0.01) })).await;
    let before = h.graph.backing_revision();
    h.load(&[
        plain("tactic-limit", "Create TikTok accounts with a 2-3 account limit per device", &[E_A]),
        plain("tactic-short", "2–3 accounts per device", &[E_B]),
        plain("tactic-five", "Create TikTok accounts with a 5 account limit per device", &[E_B]),
        plain("metric-short", "2–3 accounts per device", &[E_B]),
        plain("tactic-apple", "Create a US Apple ID verified with a US number", &[E_A]),
        plain("tactic-apple-email", "Create a US Apple ID using the US phone number and new email", &[E_B]),
        plain("tactic-allow", "Allow OAI-SearchBot", &[E_A]),
        plain("tactic-block", "Block OAI-SearchBot", &[E_B]),
        plain("tactic-bumble", "Bumble annual revenue", &[E_A]),
        plain("tactic-candy", "Candy Crush annual revenue", &[E_B]),
    ])
    .await;
    let backing = |id: &str| h.graph.backing_concepts(id);
    assert!(backing("tactic-limit").is_empty(), "nothing before the concept vectors are complete");
    h.merges.idle().await;
    assert!(h.graph.backing_revision() > before, "complete vectors move the backing revision (insights' cache key)");
    assert_eq!(backing("tactic-limit"), ["tactic-short"], "every word of the shorter name; not 5 accounts, not a Metric");
    assert_eq!(backing("tactic-short"), ["tactic-limit"]);
    assert_eq!(backing("tactic-apple"), ["tactic-apple-email"], "half their words shared");
    assert!(backing("tactic-allow").is_empty(), "a one-word swap says the opposite");
    assert!(backing("tactic-bumble").is_empty(), "fewer than half their words shared");
    h.merges.stop().await;
}

/// backing: one name substantially containing the other with two telling words, or very close with two words shared; never shared common words alone
#[test]
fn backing_by_names() {
    let bars = ConceptMergeThresholds { contained: Some(0.85), ..BARS };
    // Common words: on more than 1% of the names (here: tiktok, account, us, trial, card, free).
    let names = (0..60).map(|i| format!("TikTok account step {i}")).chain((0..30).map(|i| format!("US free trial card {i}")));
    let common: IndexSet<String> = common_name_words(names.chain(["Set language and region to target country".to_owned()]));
    for word in ["tiktok", "account", "us", "trial", "card", "free"] {
        assert!(common.contains(word), "{word}");
    }
    assert!(!common.contains("language") && !common.contains("0"), "a number is never common; nor a word of few names");
    let backs = |x: &str, y: &str, cos: f64| concept_backs(("Tactic", x), ("Tactic", y), cos, &bars, &common);
    // jason's step holds set, language and country of "Set language and region to target country" (3 of 5).
    let jasons = "Set language to English and country to United States on the setup screens, then connect to wifi";
    assert!(backs(jasons, "Set language and region to target country", 0.914));
    assert!(!backs(jasons, "Set language and region to target country", 0.89), "below the bar");
    assert!(!backs("Card-free trial", "Card-required (opt-out) trials", 0.93), "shared common words alone");
    assert!(!backs("Buy a used iPhone for the US TikTok account", "US eSIM for US TikTok account", 0.93));
    let bidding = "Bidding on competitor names as paid-search keywords";
    assert!(backs(bidding, "Bid on bottom-of-funnel (competitor-name) keywords", 0.972), "very close, two words shared");
    assert!(!backs("Upload a custom EULA in the EULA field", "Use Apple's own EULA link", 0.961));
    assert!(!backs("Allow OAI-SearchBot", "Block OAI-SearchBot", 0.99), "a one-word swap, however close");
    assert!(!backs("Warm up the account for 48 hours", "Warm up the account for 3 days", 0.99), "different numbers");
}

/// backing: a compound claim whose main steps other entries' claims say
#[test]
fn backing_of_a_compound_claim() {
    const COMPOUND: &str = "Buy a used iPhone 12 (~$50), factory reset it and take the SIM out";
    assert_eq!(compound_parts(COMPOUND), ["Buy a used iPhone 12 (~$50)", "factory reset it", "take the SIM out"]);
    assert_eq!(compound_parts("Set language and region to target country"), ["Set language", "region to target country"]);
    assert_eq!(compound_parts("Loot boxes (odds, prices and caps)"), ["Loot boxes (odds, prices and caps)"], "never inside parentheses");
    let backing = |name: &str, entry: &str, others: &[&CompoundBackingCandidate]| {
        let others: Vec<CompoundBackingCandidate> = others.iter().map(|other| (*other).clone()).collect();
        let mut by = compound_backing(name, &strings([entry]), &others, 0.85, &IndexSet::new());
        by.sort();
        by
    };
    let other = |id: &str, name: &str| CompoundBackingCandidate {
        id: id.into(),
        r#type: "Tactic".into(),
        name: name.into(),
        entry_ids: strings(["ke_other"]),
        similarity: 0.9,
    };
    let reset = other("t-reset", "Factory reset the iPhone");
    let buy = other("t-buy", "Buy a used iPhone for the US TikTok account");
    assert_eq!(backing(COMPOUND, "ke_jason", &[&reset, &buy]), ["t-buy", "t-reset"], "two of three steps, most of its words");
    assert!(backing(COMPOUND, "ke_jason", &[&reset]).is_empty(), "one step is not its main steps");
    let three = other("t-buy3", "Buy 3 used iPhones (~$100 each)");
    assert!(backing(COMPOUND, "ke_jason", &[&reset, &three]).is_empty(), "another figure backs no step");
    let own = CompoundBackingCandidate { entry_ids: strings(["ke_jason"]), ..buy.clone() };
    assert!(backing(COMPOUND, "ke_jason", &[&reset, &own]).is_empty(), "a claim on the same entry backs nothing");
    let far = CompoundBackingCandidate { similarity: 0.8, ..buy };
    assert!(backing(COMPOUND, "ke_jason", &[&reset, &far]).is_empty(), "far by concept vector");
    let posts = other("t-3x", "Post 3x a day on 5 accounts");
    assert!(backing("Post twice a day, then once a day", "ke_p", &[&posts]).is_empty(), "twice is a number");
    let property = other("t-property", "Use property injection");
    let inject = "Use constructor injection and factory reset the iPhone";
    assert!(backing(inject, "ke_p", &[&reset, &property]).is_empty(), "constructor is a word, not a number");
    assert!(backing("Factory reset the iPhone", "ke_p", &[&reset]).is_empty(), "not compound");
}
