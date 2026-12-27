//! Port of apps/daemon/src/knowledge/search/same-question.ts
//!
//! Concepts that answer the same question ("How long to warm up?": "Warm up the account for 48 hours", "3-5 days of warming up"; "SIM or no SIM?":
//! "Remove the SIM card and stay on VPN 24/7", "No SIM in the phone"), and what a claim's topic is. Read by an entry's novelty and insights'
//! single-source claims (a claim another visible entry answers too is neither new nor single-source) and by pair checks' numbers tier (two answers
//! with different figures are worth checking).
//!
//! The rule is injected: `KnowledgeGraph::set_same_question` takes any [`SameQuestion`] (concept families, when there are some:
//! [`same_question_with_families`]); without one the graph answers with [`same_question_by_vectors`], this module's fallback: same type, concept
//! vectors at [`SAME_QUESTION_MIN_SIMILARITY`] and a telling name word in common ([`question_words`]). Callers only ever ask about two concepts of
//! one type. The ids asked about are the graph's own (`canonical_concept_id`: a merged concept under the one kept).
use super::concept_merges::{compound_parts, concept_name_tokens};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::KnowledgeConceptRef;
use orq_knowledge_transfer_1::knowledge::search::text::tokenize;
use rt::{re, str16};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::LazyLock;

/// What the rule reads of a concept: the graph's id (merged concepts under the one kept), its type and name.
pub type SameQuestionConcept = KnowledgeConceptRef;

/// Whether two concepts answer the same question (symmetric; any concept answers its own).
pub type SameQuestion = Rc<dyn Fn(&SameQuestionConcept, &SameQuestionConcept) -> bool>;

/// Concept vectors at least this close, with a telling name word in common ([`question_words`]), answer the same question
/// (multilingual-e5-small; live graph of 2026-10-28, 1,861 claim concepts on 126 entries, same-type pairs on different entries sharing such a word).
/// At ≥ 0.93, 310 pairs; of 30 drawn at random 24 name one subject ("Warm up the account for 48 hours before posting" ~ "3-5 days of warming up"
/// 0.933), the rest one word and no more. In 0.92–0.93, 242 pairs, about 2 in 3; below 0.92 most share a word and nothing else. The same bar as
/// concept merges' `similar`. Synonyms below it ("Use an erased iPhone" ~ "Factory reset the iPhone" 0.893) need concept families.
pub const SAME_QUESTION_MIN_SIMILARITY: f64 = 0.93;

/// Words that say what is done, not to what ("Remove the SIM card" and "No SIM in the phone" answer one question): left out of
/// [`question_words`], like glue words, units and numbers.
static ACTION_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    concat!(
        "use using used add set make get create keep check run build start stop turn take put give try remove enable disable install buy pick choose ",
        "do does go stay avoid need instead what own always never via into per each every first only after before up out off all any treat show let ",
        "both either also just even more less"
    )
    .split(' ')
    .collect()
});
/// Words that only say what a number counts ("3-5 days", "15-30 min", "a number"): "Post daily" answers no warm-up question, "One new device for each
/// US number" none about which number to use.
static UNIT_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    concat!(
        "second sec minute min hour hr day daily week weekly month monthly year time max maximum minimum least most number amount count total one two ",
        "three four five six seven eight nine ten twice once"
    )
    .split(' ')
    .collect()
});

/// A name word folded so its forms meet: "warming" / "warm", "erased" / "erase", "based" / "base". ASCII, as name tokens are.
fn fold_word(word: &str) -> &str {
    let mut out = word;
    if out.len() > 5 && out.ends_with("ing") {
        out = &out[..out.len() - 3];
    } else if out.len() > 4 && out.ends_with("ed") {
        out = &out[..out.len() - 2];
    }
    if out.len() > 3 && out.ends_with('e') {
        out = &out[..out.len() - 1];
    }
    out
}

