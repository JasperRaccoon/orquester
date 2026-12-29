//! Port of apps/daemon/src/knowledge/search/concept-merge-checks.test.ts
use super::search::KnowledgeSearchStore;
use super::test_fakes::{FakeEmbedderSource, FakeStore, load_graph, node, silent_logger};
use super::test_kit::{files, graph_over, no_pause, strings};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConcept, KnowledgeConceptMergeSource, KnowledgeConceptRef, KnowledgeEdge, KnowledgeVisibility};
use orq_config_3::config_pkg::{KnowledgeConceptMergeCheck, KnowledgeConceptMergeRecord, KnowledgeConceptMergeRejection};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource, KnowledgeVectorThresholds};
use orq_knowledge_search_1::knowledge::search::concept_merge_checks::{
    CONCEPT_CHECK_EXCERPT_ENTRIES, CONCEPT_CHECK_INPUT_VERSION, CONCEPT_CHECK_STEP, CONCEPT_CHECK_SYSTEM, ConceptCheckAnswer, ConceptCheckBars,
    ConceptCheckCandidate, ConceptCheckCandidatesInput, ConceptCheckExcerpt, ConceptCheckKeep, ConceptCheckSide, ConceptEntryExcerpt, ConceptEntryReader,
    ConceptEntryText, ConceptExcerpt, ConceptMergeCheckSource, ConceptMergeCheckSourceOptions, E5_SMALL_CONCEPT_CHECK_BARS, concept_anchors,
    concept_check_candidates, concept_check_input, concept_excerpt, concept_excerpt_for, parse_concept_check_answer, validate_concept_check_answer,
};
use orq_knowledge_search_1::knowledge::search::concept_merges::{
    CheckedConceptPair, ConceptMergePlan, ConceptMergePlanInput, ConceptMergeRefusal, ConceptMergeThresholds, KnowledgeConceptMerges,
    KnowledgeConceptMergesOptions, PlanConcept, person_handle, person_handle_pairs, person_rule_groups, plan_concept_merges,
};
use orq_knowledge_search_1::knowledge::search::graph::{GraphConcept, GraphEdge, KnowledgeGraph};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{Result, date, fs, path, re};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const BARS: ConceptMergeThresholds = ConceptMergeThresholds { merge: 0.91, similar: 0.93, contained: None };
const CHECK_BARS: ConceptCheckBars = ConceptCheckBars { shared_entry: 0.96, alone: 0.975, alike_names: None, anchored: None };
const DIMS: usize = 24;

