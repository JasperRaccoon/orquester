//! Port of apps/daemon/src/knowledge/search/concept-family-summaries.ts
//!
//! Family names and summaries (quality round 5, `KnowledgeConceptDetail::family`): a concept family (`concept_families.rs`) is asked about once per
//! member set — the question its concepts answer ("Warm-up length before the first post", 3–8 words), one or two neutral sentences, and each entry's
//! own answer across ALL its members' entries, in the shape of a concept summary ([`KnowledgeConceptSummary`]). A [`KnowledgeRoundTaskSource`], step
//! [`FAMILY_SUMMARY_STEP`], at most [`FAMILY_SUMMARY_MAX_PER_ROUND`] a round in linking's idle rounds (rounds give up on an item after a few
//! unanswered attempts: `skip`).
//!
//! - Which families: every family now, those with the most source entries first; due when its record is missing or was written from other concepts or
//!   entries (a member joined or left, an entry was edited or added).
//! - The task: the family's type and member names, and up to [`FAMILY_SUMMARY_MAX_ENTRIES`] of their entries — each member's best own entry first (so
//!   every answer is read), then surveys last, an author's own post the graph links only through the author (`concept_attribution.rs`) first, those
//!   naming the members best — each with the members it backs and the passages naming them (`excerpts.rs`, about [`FAMILY_SUMMARY_ENTRY_CHARS`]
//!   characters).
//! - The answer ([`validate_family_summary_answer`]): exactly `{name, text, positions}`; `name` of [`FAMILY_NAME_MIN_WORDS`]–[`FAMILY_NAME_MAX_WORDS`]
//!   words with no entry's numbers; `text` and claims as a concept summary's (`concept_summaries.rs`).
//! - Persisted in `concept-families.json` (`knowledge_concept_families_path`; tolerant: `knowledge_concept_families.rs` of the config package) by
//!   family id, with the member concepts and every entry's content hash; a new record replaces those of the family and of families sharing a member.
//!
//! Visibility ([`KnowledgeConceptFamilySummariesPort::family_for`]), as concept summaries: the family lists only the member concepts the caller can see
//! (none at all below two). Its name, text and claims were written from every entry of every member (and the entries attributed to them, and the
//! entries attributing them), so they are served only to a caller who can see every one of them and only while the family has the members they were
//! written for; anyone else reads the family under [`FAMILY_FALLBACK_NAME`], without a summary. Positions are those of entries still behind a member
//! the caller can see (or attributed), unchanged since; those behind the concept asked for first.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConceptFamily, KnowledgeConceptRef, KnowledgeConceptSummary, KnowledgeEntryMeta};
use orq_config_3::config_pkg::{KnowledgeConceptMember, KnowledgeConceptPosition};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_search_1::knowledge::search::concept_attribution::ConceptAttribution;
use orq_knowledge_search_1::knowledge::search::concept_families::KnowledgeConceptFamiliesPort;
use orq_knowledge_search_1::knowledge::search::graph::GraphConcept;
use rt::date::Date;
use rt::events::Subscription;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use std::rc::{Rc, Weak};

pub const FAMILY_SUMMARY_STEP: &str = "family-summary";
/// Families named per round at most.
pub const FAMILY_SUMMARY_MAX_PER_ROUND: usize = 10;
/// Entries shown to the writer at most.
pub const FAMILY_SUMMARY_MAX_ENTRIES: usize = 12;
/// Characters of an entry's text shown (a longer one: its opening and the passages naming the members).
pub const FAMILY_SUMMARY_ENTRY_CHARS: usize = 1_400;
pub const FAMILY_NAME_MIN_WORDS: usize = 3;
pub const FAMILY_NAME_MAX_WORDS: usize = 8;
/// In UTF-16 units.
pub const FAMILY_NAME_MAX: usize = 80;
/// The name a family goes by for a caller who may not read its written name (or before it is written).
pub const FAMILY_FALLBACK_NAME: &str = "Concepts answering the same question";

pub const FAMILY_SUMMARY_SYSTEM: &str = concat!(
    "You name and summarize a family of concepts from a knowledge base: concepts of one type that answer the same question in different ways, usually each one source's answer. Say which question they answer, neutrally, and what each source entry answers.\n",
    "Answer with ONLY a JSON object, no prose and no other keys: {\"name\": \"<the question>\", \"text\": \"<one or two sentences>\", \"positions\": [{\"entryId\": \"<an entry id from the input>\", \"claim\": \"<one sentence>\"}]}.\n",
    "- name: the question the concepts answer, as a short noun phrase of 3 to 8 words (e.g. \"Warm-up length before the first post\", \"How many accounts per device\"). No entry's answer and no numbers.\n",
    "- text: one or two neutral sentences (at most 400 characters) on what the question is about. It must hold for every entry: no entry's numbers, durations, thresholds, verdicts or recommendations, and no \"the author\".\n",
    "- positions: for each entry that answers the question, that entry's own answer in one sentence (at most 250 characters), with its specific numbers, conditions and verdict (e.g. \"Warm up for 48 hours before the first post\", \"2–3 accounts per device at most\"). Leave out an entry that does not answer it. At most one position per entry; entryId exactly as given.\n",
    "- An entry of kind synthesis, or a research, map, audit or overview note, reports other sources: give what it reports or concludes, naming whom it attributes a claim to.\n",
    "- Write in the language of the entries; do not invent anything the entries do not say.",
);