/// The words of a concept name that say which question it answers: `concept_name_tokens`' (lower case, no accents or glue words, plurals folded),
/// forms folded, without numbers, words under three letters, action words, unit words, or words common to many concept names (`common`: concept
/// merges' `common_name_words`, "tiktok", "account", "email" on the live graph; an empty set for none).
pub fn question_words(name: &str, common: &IndexSet<String>) -> IndexSet<String> {
    let mut out = IndexSet::new();
    for token in concept_name_tokens(name) {
        if token.len() < 3
            || token.bytes().any(|byte| byte.is_ascii_digit())
            || common.contains(&token)
            || ACTION_WORDS.contains(token.as_str())
            || UNIT_WORDS.contains(token.as_str())
        {
            continue;
        }
        let folded = fold_word(&token);
        // "posting" is as common as "post".
        let base = token.strip_suffix("ing").or_else(|| token.strip_suffix("ed")).unwrap_or(&token);
        if !common.contains(folded) && !common.contains(base) {
            out.insert(folded.to_owned());
        }
    }
    out
}

/// Whether two names share a [`question_words`] word.
pub fn share_question_word(a: &str, b: &str, common: &IndexSet<String>) -> bool {
    let words = question_words(a, common);
    question_words(b, common).iter().any(|word| words.contains(word))
}

/// The fallback rule: two concepts of one type whose vectors (`similarity`: their cosine from a calibrated model, `None` when either has none) are at
/// least [`SAME_QUESTION_MIN_SIMILARITY`] close, and whose names share a telling word ([`question_words`], `common` left out). A concept answers its
/// own question.
pub fn same_question_by_vectors(
    a: &SameQuestionConcept,
    b: &SameQuestionConcept,
    similarity: &dyn Fn(&str, &str) -> Option<f64>,
    common: &IndexSet<String>,
) -> bool {
    if a.id == b.id {
        return true;
    }
    if a.r#type.to_lowercase() != b.r#type.to_lowercase() {
        return false;
    }
    similarity(&a.id, &b.id).is_some_and(|cosine| cosine >= SAME_QUESTION_MIN_SIMILARITY) && share_question_word(&a.name, &b.name, common)
}

/// The rule with concept families: two concepts of one family answer the same question, two of different families do not; a concept in no family is
/// left to `fallback`. `family_of` answers the member ids of the family a concept (by its graph id) belongs to, the concept among them, or `None` (or
/// an empty list) when it is in no family.
pub fn same_question_with_families(family_of: Rc<dyn Fn(&str) -> Option<Rc<[String]>>>, fallback: SameQuestion) -> SameQuestion {
    Rc::new(move |a, b| {
        if a.id == b.id {
            return true;
        }
        let (x, y) = (family_of(&a.id), family_of(&b.id));
        match (x.filter(|x| !x.is_empty()), y.filter(|y| !y.is_empty())) {
            (Some(x), Some(_)) => x.contains(&b.id),
            _ => fallback(a, b),
        }
    })
}

/// A compound claim's main step: what it names before a colon, whole ("UGC and slideshows system: research, make a lot, kill losers" → "UGC and
/// slideshows system"), else its first part (`compound_parts`) without a trailing qualifier ("Create a new iCloud account with fresh Gmail and Apple
/// ID" → "Create a new iCloud account"; "Remove the SIM card and stay on VPN 24/7" → "Remove the SIM card"); `None` for a claim of one part, or one
/// whose "and" joins names, not steps (a part of one word: "Show up on both ChatGPT and Gemini").
pub fn compound_main_step(name: &str) -> Option<String> {
    let parts = compound_parts(name);
    if parts.len() < 2 {
        return None;
    }
    // The first colon outside parentheses (masked byte for byte).
    let masked = re!(r"\([^)]*\)", "g").replace_with(name, |inside| "\0".repeat(inside.text().len()));
    if let Some(colon) = masked.find(':').filter(|colon| *colon > 0) {
        return Some(str16::trim(&name[..colon]).to_owned());
    }
    if parts.iter().any(|part| concept_name_tokens(part).len() < 2) {
        return None;
    }
    // A qualifier after a compound's first step ("… with fresh Gmail"): a detail of the step, not the step.
    let first = parts.into_iter().next()?;
    let step = re!(r"\s+(?:with|using|via|through)\s+.*$", "i").replace(&first, "");
    let step = str16::trim(&step);
    Some(if step.is_empty() { first } else { step.to_owned() })
}

/// A name's words as [`names_topic`] compares them: [`tokenize`]'s, "-ing" folded ("Starting" / "Start").
fn topic_words(text: &str) -> IndexSet<String> {
    let folded = tokenize(text).into_iter().map(|token| match token.strip_suffix("ing") {
        Some(base) if str16::len(&token) > 5 => base.to_owned(),
        _ => token,
    });
    folded.collect()
}

