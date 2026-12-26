//! Port of apps/daemon/src/knowledge/search/filters.ts
//!
//! Metadata filters (retrieval spec docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md, "Search", "Entries list
//! filters", "Facets"): validated once per request, then evaluated per entry inside the same predicate as visibility, so filtering happens
//! while ranking, never after it.
use indexmap::IndexSet;
use orq_api_5::api_pkg::{KnowledgeEntryMeta, KnowledgeSearchFilters};
use rt::Result;
use rt::json::Value;

/// A validated, normalized filter set; `None` fields are not filtered on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeEntryFilter {
    pub kinds: Option<IndexSet<String>>,
    /// Normalized author names and handles (lowercase, whitespace collapsed, no leading "@").
    pub authors: Option<IndexSet<String>>,
    pub years: Option<IndexSet<String>>,
    pub posted_after: Option<String>,
    pub posted_before: Option<String>,
    pub saved_after: Option<String>,
    pub saved_before: Option<String>,
}

pub const NO_FILTER: KnowledgeEntryFilter = KnowledgeEntryFilter {
    kinds: None,
    authors: None,
    years: None,
    posted_after: None,
    posted_before: None,
    saved_after: None,
    saved_before: None,
};

/// An author display name or a handle, as compared: lowercase, whitespace collapsed, leading "@"s dropped.
pub fn normalize_author(value: &str) -> String {
    todo!()
}

/// Validate and normalize request filters. Fails with `KNOWLEDGE_INVALID` and a readable message.
pub fn parse_knowledge_filters(filters: Option<&KnowledgeSearchFilters>) -> Result<KnowledgeEntryFilter> {
    todo!()
}

/// [`parse_knowledge_filters`] over a request body's raw `filters`. TS validates the types here too ("kinds must be a list.", "authors must be
/// strings.", "postedAfter must be an ISO date."), so a route that takes unvalidated JSON asks this before it reads the body into
/// [`KnowledgeSearchFilters`]. A present `null` is of the wrong type, an absent key is not filtered on.
pub fn parse_knowledge_filters_json(filters: Option<&Value>) -> Result<KnowledgeEntryFilter> {
    todo!()
}

/// A filter list as the entries route's query string carries it (`encode_knowledge_filter_list`): comma-separated, or, when a value holds a
/// comma, a JSON array of strings (a value whose trimmed form starts with "["). Fails with `KNOWLEDGE_INVALID` for a "[" value that is not such
/// an array. `what` names the list in that message ("A filter list" by default).
pub fn split_filter_list(value: Option<&str>, what: Option<&str>) -> Result<Option<Vec<String>>> {
    todo!()
}

/// Whether nothing is filtered on.
pub fn is_empty_filter(filter: &KnowledgeEntryFilter) -> bool {
    *filter == NO_FILTER
}

/// The year an entry is filed under: `posted_at`, else `saved_at` (the `years` facet's rule).
pub fn entry_year(meta: &KnowledgeEntryMeta) -> String {
    todo!()
}

/// Whether an entry passes the filter (visibility is checked separately).
pub fn entry_matches_filter(meta: &KnowledgeEntryMeta, filter: &KnowledgeEntryFilter) -> bool {
    todo!()
}

/// A stable string for the filter (part of a search cursor's fingerprint).
pub fn filter_key(filter: &KnowledgeEntryFilter) -> String {
    todo!()
}