/// A unit vector at `cos` to axis `base`, leaning towards axis `side`.
fn vec_to(base: usize, cos: f64, side: usize) -> Rc<[f32]> {
    let mut v = [0.0_f32; DIMS];
    v[base] = cos as f32;
    if cos < 1.0 {
        v[side] = (1.0 - cos * cos).sqrt() as f32;
    }
    Rc::new(v)
}
/// A unit vector at `cos` to axis `base`, leaning towards the next one.
fn vec(base: usize, cos: f64) -> Rc<[f32]> {
    vec_to(base, cos, base + 1)
}
type Vectors<'a> = &'a [(&'a str, Rc<[f32]>)];
fn vector_map(vectors: Vectors<'_>) -> Rc<IndexMap<String, Rc<[f32]>>> {
    Rc::new(vectors.iter().map(|(id, vector)| ((*id).to_owned(), vector.clone())).collect())
}

fn typed(id: &str, name: &str, entries: &[&str], r#type: &str) -> GraphConcept {
    let concept_ref = KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: r#type.into() };
    GraphConcept { concept: KnowledgeConcept { concept_ref, confidence: 0.9, ..Default::default() }, entry_ids: strings(entries), merge: None }
}
fn concept(id: &str, name: &str, entries: &[&str]) -> GraphConcept {
    typed(id, name, entries, "Tactic")
}

fn plan_concept(id: &str, r#type: &str, name: &str, entry_count: usize, handle: Option<&str>) -> PlanConcept {
    PlanConcept { id: id.into(), r#type: r#type.into(), name: name.into(), entry_count, handle: handle.map(Into::into) }
}
fn person(id: &str, name: &str, handle: Option<&str>) -> PlanConcept {
    plan_concept(id, "Person", name, 1, handle)
}
/// A plan of these concepts, each on its own axis unless `vectors` says otherwise, at [`BARS`] and "t".
async fn plan(concepts: &[PlanConcept], vectors: Option<Vectors<'_>>, input: ConceptMergePlanInput) -> ConceptMergePlan {
    let apart = || Rc::new(concepts.iter().enumerate().map(|(i, concept)| (concept.id.clone(), vec(i, 1.0))).collect());
    let input = ConceptMergePlanInput {
        concepts: concepts.to_vec(),
        vectors: vectors.map_or_else(apart, vector_map),
        thresholds: BARS,
        now: "t".into(),
        pause: Some(no_pause()),
        ..input
    };
    plan_concept_merges(input).await
}
fn rejection(id: &str, r#type: &str, concepts: &[&str]) -> KnowledgeConceptMergeRejection {
    KnowledgeConceptMergeRejection {
        id: id.into(),
        r#type: r#type.into(),
        concepts: strings(concepts),
        names: None,
        rejected_at: "t".into(),
        extra: json::Map::new(),
    }
}
fn person_merge(id: &str, into: &str, merged: &[&str]) -> KnowledgeConceptMergeRecord {
    KnowledgeConceptMergeRecord {
        id: id.into(),
        r#type: "Person".into(),
        into: into.into(),
        merged: strings(merged),
        similarity: 1.0,
        created_at: "t".into(),
        ..Default::default()
    }
}
/// Each merge's kept concept and, sorted, what was folded into it.
fn folded(plan: &ConceptMergePlan) -> Vec<(String, Vec<String>)> {
    let sorted = |merge: &KnowledgeConceptMergeRecord| {
        let mut merged = merge.merged.clone();
        merged.sort();
        (merge.into.clone(), merged)
    };
    plan.merges.iter().map(sorted).collect()
}
fn group(into: &str, merged: &[&str]) -> (String, Vec<String>) {
    (into.into(), strings(merged))
}

// The Person rule

/// the Person rule: the same handle, or a handle written out as another Person's name, is the same person; nothing else is
#[rt::test]
async fn the_person_rule() {
    assert_eq!(person_handle(Some("@JasonUGC")).as_deref(), Some("jasonugc"));
    assert_eq!(person_handle(Some(" @danielhangan_ ")).as_deref(), Some("danielhangan_"), "punctuation is part of a handle");
    assert_eq!(person_handle(Some("Al")), None, "too short to say");
    assert_eq!(person_handle(Some("x.com/alex")), None, "not a handle");
    let concepts = [
        person("person-jason", "jason", Some("jasonugc")),
        person("person-jasonugc", "jasonugc", None),
        person("person-personjasonugc", "person-personjasonugc", Some("@jasonugc")), // no name: the graph names it by its id
        person("person-kcodes", "KCodes7777", None),
        person("person-penelope", "Penelope Lopez", Some("KCodes7777")),
        person("person-other", "Someone", Some("danielhangan")),
        person("person-daniel", "daniel", Some("danielhangan_")), // another account
        plan_concept("tool-jasonugc", "Tool", "jasonugc", 1, Some("jasonugc")), // not a Person
    ];
    let pairs = person_handle_pairs(&concepts);
    let pairs: Vec<(&str, &str)> = pairs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(
        pairs,
        [
            ("person-jason", "person-jasonugc"),
            ("person-jason", "person-personjasonugc"),
            ("person-jasonugc", "person-personjasonugc"),
            ("person-kcodes", "person-penelope"),
        ]
    );
    // Far apart by vector and refused by the name guard: merged anyway, never across an undo.
    let planned = plan(&concepts, None, ConceptMergePlanInput::default()).await;
    let mut merges = folded(&planned);
    merges.sort();
    assert_eq!(merges, [group("person-jason", &["person-jasonugc", "person-personjasonugc"]), group("person-kcodes", &["person-penelope"])]);
    assert!(planned.merges.iter().all(|merge| merge.source.is_none()));
    let rejected = vec![rejection("cm_x", "Person", &["person-kcodes", "person-penelope"])];
    let undone = plan(&concepts, None, ConceptMergePlanInput { rejected, ..Default::default() }).await;
    assert!(!undone.merges.iter().any(|merge| merge.into == "person-kcodes" || merge.into == "person-penelope"));
}

/// the Person rule never merges different people: a first name is no handle, different full names never pair, pairs never chain
#[rt::test]
async fn the_person_rule_never_merges_different_people() {
    let merged = async |concepts: &[PlanConcept], existing: Vec<KnowledgeConceptMergeRecord>| {
        folded(&plan(concepts, None, ConceptMergePlanInput { existing, ..Default::default() }).await)
    };
    // The same handle on two platforms, and a first name equal to it.
    let mut alexes = vec![
        person("person-alex", "Alex", None),
        person("person-alex-nguyen", "Alex Nguyen", Some("@alex")),
        person("person-alex-chen", "Alex Chen", Some("alex")),
    ];
    assert!(person_handle_pairs(&alexes).is_empty());
    assert!(merged(&alexes, Vec::new()).await.is_empty());
    // Names in another script tell people apart too; names without words only as they are written.
    let cyrillic = [person("person-ivan", "Иван Петров", Some("@shop")), person("person-maria", "Мария Орлова", Some("shop"))];
    assert!(merged(&cyrillic, Vec::new()).await.is_empty());
    let same = [person("person-ivan", "Иван Петров", Some("@shop")), person("person-ivan-2", "ИВАН ПЕТРОВ", Some("shop"))];
    assert_eq!(merged(&same, Vec::new()).await, [group("person-ivan", &["person-ivan-2"])]);
    let wordless = [person("person-fox", "🦊 🦊", Some("@pets")), person("person-bear", "🐻 🐻", Some("pets"))];
    assert!(merged(&wordless, Vec::new()).await.is_empty());
    assert!(merged(&cyrillic, vec![person_merge("cm_ivan", "person-ivan", &["person-maria"])]).await.is_empty());
    // A first name is not the handle of a longer name.
    let sams = [person("person-sam", "Sam", None), person("person-samantha", "Samantha Lee", Some("sam"))];
    assert!(merged(&sams, Vec::new()).await.is_empty());
    // The account "alexdev" (its name, and two unnamed Persons of that handle) is one; it pairs with two different people too, so it joins neither of
    // them.
    let chained = [
        person("person-nguyen", "Alex Nguyen", Some("alexdev")),
        person("person-chen", "Alex Chen", Some("alexdev")),
        person("person-alexdev", "alexdev", None),
        person("person-p1", "person-p1", Some("alexdev")),
        person("person-p2", "person-p2", Some("alexdev")),
    ];
    assert_eq!(person_rule_groups(&chained), [["person-alexdev", "person-p1", "person-p2"]]);
    assert_eq!(merged(&chained, Vec::new()).await, [group("person-alexdev", &["person-p1", "person-p2"])]);
    // A Person merge an earlier rule made between different people is dropped; one of the same person stays.
    let earlier = vec![
        person_merge("cm_bad", "person-alex-nguyen", &["person-alex", "person-alex-chen"]),
        person_merge("cm_ok", "person-jason", &["person-jasonugc"]),
    ];
    alexes.push(person("person-jason", "jason", Some("jasonugc")));
    alexes.push(person("person-jasonugc", "jasonugc", None));
    assert_eq!(merged(&alexes, earlier).await, [group("person-jason", &["person-jasonugc"])]);
}

// Merges from checks

/// a checked pair merges whatever the guards say, as `source: checked`, keeping the checker's choice; an absorbed checked merge stays checked
#[rt::test]
async fn a_checked_pair_merges_whatever_the_guards_say() {
    let c = |id: &str, name: &str, entry_count: usize| plan_concept(id, "Tactic", name, entry_count, None);
    let mut concepts = vec![
        c("tactic-48h", "48-hour account warm-up", 3),
        c("tactic-warm", "Warm up the account for 48 hours before posting", 1),
        c("tactic-x", "Something else", 1),
    ];
    let mut vectors = vec![("tactic-48h", vec(0, 1.0)), ("tactic-warm", vec(0, 0.985)), ("tactic-x", vec(5, 1.0))];
    let plain = plan(&concepts, Some(&vectors), ConceptMergePlanInput::default()).await;
    assert_eq!(plain.merges, [], "the guard refuses it");
    let pair = || {
        vec![CheckedConceptPair {
            a: "tactic-48h".into(),
            b: "tactic-warm".into(),
            similarity: 0.985,
            keep: Some("tactic-warm".into()),
            ..Default::default()
        }]
    };
    let checked = plan(&concepts, Some(&vectors), ConceptMergePlanInput { checked: pair(), ..Default::default() }).await;
    assert_eq!(folded(&checked), [group("tactic-warm", &["tactic-48h"])], "the checker kept the clearer name though the other has more entries");
    assert_eq!((checked.merges[0].similarity, checked.merges[0].source.as_deref()), (0.985, Some("checked")));
    // Re-planned: the same record stays (nothing changes).
    let existing = checked.merges.clone();
    let again = plan(&concepts, Some(&vectors), ConceptMergePlanInput { existing: existing.clone(), checked: pair(), ..Default::default() }).await;
    assert!(!again.changed);
    // Undone: never again, though the check said the same.
    let rejected = vec![rejection(&existing[0].id, "Tactic", &["tactic-warm", "tactic-48h"])];
    let undone = plan(&concepts, Some(&vectors), ConceptMergePlanInput { rejected, checked: pair(), ..Default::default() }).await;
    assert_eq!(undone.merges, []);
    // A checked merge a rule's pair grows: the new group is still checked.
    concepts.push(c("tactic-48h-2", "48 hour account warm-up", 1));
    vectors.push(("tactic-48h-2", vec(0, 0.99)));
    let grown = plan(&concepts, Some(&vectors), ConceptMergePlanInput { existing, ..Default::default() }).await;
    assert_eq!(grown.merges.len(), 1);
    // (the rule's pair joins the checked group)
    let mut ids: Vec<&String> = grown.merges[0].merged.iter().chain([&grown.merges[0].into]).collect();
    ids.sort();
    assert_eq!(ids, ["tactic-48h", "tactic-48h-2", "tactic-warm"]);
    assert_eq!(grown.merges[0].source.as_deref(), Some("checked"));
}

// Candidates

/// What a test varies of [`concept_check_candidates`]'s input.
#[derive(Clone)]
struct Ask {
    concepts: Vec<GraphConcept>,
    vectors: Vec<(&'static str, Rc<[f32]>)>,
    edges: Option<Vec<(&'static str, &'static str)>>,
    bars: ConceptCheckBars,
    rejected: Vec<KnowledgeConceptMergeRejection>,
    checks: Vec<KnowledgeConceptMergeCheck>,
    /// The concept folded into another.
    folded: Option<(&'static str, &'static str)>,
    limit: usize,
}
impl Ask {
    fn new(concepts: Vec<GraphConcept>, vectors: Vec<(&'static str, Rc<[f32]>)>) -> Self {
        Self { concepts, vectors, edges: None, bars: CHECK_BARS, rejected: Vec::new(), checks: Vec::new(), folded: None, limit: 40 }
    }
    async fn found(self) -> Vec<ConceptCheckCandidate> {
        let folded = self.folded;
        concept_check_candidates(ConceptCheckCandidatesInput {
            concepts: self.concepts.into_iter().map(Rc::new).collect(),
            vectors: vector_map(&self.vectors),
            edges: self.edges.map(|edges| links(&edges).into()),
            thresholds: BARS,
            bars: self.bars,
            rejected: self.rejected,
            checks: self.checks,
            canonical: Rc::new(move |id| folded.filter(|(from, _)| *from == id).map_or(id, |(_, into)| into).to_owned()),
            limit: self.limit,
            pause: Some(no_pause()),
        })
        .await
    }
}
fn links(edges: &[(&str, &str)]) -> Vec<Rc<GraphEdge>> {
    let link = |(from, to): &(&str, &str)| GraphEdge {
        edge: KnowledgeEdge { from: (*from).into(), to: (*to).into(), ..Default::default() },
        ..Default::default()
    };
    edges.iter().map(link).map(Rc::new).collect()
}
fn ids(found: &[ConceptCheckCandidate]) -> Vec<(&str, &str)> {
    found.iter().map(|candidate| (candidate.a.id(), candidate.b.id())).collect()
}

/// candidates: a name guard refused them, close enough (higher bar without a shared entry), a word in common; shared entries first; merged, undone and
/// checked pairs left out
#[rt::test]
async fn candidates_are_what_a_name_guard_refused() {
    let concepts = vec![
        concept("tactic-48h", "48-hour account warm-up", &["ke_1"]),
        concept("tactic-warm", "Warm up the account for 48 hours before posting", &["ke_1"]),
        concept("tactic-risk", "Proxy risk check", &["ke_1"]),
        concept("tactic-score", "Check proxy fraud score on IPQualityScore and Scamalytics", &["ke_2"]),
        concept("tactic-score-far", "Check proxy fraud score", &["ke_3"]), // 0.97 to risk, no shared entry: below the bar
        concept("tactic-72", "72-hour trial", &["ke_4"]),
        concept("tactic-7d", "7-day trial", &["ke_4"]), // numbers on both sides: never
        concept("tactic-no", "Do not offer a free trial", &["ke_5"]),
        concept("tactic-yes", "Offer a free trial", &["ke_5"]), // one negates: never
        concept("tactic-no-ads", "Do not offer a free trial on ads", &["ke_11"]),
        concept("tactic-7d-free", "7-day free trial", &["ke_11"]), // one negates, the other alone has a number: never
        typed("aiservice-copilot", "Copilot", &["ke_6"], "AIService"),
        typed("aiservice-sd", "Stable Diffusion", &["ke_6"], "AIService"), // no word in common
        typed("person-a", "jason", &["ke_7"], "Person"),
        typed("person-b", "jason ugc", &["ke_7"], "Person"), // Persons: never asked
        concept("tactic-m1", "Warm up TikTok account daily", &["ke_8"]),
        concept("tactic-m2", "Warm up the TikTok account every day", &["ke_8"]), // merged already
        concept("tactic-r1", "Post daily on TikTok", &["ke_9"]),
        concept("tactic-r2", "Post on TikTok every single day", &["ke_9"]), // undone
        concept("tactic-u1", "Pin the best comment", &["ke_12"]),
        concept("tactic-u2", "Pin the best comment on top", &["ke_12"]), // undone under other ids
        concept("tactic-c1", "Use a landing page", &["ke_10"]),
        concept("tactic-c2", "Landing page for every ad", &["ke_10"]), // checked at these names
    ];
    let vectors = vec![
        ("tactic-48h", vec(0, 1.0)),
        ("tactic-warm", vec(0, 0.985)),
        ("tactic-risk", vec(2, 1.0)),
        ("tactic-score", vec(2, 0.98)),
        ("tactic-score-far", vec_to(2, 0.97, 4)),
        ("tactic-72", vec(5, 1.0)),
        ("tactic-7d", vec(5, 0.99)),
        ("tactic-no", vec(7, 1.0)),
        ("tactic-yes", vec(7, 0.99)),
        ("tactic-no-ads", vec(19, 1.0)),
        ("tactic-7d-free", vec(19, 0.99)),
        ("aiservice-copilot", vec(9, 1.0)),
        ("aiservice-sd", vec(9, 0.99)),
        ("person-a", vec(11, 1.0)),
        ("person-b", vec(11, 0.99)),
        ("tactic-m1", vec(13, 1.0)),
        ("tactic-m2", vec(13, 0.99)),
        ("tactic-r1", vec(15, 1.0)),
        ("tactic-r2", vec(15, 0.99)),
        ("tactic-u1", vec(21, 1.0)),
        ("tactic-u2", vec(21, 0.99)),
        ("tactic-c1", vec(17, 1.0)),
        ("tactic-c2", vec(17, 0.99)),
    ];
    let check = KnowledgeConceptMergeCheck {
        a: "tactic-c1".into(),
        b: "tactic-c2".into(),
        r#type: "Tactic".into(),
        name_a: "Use a landing page".into(),
        name_b: "Landing page for every ad".into(),
        same: false,
        keep: None,
        reason: "r".into(),
        similarity: 0.99,
        checked_at: "t".into(),
        ..Default::default()
    };
    let ask = Ask {
        rejected: vec![
            rejection("cm_r", "Tactic", &["tactic-r1", "tactic-r2"]),
            KnowledgeConceptMergeRejection {
                names: Some(strings(["Pin the best comment", "Pin the best comment on top"])),
                ..rejection("cm_u", "Tactic", &["tactic-old-1", "tactic-old-2"])
            },
        ],
        checks: vec![check],
        folded: Some(("tactic-m2", "tactic-m1")),
        ..Ask::new(concepts, vectors)
    };
    let found = ask.clone().found().await;
    assert_eq!(ids(&found), [("tactic-48h", "tactic-warm"), ("tactic-risk", "tactic-score")]);
    let why: Vec<(bool, ConceptMergeRefusal)> = found.iter().map(|candidate| (candidate.shares_entry, candidate.refusal)).collect();
    assert_eq!(why, [(true, ConceptMergeRefusal::Lexical), (false, ConceptMergeRefusal::Lexical)]);
    assert_eq!(Ask { limit: 1, ..ask.clone() }.found().await.len(), 1, "the cap");
    // The two under new ids, which put them the other way round: the answer still counts, unless it was "same" or of another type.
    let new_id = |id: &str| match id {
        "tactic-c1" => Some("tactic-z"),
        "tactic-c2" => Some("tactic-y"),
        _ => None,
    };
    let mut reissued = ask.clone();
    for concept in &mut reissued.concepts {
        if let Some(id) = new_id(concept.id()) {
            concept.concept.concept_ref.id = id.into();
        }
    }
    for (id, _) in &mut reissued.vectors {
        *id = new_id(id).unwrap_or(id);
    }
    let check = ask.checks[0].clone();
    for (check, asked) in [
        (check.clone(), false),
        (KnowledgeConceptMergeCheck { same: true, ..check.clone() }, true),
        (KnowledgeConceptMergeCheck { r#type: "Product".into(), ..check }, true),
    ] {
        let found = Ask { checks: vec![check], ..reissued.clone() }.found().await;
        assert_eq!(ids(&found).contains(&("tactic-y", "tactic-z")), asked);
    }
    // A concept renamed since its check: asked again.
    let mut renamed = ask;
    renamed.concepts.last_mut().unwrap().concept.concept_ref.name = "Landing page per ad".into();
    assert!(ids(&renamed.found().await).contains(&("tactic-c1", "tactic-c2")));
}

/// candidates: names that nearly coincide are asked about at the lower `alikeNames` bar, with or without a shared entry; an item and the list naming it, or
/// one word in common, are not
#[rt::test]
async fn candidates_whose_names_nearly_coincide() {
    // Live pairs (2026-10-27) below the bar for concepts sharing no entry.
    let concepts = vec![
        concept("tactic-and", "US App Store download and warm-up", &["ke_1"]),
        concept("tactic-plus", "US App Store download plus warm-up", &["ke_2"]), // 6 of 7 words: asked
        concept("tactic-isp-check", "ISP proxy with IPQS/Scamalytics risk check", &["ke_3"]),
        concept("tactic-isp-pass", "ISP proxy that passes IPQS and Scamalytics", &["ke_3"]), // 4 of 8 words, same entry: asked
        concept("tactic-low-risk", "Check the proxy for low risk", &["ke_5"]),               // 3 of 7 words with the risk check (0.97): not
        concept("tactic-tumblr", "Tumblr posts as backlinks", &["ke_6"]),
        concept("tactic-list", "Facebook groups, YouTube community posts, AI pages and Tumblr backlinks", &["ke_7"]), // 3 of 11 words: not
        concept("tactic-proxy-check", "Proxy risk check", &["ke_8"]),
        concept("tactic-proxy-analysis", "Proxy risk analysis", &["ke_9"]), // half their words shared, but only two: not
    ];
    let vectors = vec![
        ("tactic-and", vec(0, 1.0)),
        ("tactic-plus", vec(0, 0.964)),
        ("tactic-isp-check", vec(2, 1.0)),
        ("tactic-isp-pass", vec(2, 0.947)),
        ("tactic-low-risk", vec_to(2, 0.97, 4)),
        ("tactic-tumblr", vec(5, 1.0)),
        ("tactic-list", vec(5, 0.95)),
        ("tactic-proxy-check", vec(7, 1.0)),
        ("tactic-proxy-analysis", vec(7, 0.95)),
    ];
    let ask = Ask::new(concepts, vectors);
    let bars = ConceptCheckBars { alike_names: Some(0.94), ..CHECK_BARS };
    let found = Ask { bars, ..ask.clone() }.found().await;
    assert_eq!(ids(&found), [("tactic-isp-check", "tactic-isp-pass"), ("tactic-and", "tactic-plus")]);
    assert!(ask.found().await.is_empty(), "without the bar: below the one for concepts sharing no entry");
    assert_eq!(E5_SMALL_CONCEPT_CHECK_BARS.alike_names, Some(0.94));
}

fn ipqs(entries: &[&str]) -> GraphConcept {
    let mut ipqs = typed("tool-ipqs", "IPQualityScore", entries, "Tool");
    ipqs.concept.aliases = strings(["IPQS"]);
    ipqs
}

/// anchors: distinctive Tool / Organization / Product concepts a concept links to or names (an alias too); a common one anchors nothing
#[test]
fn anchors_are_the_distinctive_things_a_concept_names() {
    // 40 entries: an anchor is distinctive at ≤ 3 of them (8%).
    let filler: Vec<String> = (0..40).map(|i| format!("ke_f{i}")).collect();
    let filler: Vec<&str> = filler.iter().map(String::as_str).collect();
    let concepts: Vec<Rc<GraphConcept>> = [
        ipqs(&["ke_1", "ke_2"]),
        typed("tool-scam", "Scamalytics", &["ke_1", "ke_2"], "Tool"),
        typed("tool-gmail", "Gmail", &["ke_3", "ke_4"], "Tool"),
        typed("organization-apple", "Apple", &filler, "Organization"), // in every entry: not distinctive
        concept("tactic-a", "Buy a clean ISP proxy with an IPQS/Scamalytics check", &["ke_1"]),
        concept("tactic-b", "Proxy fraud check", &["ke_2"]), // linked, not named
        concept("tactic-c", "Use Gmail only", &["ke_3"]),
        concept("tactic-d", "Sign in with Apple", &["ke_5"]),
    ]
    .map(Rc::new)
    .to_vec();
    let edges = links(&[
        ("tactic-b", "tool-scam"),
        ("tactic-d", "organization-apple"),
        ("tool-gmail", "tool-scam"), // anchors link anchors: each is the other's
    ]);
    let anchors = concept_anchors(&concepts, &edges, &|id| id.to_owned());
    let of = |id: &str| -> Vec<&String> {
        let mut of: Vec<&String> = anchors.get(id).into_iter().flatten().collect();
        of.sort();
        of
    };
    assert_eq!(of("tactic-a"), ["tool-ipqs", "tool-scam"], "named, an alias included");
    assert_eq!(of("tactic-b"), ["tool-scam"], "linked");
    assert_eq!(of("tactic-c"), ["tool-gmail"]);
    assert!(of("tactic-d").is_empty(), "Apple is in too many entries");
    assert_eq!(of("tool-gmail"), ["tool-scam"]);
    assert!(of("tool-ipqs").is_empty(), "never its own anchor");
    // Merged anchors count as one.
    let merged = concept_anchors(&concepts, &edges, &|id| if id == "tool-scam" { "tool-ipqs" } else { id }.to_owned());
    assert_eq!(merged["tactic-a"].iter().collect::<Vec<_>>(), ["tool-ipqs"]);
}

/// candidates: tactics of different entries that share an anchor are asked about at the `anchored` bar (the live IPQS and Gmail groups); a shared entry,
/// one-sided numbers or the anchors themselves are not
#[rt::test]
async fn candidates_that_share_an_anchor() {
    let concepts = vec![
        ipqs(&["ke_1", "ke_2", "ke_3"]),
        typed("tool-scam", "Scamalytics", &["ke_1", "ke_2", "ke_9"], "Tool"),
        typed("tool-gmail", "Gmail", &["ke_4", "ke_5", "ke_6"], "Tool"),
        typed("tool-outlook", "Outlook", &["ke_4", "ke_5"], "Tool"),
        // The live IPQS group (names from the live graph of 2026-10-28, cosines about as close).
        concept("tactic-buy-clean", "Buy a clean ISP proxy with an IPQS/Scamalytics check", &["ke_1"]),
        concept("tactic-passes", "ISP proxy that passes IPQS and Scamalytics", &["ke_2"]),
        concept("tactic-check-ip", "Check IP quality on IPQS/Scamalytics before creating the account", &["ke_3"]),
        concept("tactic-us-vpn", "US VPN with IP check on Scamalytics (<60)", &["ke_9"]), // numbers on one side: not on this path
        // The live Gmail group.
        concept("tactic-only-safe", "Only Gmail is safe", &["ke_4"]),
        concept("tactic-use-only", "Use Gmail only", &["ke_5"]),
        concept("tactic-gmail-tiktok", "Gmail only for TikTok account", &["ke_6"]),
        concept("tactic-strip", "Strip dots for Gmail addresses", &["ke_4", "ke_5", "ke_6"]), // shares an entry with each: the name paths' business
    ];
    let vectors = vec![
        ("tool-ipqs", vec(20, 1.0)),
        ("tool-scam", vec(20, 0.95)), // anchor types: never paired on this path
        ("tool-gmail", vec(22, 1.0)),
        ("tool-outlook", vec(22, 0.97)),
        ("tactic-buy-clean", vec(0, 1.0)),
        ("tactic-passes", vec(0, 0.946)),
        ("tactic-check-ip", vec_to(0, 0.96, 2)),
        ("tactic-us-vpn", vec_to(0, 0.93, 3)),
        ("tactic-only-safe", vec(5, 1.0)),
        ("tactic-use-only", vec(5, 0.957)),
        ("tactic-gmail-tiktok", vec_to(5, 0.955, 7)),
        ("tactic-strip", vec_to(5, 0.95, 8)),
    ];
    let ask = Ask { edges: Some(vec![("tactic-passes", "tool-ipqs")]), ..Ask::new(concepts, vectors) };
    let anchored = ConceptCheckBars { anchored: Some(0.9), ..CHECK_BARS };
    assert!(ask.clone().found().await.is_empty(), "without the bar: none of them is close enough for the name paths");
    let found = Ask { bars: anchored, ..ask.clone() }.found().await;
    let proxies = |candidate: &&ConceptCheckCandidate| ["tactic-buy-clean", "tactic-check-ip", "tactic-passes"].contains(&candidate.a.id());
    let proxies: Vec<ConceptCheckCandidate> = found.iter().filter(proxies).cloned().collect();
    assert_eq!(
        ids(&proxies),
        [("tactic-buy-clean", "tactic-check-ip"), ("tactic-buy-clean", "tactic-passes"), ("tactic-check-ip", "tactic-passes")]
    );
    for pair in &proxies {
        assert_eq!((pair.refusal, &pair.anchors), (ConceptMergeRefusal::Lexical, &Some(strings(["tool-ipqs", "tool-scam"]))));
    }
    let gmail = |candidate: &&ConceptCheckCandidate| candidate.anchors.iter().flatten().any(|anchor| anchor == "tool-gmail");
    let gmail: Vec<ConceptCheckCandidate> = found.iter().filter(gmail).cloned().collect();
    assert_eq!(
        ids(&gmail),
        [("tactic-only-safe", "tactic-use-only"), ("tactic-gmail-tiktok", "tactic-only-safe"), ("tactic-gmail-tiktok", "tactic-use-only")]
    );
    let asked = |id: &str| ids(&found).iter().any(|(a, b)| *a == id || *b == id);
    assert!(!asked("tactic-us-vpn"), "one name has numbers");
    assert!(!asked("tactic-strip"), "a shared entry, below its bar");
    assert!(!found.iter().any(|candidate| candidate.a.concept_type() == "Tool"), "the anchor types themselves");
    // Below the merge bar and past every name guard: still asked (the rule would not merge them).
    let mut plain = Ask { bars: anchored, ..ask };
    plain.concepts =
        vec![plain.concepts[2].clone(), concept("tactic-g1", "Gmail account", &["ke_4"]), concept("tactic-g2", "Gmail accounts", &["ke_5"])];
    plain.vectors.extend([("tactic-g1", vec(10, 1.0)), ("tactic-g2", vec(10, 0.905))]);
    let plain = plain.found().await;
    assert_eq!(ids(&plain), [("tactic-g1", "tactic-g2")]);
    assert_eq!(plain[0].refusal, ConceptMergeRefusal::Similarity);
    assert_eq!(E5_SMALL_CONCEPT_CHECK_BARS.anchored, Some(0.9));
}

// The task and its answers

/// the task shows both concepts with type, aliases, description and an excerpt; the instructions ask for the answer's shape
#[test]
fn the_task_shows_both_concepts() {
    let warm_up = ConceptCheckSide {
        r#type: "Tactic".into(),
        name: "48-hour account warm-up".into(),
        aliases: strings(["48h warm-up"]),
        description: Some("Warm up for 48 hours".into()),
        excerpt: Some(ConceptCheckExcerpt {
            title: "Make any phone hit a US audience".into(),
            text: "warm up the account for 48 hours before posting.".into(),
        }),
    };
    let named = ConceptCheckSide {
        r#type: "Tactic".into(),
        name: "Warm up the account for 48 hours before posting".into(),
        aliases: Vec::new(),
        description: None,
        excerpt: None,
    };
    let input = concept_check_input(&warm_up, &named);
    let a = re!(
        r#"CONCEPT A\n=+\nType: Tactic\nName: 48-hour account warm-up\nAliases: 48h warm-up\nDescription: Warm up for 48 hours\nExcerpt from "Make any phone hit a US audience": warm up"#
    );
    assert!(a.test(&input));
    let b = re!(r"CONCEPT B\n=+\nType: Tactic\nName: Warm up the account for 48 hours before posting\n\nAre A and B the same thing\?");
    assert!(b.test(&input));
    assert!(CONCEPT_CHECK_SYSTEM.contains(r#"{"same": true | false, "keep": "a" | "b", "reason""#));

    let body = "Intro line about phones.\n\n7) Proxy risk check: run it on ipqualityscore and scamalytics, both must read low risk. Then continue.\n\n8) Warm up.";
    let text = "7) Proxy risk check: run it on ipqualityscore and scamalytics, both must read low risk. Then continue. 8) Warm up.";
    assert_eq!(concept_excerpt(body, "Proxy risk check", &[]), ConceptExcerpt { text: text.into(), score: 2.0 });
    let none = concept_excerpt(&"x ".repeat(400), "nothing", &[]);
    assert!(none.text.starts_with("x x") && none.text.ends_with("[…]"), "nothing names it: the opening");
    assert_eq!(none.score, 0.0);
    let emoji = concept_excerpt(&format!("{}😀 and more", "x".repeat(359)), "nothing", &[]);
    assert_eq!(emoji.text, format!("{} […]", "x".repeat(359)), "never half an emoji");
}

/// concept excerpts: the passage naming the concept (name or alias whole, else the largest share of one's words), not the opening
#[test]
fn an_excerpt_is_the_passage_naming_the_concept() {
    let body = [
        "Intro about games and apps in general, nothing specific here.",
        "Guidelines for casual, hardcore, streaming, and gambling apps.",
        "Section 4.7: Mini games, streaming games and emulators must follow every rule.",
        "Later: streaming games again.",
    ]
    .join("\n");
    // The name whole beats a sentence with its words apart; the first such sentence wins.
    assert!(concept_excerpt(&body, "Streaming games", &[]).text.starts_with("Section 4.7: Mini games, streaming games"));
    // An alias whole counts like the name.
    let moved = "Opening.\nThe app directory moved.\nNow called the Plugin Directory since July.";
    let aliased = concept_excerpt(moved, "ChatGPT Plugin Directory", &strings(["Plugin Directory"]));
    assert!(aliased.text.starts_with("Now called the Plugin Directory"));
    assert_eq!(aliased.score, 2.0);
    // No phrase: the share of one name's words (an alias's words do not add to the name's).
    let warm = "Opening.\nWarm the phone.\nWarm up the account for two days before posting.";
    let shared = concept_excerpt(warm, "Account warm-up before posting", &[]);
    assert!(shared.text.starts_with("Warm up the account for two days"), "{}", shared.text);
    assert!(shared.score > 0.0 && shared.score < 2.0);
    // Punctuation and case do not hide a name ("GPT-4" in "(ChatGPT, GPT-4, Gemini)").
    let brands = "Use no brand names.\nDon't keyword-stuff with AI brand names (ChatGPT, GPT-4, Gemini, etc.).";
    assert_eq!(concept_excerpt(brands, "GPT-4", &[]).score, 2.0);
    // Names in other scripts, one that writes no spaces between words too.
    let whole = |text: &str| ConceptExcerpt { text: text.into(), score: 2.0 };
    assert_eq!(concept_excerpt("Вступление.\nЗатем прогрев аккаунта.", "Прогрев аккаунта", &[]), whole("Затем прогрев аккаунта."));
    assert_eq!(concept_excerpt("はじめに\n次に広告を出す", "広告", &[]), whole("次に広告を出す"));
    assert_eq!(concept_excerpt("はじめに\n次にTikTokで広告を出す", "TikTok", &[]), whole("次にTikTokで広告を出す"));
}

/// concept excerpts across entries: the first entries are searched, the best naming one is shown, a tie keeps the earlier
#[rt::test]
async fn excerpts_across_entries() {
    let bodies: HashMap<&str, (&str, &str)> = HashMap::from([
        ("ke_1", ("First", "About warm-ups in general.\nSome other text.")),
        ("ke_2", ("Second", "Opening.\nWarm up the account for 48 hours before posting, every time.")),
        ("ke_3", ("Third", "Warm up the account for 48 hours before posting.")),
        ("ke_4", ("Fourth", "Nothing.")),
    ]);
    let read: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = read.clone();
    let entry: ConceptEntryReader = Rc::new(move |id| {
        seen.borrow_mut().push(id.to_owned());
        let found = bodies.get(id).map(|(title, body)| ConceptEntryText { title: (*title).into(), body: (*body).into() });
        Box::pin(async move { Ok(found) })
    });
    const NAME: &str = "Warm up the account for 48 hours before posting";
    let found = concept_excerpt_for(NAME, &[], &strings(["ke_1", "ke_2", "ke_3", "ke_4"]), &entry).await;
    let text = "Warm up the account for 48 hours before posting, every time.".to_owned();
    assert_eq!(found, Some(ConceptEntryExcerpt { title: "Second".into(), text, score: 2.0 }));
    assert_eq!(read.take(), ["ke_1", "ke_2"], "a whole name ends the search");
    let weak = concept_excerpt_for("Account warm-up", &[], &strings(["ke_4", "ke_1", "ke_9", "ke_4"]), &entry).await;
    assert_eq!(weak.unwrap().title, "First", "the first entry with the best share");
    assert_eq!(read.borrow().len(), CONCEPT_CHECK_EXCERPT_ENTRIES, "at most the first few entries");
    assert_eq!(concept_excerpt_for("x", &[], &strings(["ke_9"]), &entry).await, None);
}

/// answers: exactly {same, keep, reason}; anything else (bad JSON too) is refused
#[test]
fn answers_are_validated() {
    assert_eq!(validate_concept_check_answer(&json!({ "same": true, "keep": "a", "reason": "Same warm-up." })), None);
    for bad in [
        json!(null),
        json!([]),
        json!("yes"),
        json!({ "same": "true", "keep": "a", "reason": "x" }),
        json!({ "same": true, "keep": "c", "reason": "x" }),
        json!({ "same": true, "keep": "a" }),
        json!({ "same": true, "keep": "a", "reason": " " }),
        json!({ "same": true, "keep": "a", "reason": "x".repeat(301) }),
        json!({ "same": true, "keep": "a", "reason": "x", "confidence": 1 }),
    ] {
        assert!(validate_concept_check_answer(&bad).is_some(), "{bad}");
    }
    assert_eq!(
        parse_concept_check_answer(r#"{"same": false, "keep": "b", "reason": " Different durations. "}"#),
        Some(ConceptCheckAnswer { same: false, keep: ConceptCheckKeep::B, reason: "Different durations.".into() })
    );
    assert_eq!(parse_concept_check_answer("{same: true}"), None);
    assert_eq!(parse_concept_check_answer(r#"{"same": true}"#), None);
}

// The source over KnowledgeConceptMerges

const E1: &str = "ke_aaaaaaaaaaaa";
const E2: &str = "ke_bbbbbbbbbbbb";
const COLL: &str = "kc_aaaaaaaaaa";

/// Concept vectors by name: what the text starts with decides.
struct NamedEmbedder(Vec<(&'static str, Rc<[f32]>)>);
#[async_trait(?Send)]
impl KnowledgeEmbedder for NamedEmbedder {
    fn model_id(&self) -> &str {
        "fake/concepts"
    }
    fn dimensions(&self) -> usize {
        DIMS
    }
    fn thresholds(&self) -> KnowledgeVectorThresholds {
        KnowledgeVectorThresholds { minimum: 0.2, good: 0.4, strong: 0.6, duplicate: 0.95 }
    }
    async fn embed(&self, texts: &[String], _kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
        let vector = |text: &String| {
            let named = self.0.iter().find(|(name, _)| text.contains(&format!(": {name}.")) || text.ends_with(&format!(": {name}")));
            named.map_or_else(|| vec(DIMS - 1, 1.0), |(_, vector)| vector.clone())
        };
        Ok(texts.iter().map(vector).collect())
    }
}

struct Harness {
    graph: Rc<KnowledgeGraph>,
    merges: Rc<KnowledgeConceptMerges>,
    source: ConceptMergeCheckSource,
    nodes: Vec<Value>,
    all: KnowledgeScope,
    dir: TempDir,
}
impl Harness {
    fn new() -> Self {
        let dir = temp_dir("kg-concept-checks-");
        let store = FakeStore::new();
        store.collection(COLL, "C");
        let body = "Make any phone hit a US audience. Warm up the account for 48 hours before posting, scroll a few times a day.";
        store.put(E1, body, &[COLL], |meta| meta.title = "US TikTok phone".into(), true);
        store.put(E2, "Proxy risk check on ipqs.", &[COLL], |meta| meta.title = "Proxies".into(), true);
        let graph = graph_over(&store);
        let embedder = NamedEmbedder(vec![
            ("48-hour account warm-up", vec(0, 1.0)),
            ("Warm up the account for 48 hours before posting", vec(0, 0.985)),
            ("Proxy risk check", vec(2, 1.0)),
            ("Check proxy fraud score", vec(2, 0.98)),
            ("Check the proxy fraud score", vec(2, 0.98)),
            ("jason", vec(4, 1.0)),
            ("jasonugc", vec(6, 1.0)),
        ]);
        let clock = Cell::new(date::parse("2026-10-27T12:00:00.000Z") as i64);
        let merges = KnowledgeConceptMerges::new(KnowledgeConceptMergesOptions {
            graph: graph.clone(),
            embedders: FakeEmbedderSource::new(Some(Rc::new(embedder))),
            path: dir.join("concept-merges.json"),
            vectors_dir: path::join(&[dir.path(), "index", "concepts"]),
            logger: Some(silent_logger()),
            now: Some(Rc::new(move || {
                clock.set(clock.get() + 1000);
                clock.get()
            })),
            thresholds: Some(Rc::new(|_| Some(BARS))),
            pause: Some(no_pause()),
        });
        let entry: ConceptEntryReader = Rc::new(move |id| {
            let (store, id) = (store.clone(), id.to_owned());
            Box::pin(async move {
                let Some(meta) = store.get_meta(&id) else { return Ok(None) };
                let body = store.get_entry(&id).await?.map(|entry| entry.body).unwrap_or_default();
                Ok(Some(ConceptEntryText { title: meta.title.clone(), body }))
            })
        });
        let source = ConceptMergeCheckSource::new(ConceptMergeCheckSourceOptions {
            merges: merges.clone(),
            entry,
            bars: Some(Rc::new(|_| Some(CHECK_BARS))),
            limit: None,
            now: Some(Rc::new(|| date::parse("2026-10-27T13:00:00.000Z") as i64)),
            pause: Some(no_pause()),
        });
        let handle = json!({ "type": "Person", "attributes": { "handle": { "value": "jasonugc", "confidence": 0.9 } } });
        let nodes = vec![
            node("tactic-48h", "48-hour account warm-up", &files(&[E1]), json!({})),
            node("tactic-warm", "Warm up the account for 48 hours before posting", &files(&[E1]), json!({})),
            node("tactic-risk", "Proxy risk check", &files(&[E2]), json!({})),
            node("tactic-score", "Check proxy fraud score", &files(&[E1]), json!({})),
            node("person-jason", "jason", &files(&[E1]), handle),
            node("person-jasonugc", "jasonugc", &files(&[E2]), json!({ "type": "Person" })),
        ];
        Self { graph, merges, source, nodes, all: knowledge_scope(&KnowledgeVisibility::All, [COLL], None), dir }
    }
    async fn load(&self) {
        load_graph(&self.graph, &self.nodes, &[]).await.unwrap();
        self.merges.idle().await;
    }
    async fn tasks(&self) -> Vec<KnowledgeRoundTask> {
        self.source.tasks(KnowledgeRoundTaskOptions::default()).await.unwrap()
    }
    fn canonical(&self, id: &str) -> String {
        self.graph.canonical_concept_id(id)
    }
    async fn record(&self, payload: &Value, answer: Value) {
        self.source.record(payload, &json::stringify(&answer)).await.unwrap();
    }
}
fn labels(tasks: &[KnowledgeRoundTask]) -> Vec<&str> {
    tasks.iter().map(|task| task.label.as_str()).collect()
}

/// the source: tasks once planning is done, a 'same' answer merges (checked), a 'different' one is remembered, undo never asks again
#[rt::test]
async fn the_source_asks_merges_and_remembers() {
    let mut h = Harness::new();
    let planned = Rc::new(Cell::new(0));
    let counted = planned.clone();
    h.source.on_work(Rc::new(move || counted.set(counted.get() + 1))).expect("the source says when it has work");
    h.merges.start().await;
    assert!(h.tasks().await.is_empty(), "no vectors yet: nothing to ask");
    h.load().await;
    assert!(planned.get() >= 1, "planning announced work");
    // The Person rule merged jason and jasonugc on its own.
    assert_eq!(h.canonical("person-jasonugc"), h.canonical("person-jason"));

    let tasks = h.tasks().await;
    let (warm, risk) = (format!("{CONCEPT_CHECK_STEP} tactic-48h tactic-warm"), format!("{CONCEPT_CHECK_STEP} tactic-risk tactic-score"));
    assert_eq!(labels(&tasks), [&warm, &risk]);
    let shown = re!(
        r#"Name: 48-hour account warm-up\nExcerpt from "US TikTok phone": Warm up the account for 48 hours before posting, scroll a few times a day\."#
    );
    assert!(shown.test(&tasks[0].user), "{}", tasks[0].user);
    assert_eq!(tasks[0].system, CONCEPT_CHECK_SYSTEM);
    assert_eq!(tasks[0].payload["inputVersion"], CONCEPT_CHECK_INPUT_VERSION);
    // A pair rounds gave up on is skipped, and the next one takes its place under the cap.
    let one = ConceptMergeCheckSource::new(ConceptMergeCheckSourceOptions {
        merges: h.merges.clone(),
        entry: Rc::new(|_| Box::pin(async { Ok(None) })),
        bars: Some(Rc::new(|_| Some(CHECK_BARS))),
        limit: Some(1),
        now: None,
        pause: Some(no_pause()),
    });
    assert_eq!(labels(&one.tasks(KnowledgeRoundTaskOptions::default()).await.unwrap()), [&warm]);
    let given_up = warm.clone();
    let skip = KnowledgeRoundTaskOptions { skip: Some(Rc::new(move |task| task.label == given_up)) };
    assert_eq!(labels(&one.tasks(skip).await.unwrap()), [&risk]);

    let payload = &tasks[0].payload;
    assert_eq!(h.source.validate(&json!({ "same": true, "keep": "b", "reason": "Same." }), payload), None);
    assert!(h.source.validate(&json!({ "same": "yes" }), payload).is_some());
    h.record(payload, json!({ "same": true, "keep": "b", "reason": "Same 48-hour warm-up." })).await;
    h.record(&tasks[1].payload, json!({ "same": false, "keep": "b", "reason": "A check vs one way to do it." })).await;
    h.merges.idle().await;
    let listed = h.merges.list(&h.all);
    let merge = listed.iter().find(|merge| merge.into.id == "tactic-warm").unwrap_or_else(|| panic!("{listed:?}"));
    assert_eq!(merge.source, Some(KnowledgeConceptMergeSource::Checked));
    assert_eq!(merge.merged.iter().map(|concept| concept.id.as_str()).collect::<Vec<_>>(), ["tactic-48h"]);
    assert_eq!(h.merges.count(), 2, "the checked merge and the Person rule's");
    let file = json::parse(&fs::read_file_to_string(&h.dir.join("concept-merges.json")).await.unwrap()).unwrap();
    let checks: Vec<Value> =
        file["checks"].as_array().unwrap().iter().map(|c| json!([c["a"], c["b"], c["same"], c["keep"], c["inputVersion"]])).collect();
    assert_eq!(
        checks,
        [
            json!(["tactic-48h", "tactic-warm", true, "tactic-warm", CONCEPT_CHECK_INPUT_VERSION]),
            json!(["tactic-risk", "tactic-score", false, "tactic-score", CONCEPT_CHECK_INPUT_VERSION]),
        ]
    );
    assert!(h.tasks().await.is_empty(), "both pairs answered: nothing asked again");

    // Undone like any merge: apart, and never asked or merged again.
    assert!(h.merges.undo(&merge.id, &h.all).await.unwrap());
    assert_ne!(h.canonical("tactic-48h"), h.canonical("tactic-warm"));
    h.load().await;
    assert_ne!(h.canonical("tactic-48h"), h.canonical("tactic-warm"));
    assert!(h.tasks().await.is_empty());
    // A concept renamed (same id) is asked about again.
    h.nodes[3] = node("tactic-score", "Check the proxy fraud score", &files(&[E1]), json!({}));
    h.load().await;
    assert_eq!(labels(&h.tasks().await), [&risk]);
    h.merges.stop().await;
}

/// record ignores an answer that does not validate or a payload it did not write
#[rt::test]
async fn record_ignores_what_does_not_validate() {
    let h = Harness::new();
    h.merges.start().await;
    h.load().await;
    let tasks = h.tasks().await;
    h.source.record(&tasks[0].payload, "not json").await.unwrap();
    h.record(&json!({ "nope": true }), json!({ "same": true, "keep": "a", "reason": "x" })).await;
    h.merges.idle().await;
    assert_eq!(h.tasks().await.len(), 2, "nothing recorded");
    h.merges.stop().await;
}
