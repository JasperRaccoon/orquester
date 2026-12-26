//! Port of apps/daemon/src/knowledge/search/contradictions.ts
//!
//! Entries that disagree (phase 2 spec docs/superpowers/specs/2026-10-27-knowledge-phase2-cross-graph-design.md, "Contradictions"), read by
//! similar entries, the similarity graph and insights:
//!
//! - `graph`: a concept of A `contradicts` a concept of B in the concept graph (either direction, after merges), A ≠ B, both visible, the edge
//!   itself visible; note = the edge's `context`;
//! - `checked`: an LLM pair check said `contradicts` (its note first; of the graph's pairs, those both of whose concepts the note speaks of:
//!   [`note_involves`]). A note from before pair-check input version 4 that calls the sides "A" and "B" names them by author
//!   ([`name_note_sides`]); a sentence that only says what does not conflict is left out ([`strip_non_conflict_sentences`]).
//!
//! A pair check that found the two `consistent` or `unrelated` overrides the graph's guess: the checker read both entries, the graph only their
//! extracted concepts.
//!
//! The graph's guesses are filtered for what makes an entry a side of a disagreement:
//!
//! - An entry linked to both concepts of a `contradicts` edge discusses the disagreement (it quotes both sides) rather than taking one: it is
//!   never a side for that edge.
//! - A survey entry ([`is_survey_entry`]) restates what other entries say, so its concepts are theirs: a disagreement it seems to take part in is
//!   one between its sources, which are listed themselves. It is never a side: not of the graph's guesses, nor of an LLM pair check (pair checks
//!   no longer pick survey entries; a verdict recorded before involving one is left out, whatever it says).
//! - An edge whose context says the conflict is only apparent or resolved ([`is_resolved_note`]) is not a disagreement: it adds no pair (the edge
//!   itself stays in the concept graph). Dropped rather than kept as "resolved": every reader of these pairs means entries that disagree now.
//! - A context that says nothing ([`is_filler_note`]) is no note: the pair stays, its note is `None`.
use super::graph::{GraphEdge, KnowledgeConceptRefDetail};
use super::visibility::KnowledgeScope;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeConceptPair, KnowledgeContradictionSource, KnowledgeEntryMeta};
use orq_knowledge_linking_1::knowledge::ports::KnowledgePairChecksPort;
use std::rc::Rc;

/// The concept-graph relation that says one concept contradicts another.
pub const CONTRADICTS_RELATION: &str = "contradicts";
/// Concept pairs kept per contradiction (the first ones found, in graph order).
pub const CONTRADICTION_PAIRS_MAX: usize = 3;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeContradictionFound {
    /// Sorted: `a` < `b`.
    pub a: String,
    pub b: String,
    pub source: KnowledgeContradictionSource,
    pub pairs: Vec<KnowledgeConceptPair>,
    pub note: Option<String>,
}

