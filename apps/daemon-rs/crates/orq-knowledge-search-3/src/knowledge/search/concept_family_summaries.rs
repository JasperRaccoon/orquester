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
use super::concept_summaries::{
    ATTRIBUTED_NOTE, AttributedMembers, CONCEPT_SUMMARY_TEXT_MAX, EntryOrder, attributed_members, by_line, concept_members_hash, foreign_keys,
    foreign_numbers, is_secondary_kind, naming_query, numbers_of, one_line, or, read_members, read_positions, readable_positions, said, short_hash, strings,
    validate_positions,
};
use super::excerpts::relevant_excerpt;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeConceptFamily, KnowledgeConceptRef, KnowledgeConceptSummary, KnowledgeEntryMeta};
use orq_config_3::config_pkg::{
    KnowledgeConceptFamiliesFile, KnowledgeConceptFamilyRecord, KnowledgeConceptMember, KnowledgeConceptPosition, empty_knowledge_concept_families_file,
    read_knowledge_concept_families_file, serialize_knowledge_concept_families_file,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_search_1::knowledge::search::concept_attribution::ConceptAttribution;
use orq_knowledge_search_1::knowledge::search::concept_families::{ConceptFamily, KnowledgeConceptFamiliesPort};
use orq_knowledge_search_1::knowledge::search::concept_merge_checks::concept_excerpt;
use orq_knowledge_search_1::knowledge::search::contradictions::is_survey_entry;
use orq_knowledge_search_1::knowledge::search::graph::GraphConcept;
use orq_knowledge_transfer_1::knowledge::store::fs::write_file_atomic;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Value};
use rt::{LocalBoxFuture, Promise, Result, fs, num, re, sort, str16};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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
    let mut lines = vec![
        "FAMILY".to_owned(),
        "======".to_owned(),
        format!("Type: {}", one_line(r#type)),
        format!("Concepts ({}), each one way of answering the question:", concepts.len()),
    ];
    lines.extend(concepts.iter().map(|name| format!("- {}", one_line(name))));
    lines.extend([String::new(), format!("ENTRIES ({})", entries.len())]);
    for entry in entries {
        lines.extend([
            String::new(),
            format!("ENTRY {}", entry.id),
            format!("Title: {}", or(&one_line(&entry.title), "(untitled)")),
            format!("By: {}", by_line(entry.author.as_deref(), entry.handle.as_deref())),
            format!("Kind: {}", or(&one_line(&entry.kind), "note")),
        ]);
        if !entry.backs.is_empty() {
            lines.push(format!("Backs: {}", entry.backs.iter().map(|name| one_line(name)).collect::<Vec<_>>().join("; ")));
        }
        if entry.attributed {
            lines.push(ATTRIBUTED_NOTE.to_owned());
        }
        lines.extend(["Text:".to_owned(), entry.text.clone()]);
    }
    lines.extend([String::new(), "Name the question, summarize it and give each entry's answer. Answer with the JSON object only.".to_owned()]);
    lines.join("\n")
}

/// Numbers every member name has (the question's own: "Guideline 4.3"); any other is an entry's.
fn shared_numbers(names: &[String]) -> IndexSet<String> {
    let mut all = names.iter().map(|name| numbers_of(name));
    let mut shared = all.next().unwrap_or_default();
    for numbers in all {
        shared.retain(|n| numbers.contains(n));
    }
    shared
}

/// `None` when `value` is a valid answer for a task over these entries about a family with these member names, else why not (the worker answers again).
pub fn validate_family_summary_answer(value: &Value, entry_ids: &[String], names: &[String]) -> Option<String> {
    let Some(record) = value.as_object() else {
        return Some(r#"The answer must be a JSON object {"name": …, "text": …, "positions": […]}."#.to_owned());
    };
    if let Some(extra) = foreign_keys(record, &["name", "text", "positions"]) {
        return Some(format!(r#"The answer has keys it must not have ({extra}): only "name", "text" and "positions"."#));
    }
    let allowed = shared_numbers(names);
    let Some(name) = said(record.get("name")).map(one_line) else {
        return Some(format!(r#""name" must be the question, {FAMILY_NAME_MIN_WORDS} to {FAMILY_NAME_MAX_WORDS} words."#));
    };
    let words = name.split(' ').filter(|word| re!(r"[\p{L}\p{N}]", "u").test(word)).count();
    if !(FAMILY_NAME_MIN_WORDS..=FAMILY_NAME_MAX_WORDS).contains(&words) || str16::len(&name) > FAMILY_NAME_MAX {
        return Some(format!(
            r#""name" must be {FAMILY_NAME_MIN_WORDS} to {FAMILY_NAME_MAX_WORDS} words (at most {FAMILY_NAME_MAX} characters); it has {words}."#
        ));
    }
    if let Some(numbers) = foreign_numbers(&name, &allowed) {
        return Some(format!(r#""name" must not carry an entry's numbers ({numbers}): it is the question, not an answer."#));
    }
    let Some(text) = said(record.get("text")) else {
        return Some(r#""text" must be one or two sentences."#.to_owned());
    };
    if str16::len(text) > CONCEPT_SUMMARY_TEXT_MAX {
        return Some(format!(r#""text" must be at most {CONCEPT_SUMMARY_TEXT_MAX} characters."#));
    }
    if let Some(foreign) = foreign_numbers(text, &allowed) {
        return Some(format!(r#""text" must not carry an entry's numbers ({foreign}): put them in that entry's position."#));
    }
    let Some(positions) = record.get("positions").and_then(Value::as_array) else {
        return Some(r#""positions" must be an array (empty when no entry answers the question)."#.to_owned());
    };
    validate_positions(positions, entry_ids)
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
    let value = json::parse(text).ok()?;
    if validate_family_summary_answer(&value, entry_ids, names).is_some() {
        return None;
    }
    Some(FamilySummaryAnswer {
        name: re!(r"[.]+$").replace(&one_line(json::get_str(&value, &["name"])?), ""),
        text: one_line(json::get_str(&value, &["text"])?),
        positions: read_positions(&value),
    })
}

/// The hash of a family's member concepts and entries.
pub fn family_members_hash(concepts: &[String], members: &[KnowledgeConceptMember]) -> String {
    let mut sorted: Vec<&str> = concepts.iter().map(String::as_str).collect();
    sort::sort(&mut sorted);
    short_hash(&format!("{}\u{1}{}", sorted.join("\n"), concept_members_hash(members)))
}

/// What a family-summary task carries back with its answer.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct FamilyPayload {
    family_id: String,
    concepts: Vec<String>,
    hash: String,
    members: Vec<KnowledgeConceptMember>,
    inputs: Vec<String>,
    attributed: Vec<String>,
    /// The members' names (numbers all of them have may appear in the name and text).
    names: Vec<String>,
}

fn read_payload(value: &Value) -> Option<FamilyPayload> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
    let (family_id, hash) = (text("familyId")?, text("hash")?);
    let members = read_members(record)?;
    let inputs = strings(record.get("inputs"));
    let concepts = strings(record.get("concepts"));
    if members.is_empty() || inputs.is_empty() || concepts.len() < 2 {
        return None;
    }
    let mut attributed = strings(record.get("attributed"));
    attributed.retain(|id| inputs.contains(id));
    Some(FamilyPayload { family_id, concepts, hash, members, inputs, attributed, names: strings(record.get("names")) })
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

/// A family due for a name and summary.
struct Due {
    family: Rc<ConceptFamily>,
    concepts: Vec<Rc<GraphConcept>>,
    members: Vec<KnowledgeConceptMember>,
    /// Entries attributed to a member, behind none of them, sorted.
    attributed: Vec<String>,
    /// Of those, the members (names) each is attributed to.
    attributed_to: IndexMap<String, Vec<String>>,
    /// Entries a position may come from (the members' and the attributed ones).
    sources: usize,
    hash: String,
}

/// An entry read for a task.
struct Read {
    meta: Rc<KnowledgeEntryMeta>,
    body: String,
    /// The members it backs, by index into the family's concepts.
    backs: Vec<usize>,
    score: f64,
    survey: bool,
    note: bool,
    attributed: bool,
}
impl Read {
    fn order(&self) -> EntryOrder<'_> {
        EntryOrder { meta: &self.meta, score: self.score, survey: self.survey, note: self.note, attributed: self.attributed }
    }
}

/// The family names and summaries: the port concept details read ([`KnowledgeConceptFamilySummariesPort`]) and the round task source
/// ([`KnowledgeRoundTaskSource`]); see the module header.
pub struct KnowledgeConceptFamilySummaries {
    options: KnowledgeConceptFamilySummariesOptions,
    logger: Rc<dyn KnowledgeLogger>,
    file: RefCell<KnowledgeConceptFamiliesFile>,
    by_family: RefCell<HashMap<String, Rc<KnowledgeConceptFamilyRecord>>>,
    /// The last write: each waits for the one before.
    chain: RefCell<Promise<Result<()>>>,
    change: Emitter<()>,
    /// A write outlives the `record` call that queued it.
    this: Weak<Self>,
}
impl KnowledgeConceptFamilySummaries {
    /// No records until [`Self::load`].
    pub fn new(options: KnowledgeConceptFamilySummariesOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(rt::console::console);
        Rc::new_cyclic(|this| Self {
            options,
            logger,
            file: RefCell::new(empty_knowledge_concept_families_file()),
            by_family: RefCell::default(),
            chain: RefCell::new(Promise::resolved(Ok(()))),
            change: Emitter::new(),
            this: this.clone(),
        })
    }
    /// Reads the file; one that does not parse is moved aside and the records start empty. Never fails.
    pub async fn load(&self) {
        let mut file = empty_knowledge_concept_families_file();
        if let Ok(text) = fs::read_file_to_string(&self.options.path).await {
            match json::parse(&text) {
                Ok(value) => file = read_knowledge_concept_families_file(&value),
                Err(_) => {
                    let aside = format!("{}.unreadable-{}", self.options.path, num::to_string(self.now().get_time()));
                    let _ = fs::rename(&self.options.path, &aside).await;
                    self.logger.warn(&format!("knowledge: concept-families.json did not read; moved to {aside}"));
                }
            }
        }
        self.set_file(file);
    }
    /// Called after a family was named.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.change.on(move |()| listener())
    }
    /// Families due for a name now, most first (tests, the live evaluation).
    pub fn due(&self) -> Vec<FamilySummaryDue> {
        let shown = |due: Due| FamilySummaryDue { family_id: due.family.id.clone(), concepts: due.family.concepts.clone(), entries: due.sources };
        self.due_families().into_iter().map(shown).collect()
    }

    fn set_file(&self, file: KnowledgeConceptFamiliesFile) {
        let by_family = file.families.iter().map(|record| (record.family_id.clone(), Rc::new(record.clone()))).collect();
        self.file.replace(file);
        self.by_family.replace(by_family);
    }

    fn now(&self) -> Date {
        self.options.now.as_ref().map_or_else(Date::now, |now| now())
    }

    /// Families whose record is missing or was written for other members or entries, most source entries first.
    fn due_families(&self) -> Vec<Due> {
        let all = (self.options.concepts)();
        let by_id: HashMap<&str, &Rc<GraphConcept>> = all.iter().map(|concept| (concept.id(), concept)).collect();
        let attributions = self.options.attributed.as_ref().map(|attributed| attributed()).unwrap_or_default();
        let mut out = Vec::new();
        for family in self.options.families.families().iter() {
            let concepts: Vec<Rc<GraphConcept>> = family.concepts.iter().filter_map(|id| by_id.get(id.as_str()).map(|concept| (*concept).clone())).collect();
            if concepts.len() < 2 {
                continue;
            }
            let own: IndexSet<&String> = concepts.iter().flat_map(|concept| &concept.entry_ids).collect();
            let mut members: IndexMap<String, KnowledgeConceptMember> = IndexMap::new();
            let mut attributed_to: IndexMap<String, Vec<String>> = IndexMap::new();
            for concept in &concepts {
                let theirs = attributions.get(concept.id()).map(Vec::as_slice).unwrap_or_default();
                let AttributedMembers { members: found, attributed, .. } = attributed_members(&concept.entry_ids, theirs, &*self.options.meta);
                for member in found {
                    members.insert(member.id.clone(), member);
                }
                for id in attributed {
                    if !own.contains(&id) {
                        attributed_to.entry(id).or_default().push(concept.name().to_owned());
                    }
                }
            }
            let sources = own.iter().filter(|id| members.contains_key(id.as_str())).count() + attributed_to.len();
            if sources < 2 {
                continue;
            }
            let members: Vec<KnowledgeConceptMember> = members.into_values().collect();
            let hash = family_members_hash(&family.concepts, &members);
            if self.by_family.borrow().get(&family.id).is_some_and(|record| record.hash == hash) {
                continue;
            }
            let mut attributed: Vec<String> = attributed_to.keys().cloned().collect();
            sort::sort(&mut attributed);
            out.push(Due { family: family.clone(), concepts, members, attributed, attributed_to, sources, hash });
        }
        sort::sort_by(&mut out, |x, y| y.sources.cmp(&x.sources).then_with(|| str16::compare(&x.family.id, &y.family.id)));
        out
    }

    /// The task for a family due; `None` when too few of its entries can be read.
    async fn task(&self, due: Due) -> Option<KnowledgeRoundTask> {
        let mut read: Vec<Read> = Vec::new();
        for id in due.concepts.iter().flat_map(|concept| &concept.entry_ids).chain(&due.attributed).collect::<IndexSet<_>>() {
            let Some(meta) = (self.options.meta)(id) else { continue };
            let Some(body) = (self.options.body)(id).await.ok().flatten() else { continue };
            let backs: Vec<usize> = due.concepts.iter().enumerate().filter(|(_, concept)| concept.entry_ids.contains(id)).map(|(i, _)| i).collect();
            let naming = |i: &usize| concept_excerpt(&body, due.concepts[*i].name(), &due.concepts[*i].aliases).score;
            let score = backs.iter().map(naming).fold(0.0, f64::max);
            read.push(Read {
                score,
                backs,
                survey: is_survey_entry(&meta.kind, &meta.title),
                note: is_secondary_kind(&meta.kind),
                attributed: due.attributed.contains(id),
                meta,
                body,
            });
        }
        if read.len() < 2 {
            return None;
        }
        sort::sort_by(&mut read, |x, y| x.order().compare(&y.order()));
        // Every member's answer first: its best entry, in the family's order; then the rest in order.
        let mut shown: IndexSet<usize> = IndexSet::new();
        for concept in 0..due.concepts.len() {
            let best = read.iter().enumerate().position(|(i, item)| item.backs.contains(&concept) && !shown.contains(&i));
            if let Some(best) = best
                && shown.len() < FAMILY_SUMMARY_MAX_ENTRIES
            {
                shown.insert(best);
            }
        }
        for i in 0..read.len() {
            if shown.len() < FAMILY_SUMMARY_MAX_ENTRIES {
                shown.insert(i);
            }
        }
        // `read` is in order: so are the ones shown, by index.
        shown.sort_unstable();
        let names: Vec<String> = due.concepts.iter().map(|concept| concept.name().to_owned()).collect();
        let query = naming_query(names.join("\n"), &names);
        let entries: Vec<FamilySummaryEntry> = shown
            .iter()
            .map(|i| &read[*i])
            .map(|entry| FamilySummaryEntry {
                id: entry.meta.id.clone(),
                title: entry.meta.title.clone(),
                author: entry.meta.author.clone(),
                handle: entry.meta.handle.clone(),
                kind: entry.meta.kind.clone(),
                backs: if entry.attributed {
                    due.attributed_to.get(&entry.meta.id).cloned().unwrap_or_default()
                } else {
                    entry.backs.iter().map(|i| names[*i].clone()).collect()
                },
                attributed: entry.attributed,
                text: relevant_excerpt(&entry.body, &query, FAMILY_SUMMARY_ENTRY_CHARS).text,
            })
            .collect();
        let user = family_summary_input(&due.family.r#type, &names, &entries);
        let payload = FamilyPayload {
            family_id: due.family.id.clone(),
            concepts: due.family.concepts.to_vec(),
            hash: due.hash,
            members: due.members,
            inputs: entries.iter().map(|entry| entry.id.clone()).collect(),
            attributed: entries.iter().filter(|entry| entry.attributed).map(|entry| entry.id.clone()).collect(),
            names,
        };
        Some(KnowledgeRoundTask {
            label: format!("{FAMILY_SUMMARY_STEP} {}", due.family.id),
            system: FAMILY_SUMMARY_SYSTEM.to_owned(),
            user,
            payload: json::to_value(&payload),
        })
    }

    /// Adds a validated name and summary and saves the file.
    async fn save(&self, task: FamilyPayload, answer: FamilySummaryAnswer) -> Result<()> {
        if self.file.borrow().read_only {
            return Ok(());
        }
        let record = KnowledgeConceptFamilyRecord {
            family_id: task.family_id,
            concepts: task.concepts,
            hash: task.hash,
            members: task.members,
            inputs: task.inputs,
            attributed: (!task.attributed.is_empty()).then_some(task.attributed),
            name: answer.name,
            text: answer.text,
            positions: answer.positions,
            written_at: self.now().to_iso_string()?,
            ..Default::default()
        };
        // The family's earlier record, and those of families it took members from, are outdated.
        let mut next = self.file.borrow().clone();
        next.families.retain(|other| other.family_id != record.family_id && !other.concepts.iter().any(|id| record.concepts.contains(id)));
        next.families.push(record);
        write_file_atomic(&self.options.path, serialize_knowledge_concept_families_file(&next)).await?;
        self.set_file(next);
        Ok(())
    }
}
impl KnowledgeConceptFamilySummariesPort for KnowledgeConceptFamilySummaries {
    fn family_for(&self, concept_id: &str, caller: FamilyCaller<'_>) -> Option<KnowledgeConceptFamily> {
        let family = self.options.families.family(concept_id)?;
        let refs: Vec<KnowledgeConceptRef> = family.concepts.iter().filter_map(|id| (caller.concept)(id)).collect();
        if refs.len() < 2 || !family.concepts.iter().any(|id| id == concept_id) {
            return None;
        }
        let record = self.by_family.borrow().get(&family.id).cloned();
        // Written for these members, from every one of these entries: anyone else reads none of it.
        let servable = |record: &Rc<KnowledgeConceptFamilyRecord>| {
            record.concepts.len() == family.concepts.len()
                && record.concepts.iter().all(|id| family.concepts.contains(id))
                && record.members.iter().all(|member| (caller.visible)(&member.id).is_some())
        };
        let Some(record) = record.filter(servable) else {
            return Some(KnowledgeConceptFamily { id: family.id.clone(), name: FAMILY_FALLBACK_NAME.to_owned(), concepts: refs, summary: None });
        };
        let mut sources: HashSet<String> = record.attributed.iter().flatten().cloned().collect();
        for concept in &refs {
            sources.extend((caller.behind)(&concept.id));
        }
        // The positions of the entries behind the concept asked for first (each read on its own concept sees its own answer at the top), the others in
        // the order they were written.
        let own: HashSet<String> = (caller.behind)(concept_id).into_iter().collect();
        let readable = readable_positions(&record.positions, &record.members, caller.visible, &|id| sources.contains(id));
        let (mut positions, others): (Vec<_>, Vec<_>) = readable.into_iter().partition(|position| own.contains(&position.entry_id));
        positions.extend(others);
        let summary = (record.positions.is_empty() || !positions.is_empty()).then(|| KnowledgeConceptSummary { text: record.text.clone(), positions });
        Some(KnowledgeConceptFamily { id: family.id.clone(), name: record.name.clone(), concepts: refs, summary })
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for KnowledgeConceptFamilySummaries {
    fn step(&self) -> &str {
        FAMILY_SUMMARY_STEP
    }
    /// None when the file was written by a newer version (read only).
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        if self.file.borrow().read_only {
            return Ok(Vec::new());
        }
        let limit = self.options.limit.unwrap_or(FAMILY_SUMMARY_MAX_PER_ROUND);
        let mut tasks = Vec::new();
        for due in self.due_families() {
            if tasks.len() >= limit {
                break;
            }
            // Rounds gave up on it as it is: its next item takes its place (a changed family is a new item).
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
        validate_family_summary_answer(value, &task.inputs, &task.names)
    }
    /// An answer that does not validate, or a payload it did not write, is ignored; a summary that cannot be saved is only logged.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        let Some(task) = read_payload(payload) else {
            return Ok(());
        };
        let (Some(parsed), Some(this)) = (parse_family_summary_answer(answer, &task.inputs, &task.names), self.this.upgrade()) else {
            return Ok(());
        };
        let previous = self.chain.borrow().clone();
        let run = rt::spawn(async move {
            let _ = previous.await;
            this.save(task, parsed).await
        });
        self.chain.replace(run.clone());
        if let Err(error) = run.await {
            self.logger.warn(&format!("knowledge: a family summary could not be saved ({error})"));
        }
        self.change.emit(&());
        Ok(())
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(match &self.options.on_families_change {
            Some(subscribe) => subscribe(listener),
            None => Subscription::new(|| {}),
        })
    }
}
