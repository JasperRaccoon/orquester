//! Port of apps/daemon/src/knowledge/search/concept-attribution.ts
//!
//! Source-entry attribution (quality round 5): a research note says "Alex recommends Gmail only", so myKG links Person "Alex Nguyen" to "Use Gmail
//! only", while Alex's own post sits on other concepts ("Gmail", "Create a new iCloud account with fresh Gmail and Apple ID"). The concept's summary
//! then never reads Alex's own words. [`concept_attributions`] finds, for each claim concept, the entries of the Persons linked to it that the graph
//! does not put behind it, so concept and family summaries read them as position sources. The graph itself is not changed.
//!
//! - The link: an edge from a Person (after the merge overlay) to a concept of a claim type (`recommends`, `uses_tool`, `reports_result`: whatever the
//!   Person says about it), with the entries it comes from (its basis: a caller must see them too, as they name the Person's position).
//! - The Person's entries: an entry whose handle is one of the Person's handles (its `handle` attribute, a handle-shaped name or alias), or whose
//!   author is one of its names or aliases (compared without case, accents, spaces or punctuation) unless the entry's handle is another one. Machine
//!   slugs ("person-personematotaro") are no names. Surveys (`is_survey_entry`) are no one's own position, nor research notes.
//! - Only when no entry of that Person is behind the concept already, and only the Person's entry most about it: the one linking the most concepts that
//!   share a topic word with it (`family_words`, common words aside), at least one; the newest on a tie.
use super::concept_families::{FamilyVocabulary, family_vocabulary, family_words};
use super::contradictions::is_survey_entry;
use super::graph::{GraphConcept, GraphEdge, authored_by_person, person_author_keys};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::KnowledgeEntryMeta;
use rt::{intl, re, sort, str16};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Types an attributed entry is read for (concept summaries' `CLAIM_TYPES`).
const ATTRIBUTED_TYPES: &[&str] = &["Tactic", "Tool", "Metric", "Result", "Guideline"];

/// One entry attributed to a concept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptAttribution {
    pub entry_id: String,
    /// The Person whose entry it is (the graph's id).
    pub person_id: String,
    /// The entries the Person's link to the concept comes from (empty: the edge has no provenance).
    pub basis: Vec<String>,
}

#[derive(Clone, Copy)]
pub struct ConceptAttributionInput<'a> {
    /// The graph's concepts after the merge overlay.
    pub concepts: &'a [Rc<GraphConcept>],
    /// Edges (any ids: they are read through `canonical`), with the entries they come from.
    pub edges: &'a [Rc<GraphEdge>],
    pub canonical: &'a dyn Fn(&str) -> String,
    /// Every entry.
    pub entries: &'a [Rc<KnowledgeEntryMeta>],
    /// The concepts (the graph's ids) linked to an entry.
    pub concepts_of_entry: &'a dyn Fn(&str) -> Rc<[String]>,
    /// Topic word counts (`None`: of `concepts`' names).
    pub vocabulary: Option<&'a FamilyVocabulary>,
}

