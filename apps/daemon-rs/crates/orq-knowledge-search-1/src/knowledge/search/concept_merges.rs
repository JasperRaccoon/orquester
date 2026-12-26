//! Port of apps/daemon/src/knowledge/search/concept-merges.ts
//!
//! Automatic concept merges (phase 2 spec docs/superpowers/specs/2026-10-27-knowledge-phase2-cross-graph-design.md, "C — Concept merges"): myKG often
//! extracts one thing under several names. Concepts of the same type whose vectors ([`ConceptVectors`]) are close AND whose names pass the guards below are
//! merged into one; the merges live in `concept-merges.json`, an overlay the graph re-applies at every load (`KnowledgeGraph::set_concept_merges`), since
//! myKG rewrites its output on every run.
//!
//! - the rule: [`concept_merge_refusal`] (type, similarity, lexical guard, numbers, negation, lists, Person) and [`plan_concept_merges`] (transitive per
//!   type, the kept concept), plus the deterministic Person rule ([`person_rule_groups`]: the same handle, or a handle written out as another Person's name;
//!   never two different full names, never chained) and the pairs LLM checks confirmed (`concept_merge_checks.rs`; merges `source: "checked"`, the answers
//!   kept in the file's `checks`);
//! - the file: read tolerant (`parse_knowledge_concept_merges_file`), written atomically;
//! - [`KnowledgeConceptMerges`]: plans after every complete vector computation, applies the overlay, lists and undoes merges (an undone merge is never made
//!   again), and answers similar concepts for concept details.
use super::concept_merge_checks::ConceptCheckMerges;
use super::concept_vectors::{ConceptPause, ConceptVectorMap, ConceptVectorSet, ConceptVectors};
use super::graph::{GraphConcept, GraphEdge, KnowledgeGraph, SimilarConceptHit};
use super::visibility::KnowledgeScope;
use async_trait::async_trait;
use indexmap::IndexSet;
use orq_api_5::api_pkg::{KnowledgeConcept, KnowledgeConceptMerge, KnowledgeConceptRef};
use orq_config_3::config_pkg::{KnowledgeConceptMergeCheck, KnowledgeConceptMergeRecord, KnowledgeConceptMergeRejection};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedderSource;
use rt::Result;
use rt::events::Subscription;
use std::borrow::Borrow;
use std::rc::{Rc, Weak};

// Thresholds

/// A model's cosine bars for concept vectors (not entry chunks: names score differently).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ConceptMergeThresholds {
    /// Auto-merge bar (the name guards must hold too).
    pub merge: f64,
    /// Listed as a similar concept (when not merged with it).
    pub similar: f64,
    /// The bar for a concept whose name holds every word of the other's ([`concept_backs`]); `None`: `similar`.
    pub contained: Option<f64>,
}

/// multilingual-e5-small, calibrated on the live graph of 2026-10-27 (4,161 concepts, 34 types) with concept texts as `concept_embedding_text` builds them:
///
/// - e5 squeezes concept texts of one type together: 845k same-type pairs score ≥ 0.85 and 40k ≥ 0.90, and cosine alone cannot tell a duplicate from a
///   sibling ("Toyota" ~ "Tabari" 0.994, "Opt-in visitor-to-trial" ~ "Opt-out visitor-to-trial" 0.979, "Guideline 4.7.4" ~ "4.7.5" 0.985). So the name guards
///   ([`concept_merge_refusal`]) do most of the work, and cosine only has to keep same-worded but differently-meant names apart.
/// - Of the pairs passing every guard, everything ≥ 0.91 read as the same thing (175 pairs); below it the first wrong ones appear ("sign_in_with_apple
///   package" (a Tool) ~ "Sign in with Apple" 0.904). → `merge` 0.91: 118 merges folding 153 concepts.
/// - Nearest same-type neighbours stay on topic down to about 0.93 and drift below it. → `similar` 0.93 (3 concepts in 5 have one or more). It is above
///   `merge` because a merge also needs the name guards: a similar concept is any unmerged one at or above it.
/// - Backing (claims on different entries with the same numbers and negations): of the 105 pairs where one name holds every word (3 or more) of the other,
///   all read as the same claim, a part of it or a restatement down to 0.859 → `contained` 0.85. Cosine alone is no backing, even at `similar`: "Allow
///   OAI-SearchBot" ~ "Block OAI-SearchBot" 0.934; hence the name rules of [`concept_backs`].
pub const E5_SMALL_CONCEPT_THRESHOLDS: ConceptMergeThresholds = ConceptMergeThresholds { merge: 0.91, similar: 0.93, contained: Some(0.85) };

