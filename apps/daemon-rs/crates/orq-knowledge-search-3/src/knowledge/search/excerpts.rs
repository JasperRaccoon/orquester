//! Port of apps/daemon/src/knowledge/search/excerpts.ts
//!
//! Excerpts of long entry bodies for the LLM checks: instead of a body's opening, the passages that bear on what the check compares it with.
//! Deterministic: the same body and query give the same excerpt. Offsets, lengths and budgets are UTF-16 units.
//!
//! A body is split into passages ([`split_passages`]): its lines (paragraphs, numbered steps, bullets), a line longer than [`PASSAGE_MAX_CHARS`] cut
//! at sentence ends, and a passage shorter than [`PASSAGE_MIN_CHARS`] (a heading, a short step) joined with the next one.
//!
//! [`relevant_excerpt`] keeps a body that fits its budget whole. A longer one is shown as its opening (about [`EXCERPT_OPENING_CHARS`]) and, within
//! the budget, passages taken greedily and shown in document order with "[…]" where text is left out: first, for each focus concept (a concept the
//! pair was found through), the best passage naming it; then the passage with the best marginal score while one fits and scores above 0. A passage
//! scores the other side's words it has (BM25 over the body's own passages, idf squared: a word the body repeats everywhere says little, a rare one
//! shared with the other side is where they meet), a concept name's words weighing more, plus a bonus per concept it names; a word or concept already
//! shown (the opening included) counts [`DECAY`] as much again per passage that showed it, so the excerpts cover more points.
use indexmap::IndexSet;
use orq_knowledge_transfer_1::knowledge::search::text::TextSpan;

/// A passage shorter than this joins the next one (headings, short steps).
pub const PASSAGE_MIN_CHARS: usize = 200;
/// A line longer than this is cut at sentence ends (a sentence longer still, at a space).
pub const PASSAGE_MAX_CHARS: usize = 700;
/// An excerpt always starts with the body's first passages up to about this many characters.
pub const EXCERPT_OPENING_CHARS: usize = 300;
/// What separates two excerpts (and ends an excerpt that stops before the body does).
pub const EXCERPT_GAP: &str = "[…]";
/// A passage names a concept when it has at least this share of the name's words (and two of them, or the only one).
pub const CONCEPT_MENTION_SHARE: f64 = 0.6;
/// A named concept's score, per unit of its weight (about one distinctive word's).
const MENTION_BONUS: f64 = 2.0;
/// What a word or concept counts for again, per passage already showing it.
pub const DECAY: f64 = 0.5;
const K1: f64 = 1.2;
const B: f64 = 0.75;

/// The passages of a body, as offsets into it, in order (see the module header).
pub fn split_passages(body: &str) -> Vec<TextSpan> {
    todo!()
}

/// One of [`ExcerptQuery::concepts`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExcerptConcept {
    pub name: String,
    pub weight: f64,
}

/// What an excerpt is chosen for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExcerptQuery {
    /// The other side's text (title and body): words of it in a passage count.
    pub text: String,
    /// Concept names whose words count `weight` more, and a passage naming one scores a bonus.
    pub concepts: Vec<ExcerptConcept>,
    /// Concept names whose passages are taken first (the concepts a pair was found through).
    pub focus: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Excerpt {
    /// The body (trimmed) when it fits the budget, else its excerpts joined by [`EXCERPT_GAP`].
    pub text: String,
    /// Whether text was left out.
    pub excerpted: bool,
    /// The trimmed body's length.
    pub chars: usize,
}

/// Whether a passage's tokens name a concept (see [`CONCEPT_MENTION_SHARE`]).
pub fn names_concept(passage: &IndexSet<String>, tokens: &[String]) -> bool {
    todo!()
}

/// A body for a check, within `budget` characters (separators aside): whole when it fits, else its opening and its passages most relevant to `query`
/// (see the module header).
pub fn relevant_excerpt(body: &str, query: &ExcerptQuery, budget: usize) -> Excerpt {
    todo!()
}