/// What contradictions read of `KnowledgeGraph` (its methods of the same names).
pub trait ContradictionGraph {
    fn visible_edges_of_type(&self, r#type: &str, scope: &KnowledgeScope, around: Option<&IndexSet<String>>) -> Vec<GraphEdge>;
    fn visible_entries_of(&self, concept_id: &str, scope: &KnowledgeScope) -> Vec<String>;
    fn concept_ref(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptRefDetail>;
    fn concept_ids_of_entry(&self, entry_id: &str) -> Rc<[String]>;
}

#[derive(Clone, Copy)]
pub struct FindContradictionsOptions<'a> {
    pub graph: &'a dyn ContradictionGraph,
    pub scope: &'a KnowledgeScope,
    pub pair_checks: Option<&'a dyn KnowledgePairChecksPort>,
    /// Entries that may take part (already visible in `scope`; e.g. the drawn nodes).
    pub accept: &'a dyn Fn(&str) -> bool,
    /// Only pairs with this entry (similar entries); `None`: every pair.
    pub entry_id: Option<&'a str>,
    /// An entry's kind and title ([`is_survey_entry`]; no function, or no entry: it may take a side), and its author and handle (what names it in
    /// a checked note from before pair-check input version 4: [`name_note_sides`]; without them a note is shown as it is).
    pub entry_meta: Option<&'a dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
}

/// Whether an entry (by its kind and title) surveys other entries rather than making claims of its own: kind `synthesis`, or a (research) note
/// whose title calls it a map, audit, hub, register, index, cross-links or overview. Its concepts restate its sources', so it is never a side of
/// a disagreement the concept graph guesses, nor the single source of a claim. An entry that is gone (TS's null) is none.
pub fn is_survey_entry(kind: &str, title: &str) -> bool {
    todo!()
}

/// Whether a `contradicts` context says nothing: empty, two words or fewer, only filler words ("n/a", "None.", "TBD - placeholder"), or a filler
/// word set apart as a heading ("Unresolved; notes disagree", "N/A: …"). A note that merely starts with such a word says something ("Unknown
/// proxy provider recommended over a known one").
pub fn is_filler_note(note: &str) -> bool {
    todo!()
}

/// Whether a `contradicts` context says the conflict is only apparent or resolved ("Apparent only; …", "both true", "not a real conflict",
/// "resolved by …", a note opening with the verdict "Compatible only because …"); a phrase never counts when a negation comes within two words
/// before it ("Not resolved: sources disagree", "isn't really resolved").
pub fn is_resolved_note(note: &str) -> bool {
    todo!()
}

/// A `contradicts` note without its sentences that only comment on what does not conflict ("The tool choices differ (ISP proxy versus NordVPN),
/// but that is a difference of choice, not a conflict."): a sentence with such a phrase and no side's claim in it ("X says …" always stays). A
/// note of nothing else is returned as it is. Applied when a pair check is recorded and to every stored note read.
pub fn strip_non_conflict_sentences(note: &str) -> String {
    todo!()
}

/// The two ids in order (as UTF-16 strings), joined by a NUL.
pub fn pair_key_of(x: &str, y: &str) -> String {
    todo!()
}

/// Whether a note names the two sides "A" and "B" (both letters stand as a side).
pub fn note_uses_side_letters(note: &str) -> bool {
    todo!()
}

/// Whether a checker's note speaks of a concept: at least half of the concept name's words (its `tokenize` tokens, numbers aside) are in the
/// note. "Self-host Outline VPN on Hetzner ($5/mo) instead of NordVPN" is in "… recommends a self-hosted VPN on a Hetzner datacenter VPS …"; "US
/// App Store download and warm-up" is not.
pub fn note_involves(note: &str, concept_name: &str) -> bool {
    todo!()
}

/// What names one side of a contradiction in its note: its author or handle, or a short title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContradictionSide<'a> {
    pub title: &'a str,
    pub author: Option<&'a str>,
    pub handle: Option<&'a str>,
}
impl<'a> From<&'a KnowledgeEntryMeta> for ContradictionSide<'a> {
    fn from(meta: &'a KnowledgeEntryMeta) -> Self {
        Self { title: &meta.title, author: meta.author.as_deref(), handle: meta.handle.as_deref() }
    }
}

/// How a note names each side (input version 4 and [`name_note_sides`]): its author, else its handle ("@jasonugc"), else a short title; both by
/// short title when the two names are the same.
pub fn side_names(a: ContradictionSide<'_>, b: ContradictionSide<'_>) -> (String, String) {
    todo!()
}

/// A note from before pair-check input version 4 with its "A" and "B" named ([`side_names`]): "A" is the check's `a` side (the pair's smaller id,
/// as the check was asked), "B" its `b` side ("A says … B says …" → "jason says … Alex Nguyen says …"). Only a note that uses both letters as sides
/// ([`note_uses_side_letters`]) is changed; any other is returned as it is.
pub fn name_note_sides(note: &str, a: ContradictionSide<'_>, b: ContradictionSide<'_>) -> String {
    todo!()
}

/// Contradicting entry pairs by [`pair_key_of`]; every entry and concept named is visible in `scope`.
pub fn find_contradictions(options: FindContradictionsOptions<'_>) -> IndexMap<String, KnowledgeContradictionFound> {
    todo!()
}