/// The bars of a calibrated model; another model's vectors make no merges and no similar concepts.
pub fn concept_thresholds_for(model_id: &str) -> Option<ConceptMergeThresholds> {
    (model_id == EMBEDDING_MODEL_ID).then_some(E5_SMALL_CONCEPT_THRESHOLDS)
}

// The rule

/// A name's normalized words: lower case, no accents or glue words, a plural "s" dropped.
pub fn concept_name_tokens(name: &str) -> IndexSet<String> {
    todo!()
}

/// The numbers and item marks in a name: "48-hour" → 48, "Guideline 3.1.2" → 3.1.2, "2.4.5(iii)" → 2.4.5 and (iii), "App Completeness (b)" → (b).
pub fn concept_name_numbers(name: &str) -> IndexSet<String> {
    todo!()
}

/// The negating words of a name ("Do not offer a free trial" → not).
pub fn concept_name_negations(name: &str) -> IndexSet<String> {
    todo!()
}

rt::string_enum! {
    /// The guard that keeps two concepts apart ([`concept_merge_refusal`]).
    pub enum ConceptMergeRefusal {
        Type = "type",
        Similarity = "similarity",
        Lexical = "lexical",
        Numbers = "numbers",
        Negation = "negation",
        List = "list",
        Person = "person",
    }
}

/// TS `{ type: string; name: string }`: what the name rules read of a concept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConceptLabel<'a> {
    pub r#type: &'a str,
    pub name: &'a str,
}
/// `(type, name)`.
impl<'a> From<(&'a str, &'a str)> for ConceptLabel<'a> {
    fn from((r#type, name): (&'a str, &'a str)) -> Self {
        Self { r#type, name }
    }
}
impl<'a> From<&'a PlanConcept> for ConceptLabel<'a> {
    fn from(concept: &'a PlanConcept) -> Self {
        Self { r#type: &concept.r#type, name: &concept.name }
    }
}
impl<'a> From<&'a KnowledgeConceptRef> for ConceptLabel<'a> {
    fn from(concept: &'a KnowledgeConceptRef) -> Self {
        Self { r#type: &concept.r#type, name: &concept.name }
    }
}
impl<'a> From<&'a KnowledgeConcept> for ConceptLabel<'a> {
    fn from(concept: &'a KnowledgeConcept) -> Self {
        (&concept.concept_ref).into()
    }
}
impl<'a> From<&'a GraphConcept> for ConceptLabel<'a> {
    fn from(concept: &'a GraphConcept) -> Self {
        (&concept.concept).into()
    }
}

/// Why two concepts must not be merged automatically, or `None` when they may (phase 2 spec, "Auto-merge rule"): same type; cosine ≥ `merge`; the lexical
/// guard; the same numbers; the same negations; both or neither a list; never two Persons unless their names are equal after normalization.
pub fn concept_merge_refusal<'a, 'b>(
    a: impl Into<ConceptLabel<'a>>,
    b: impl Into<ConceptLabel<'b>>,
    similarity: f64,
    thresholds: &ConceptMergeThresholds,
) -> Option<ConceptMergeRefusal> {
    todo!()
}

/// A name word on more than this share of all concept names ("us", "tiktok", "account", "trial", "free", "per", "user": 1% of the live graph's 3,103 names is
/// 31) says little about which claim a name makes: it does not count towards the two telling words of a substantial overlap ([`concept_backs`]).
pub const BACKS_COMMON_WORD_SHARE: f64 = 0.01;

/// The words of more than [`BACKS_COMMON_WORD_SHARE`] of `names`, and of more than 3 ([`concept_name_tokens`], numbers aside).
pub fn common_name_words(names: impl IntoIterator<Item = impl AsRef<str>>) -> IndexSet<String> {
    todo!()
}

/// Whether one concept backs the other: another entry linking it says the same thing (insights' single-source claims and an entry's novelty count it). Same
/// type, the same numbers and negations, and, not a one-word swap ("Allow OAI-SearchBot" ~ "Block OAI-SearchBot"), either one name holds every word (three or
/// more) of the other at cosine ≥ `contained`; or one substantially contains the other (60% of the shorter name's words, two of them telling: not in
/// `common`) at ≥ 0.9; or they share two words at ≥ 0.965; or cosine ≥ `similar` with half their words shared. Looser than a merge: a restatement or a part
/// of a claim backs it. `common`: [`common_name_words`]; an empty set for none.
pub fn concept_backs<'a, 'b>(
    a: impl Into<ConceptLabel<'a>>,
    b: impl Into<ConceptLabel<'b>>,
    similarity: f64,
    thresholds: &ConceptMergeThresholds,
    common: &IndexSet<String>,
) -> bool {
    todo!()
}

