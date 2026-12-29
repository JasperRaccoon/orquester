//! Port of apps/daemon/src/knowledge/search/concept-merges.ts
//!
//! Automatic concept merges: myKG often extracts one thing under several names. Concepts of the
//! same type whose vectors ([`ConceptVectors`]) are close AND whose names pass the guards below are
//! merged into one; the merges live in `concept-merges.json`, an overlay the graph re-applies at
//! every load (`KnowledgeGraph::set_concept_merges`), since myKG rewrites its output on every run.
//!
//! - the rule: [`concept_merge_refusal`] (type, similarity, lexical guard, numbers, negation, lists, Person) and [`plan_concept_merges`] (transitive per
//!   type, the kept concept), plus the deterministic Person rule ([`person_rule_groups`]: the same handle, or a handle written out as another Person's name;
//!   never two different full names, never chained) and the pairs LLM checks confirmed (`concept_merge_checks.rs`; merges `source: "checked"`, the answers
//!   kept in the file's `checks`);
//! - the file: read tolerant (`parse_knowledge_concept_merges_file`), written atomically;
//! - [`KnowledgeConceptMerges`]: plans after every complete vector computation, applies the overlay, lists and undoes merges (an undone merge is never made
//!   again), and answers similar concepts for concept details.
use super::concept_merge_checks::ConceptCheckMerges;
use super::concept_vectors::{ConceptPause, ConceptText, ConceptVectorMap, ConceptVectorSet, ConceptVectors, ConceptVectorsOptions, PAUSE_EVERY_ROWS, dot, pause_with};
use super::graph::{ConceptMergeOverlay, GraphConcept, GraphEdge, KnowledgeGraph, SimilarConceptHit};
use super::visibility::KnowledgeScope;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeConcept, KnowledgeConceptMerge, KnowledgeConceptMergeSource, KnowledgeConceptRef};
use orq_config_3::config_pkg::{
    KnowledgeConceptMergeCheck, KnowledgeConceptMergeRecord, KnowledgeConceptMergeRejection, KnowledgeConceptMergesFile,
    empty_knowledge_concept_merges_file, parse_knowledge_concept_merges_file, serialize_knowledge_concept_merges_file,
};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedderSource;
use orq_knowledge_transfer_1::knowledge::search::text::{concept_name_key, fold_accents, script_words};
use orq_knowledge_linking_1::knowledge::store::fs::write_file_atomic;
use rt::crypto::sha256_hex;
use rt::date::iso;
use rt::events::{Emitter, Subscription};
use rt::intl::locale_compare;
use rt::json::{self, Value};
use rt::promise::after_microtasks;
use rt::sort::{sort, sort_by};
use rt::{Promise, Result, fs, num, re, str16};
use serde_json::Map;
use std::borrow::Borrow;
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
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

/// Glue words left out of the token sets. "in", "on", "off", "out" stay: "Opt-in" and "Opt-out" are different things.
const STOPWORDS: &[&str] = &["the", "a", "an", "of", "for", "to", "and", "or", "with", "by", "at", "from", "as", "is", "your", "you", "its", "it"];
/// Words that turn a name around ("Do not offer a free trial"): both names need the same ones.
const NEGATIONS: &[&str] = &["not", "no", "never", "avoid", "without", "dont", "don", "cannot", "cant", "stop", "against", "non", "nor"];
/// Lexical guard bars (stricter than "one contains the other, or Jaccard ≥ 0.5", which passes "Vercel citations on Gemini" ~ "Replit citations
/// on Gemini" 0.967, "App Store" ~ "Mac App Store" 0.927, "TikTok" ~ "TikTok slideshows" 0.969): when one name's tokens contain the other's the overlap
/// must still be ≥ 0.75; otherwise ≥ 0.7, and never when each name has just one word the other lacks (a swap: "Utah age assurance law" ~ "Louisiana age
/// assurance law").
const CONTAINED_MIN_JACCARD: f64 = 0.75;
const OVERLAP_MIN_JACCARD: f64 = 0.7;

fn fold(name: &str) -> String {
    fold_accents(name).replace(['\'', '’'], "")
}

/// `/^\d/`.
fn starts_with_digit(token: &str) -> bool {
    token.starts_with(|c: char| c.is_ascii_digit())
}

/// A name's normalized words: lower case, no accents or glue words, a plural "s" dropped.
pub fn concept_name_tokens(name: &str) -> IndexSet<String> {
    let mut out = IndexSet::new();
    for word in script_words(&fold(name)) {
        if STOPWORDS.contains(&word) {
            continue;
        }
        let singular = if str16::len(word) > 3 && word.ends_with('s') && !word.ends_with("ss") { &word[..word.len() - 1] } else { word };
        out.insert(singular.to_owned());
    }
    out
}

/// The numbers and item marks in a name: "48-hour" → 48, "Guideline 3.1.2" → 3.1.2, "2.4.5(iii)" → 2.4.5 and (iii), "App Completeness (b)" → (b).
pub fn concept_name_numbers(name: &str) -> IndexSet<String> {
    let folded = fold(name);
    let mut out: IndexSet<String> = re!(r"\d+(?:[.,]\d+)*", "g").match_strs(&folded).into_iter().map(str::to_owned).collect();
    out.extend(re!(r"\(([a-z]|[ivx]{1,5})\)", "g").match_all(&folded).map(|mark| format!("({})", mark.str(1))));
    out
}

/// The negating words of a name ("Do not offer a free trial" → not).
pub fn concept_name_negations(name: &str) -> IndexSet<String> {
    concept_name_tokens(name).into_iter().filter(|token| NEGATIONS.contains(&token.as_str())).collect()
}

/// Whether a name lists several things ("AI Overviews and AI Mode", "Social / UGC").
fn lists_things(name: &str) -> bool {
    re!(r"\b(?:and|or)\b|[&+/,;]").test(&fold(name))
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

/// Why two concepts must not be merged automatically, or `None` when they may: same type; cosine ≥ `merge`; the lexical
/// guard; the same numbers; the same negations; both or neither a list; never two Persons unless their names are equal after normalization.
pub fn concept_merge_refusal<'a, 'b>(
    a: impl Into<ConceptLabel<'a>>,
    b: impl Into<ConceptLabel<'b>>,
    similarity: f64,
    thresholds: &ConceptMergeThresholds,
) -> Option<ConceptMergeRefusal> {
    let (a, b): (ConceptLabel, ConceptLabel) = (a.into(), b.into());
    if a.r#type != b.r#type {
        return Some(ConceptMergeRefusal::Type);
    }
    // A NaN similarity is refused too.
    if similarity.is_nan() || similarity < thresholds.merge {
        return Some(ConceptMergeRefusal::Similarity);
    }
    let ta = concept_name_tokens(a.name);
    let tb = concept_name_tokens(b.name);
    if a.r#type == "Person" && ta != tb {
        return Some(ConceptMergeRefusal::Person);
    }
    if concept_name_numbers(a.name) != concept_name_numbers(b.name) {
        return Some(ConceptMergeRefusal::Numbers);
    }
    let negations = |tokens: &IndexSet<String>| -> IndexSet<String> { tokens.iter().filter(|token| NEGATIONS.contains(&token.as_str())).cloned().collect() };
    if negations(&ta) != negations(&tb) {
        return Some(ConceptMergeRefusal::Negation);
    }
    if ta.is_empty() || tb.is_empty() {
        return Some(ConceptMergeRefusal::Lexical);
    }
    if ta != tb {
        let shared = ta.iter().filter(|token| tb.contains(*token)).count();
        let jaccard = shared as f64 / (ta.len() + tb.len() - shared) as f64;
        let contained = shared == ta.len() || shared == tb.len();
        let refused = if contained {
            jaccard < CONTAINED_MIN_JACCARD
        } else {
            jaccard < OVERLAP_MIN_JACCARD || (ta.len() - shared <= 1 && tb.len() - shared <= 1)
        };
        if refused {
            return Some(ConceptMergeRefusal::Lexical);
        }
    }
    if lists_things(a.name) != lists_things(b.name) {
        return Some(ConceptMergeRefusal::List);
    }
    None
}

