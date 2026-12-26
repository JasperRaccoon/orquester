//! Port of apps/daemon/src/knowledge/search/concept-merge-checks.ts
//!
//! LLM-confirmed concept merges: same-type concepts that are almost certainly one thing to the embedder but that the automatic rule's name guards
//! refused ("48-hour account warm-up" / "Warm up the account for 48 hours before posting", "Proxy risk check" / "Check proxy fraud score on
//! IPQualityScore and Scamalytics") are asked about, one pair per task, in linking's idle rounds (a `KnowledgeRoundTaskSource`, step
//! [`CONCEPT_CHECK_STEP`]). An answer that they are the same becomes a merge with `source: "checked"` (`KnowledgeConceptMerges::record_check`;
//! undone like any merge, and then never made again); either answer is remembered in `concept-merges.json` (`checks`), so a pair is asked once per
//! pair of names.
//!
//! Candidates ([`concept_check_candidates`]): same type (never Person: the deterministic Person rule covers handles, and names alone cannot tell two
//! people apart); cosine ≥ the model's bar ([`E5_SMALL_CONCEPT_CHECK_BARS`]: higher for concepts that share no entry); refused by a name guard that
//! an LLM can overrule: `lexical`, `list`, `numbers` only when one name has no number, `negation` only when both names negate (one negated name is
//! never the same as a plain one); at least one name word in common; not merged together already, not in an undone merge, not checked at these
//! names. Names that nearly coincide ([`CONCEPT_CHECK_ALIKE_WORDS`]+ words in common, at least half of their words) are asked about at a lower bar
//! (`alike_names`), with or without a shared entry: two entries often name one thing in two wordings ("US App Store download and warm-up" / "… plus
//! warm-up"). Concepts of two different entries that share an anchor: a distinctive Tool, Organization or Product both link to or name
//! ([`concept_anchors`]: "Only Gmail is safe" / "Use Gmail only", "Buy a clean ISP proxy with an IPQS/Scamalytics check" / "Check IP quality on
//! IPQS/Scamalytics before creating the account"): are asked about at a lower bar still (`anchored`), past the merge bar's own guard too
//! (`similarity`), but never when one name has numbers the other lacks, and never for the anchor types themselves. Sharing an entry first (myKG
//! often extracts one thing twice from one entry), then closest first; at most [`CONCEPT_CHECK_MAX_PER_ROUND`] a round. Linking's rounds follow one
//! another while a round answered something (`linking/service.ts`), so the candidates are asked about round after round until none is left.
//!
//! Each concept is shown with an excerpt of one of its entries: the passage naming it best among its first entries ([`concept_excerpt_for`]), not an
//! entry's opening. A check records its input version ([`CONCEPT_CHECK_INPUT_VERSION`]). The prompt's same-specificity rule says that two tactics
//! recommending the same action with the same tools are the same however they are phrased ("buy X with a Y check" / "check X on Y"), and that a
//! difference of numbers, conditions or tools keeps them apart.
use super::concept_merges::{ConceptCheckState, ConceptMergeRefusal, ConceptMergeThresholds};
use super::concept_vectors::{ConceptPause, ConceptVectorMap};
use super::graph::{GraphConcept, GraphEdge};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{KnowledgeConceptMergeCheck, KnowledgeConceptMergeRejection};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use rt::events::Subscription;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

pub const CONCEPT_CHECK_STEP: &str = "concept-check";
/// Concept pairs asked about per round at most.
pub const CONCEPT_CHECK_MAX_PER_ROUND: usize = 40;
/// Characters (UTF-16 units) of an entry shown beside a concept.
pub const CONCEPT_CHECK_EXCERPT_CHARS: usize = 360;
/// A concept's entries searched (in order) for the passage that names it best.
pub const CONCEPT_CHECK_EXCERPT_ENTRIES: usize = 3;
/// The version of a check's input, recorded with it (`input_version`). 1 (absent): the sentence of the concept's first entry with the most of its name's words.
/// 2: the passage naming it best, by its name or an alias whole, else the largest share of one's words, among its first [`CONCEPT_CHECK_EXCERPT_ENTRIES`] entries
/// ([`concept_excerpt`]). Version 1 answers are not asked again: on the live graph every one of them showed a sentence with the concept's words. 3: the same
/// input, with the prompt's same-action rule ([`CONCEPT_CHECK_SYSTEM`]); earlier answers are not asked again (none of the pairs that rule is for had been asked).
pub const CONCEPT_CHECK_INPUT_VERSION: i64 = 3;
/// Characters of an answer's `reason`, as [`CONCEPT_CHECK_SYSTEM`] says.
const REASON_MAX: usize = 300;

