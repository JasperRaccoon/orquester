//! Port of apps/daemon/src/knowledge/search/contradictions.ts
//!
//! Entries that disagree, read by similar entries, the
//! similarity graph and insights:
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
use orq_api_5::api_pkg::{KnowledgeConceptPair, KnowledgeConceptRef, KnowledgeContradictionSource, KnowledgeEntryMeta};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheckVerdict, KnowledgePairChecksPort};
use orq_knowledge_transfer_1::knowledge::search::text::tokenize;
use rt::{Regex, re, str16};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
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
    let kind = str16::trim(kind);
    if kind.to_lowercase() == "synthesis" {
        return true;
    }
    // Kinds of notes whose title can mark them as a survey, and the title words that do.
    re!(r"^(research[ _-]?)?notes?$", "i").test(kind) && re!(r"\b(map|audit|hub|register|index|cross[ -]?links?|overview)\b", "i").test(title)
}

/// Words that say nothing about the disagreement ("n/a", "placeholder", "unresolved").
const FILLER_WORDS: &[&str] = &["n/a", "na", "none", "null", "nil", "placeholder", "unknown", "unresolved", "unclear", "tbd", "todo", "empty", "-", "?"];

fn filler_word(word: &str) -> bool {
    let word = re!(r"^[^\p{L}\p{N}/?-]+|[.,;:!]+$", "gu").replace(&word.to_lowercase(), "");
    FILLER_WORDS.contains(&word.as_str())
}

/// Whether a `contradicts` context says nothing: empty, two words or fewer, only filler words ("n/a", "None.", "TBD - placeholder"), or a filler
/// word set apart as a heading ("Unresolved; notes disagree", "N/A: …"). A note that merely starts with such a word says something ("Unknown
/// proxy provider recommended over a known one").
pub fn is_filler_note(note: &str) -> bool {
    let words: Vec<&str> = re!(r"\s+").split(note).into_iter().filter(|word| !word.is_empty()).collect();
    if words.len() <= 2 {
        return true;
    }
    if words.iter().all(|word| filler_word(word) || re!(r"^[^\p{L}\p{N}]+$", "u").test(word)) {
        return true;
    }
    filler_word(words[0]) && words[0].ends_with([';', ':'])
}

/// Whether a `contradicts` context says the conflict is only apparent or resolved ("Apparent only; …", "both true", "not a real conflict",
/// "resolved by …", a note opening with the verdict "Compatible only because …"); a phrase never counts when a negation comes within two words
/// before it ("Not resolved: sources disagree", "isn't really resolved"), nor does a "resolved" that is only asked for ("needs to be resolved").
pub fn is_resolved_note(note: &str) -> bool {
    // A note that opens with the verdict "compatible" or "consistent" ("Compatible only because …", "Consistent: …").
    if re!(r"^\s*(compatible|consistent)(\s+(only|after all|overall)\b|\s*[:;,.—–-])", "i").test(note) {
        return true;
    }
    // Phrases that say the two do not really disagree. Not bare "consistent" or "compatible": "the claims are not consistent" and "not compatible
    // strategies" are disagreements.
    let resolved = re!(
        r"\b(apparent(ly)? only|only apparent(ly)?|not (a |an )?(real|true|genuine|actual) (conflict|contradiction|disagreement)|no (real|true|genuine|actual) (conflict|contradiction|disagreement)|both (are |can be )?(true|right|valid|correct)|both can work|not either\/or|everyone agrees|resolved)\b",
        "gi"
    );
    for found in resolved.match_all(note) {
        let raw = found.before();
        if re!(r"\bun-?$", "i").test(raw) {
            continue; // "un-resolved"
        }
        let before = re!(r"[^\p{L}\p{N}'’\s]+", "gu").replace(raw, " ");
        // A negation within the two words before a phrase turns it around ("Not resolved", "isn't really resolved").
        let before = str16::trim_end(&before);
        if re!(r"(?:^|\s)(?:not|never|no|cannot|\S+n['’]t)(?:\s+\S+)?\s*$", "i").test(before) {
            continue;
        }
        // Words before "resolved" that ask for it ("to be resolved", "must still be fully resolved"); "seems to be resolved" reports it.
        let still_open = re!(
            r"(?:(?<!(?:^|\s)(?:seems?|seemed|appears?|appeared|found|said|known|believed|thought|considered|out)\s*)(?:^|\s+)to|(?:^|\s)(?:must|should)(?:\s+still)?)\s+be(?:\s+\S+)?\s*$",
            "i"
        );
        if found.text().eq_ignore_ascii_case("resolved") && still_open.test(before) {
            continue;
        }
        return true;
    }
    false
}