/// Name words two concepts must share (of their union) for cosine at `similar` to make one back the other.
const BACKS_MIN_JACCARD: f64 = 0.5;

/// A name word on more than this share of all concept names ("us", "tiktok", "account", "trial", "free", "per", "user": 1% of the live graph's 3,103 names is
/// 31) says little about which claim a name makes: it does not count towards the two telling words of a substantial overlap ([`concept_backs`]).
pub const BACKS_COMMON_WORD_SHARE: f64 = 0.01;
/// … and on more than this many names (in a small graph 1% is a name or two).
const BACKS_COMMON_MIN_NAMES: f64 = 3.0;

/// The words of more than [`BACKS_COMMON_WORD_SHARE`] of `names`, and of more than 3 ([`concept_name_tokens`], numbers aside).
pub fn common_name_words(names: impl IntoIterator<Item = impl AsRef<str>>) -> IndexSet<String> {
    let mut counts: IndexMap<String, usize> = IndexMap::new();
    let mut total = 0_usize;
    for name in names {
        total += 1;
        for token in concept_name_tokens(name.as_ref()) {
            *counts.entry(token).or_default() += 1;
        }
    }
    let least = BACKS_COMMON_MIN_NAMES.max(BACKS_COMMON_WORD_SHARE * total as f64);
    let common = counts.into_iter().filter(|(token, count)| *count as f64 > least && !starts_with_digit(token));
    common.map(|(token, _)| token).collect()
}

/// One name substantially contains the other ([`concept_backs`]) when it holds this share of the shorter name's words, two of them telling ones (not
/// [`common_name_words`]), at cosine ≥ [`BACKS_SUBSTANTIAL_SIMILARITY`]: "Set language and region to target country" (set, language, country of its 5
/// words) in "Set language to English and country to United States on the setup screens, then connect to wifi" 0.914. Without the telling words, shared
/// common words backed opposites: "Card-free trial" ~ "Card-required (opt-out) trials", "Web checkout instead of IAP" ~ "IAP as the default checkout".
const BACKS_SUBSTANTIAL_SHARE: f64 = 0.6;
const BACKS_SUBSTANTIAL_SIMILARITY: f64 = 0.9;
/// Close by concept vector alone, with two name words shared: same-type claim names at or above it restate one claim (8 of the 9 claim pairs on different
/// entries at ≥ 0.965); below it opposite advice appears: "Upload a custom EULA" ~ "Use Apple's own EULA link" 0.961.
const BACKS_CLOSE_SIMILARITY: f64 = 0.965;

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
    let (a, b): (ConceptLabel, ConceptLabel) = (a.into(), b.into());
    let contained_bar = thresholds.contained.unwrap_or(thresholds.similar);
    let lowest = contained_bar.min(thresholds.similar).min(BACKS_SUBSTANTIAL_SIMILARITY);
    if a.r#type != b.r#type || similarity.is_nan() || similarity < lowest {
        return false;
    }
    if concept_name_numbers(a.name) != concept_name_numbers(b.name) || concept_name_negations(a.name) != concept_name_negations(b.name) {
        return false;
    }
    let ta = concept_name_tokens(a.name);
    let tb = concept_name_tokens(b.name);
    let (small, large) = if ta.len() <= tb.len() { (&ta, &tb) } else { (&tb, &ta) };
    let mut shared = 0;
    let mut telling = 0;
    for token in small {
        if !large.contains(token) {
            continue;
        }
        shared += 1;
        if !common.contains(token) {
            telling += 1;
        }
    }
    if small.len() >= 3 && shared == small.len() {
        return similarity >= contained_bar;
    }
    if shared < 2 || (ta.len() - shared == 1 && tb.len() - shared == 1) {
        return false;
    }
    if similarity >= BACKS_SUBSTANTIAL_SIMILARITY && telling >= 2 && shared as f64 >= BACKS_SUBSTANTIAL_SHARE * small.len() as f64 {
        return true;
    }
    if similarity >= BACKS_CLOSE_SIMILARITY {
        return true;
    }
    similarity >= thresholds.similar && shared as f64 / (ta.len() + tb.len() - shared) as f64 >= BACKS_MIN_JACCARD
}

/// Claim types a part of a compound claim may be backed by ([`compound_backing`]).
pub const COMPOUND_PART_TYPES: &[&str] = &["Tactic", "Rule", "Guideline", "Result", "Metric"];

/// A compound claim is backed when two or more of its parts are, holding at least this share of its words.
const COMPOUND_BACKED_SHARE: f64 = 0.5;
/// Small numbers as words, read as numbers in a part ("twice a day" → 2).
pub fn part_number_word(token: &str) -> Option<&'static str> {
    Some(match token {
        "one" | "once" => "1",
        "two" | "twice" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "ten" => "10",
        _ => return None,
    })
}