/// A model's cosine bars for asking about a pair (concept vectors, as [`ConceptMergeThresholds`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ConceptCheckBars {
    /// The two concepts come from at least one same entry.
    pub shared_entry: f64,
    /// They share no entry.
    pub alone: f64,
    /// Their names nearly coincide ([`CONCEPT_CHECK_ALIKE_WORDS`]+ name words in common, at least half of their words), whether or not they share an entry. `None`:
    /// no lower bar for them.
    pub alike_names: Option<f64>,
    /// They share an anchor ([`concept_anchors`]: a distinctive Tool, Organization or Product they link to or name), whether or not they share an entry or name
    /// words. `None`: no anchor path.
    pub anchored: Option<f64>,
}

/// Name words two concepts must have in common for the `alike_names` bar; and at least half of their words (Jaccard).
pub const CONCEPT_CHECK_ALIKE_WORDS: usize = 3;

/// multilingual-e5-small, calibrated on the live graph of 2026-10-27 (4,161 concepts, 126 entries). e5 packs concept texts of one type together, so a bar like the
/// spec's 0.93 is far too low: 10,789 same-type pairs at ≥ 0.93 are refused by a name guard, mostly siblings ("Copilot" ~ "Stable Diffusion" 0.965). Duplicates
/// almost always share an entry (myKG extracts one thing twice, under two wordings, from one document): "48-hour account warm-up" ~ "Warm up the account for 48
/// hours before posting" 0.985. With the filters of the module header, ≥ 0.96 sharing an entry or ≥ 0.975 alone leaves ~430 pairs (418 sharing an entry): about
/// eleven rounds once, then only what new entries bring.
///
/// Once those were asked, the duplicates still visible were mostly two entries naming one thing in two wordings, at 0.94–0.975 with no shared entry: "US App Store
/// download and warm-up" ~ "… plus warm-up" 0.964. Names sharing 3+ words and half of their words, at ≥ 0.94, add 101 pairs: three rounds.
///
/// Once those were asked too (2026-10-28), tactics of different entries saying one thing in other words stayed apart ("Only Gmail is safe" ~ "Use Gmail only" 0.957,
/// "NordVPN for US TikTok" ~ "Use NordVPN to target US audience on TikTok" 0.905): names with too few words in common for the `alike_names` bar, but naming (or
/// linked to) the same tools. The anchor path asks about those: two concepts of different entries sharing an anchor ([`concept_anchors`]) at ≥ 0.90, the numbers
/// guard never overruled there. 0.88 would add 138 pairs, mostly a case study's own claims. 197 pairs: five rounds once.
pub const E5_SMALL_CONCEPT_CHECK_BARS: ConceptCheckBars = ConceptCheckBars { shared_entry: 0.96, alone: 0.975, alike_names: Some(0.94), anchored: Some(0.9) };

