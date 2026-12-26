//! Port of apps/daemon/src/knowledge/search/concept-summaries.ts
//!
//! Neutral, attributed concept summaries (quality round 4, `KnowledgeConceptDetail::summary`). myKG describes a concept from the one entry it was
//! extracted from first, so a generic concept carries one author's claim: "TikTok account warm-up" said "… first video after 1–2 days" while five
//! guides say 48 hours, 1–2, 3, 3–5 and 5–7 days; "NordVPN" said "Shared-IP VPN the author advises against". So a concept with
//! [`CONCEPT_SUMMARY_MIN_ENTRIES`]+ entries is asked about once per member set: one or two neutral sentences on what it is, and each entry's own
//! position on it (a [`KnowledgeRoundTaskSource`], step [`CONCEPT_SUMMARY_STEP`], at most [`CONCEPT_SUMMARY_MAX_PER_ROUND`] a round in linking's idle
//! rounds).
//!
//! - Which concepts: every concept of the graph after the merge overlay (a merge's kept concept, with all of its sources' entries) but a Person, whose
//!   entries that exist number at least [`CONCEPT_SUMMARY_MIN_ENTRIES`]; its entries are all counted (unscoped: a summary is written once and served
//!   per caller, below). Claim-bearing types first ([`CLAIM_TYPES`]: on the live graph, counting entries alone put "Apple", "TikTok" and "Google"
//!   first), within them those two of whose entries contradict each other, then the most entries.
//! - The task: the concept (type, name, aliases, myKG's description marked as possibly one source's) and up to [`CONCEPT_SUMMARY_MAX_ENTRIES`] of its
//!   entries — surveys (`is_survey_entry`) last, then those naming it best, sources before notes about them: title, author and handle, kind, and the
//!   entry's text — whole when short, else its opening and the passages naming the concept (`excerpts.rs`, about [`CONCEPT_SUMMARY_ENTRY_CHARS`]
//!   characters each).
//! - The answer ([`validate_concept_summary_answer`]): exactly `{text, positions: [{entryId, claim}]}`; `text` ≤ [`CONCEPT_SUMMARY_TEXT_MAX`]
//!   characters with no number the concept's own names do not have (an entry's numbers are its position's); each claim ≤ [`CONCEPT_SUMMARY_CLAIM_MAX`];
//!   an entry id of the input, once.
//! - Persisted in `concept-summaries.json` (`knowledge_concept_summaries_path`; tolerant: `knowledge_concept_summaries.rs` of the config package) by
//!   concept id, with every member entry's content hash: a summary is asked for again only when its entries change (an edit, a new entry, a merge
//!   folding in another concept's), and served meanwhile while it still holds.
//! - Attributed entries (quality round 5, `concept_attribution.rs`): the own entry of a Person the graph links as recommending the concept, though not
//!   behind it ("Use Gmail only" ← Alex's post), is read as a source too (first among the non-surveys, marked [`ATTRIBUTED_NOTE`]) and counts towards
//!   the entries a summary needs; it and the entries the link comes from are members, so a change to them asks again and a caller must see them as
//!   well.
//!
//! Visibility ([`KnowledgeConceptSummariesPort::summary_for`]): the text and every claim were written from all the entries the concept had (its name,
//! aliases and description too), so a summary is served only to a caller who can see every one of them; otherwise it is left out, whole. Its positions
//! are those of entries still behind the concept for that caller and unchanged since; a summary whose positions are all gone is left out too.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeConceptSummary, KnowledgeEntryMeta};
use orq_config_3::config_pkg::{KnowledgeConceptMember, KnowledgeConceptPosition};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_search_1::knowledge::search::concept_attribution::ConceptAttribution;
use orq_knowledge_search_1::knowledge::search::graph::GraphConcept;
use rt::date::Date;
use rt::events::Subscription;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use std::rc::{Rc, Weak};