/// The share of a concept name's words a topic must hold for the concept to name that topic: half ("Making a US-based TikTok account" on "How to create
/// a US TikTok account and target only the US": tiktok, account of making, based, tiktok, account).
const TOPIC_SHARE: f64 = 0.5;

/// Whether a concept names a topic (an entry's title, a cluster's label, the name of a concept most of a cluster's entries link to) rather than a claim
/// made under it: two or more of its words, at least half of them, are the topic's ("Start an app from zero with $300 using used iPhones and TikTok
/// accounts" on "Starting an app from zero with $300: 3 used iPhones × 5 TikTok accounts…"; "Making a US-based TikTok account" in the cluster "US
/// TikTok account targeting").
pub fn names_topic(concept_name: &str, topic: &str) -> bool {
    let words = topic_words(concept_name);
    let held = topic_words(topic);
    let count = words.iter().filter(|word| held.contains(*word)).count();
    count >= 2 && count as f64 >= TOPIC_SHARE * words.len() as f64
}

/// Concepts of the other visible entries, by lower-cased type: what [`answered_elsewhere_test`] compares a concept with.
pub type OtherConcepts = IndexMap<String, Vec<SameQuestionConcept>>;

/// Claim types whose names may hold a compound's main step ([`answered_elsewhere_test`]).
const MAIN_STEP_TYPES: &[&str] = &["tactic", "rule", "guideline", "result", "metric"];

/// The test [`answered_elsewhere_test`] makes: the concept, and whether another one is on an entry other than the claim's (`None`: all are).
pub type AnsweredElsewhereTest = Box<dyn Fn(&SameQuestionConcept, Option<&dyn Fn(&SameQuestionConcept) -> bool>) -> bool>;

/// Whether another visible entry answers the question a claim answers, against `others` (the visible concepts by type): one of its concepts of the
/// same type answers the same question (`same_question`; `None`: nothing can, so none is asked), or, for a compound claim, one of its claims names the
/// compound's main step ([`compound_main_step`]: every one of the step's [`question_words`], one at least, "Remove the SIM card" in "No SIM in the
/// phone"). A compound whose other parts only add details ("… with fresh Gmail") is single-source only when its main step is. Names' words are read
/// once per test made.
pub fn answered_elsewhere_test(others: OtherConcepts, same_question: Option<SameQuestion>, common: Rc<IndexSet<String>>) -> AnsweredElsewhereTest {
    let words: RefCell<HashMap<String, Rc<IndexSet<String>>>> = RefCell::default();
    Box::new(move |concept, elsewhere| {
        let elsewhere = |other: &SameQuestionConcept| elsewhere.is_none_or(|elsewhere| elsewhere(other));
        if let Some(same_question) = &same_question {
            for other in others.get(&concept.r#type.to_lowercase()).into_iter().flatten() {
                if other.id != concept.id && elsewhere(other) && same_question(concept, other) {
                    return true;
                }
            }
        }
        let step_words = compound_main_step(&concept.name).map(|step| question_words(&step, &common)).unwrap_or_default();
        if step_words.is_empty() {
            return false;
        }
        for r#type in MAIN_STEP_TYPES {
            for other in others.get(*r#type).into_iter().flatten() {
                if other.id == concept.id || !elsewhere(other) {
                    continue;
                }
                let theirs = words.borrow_mut().entry(other.id.clone()).or_insert_with(|| Rc::new(question_words(&other.name, &common))).clone();
                if step_words.iter().all(|word| theirs.contains(word)) {
                    return true;
                }
            }
        }
        false
    })
}

/// The concepts linked to `entry_ids` (each once, `skip` aside), by lower-cased type ([`OtherConcepts`]).
pub fn concepts_by_type(
    entry_ids: impl IntoIterator<Item = impl AsRef<str>>,
    concepts_of: impl Fn(&str) -> Vec<SameQuestionConcept>,
    skip: Option<&str>,
) -> OtherConcepts {
    let mut out = OtherConcepts::new();
    let mut seen = HashSet::new();
    for entry_id in entry_ids {
        let entry_id = entry_id.as_ref();
        if Some(entry_id) == skip {
            continue;
        }
        for concept in concepts_of(entry_id) {
            if seen.insert(concept.id.clone()) {
                out.entry(concept.r#type.to_lowercase()).or_default().push(concept);
            }
        }
    }
    out
}