/// The bars of a calibrated model; `None`: nothing is asked.
pub fn concept_check_bars_for(model_id: &str) -> Option<ConceptCheckBars> {
    (model_id == EMBEDDING_MODEL_ID).then_some(E5_SMALL_CONCEPT_CHECK_BARS)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConceptCheckCandidate {
    pub a: Rc<GraphConcept>,
    pub b: Rc<GraphConcept>,
    pub similarity: f64,
    pub shares_entry: bool,
    /// Why the rule refused them; `Similarity` for a pair found by its anchors below the merge bar.
    pub refusal: ConceptMergeRefusal,
    /// The anchors they share (concept ids) when the anchor path found them (`None`: the name paths).
    pub anchors: Option<Vec<String>>,
}

/// Types an anchor can be ([`concept_anchors`]): a named thing a claim is about.
pub const CONCEPT_ANCHOR_TYPES: &[&str] = &["Tool", "Organization", "Product"];
/// An anchor is distinctive while at most this share of the entries link it (and at least 3).
pub const CONCEPT_ANCHOR_MAX_SHARE: f64 = 0.08;
/// A word of an anchor's name counts in another concept's name only when at most this many concept names have it (rare).
pub const CONCEPT_ANCHOR_WORD_MAX_NAMES: usize = 12;

/// Each concept's anchors (concept ids, as the overlay names them): the distinctive Tool, Organization and Product concepts ([`CONCEPT_ANCHOR_TYPES`]; linked by at
/// most [`CONCEPT_ANCHOR_MAX_SHARE`] of the entries, so "Apple" or "Google" anchor nothing) that it links to in myKG's edges, or whose name it holds: every word of
/// the anchor's name or of one of its aliases, one of them rare among concept names ([`CONCEPT_ANCHOR_WORD_MAX_NAMES`]): "Use Gmail only" holds "Gmail", "ISP proxy
/// plus IPQS/Scamalytics check" holds "Scamalytics" and "IPQS" (an alias of IPQualityScore). Anchors are never their own anchors.
pub fn concept_anchors(concepts: &[Rc<GraphConcept>], edges: &[Rc<GraphEdge>], canonical: &dyn Fn(&str) -> String) -> IndexMap<String, IndexSet<String>> {
    todo!()
}

#[derive(Clone)]
pub struct ConceptCheckCandidatesInput {
    /// myKG's concepts (before the merge overlay).
    pub concepts: Rc<[Rc<GraphConcept>]>,
    pub vectors: ConceptVectorMap,
    /// myKG's edges (before the overlay), for the anchor path ([`concept_anchors`]); `None`: name anchors only.
    pub edges: Option<Rc<[Rc<GraphEdge>]>>,
    pub thresholds: ConceptMergeThresholds,
    pub bars: ConceptCheckBars,
    pub rejected: Vec<KnowledgeConceptMergeRejection>,
    pub checks: Vec<KnowledgeConceptMergeCheck>,
    /// The concept a concept is merged into (the id itself when none).
    pub canonical: Rc<dyn Fn(&str) -> String>,
    /// `usize::MAX`: every one (TS's Infinity).
    pub limit: usize,
    /// Awaited every few rows.
    pub pause: Option<ConceptPause>,
}

/// Pairs worth asking about, best first (see the module header).
pub async fn concept_check_candidates(input: ConceptCheckCandidatesInput) -> Vec<ConceptCheckCandidate> {
    todo!()
}

// The task

/// The task's system prompt.
pub const CONCEPT_CHECK_SYSTEM: &str = concat!(
    "You decide whether two concepts extracted from a knowledge base name the same thing.\n",
    "Answer with ONLY a JSON object, no prose and no other keys: {\"same\": true | false, \"keep\": \"a\" | \"b\", \"reason\": \"<one sentence>\"}.\n",
    "- same is true only if A and B denote the same thing at the same level of specificity, so that one name could replace the other everywhere.\n",
    "- Two tactics or rules that recommend the same action with the same tools, products or services ARE the same, however each is phrased: \"Buy a clean ISP proxy with an IPQS/Scamalytics check\" and \"Check the proxy on IPQS and Scamalytics\" are the same; so are \"Use Gmail only\" and \"Only Gmail is safe\".\n",
    "- NOT the same: different numbers, quantities, thresholds or durations (48 hours vs 7 days, a score under 60 vs under 30); different conditions (before vs after creating the account, US vs any country); different or additional tools, products or providers (NordVPN vs a self-hosted VPN, IPQS vs IPRoyal's own option); one is the negation or the opposite of the other; a different scope (a part or one step vs the whole, one platform, market or product vs another, a general practice vs one specific variant of it); a list vs one of its items; two related, similar or alternative things.\n",
    "- When in doubt, answer false.\n",
    "- keep: the name that is clearer and more complete, \"a\" or \"b\" (give it even when same is false).\n",
    "- reason: one sentence of at most 300 characters.",
);

/// An excerpt as the task shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptCheckExcerpt {
    pub title: String,
    pub text: String,
}

/// A concept as the task shows it, with a short excerpt of one of its entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptCheckSide {
    pub r#type: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub excerpt: Option<ConceptCheckExcerpt>,
}

/// The task's user message.
pub fn concept_check_input(a: &ConceptCheckSide, b: &ConceptCheckSide) -> String {
    todo!()
}

/// What [`concept_excerpt`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptExcerpt {
    pub text: String,
    /// 2: its name or an alias whole; else the share (0 to 1) of one's words.
    pub score: f64,
}

