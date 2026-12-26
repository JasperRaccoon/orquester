//! Port of apps/daemon/src/knowledge/linking/pair-checks.ts
//!
//! Knowledge Graph linking: pair checks, contradictions an LLM confirms (phase 2 spec, "Pair checks"). Implements `KnowledgePairChecksPort` (read by insights
//! and similar entries).
//!
//! Candidates ([`pair_check_candidates`]), taken tier by tier ([`PAIR_CHECK_REASONS`]); within a tier saved posts by different authors first, one author's own
//! entries last, closest first; at most [`PAIR_CHECK_MAX_PER_RUN`] new ones per round, each pair checked once per pair of content hashes:
//! 1. joined by a `contradicts` edge between their concepts (any similarity): the check confirms the graph's guess (`checked`) or drops it
//!    (consistent/unrelated);
//! 2. opposite advice, at cosine ≥ the model's `good`: a concept and its negation ("One trial per IP" / "Never one-trial-per-IP"); two saved posts by different
//!    authors that name the same Tool, one in a negative sentence and the other not ("do not use NordVPN, you get shadow banned" / "install a VPN (I use
//!    NordVPN…)"); or different values for the same decision: one is among the other's [`PAIR_CHECK_ALTERNATIVE_NEIGHBOURS`] nearest, by different authors, and
//!    a Tool or Tactic of each (not shared) names the same subject in [`PAIR_CHECK_ALTERNATIVE_WORDS`]+ words ("Outlook/Proton email for TikTok account" /
//!    "Create TikTok accounts with a fresh Gmail");
//! 3. different numbers for one claim: two entries by different authors with claim-like concepts of one type and different figures ([`numbers_differ`]) whose
//!    names say the same thing but for their numbers, close by concept vector ([`PAIR_CHECK_NUMBERS_MIN_SIMILARITY`], [`numbers_only_differ`]: "Warm up the
//!    TikTok account for 5-7 days" / "TikTok account warm-up"; "Create TikTok accounts (2–3 maximum per device)" / "One new device for each US number/TikTok
//!    account"), or that answer the same question in other words (the view's `same_question`: "Warm up the account for 48 hours before posting" / "3-5 days of
//!    warming up");
//! 4. close (≥ `good`) and sharing a concept of a claim-like type ([`PAIR_CHECK_TYPES`]).
//!
//! Meta entries are left out: a survey entry (a synthesis, or a note titled as a map, audit, hub or index: `is_survey_entry`, as contradictions read them) never
//! takes part, and an entry linked to both concepts of a `contradicts` edge is not paired through that edge (it reports the disagreement, it takes no side).
//!
//! The same rounds answer the tasks of `KnowledgeRoundTaskSource`s (concept merge checks, cluster names): [`write_round_task`] writes them into this inbox with
//! their payload, and [`harvest_pair_check_inbox`] hands an answer left before a restart to its source.
//!
//! A check is a daemon-written task in the pair checks' own inbox (`knowledge_pair_checks_inbox_dir`, the same `agent_inbox/<id>.task.json` envelope myKG writes,
//! step [`PAIR_CHECK_STEP`], plus the pair and its hashes), answered by the indexer's worker chats through the same broker and worker tools, between linking runs
//! only (`service.rs`): never while a run or a save waits, and only while an account can take it (a pool that pauses ends the round). The answer must be exactly
//! `{verdict, note}` ([`validate_pair_check_answer`]); anything else is refused like an answer that does not parse. A `contradicts` note is recorded without its
//! sentences that only say what does not conflict ("…, but that is a difference of choice, not a conflict": `strip_non_conflict_sentences`; readers strip notes
//! stored before the same way). Results persist in `pair-checks.json` (`knowledge_pair_checks_path`, tolerant, see `config_pkg/knowledge_linking.rs`), keyed by the
//! pair, with both content hashes: a check of an entry edited since is stale (`all`/`get` leave it out) until the pair is checked again.
//!
//! The task shows each entry's title and body; a body longer than [`PAIR_CHECK_BODY_CHARS`] as its opening and the passages most relevant to the other entry
//! ([`pair_check_excerpt`], `search/excerpts.rs`), the pair's focus concepts' first. A check records its input version ([`PAIR_CHECK_INPUT_VERSION`]). A
//! `contradicts` one asked before version 5 (before 4 its note calls the sides "A" and "B"; before 3 its prompt counted claims an entry only quotes or reports;
//! before 5 its note could bundle a difference of choice with the conflict) is asked again once, whichever tier finds the pair, or none
//! ([`KnowledgePairChecks::recheck_pairs`]); a `consistent` or `unrelated` one asked on version 1 (each body's opening only) of a body that version cut, or before
//! version 4 of a pair the numbers tier finds (that prompt let a different number for one step pass as agreement), is a candidate again, once
//! ([`pair_check_needs_recheck`]).
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeConceptRef, KnowledgeEntry};
use orq_config_3::config_pkg::{KnowledgePairCheckRecord, KnowledgePairChecksFile, KnowledgeRoundAttemptRecord, empty_knowledge_pair_checks_file};
use orq_knowledge_linking_1::knowledge::linking::context::KnowledgeLinkGraphView;
use orq_knowledge_linking_1::knowledge::linking::inbox::{InboxTaskEnvelope, KnowledgeLinkingLogger};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheck, KnowledgePairChecksPort, KnowledgeRoundTask, KnowledgeRoundTaskSource};
use orq_knowledge_search_1::knowledge::search::contradictions::is_survey_entry;
use orq_knowledge_search_3::knowledge::search::excerpts::Excerpt;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::{LocalBoxFuture, Promise, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

pub const PAIR_CHECK_STEP: &str = "pair-check";
/// New pairs checked per linking run at most.
pub const PAIR_CHECK_MAX_PER_RUN: usize = 30;
/// Each entry's body is shown whole up to this many characters (UTF-16 units); a longer one as its opening and the passages most relevant to the other entry
/// within it ([`pair_check_input`]). About 750 tokens per body at most (the opening-only 2,000 of input version 1 was about 500).
pub const PAIR_CHECK_BODY_CHARS: usize = 3_000;
/// The version of a check's input, recorded with it (`input_version`). 1 (absent): each body's first [`PAIR_CHECK_V1_BODY_CHARS`] characters. 2: relevant excerpts
/// ([`pair_check_input`]). 3: the same input under a prompt where only the claims each entry itself makes count (one quoting or agreeing with the other, tension
/// inside one entry, or a research note refining a post is no contradiction: [`PAIR_CHECK_SYSTEM`]), and notes of one or two whole sentences. 4: each side shown
/// with its author or handle, and the note names the sides by them ("jason says …; Alex Nguyen says …"), never "A" and "B" (on an entry's page "A" was sometimes
/// the other entry and sometimes this one: `note_uses_side_letters`); a different number, duration or quantity for one step counts as a disagreement. 5: a note
/// states only the points that conflict, and a mere difference of choice (an ISP proxy and a VPN, where neither argues against the other) is no conflict: version 4
/// notes bundled one with a real disagreement ("jason says to warm up for 48 hours and to use an ISP proxy through Shadowrocket. Emanuele Totaro says to warm up
/// for 5-7 days and to use a VPN (NordVPN …)", where jason never argues against a VPN).
pub const PAIR_CHECK_INPUT_VERSION: i64 = 5;
/// What input version 1 showed of a body: a longer one was cut there (see [`pair_check_needs_recheck`]).
pub const PAIR_CHECK_V1_BODY_CHARS: usize = 2_000;
/// Concept types whose sharing makes two close entries worth checking (claims that can disagree).
pub const PAIR_CHECK_TYPES: &[&str] = &["Tactic", "Rule", "Guideline", "Metric", "Result"];
/// A note's length at most (as [`PAIR_CHECK_SYSTEM`] says): one or two whole sentences that state each side's claim.
const NOTE_MAX: usize = 400;
/// Rounds that may hand out one item (the same input) and end without an acceptable answer before it is given up on: no round asks it again
/// ([`KnowledgePairChecks::gave_up`]).
pub const ROUND_TASK_MAX_ATTEMPTS: i64 = 3;
/// Chats that may give up on one task within a round before the round hands it out no more (below the pool's 3 failures in a row).
pub const ROUND_TASK_MAX_GIVE_UPS: usize = 2;

pub const PAIR_CHECK_SYSTEM: &str = concat!(
    "You compare two saved knowledge entries and decide whether they contradict each other.",
    "\n",
    "A long entry is shown as excerpts: its opening and the passages chosen for their relevance to the other entry, in document order, with […] where text is left out. A disagreement in any excerpt counts, wherever it is; text that is left out is no sign that the entries agree.",
    "\n",
    "Only the claims each entry itself makes count:",
    "\n",
    "- When one entry quotes, cites, summarises or agrees with the other (or its author), they do not contradict each other on that point, even if the quoted claim is in tension with something else.",
    "\n",
    "- Tension inside one entry (it says two things that pull against each other) is not a contradiction between the two entries.",
    "\n",
    "- A research note that qualifies, refines, adds conditions to or updates a post is consistent with it, unless it states that the post's claim is wrong.",
    "\n",
    "- A different number, duration, quantity or limit for the same step (a 48-hour warm-up and a 5-7 day one; 2-3 accounts per device and 5) is a disagreement when each entry gives its number as what to do.",
    "\n",
    "- A difference of choice is not a disagreement: the entries pick different tools, providers or methods (an ISP proxy and a VPN; one VPN app and another) and neither argues against the other's choice. It is one when an entry says the other's choice is wrong, risky or worse, or to use only its own and avoid others.",
    "\n",
    r#"Answer with ONLY a JSON object, no prose and no other keys: {"verdict": "contradicts" | "consistent" | "unrelated", "note": "<one or two sentences>"}."#,
    "\n",
    "- contradicts: each entry itself makes a claim, number or recommendation about the same thing, and the two cannot both hold. The note states only the points that conflict, each side's claim on each of them; it leaves out where the entries merely differ in choice or detail.",
    "\n",
    "- consistent: they are about the same thing and agree with or complement each other. The note says what they share.",
    "\n",
    "- unrelated: they are not about the same thing. The note says why.",
    "\n",
    r#"In the note, call each side by the name shown for it (its author, else its handle, else a short form of its title), as in "jason says to warm up for 48 hours; Alex Nguyen says to start posting after 1-2 days." Never call them A and B, or first and second entry."#,
    "\n",
    "The note is one or two complete sentences of at most 400 characters that state each side's claim; it must read whole, never cut off mid-claim.",
);

pub use orq_config_3::config_pkg::KnowledgePairCheckVerdict as PairCheckVerdict;

/// `None` when `value` is a valid verdict, else why not (the worker is asked to answer again).
pub fn validate_pair_check_answer(value: &Value) -> Option<String> {
    todo!()
}

/// A validated answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairCheckAnswer {
    pub verdict: PairCheckVerdict,
    pub note: String,
}