/// Claim types a part of a compound claim may be backed by ([`compound_backing`]).
pub const COMPOUND_PART_TYPES: &[&str] = &["Tactic", "Rule", "Guideline", "Result", "Metric"];

/// A claim name's parts, when it lists several steps ("Buy a used iPhone 12 (~$50), factory reset it and take the SIM out" → "Buy a used iPhone 12 (~$50)",
/// "factory reset it", "take the SIM out"): split at commas, semicolons and "and" / "then" / "plus" outside parentheses. One part: not compound.
pub fn compound_parts(name: &str) -> Vec<String> {
    todo!()
}

/// A concept that may back a compound claim's step ([`compound_backing`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompoundBackingCandidate {
    pub id: String,
    pub r#type: String,
    pub name: String,
    pub entry_ids: Vec<String>,
    /// Its cosine to the compound.
    pub similarity: f64,
}

/// The concepts that back a compound claim's main steps (its [`compound_parts`] of two words or more), or none unless two or more such parts are backed,
/// holding half of its words: "Buy a used iPhone 12 (~$50), factory reset it and take the SIM out" is said elsewhere as "Buy a used iPhone for the US TikTok
/// account" and "Factory reset the iPhone". A part is backed by a claim concept of `others` (any claim type, on an entry the compound is not on, at cosine ≥
/// `minimum` to the compound) that holds every telling word of it (one at least; not in `common`) and two thirds of its words, and states no number the part
/// does not ("Post 3x/day on 5 accounts" backs no "Post twice a day"; a backer without numbers backs the step, not its figure).
pub fn compound_backing(name: &str, entry_ids: &[String], others: &[CompoundBackingCandidate], minimum: f64, common: &IndexSet<String>) -> Vec<String> {
    todo!()
}

// Planning

/// A concept as the planner sees it (myKG's, before any merge).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanConcept {
    pub id: String,
    pub r#type: String,
    pub name: String,
    /// Entries it came from.
    pub entry_count: usize,
    /// A Person's `handle` attribute ([`person_rule_pair`]).
    pub handle: Option<String>,
}

/// A pair an LLM check found to be one thing (`concept_merge_checks.rs`): merged like a rule's pair.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckedConceptPair {
    pub a: String,
    pub b: String,
    pub similarity: f64,
    /// The concept the checker would keep; honoured when the merge is just these two.
    pub keep: Option<String>,
    /// The concepts' type and names when checked: a pair whose ids the graph no longer has (myKG named them anew in a later run) is found again by type and
    /// name, so a confirmed merge is not lost.
    pub r#type: Option<String>,
    pub name_a: Option<String>,
    pub name_b: Option<String>,
}

/// A handle as compared: trimmed, no leading "@", lower case (handles are case-insensitive); `None` unless it is one word of letters, digits, "_", "." or "-"
/// of 3+ characters. Punctuation stays: "danielhangan_" and "danielhangan" are different accounts.
pub fn person_handle(value: Option<&str>) -> Option<String> {
    todo!()
}

/// The Person rule for two Persons (deterministic, no LLM): the same handle ("@jasonugc" and "JasonUGC"), or one's handle written out as the other's name
/// ("jason", handle jasonugc, and a Person named "jasonugc"). Never two Persons whose full names (two words or more) differ: "Alex Nguyen" (@alex) and "Alex
/// Chen" (handle alex) share a handle on different platforms. A first name is never a handle: "Sam" is not "Samantha Lee" (handle sam).
pub fn person_rule_pair(x: &PlanConcept, y: &PlanConcept) -> bool {
    todo!()
}

/// The Person rule's pairs ([`person_rule_pair`]) as concept ids, each once, in a stable order.
pub fn person_handle_pairs(concepts: &[PlanConcept]) -> Vec<(String, String)> {
    todo!()
}