pub const CONCEPT_SUMMARY_STEP: &str = "concept-summary";
/// Concepts summarized per round at most.
pub const CONCEPT_SUMMARY_MAX_PER_ROUND: usize = 25;
/// A concept needs at least this many entries for a summary.
pub const CONCEPT_SUMMARY_MIN_ENTRIES: usize = 2;
/// Entries shown to the writer at most.
pub const CONCEPT_SUMMARY_MAX_ENTRIES: usize = 8;
/// Characters of an entry's text shown (a longer one: its opening and the passages naming the concept).
pub const CONCEPT_SUMMARY_ENTRY_CHARS: usize = 1_800;
/// In UTF-16 units.
pub const CONCEPT_SUMMARY_TEXT_MAX: usize = 400;
/// In UTF-16 units.
pub const CONCEPT_SUMMARY_CLAIM_MAX: usize = 250;
/// Types whose concepts are claims or the things claims are about: summarized first.
pub const CLAIM_TYPES: &[&str] = &["Tactic", "Tool", "Metric", "Result", "Guideline"];
/// Types never summarized: a person's entries say what that person did, not what the person is.
const SKIP_TYPES: &[&str] = &["Person"];
const DESCRIPTION_MAX: usize = 600;

pub const CONCEPT_SUMMARY_SYSTEM: &str = concat!(
    "You summarize one concept from a knowledge base neutrally, and say what each of its source entries claims about it.\n",
    "Answer with ONLY a JSON object, no prose and no other keys: {\"text\": \"<one or two sentences>\", \"positions\": [{\"entryId\": \"<an entry id from the input>\", \"claim\": \"<one sentence>\"}]}.\n",
    "- text: one or two neutral sentences (at most 400 characters) saying what the concept is. It must hold for every entry: no entry's numbers, durations, thresholds, verdicts or recommendations, and no \"the author\". The concept's description may reflect one source only: do not copy its claims.\n",
    "- positions: for each entry that makes a claim about the concept, that entry's own claim in one sentence (at most 250 characters), with its specific numbers, conditions and verdict (e.g. \"Post the first video after 1–2 days of scrolling\", \"Advises against NordVPN: its shared IPs are flagged\"). Leave out an entry that only mentions the concept in passing. At most one position per entry; entryId exactly as given.\n",
    "- An entry of kind synthesis, or a map, audit or overview note, reports other sources: give what it reports or concludes, naming whom it attributes a claim to.\n",
    "- Write in the language of the entries; do not invent anything the entries do not say.",
);

/// An entry as the task shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptSummaryEntry {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    pub handle: Option<String>,
    pub kind: String,
    pub text: String,
    /// Linked through its author (`concept_attribution.rs`), not by the graph: it may not name the concept.
    pub attributed: bool,
}

/// The concept as the task shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptSummaryConcept {
    pub r#type: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: Option<String>,
}

/// The line an attributed entry carries in a task (`concept_attribution.rs`).
pub const ATTRIBUTED_NOTE: &str = "Linked: through its author, whom another entry names as recommending this; it may use other words for it.";

/// The task's user message.
pub fn concept_summary_input(concept: &ConceptSummaryConcept, entries: &[ConceptSummaryEntry]) -> String {
    todo!()
}

/// `None` when `value` is a valid answer for a task over these entries (`entry_ids`) about a concept with these names (its numbers may appear in the
/// text), else why not (the worker answers again).
pub fn validate_concept_summary_answer(value: &Value, entry_ids: &[String], names: &[String]) -> Option<String> {
    todo!()
}

/// What [`parse_concept_summary_answer`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptSummaryAnswer {
    pub text: String,
    pub positions: Vec<KnowledgeConceptPosition>,
}

/// A validated answer, trimmed, or `None` (bad JSON included).
pub fn parse_concept_summary_answer(text: &str, entry_ids: &[String], names: &[String]) -> Option<ConceptSummaryAnswer> {
    todo!()
}

/// The hash of a concept's member entries (ids and content hashes, in id order).
pub fn concept_members_hash(members: &[KnowledgeConceptMember]) -> String {
    todo!()
}

/// What a caller of [`KnowledgeConceptSummariesPort::summary_for`] can see.
#[derive(Clone, Copy)]
pub struct ConceptSummaryCaller<'a> {
    /// An entry's metadata when it exists and the caller can see it, else `None`.
    pub visible: &'a dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>,
    /// The entries behind the concept the caller can see.
    pub behind: &'a IndexSet<String>,
}