/// A validated answer, or `None`. A `contradicts` note keeps only what conflicts.
pub fn parse_pair_check_answer(text: &str) -> Option<PairCheckAnswer> {
    todo!()
}

/// Two entries at their content hashes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairKey {
    /// Sorted: `a` < `b`.
    pub a: String,
    pub b: String,
    pub hash_a: String,
    pub hash_b: String,
}

/// A pair check's item key for the attempt records: the pair at its content hashes (the same input).
pub fn pair_check_item_key(pair: &PairKey) -> String {
    todo!()
}

/// Options of [`KnowledgePairChecks::new`].
#[derive(Clone)]
pub struct KnowledgePairChecksOptions {
    /// `knowledge_pair_checks_path(appdir)`.
    pub path: String,
    /// An entry's current content hash, `None` when it is gone.
    pub hash_of: Rc<dyn Fn(&str) -> Option<String>>,
    pub now: Rc<dyn Fn() -> Date>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
}

/// An item [`KnowledgePairChecks::failed_attempt`] counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundAttemptItem<'a> {
    pub key: &'a str,
    pub step: &'a str,
    pub label: &'a str,
}

/// TS `Pick<KnowledgePairChecks, "record">`: where [`harvest_pair_check_inbox`] records a pair check.
#[async_trait(?Send)]
pub trait PairCheckRecorder {
    async fn record(&self, pair: &PairKey, verdict: PairCheckVerdict, note: Option<&str>, input_version: i64) -> Result<()>;
}

