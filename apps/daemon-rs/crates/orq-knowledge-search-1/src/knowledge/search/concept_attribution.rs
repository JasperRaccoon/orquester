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
use super::concept_families::FamilyVocabulary;
use super::graph::{GraphConcept, GraphEdge};
use indexmap::IndexMap;
use orq_api_5::api_pkg::KnowledgeEntryMeta;
use std::rc::Rc;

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
    todo!()
}