/// A sentence that only comments on what does not conflict, no side's claim in it.
fn only_non_conflict(sentence: &str) -> bool {
    // Phrases that comment on what does not conflict ("a difference of choice, not a conflict", "these do not conflict", "both can hold",
    // "is compatible", "they otherwise agree").
    let non_conflict = re!(
        r"\b(differences? (of|in) (choice|method|approach|detail|tools?|providers?)|not an? (real |true |genuine |actual |direct )?(conflict|contradiction|disagreement)|no (real |true |genuine |actual |direct )?(conflict|contradiction|disagreement)|(do|does|did)(n['’]t| not) (conflict|contradict|disagree)|both can (hold|be true|be right|work|apply)|(is|are) compatible|otherwise (agree|align|consistent|compatible)|neither argues against)\b",
        "i"
    );
    // "The rest of their steps are compatible", "the rest … agree".
    let rest_agrees = re!(r"\bthe rest\b.*\b(compatible|consistent|agrees?)\b", "i");
    // Words with which a sentence states what a side claims ("says", "recommends", "warns", "backs").
    let claim_verb = re!(
        r"\b(says?|said|recommends?|recommended|advises?|advised|argues?|argued|claims?|claimed|warns?|warned|tells?|told|reports?|reported|states?|stated|insists?|suggests?|backs?|urges?|calls? for)\b",
        "i"
    );
    (non_conflict.test(sentence) || rest_agrees.test(sentence)) && !claim_verb.test(sentence)
}

/// A `contradicts` note without its sentences that only comment on what does not conflict ("The tool choices differ (ISP proxy versus NordVPN),
/// but that is a difference of choice, not a conflict."): a sentence with such a phrase and no side's claim in it ("X says …" always stays). A
/// note of nothing else is returned as it is. Applied when a pair check is recorded and to every stored note read.
pub fn strip_non_conflict_sentences(note: &str) -> String {
    let text = str16::trim(note);
    // Where a note's sentences break: after ".", "!" or "?" and a space, before a word (never after "e.g.", "i.e.", "vs.").
    let sentence_break = re!(r#"(?<!\b(?:e\.g|i\.e|vs|cf|etc)\.)(?<=[.!?]["”’)]?)\s+(?=["“‘(]?[\p{L}\p{N}])"#, "u");
    let sentences = sentence_break.split(text);
    let kept: Vec<&str> = sentences.iter().filter(|sentence| !only_non_conflict(sentence)).copied().collect();
    if kept.len() == sentences.len() || kept.is_empty() { text.to_owned() } else { kept.join(" ") }
}

/// The two ids in order (as UTF-16 strings), joined by a NUL.
pub fn pair_key_of(x: &str, y: &str) -> String {
    let (a, b) = in_order(x, y);
    format!("{a}\0{b}")
}

fn in_order<'a>(x: &'a str, y: &'a str) -> (&'a str, &'a str) {
    if str16::compare(x, y) == Ordering::Less { (x, y) } else { (y, x) }
}