/// `pair-checks.json` in memory, and the port insights read. A write is started (and lands) whether or not the caller awaits it.
pub struct KnowledgePairChecks {
    options: KnowledgePairChecksOptions,
    file: RefCell<KnowledgePairChecksFile>,
    /// The checks by `<a> <b>`.
    by_key: RefCell<IndexMap<String, KnowledgePairCheckRecord>>,
    /// Round task items without an acceptable answer yet, by item key.
    attempts: RefCell<IndexMap<String, KnowledgeRoundAttemptRecord>>,
    listeners: Emitter<()>,
    /// Resolves once every write so far landed or failed.
    chain: RefCell<Promise<()>>,
}
impl KnowledgePairChecks {
    /// Empty until [`load`](Self::load).
    pub fn new(options: KnowledgePairChecksOptions) -> Rc<Self> {
        Rc::new(Self {
            options,
            file: RefCell::new(empty_knowledge_pair_checks_file()),
            by_key: RefCell::default(),
            attempts: RefCell::default(),
            listeners: Emitter::new(),
            chain: RefCell::new(Promise::resolved(())),
        })
    }
    /// Reads the file; one that does not parse is moved aside (`.unreadable-<time>`) and the checks start empty. Never fails.
    pub async fn load(&self) {
        todo!()
    }
    /// Whether rounds gave up on this item ([`ROUND_TASK_MAX_ATTEMPTS`]): no round asks it again.
    pub fn gave_up(&self, item_key: &str) -> bool {
        todo!()
    }
    /// A round handed this item out and ended without an acceptable answer: counted, persisted, and after [`ROUND_TASK_MAX_ATTEMPTS`] such rounds it is given
    /// up on. Answers whether it is now.
    pub async fn failed_attempt(&self, item: RoundAttemptItem<'_>) -> bool {
        todo!()
    }
    /// The item was answered: its failed attempts are forgotten.
    pub async fn answered(&self, item_key: &str) {
        todo!()
    }
    /// Whether this pair was checked at exactly these content hashes, on an input that still counts: given `long_body` (whether an entry's body is longer than
    /// [`PAIR_CHECK_V1_BODY_CHARS`]), a check [`pair_check_needs_recheck`] reads as not checked, so the pair is a candidate again.
    pub fn is_checked(&self, pair: &PairKey, long_body: Option<&dyn Fn(&str) -> bool>, reason: Option<PairCandidateReason>) -> bool {
        todo!()
    }
    /// The pairs of current `contradicts` checks before input version 5, to ask again once whichever tier finds them, or none ([`pair_check_candidates`]'
    /// `recheck`): their notes may call the sides "A" and "B" (before 4) or bundle a difference of choice with the conflict (before 5).
    pub fn recheck_pairs(&self) -> Vec<PairKey> {
        todo!()
    }
    /// The entries of current checks that may need asking again ([`pair_check_needs_recheck`]), sorted: those of `contradicts` checks before version 5 and of
    /// `consistent` or `unrelated` checks on version 1 (their bodies' lengths decide).
    pub fn recheck_entry_ids(&self) -> Vec<String> {
        todo!()
    }
    /// Records a check on input `input_version` (TS's default: [`PAIR_CHECK_INPUT_VERSION`]), replacing the pair's earlier one, and persists it. A write that
    /// fails is logged.
    pub async fn record(&self, pair: &PairKey, verdict: PairCheckVerdict, note: Option<&str>, input_version: i64) {
        todo!()
    }
    /// Entries were edited or deleted: checks involving them may have gone stale.
    pub fn entries_changed(&self, ids: &[String]) {
        todo!()
    }
    /// Resolves once every write asked for so far has landed.
    pub fn flush(&self) -> Promise<()> {
        self.chain.borrow().clone()
    }
}
impl KnowledgePairChecksPort for KnowledgePairChecks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        todo!()
    }
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
}
#[async_trait(?Send)]
impl PairCheckRecorder for KnowledgePairChecks {
    async fn record(&self, pair: &PairKey, verdict: PairCheckVerdict, note: Option<&str>, input_version: i64) -> Result<()> {
        KnowledgePairChecks::record(self, pair, verdict, note, input_version).await;
        Ok(())
    }
}