/// For every claim concept (the graph's ids) the entries attributed to it, in a stable order.
pub fn concept_attributions(input: ConceptAttributionInput<'_>) -> IndexMap<String, Vec<ConceptAttribution>> {
    let by_id: HashMap<&str, &Rc<GraphConcept>> = input.concepts.iter().map(|concept| (concept.id(), concept)).collect();
    let computed;
    let vocabulary = match input.vocabulary {
        Some(vocabulary) => vocabulary,
        None => {
            computed = family_vocabulary(input.concepts.iter().map(|concept| concept.name()));
            &computed
        }
    };
    let words_memo: RefCell<HashMap<String, Rc<IndexSet<String>>>> = RefCell::default();
    // The telling topic words of a concept's names: common and frequent ones aside.
    let words_of = |concept: &GraphConcept| {
        if let Some(words) = words_memo.borrow().get(concept.id()) {
            return words.clone();
        }
        let sources = concept.merge.iter().flat_map(|merge| merge.sources.iter().map(|source| source.name()));
        let words = std::iter::once(concept.name()).chain(sources).flat_map(family_words);
        let words: Rc<IndexSet<String>> =
            Rc::new(words.filter(|word| !vocabulary.common.contains(word) && !vocabulary.frequent.contains(word)).collect());
        words_memo.borrow_mut().insert(concept.id().to_owned(), words.clone());
        words
    };
    // Persons and their own entries (surveys and entries that report on others aside), once.
    let positions: Vec<&Rc<KnowledgeEntryMeta>> = input
        .entries
        .iter()
        .filter(|meta| !is_survey_entry(&meta.kind, &meta.title) && !re!("research|synthesis", "i").test(&meta.kind))
        .collect();
    let mut own_entries: HashMap<&str, Vec<&Rc<KnowledgeEntryMeta>>> = HashMap::new();
    for person in input.concepts.iter().filter(|concept| concept.concept_type() == "Person") {
        let keys = person_author_keys(person);
        if keys.names.is_empty() && keys.handles.is_empty() {
            continue;
        }
        let own: Vec<_> = positions.iter().filter(|meta| authored_by_person(meta, &keys)).copied().collect();
        if !own.is_empty() {
            own_entries.insert(person.id(), own);
        }
    }
    let mut out: IndexMap<String, Vec<ConceptAttribution>> = IndexMap::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for edge in input.edges {
        let person_id = (input.canonical)(&edge.from);
        let concept_id = (input.canonical)(&edge.to);
        let (Some(own), Some(concept)) = (own_entries.get(person_id.as_str()), by_id.get(concept_id.as_str())) else { continue };
        let is_person = by_id.get(person_id.as_str()).is_some_and(|person| person.concept_type() == "Person");
        if !ATTRIBUTED_TYPES.contains(&concept.concept_type()) || !is_person {
            continue;
        }
        if !seen.insert((person_id.clone(), concept_id.clone())) {
            // Another edge of the same pair: its entries count as basis too.
            let known = out.get_mut(&concept_id).and_then(|list| list.iter_mut().find(|a| a.person_id == person_id));
            if let (Some(known), Some(entry_ids)) = (known, &edge.entry_ids) {
                let new: Vec<String> = entry_ids.iter().filter(|id| !known.basis.contains(id)).cloned().collect();
                known.basis.extend(new);
            }
            continue;
        }
        // The Person's own position is behind it already.
        if own.iter().any(|meta| concept.entry_ids.contains(&meta.id)) {
            continue;
        }
        let words = words_of(concept);
        if words.is_empty() {
            continue;
        }
        let mut best: Option<(&KnowledgeEntryMeta, usize)> = None;
        for meta in own {
            let mut score = 0;
            for other_id in (input.concepts_of_entry)(&meta.id).iter() {
                let Some(other) = by_id.get(other_id.as_str()) else { continue };
                if other.concept_type() == "Person" || other.id() == concept.id() {
                    continue;
                }
                if words_of(other).iter().any(|word| words.contains(word)) {
                    score += 1;
                }
            }
            if score == 0 {
                continue;
            }
            let better = best.is_none_or(|(kept, most)| {
                score > most || (score == most && intl::locale_compare(written_at(meta), written_at(kept)) == Ordering::Greater)
            });
            if better {
                best = Some((meta, score));
            }
        }
        let Some((meta, _)) = best else { continue };
        out.entry(concept_id).or_default().push(ConceptAttribution {
            entry_id: meta.id.clone(),
            person_id,
            basis: edge.entry_ids.clone().unwrap_or_default(),
        });
    }
    for list in out.values_mut() {
        sort::sort_by(list, |a, b| str16::compare(&a.entry_id, &b.entry_id));
    }
    out
}

/// `postedAt`, else `savedAt`.
fn written_at(meta: &KnowledgeEntryMeta) -> &str {
    meta.posted_at.as_ref().unwrap_or(&meta.saved_at)
}
