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
use super::excerpts::{ExcerptConcept, ExcerptQuery, relevant_excerpt};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{self, KnowledgeConceptSummary, KnowledgeEntryMeta};
use orq_config_3::config_pkg::{
    KnowledgeConceptMember, KnowledgeConceptPosition, KnowledgeConceptSummariesFile, KnowledgeConceptSummaryRecord, empty_knowledge_concept_summaries_file,
    read_knowledge_concept_summaries_file, serialize_knowledge_concept_summaries_file,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_search_1::knowledge::search::concept_attribution::ConceptAttribution;
use orq_knowledge_search_1::knowledge::search::concept_merge_checks::concept_excerpt;
use orq_knowledge_search_1::knowledge::search::contradictions::is_survey_entry;
use orq_knowledge_search_1::knowledge::search::graph::GraphConcept;
use orq_knowledge_transfer_1::knowledge::store::fs::write_file_atomic;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Value};
use rt::{LocalBoxFuture, Promise, Result, crypto, fs, intl, num, re, sort, str16};
use serde::Serialize;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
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

/// Whether a kind of entry writes about other sources (a research note) rather than being one.
pub(super) fn is_secondary_kind(kind: &str) -> bool {
    re!("note|research|synthesis", "i").test(kind)
}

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

pub(super) fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// Who wrote an entry, as a task says it.
pub(super) fn by_line(author: Option<&str>, handle: Option<&str>) -> String {
    let author = json::non_empty(author).map(one_line);
    let handle = json::non_empty(handle).map(|handle| format!("@{}", re!("^@+").replace(&one_line(handle), "")));
    let by = [author, handle].into_iter().flatten().collect::<Vec<_>>().join(" ");
    if by.is_empty() { "unknown".to_owned() } else { by }
}

pub(super) fn or<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}

/// The line an attributed entry carries in a task (`concept_attribution.rs`).
pub const ATTRIBUTED_NOTE: &str = "Linked: through its author, whom another entry names as recommending this; it may use other words for it.";