/// What [`pair_check_needs_recheck`] reads of a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairCheckAsked<'a> {
    pub a: &'a str,
    pub b: &'a str,
    pub verdict: PairCheckVerdict,
    /// `None`: version 1.
    pub input_version: Option<i64>,
}
impl<'a> From<&'a KnowledgePairCheckRecord> for PairCheckAsked<'a> {
    fn from(record: &'a KnowledgePairCheckRecord) -> Self {
        Self { a: &record.a, b: &record.b, verdict: record.verdict, input_version: record.input_version }
    }
}

/// Whether a check is asked again: a `contradicts` verdict asked before input version 5 (its note may bundle a difference of choice with the conflict; before 4 it
/// calls the sides "A" and "B"; before 3 its prompt counted claims an entry only quotes or reports: [`PAIR_CHECK_INPUT_VERSION`]); a `consistent` or `unrelated`
/// verdict on input version 1 where either body was longer than that version showed ([`PAIR_CHECK_V1_BODY_CHARS`]), so the check saw a cut text, or before version
/// 4 of a pair found for its numbers (`reason` `Numbers`: that prompt let a different number for one step pass as agreement). The other verdicts stand. A check
/// asked again is recorded on the current version: it is asked again once.
pub fn pair_check_needs_recheck(record: PairCheckAsked<'_>, long_body: &dyn Fn(&str) -> bool, reason: Option<PairCandidateReason>) -> bool {
    todo!()
}