/// The merges the Person rule makes, without chaining: Persons that pair with exactly the same Persons (each other included) are one group, so every two in a
/// group are a pair of the rule. Persons its pairs connect form one group when every two of them pair; otherwise only the ones that cannot be told apart are
/// merged: two unnamed Persons with one handle merge, while "alexdev" pairing with both "Alex Nguyen" and "Alex Chen" (who do not pair) joins neither. Sorted
/// ids, in a stable order.
pub fn person_rule_groups(concepts: &[PlanConcept]) -> Vec<Vec<String>> {
    todo!()
}

#[derive(Clone, Default)]
pub struct ConceptMergePlanInput {
    pub concepts: Vec<PlanConcept>,
    /// Concept id → L2-normalized vector; concepts without one are never merged anew.
    pub vectors: ConceptVectorMap,
    pub thresholds: ConceptMergeThresholds,
    /// The merges made so far (kept: their concepts stay together).
    pub existing: Vec<KnowledgeConceptMergeRecord>,
    /// Undone merges: no two concepts of one are merged again.
    pub rejected: Vec<KnowledgeConceptMergeRejection>,
    /// Pairs LLM checks confirmed (merged with `source: "checked"`, whatever the name guards say).
    pub checked: Vec<CheckedConceptPair>,
    /// ISO date-time.
    pub now: String,
    /// Awaited every few hundred rows of comparisons.
    pub pause: Option<ConceptPause>,
}

/// What [`plan_concept_merges`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptMergePlan {
    pub merges: Vec<KnowledgeConceptMergeRecord>,
    /// Whether the list differs from `existing`.
    pub changed: bool,
}

/// The merge id of a set of concepts: stable, so re-planning the same merge keeps its id.
pub fn concept_merge_id(r#type: &str, concept_ids: &[String]) -> String {
    todo!()
}

/// The concept a merge keeps: the most entries, then the shortest name, then the smallest id. `None` for no concepts.
pub fn kept_concept<T: Borrow<PlanConcept>>(concepts: &[T]) -> Option<&T> {
    todo!()
}

/// The merges after a planning pass: every existing merge stays (its concepts that exist are seeded together), and same-type pairs that pass
/// [`concept_merge_refusal`] join them, closest first, transitively (union-find), except across an undone merge. A group equal to an existing merge keeps that
/// record; a new or grown group becomes a new record (replacing the merges it absorbed) with the kept concept of [`kept_concept`] and the lowest similarity
/// that joined it. Merges whose concepts are gone are kept as they are.
///
/// Beside the cosine pairs: the Person rule's groups ([`person_rule_groups`]) and the pairs LLM checks confirmed (`checked`) join groups first, never across an
/// undone merge. Persons join a group only when every two of it are one person (the same name, or a pair of the Person rule), and an earlier Person merge (not
/// a checked one) that is no longer so is dropped. A new group one of them joined is `source: "checked"` when a checked pair (or a checked merge it absorbed) is
/// in it; a group of exactly one checked pair keeps the concept the checker chose.
pub async fn plan_concept_merges(input: ConceptMergePlanInput) -> ConceptMergePlan {
    todo!()
}

// The service part

/// Options of [`KnowledgeConceptMerges::new`].
#[derive(Clone)]
pub struct KnowledgeConceptMergesOptions {
    pub graph: Rc<KnowledgeGraph>,
    pub embedders: Rc<dyn KnowledgeEmbedderSource>,
    /// `knowledge_concept_merges_path(appdir)`.
    pub path: String,
    /// `<knowledge_index_dir(appdir)>/concepts`: the concept vector cache.
    pub vectors_dir: String,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
    /// Milliseconds since the epoch; `rt::time::now_ms` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// The bars of a model (tests); default [`concept_thresholds_for`].
    pub thresholds: Option<Rc<dyn Fn(&str) -> Option<ConceptMergeThresholds>>>,
    /// Awaited between embedding batches and planning rows.
    pub pause: Option<ConceptPause>,
}

/// What the LLM concept checks (`concept_merge_checks.rs`) choose candidates from ([`KnowledgeConceptMerges::check_state`]).
#[derive(Clone)]
pub struct ConceptCheckState {
    /// myKG's concepts (before the overlay).
    pub concepts: Rc<[Rc<GraphConcept>]>,
    /// myKG's edges (before the overlay): what the checks' neighbour anchors come from.
    pub edges: Option<Rc<[Rc<GraphEdge>]>>,
    pub set: Rc<ConceptVectorSet>,
    pub thresholds: ConceptMergeThresholds,
    pub rejected: Vec<KnowledgeConceptMergeRejection>,
    pub checks: Vec<KnowledgeConceptMergeCheck>,
    pub canonical: Rc<dyn Fn(&str) -> String>,
}