/// What concept details read (optional: absent, no concept has a summary).
pub trait KnowledgeConceptSummariesPort {
    /// The summary of a concept (the graph's id after the overlay) as one caller may read it, or `None`.
    fn summary_for(&self, concept_id: &str, caller: ConceptSummaryCaller<'_>) -> Option<KnowledgeConceptSummary>;
}

/// Options of [`KnowledgeConceptSummaries::new`].
#[derive(Clone)]
pub struct KnowledgeConceptSummariesOptions {
    /// `knowledge_concept_summaries_path(appdir)`.
    pub path: String,
    /// The graph's concepts after the merge overlay (`KnowledgeGraph::current_concepts`).
    pub concepts: Rc<dyn Fn() -> Rc<[Rc<GraphConcept>]>>,
    /// An entry's metadata (every entry, unscoped); `None` when gone.
    pub meta: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    /// An entry's body; `None` when gone (a failed read counts as gone).
    pub body: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<String>>>>,
    /// Entry pairs that contradict each other (unscoped; a concept two of whose entries do, the second of a pair among the first's, is summarized
    /// sooner). `None`: none.
    pub contradicting: Option<Rc<dyn Fn() -> Vec<(String, String)>>>,
    /// Entries attributed to concepts through their authors (`concept_attribution.rs`; read once per round): position sources beside the concept's own
    /// entries, and their basis entries members. `None`: none.
    pub attributed: Option<Rc<dyn Fn() -> IndexMap<String, Vec<ConceptAttribution>>>>,
    /// Calls its listener when the concepts may have changed (graph loads, merges): new work. `None`: never.
    pub on_concepts_change: Option<Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription>>,
    /// [`CONCEPT_SUMMARY_MAX_PER_ROUND`] when `None`.
    pub limit: Option<usize>,
    /// The clock; now when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// What [`attributed_members`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AttributedMembers {
    pub members: Vec<KnowledgeConceptMember>,
    /// The attributed ones, of those.
    pub attributed: Vec<String>,
    /// Entries a position may come from: its own that exist, and the attributed ones.
    pub sources: usize,
}

/// A concept's member entries: its own, those attributed to it and the entries the attribution comes from (only those that exist), with content hashes;
/// and the attributed ones, of those.
pub fn attributed_members(
    entry_ids: &[String],
    attributions: &[ConceptAttribution],
    meta: &dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>,
) -> AttributedMembers {
    todo!()
}

/// One concept of [`KnowledgeConceptSummaries::due`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptSummaryDue {
    pub concept_id: String,
    pub name: String,
    pub r#type: String,
    /// Its member entries.
    pub entries: usize,
    /// 2 for a claim-bearing type, +1 when two of its entries contradict each other: the higher first.
    pub tier: i64,
}

/// The summaries: the port concept details read ([`KnowledgeConceptSummariesPort`]) and the round task source ([`KnowledgeRoundTaskSource`]); see the
/// module header.
pub struct KnowledgeConceptSummaries {
    options: KnowledgeConceptSummariesOptions,
    logger: Rc<dyn KnowledgeLogger>,
    /// A write outlives the `record` call that queued it.
    this: Weak<Self>,
}
impl KnowledgeConceptSummaries {
    /// No summaries until [`Self::load`].
    pub fn new(options: KnowledgeConceptSummariesOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(rt::console::console);
        Rc::new_cyclic(|this| Self { options, logger, this: this.clone() })
    }
    /// Reads the file; one that does not parse is moved aside and the summaries start empty. Never fails.
    pub async fn load(&self) {
        todo!()
    }
    /// Called after a summary was added.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// Concepts due for a summary now, most first (tests, the live evaluation).
    pub fn due(&self) -> Vec<ConceptSummaryDue> {
        todo!()
    }
}
impl KnowledgeConceptSummariesPort for KnowledgeConceptSummaries {
    fn summary_for(&self, concept_id: &str, caller: ConceptSummaryCaller<'_>) -> Option<KnowledgeConceptSummary> {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for KnowledgeConceptSummaries {
    fn step(&self) -> &str {
        CONCEPT_SUMMARY_STEP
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
        Some(match &self.options.on_concepts_change {
            Some(subscribe) => subscribe(listener),
            None => Subscription::new(|| {}),
        })
    }
}
