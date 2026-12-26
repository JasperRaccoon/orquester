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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::KnowledgeConceptRef;
use std::rc::Rc;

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

/// The words of a concept name that say which question it answers: `concept_name_tokens`' (lower case, no accents or glue words, plurals folded),
/// forms folded, without numbers, words under three letters, action words, unit words, or words common to many concept names (`common`: concept
/// merges' `common_name_words`, "tiktok", "account", "email" on the live graph; an empty set for none).
pub fn question_words(name: &str, common: &IndexSet<String>) -> IndexSet<String> {
    todo!()
}

/// Whether two names share a [`question_words`] word.
pub fn share_question_word(a: &str, b: &str, common: &IndexSet<String>) -> bool {
    todo!()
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
    todo!()
}

/// The rule with concept families: two concepts of one family answer the same question, two of different families do not; a concept in no family is
/// left to `fallback`. `family_of` answers the member ids of the family a concept (by its graph id) belongs to, the concept among them, or `None` (or
/// an empty list) when it is in no family.
pub fn same_question_with_families(family_of: Rc<dyn Fn(&str) -> Option<Rc<[String]>>>, fallback: SameQuestion) -> SameQuestion {
    todo!()
}

/// A compound claim's main step: what it names before a colon, whole ("UGC and slideshows system: research, make a lot, kill losers" → "UGC and
/// slideshows system"), else its first part (`compound_parts`) without a trailing qualifier ("Create a new iCloud account with fresh Gmail and Apple
/// ID" → "Create a new iCloud account"; "Remove the SIM card and stay on VPN 24/7" → "Remove the SIM card"); `None` for a claim of one part, or one
/// whose "and" joins names, not steps (a part of one word: "Show up on both ChatGPT and Gemini").
pub fn compound_main_step(name: &str) -> Option<String> {
    todo!()
}

/// Whether a concept names a topic (an entry's title, a cluster's label, the name of a concept most of a cluster's entries link to) rather than a claim
/// made under it: two or more of its words, at least half of them, are the topic's ("Start an app from zero with $300 using used iPhones and TikTok
/// accounts" on "Starting an app from zero with $300: 3 used iPhones × 5 TikTok accounts…"; "Making a US-based TikTok account" in the cluster "US
/// TikTok account targeting").
pub fn names_topic(concept_name: &str, topic: &str) -> bool {
    todo!()
}

/// Concepts of the other visible entries, by lower-cased type: what [`answered_elsewhere_test`] compares a concept with.
pub type OtherConcepts = IndexMap<String, Vec<SameQuestionConcept>>;

/// The test [`answered_elsewhere_test`] makes: the concept, and whether another one is on an entry other than the claim's (`None`: all are).
pub type AnsweredElsewhereTest = Box<dyn Fn(&SameQuestionConcept, Option<&dyn Fn(&SameQuestionConcept) -> bool>) -> bool>;

/// Whether another visible entry answers the question a claim answers, against `others` (the visible concepts by type): one of its concepts of the
/// same type answers the same question (`same_question`; `None`: nothing can, so none is asked), or, for a compound claim, one of its claims names the
/// compound's main step ([`compound_main_step`]: every one of the step's [`question_words`], one at least, "Remove the SIM card" in "No SIM in the
/// phone"). A compound whose other parts only add details ("… with fresh Gmail") is single-source only when its main step is. Names' words are read
/// once per test made.
pub fn answered_elsewhere_test(others: OtherConcepts, same_question: Option<SameQuestion>, common: Rc<IndexSet<String>>) -> AnsweredElsewhereTest {
    todo!()
}

/// The concepts linked to `entry_ids` (each once, `skip` aside), by lower-cased type ([`OtherConcepts`]).
pub fn concepts_by_type(
    entry_ids: impl IntoIterator<Item = impl AsRef<str>>,
    concepts_of: impl Fn(&str) -> Vec<SameQuestionConcept>,
    skip: Option<&str>,
) -> OtherConcepts {
    todo!()
}