/// Concept merges on one knowledge base: reads `concept-merges.json` and applies it to the graph before the first load ([`Self::start`]), follows every load
/// with concept vectors, plans merges once they are complete, and serves the merges routes and similar concepts. Every change of the merges in effect re-applies
/// the overlay (the graph revision moves) and calls the [`Self::on_change`] listeners.
///
/// Changes of the file run one after another, and finish even when the caller drops the future once it was polled.
pub struct KnowledgeConceptMerges {
    pub vectors: Rc<ConceptVectors>,
    graph: Rc<KnowledgeGraph>,
    path: String,
    logger: Rc<dyn KnowledgeLogger>,
    now: Rc<dyn Fn() -> i64>,
    thresholds_of: Rc<dyn Fn(&str) -> Option<ConceptMergeThresholds>>,
    pause: Option<ConceptPause>,
    this: Weak<Self>,
}
impl KnowledgeConceptMerges {
    pub fn new(options: KnowledgeConceptMergesOptions) -> Rc<Self> {
        todo!()
    }
    /// Read the file and apply it; then follow graph loads. Never fails. Call before the graph's first load.
    pub async fn start(&self) {
        todo!()
    }
    pub async fn stop(&self) {
        todo!()
    }
    /// Resolves once vectors and planning have settled (tests).
    pub async fn idle(&self) {
        todo!()
    }
    /// Called when planning changed the merges in effect (the graph revision moved); an undo is announced by its route.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// Called after every planning pass over a complete set of vectors (whether or not the merges changed): the LLM concept checks may have new candidates.
    pub fn on_planned(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// What the LLM concept checks choose candidates from: myKG's concepts, their vectors from a calibrated model, the undone merges and the checks so far;
    /// `None` until the vectors are complete, or while the file is a newer build's.
    pub fn check_state(&self) -> Option<ConceptCheckState> {
        todo!()
    }
    /// Records an LLM check of two concepts (replacing an earlier one of the pair) and plans again: a pair found to be one thing becomes a merge (`source:
    /// "checked"`). Undone like any merge.
    pub async fn record_check(&self, check: KnowledgeConceptMergeCheck) -> Result<()> {
        todo!()
    }
    /// Merges in effect on the current graph.
    pub fn count(&self) -> usize {
        todo!()
    }
    /// `GET knowledge_routes::concept_merges`: the merges whose concepts the scope can see, newest first.
    pub fn list(&self, scope: &KnowledgeScope) -> Vec<KnowledgeConceptMerge> {
        todo!()
    }
    /// `DELETE knowledge_routes::concept_merge(id)`: undo a merge the scope can see and never make it again. False when there is no such merge in effect for the
    /// scope.
    pub async fn undo(&self, id: &str, scope: &KnowledgeScope) -> Result<bool> {
        todo!()
    }
    /// The cosine of two concepts' vectors from a calibrated model; `None` until those are complete, or when either has none.
    pub fn similarity(&self, a: &str, b: &str) -> Option<f64> {
        todo!()
    }
    /// Same-type concepts of the current graph close to `concept_id` (≥ `similar`, not merged with it), best first, by its own vector; none until vectors from
    /// a calibrated model are complete.
    pub fn similar(&self, concept_id: &str) -> Vec<SimilarConceptHit> {
        todo!()
    }
    /// The concepts of the current graph that back `concept_id` ([`concept_backs`]; for a compound claim nothing backs whole, those that back its main steps:
    /// [`compound_backing`]), as the ids the graph goes by (merged ones under the concept they were merged into), never itself; none until vectors from a
    /// calibrated model are complete. Remembered per vectors, load and merges.
    pub fn backing(&self, concept_id: &str) -> Rc<[String]> {
        todo!()
    }
}
#[async_trait(?Send)]
impl ConceptCheckMerges for KnowledgeConceptMerges {
    fn check_state(&self) -> Option<ConceptCheckState> {
        KnowledgeConceptMerges::check_state(self)
    }
    async fn record_check(&self, check: KnowledgeConceptMergeCheck) -> Result<()> {
        KnowledgeConceptMerges::record_check(self, check).await
    }
    fn on_planned(&self, listener: Rc<dyn Fn()>) -> Subscription {
        KnowledgeConceptMerges::on_planned(self, listener)
    }
}