/// An entry as the task shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FamilySummaryEntry {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    pub handle: Option<String>,
    pub kind: String,
    /// The member concepts it backs (names).
    pub backs: Vec<String>,
    /// Linked through its author (`concept_attribution.rs`), not by the graph.
    pub attributed: bool,
    pub text: String,
}

/// The task's user message, for a family of this type with these member names.
pub fn family_summary_input(r#type: &str, concepts: &[String], entries: &[FamilySummaryEntry]) -> String {
    todo!()
}

/// `None` when `value` is a valid answer for a task over these entries about a family with these member names, else why not (the worker answers again).
pub fn validate_family_summary_answer(value: &Value, entry_ids: &[String], names: &[String]) -> Option<String> {
    todo!()
}

/// What [`parse_family_summary_answer`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FamilySummaryAnswer {
    pub name: String,
    pub text: String,
    pub positions: Vec<KnowledgeConceptPosition>,
}

/// A validated answer, trimmed, or `None` (bad JSON included).
pub fn parse_family_summary_answer(text: &str, entry_ids: &[String], names: &[String]) -> Option<FamilySummaryAnswer> {
    todo!()
}

/// The hash of a family's member concepts and entries.
pub fn family_members_hash(concepts: &[String], members: &[KnowledgeConceptMember]) -> String {
    todo!()
}

/// What a caller of [`KnowledgeConceptFamilySummariesPort::family_for`] can see.
#[derive(Clone, Copy)]
pub struct FamilyCaller<'a> {
    /// A concept as the caller sees it (the graph's id); `None` when it cannot.
    pub concept: &'a dyn Fn(&str) -> Option<KnowledgeConceptRef>,
    /// An entry's metadata when it exists and the caller can see it, else `None`.
    pub visible: &'a dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>,
    /// The entries behind a concept the caller can see.
    pub behind: &'a dyn Fn(&str) -> Vec<String>,
}

/// What concept details read (optional: absent, no concept has a family).
pub trait KnowledgeConceptFamilySummariesPort {
    /// The family of a concept (the graph's id after the overlay) as one caller may read it, or `None`.
    fn family_for(&self, concept_id: &str, caller: FamilyCaller<'_>) -> Option<KnowledgeConceptFamily>;
}

/// Options of [`KnowledgeConceptFamilySummaries::new`].
#[derive(Clone)]
pub struct KnowledgeConceptFamilySummariesOptions {
    /// `knowledge_concept_families_path(appdir)`.
    pub path: String,
    /// The live families (`KnowledgeConceptFamilies`); only `families` and `family` are read.
    pub families: Rc<dyn KnowledgeConceptFamiliesPort>,
    /// The graph's concepts after the merge overlay (`KnowledgeGraph::current_concepts`).
    pub concepts: Rc<dyn Fn() -> Rc<[Rc<GraphConcept>]>>,
    /// An entry's metadata (every entry, unscoped); `None` when gone.
    pub meta: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    /// An entry's body; `None` when gone (a failed read counts as gone).
    pub body: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<String>>>>,
    /// Entries attributed to concepts through their authors (`concept_attribution.rs`; read once per round). `None`: none.
    pub attributed: Option<Rc<dyn Fn() -> IndexMap<String, Vec<ConceptAttribution>>>>,
    /// Calls its listener when the families may have changed: new work. `None`: never.
    pub on_families_change: Option<Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription>>,
    /// [`FAMILY_SUMMARY_MAX_PER_ROUND`] when `None`.
    pub limit: Option<usize>,
    /// The clock; now when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// One family of [`KnowledgeConceptFamilySummaries::due`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FamilySummaryDue {
    pub family_id: String,
    pub concepts: Rc<[String]>,
    /// Entries a position may come from (the members' and the attributed ones).
    pub entries: usize,
}

/// The family names and summaries: the port concept details read ([`KnowledgeConceptFamilySummariesPort`]) and the round task source
/// ([`KnowledgeRoundTaskSource`]); see the module header.
pub struct KnowledgeConceptFamilySummaries {
    options: KnowledgeConceptFamilySummariesOptions,
    logger: Rc<dyn KnowledgeLogger>,
    /// A write outlives the `record` call that queued it.
    this: Weak<Self>,
}
impl KnowledgeConceptFamilySummaries {
    /// No records until [`Self::load`].
    pub fn new(options: KnowledgeConceptFamilySummariesOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(rt::console::console);
        Rc::new_cyclic(|this| Self { options, logger, this: this.clone() })
    }
    /// Reads the file; one that does not parse is moved aside and the records start empty. Never fails.
    pub async fn load(&self) {
        todo!()
    }
    /// Called after a family was named.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// Families due for a name now, most first (tests, the live evaluation).
    pub fn due(&self) -> Vec<FamilySummaryDue> {
        todo!()
    }
}
impl KnowledgeConceptFamilySummariesPort for KnowledgeConceptFamilySummaries {
    fn family_for(&self, concept_id: &str, caller: FamilyCaller<'_>) -> Option<KnowledgeConceptFamily> {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for KnowledgeConceptFamilySummaries {
    fn step(&self) -> &str {
        FAMILY_SUMMARY_STEP
    }
    /// None when the file was written by a newer version (read only).
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        todo!()
    }
    fn validate(&self, value: &Value, payload: &Value) -> Option<String> {
        todo!()
    }
    /// An answer that does not validate, or a payload it did not write, is ignored; a summary that cannot be saved is only logged.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        todo!()
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(match &self.options.on_families_change {
            Some(subscribe) => subscribe(listener),
            None => Subscription::new(|| {}),
        })
    }
}