// Candidates

rt::string_enum! {
    /// Why a pair is worth checking, in priority order ([`PAIR_CHECK_REASONS`]).
    pub enum PairCandidateReason {
        Contradicts = "contradicts",
        Negation = "negation",
        Opposed = "opposed",
        Alternatives = "alternatives",
        Numbers = "numbers",
        Shared = "shared",
    }
}
/// Candidates are taken tier by tier: the concept graph already says they disagree (`contradicts` edge: a check confirms or drops it; a `contradicts` verdict to
/// ask again ranks with them), then signs of opposite advice (a concept and its negation; two saved posts that speak of the same tool with opposite polarity;
/// different values for the same decision), then different numbers for one claim, then the close pairs sharing a claim. Within a tier, saved posts by different
/// authors go first, then other pairs by different authors (a note or research note on one side), then one author's own entries; closest first within those.
pub const PAIR_CHECK_REASONS: &[PairCandidateReason] = &[
    PairCandidateReason::Contradicts,
    PairCandidateReason::Negation,
    PairCandidateReason::Opposed,
    PairCandidateReason::Alternatives,
    PairCandidateReason::Numbers,
    PairCandidateReason::Shared,
];

/// A pair worth checking; it derefs to its [`PairKey`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairCandidate {
    #[serde(flatten)]
    pub pair: PairKey,
    /// Cosine of the two entry vectors; `None` when either has none (a `contradicts` edge alone).
    pub similarity: Option<f64>,
    pub reason: PairCandidateReason,
    /// The concepts the pair was found through, for `Contradicts`, `Negation`, `Opposed`, `Alternatives` and `Numbers` (the two ends of the edge, the concept and its
    /// negation, the two values, the two numbers): their passages are shown first ([`pair_check_input`]). Empty for `Shared`.
    pub focus: Vec<KnowledgeConceptRef>,
}
impl Deref for PairCandidate {
    type Target = PairKey;
    fn deref(&self) -> &PairKey {
        &self.pair
    }
}

/// What candidates read of an entry beside its concepts (`KnowledgeEntryMeta`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PairCheckEntryInfo {
    pub kind: String,
    /// Its title (a note titled as a map, audit, hub or index is a survey: `is_survey_entry`); `None`: none.
    pub title: Option<String>,
    pub author: Option<String>,
    pub handle: Option<String>,
}

/// Options of [`pair_check_candidates`]. Its callbacks are called with no borrow of the caller's held.
#[derive(Clone, Copy)]
pub struct PairCheckCandidatesOptions<'a> {
    /// Linked entries.
    pub ids: &'a [String],
    pub view: &'a dyn KnowledgeLinkGraphView,
    pub hash_of: &'a dyn Fn(&str) -> Option<String>,
    /// Whether the pair needs no check, found for `reason` (a pair checked before may be asked again for it: [`pair_check_needs_recheck`]).
    pub is_checked: &'a dyn Fn(&PairKey, PairCandidateReason) -> bool,
    /// Checked pairs whose verdict is asked again whatever tier finds them, or none ([`KnowledgePairChecks::recheck_pairs`]): they rank with the `Contradicts`
    /// tier.
    pub recheck: &'a [PairKey],
    pub limit: usize,
    /// An entry's kind, title and author (survey entries and the same author are left out); `None`: neither applies.
    pub entry_of: Option<&'a dyn Fn(&str) -> Option<PairCheckEntryInfo>>,
    /// An entry's body, read only for close saved posts by different authors (the `Opposed` tier); `None`: no pair is found that way.
    pub body_of: Option<&'a dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<String>>>>,
}