/// The task's user message.
pub fn concept_summary_input(concept: &ConceptSummaryConcept, entries: &[ConceptSummaryEntry]) -> String {
    let mut lines = vec![
        "CONCEPT".to_owned(),
        "=======".to_owned(),
        format!("Type: {}", one_line(&concept.r#type)),
        format!("Name: {}", one_line(&concept.name)),
    ];
    if !concept.aliases.is_empty() {
        lines.push(format!("Aliases: {}", concept.aliases.iter().map(|alias| one_line(alias)).collect::<Vec<_>>().join("; ")));
    }
    let description = json::non_empty(concept.description.as_deref()).map(one_line).filter(|description| !description.is_empty());
    if let Some(mut description) = description {
        if str16::len(&description) > DESCRIPTION_MAX {
            description = format!("{} […]", str16::trim_end(&str16::slice(&description, 0, DESCRIPTION_MAX as i64)));
        }
        lines.push(format!("Description (may reflect one source only): {description}"));
    }
    lines.extend([String::new(), format!("ENTRIES ({})", entries.len())]);
    for entry in entries {
        lines.extend([
            String::new(),
            format!("ENTRY {}", entry.id),
            format!("Title: {}", or(&one_line(&entry.title), "(untitled)")),
            format!("By: {}", by_line(entry.author.as_deref(), entry.handle.as_deref())),
            format!("Kind: {}", or(&one_line(&entry.kind), "note")),
        ]);
        if entry.attributed {
            lines.push(ATTRIBUTED_NOTE.to_owned());
        }
        lines.extend(["Text:".to_owned(), entry.text.clone()]);
    }
    lines.extend([String::new(), "Summarize the concept and give each entry's position. Answer with the JSON object only.".to_owned()]);
    lines.join("\n")
}

/// The numbers of a text ("1–2 days" → 1, 2; "$5/mo" → 5; "4.3" → 4.3).
pub(super) fn numbers_of(text: &str) -> IndexSet<String> {
    re!(r"\d+(?:[.,]\d+)*", "g").match_strs(text).into_iter().map(str::to_owned).collect()
}

/// The first three keys of an answer that it must not have, for a message; `None` when it has none.
pub(super) fn foreign_keys(record: &json::Map<String, Value>, known: &[&str]) -> Option<String> {
    let extra: Vec<&str> = json::keys(record).into_iter().filter(|key| !known.contains(key)).take(3).collect();
    (!extra.is_empty()).then(|| extra.join(", "))
}

/// The first three numbers of a text that are not `allowed`, for a message; `None` when it has none.
pub(super) fn foreign_numbers(text: &str, allowed: &IndexSet<String>) -> Option<String> {
    let foreign: Vec<String> = numbers_of(text).into_iter().filter(|n| !allowed.contains(n)).take(3).collect();
    (!foreign.is_empty()).then(|| foreign.join(", "))
}

/// A non-blank string value, trimmed.
pub(super) fn said(value: Option<&Value>) -> Option<&str> {
    json::non_empty(value.and_then(Value::as_str).map(str16::trim))
}

/// Why an answer's positions are not valid; `None` when they are.
pub(super) fn validate_positions(positions: &[Value], entry_ids: &[String]) -> Option<String> {
    let mut seen = HashSet::new();
    for (i, item) in positions.iter().enumerate() {
        let Some(position) = item.as_object() else {
            return Some(format!(r#"positions[{i}] must be an object {{"entryId": …, "claim": …}}."#));
        };
        if let Some(keys) = foreign_keys(position, &["entryId", "claim"]) {
            return Some(format!(r#"positions[{i}] has keys it must not have ({keys}): only "entryId" and "claim"."#));
        }
        let entry_id = position.get("entryId").and_then(Value::as_str).filter(|id| entry_ids.iter().any(|known| known == id));
        let Some(entry_id) = entry_id else {
            return Some(format!("positions[{i}].entryId must be one of the entry ids given ({}).", entry_ids.join(", ")));
        };
        if !seen.insert(entry_id) {
            return Some(format!("positions has {entry_id} twice: one position per entry."));
        }
        let Some(claim) = said(position.get("claim")) else {
            return Some(format!("positions[{i}].claim must be a one-sentence string."));
        };
        if str16::len(claim) > CONCEPT_SUMMARY_CLAIM_MAX {
            return Some(format!("positions[{i}].claim must be at most {CONCEPT_SUMMARY_CLAIM_MAX} characters."));
        }
    }
    None
}

/// A validated answer's positions, each claim on one line.
pub(super) fn read_positions(answer: &Value) -> Vec<KnowledgeConceptPosition> {
    let positions = json::get_array(answer, &["positions"]).map(Vec::as_slice).unwrap_or_default();
    let text = |position: &Value, key: &str| json::get_str(position, &[key]).unwrap_or_default().to_owned();
    positions.iter().map(|p| KnowledgeConceptPosition { entry_id: text(p, "entryId"), claim: one_line(&text(p, "claim")), ..Default::default() }).collect()
}

/// `None` when `value` is a valid answer for a task over these entries (`entry_ids`) about a concept with these names (its numbers may appear in the
/// text), else why not (the worker answers again).
pub fn validate_concept_summary_answer(value: &Value, entry_ids: &[String], names: &[String]) -> Option<String> {
    let Some(record) = value.as_object() else {
        return Some(r#"The answer must be a JSON object {"text": …, "positions": […]}."#.to_owned());
    };
    if let Some(extra) = foreign_keys(record, &["text", "positions"]) {
        return Some(format!(r#"The answer has keys it must not have ({extra}): only "text" and "positions"."#));
    }
    let Some(text) = said(record.get("text")) else {
        return Some(r#""text" must be one or two sentences."#.to_owned());
    };
    if str16::len(text) > CONCEPT_SUMMARY_TEXT_MAX {
        return Some(format!(r#""text" must be at most {CONCEPT_SUMMARY_TEXT_MAX} characters."#));
    }
    if let Some(foreign) = foreign_numbers(text, &numbers_of(&names.join(" "))) {
        return Some(format!(r#""text" must not carry an entry's numbers ({foreign}): put them in that entry's position."#));
    }
    let Some(positions) = record.get("positions").and_then(Value::as_array) else {
        return Some(r#""positions" must be an array (empty when no entry makes a claim about the concept)."#.to_owned());
    };
    validate_positions(positions, entry_ids)
}

/// What [`parse_concept_summary_answer`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptSummaryAnswer {
    pub text: String,
    pub positions: Vec<KnowledgeConceptPosition>,
}

/// A validated answer, trimmed, or `None` (bad JSON included).
pub fn parse_concept_summary_answer(text: &str, entry_ids: &[String], names: &[String]) -> Option<ConceptSummaryAnswer> {
    let value = json::parse(text).ok()?;
    if validate_concept_summary_answer(&value, entry_ids, names).is_some() {
        return None;
    }
    Some(ConceptSummaryAnswer { text: one_line(json::get_str(&value, &["text"])?), positions: read_positions(&value) })
}

/// The hash of a concept's member entries (ids and content hashes, in id order).
pub fn concept_members_hash(members: &[KnowledgeConceptMember]) -> String {
    let mut sorted: Vec<&KnowledgeConceptMember> = members.iter().collect();
    sort::sort_by(&mut sorted, |a, b| str16::compare(&a.id, &b.id));
    let lines: Vec<String> = sorted.iter().map(|member| format!("{}\0{}", member.id, member.content_hash)).collect();
    short_hash(&lines.join("\n"))
}

/// The first 32 hex digits of a text's sha256.
pub(super) fn short_hash(text: &str) -> String {
    let mut hash = crypto::sha256_hex(text);
    hash.truncate(32);
    hash
}

/// What a concept-summary task carries back with its answer.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct SummaryPayload {
    concept_id: String,
    hash: String,
    members: Vec<KnowledgeConceptMember>,
    inputs: Vec<String>,
    /// The concept's name and aliases (numbers in them may appear in the text).
    names: Vec<String>,
    /// Of `inputs`, those attributed through an author (`concept_attribution.rs`).
    attributed: Vec<String>,
}

/// The strings of a list; none when it is no list.
pub(super) fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// The members of a payload that are ones; `None` when it has no list of them.
pub(super) fn read_members(payload: &json::Map<String, Value>) -> Option<Vec<KnowledgeConceptMember>> {
    let member = |item: &Value| {
        Some(KnowledgeConceptMember {
            id: json::get_str(item, &["id"])?.to_owned(),
            content_hash: json::get_str(item, &["contentHash"])?.to_owned(),
            ..Default::default()
        })
    };
    Some(payload.get("members")?.as_array()?.iter().filter_map(member).collect())
}

fn read_payload(value: &Value) -> Option<SummaryPayload> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
    let (concept_id, hash) = (text("conceptId")?, text("hash")?);
    let members = read_members(record)?;
    record.get("inputs")?.as_array()?;
    let inputs = strings(record.get("inputs"));
    let names = strings(record.get("names"));
    let mut attributed = strings(record.get("attributed"));
    attributed.retain(|id| inputs.contains(id));
    (!members.is_empty() && !inputs.is_empty()).then_some(SummaryPayload { concept_id, hash, members, inputs, names, attributed })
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
    let own: IndexSet<&str> = entry_ids.iter().map(String::as_str).collect();
    let attributed: IndexSet<&str> =
        attributions.iter().map(|a| a.entry_id.as_str()).collect::<IndexSet<_>>().into_iter().filter(|id| !own.contains(id) && meta(id).is_some()).collect();
    let basis = attributions.iter().filter(|a| attributed.contains(a.entry_id.as_str())).flat_map(|a| a.basis.iter().map(String::as_str));
    let ids: IndexSet<&str> = own.iter().copied().chain(attributed.iter().copied()).chain(basis).collect();
    let member = |id: &str| meta(id).map(|found| KnowledgeConceptMember { id: id.to_owned(), content_hash: found.content_hash.clone(), ..Default::default() });
    let members = ids.into_iter().filter_map(member).collect();
    let sources = own.iter().filter(|id| meta(id).is_some()).count() + attributed.len();
    AttributedMembers { members, attributed: attributed.into_iter().map(str::to_owned).collect(), sources }
}

/// A concept due for a summary.
struct Due {
    concept: Rc<GraphConcept>,
    /// Every entry it is written from: its own, those attributed to it, and their basis.
    members: Vec<KnowledgeConceptMember>,
    /// The entries attributed to it (`concept_attribution.rs`), not behind it in the graph.
    attributed: Vec<String>,
    hash: String,
    tier: i64,
}

/// An entry read for a task.
struct Read {
    meta: Rc<KnowledgeEntryMeta>,
    body: String,
    score: f64,
    survey: bool,
    note: bool,
    attributed: bool,
}

/// How a task's entries are ordered: a survey after the entries that state their own claims; an author's own post the graph links only through the
/// author first (the reason it is read: it may not name the concept); naming it best first; a source before notes about sources; newest.
pub(super) struct EntryOrder<'a> {
    pub meta: &'a KnowledgeEntryMeta,
    pub score: f64,
    pub survey: bool,
    pub note: bool,
    pub attributed: bool,
}
impl EntryOrder<'_> {
    pub(super) fn compare(&self, other: &EntryOrder<'_>) -> Ordering {
        fn at(meta: &KnowledgeEntryMeta) -> &str {
            meta.posted_at.as_deref().unwrap_or(&meta.saved_at)
        }
        self.survey
            .cmp(&other.survey)
            .then_with(|| other.attributed.cmp(&self.attributed))
            .then_with(|| other.score.partial_cmp(&self.score).unwrap_or(Ordering::Equal))
            .then_with(|| self.note.cmp(&other.note))
            .then_with(|| intl::locale_compare(at(other.meta), at(self.meta)))
            .then_with(|| str16::compare(&self.meta.id, &other.meta.id))
    }
}
impl Read {
    fn order(&self) -> EntryOrder<'_> {
        EntryOrder { meta: &self.meta, score: self.score, survey: self.survey, note: self.note, attributed: self.attributed }
    }
}

/// The records' positions a caller may read, `source` saying whether an entry is one for it: those of entries it sees, unchanged since.
pub(super) fn readable_positions(
    positions: &[KnowledgeConceptPosition],
    members: &[KnowledgeConceptMember],
    visible: &dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>,
    source: &dyn Fn(&str) -> bool,
) -> Vec<api_pkg::KnowledgeConceptPosition> {
    let hashes: HashMap<&str, &str> = members.iter().map(|member| (member.id.as_str(), member.content_hash.as_str())).collect();
    let mut out = Vec::new();
    for position in positions {
        let Some(meta) = visible(&position.entry_id) else { continue };
        if !source(&position.entry_id) || hashes.get(position.entry_id.as_str()) != Some(&meta.content_hash.as_str()) {
            continue;
        }
        let handle = || json::non_empty(meta.handle.as_deref()).map(|handle| format!("@{handle}"));
        out.push(api_pkg::KnowledgeConceptPosition {
            entry_id: meta.id.clone(),
            title: meta.title.clone(),
            author: meta.author.clone().or_else(handle),
            claim: position.claim.clone(),
        });
    }
    out
}

/// The query a task's excerpts are chosen with: passages naming one of `names`.
pub(super) fn naming_query(text: String, names: &[String]) -> ExcerptQuery {
    ExcerptQuery { text, concepts: names.iter().map(|name| ExcerptConcept { name: name.clone(), weight: 2.0 }).collect(), focus: names.to_vec() }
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
    file: RefCell<KnowledgeConceptSummariesFile>,
    by_concept: RefCell<HashMap<String, Rc<KnowledgeConceptSummaryRecord>>>,
    /// The last write: each waits for the one before.
    chain: RefCell<Promise<Result<()>>>,
    change: Emitter<()>,
    /// A write outlives the `record` call that queued it.
    this: Weak<Self>,
}
impl KnowledgeConceptSummaries {
    /// No summaries until [`Self::load`].
    pub fn new(options: KnowledgeConceptSummariesOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(rt::console::console);
        Rc::new_cyclic(|this| Self {
            options,
            logger,
            file: RefCell::new(empty_knowledge_concept_summaries_file()),
            by_concept: RefCell::default(),
            chain: RefCell::new(Promise::resolved(Ok(()))),
            change: Emitter::new(),
            this: this.clone(),
        })
    }
    /// Reads the file; one that does not parse is moved aside and the summaries start empty. Never fails.
    pub async fn load(&self) {
        let mut file = empty_knowledge_concept_summaries_file();
        if let Ok(text) = fs::read_file_to_string(&self.options.path).await {
            match json::parse(&text) {
                Ok(value) => file = read_knowledge_concept_summaries_file(&value),
                Err(_) => {
                    let aside = format!("{}.unreadable-{}", self.options.path, num::to_string(self.now().get_time()));
                    let _ = fs::rename(&self.options.path, &aside).await;
                    self.logger.warn(&format!("knowledge: concept-summaries.json did not read; moved to {aside}"));
                }
            }
        }
        self.set_file(file);
    }
    /// Called after a summary was added.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.change.on(move |()| listener())
    }
    /// Concepts due for a summary now, most first (tests, the live evaluation).
    pub fn due(&self) -> Vec<ConceptSummaryDue> {
        let shown = |due: Due| ConceptSummaryDue {
            concept_id: due.concept.id().to_owned(),
            name: due.concept.name().to_owned(),
            r#type: due.concept.concept_type().to_owned(),
            entries: due.members.len(),
            tier: due.tier,
        };
        self.due_concepts().into_iter().map(shown).collect()
    }

    fn set_file(&self, file: KnowledgeConceptSummariesFile) {
        let by_concept = file.summaries.iter().map(|record| (record.concept_id.clone(), Rc::new(record.clone()))).collect();
        self.file.replace(file);
        self.by_concept.replace(by_concept);
    }

    fn now(&self) -> Date {
        self.options.now.as_ref().map_or_else(Date::now, |now| now())
    }

    /// Concepts with enough entries whose summary is missing or was written from other entries, most first.
    fn due_concepts(&self) -> Vec<Due> {
        let mut contested: HashMap<String, IndexSet<String>> = HashMap::new();
        for (a, b) in self.options.contradicting.as_ref().map(|contradicting| contradicting()).unwrap_or_default() {
            contested.entry(a).or_default().insert(b);
        }
        let attributions = self.options.attributed.as_ref().map(|attributed| attributed()).unwrap_or_default();
        let concepts = (self.options.concepts)();
        let mut out = Vec::new();
        for concept in concepts.iter() {
            if SKIP_TYPES.contains(&concept.concept_type()) {
                continue;
            }
            let own = attributions.get(concept.id()).map(Vec::as_slice).unwrap_or_default();
            let AttributedMembers { members, attributed, sources } = attributed_members(&concept.entry_ids, own, &*self.options.meta);
            if sources < CONCEPT_SUMMARY_MIN_ENTRIES {
                continue;
            }
            let hash = concept_members_hash(&members);
            if self.by_concept.borrow().get(concept.id()).is_some_and(|record| record.hash == hash) {
                continue;
            }
            let ids: HashSet<&str> = members.iter().map(|member| member.id.as_str()).collect();
            let disagree = members.iter().any(|member| contested.get(&member.id).is_some_and(|others| others.iter().any(|other| ids.contains(other.as_str()))));
            let tier = if CLAIM_TYPES.contains(&concept.concept_type()) { 2 } else { 0 } + i64::from(disagree);
            out.push(Due { concept: concept.clone(), members, attributed, hash, tier });
        }
        sort::sort_by(&mut out, |x, y| {
            let most = y.tier.cmp(&x.tier).then_with(|| y.members.len().cmp(&x.members.len()));
            most.then_with(|| str16::compare(x.concept.id(), y.concept.id()))
        });
        out
    }

    /// The task for a concept due; `None` when too few of its entries can be read.
    async fn task(&self, due: Due) -> Option<KnowledgeRoundTask> {
        let concept = &due.concept;
        let mut read: Vec<Read> = Vec::new();
        for id in concept.entry_ids.iter().chain(&due.attributed).collect::<IndexSet<_>>() {
            let Some(meta) = (self.options.meta)(id) else { continue };
            let Some(body) = (self.options.body)(id).await.ok().flatten() else { continue };
            read.push(Read {
                score: concept_excerpt(&body, concept.name(), &concept.aliases).score,
                survey: is_survey_entry(&meta.kind, &meta.title),
                note: is_secondary_kind(&meta.kind),
                attributed: due.attributed.contains(id),
                meta,
                body,
            });
        }
        if read.len() < CONCEPT_SUMMARY_MIN_ENTRIES {
            return None;
        }
        sort::sort_by(&mut read, |x, y| x.order().compare(&y.order()));
        let names: Vec<String> = std::iter::once(concept.name().to_owned()).chain(concept.aliases.iter().cloned()).collect();
        let text = names.iter().map(String::as_str).chain([concept.description.as_deref().unwrap_or_default()]).collect::<Vec<_>>().join("\n");
        let query = naming_query(text, &names);
        read.truncate(CONCEPT_SUMMARY_MAX_ENTRIES);
        let entries: Vec<ConceptSummaryEntry> = read
            .iter()
            .map(|entry| ConceptSummaryEntry {
                id: entry.meta.id.clone(),
                title: entry.meta.title.clone(),
                author: entry.meta.author.clone(),
                handle: entry.meta.handle.clone(),
                kind: entry.meta.kind.clone(),
                text: relevant_excerpt(&entry.body, &query, CONCEPT_SUMMARY_ENTRY_CHARS).text,
                attributed: entry.attributed,
            })
            .collect();
        let shown = ConceptSummaryConcept {
            r#type: concept.concept_type().to_owned(),
            name: concept.name().to_owned(),
            aliases: concept.aliases.clone(),
            description: concept.description.clone(),
        };
        let payload = SummaryPayload {
            concept_id: concept.id().to_owned(),
            hash: due.hash,
            members: due.members,
            inputs: entries.iter().map(|entry| entry.id.clone()).collect(),
            names,
            attributed: entries.iter().filter(|entry| entry.attributed).map(|entry| entry.id.clone()).collect(),
        };
        Some(KnowledgeRoundTask {
            label: format!("{CONCEPT_SUMMARY_STEP} {}", concept.id()),
            system: CONCEPT_SUMMARY_SYSTEM.to_owned(),
            user: concept_summary_input(&shown, &entries),
            payload: json::to_value(&payload),
        })
    }

    /// Adds a validated summary and saves the file.
    async fn save(&self, task: SummaryPayload, answer: ConceptSummaryAnswer) -> Result<()> {
        if self.file.borrow().read_only {
            return Ok(());
        }
        let record = KnowledgeConceptSummaryRecord {
            concept_id: task.concept_id,
            hash: task.hash,
            members: task.members,
            inputs: task.inputs,
            attributed: (!task.attributed.is_empty()).then_some(task.attributed),
            text: answer.text,
            positions: answer.positions,
            written_at: self.now().to_iso_string()?,
            ..Default::default()
        };
        let mut next = self.file.borrow().clone();
        next.summaries.retain(|other| other.concept_id != record.concept_id);
        next.summaries.push(record);
        write_file_atomic(&self.options.path, serialize_knowledge_concept_summaries_file(&next)).await?;
        self.set_file(next);
        Ok(())
    }
}
impl KnowledgeConceptSummariesPort for KnowledgeConceptSummaries {
    fn summary_for(&self, concept_id: &str, caller: ConceptSummaryCaller<'_>) -> Option<KnowledgeConceptSummary> {
        let record = self.by_concept.borrow().get(concept_id).cloned()?;
        // Its sources: the entries behind it, and those attributed to it through their authors.
        let attributed: HashSet<&String> = record.attributed.iter().flatten().filter(|id| !caller.behind.contains(*id)).collect();
        if caller.behind.len() + attributed.len() < CONCEPT_SUMMARY_MIN_ENTRIES {
            return None;
        }
        // Written from every one of them: a caller who cannot see one of them reads none of it.
        if record.members.iter().any(|member| (caller.visible)(&member.id).is_none()) {
            return None;
        }
        let source = |id: &str| caller.behind.contains(id) || attributed.iter().any(|known| *known == id);
        let positions = readable_positions(&record.positions, &record.members, caller.visible, &source);
        if !record.positions.is_empty() && positions.is_empty() {
            return None;
        }
        Some(KnowledgeConceptSummary { text: record.text.clone(), positions })
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for KnowledgeConceptSummaries {
    fn step(&self) -> &str {
        CONCEPT_SUMMARY_STEP
    }
    /// None when the file was written by a newer version (read only).
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        if self.file.borrow().read_only {
            return Ok(Vec::new());
        }
        let limit = self.options.limit.unwrap_or(CONCEPT_SUMMARY_MAX_PER_ROUND);
        let mut tasks = Vec::new();
        for due in self.due_concepts() {
            if tasks.len() >= limit {
                break;
            }
            // Rounds gave up on it as it is: its next item takes its place (a changed member set is a new item).
            if let Some(task) = self.task(due).await
                && !options.skip.as_ref().is_some_and(|skip| skip(&task))
            {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }
    fn validate(&self, value: &Value, payload: &Value) -> Option<String> {
        let task = read_payload(payload).unwrap_or_default();
        validate_concept_summary_answer(value, &task.inputs, &task.names)
    }
    /// An answer that does not validate, or a payload it did not write, is ignored; a summary that cannot be saved is only logged.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        let Some(task) = read_payload(payload) else {
            return Ok(());
        };
        let (Some(parsed), Some(this)) = (parse_concept_summary_answer(answer, &task.inputs, &task.names), self.this.upgrade()) else {
            return Ok(());
        };
        let previous = self.chain.borrow().clone();
        let run = rt::spawn(async move {
            let _ = previous.await;
            this.save(task, parsed).await
        });
        self.chain.replace(run.clone());
        if let Err(error) = run.await {
            self.logger.warn(&format!("knowledge: a concept summary could not be saved ({error})"));
        }
        self.change.emit(&());
        Ok(())
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(match &self.options.on_concepts_change {
            Some(subscribe) => subscribe(listener),
            None => Subscription::new(|| {}),
        })
    }
}