/// A side letter of a pair-check note before input version 4: a capital "A" or "B" standing alone (not "A/B", "B2B", "A-list"), possibly as
/// "entry A", followed by "'s", ",", ":", a verb-like word ending in s (says, claims, recommends, reports) or "and"/"or"/"is"/"has". An article "A"
/// opening a sentence ("A residential IP …") is not one.
fn side_letter() -> &'static Regex {
    re!(
        r"(?<![\p{L}\p{N}/&+-])(?:[Ee]ntry )?([AB])(?![\p{L}\p{N}/&+-])(?=['’]s\b|,|:| (?:[a-z]+s|and|or|is|was|has|did|does)\b)",
        "gu"
    )
}

/// Whether a note names the two sides "A" and "B" (both letters stand as a side).
pub fn note_uses_side_letters(note: &str) -> bool {
    let letters: IndexSet<&str> = side_letter().match_all(note).map(|found| found.str(1)).collect();
    letters.len() == 2
}

/// A note's word as it is compared with another's: [`tokenize`]'s, without "-ing" and "-ed" ("hosted" → "host").
pub fn involvement_word(token: &str) -> &str {
    let length = str16::len(token);
    let ing = token.strip_suffix("ing").filter(|_| length > 5);
    ing.or_else(|| token.strip_suffix("ed").filter(|_| length > 4)).unwrap_or(token)
}
fn involvement_words(text: &str) -> IndexSet<String> {
    let words = tokenize(text).into_iter().filter(|token| str16::len(token) >= 2 && !token.bytes().all(|byte| byte.is_ascii_digit()));
    words.map(|token| involvement_word(&token).to_owned()).collect()
}

/// Whether a checker's note speaks of a concept: at least half of the concept name's words (its `tokenize` tokens, numbers aside) are in the
/// note. "Self-host Outline VPN on Hetzner ($5/mo) instead of NordVPN" is in "… recommends a self-hosted VPN on a Hetzner datacenter VPS …"; "US
/// App Store download and warm-up" is not.
pub fn note_involves(note: &str, concept_name: &str) -> bool {
    let words = involvement_words(concept_name);
    if words.is_empty() {
        return false;
    }
    let said = involvement_words(note);
    words.iter().filter(|word| said.contains(*word)).count() * 2 >= words.len()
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

/// Words of a title kept in a short title.
const SHORT_TITLE_WORDS: usize = 6;

/// A title's first clause (before ":", " — ", " (" or " | "), at most [`SHORT_TITLE_WORDS`] words, in quotes.
fn short_title(title: &str) -> String {
    let line = one_line(title);
    let clause = str16::trim(re!(r":\s| [—–|] | \(").split(&line)[0]);
    let clause = if clause.is_empty() { str16::trim(title) } else { clause };
    let words: Vec<&str> = clause.split(' ').collect();
    if words.len() > SHORT_TITLE_WORDS { format!("“{}…”", words[..SHORT_TITLE_WORDS].join(" ")) } else { format!("“{clause}”") }
}

fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// How a note names each side (input version 4 and [`name_note_sides`]): its author, else its handle ("@jasonugc"), else a short title; both by
/// short title when the two names are the same.
pub fn side_names(a: ContradictionSide<'_>, b: ContradictionSide<'_>) -> (String, String) {
    let name = |side: ContradictionSide<'_>| {
        let author = side.author.map(one_line).filter(|author| !author.is_empty());
        author.or_else(|| {
            let handle = str16::trim(side.handle?).trim_start_matches('@');
            (!handle.is_empty()).then(|| format!("@{handle}"))
        })
    };
    let (x, y) = (name(a), name(b));
    let same = matches!((&x, &y), (Some(x), Some(y)) if x.to_lowercase() == y.to_lowercase());
    let shown = |name: Option<String>, title: &str| name.filter(|_| !same).unwrap_or_else(|| short_title(title));
    (shown(x, a.title), shown(y, b.title))
}