/// A claim name's parts, when it lists several steps ("Buy a used iPhone 12 (~$50), factory reset it and take the SIM out" → "Buy a used iPhone 12 (~$50)",
/// "factory reset it", "take the SIM out"): split at commas, semicolons and "and" / "then" / "plus" outside parentheses. One part: not compound.
pub fn compound_parts(name: &str) -> Vec<String> {
    // The separators inside parentheses, masked byte for byte (they are ASCII).
    let masked = re!(r"\([^)]*\)", "g")
        .replace_with(name, |inside| re!(r"[,;]|\b(?:and|then|plus)\b", "gi").replace_with(inside.text(), |separator| "\0".repeat(separator.text().len())));
    let mut parts = Vec::new();
    let mut start = 0;
    for separator in re!(r"\s*[,;]\s*(?:then\s+|and\s+)?|\s+(?:and|then|plus)\s+", "gi").match_all(&masked) {
        parts.push(&name[start..separator.start()]);
        start = separator.end();
    }
    parts.push(&name[start..]);
    parts.into_iter().map(str16::trim).filter(|part| !concept_name_tokens(part).is_empty()).map(str::to_owned).collect()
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
    let parts = compound_parts(name);
    if parts.len() < 2 {
        return Vec::new();
    }
    let numbers_of = |name: &str| -> IndexSet<String> {
        let mut out = concept_name_numbers(name);
        out.extend(concept_name_tokens(name).iter().filter_map(|token| part_number_word(token)).map(str::to_owned));
        out
    };
    struct Candidate<'a> {
        id: &'a str,
        words: IndexSet<String>,
        numbers: IndexSet<String>,
    }
    let candidates: Vec<Candidate> = others
        .iter()
        .filter(|other| {
            COMPOUND_PART_TYPES.contains(&other.r#type.as_str()) && other.similarity >= minimum && other.entry_ids.iter().any(|id| !entry_ids.contains(id))
        })
        .map(|other| Candidate { id: &other.id, words: concept_name_tokens(&other.name), numbers: numbers_of(&other.name) })
        .collect();
    let mut total = 0;
    let mut backed = 0;
    let mut backed_parts = 0;
    let mut by = IndexSet::new();
    for part in &parts {
        let mut words = concept_name_tokens(part);
        words.retain(|token| !starts_with_digit(token) && part_number_word(token).is_none());
        total += words.len();
        let telling: Vec<&String> = words.iter().filter(|word| !common.contains(*word)).collect();
        if words.len() < 2 || telling.is_empty() {
            continue;
        }
        let numbers = numbers_of(part);
        let backer = candidates.iter().find(|other| {
            telling.iter().all(|word| other.words.contains(*word))
                && 3 * words.iter().filter(|word| other.words.contains(*word)).count() >= 2 * words.len()
                && other.numbers.iter().all(|number| numbers.contains(number))
        });
        let Some(backer) = backer else { continue };
        backed += words.len();
        backed_parts += 1;
        by.insert(backer.id.to_owned());
    }
    if backed_parts >= 2 && backed as f64 >= COMPOUND_BACKED_SHARE * total as f64 { by.into_iter().collect() } else { Vec::new() }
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

/// One word of letters, digits, "_", "." or "-": the shape of a handle.
fn has_handle_shape(text: &str) -> bool {
    re!(r"^[\p{L}\p{N}_.-]{3,}$", "u").test(text)
}
/// A plain capitalized word ("Sam", "Alex"): a first name, never taken for a handle.
fn has_first_name_shape(text: &str) -> bool {
    re!(r"^\p{Lu}\p{Ll}+$", "u").test(text)
}

/// A handle's text: trimmed, no leading "@"; `None` unless it has the shape of a handle ([`has_handle_shape`]).
fn handle_text(value: Option<&str>) -> Option<String> {
    let text = str16::nfkc(value?);
    let bare = str16::trim(&text).trim_start_matches('@');
    has_handle_shape(bare).then(|| bare.to_owned())
}

/// A handle as compared: trimmed, no leading "@", lower case (handles are case-insensitive); `None` unless it is one word of letters, digits, "_", "." or "-"
/// of 3+ characters. Punctuation stays: "danielhangan_" and "danielhangan" are different accounts.
pub fn person_handle(value: Option<&str>) -> Option<String> {
    handle_text(value).map(|text| text.to_lowercase())
}

/// A Person's own name, or `None` when it has none (the graph then names it by its id).
fn real_name(person: &PlanConcept) -> Option<String> {
    let name = str16::trim(&str16::nfkc(&person.name)).to_owned();
    (!name.is_empty() && name != person.id).then_some(name)
}

/// The handle a Person's name is written as, compared like [`person_handle`]: "@jasonugc", or a name with the shape of a handle that is not a plain
/// capitalized word ("jasonugc", "KCodes7777"; not "Sam"). Whether it IS a given handle also needs the case to match ([`name_is_handle`]).
fn name_as_handle(name: Option<&str>) -> Option<String> {
    let name = name?;
    if name.starts_with('@') {
        return person_handle(Some(name));
    }
    (has_handle_shape(name) && !has_first_name_shape(name)).then(|| name.to_lowercase())
}

/// Whether a name is exactly this handle written out: "@JasonUGC" for jasonugc, or "jasonugc" itself (case kept).
fn name_is_handle(name: Option<&str>, handle: Option<&str>) -> bool {
    let (Some(name), Some(text)) = (name, handle_text(handle)) else { return false };
    if name.starts_with('@') {
        return person_handle(Some(name)) == Some(text.to_lowercase());
    }
    name_as_handle(Some(name)).is_some() && name == text
}

/// A name of two words or more ("Alex Nguyen"); `None` for none or one word.
fn full_name(person: &PlanConcept) -> Option<String> {
    real_name(person).filter(|name| re!(r"\s+").split(name).len() >= 2)
}

/// Whether two Persons' names have the same words; names without any ("🦊", "🐻") are the same only as written.
fn same_person_name(x: &str, y: &str) -> bool {
    let words = concept_name_tokens(x);
    x == y || (!words.is_empty() && words == concept_name_tokens(y))
}

/// The Person rule for two Persons (deterministic, no LLM): the same handle ("@jasonugc" and "JasonUGC"), or one's handle written out as the other's name
/// ("jason", handle jasonugc, and a Person named "jasonugc"). Never two Persons whose full names (two words or more) differ: "Alex Nguyen" (@alex) and "Alex
/// Chen" (handle alex) share a handle on different platforms. A first name is never a handle: "Sam" is not "Samantha Lee" (handle sam).
pub fn person_rule_pair(x: &PlanConcept, y: &PlanConcept) -> bool {
    if x.r#type != "Person" || y.r#type != "Person" || x.id == y.id {
        return false;
    }
    if let (Some(fx), Some(fy)) = (full_name(x), full_name(y))
        && !same_person_name(&fx, &fy)
    {
        return false;
    }
    let hx = person_handle(x.handle.as_deref());
    if hx.is_some() && hx == person_handle(y.handle.as_deref()) {
        return true;
    }
    name_is_handle(real_name(y).as_deref(), x.handle.as_deref()) || name_is_handle(real_name(x).as_deref(), y.handle.as_deref())
}

/// Whether two Persons may be in one merge: the same name (the cosine rule's), or the Person rule's pair.
fn persons_join(x: &PlanConcept, y: &PlanConcept) -> bool {
    same_person_name(&x.name, &y.name) || person_rule_pair(x, y)
}