/// Whether an entry surveys others rather than taking a side (a synthesis, or a note titled as a map, audit, hub, register, index or overview: `is_survey_entry`,
/// the same test contradictions use): never checked.
pub fn is_pair_check_meta_entry(info: Option<&PairCheckEntryInfo>) -> bool {
    info.is_some_and(|info| is_survey_entry(&info.kind, info.title.as_deref().unwrap_or("")))
}

/// "Different values for the same decision": the other entry is among an entry's this many nearest by meaning.
pub const PAIR_CHECK_ALTERNATIVE_NEIGHBOURS: usize = 6;
/// … and a Tool or Tactic of each, not shared, names the same subject: at least this many content words in common.
pub const PAIR_CHECK_ALTERNATIVE_WORDS: usize = 2;
/// "Different numbers for one claim": the two concepts' vectors at least this close. Same-type concept names sit close together under multilingual-e5-small
/// (`search/concept_merges.rs`); on the live graph of 2026-10-28 the warm-up claims ("Warm up the account for 48 hours before posting", "TikTok account warm-up",
/// "3-5 days of warming up", "Warm up each account for 3 days", "Warm up the TikTok account for 5-7 days") are 0.93–0.98 from one another and the
/// accounts-per-device ones ("Create TikTok accounts (2–3 maximum per device)", "One new device for each US number/TikTok account", "5 TikTok accounts on each
/// iPhone") 0.91–0.93; the name rule ([`numbers_only_differ`]) does the rest.
pub const PAIR_CHECK_NUMBERS_MIN_SIMILARITY: f64 = 0.9;

/// [`claim_numbers`]' answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimNumbers {
    pub numbers: IndexSet<String>,
    pub words: IndexSet<String>,
}

/// A claim name's numbers ("5-7 days" → 5, 7; "One new device" → 1) and the words it is about otherwise.
pub fn claim_numbers(name: &str) -> ClaimNumbers {
    todo!()
}

/// Whether two claim names say the same thing but for their numbers: their numbers differ and neither's holds the other's (the same claim, one adding a detail:
/// "Get keywords from 1-2 star reviews of top 30 competitors" / "competitors' 1 and 2 star reviews"), except that advice with no number may leave the number unsaid
/// ("TikTok account warm-up" / "Warm up the TikTok account for 5-7 days": `unsaid`, true by default in TS; a result or metric without one is the same figure
/// unstated); and the words they are about otherwise overlap: two or more shared, at least half of the longer name's ("Create TikTok accounts (2–3 maximum per
/// device)" / "One new device for each US number/TikTok account"; not "Warm up the account for 48 hours before posting" / "2 posts per account per day").
pub fn numbers_only_differ(x: &ClaimNumbers, y: &ClaimNumbers, unsaid: bool) -> bool {
    todo!()
}

/// Whether two claim names give different figures: their numbers differ and neither's holds the other's, except that one with no number differs only when `unsaid`
/// (true by default in TS; advice may leave its number unsaid: "TikTok account warm-up" / "Warm up the TikTok account for 5-7 days").
pub fn numbers_differ(x: &ClaimNumbers, y: &ClaimNumbers, unsaid: bool) -> bool {
    todo!()
}

/// Whether one name is the other turned around: exactly one negates, and the rest overlaps (Jaccard ≥ 0.5). What a name says in parentheses is a clarification
/// ("One strong page per claim (no thousands of thin pages)"), not part of it.
pub fn negated_names(x: &str, y: &str) -> bool {
    todo!()
}

/// New candidate pairs (see the module header), tier by tier in [`PAIR_CHECK_REASONS`] order, closest first within a tier; meta entries left out (a survey entry
/// never takes part: [`is_pair_check_meta_entry`]; an entry linked to both concepts of a `contradicts` edge is not paired through it). Memory stays linear in the
/// entries plus the close pairs (each entry's nearest neighbours are kept bounded), and it yields to the event loop every 40 ms.
pub async fn pair_check_candidates(options: PairCheckCandidatesOptions<'_>) -> Vec<PairCandidate> {
    todo!()
}