/// A note from before pair-check input version 4 with its "A" and "B" named ([`side_names`]): "A" is the check's `a` side (the pair's smaller id,
/// as the check was asked), "B" its `b` side ("A says … B says …" → "jason says … Alex Nguyen says …"). Only a note that uses both letters as sides
/// ([`note_uses_side_letters`]) is changed; any other is returned as it is.
pub fn name_note_sides(note: &str, a: ContradictionSide<'_>, b: ContradictionSide<'_>) -> String {
    if !note_uses_side_letters(note) {
        return note.to_owned();
    }
    let (x, y) = side_names(a, b);
    side_letter().replace_with(note, |found| if found.str(1) == "A" { x.as_str() } else { y.as_str() })
}

/// The edge's `context` (`graph.rs` reads myKG's attribute as text) as one line, or `None`.
fn context_of(edge: &GraphEdge) -> Option<String> {
    edge.context.as_deref().map(one_line).filter(|text| !text.is_empty())
}

/// The edge's context as a note: `None` when it says nothing ([`is_filler_note`]).
fn note_of(edge: &GraphEdge) -> Option<String> {
    context_of(edge).filter(|text| !is_filler_note(text))
}

/// Whether an edge says the two disagree (its context does not say they do not).
fn disagrees(edge: &GraphEdge) -> bool {
    context_of(edge).is_none_or(|context| !is_resolved_note(&context))
}

/// The pairs found so far.
struct Found<'a> {
    options: FindContradictionsOptions<'a>,
    /// Each with the ids of the edges it was found by.
    pairs: IndexMap<String, (KnowledgeContradictionFound, IndexSet<String>)>,
}
impl Found<'_> {
    fn ref_of(&self, id: &str) -> Option<KnowledgeConceptRef> {
        self.options.graph.concept_ref(id, self.options.scope).map(|found| found.concept_ref)
    }
    fn add(&mut self, x: &str, y: &str, edge: &GraphEdge) {
        if x == y {
            return;
        }
        let key = pair_key_of(x, y);
        let (item, edges) = self.pairs.entry(key.clone()).or_insert_with(|| {
            let (a, b) = in_order(x, y);
            (KnowledgeContradictionFound { a: a.to_owned(), b: b.to_owned(), ..Default::default() }, IndexSet::new())
        });
        if !edges.insert(edge.id.clone()) || item.pairs.len() >= CONTRADICTION_PAIRS_MAX {
            return;
        }
        let (Some(from), Some(to)) = (self.ref_of(&edge.from), self.ref_of(&edge.to)) else { return };
        let Some((item, _)) = self.pairs.get_mut(&key) else { return };
        item.pairs.push(KnowledgeConceptPair { from, to });
        if item.note.is_none() {
            item.note = note_of(edge);
        }
    }
}

