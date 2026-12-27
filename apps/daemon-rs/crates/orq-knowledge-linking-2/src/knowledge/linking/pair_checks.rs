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
use super::state::write_after;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeConceptRef, KnowledgeEntry};
use orq_config_3::config_pkg::{KnowledgePairCheckRecord, KnowledgePairChecksFile, KnowledgeRoundAttemptRecord, empty_knowledge_pair_checks_file, read_knowledge_pair_checks_file, serialize_knowledge_pair_checks_file};
use orq_knowledge_linking_1::knowledge::linking::context::KnowledgeLinkGraphView;
use orq_knowledge_linking_1::knowledge::linking::inbox::{INBOX_DIR, InboxTaskEnvelope, KnowledgeLinkingLogger, OUTBOX_DIR, read_envelope};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheck, KnowledgePairChecksPort, KnowledgeRoundTask, KnowledgeRoundTaskSource};
use orq_knowledge_search_1::knowledge::search::contradictions::{ContradictionSide, is_survey_entry, note_uses_side_letters, side_names, strip_non_conflict_sentences};
use orq_knowledge_search_1::knowledge::search::filters::normalize_author;
use orq_knowledge_search_3::knowledge::search::excerpts::{Excerpt, ExcerptConcept, ExcerptQuery, relevant_excerpt};
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions};
use rt::{LocalBoxFuture, Promise, Result, crypto, fs, intl, json, path, re, sort, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::LazyLock;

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
/// Weights of the other entry's concept names when choosing excerpts: a concept both are linked to counts double.
const OTHER_CONCEPT_WEIGHT: f64 = 1.0;
const SHARED_CONCEPT_WEIGHT: f64 = 2.0;
const YIELD_EVERY_MS: f64 = 40.0;
/// Attempt records kept at most (the least recent go first).
const ROUND_ATTEMPTS_MAX: usize = 2_000;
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
    let Some(record) = value.as_object() else { return Some(r#"The answer must be a JSON object {"verdict": …, "note": …}."#.to_owned()) };
    let extra: Vec<&str> = json::keys(record).into_iter().filter(|key| *key != "verdict" && *key != "note").collect();
    if !extra.is_empty() {
        let shown = extra[..extra.len().min(3)].join(", ");
        return Some(format!(r#"The answer has keys it must not have ({shown}): only "verdict" and "note"."#));
    }
    if record.get("verdict").and_then(Value::as_str).and_then(PairCheckVerdict::parse).is_none() {
        return Some(r#""verdict" must be one of "contradicts", "consistent", "unrelated"."#.to_owned());
    }
    let Some(note) = record.get("note").and_then(Value::as_str).filter(|note| !str16::trim(note).is_empty()) else {
        return Some(r#""note" must be a one-sentence string."#.to_owned());
    };
    if str16::len(note) > NOTE_MAX {
        return Some(format!(r#""note" must be at most {NOTE_MAX} characters: one or two whole sentences that state each side's claim."#));
    }
    if note_uses_side_letters(note) {
        return Some(r#""note" must name each side by its author (or handle, or a short title), not "A" and "B"."#.to_owned());
    }
    None
}

/// A validated answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairCheckAnswer {
    pub verdict: PairCheckVerdict,
    pub note: String,
}

/// A validated answer, or `None`. A `contradicts` note keeps only what conflicts.
pub fn parse_pair_check_answer(text: &str) -> Option<PairCheckAnswer> {
    let value = json::parse(text).ok()?;
    if validate_pair_check_answer(&value).is_some() {
        return None;
    }
    let verdict = PairCheckVerdict::parse(value.get("verdict")?.as_str()?)?;
    let note = value.get("note")?.as_str()?;
    // A disagreement's note keeps only what conflicts: its padding about mere differences of choice goes.
    let note = if verdict == PairCheckVerdict::Contradicts { strip_non_conflict_sentences(note) } else { str16::trim(note).to_owned() };
    Some(PairCheckAnswer { verdict, note })
}

/// The two ids in order (as UTF-16 strings).
fn sorted<'a>(x: &'a str, y: &'a str) -> (&'a str, &'a str) {
    if str16::compare(x, y) == Ordering::Less { (x, y) } else { (y, x) }
}
fn pair_key(a: &str, b: &str) -> String {
    let (x, y) = sorted(a, b);
    format!("{x} {y}")
}
/// The pair with its ids sorted, each with its hash.
fn in_order(pair: &PairKey) -> PairKey {
    let PairKey { a, b, hash_a, hash_b } = pair.clone();
    if sorted(&a, &b).0 == a { PairKey { a, b, hash_a, hash_b } } else { PairKey { a: b, b: a, hash_a: hash_b, hash_b: hash_a } }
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
    let PairKey { a, b, hash_a, hash_b } = in_order(pair);
    format!("pair {a} {b} {hash_a} {hash_b}")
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
    by_key: RefCell<IndexMap<String, Rc<KnowledgePairCheckRecord>>>,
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
        let path = &self.options.path;
        let mut file = empty_knowledge_pair_checks_file();
        if let Ok(text) = fs::read_file_to_string(path).await {
            match json::parse(&text) {
                Ok(value) => file = read_knowledge_pair_checks_file(&value),
                Err(_) => {
                    let time = re!(r"[:.]", "g").replace(&self.now(), "-");
                    let aside = format!("{path}.unreadable-{time}");
                    let _ = fs::rename(path, &aside).await;
                    self.warn("knowledge pair checks: pair-checks.json did not read; moved aside", json!({ "aside": aside }));
                }
            }
        }
        let by_key = file.checks.iter().map(|record| (pair_key(&record.a, &record.b), Rc::new(record.clone()))).collect();
        let attempts = file.attempts.iter().map(|record| (record.key.clone(), record.clone())).collect();
        self.file.replace(file);
        self.by_key.replace(by_key);
        self.attempts.replace(attempts);
        self.listeners.emit(&());
    }
    /// Whether rounds gave up on this item ([`ROUND_TASK_MAX_ATTEMPTS`]): no round asks it again.
    pub fn gave_up(&self, item_key: &str) -> bool {
        self.attempts.borrow().get(item_key).is_some_and(|record| record.gave_up_at.is_some())
    }
    /// A round handed this item out and ended without an acceptable answer: counted, persisted, and after [`ROUND_TASK_MAX_ATTEMPTS`] such rounds it is given
    /// up on. Answers whether it is now.
    pub async fn failed_attempt(&self, item: RoundAttemptItem<'_>) -> bool {
        let previous = self.attempts.borrow().get(item.key).cloned();
        if previous.as_ref().is_some_and(|previous| previous.gave_up_at.is_some()) {
            return true;
        }
        let at = self.now();
        let (failures, extra) = previous.map_or_else(|| (1, Map::new()), |previous| (previous.failures + 1, previous.extra));
        let gave_up = failures >= ROUND_TASK_MAX_ATTEMPTS;
        let record = KnowledgeRoundAttemptRecord {
            key: item.key.to_owned(),
            step: item.step.to_owned(),
            label: item.label.to_owned(),
            failures,
            last_at: at.clone(),
            gave_up_at: gave_up.then_some(at),
            extra,
        };
        {
            // The least recent go first (the order is that of their last attempt).
            let mut attempts = self.attempts.borrow_mut();
            attempts.shift_remove(item.key);
            attempts.insert(item.key.to_owned(), record);
            while attempts.len() > ROUND_ATTEMPTS_MAX {
                attempts.shift_remove_index(0);
            }
            self.file.borrow_mut().attempts = attempts.values().cloned().collect();
        }
        self.save().await;
        if gave_up {
            self.warn(
                "knowledge pair checks: a round task got no acceptable answer in several rounds; it is not asked again",
                json!({ "step": item.step, "label": item.label, "failures": failures }),
            );
        }
        gave_up
    }
    /// The item was answered: its failed attempts are forgotten.
    pub async fn answered(&self, item_key: &str) {
        if self.attempts.borrow_mut().shift_remove(item_key).is_none() {
            return;
        }
        self.file.borrow_mut().attempts = self.attempts.borrow().values().cloned().collect();
        self.save().await;
    }
    /// Whether this pair was checked at exactly these content hashes, on an input that still counts: given `long_body` (whether an entry's body is longer than
    /// [`PAIR_CHECK_V1_BODY_CHARS`]), a check [`pair_check_needs_recheck`] reads as not checked, so the pair is a candidate again.
    pub fn is_checked(&self, pair: &PairKey, long_body: Option<&dyn Fn(&str) -> bool>, reason: Option<PairCandidateReason>) -> bool {
        let Some(record) = self.by_key.borrow().get(&pair_key(&pair.a, &pair.b)).cloned() else { return false };
        if record.hash_a != pair.hash_a || record.hash_b != pair.hash_b {
            return false;
        }
        long_body.is_none_or(|long_body| !pair_check_needs_recheck((&*record).into(), long_body, reason))
    }
    /// The pairs of current `contradicts` checks before input version 5, to ask again once whichever tier finds them, or none ([`pair_check_candidates`]'
    /// `recheck`): their notes may call the sides "A" and "B" (before 4) or bundle a difference of choice with the conflict (before 5).
    pub fn recheck_pairs(&self) -> Vec<PairKey> {
        let mut out = Vec::new();
        for record in self.current_checks() {
            if record.verdict == PairCheckVerdict::Contradicts && record.input_version.unwrap_or(1) < PAIR_CHECK_INPUT_VERSION {
                let KnowledgePairCheckRecord { a, b, hash_a, hash_b, .. } = &*record;
                out.push(PairKey { a: a.clone(), b: b.clone(), hash_a: hash_a.clone(), hash_b: hash_b.clone() });
            }
        }
        out
    }
    /// The entries of current checks that may need asking again ([`pair_check_needs_recheck`]), sorted: those of `contradicts` checks before version 5 and of
    /// `consistent` or `unrelated` checks on version 1 (their bodies' lengths decide).
    pub fn recheck_entry_ids(&self) -> Vec<String> {
        let mut out: IndexSet<String> = IndexSet::new();
        for record in self.current_checks() {
            if pair_check_needs_recheck((&*record).into(), &|_| true, None) {
                out.insert(record.a.clone());
                out.insert(record.b.clone());
            }
        }
        let mut out: Vec<String> = out.into_iter().collect();
        sort::sort(&mut out);
        out
    }
    /// Records a check on input `input_version` (TS's default: [`PAIR_CHECK_INPUT_VERSION`]), replacing the pair's earlier one, and persists it. A write that
    /// fails is logged.
    pub async fn record(&self, pair: &PairKey, verdict: PairCheckVerdict, note: Option<&str>, input_version: i64) {
        let PairKey { a, b, hash_a, hash_b } = in_order(pair);
        let key = format!("{a} {b}");
        let extra = self.by_key.borrow().get(&key).map(|previous| previous.extra.clone()).unwrap_or_default();
        let record = KnowledgePairCheckRecord {
            a,
            b,
            hash_a,
            hash_b,
            verdict,
            note: note.map(str::to_owned),
            checked_at: self.now(),
            input_version: Some(input_version),
            extra,
        };
        self.by_key.borrow_mut().insert(key, Rc::new(record));
        self.file.borrow_mut().checks = self.by_key.borrow().values().map(|record| (**record).clone()).collect();
        self.save().await;
        self.listeners.emit(&());
    }
    /// Entries were edited or deleted: checks involving them may have gone stale.
    pub fn entries_changed(&self, ids: &[String]) {
        let changed: HashSet<&String> = ids.iter().collect();
        let involved = self.by_key.borrow().values().any(|record| changed.contains(&record.a) || changed.contains(&record.b));
        if involved {
            self.listeners.emit(&());
        }
    }
    /// Resolves once every write asked for so far has landed.
    pub fn flush(&self) -> Promise<()> {
        self.chain.borrow().clone()
    }

    fn now(&self) -> String {
        (self.options.now)().to_iso_string().unwrap_or_default()
    }
    fn warn(&self, message: &str, meta: Value) {
        if let Some(logger) = &self.options.logger {
            logger.warn(message, meta);
        }
    }
    fn is_current(&self, record: &KnowledgePairCheckRecord) -> bool {
        let hash_of = |id: &str| (self.options.hash_of)(id);
        hash_of(&record.a).as_ref() == Some(&record.hash_a) && hash_of(&record.b).as_ref() == Some(&record.hash_b)
    }
    fn current_checks(&self) -> Vec<Rc<KnowledgePairCheckRecord>> {
        let records: Vec<_> = self.by_key.borrow().values().cloned().collect();
        records.into_iter().filter(|record| self.is_current(record)).collect()
    }
    fn save(&self) -> Promise<()> {
        if self.file.borrow().read_only {
            return self.flush();
        }
        let text = serialize_knowledge_pair_checks_file(&self.file.borrow());
        let written = write_after(self.flush(), self.options.path.clone(), text);
        let logger = self.options.logger.clone();
        let landed = rt::spawn(async move {
            if let (Err(error), Some(logger)) = (written.await, logger) {
                logger.warn("knowledge pair checks: pair-checks.json could not be written", json!({ "error": error.to_string() }));
            }
        });
        self.chain.replace(landed.clone());
        landed
    }
}
impl KnowledgePairChecksPort for KnowledgePairChecks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        self.current_checks().iter().map(|record| to_check(record)).collect()
    }
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck> {
        let record = self.by_key.borrow().get(&pair_key(a, b)).cloned()?;
        self.is_current(&record).then(|| to_check(&record))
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

fn to_check(record: &KnowledgePairCheckRecord) -> KnowledgePairCheck {
    KnowledgePairCheck {
        a: record.a.clone(),
        b: record.b.clone(),
        verdict: record.verdict,
        note: record.note.clone(),
        checked_at: record.checked_at.clone(),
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
    let version = record.input_version.unwrap_or(1);
    if record.verdict == PairCheckVerdict::Contradicts {
        return version < 5;
    }
    if reason == Some(PairCandidateReason::Numbers) {
        return version < 4;
    }
    version < 2 && (long_body(record.a) || long_body(record.b))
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
const ALTERNATIVE_TYPES: &[&str] = &["Tool", "Tactic"];
/// Concept types whose negation reads as opposite advice. Not Rule or Guideline: those are named after what they forbid ("Hidden Features" / "No hidden,
/// dormant, or undocumented features").
const NEGATION_TYPES: &[&str] = &["Tactic", "Tool", "Metric", "Result"];

type Words = LazyLock<HashSet<&'static str>>;
macro_rules! words {
    ($($word:literal)+) => { LazyLock::new(|| HashSet::from([$($word),+])) };
}
/// Words that turn advice around ("Never one trial per IP"); the rest of the names must overlap this much.
static NEGATION_WORDS: Words = words!["not" "no" "never" "avoid" "without" "dont" "don" "cannot" "cant" "stop" "against" "non" "nor"];
const NEGATION_MIN_JACCARD: f64 = 0.5;
static GLUE_WORDS: Words = words![
    "the" "a" "an" "of" "for" "to" "and" "or" "with" "by" "at" "from" "as" "is" "your" "you" "its" "it" "in" "on" "use" "using" "used" "via" "per" "into"
];

/// A concept name's words: lower case, no accents, plurals folded ("proxies" → "proxy").
fn name_words(name: &str) -> Vec<String> {
    let name = if name.is_ascii() { Cow::Borrowed(name) } else { Cow::Owned(str16::nfkd(name)) };
    let mut out = Vec::new();
    let mut word = String::new();
    // The accents and apostrophes go; whatever else is no letter or digit ends a word.
    for c in name.chars().filter(|c| !matches!(c, '\u{300}'..='\u{36f}' | '\'' | '’')).chain([' ']) {
        if c.is_ascii_alphanumeric() {
            word.push(c.to_ascii_lowercase());
        } else if !word.is_empty() {
            out.push(singular(std::mem::take(&mut word)));
        }
    }
    out
}
fn singular(mut word: String) -> String {
    if word.len() > 4 && word.ends_with("ies") {
        word.truncate(word.len() - 3);
        word.push('y');
    } else if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        word.pop();
    }
    word
}

/// Words that say what a name is about: no glue words, numbers or words under 3 letters.
fn content_words(name: &str) -> IndexSet<String> {
    let says = |word: &String| word.len() >= 3 && !GLUE_WORDS.contains(&**word) && !NEGATION_WORDS.contains(&**word) && !word.bytes().all(|b| b.is_ascii_digit());
    name_words(name).into_iter().filter(says).collect()
}

/// "Different numbers for one claim": the two concepts' vectors at least this close. Same-type concept names sit close together under multilingual-e5-small
/// (`search/concept_merges.rs`); on the live graph of 2026-10-28 the warm-up claims ("Warm up the account for 48 hours before posting", "TikTok account warm-up",
/// "3-5 days of warming up", "Warm up each account for 3 days", "Warm up the TikTok account for 5-7 days") are 0.93–0.98 from one another and the
/// accounts-per-device ones ("Create TikTok accounts (2–3 maximum per device)", "One new device for each US number/TikTok account", "5 TikTok accounts on each
/// iPhone") 0.91–0.93; the name rule ([`numbers_only_differ`]) does the rest.
pub const PAIR_CHECK_NUMBERS_MIN_SIMILARITY: f64 = 0.9;

/// Claim types that say what to do: one with no number may leave unsaid a number another gives ([`numbers_only_differ`]).
const ADVICE_TYPES: &[&str] = &["Tactic", "Rule", "Guideline"];
/// Words that only say what a number counts: left out of the words a claim is about.
static UNIT_WORDS: Words = words![
    "second" "sec" "minute" "min" "hour" "hr" "day" "daily" "week" "weekly" "month" "monthly" "year" "time" "max" "maximum" "minimum" "least" "most" "each"
    "every" "first" "only"
];

/// Words for small numbers, read as the numbers they are ("One new device for each account" → 1).
fn number_word(word: &str) -> Option<&'static str> {
    Some(match word {
        "one" | "single" | "once" => "1",
        "two" | "twice" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "ten" => "10",
        // TS looks the word up in an object literal, whose prototype has this one: a number of its own there too.
        "constructor" => "constructor",
        _ => return None,
    })
}

/// [`claim_numbers`]' answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimNumbers {
    pub numbers: IndexSet<String>,
    pub words: IndexSet<String>,
}

/// A claim name's numbers ("5-7 days" → 5, 7; "One new device" → 1) and the words it is about otherwise.
pub fn claim_numbers(name: &str) -> ClaimNumbers {
    let mut numbers: IndexSet<String> = re!(r"\d+(?:[.,]\d+)*", "g").match_strs(name).into_iter().map(str::to_owned).collect();
    let mut words = IndexSet::new();
    for word in name_words(name) {
        if word.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        if let Some(number) = number_word(&word) {
            numbers.insert(number.to_owned());
            continue;
        }
        if GLUE_WORDS.contains(&*word) || UNIT_WORDS.contains(&*word) || word.len() < 2 {
            continue;
        }
        // "warming" / "warm", "posting" / "post", "hosted" / "host".
        let stem = match word.len() {
            6.. if word.ends_with("ing") => &word[..word.len() - 3],
            5.. if word.ends_with("ed") => &word[..word.len() - 2],
            _ => &word,
        };
        words.insert(stem.to_owned());
    }
    ClaimNumbers { numbers, words }
}

/// Whether two claim names say the same thing but for their numbers: their numbers differ and neither's holds the other's (the same claim, one adding a detail:
/// "Get keywords from 1-2 star reviews of top 30 competitors" / "competitors' 1 and 2 star reviews"), except that advice with no number may leave the number unsaid
/// ("TikTok account warm-up" / "Warm up the TikTok account for 5-7 days": `unsaid`, true by default in TS; a result or metric without one is the same figure
/// unstated); and the words they are about otherwise overlap: two or more shared, at least half of the longer name's ("Create TikTok accounts (2–3 maximum per
/// device)" / "One new device for each US number/TikTok account"; not "Warm up the account for 48 hours before posting" / "2 posts per account per day").
pub fn numbers_only_differ(x: &ClaimNumbers, y: &ClaimNumbers, unsaid: bool) -> bool {
    if !numbers_differ(x, y, unsaid) {
        return false;
    }
    let shared = x.words.iter().filter(|word| y.words.contains(*word)).count();
    shared >= 2 && shared * 2 >= x.words.len().max(y.words.len())
}

/// Whether two claim names give different figures: their numbers differ and neither's holds the other's, except that one with no number differs only when `unsaid`
/// (true by default in TS; advice may leave its number unsaid: "TikTok account warm-up" / "Warm up the TikTok account for 5-7 days").
pub fn numbers_differ(x: &ClaimNumbers, y: &ClaimNumbers, unsaid: bool) -> bool {
    let (small, large) = if x.numbers.len() <= y.numbers.len() { (&x.numbers, &y.numbers) } else { (&y.numbers, &x.numbers) };
    if large.is_empty() {
        return false;
    }
    if small.is_empty() { unsaid } else { !small.iter().all(|number| large.contains(number)) }
}

/// Whether one name is the other turned around: exactly one negates, and the rest overlaps (Jaccard ≥ 0.5). What a name says in parentheses is a clarification
/// ("One strong page per claim (no thousands of thin pages)"), not part of it.
pub fn negated_names(x: &str, y: &str) -> bool {
    negated_words(&negation_words(x), &negation_words(y))
}

/// What [`negated_names`] reads of a name: whether it negates, and its other words.
struct NegationWords {
    negates: bool,
    rest: HashSet<String>,
}
fn negation_words(name: &str) -> NegationWords {
    let words = name_words(&re!(r"\([^)]*\)", "g").replace(name, " "));
    NegationWords {
        negates: words.iter().any(|word| NEGATION_WORDS.contains(&**word)),
        rest: words.into_iter().filter(|word| !NEGATION_WORDS.contains(&**word) && !GLUE_WORDS.contains(&**word)).collect(),
    }
}
fn negated_words(x: &NegationWords, y: &NegationWords) -> bool {
    if x.negates == y.negates {
        return false;
    }
    let shared = x.rest.intersection(&y.rest).count();
    let union = x.rest.len() + y.rest.len() - shared;
    union > 0 && shared as f64 / union as f64 >= NEGATION_MIN_JACCARD
}

/// Whether an entry is a saved post (a post, thread, article, video…), not a note, research note or synthesis.
fn is_saved_post(info: Option<&PairCheckEntryInfo>) -> bool {
    info.is_some_and(|info| {
        let kind = str16::trim(&info.kind);
        // The user's or a research agent's own notes.
        !re!(r"^(research[ _-]?)?notes?$", "i").test(kind) && kind.to_lowercase() != "synthesis"
    })
}

/// Concept types that name the platform, a company or a person an entry is about: their words are no subject of opposite advice (two TikTok guides both name
/// TikTok).
const ENTITY_TYPES: &[&str] = &["Channel", "App", "Platform", "Organization", "Company", "Person", "Brand"];
/// Words of Tool names that say what kind of thing it is, not which ("App-intelligence tool", "Free online address generators").
static GENERIC_TOOL_WORDS: Words = words!["tool" "app" "free" "online" "paid" "service" "software" "platform" "website" "site" "account"];
/// Words that put a mention on the negative side when they stand within [`STANCE_WINDOW`] words of it: advice against it ("do not use", "avoid", "never", "stay
/// away"), or that the platform sees it ("detects", "knows", "flagged", "banned"). Matched on [`name_words`] (lower case, no apostrophes, plurals folded);
/// `avoid…` and `detect…` by prefix.
static NEGATIVE_WORDS: Words = words![
    "not" "no" "never" "stop" "against" "without" "nor" "dont" "doesnt" "wont" "cant" "cannot" "isnt" "arent" "shouldnt" "didnt"
    "wasnt" "away" "know" "flag" "flagged" "flagging" "ban" "banned" "shadowban" "shadowbanned" "blocked" "useless" "waste"
];
/// Words that put a mention (with no negative word near) on the side of using it ("I use NordVPN", "buy an ISP proxy", "host your own VPN").
static USE_WORDS: Words = words![
    "use" "using" "install" "installed" "buy" "bought" "connect" "connected" "host" "hosted" "run" "running" "recommend" "recommended"
    "work" "works" "worked" "pick" "choose" "get" "got" "need" "try" "set" "setup" "add" "download"
];
/// How many words either side of a mention its stance is read from.
const STANCE_WINDOW: usize = 4;
fn is_negative(word: &str) -> bool {
    NEGATIVE_WORDS.contains(word) || word.starts_with("avoid") || word.starts_with("detect")
}
/// A negative word stands near a mention.
const AGAINST: u8 = 1;
/// A use word does, and no negative one.
const FOR: u8 = 2;

/// An entry's stance per word, from each mention in its title and body: [`AGAINST`] and [`FOR`] bits. A mention with neither says nothing.
fn stances(title: &str, body: &str) -> HashMap<String, u8> {
    let mut out: HashMap<String, u8> = HashMap::new();
    for sentence in re!(r"(?<=[.!?])\s+|\n+").split(&format!("{title}\n{body}")) {
        let words = name_words(sentence);
        for (i, word) in words.iter().enumerate() {
            let near = &words[i.saturating_sub(STANCE_WINDOW)..(i + STANCE_WINDOW + 1).min(words.len())];
            let bit = if near.iter().any(|word| is_negative(word)) {
                AGAINST
            } else if near.iter().any(|word| USE_WORDS.contains(&**word)) {
                FOR
            } else {
                continue;
            };
            *out.entry(word.clone()).or_default() |= bit;
        }
    }
    out
}

/// The word two entries (their concepts and [`stances`]) give opposite advice about: a content word of a Tool of either (not a word of their platforms, companies
/// or people: [`ENTITY_TYPES`]) that both name, one negatively and the other as something to use ("do not use NordVPN" / "I use NordVPN"; "TikTok knows you're
/// using a VPN" / "host your own VPN"). The first such word of the Tools in order.
fn opposed_subject(a: (&[KnowledgeConceptRef], &HashMap<String, u8>), b: (&[KnowledgeConceptRef], &HashMap<String, u8>)) -> Option<String> {
    let entity: HashSet<String> =
        a.0.iter().chain(b.0).filter(|concept| ENTITY_TYPES.contains(&&*concept.r#type)).flat_map(|concept| name_words(&concept.name)).collect();
    let tool_words = |concepts: &[KnowledgeConceptRef]| -> IndexSet<String> {
        let words = concepts.iter().filter(|concept| concept.r#type == "Tool").flat_map(|concept| content_words(&concept.name));
        words.filter(|word| !entity.contains(word) && !GENERIC_TOOL_WORDS.contains(&**word)).collect()
    };
    let other = tool_words(b.0);
    tool_words(a.0).into_iter().filter(|word| other.contains(word)).find(|word| {
        let (x, y) = (a.1.get(word).copied().unwrap_or(0), b.1.get(word).copied().unwrap_or(0));
        (x & AGAINST != 0 && y & FOR != 0) || (y & AGAINST != 0 && x & FOR != 0)
    })
}

/// A candidate's rank within its tier: 0, saved posts by different authors; 1, different authors with a note or research note on one side; 2, one author's own
/// entries (a research agent's notes among them). Without entry info every pair ranks 0.
fn pair_check_priority(a: Option<&PairCheckEntryInfo>, b: Option<&PairCheckEntryInfo>, same_author: bool) -> usize {
    if same_author {
        return 2;
    }
    if a.is_none() || b.is_none() || (is_saved_post(a) && is_saved_post(b)) { 0 } else { 1 }
}

/// The index in [`PAIR_CHECK_REASONS`].
fn tier_of(reason: PairCandidateReason) -> usize {
    PAIR_CHECK_REASONS.iter().position(|known| *known == reason).unwrap_or(PAIR_CHECK_REASONS.len())
}

fn dot(x: &[f32], y: &[f32]) -> f64 {
    let mut sum = 0.0;
    for (a, b) in x.iter().zip(y) {
        sum += f64::from(*a) * f64::from(*b);
    }
    sum
}

/// A slice of work: a turn of the event loop once [`YIELD_EVERY_MS`] is used up.
struct Slice {
    since: f64,
}
impl Slice {
    fn new() -> Self {
        Self { since: rt::time::monotonic_ms() }
    }
    fn due(&self) -> bool {
        rt::time::monotonic_ms() - self.since >= YIELD_EVERY_MS
    }
    async fn breathe(&mut self) {
        if !self.due() {
            return;
        }
        rt::promise::tick().await;
        self.since = rt::time::monotonic_ms();
    }
}

/// An entry's concepts.
struct Linked {
    concepts: Rc<[KnowledgeConceptRef]>,
    concept_ids: HashSet<String>,
}

/// An entry with a vector.
struct Row<'a> {
    id: &'a str,
    entry: &'a Linked,
    vector: &'a [f32],
}

/// A claim-like concept with a vector, and the entries linked to it.
struct Claim<'a> {
    concept: &'a KnowledgeConceptRef,
    name: ClaimNumbers,
    vector: Rc<[f32]>,
    entries: &'a [&'a str],
}

/// A row's closest others, best first; of equals the first offered stays ahead.
#[derive(Clone, Copy, Default)]
struct Nearest {
    count: usize,
    best: [(usize, f64); PAIR_CHECK_ALTERNATIVE_NEIGHBOURS],
}
impl Nearest {
    fn offer(&mut self, other: usize, similarity: f64) {
        let mut at = self.count;
        if at < self.best.len() {
            self.count += 1;
        } else if similarity > self.best[at - 1].1 {
            at -= 1;
        } else {
            return;
        }
        while at > 0 && self.best[at - 1].1 < similarity {
            self.best[at] = self.best[at - 1];
            at -= 1;
        }
        self.best[at] = (other, similarity);
    }
    fn holds(&self, other: usize) -> bool {
        self.best[..self.count].iter().any(|(known, _)| *known == other)
    }
}

/// What is read of a concept's name, once per concept.
struct PerConcept<T> {
    read: fn(&str) -> T,
    known: HashMap<String, Rc<T>>,
}
impl<T> PerConcept<T> {
    fn new(read: fn(&str) -> T) -> Self {
        Self { read, known: HashMap::new() }
    }
    fn of(&mut self, concept: &KnowledgeConceptRef) -> Rc<T> {
        if let Some(known) = self.known.get(&concept.id) {
            return known.clone();
        }
        let read = Rc::new((self.read)(&concept.name));
        self.known.insert(concept.id.clone(), read.clone());
        read
    }
}

/// The candidates so far, by `<a> <b>`.
struct Found<'a> {
    options: PairCheckCandidatesOptions<'a>,
    pairs: IndexMap<String, PairCandidate>,
}
impl Found<'_> {
    fn consider(&mut self, x: &str, y: &str, similarity: Option<f64>, reason: PairCandidateReason, focus: &[&KnowledgeConceptRef]) {
        if x == y {
            return;
        }
        let (a, b) = sorted(x, y);
        let key = format!("{a} {b}");
        if let Some(seen) = self.pairs.get_mut(&key) {
            let was = tier_of(seen.reason);
            let mut now = tier_of(reason);
            // A pair checked before is a candidate only for what asks it again ("numbers" asks a version-3 "consistent" again, "alternatives" does not): it keeps
            // that tier and focus.
            if now < was && (self.options.is_checked)(&seen.pair, reason) {
                now = PAIR_CHECK_REASONS.len();
            }
            if now < was {
                seen.reason = reason;
                seen.focus.clear();
            }
            if now <= was {
                for concept in focus {
                    if !seen.focus.iter().any(|known| known.id == concept.id) {
                        seen.focus.push((*concept).clone());
                    }
                }
            }
            return;
        }
        let hash_of = |id: &str| (self.options.hash_of)(id).filter(|hash| !hash.is_empty());
        let (Some(hash_a), Some(hash_b)) = (hash_of(a), hash_of(b)) else { return };
        let pair = PairKey { a: a.to_owned(), b: b.to_owned(), hash_a, hash_b };
        if (self.options.is_checked)(&pair, reason) {
            return;
        }
        self.pairs.insert(key, PairCandidate { pair, similarity, reason, focus: focus.iter().map(|concept| (*concept).clone()).collect() });
    }
}

/// New candidate pairs (see the module header), tier by tier in [`PAIR_CHECK_REASONS`] order, closest first within a tier; meta entries left out (a survey entry
/// never takes part: [`is_pair_check_meta_entry`]; an entry linked to both concepts of a `contradicts` edge is not paired through it). Memory stays linear in the
/// entries plus the close pairs (each entry's nearest neighbours are kept bounded), and it yields to the event loop every 40 ms.
pub async fn pair_check_candidates(options: PairCheckCandidatesOptions<'_>) -> Vec<PairCandidate> {
    let index = options.view.vectors();
    let good = index.thresholds().map(|thresholds| thresholds.good);
    let mut slice = Slice::new();
    let info_of = |id: &str| options.entry_of.and_then(|entry_of| entry_of(id));
    let mut entries: HashMap<&str, Linked> = HashMap::new();
    let mut entries_of_concept: IndexMap<String, Vec<&str>> = IndexMap::new();
    let mut ids: Vec<&str> = Vec::new();
    for id in options.ids {
        if is_pair_check_meta_entry(info_of(id).as_ref()) {
            continue;
        }
        let concepts = options.view.concepts_of(id);
        ids.push(id);
        for concept in concepts.iter() {
            entries_of_concept.entry(concept.id.clone()).or_default().push(id);
        }
        entries.insert(id, Linked { concept_ids: concepts.iter().map(|concept| concept.id.clone()).collect(), concepts });
    }
    let links = |id: &str, concept: &str| entries.get(id).is_some_and(|entry| entry.concept_ids.contains(concept));
    let authors_of = |id: &str| -> Vec<String> {
        let info = info_of(id).unwrap_or_default();
        [info.author, info.handle].into_iter().flatten().filter(|name| !str16::trim(name).is_empty()).map(|name| normalize_author(&name)).collect()
    };
    let same_author = |a: &str, b: &str| -> bool {
        let x = authors_of(a);
        authors_of(b).iter().any(|name| x.contains(name))
    };
    let vectors: HashMap<&str, Rc<[f32]>> = ids.iter().filter_map(|id| Some((*id, index.entry_vector(id)?))).collect();
    let similarity = |a: &str, b: &str| -> Option<f64> {
        let (x, y) = (vectors.get(a)?, vectors.get(b)?);
        (x.len() == y.len()).then(|| dot(x, y))
    };
    let mut found = Found { options, pairs: IndexMap::new() };
    let ref_of = |entry_id: &str, concept_id: &str| entries.get(entry_id)?.concepts.iter().find(|concept| concept.id == concept_id);

    // Joined by a `contradicts` edge between their concepts (any similarity); an entry linked to both concepts of the edge reports that disagreement rather
    // than taking a side: not for this edge.
    for (concept, sides) in &entries_of_concept {
        for other in options.view.contradicting(concept) {
            for a in sides {
                if slice.due() {
                    slice.breathe().await;
                }
                if links(a, &other) {
                    continue;
                }
                for b in entries_of_concept.get(&other).into_iter().flatten() {
                    if a != b && !links(b, concept) {
                        let focus: Vec<&KnowledgeConceptRef> = ref_of(a, concept).into_iter().chain(ref_of(b, &other)).collect();
                        found.consider(a, b, similarity(a, b), PairCandidateReason::Contradicts, &focus);
                    }
                }
            }
        }
        slice.breathe().await;
    }
    // A verdict to ask again (a `contradicts` one whose note calls the sides "A" and "B"), whichever tier finds it.
    for pair in options.recheck {
        if entries.contains_key(&*pair.a) && entries.contains_key(&*pair.b) {
            found.consider(&pair.a, &pair.b, similarity(&pair.a, &pair.b), PairCandidateReason::Contradicts, &[]);
        }
    }

    // Different numbers for one claim: claim concepts of one type with different figures, whose names differ only in their numbers at a close concept vector, or
    // that answer the same question (`same_question`: "Warm up the account for 48 hours before posting" / "3-5 days of warming up"), on entries by different
    // authors that do not both link either.
    let mut claims: IndexMap<&str, Vec<Claim<'_>>> = IndexMap::new();
    for (concept_id, sides) in &entries_of_concept {
        let Some(concept) = sides.first().and_then(|entry| ref_of(entry, concept_id)) else { continue };
        if !PAIR_CHECK_TYPES.contains(&&*concept.r#type) {
            continue;
        }
        let Some(vector) = options.view.concept_vector(concept_id) else { continue };
        claims.entry(&concept.r#type).or_default().push(Claim { concept, name: claim_numbers(&concept.name), vector, entries: sides });
    }
    for (r#type, list) in &claims {
        let unsaid = ADVICE_TYPES.contains(r#type);
        for (i, x) in list.iter().enumerate() {
            // One of the two has a number: from each numbered concept, each pair once.
            if x.name.numbers.is_empty() {
                continue;
            }
            for (j, y) in list.iter().enumerate() {
                if j == i || (j < i && !y.name.numbers.is_empty()) {
                    continue;
                }
                if !numbers_differ(&x.name, &y.name, unsaid) || x.vector.len() != y.vector.len() {
                    continue;
                }
                let same_claim = dot(&x.vector, &y.vector) >= PAIR_CHECK_NUMBERS_MIN_SIMILARITY && numbers_only_differ(&x.name, &y.name, unsaid);
                if !same_claim && !options.view.same_question(x.concept, y.concept) {
                    continue;
                }
                for a in x.entries {
                    if links(a, &y.concept.id) {
                        continue;
                    }
                    for b in y.entries {
                        if a != b && !links(b, &x.concept.id) && !same_author(a, b) {
                            found.consider(a, b, similarity(a, b), PairCandidateReason::Numbers, &[x.concept, y.concept]);
                        }
                    }
                }
            }
            if slice.due() {
                slice.breathe().await;
            }
        }
    }

    if let Some(good) = good {
        // Every close pair once, and each entry's nearest neighbours (for "alternatives"): rows in id order, so a tie keeps the smaller id; a bounded best-first
        // list per row.
        let mut rows: Vec<&str> = vectors.keys().copied().collect();
        sort::sort(&mut rows);
        let rows: Vec<Row<'_>> = rows.iter().filter_map(|id| Some(Row { id, entry: entries.get(id)?, vector: vectors.get(id)? })).collect();
        let mut nearest: Vec<Nearest> = vec![Nearest::default(); rows.len()];
        let mut close: Vec<(usize, usize, f64)> = Vec::new();
        for (i, x) in rows.iter().enumerate() {
            for (j, y) in rows.iter().enumerate().skip(i + 1) {
                if x.vector.len() != y.vector.len() {
                    continue;
                }
                let sim = dot(x.vector, y.vector);
                nearest[i].offer(j, sim);
                nearest[j].offer(i, sim);
                if sim >= good {
                    close.push((i, j, sim));
                }
                if j & 63 == 0 && slice.due() {
                    slice.breathe().await;
                }
            }
            slice.breathe().await;
        }
        let mut words = PerConcept::new(content_words);
        let mut negations = PerConcept::new(negation_words);
        for &(i, j, sim) in &close {
            if slice.due() {
                slice.breathe().await;
            }
            let (a, b) = (&rows[i], &rows[j]);
            let (ca, cb) = (&a.entry.concepts, &b.entry.concepts);
            let (ids_a, ids_b) = (&a.entry.concept_ids, &b.entry.concept_ids);
            // Sharing a claim-like concept.
            if ca.iter().any(|concept| PAIR_CHECK_TYPES.contains(&&*concept.r#type) && ids_b.contains(&concept.id)) {
                found.consider(a.id, b.id, Some(sim), PairCandidateReason::Shared, &[]);
            }
            // A concept and its negation ("One trial per IP" / "Never one trial per IP").
            let negated = ca.iter().filter(|x| NEGATION_TYPES.contains(&&*x.r#type) && !ids_b.contains(&x.id)).find_map(|x| {
                let mut turns_around = |y: &KnowledgeConceptRef| negated_words(&negations.of(x), &negations.of(y));
                let y = cb.iter().find(|y| y.r#type == x.r#type && !ids_a.contains(&y.id) && turns_around(y))?;
                Some([x, y])
            });
            if let Some(focus) = negated {
                found.consider(a.id, b.id, Some(sim), PairCandidateReason::Negation, &focus);
            }
            // Different values for the same decision: nearest neighbours by different authors whose Tools or Tactics (not shared) name the same subject
            // ("Outlook/Proton email for TikTok account" / "Create TikTok accounts with a fresh Gmail"; "ISP proxy with socks5" / "Using residential, mobile or
            // ISP proxies").
            if !(nearest[i].holds(j) || nearest[j].holds(i)) || same_author(a.id, b.id) {
                continue;
            }
            let alternative = ca.iter().filter(|x| ALTERNATIVE_TYPES.contains(&&*x.r#type) && !ids_b.contains(&x.id)).find_map(|x| {
                let wx = words.of(x);
                if wx.len() < PAIR_CHECK_ALTERNATIVE_WORDS {
                    return None;
                }
                let mut same_subject = |y: &KnowledgeConceptRef| words.of(y).iter().filter(|word| wx.contains(*word)).count() >= PAIR_CHECK_ALTERNATIVE_WORDS;
                let y = cb.iter().find(|y| y.r#type == x.r#type && !ids_a.contains(&y.id) && same_subject(y))?;
                Some([x, y])
            });
            if let Some(focus) = alternative {
                found.consider(a.id, b.id, Some(sim), PairCandidateReason::Alternatives, &focus);
            }
        }
        // Opposite advice in the text: close saved posts by different authors that name one Tool, one in a negative sentence ("do not use NordVPN", "TikTok knows
        // you're using a VPN") and the other not ("I use NordVPN"). Bodies are read for those entries only, once each.
        if let (Some(body_of), Some(entry_of)) = (options.body_of, options.entry_of) {
            let mut stances_of: HashMap<&str, Option<Rc<HashMap<String, u8>>>> = HashMap::new();
            for &(i, j, sim) in &close {
                if slice.due() {
                    slice.breathe().await;
                }
                let (a, b) = (&rows[i], &rows[j]);
                if !is_saved_post(entry_of(a.id).as_ref()) || !is_saved_post(entry_of(b.id).as_ref()) || same_author(a.id, b.id) {
                    continue;
                }
                for id in [a.id, b.id] {
                    if !stances_of.contains_key(id) {
                        let body = body_of(id).await.ok().flatten();
                        let title = || entry_of(id).and_then(|info| info.title).unwrap_or_default();
                        stances_of.insert(id, body.map(|body| Rc::new(stances(&title(), &body))));
                    }
                }
                let stance_of = |id: &str| stances_of.get(id).cloned().flatten();
                let (Some(sa), Some(sb)) = (stance_of(a.id), stance_of(b.id)) else { continue };
                let (ca, cb) = (&a.entry.concepts, &b.entry.concepts);
                let Some(subject) = opposed_subject((ca, &sa), (cb, &sb)) else { continue };
                let mut focus: IndexMap<&str, &KnowledgeConceptRef> = IndexMap::new();
                for concept in ca.iter().chain(cb.iter()) {
                    if concept.r#type == "Tool" && content_words(&concept.name).contains(&subject) {
                        focus.insert(&concept.id, concept);
                    }
                }
                let focus: Vec<&KnowledgeConceptRef> = focus.into_values().collect();
                found.consider(a.id, b.id, Some(sim), PairCandidateReason::Opposed, &focus);
            }
        }
    }
    let mut ranked: Vec<(usize, usize, PairCandidate)> = Vec::with_capacity(found.pairs.len());
    for candidate in found.pairs.into_values() {
        let priority = pair_check_priority(info_of(&candidate.a).as_ref(), info_of(&candidate.b).as_ref(), same_author(&candidate.a, &candidate.b));
        ranked.push((tier_of(candidate.reason), priority, candidate));
    }
    sort::sort_by(&mut ranked, |(x_tier, x_priority, x), (y_tier, y_priority, y)| {
        let closest = y.similarity.unwrap_or(-2.0).partial_cmp(&x.similarity.unwrap_or(-2.0)).unwrap_or(Ordering::Equal);
        let by_id = str16::compare(&x.a, &y.a).then_with(|| str16::compare(&x.b, &y.b));
        x_tier.cmp(y_tier).then_with(|| x_priority.cmp(y_priority)).then(closest).then(by_id)
    });
    ranked.into_iter().take(options.limit).map(|(_, _, candidate)| candidate).collect()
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

impl PairCheckSide<'_> {
    fn named(&self) -> ContradictionSide<'_> {
        ContradictionSide { title: self.title, author: self.author, handle: self.handle }
    }
}
fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// What a check shows of one entry's body: whole up to [`PAIR_CHECK_BODY_CHARS`], else its opening and the passages most relevant to the other entry
/// (`search/excerpts.rs`): the other's words, its concept names (those both are linked to count double), and first the `focus` concepts.
pub fn pair_check_excerpt(this: &PairCheckSide<'_>, other: &PairCheckSide<'_>, focus: &[KnowledgeConceptRef]) -> Excerpt {
    let own: HashSet<&str> = this.concepts.iter().map(|concept| &*concept.id).collect();
    let weight = |concept: &KnowledgeConceptRef| if own.contains(&*concept.id) { SHARED_CONCEPT_WEIGHT } else { OTHER_CONCEPT_WEIGHT };
    let query = ExcerptQuery {
        text: format!("{}\n{}", other.title, other.body),
        concepts: other.concepts.iter().map(|concept| ExcerptConcept { name: concept.name.clone(), weight: weight(concept) }).collect(),
        focus: focus.iter().map(|concept| concept.name.clone()).collect(),
    };
    relevant_excerpt(this.body, &query, PAIR_CHECK_BODY_CHARS)
}

/// The task's user message (input version [`PAIR_CHECK_INPUT_VERSION`]): both entries' titles, authors and bodies, a long body as excerpts chosen for relevance to
/// the other ([`pair_check_excerpt`]), and the names the note is to call them by (`side_names`: author, else handle, else a short title).
pub fn pair_check_input(a: &PairCheckSide<'_>, b: &PairCheckSide<'_>, focus: &[KnowledgeConceptRef]) -> String {
    let side = |entry: &PairCheckSide<'_>| (one_line(entry.title), entry.author.map(one_line), entry.handle.map(|handle| str16::trim(handle).trim_start_matches('@').to_owned()));
    let names = side_names(a.named(), b.named());
    let block = |label: &str, entry: &PairCheckSide<'_>, other: &PairCheckSide<'_>, name: &str| -> String {
        let excerpt = pair_check_excerpt(entry, other, focus);
        let heading = format!("{label} ({})", entry.id);
        let (title, author, handle) = side(entry);
        let handle = handle.filter(|handle| !handle.is_empty()).map(|handle| format!("@{handle}"));
        let by = [author.filter(|author| !author.is_empty()), handle].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let mut lines = vec![
            heading.clone(),
            "=".repeat(str16::len(&heading)),
            format!("Title: {title}"),
            format!("Author: {}", if by.is_empty() { "(none shown)" } else { &by }),
            format!("Name it in the note as: {name}"),
        ];
        if excerpt.excerpted {
            lines.push(format!(
                "(Excerpts chosen for relevance to the other entry: the opening and the passages that bear on it, of a {}-character text.)",
                intl::to_locale_string(excerpt.chars as f64)
            ));
        }
        lines.extend([String::new(), excerpt.text]);
        lines.join("\n")
    };
    format!(
        "{}\n\n{}\n\nDo these two entries contradict each other? A disagreement in any excerpt counts. Name each side as shown, never \"A\" or \"B\". Answer with the JSON object only.",
        block("FIRST ENTRY", a, b, &names.0),
        block("SECOND ENTRY", b, a, &names.1)
    )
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
    let label = format!("{PAIR_CHECK_STEP} {} {}", pair.a, pair.b);
    let user = pair_check_input(&entries.a, &entries.b, entries.focus);
    let extra = [("pair", json::to_value(pair)), ("inputVersion", PAIR_CHECK_INPUT_VERSION.into())];
    write_inbox_task(inbox_dir, PAIR_CHECK_STEP, [&label, PAIR_CHECK_SYSTEM, &user], extra, now).await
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
    write_inbox_task(inbox_dir, step, [&task.label, &task.system, &task.user], [("payload", task.payload.clone())], now).await
}

/// The id a task is written under (myKG's `_make_task_id`: its prompt and label), so the same input has the same id.
pub fn round_task_id(label: &str, system: &str, user: &str) -> String {
    crypto::sha256_hex(format!("{system}\n--user--\n{user}\n--ctx--\n{label}"))
}

/// Writes one task file (`task`: its label, system and user prompts; `extra`: its keys after myKG's own).
async fn write_inbox_task(inbox_dir: &str, step: &str, task: [&str; 3], extra: impl IntoIterator<Item = (&'static str, Value)>, now: Date) -> Result<String> {
    let [label, system, user] = task;
    let id = round_task_id(label, system, user);
    let mut envelope = json!({
        "task_id": id,
        "step": step,
        "context_label": label,
        "system": system,
        "user": user,
        "max_tokens": 1024,
        "timeout_seconds": 0,
        "created_at": now.to_iso_string()?,
    });
    for (key, value) in extra {
        envelope[key] = value;
    }
    let inbox = path::join(&[inbox_dir, INBOX_DIR]);
    let private = MkdirOptions { mode: 0o700, ..MkdirOptions::RECURSIVE };
    fs::mkdir(&inbox, private.clone()).await?;
    fs::mkdir(&path::join(&[inbox_dir, OUTBOX_DIR]), private).await?;
    let file = path::join(&[&inbox, &format!("{id}.task.json")]);
    let tmp = format!("{file}.{}.tmp", crypto::random_uuid());
    fs::write_file_with(&tmp, json::stringify_pretty(&envelope, 2), WriteFileOptions::new().mode(0o600)).await?;
    fs::rename(&tmp, &file).await?;
    Ok(id)
}

/// A source's answer text when it parses and the source accepts it for this payload, else `None`.
pub fn accepted_round_answer(source: &dyn KnowledgeRoundTaskSource, payload: &Value, answer: &str) -> Option<String> {
    let value = json::parse(answer).ok()?;
    source.validate(&value, payload).is_none().then(|| answer.to_owned())
}

/// Removes one task's files (answer, `.done`, task).
pub async fn remove_pair_check_task(inbox_dir: &str, task_id: &str) -> Result<()> {
    fs::rm(&path::join(&[inbox_dir, OUTBOX_DIR, &format!("{task_id}.done")]), RmOptions::FORCE).await?;
    fs::rm(&path::join(&[inbox_dir, OUTBOX_DIR, &format!("{task_id}.answer.json")]), RmOptions::FORCE).await?;
    fs::rm(&path::join(&[inbox_dir, INBOX_DIR, &format!("{task_id}.task.json")]), RmOptions::FORCE).await
}

fn read_pair(value: Option<&Value>) -> Option<PairKey> {
    let text = |key: &str| value?.get(key)?.as_str().map(str::to_owned);
    Some(PairKey { a: text("a")?, b: text("b")?, hash_a: text("hashA")?, hash_b: text("hashB")? })
}

/// Records the answer of task `id`, if it has one, and adds to `count`.
async fn harvest_answer(
    inbox_dir: &str,
    id: &str,
    checks: &dyn PairCheckRecorder,
    sources: &IndexMap<String, Rc<dyn KnowledgeRoundTaskSource>>,
    count: &mut usize,
) -> Result<()> {
    let read = async |dir: &str, name: String| json::parse(&fs::read_file_to_string(&path::join(&[inbox_dir, dir, &name])).await?);
    let raw = read(INBOX_DIR, format!("{id}.task.json")).await?;
    let envelope = read_envelope(&raw, id);
    let pair = read_pair(raw.get("pair"));
    let answer = read(OUTBOX_DIR, format!("{id}.answer.json")).await?;
    let (Some(envelope), Some(answer)) = (envelope, answer.get("answer").and_then(Value::as_str)) else { return Ok(()) };
    if let (Some(source), Some(payload)) = (sources.get(&envelope.step), raw.get("payload"))
        && let Some(accepted) = accepted_round_answer(&**source, payload, answer)
    {
        source.record(payload, &accepted).await?;
        *count += 1;
    }
    let parsed = if envelope.step == PAIR_CHECK_STEP { parse_pair_check_answer(answer) } else { None };
    if let (Some(pair), Some(parsed)) = (pair, parsed) {
        // A task an older build wrote (no input version) was asked on version 1.
        let input_version = raw.get("inputVersion").and_then(json::int).filter(|version| *version >= 1).unwrap_or(1);
        checks.record(&pair, parsed.verdict, Some(&parsed.note), input_version).await?;
        *count += 1;
    }
    Ok(())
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
    let inbox = path::join(&[inbox_dir, INBOX_DIR]);
    let Ok(names) = fs::readdir(&inbox).await else { return Ok(0) };
    let mut count = 0;
    for name in names {
        let Some(id) = name.strip_suffix(".task.json") else {
            if name.ends_with(".tmp") {
                fs::rm(&path::join(&[&inbox, &name]), RmOptions::FORCE).await?;
            }
            continue;
        };
        if !recorded.contains(id) {
            // Unanswered, or unreadable: nothing to record.
            let _ = harvest_answer(inbox_dir, id, checks, sources, &mut count).await;
        }
        remove_pair_check_task(inbox_dir, id).await?;
    }
    Ok(count)
}

#[cfg(test)]
#[path = "pair_checks_test.rs"]
mod pair_checks_test;
#[cfg(test)]
#[path = "pair_checks_perf_test.rs"]
mod pair_checks_perf_test;