/// The part of an entry's body that best shows a concept (its name and aliases): the sentence (or line) that names it best (its name or an alias whole, else the
/// largest share of one's words; the first such), with what follows it, up to [`CONCEPT_CHECK_EXCERPT_CHARS`] characters, as one line; the body's start when no
/// sentence has any of its words (`score` 0).
pub fn concept_excerpt(body: &str, name: &str, aliases: &[String]) -> ConceptExcerpt {
    todo!()
}

/// An entry's title and body, as excerpts read them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptEntryText {
    pub title: String,
    pub body: String,
}
/// Reads an entry; `None` when it is gone.
pub type ConceptEntryReader = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<ConceptEntryText>>>>;

/// What [`concept_excerpt_for`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptEntryExcerpt {
    pub title: String,
    pub text: String,
    pub score: f64,
}

/// A concept's excerpt: of its first [`CONCEPT_CHECK_EXCERPT_ENTRIES`] entries (in order), the one whose passage names it best ([`concept_excerpt`]; a tie keeps
/// the earlier entry). `None` when none of them can be read (a failed read counts as gone).
pub async fn concept_excerpt_for(name: &str, aliases: &[String], entry_ids: &[String], entry: &ConceptEntryReader) -> Option<ConceptEntryExcerpt> {
    todo!()
}

/// `None` when `value` is a valid answer, else why not (the worker is asked to answer again).
pub fn validate_concept_check_answer(value: &Value) -> Option<String> {
    todo!()
}

rt::string_enum! {
    /// The side whose name a checker would keep.
    pub enum ConceptCheckKeep { A = "a", B = "b" }
}

/// What [`parse_concept_check_answer`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConceptCheckAnswer {
    pub same: bool,
    pub keep: ConceptCheckKeep,
    /// Trimmed.
    pub reason: String,
}

/// A validated answer, or `None` (bad JSON included).
pub fn parse_concept_check_answer(text: &str) -> Option<ConceptCheckAnswer> {
    todo!()
}

/// What a concept-check task carries back with its answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConceptCheckPayload {
    pub a: String,
    pub b: String,
    pub r#type: String,
    pub name_a: String,
    pub name_b: String,
    pub similarity: f64,
    /// [`CONCEPT_CHECK_INPUT_VERSION`] when the task was written; `None` in an older build's task (1).
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub input_version: Option<i64>,
}

/// TS `Pick<KnowledgeConceptMerges, "checkState" | "recordCheck" | "onPlanned">`: what [`ConceptMergeCheckSource`] uses of the merges. An
/// `Rc<KnowledgeConceptMerges>` coerces to an `Rc` of it.
#[async_trait(?Send)]
pub trait ConceptCheckMerges {
    fn check_state(&self) -> Option<ConceptCheckState>;
    async fn record_check(&self, check: KnowledgeConceptMergeCheck) -> Result<()>;
    fn on_planned(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// Options of [`ConceptMergeCheckSource::new`].
#[derive(Clone)]
pub struct ConceptMergeCheckSourceOptions {
    pub merges: Rc<dyn ConceptCheckMerges>,
    /// An entry's title and body (for excerpts).
    pub entry: ConceptEntryReader,
    /// The bars of a model (tests); default [`concept_check_bars_for`].
    pub bars: Option<Rc<dyn Fn(&str) -> Option<ConceptCheckBars>>>,
    /// [`CONCEPT_CHECK_MAX_PER_ROUND`] when `None`.
    pub limit: Option<usize>,
    /// Milliseconds since the epoch; `rt::time::now_ms` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub pause: Option<ConceptPause>,
}

/// The concept checks as a [`KnowledgeRoundTaskSource`] (see the module header).
pub struct ConceptMergeCheckSource {
    options: ConceptMergeCheckSourceOptions,
}
impl ConceptMergeCheckSource {
    pub fn new(options: ConceptMergeCheckSourceOptions) -> Self {
        Self { options }
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for ConceptMergeCheckSource {
    fn step(&self) -> &str {
        CONCEPT_CHECK_STEP
    }
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        todo!()
    }
    fn validate(&self, value: &Value, _payload: &Value) -> Option<String> {
        validate_concept_check_answer(value)
    }
    /// An answer that does not validate, or a payload it did not write, is ignored.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        todo!()
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.options.merges.on_planned(listener))
    }
}