/// Contradicting entry pairs by [`pair_key_of`]; every entry and concept named is visible in `scope`.
pub fn find_contradictions(options: FindContradictionsOptions<'_>) -> IndexMap<String, KnowledgeContradictionFound> {
    let FindContradictionsOptions { graph, scope, entry_id, .. } = options;
    let meta_of = |id: &str| options.entry_meta.and_then(|entry_meta| entry_meta(id));
    let survey: RefCell<HashMap<String, bool>> = RefCell::default();
    // Entries that may be a side of the graph's guesses (not a survey).
    let side = |id: &str| {
        let known = survey.borrow().get(id).copied();
        let is = known.unwrap_or_else(|| {
            let is = meta_of(id).is_some_and(|meta| is_survey_entry(&meta.kind, &meta.title));
            survey.borrow_mut().insert(id.to_owned(), is);
            is
        });
        !is && (options.accept)(id)
    };
    let entries_of: RefCell<HashMap<String, Rc<IndexSet<String>>>> = RefCell::default();
    let visible_entries = |concept_id: &str| {
        let known = entries_of.borrow().get(concept_id).cloned();
        known.unwrap_or_else(|| {
            let ids: Rc<IndexSet<String>> = Rc::new(graph.visible_entries_of(concept_id, scope).into_iter().filter(|id| side(id)).collect());
            entries_of.borrow_mut().insert(concept_id.to_owned(), ids.clone());
            ids
        })
    };
    let mut found = Found { options, pairs: IndexMap::new() };

    if let Some(entry_id) = entry_id {
        if side(entry_id) {
            let own: IndexSet<String> = graph.concept_ids_of_entry(entry_id).iter().cloned().collect();
            for edge in graph.visible_edges_of_type(CONTRADICTS_RELATION, scope, Some(&own)) {
                // Linked to both ends: it discusses this disagreement, it takes no side in it.
                if own.contains(&edge.from) == own.contains(&edge.to) || !disagrees(&edge) {
                    continue;
                }
                let (mine, theirs) = if own.contains(&edge.from) { (&edge.from, &edge.to) } else { (&edge.to, &edge.from) };
                let others = visible_entries(mine);
                for other in visible_entries(theirs).iter() {
                    if !others.contains(other) {
                        found.add(entry_id, other, &edge);
                    }
                }
            }
        }
    } else {
        for edge in graph.visible_edges_of_type(CONTRADICTS_RELATION, scope, None) {
            if !disagrees(&edge) {
                continue;
            }
            // An entry linked to both ends discusses the disagreement: a side of neither.
            let from_all = visible_entries(&edge.from);
            let to_all = visible_entries(&edge.to);
            let froms: Vec<&String> = from_all.iter().filter(|id| !to_all.contains(*id)).collect();
            if froms.is_empty() {
                continue;
            }
            for to in to_all.iter().filter(|id| !from_all.contains(*id)) {
                for from in &froms {
                    found.add(from, to, &edge);
                }
            }
        }
    }

    let mut found = found.pairs;
    for check in options.pair_checks.map(|checks| checks.all()).unwrap_or_default() {
        if entry_id.is_some_and(|entry_id| check.a != entry_id && check.b != entry_id) {
            continue;
        }
        // A survey entry is never a side, checked or guessed: a verdict involving one is left out.
        if check.a == check.b || !side(&check.a) || !side(&check.b) {
            continue;
        }
        let key = pair_key_of(&check.a, &check.b);
        if check.verdict != KnowledgePairCheckVerdict::Contradicts {
            found.shift_remove(&key);
            continue;
        }
        // A stored note's sentences that only say what does not conflict are left out (recorded before the rule).
        let stored = check.note.as_deref().filter(|note| !note.is_empty());
        let said = stored.map(|note| strip_non_conflict_sentences(&re!(r"\s+", "g").replace(note, " "))).filter(|note| !note.is_empty());
        // A note that calls the sides "A" and "B" (before input version 4) names them: A is the check's `a`.
        let note = match (said, meta_of(&check.a), meta_of(&check.b)) {
            (Some(said), Some(a), Some(b)) => Some(name_note_sides(&said, (&*a).into(), (&*b).into())),
            (said, ..) => said,
        };
        if let Some((item, _)) = found.get_mut(&key) {
            item.source = KnowledgeContradictionSource::Checked;
            if let Some(note) = note {
                // The graph's concept pairs the checker's note speaks of; none when it speaks of none of them.
                item.pairs.retain(|pair| note_involves(&note, &pair.from.name) && note_involves(&note, &pair.to.name));
                item.note = Some(note);
            }
        } else {
            let (a, b) = in_order(&check.a, &check.b);
            let item = KnowledgeContradictionFound {
                a: a.to_owned(),
                b: b.to_owned(),
                source: KnowledgeContradictionSource::Checked,
                pairs: Vec::new(),
                note,
            };
            found.insert(key, (item, IndexSet::new()));
        }
    }

    found.into_iter().map(|(key, (item, _))| (key, item)).collect()
}

#[cfg(test)]
#[path = "contradictions_test.rs"]
mod contradictions_test;