// The pair checks' inbox

/// A pair-check task file: myKG's envelope plus the pair it checks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairCheckEnvelope {
    #[serde(flatten)]
    pub envelope: InboxTaskEnvelope,
    pub pair: PairKey,
}

/// One side of a pair check: the entry and the concepts it is linked to (empty: none known).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PairCheckSide<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub author: Option<&'a str>,
    pub handle: Option<&'a str>,
    pub concepts: &'a [KnowledgeConceptRef],
}
impl<'a> PairCheckSide<'a> {
    /// `{ ...entry, concepts }`.
    pub fn of(entry: &'a KnowledgeEntry, concepts: &'a [KnowledgeConceptRef]) -> Self {
        Self {
            id: &entry.meta.id,
            title: &entry.meta.title,
            body: &entry.body,
            author: entry.meta.author.as_deref(),
            handle: entry.meta.handle.as_deref(),
            concepts,
        }
    }
}

/// What a check shows of one entry's body: whole up to [`PAIR_CHECK_BODY_CHARS`], else its opening and the passages most relevant to the other entry
/// (`search/excerpts.rs`): the other's words, its concept names (those both are linked to count double), and first the `focus` concepts.
pub fn pair_check_excerpt(this: &PairCheckSide<'_>, other: &PairCheckSide<'_>, focus: &[KnowledgeConceptRef]) -> Excerpt {
    todo!()
}

/// The task's user message (input version [`PAIR_CHECK_INPUT_VERSION`]): both entries' titles, authors and bodies, a long body as excerpts chosen for relevance to
/// the other ([`pair_check_excerpt`]), and the names the note is to call them by (`side_names`: author, else handle, else a short title).
pub fn pair_check_input(a: &PairCheckSide<'_>, b: &PairCheckSide<'_>, focus: &[KnowledgeConceptRef]) -> String {
    todo!()
}

/// The entries of [`write_pair_check_task`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PairCheckTaskEntries<'a> {
    pub a: PairCheckSide<'a>,
    pub b: PairCheckSide<'a>,
    /// [`PairCandidate::focus`].
    pub focus: &'a [KnowledgeConceptRef],
}

/// Writes one pair-check task (temp + rename, as myKG does), with its input version; answers its id.
pub async fn write_pair_check_task(inbox_dir: &str, pair: &PairKey, entries: PairCheckTaskEntries<'_>, now: Date) -> Result<String> {
    todo!()
}

/// A [`KnowledgeRoundTaskSource`]'s task file: myKG's envelope plus the source's payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoundTaskEnvelope {
    #[serde(flatten)]
    pub envelope: InboxTaskEnvelope,
    pub payload: Value,
}

/// Writes one task of a round task source into the pair checks' inbox; answers its id.
pub async fn write_round_task(inbox_dir: &str, step: &str, task: &KnowledgeRoundTask, now: Date) -> Result<String> {
    todo!()
}

/// The id a task is written under (myKG's `_make_task_id`: its prompt and label), so the same input has the same id.
pub fn round_task_id(label: &str, system: &str, user: &str) -> String {
    todo!()
}

/// A source's answer text when it parses and the source accepts it for this payload, else `None`.
pub fn accepted_round_answer(source: &dyn KnowledgeRoundTaskSource, payload: &Value, answer: &str) -> Option<String> {
    todo!()
}

/// Removes one task's files (answer, `.done`, task).
pub async fn remove_pair_check_task(inbox_dir: &str, task_id: &str) -> Result<()> {
    todo!()
}

/// Before a round and after one (no broker on the inbox): records every answered task (an answer written just before a restart, or one the round did not record), a
/// pair check in `checks`, another step's in its source (`sources`, by step), except the tasks in `recorded` (the round recorded them already), and removes every
/// task file, answered or not: an item still worth asking is written again. Answers how many answers were recorded.
pub async fn harvest_pair_check_inbox(
    inbox_dir: &str,
    checks: &dyn PairCheckRecorder,
    sources: &IndexMap<String, Rc<dyn KnowledgeRoundTaskSource>>,
    recorded: &IndexSet<String>,
) -> Result<usize> {
    todo!()
}