/// The Person rule's pairs ([`person_rule_pair`]) as concept ids, each once, in a stable order.
pub fn person_handle_pairs(concepts: &[PlanConcept]) -> Vec<(String, String)> {
    // Only Persons sharing a handle key (their handle, or their name written as a handle) can pair.
    let mut by_key: IndexMap<String, Vec<&PlanConcept>> = IndexMap::new();
    for person in concepts.iter().filter(|concept| concept.r#type == "Person") {
        let keys = IndexSet::from([person_handle(person.handle.as_deref()), name_as_handle(real_name(person).as_deref())]);
        for key in keys.into_iter().flatten() {
            by_key.entry(key).or_default().push(person);
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for list in by_key.values() {
        for (i, x) in list.iter().enumerate() {
            for y in &list[i + 1..] {
                let (a, b) = if str16::compare(&x.id, &y.id).is_lt() { (&x.id, &y.id) } else { (&y.id, &x.id) };
                let pair = (a.clone(), b.clone());
                if seen.contains(&pair) || !person_rule_pair(x, y) {
                    continue;
                }
                seen.insert(pair.clone());
                out.push(pair);
            }
        }
    }
    sort_by(&mut out, |x, y| str16::compare(&x.0, &y.0).then_with(|| str16::compare(&x.1, &y.1)));
    out
}

/// The merges the Person rule makes, without chaining: Persons that pair with exactly the same Persons (each other included) are one group, so every two in a
/// group are a pair of the rule. Persons its pairs connect form one group when every two of them pair; otherwise only the ones that cannot be told apart are
/// merged: two unnamed Persons with one handle merge, while "alexdev" pairing with both "Alex Nguyen" and "Alex Chen" (who do not pair) joins neither. Sorted
/// ids, in a stable order.
pub fn person_rule_groups(concepts: &[PlanConcept]) -> Vec<Vec<String>> {
    let mut partners: IndexMap<String, IndexSet<String>> = IndexMap::new();
    for (a, b) in person_handle_pairs(concepts) {
        for (x, y) in [(&a, &b), (&b, &a)] {
            partners.entry(x.clone()).or_insert_with(|| IndexSet::from([x.clone()])).insert(y.clone());
        }
    }
    let mut by_neighbourhood: IndexMap<Vec<String>, Vec<String>> = IndexMap::new();
    for (id, set) in partners {
        let mut key: Vec<String> = set.into_iter().collect();
        sort(&mut key);
        by_neighbourhood.entry(key).or_default().push(id);
    }
    let mut groups: Vec<Vec<String>> = by_neighbourhood.into_values().filter(|group| group.len() >= 2).collect();
    for group in &mut groups {
        sort(group);
    }
    sort_by(&mut groups, |x, y| str16::compare(&x[0], &y[0]));
    groups
}

#[derive(Clone, Default)]
pub struct ConceptMergePlanInput {
    pub concepts: Vec<PlanConcept>,
    /// Concept id → L2-normalized vector; concepts without one are never merged anew.
    pub vectors: ConceptVectorMap,
    pub thresholds: ConceptMergeThresholds,
    /// The merges made so far (kept: their concepts stay together).
    pub existing: Vec<KnowledgeConceptMergeRecord>,
    /// Undone merges: no two concepts of one are merged again (one whose id is gone is found by its name).
    pub rejected: Vec<KnowledgeConceptMergeRejection>,
    /// Pairs LLM checks confirmed (merged with `source: "checked"`, whatever the name guards say).
    pub checked: Vec<CheckedConceptPair>,
    /// ISO date-time.
    pub now: String,
    /// Awaited every [`PAUSE_EVERY_ROWS`] rows of comparisons.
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
    let mut ids = concept_ids.to_vec();
    sort(&mut ids);
    format!("cm_{}", &sha256_hex(format!("{type}\0{}", ids.join("\0")))[..12])
}

/// The most entries, then the shortest name, then the smallest id.
fn kept_order(a: &PlanConcept, b: &PlanConcept) -> Ordering {
    b.entry_count.cmp(&a.entry_count).then_with(|| str16::len(&a.name).cmp(&str16::len(&b.name))).then_with(|| str16::compare(&a.id, &b.id))
}
/// `b - a` as a sort's answer.
fn descending(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}
/// Four decimals.
fn round_similarity(similarity: f64) -> f64 {
    num::round(similarity * 10_000.0) / 10_000.0
}
/// A set of concept ids as a key.
fn group_key(ids: &[&str]) -> String {
    let mut ids = ids.to_vec();
    sort(&mut ids);
    ids.join("\0")
}

/// The concept a merge keeps: the most entries, then the shortest name, then the smallest id. `None` for no concepts.
pub fn kept_concept<T: Borrow<PlanConcept>>(concepts: &[T]) -> Option<&T> {
    concepts.iter().min_by(|a, b| kept_order((*a).borrow(), (*b).borrow()))
}

/// Finds the concept of an id, or, when the graph no longer has the id, every concept of that type and name.
pub struct ConceptLookup<'a> {
    concepts: Vec<(&'a str, ConceptLabel<'a>)>,
    ids: HashSet<&'a str>,
    by_name: OnceCell<HashMap<String, Vec<&'a str>>>,
}
impl<'a> ConceptLookup<'a> {
    /// The concepts as `(id, type and name)`.
    pub fn new(concepts: impl IntoIterator<Item = (&'a str, ConceptLabel<'a>)>) -> Self {
        let concepts: Vec<_> = concepts.into_iter().collect();
        Self { ids: concepts.iter().map(|(id, _)| *id).collect(), concepts, by_name: OnceCell::new() }
    }
    fn find(&self, id: &str, r#type: Option<&str>, name: Option<&str>) -> Vec<&'a str> {
        if let Some(id) = self.ids.get(id) {
            return vec![id];
        }
        let Some((r#type, name)) = r#type.zip(name) else { return vec![] };
        let by_name = self.by_name.get_or_init(|| {
            let mut by_name: HashMap<String, Vec<&'a str>> = HashMap::new();
            for (id, label) in &self.concepts {
                by_name.entry(concept_name_key(label.r#type, label.name)).or_default().push(id);
            }
            by_name
        });
        by_name.get(&concept_name_key(r#type, name)).cloned().unwrap_or_default()
    }
}

/// The concepts each concept must not be merged with: the others of its undone merges, whose concepts `lookup` finds by id or else by name.
/// `checked`: the concept ids and names of the pairs checks confirmed.
pub fn undone_merge_pairs<'a, 'n>(
    lookup: &ConceptLookup<'a>,
    rejected: &'n [KnowledgeConceptMergeRejection],
    checked: impl IntoIterator<Item = (&'n str, &'n str)>,
) -> HashMap<&'a str, HashSet<&'a str>> {
    // An undone merge without names (an older build's) takes them from its concepts' checks.
    let checked_names: HashMap<&str, &str> = checked.into_iter().collect();
    let mut out: HashMap<&str, HashSet<&str>> = HashMap::new();
    for rejection in rejected {
        // Every concept of a shared name stands for it: the undone concepts may be two spellings of one name.
        let concepts = rejection.concepts.iter().enumerate().map(|(i, id)| {
            let own = rejection.names.as_ref().and_then(|names| names.get(i)).map(String::as_str).filter(|name| !name.is_empty());
            lookup.find(id, Some(&rejection.r#type), own.or_else(|| checked_names.get(id.as_str()).copied()))
        });
        let concepts: Vec<Vec<&str>> = concepts.collect();
        for (i, own) in concepts.iter().enumerate() {
            let others = concepts.iter().enumerate().filter(|(j, _)| *j != i).flat_map(|(_, others)| others);
            for (a, b) in own.iter().flat_map(|a| others.clone().map(move |b| (*a, *b))).filter(|(a, b)| a != b) {
                out.entry(a).or_default().insert(b);
            }
        }
    }
    out
}

/// The union-find of a planning pass.
struct MergeGroups<'a> {
    by_id: &'a IndexMap<&'a str, &'a PlanConcept>,
    parent: HashMap<&'a str, &'a str>,
    /// Root → its group's ids.
    members: IndexMap<&'a str, Vec<&'a str>>,
    min_similarity: HashMap<&'a str, f64>,
    /// Roots of groups a checked pair (or a checked merge) joined.
    checked_roots: HashSet<&'a str>,
    /// The other concepts of a concept's undone merges.
    forbidden: HashMap<&'a str, HashSet<&'a str>>,
}
impl<'a> MergeGroups<'a> {
    fn new(input: &'a ConceptMergePlanInput, by_id: &'a IndexMap<&'a str, &'a PlanConcept>, lookup: &ConceptLookup<'a>) -> Self {
        let checked = input.checked.iter().flat_map(|pair| [pair.name_a.as_deref().map(|name| (&*pair.a, name)), pair.name_b.as_deref().map(|name| (&*pair.b, name))]);
        let forbidden = undone_merge_pairs(lookup, &input.rejected, checked.flatten());
        Self {
            by_id,
            parent: by_id.keys().map(|id| (*id, *id)).collect(),
            members: by_id.keys().map(|id| (*id, vec![*id])).collect(),
            min_similarity: HashMap::new(),
            checked_roots: HashSet::new(),
            forbidden,
        }
    }
    /// The root of a concept of the graph.
    fn find(&mut self, id: &str) -> &'a str {
        let mut root = self.parent[id];
        while self.parent[root] != root {
            root = self.parent[root];
        }
        let mut at = self.parent[id];
        if let Some(parent) = self.parent.get_mut(id) {
            *parent = root;
        }
        while at != root {
            at = self.parent.insert(at, root).unwrap_or(root);
        }
        root
    }
    /// Two Persons join only when every two of the joined group are one person ([`persons_join`]): no chains.
    fn persons_apart(&self, ma: &[&str], mb: &[&str]) -> bool {
        let person = |id: &&str| self.by_id.get(id).copied();
        if ma.first().and_then(person).is_none_or(|first| first.r#type != "Person") {
            return false;
        }
        ma.iter().filter_map(person).any(|x| mb.iter().filter_map(person).any(|y| !persons_join(x, y)))
    }
    /// Joins two concepts' groups; false when they are one already, or must not be.
    fn union(&mut self, a: &str, b: &str, similarity: f64, check_forbidden: bool) -> bool {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return false;
        }
        let (ma, mb) = (&self.members[ra], &self.members[rb]);
        if check_forbidden && ma.iter().any(|x| self.forbidden.get(x).is_some_and(|others| mb.iter().any(|y| others.contains(y)))) {
            return false;
        }
        if check_forbidden && self.persons_apart(ma, mb) {
            return false;
        }
        let (root, child) = if ma.len() >= mb.len() { (ra, rb) } else { (rb, ra) };
        self.parent.insert(child, root);
        let joined = self.members.shift_remove(child).unwrap_or_default();
        self.members[root].extend(joined);
        let lowest = |id: &str| self.min_similarity.get(id).copied().unwrap_or(f64::INFINITY);
        let lowest = lowest(ra).min(lowest(rb)).min(similarity);
        self.min_similarity.insert(root, lowest);
        self.min_similarity.remove(child);
        if self.checked_roots.remove(child) {
            self.checked_roots.insert(root);
        }
        true
    }
}

/// The merges after a planning pass: every existing merge stays (its concepts that exist are seeded together), and same-type pairs that pass
/// [`concept_merge_refusal`] join them, closest first, transitively (union-find), except across an undone merge. A group equal to an existing merge keeps that
/// record; a new or grown group becomes a new record (replacing the merges it absorbed) with the kept concept of [`kept_concept`] and the lowest similarity
/// that joined it. A merge whose concepts are gone is dropped, unless no concept is loaded at all.
///
/// Beside the cosine pairs: the Person rule's groups ([`person_rule_groups`]) and the pairs LLM checks confirmed (`checked`) join groups first, never across an
/// undone merge. Persons join a group only when every two of it are one person (the same name, or a pair of the Person rule), and an earlier Person merge (not
/// a checked one) that is no longer so is dropped. A new group one of them joined is `source: "checked"` when a checked pair (or a checked merge it absorbed) is
/// in it; a group of exactly one checked pair keeps the concept the checker chose.
pub async fn plan_concept_merges(input: ConceptMergePlanInput) -> ConceptMergePlan {
    let input = &input;
    let by_id: IndexMap<&str, &PlanConcept> = input.concepts.iter().map(|concept| (concept.id.as_str(), concept)).collect();
    let lookup = ConceptLookup::new(input.concepts.iter().map(|concept| (&*concept.id, concept.into())));
    let mut groups = MergeGroups::new(input, &by_id, &lookup);

    // Seed the merges made so far (a concept already claimed by an earlier one stays there, as the graph applies them).
    let mut claimed: HashSet<&str> = HashSet::new();
    // By index in `existing`: its concepts that exist.
    let mut present_of: IndexMap<usize, Vec<&str>> = IndexMap::new();
    // Person merges an earlier rule made that the Person rule no longer allows (different people): undone.
    let mut dropped: HashSet<usize> = HashSet::new();
    for (index, record) in input.existing.iter().enumerate() {
        let into = record.into.as_str();
        let all: IndexSet<&str> = std::iter::once(into).chain(record.merged.iter().map(String::as_str)).collect();
        let exists = |id: &&str| by_id.get(id).is_some_and(|concept| concept.r#type == record.r#type) && !claimed.contains(id);
        let present: Vec<&str> = all.into_iter().filter(exists).collect();
        if !by_id.contains_key(into) || present.first() != Some(&into) || present.len() < 2 {
            continue;
        }
        let checked = record.source.as_deref() == Some("checked");
        if record.r#type == "Person" && !checked && groups.persons_apart(&present, &present) {
            dropped.insert(index);
            continue;
        }
        claimed.extend(&present);
        for id in &present[1..] {
            groups.union(into, id, record.similarity, false);
        }
        present_of.insert(index, present);
        if checked {
            let root = groups.find(into);
            groups.checked_roots.insert(root);
        }
    }

    // The Person rule, then the pairs LLM checks confirmed.
    let vector_dot = |a: &str, b: &str| match (input.vectors.get(a), input.vectors.get(b)) {
        (Some(x), Some(y)) if x.len() == y.len() => dot(x, y),
        _ => 1.0,
    };
    let person_groups = person_rule_groups(&input.concepts);
    for group in &person_groups {
        for id in &group[1..] {
            groups.union(&group[0], id, vector_dot(&group[0], id), true);
        }
    }
    let mut keep_of: HashMap<String, &str> = HashMap::new();
    for pair in &input.checked {
        let r#type = pair.r#type.as_deref();
        let (a, b) = (lookup.find(&pair.a, r#type, pair.name_a.as_deref()), lookup.find(&pair.b, r#type, pair.name_b.as_deref()));
        // A name two concepts share says neither.
        let ([a], [b]) = (&a[..], &b[..]) else { continue };
        let (a, b) = (by_id[a], by_id[b]);
        if a.id == b.id || a.r#type != b.r#type {
            continue;
        }
        let joined = groups.union(&a.id, &b.id, pair.similarity, true);
        let root = groups.find(&a.id);
        if joined || root == groups.find(&b.id) {
            if joined {
                groups.checked_roots.insert(root);
            }
            let keep = pair.keep.as_ref().and_then(|keep| if *keep == pair.a { Some(a) } else { (*keep == pair.b).then_some(b) });
            if let Some(keep) = keep {
                keep_of.insert(group_key(&[&a.id, &b.id]), &keep.id);
            }
        }
    }

    // Same-type candidate pairs, closest first.
    let mut by_type: IndexMap<&str, Vec<(&PlanConcept, &Rc<[f32]>)>> = IndexMap::new();
    for concept in &input.concepts {
        if let Some(vector) = input.vectors.get(&concept.id) {
            by_type.entry(&concept.r#type).or_default().push((concept, vector));
        }
    }
    let mut candidates: Vec<(&str, &str, f64)> = Vec::new();
    let mut rows = 0;
    for list in by_type.values() {
        for (i, (a, a_vector)) in list.iter().enumerate() {
            rows += 1;
            if rows % PAUSE_EVERY_ROWS == 0 {
                pause_with(input.pause.as_ref()).await;
            }
            for (b, b_vector) in &list[i + 1..] {
                let similarity = dot(a_vector, b_vector);
                if similarity < input.thresholds.merge {
                    continue;
                }
                if concept_merge_refusal(*a, *b, similarity, &input.thresholds).is_none() {
                    candidates.push((&a.id, &b.id, similarity));
                }
            }
        }
    }
    sort_by(&mut candidates, |x, y| descending(x.2, y.2).then_with(|| str16::compare(x.0, y.0)).then_with(|| str16::compare(x.1, y.1)));
    for (a, b, similarity) in candidates {
        groups.union(a, b, similarity, true);
    }

    // Groups → records.
    let record_by_group: HashMap<String, usize> = present_of.iter().map(|(index, present)| (group_key(present), *index)).collect();
    let mut kept_records: HashSet<usize> = HashSet::new();
    let mut added: Vec<KnowledgeConceptMergeRecord> = Vec::new();
    for (root, ids) in &groups.members {
        if ids.len() < 2 {
            continue;
        }
        let key = group_key(ids);
        if let Some(same) = record_by_group.get(&key) {
            kept_records.insert(*same);
            continue;
        }
        let concepts: Vec<&PlanConcept> = ids.iter().filter_map(|id| by_id.get(id).copied()).collect();
        let chosen = if ids.len() == 2 { keep_of.get(&key).and_then(|id| by_id.get(id)) } else { None };
        let Some(keep) = chosen.or_else(|| kept_concept(&concepts)).copied() else { continue };
        let mut merged: Vec<&PlanConcept> = concepts.into_iter().filter(|concept| concept.id != keep.id).collect();
        sort_by(&mut merged, |a, b| kept_order(a, b));
        let similarity = groups.min_similarity.get(root).copied().unwrap_or(input.thresholds.merge);
        added.push(KnowledgeConceptMergeRecord {
            id: concept_merge_id(&keep.r#type, &ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>()),
            r#type: keep.r#type.clone(),
            into: keep.id.clone(),
            merged: merged.into_iter().map(|concept| concept.id.clone()).collect(),
            similarity: round_similarity(similarity),
            created_at: input.now.clone(),
            source: groups.checked_roots.contains(root).then(|| "checked".to_owned()),
            extra: Map::new(),
        });
    }
    // An existing merge stays unless a new group absorbed it. One that merges nothing in this graph (its concepts were renamed or are gone) goes, unless
    // the graph has no concepts at all (none loaded yet): a merge a check confirmed is found again by name above, and the rule re-plans the rest.
    let stays = |index: &usize| {
        !dropped.contains(index) && (kept_records.contains(index) || (!present_of.contains_key(index) && input.concepts.is_empty()))
    };
    let kept: Vec<usize> = (0..input.existing.len()).filter(stays).collect();
    let mut merges: Vec<KnowledgeConceptMergeRecord> = kept.iter().map(|index| input.existing[*index].clone()).collect();
    let ids: HashSet<String> = merges.iter().map(|merge| merge.id.clone()).collect();
    merges.extend(added.into_iter().filter(|record| !ids.contains(&record.id)));
    // The same list only when every existing merge stayed and none came.
    let changed = kept.len() != input.existing.len() || merges.len() != input.existing.len();
    ConceptMergePlan { merges, changed }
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

/// The merge records a graph overlay applies: the file's, in order.
fn overlay_of(file: &KnowledgeConceptMergesFile) -> Vec<ConceptMergeOverlay> {
    file.merges.iter().map(ConceptMergeOverlay::from).collect()
}

/// Something read from the graph's concepts, remembered for one load.
type PerLoad<T> = RefCell<Option<(i64, Rc<T>)>>;

/// [`KnowledgeConceptMerges::backing`]'s answers for one set of vectors, load and merges.
struct Backed {
    set: Rc<ConceptVectorSet>,
    /// The graph's load revision and revision.
    revision: (i64, i64),
    map: HashMap<String, Rc<[String]>>,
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
    file: RefCell<Rc<KnowledgeConceptMergesFile>>,
    /// Set when the file is not to be written (a newer build's, or one that could not be read): nothing is merged.
    read_only: Cell<bool>,
    /// Settled once every change of the file asked for so far is done.
    chain: RefCell<Promise<()>>,
    listeners: Emitter<()>,
    planned_listeners: Emitter<()>,
    unsubscribe: RefCell<Vec<Subscription>>,
    by_type: PerLoad<HashMap<String, Rc<[String]>>>,
    by_id: PerLoad<HashMap<String, Rc<GraphConcept>>>,
    common: PerLoad<IndexSet<String>>,
    backed: RefCell<Option<Backed>>,
    stopped: Cell<bool>,
    this: Weak<Self>,
}
impl KnowledgeConceptMerges {
    pub fn new(options: KnowledgeConceptMergesOptions) -> Rc<Self> {
        let logger = options.logger.unwrap_or_else(rt::console::console);
        let vectors = ConceptVectors::new(ConceptVectorsOptions {
            embedders: options.embedders,
            dir: options.vectors_dir,
            logger: Some(logger.clone()),
            pause: options.pause.clone(),
        });
        Rc::new_cyclic(|this| Self {
            vectors,
            graph: options.graph,
            path: options.path,
            logger,
            now: options.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            thresholds_of: options.thresholds.unwrap_or_else(|| Rc::new(concept_thresholds_for)),
            pause: options.pause,
            file: RefCell::new(Rc::new(empty_knowledge_concept_merges_file())),
            read_only: Cell::new(false),
            chain: RefCell::new(Promise::resolved(())),
            listeners: Emitter::new(),
            planned_listeners: Emitter::new(),
            unsubscribe: RefCell::default(),
            by_type: RefCell::default(),
            by_id: RefCell::default(),
            common: RefCell::default(),
            backed: RefCell::default(),
            stopped: Cell::new(false),
            this: this.clone(),
        })
    }
    /// Read the file and apply it; then follow graph loads. Never fails. Call before the graph's first load.
    pub async fn start(&self) {
        self.read().await;
        let Some(this) = self.this.upgrade() else { return };
        // Nothing to overlay leaves the graph (and its revision) as it is.
        let merges = overlay_of(&self.file());
        if !merges.is_empty() {
            self.graph.set_concept_merges(merges);
        }
        // The closures hold this alive until `stop`.
        let similar = this.clone();
        self.graph.set_similar_concepts(Some(Rc::new(move |id| similar.similar(id))));
        let similarity = this.clone();
        self.graph.set_concept_similarity(Some(Rc::new(move |a, b| similarity.similarity(a, b))));
        let (backing, ready) = (this.clone(), this.clone());
        self.graph.set_backing_concepts(Some(Rc::new(move |id| backing.backing(id))), Some(Rc::new(move || ready.calibrated().is_some())));
        let loaded = this.clone();
        let subscription = self.graph.on_load(Rc::new(move || loaded.graph_loaded()));
        self.unsubscribe.borrow_mut().push(subscription);
        let subscription = self.vectors.on_computed(Rc::new(move || {
            this.graph.backing_moved();
            this.plan().detach();
        }));
        self.unsubscribe.borrow_mut().push(subscription);
        self.vectors.start();
        if self.graph.load_revision() > 0 {
            self.graph_loaded();
        }
    }
    pub async fn stop(&self) {
        self.stopped.set(true);
        for subscription in self.unsubscribe.take() {
            subscription.off();
        }
        self.graph.set_similar_concepts(None);
        self.graph.set_concept_similarity(None);
        self.graph.set_backing_concepts(None, None);
        self.vectors.stop().await;
        let chain = self.chain();
        chain.await;
    }
    /// Resolves once vectors and planning have settled (tests).
    pub async fn idle(&self) {
        loop {
            self.vectors.idle().await;
            let chain = self.chain();
            chain.clone().await;
            if chain.ptr_eq(&self.chain()) {
                self.vectors.idle().await;
                if chain.ptr_eq(&self.chain()) {
                    return;
                }
            }
        }
    }
    /// Called when planning changed the merges in effect (the graph revision moved); an undo is announced by its route.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
    /// Called after every planning pass over a complete set of vectors (whether or not the merges changed): the LLM concept checks may have new candidates.
    pub fn on_planned(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.planned_listeners.on(move |()| listener())
    }
    /// What the LLM concept checks choose candidates from: myKG's concepts, their vectors from a calibrated model, the undone merges and the checks so far;
    /// `None` until the vectors are complete, or while the file is not to be written.
    pub fn check_state(&self) -> Option<ConceptCheckState> {
        if self.read_only.get() || self.stopped.get() {
            return None;
        }
        let (set, thresholds) = self.calibrated()?;
        let file = self.file();
        let graph = self.graph.clone();
        Some(ConceptCheckState {
            concepts: self.graph.base_concepts(),
            edges: Some(self.graph.base_edges()),
            set,
            thresholds,
            rejected: file.rejected.clone(),
            checks: file.checks.clone(),
            canonical: Rc::new(move |id| graph.canonical_concept_id(id)),
        })
    }
    /// Records an LLM check of two concepts (replacing an earlier one of the pair) and plans again: a pair found to be one thing becomes a merge (`source:
    /// "checked"`). Undone like any merge.
    pub async fn record_check(&self, check: KnowledgeConceptMergeCheck) -> Result<()> {
        let Some(this) = self.this.upgrade() else { return Ok(()) };
        let recording = rt::spawn(async move {
            let same = check.same;
            let recorded = this.serialize(move |this| async move {
                if this.read_only.get() || this.stopped.get() {
                    return Ok(false);
                }
                let mut record = check;
                if !str16::compare(&record.a, &record.b).is_lt() {
                    std::mem::swap(&mut record.a, &mut record.b);
                    // The names go with their concepts (one of a pair with itself stays where it was).
                    if record.a != record.b {
                        std::mem::swap(&mut record.name_a, &mut record.name_b);
                    }
                }
                let mut file = KnowledgeConceptMergesFile::clone(&this.file());
                file.checks.retain(|check| !(check.a == record.a && check.b == record.b));
                file.checks.push(record);
                this.write(file).await?;
                Ok(true)
            });
            if recorded.await? && same {
                this.plan().await;
            }
            Ok(())
        });
        recording.await
    }
    /// Merges in effect on the current graph.
    pub fn count(&self) -> usize {
        self.graph.concept_merges().len()
    }
    /// `GET knowledge_routes::concept_merges`: the merges whose concepts the scope can see, newest first.
    pub fn list(&self, scope: &KnowledgeScope) -> Vec<KnowledgeConceptMerge> {
        let file = self.file();
        let checked: HashSet<&str> = file.merges.iter().filter(|merge| merge.source.as_deref() == Some("checked")).map(|merge| merge.id.as_str()).collect();
        let mut merges: Vec<KnowledgeConceptMerge> = self
            .graph
            .visible_concept_merges(scope)
            .into_iter()
            .map(|merge| KnowledgeConceptMerge {
                source: checked.contains(merge.id.as_str()).then_some(KnowledgeConceptMergeSource::Checked),
                id: merge.id,
                into: merge.into,
                merged: merge.merged,
                similarity: merge.similarity,
                created_at: merge.created_at,
            })
            .collect();
        sort_by(&mut merges, |a, b| locale_compare(&b.created_at, &a.created_at).then_with(|| str16::compare(&a.id, &b.id)));
        merges
    }
    /// `DELETE knowledge_routes::concept_merge(id)`: undo a merge the scope can see and never make it again. False when there is no such merge in effect for the
    /// scope.
    pub async fn undo(&self, id: &str, scope: &KnowledgeScope) -> Result<bool> {
        let (id, scope) = (id.to_owned(), scope.clone());
        let undone = self.serialize(move |this| async move {
            if !this.graph.visible_concept_merges(&scope).iter().any(|merge| merge.id == id) {
                return Ok(false);
            }
            let mut file = KnowledgeConceptMergesFile::clone(&this.file());
            let Some(at) = file.merges.iter().position(|merge| merge.id == id) else { return Ok(false) };
            let record = file.merges.remove(at);
            let mut concepts = record.merged;
            concepts.retain(|concept| *concept != record.into);
            concepts.insert(0, record.into);
            let by_id = this.concepts_by_id();
            let names = concepts.iter().map(|concept| by_id.get(concept).map(|concept| concept.name().to_owned()).unwrap_or_default()).collect();
            file.rejected.push(KnowledgeConceptMergeRejection {
                id: record.id,
                r#type: record.r#type,
                concepts,
                names: Some(names),
                rejected_at: iso((this.now)()),
                extra: Map::new(),
            });
            this.write(file).await?;
            // The route announces it (`knowledge.changed {graph: true}`), so the listeners are not told.
            this.apply_overlay(false);
            Ok(true)
        });
        undone.await
    }
    /// The cosine of two concepts' vectors from a calibrated model; `None` until those are complete, or when either has none.
    pub fn similarity(&self, a: &str, b: &str) -> Option<f64> {
        let (set, _) = self.calibrated()?;
        let (x, y) = (set.vectors.get(a)?, set.vectors.get(b)?);
        (x.len() == y.len()).then(|| dot(x, y))
    }
    /// Same-type concepts of the current graph close to `concept_id` (≥ `similar`, not merged with it), best first, by its own vector; none until vectors from
    /// a calibrated model are complete.
    pub fn similar(&self, concept_id: &str) -> Vec<SimilarConceptHit> {
        let Some((set, thresholds)) = self.calibrated() else { return Vec::new() };
        let Some(vector) = set.vectors.get(concept_id) else { return Vec::new() };
        let Some(r#type) = self.graph.concept_type(concept_id) else { return Vec::new() };
        let mut best: IndexMap<String, f64> = IndexMap::new();
        for other in self.ids_of_type(&r#type).iter() {
            let Some(other_vector) = set.vectors.get(other).filter(|_| other != concept_id) else { continue };
            let similarity = dot(vector, other_vector);
            if similarity < thresholds.similar {
                continue;
            }
            let canonical = self.graph.canonical_concept_id(other);
            if canonical == concept_id {
                continue;
            }
            if similarity > best.get(&canonical).copied().unwrap_or(f64::NEG_INFINITY) {
                best.insert(canonical, similarity);
            }
        }
        let mut hits: Vec<SimilarConceptHit> =
            best.into_iter().map(|(id, similarity)| SimilarConceptHit { id, similarity: round_similarity(similarity) }).collect();
        sort_by(&mut hits, |a, b| descending(a.similarity, b.similarity).then_with(|| str16::compare(&a.id, &b.id)));
        hits.truncate(50);
        hits
    }
    /// The concepts of the current graph that back `concept_id` ([`concept_backs`]; for a compound claim nothing backs whole, those that back its main steps:
    /// [`compound_backing`]), as the ids the graph goes by (merged ones under the concept they were merged into), never itself; none until vectors from a
    /// calibrated model are complete. Remembered per vectors, load and merges.
    pub fn backing(&self, concept_id: &str) -> Rc<[String]> {
        let Some((set, thresholds)) = self.calibrated() else { return Rc::default() };
        let revision = (self.graph.load_revision(), self.graph.revision());
        let known = self.backed.borrow().as_ref().filter(|backed| Rc::ptr_eq(&backed.set, &set) && backed.revision == revision).map(|b| b.map.get(concept_id).cloned());
        match known {
            Some(Some(known)) => return known,
            Some(None) => {}
            None => *self.backed.borrow_mut() = Some(Backed { set: set.clone(), revision, map: HashMap::new() }),
        }
        let own = self.graph.canonical_concept_id(concept_id);
        let mut found = IndexSet::new();
        if let Some(r#type) = self.graph.concept_type(&own) {
            self.find_backing(&own, &r#type, &set, &thresholds, &mut found);
        }
        let mut found: Vec<String> = found.into_iter().collect();
        sort(&mut found);
        let found: Rc<[String]> = found.into();
        if let Some(backed) = self.backed.borrow_mut().as_mut() {
            backed.map.insert(concept_id.to_owned(), found.clone());
        }
        found
    }

    /// What [`Self::backing`] answers for a concept of the graph, into `found`.
    fn find_backing(&self, own: &str, r#type: &str, set: &ConceptVectorSet, thresholds: &ConceptMergeThresholds, found: &mut IndexSet<String>) {
        let bar = thresholds.contained.unwrap_or(thresholds.similar).min(thresholds.similar);
        let by_id = self.concepts_by_id();
        for source in self.names_of(own) {
            let Some(vector) = set.vectors.get(source.id()) else { continue };
            for other in self.ids_of_type(r#type).iter() {
                let canonical = self.graph.canonical_concept_id(other);
                if canonical == own || found.contains(&canonical) {
                    continue;
                }
                let Some(other_vector) = set.vectors.get(other) else { continue };
                let similarity = dot(vector, other_vector);
                if similarity < bar {
                    continue;
                }
                if by_id.get(other).is_some_and(|concept| concept_backs(&*source, &**concept, similarity, thresholds, &self.common_words())) {
                    found.insert(canonical);
                }
            }
        }
        // A compound claim nothing backs whole may have its main steps said elsewhere.
        let (Some(this), Some(vector)) = (by_id.get(own), set.vectors.get(own)) else { return };
        if !found.is_empty() || !COMPOUND_PART_TYPES.contains(&r#type) || compound_parts(this.name()).len() < 2 {
            return;
        }
        let mut others = Vec::new();
        for part_type in COMPOUND_PART_TYPES {
            for other in self.ids_of_type(part_type).iter() {
                let canonical = self.graph.canonical_concept_id(other);
                let (Some(other_vector), Some(concept)) = (set.vectors.get(other), by_id.get(other)) else { continue };
                if canonical == own {
                    continue;
                }
                let similarity = dot(vector, other_vector);
                if similarity >= bar {
                    others.push(CompoundBackingCandidate {
                        id: canonical,
                        r#type: concept.concept_type().to_owned(),
                        name: concept.name().to_owned(),
                        entry_ids: concept.entry_ids.clone(),
                        similarity,
                    });
                }
            }
        }
        found.extend(compound_backing(this.name(), &this.entry_ids, &others, bar, &self.common_words()));
    }

    fn file(&self) -> Rc<KnowledgeConceptMergesFile> {
        self.file.borrow().clone()
    }

    fn chain(&self) -> Promise<()> {
        self.chain.borrow().clone()
    }

    /// The complete vectors, when they come from a model with bars.
    fn calibrated(&self) -> Option<(Rc<ConceptVectorSet>, ConceptMergeThresholds)> {
        let set = self.vectors.current()?;
        let thresholds = (self.thresholds_of)(&set.model_id)?;
        Some((set, thresholds))
    }

    /// `memo`'s value for the current load, made from myKG's concepts when it is another load's.
    fn per_load<T>(&self, memo: &PerLoad<T>, make: impl FnOnce(&[Rc<GraphConcept>]) -> T) -> Rc<T> {
        let revision = self.graph.load_revision();
        let known = memo.borrow().as_ref().filter(|(at, _)| *at == revision).map(|(_, value)| value.clone());
        known.unwrap_or_else(|| {
            let value = Rc::new(make(&self.graph.base_concepts()));
            *memo.borrow_mut() = Some((revision, value.clone()));
            value
        })
    }

    /// The words common to many of the current load's concept names ([`common_name_words`]).
    fn common_words(&self) -> Rc<IndexSet<String>> {
        self.per_load(&self.common, |concepts| common_name_words(concepts.iter().map(|concept| concept.name())))
    }

    /// myKG's concepts by id (the current load).
    fn concepts_by_id(&self) -> Rc<HashMap<String, Rc<GraphConcept>>> {
        self.per_load(&self.by_id, |concepts| concepts.iter().map(|concept| (concept.id().to_owned(), concept.clone())).collect())
    }

    /// The concept and every concept merged into it (each name a claim may be worded as).
    fn names_of(&self, canonical: &str) -> Vec<Rc<GraphConcept>> {
        let by_id = self.concepts_by_id();
        let mut out: Vec<Rc<GraphConcept>> = by_id.get(canonical).cloned().into_iter().collect();
        for merge in self.graph.concept_merges().iter() {
            if self.graph.canonical_concept_id(&merge.into.id) != canonical {
                continue;
            }
            out.extend(merge.merged.iter().filter_map(|source| by_id.get(&source.id)).filter(|concept| concept.id() != canonical).cloned());
        }
        out
    }

    fn ids_of_type(&self, r#type: &str) -> Rc<[String]> {
        let by_type = self.per_load(&self.by_type, |concepts| {
            let mut map: HashMap<String, Vec<String>> = HashMap::new();
            for concept in concepts {
                map.entry(concept.concept_type().to_owned()).or_default().push(concept.id().to_owned());
            }
            map.into_iter().map(|(r#type, ids)| (r#type, ids.into())).collect()
        });
        by_type.get(r#type).cloned().unwrap_or_default()
    }

    fn graph_loaded(&self) {
        if self.stopped.get() {
            return;
        }
        let concepts = self.graph.base_concepts();
        let texts = concepts.iter().map(|concept| ConceptText {
            id: concept.id().to_owned(),
            r#type: concept.concept_type().to_owned(),
            name: concept.name().to_owned(),
            aliases: concept.aliases.clone(),
            description: concept.description.clone(),
        });
        self.vectors.update(texts.collect());
    }

    /// After a complete vector computation: plan, and apply what changed.
    fn plan(&self) -> Promise<()> {
        let planned = self.serialize(|this| async move { this.plan_now().await });
        let logger = self.logger.clone();
        rt::spawn(async move {
            if let Err(error) = planned.await {
                logger.warn(&format!("knowledge: planning concept merges failed ({})", error.message()));
            }
        })
    }

    async fn plan_now(&self) -> Result<()> {
        if self.stopped.get() || self.read_only.get() {
            return Ok(());
        }
        let Some((set, thresholds)) = self.calibrated() else { return Ok(()) };
        let base = self.graph.base_concepts();
        let concepts = base.iter().map(|concept| PlanConcept {
            id: concept.id().to_owned(),
            r#type: concept.concept_type().to_owned(),
            name: concept.name().to_owned(),
            entry_count: concept.entry_ids.len(),
            handle: concept.attributes.get("handle").filter(|_| concept.concept_type() == "Person").map(|handle| handle.value.clone()),
        });
        let file = self.file();
        let checked = file.checks.iter().filter(|check| check.same).map(|check| CheckedConceptPair {
            a: check.a.clone(),
            b: check.b.clone(),
            similarity: check.similarity,
            keep: check.keep.clone(),
            r#type: Some(check.r#type.clone()),
            name_a: Some(check.name_a.clone()),
            name_b: Some(check.name_b.clone()),
        });
        let ConceptMergePlan { merges, changed } = plan_concept_merges(ConceptMergePlanInput {
            concepts: concepts.collect(),
            vectors: set.vectors.clone(),
            thresholds,
            existing: file.merges.clone(),
            rejected: file.rejected.clone(),
            checked: checked.collect(),
            now: iso((self.now)()),
            pause: self.pause.clone(),
        })
        .await;
        if changed && !self.stopped.get() {
            let file = KnowledgeConceptMergesFile::clone(&self.file());
            self.write(KnowledgeConceptMergesFile { merges, ..file }).await?;
            self.apply_overlay(true);
        }
        if !self.stopped.get() {
            self.planned_listeners.emit(&());
        }
        Ok(())
    }

    /// Re-apply the file's merges; tell the listeners (when `notify`) if the merges in effect changed.
    fn apply_overlay(&self, notify: bool) {
        let before = self.graph.concept_merges();
        self.graph.set_concept_merges(overlay_of(&self.file()));
        if notify && self.graph.concept_merges() != before {
            self.listeners.emit(&());
        }
    }

    async fn read(&self) {
        let text = match fs::read_file_to_string(&self.path).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.read_only.set(true);
                    self.logger.warn(&format!("knowledge: concept-merges.json could not be read, so nothing is written to it ({})", error.message()));
                }
                return;
            }
        };
        let raw = json::parse(&text);
        let error = match raw.as_ref().map_err(Clone::clone).and_then(parse_knowledge_concept_merges_file) {
            Ok(file) => {
                *self.file.borrow_mut() = Rc::new(file);
                return;
            }
            Err(error) => error,
        };
        let version = raw.ok().as_ref().and_then(|raw| raw.get("version")).and_then(Value::as_f64);
        if let Some(version) = version.filter(|version| num::is_integer(*version) && *version > 1.0) {
            // A newer build's file: not this build's to rewrite. No merges apply here.
            self.read_only.set(true);
            self.logger.warn(&format!(
                "knowledge: concept-merges.json was written by a newer version of Orquester (version {}); concept merges can't be changed until Orquester is updated.",
                num::to_string(version)
            ));
            return;
        }
        let aside = format!("{}.corrupt-{}", self.path, (self.now)());
        self.logger.error(&format!("knowledge: concept-merges.json is unreadable ({}); moved to {aside}", error.message()));
        let _ = fs::rename(&self.path, &aside).await;
    }

    async fn write(&self, file: KnowledgeConceptMergesFile) -> Result<()> {
        write_file_atomic(&self.path, serialize_knowledge_concept_merges_file(&file)).await?;
        *self.file.borrow_mut() = Rc::new(file);
        Ok(())
    }

    /// Runs `task` once every change before it is done, and never inside the caller. It runs to its end even when the caller stops waiting.
    fn serialize<T: Clone + 'static, F: Future<Output = Result<T>> + 'static>(&self, task: impl FnOnce(Rc<Self>) -> F + 'static) -> Promise<Result<T>> {
        let Some(this) = self.this.upgrade() else { return Promise::resolved(Err(rt::Error::new("the concept merges are gone"))) };
        let before = self.chain();
        let run = rt::spawn(async move {
            before.await;
            after_microtasks(1).await;
            task(this).await
        });
        let settled = run.clone();
        *self.chain.borrow_mut() = rt::spawn(async move {
            let _ = settled.await;
        });
        run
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

#[cfg(test)]
#[path = "concept_merges_model_test.rs"]
mod concept_merges_model_test;
