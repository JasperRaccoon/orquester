//! Port of apps/daemon/src/knowledge/search/visibility.ts
use indexmap::IndexSet;
use orq_api_5::api_pkg::{KnowledgeEntryMeta, KnowledgeVisibility};
use std::rc::Rc;

/// The `unfiled` pseudo-collection of the entries and graph filters (only `All` callers see it).
pub const UNFILED: &str = "unfiled";

/// What one request may see, resolved once per request (spec goal 2, "Querying"). An entry is in scope iff it is Unfiled and `unfiled`
/// holds, or one of its existing collections passes both `can_see` and `filter`. Cheap to clone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeScope {
    /// Collections the caller can see (`None`: every collection, visibility `All`).
    pub can_see: Option<Rc<IndexSet<String>>>,
    /// The request's own narrowing (`None`: none). Always intersected with `can_see`.
    pub filter: Option<Rc<IndexSet<String>>>,
    /// Whether entries with no (existing) collection are in scope: only for `All` callers, and only when the narrowing (if any) names
    /// `unfiled`.
    pub unfiled: bool,
    /// The collections that exist; an id an entry still carries but no collection has any more counts for nothing (the entry is Unfiled if it
    /// has no other).
    pub known: Rc<IndexSet<String>>,
}

/// The scope of a caller over the collections that exist, narrowed to `filter` when given.
pub fn knowledge_scope(visibility: &KnowledgeVisibility, known: impl IntoIterator<Item = impl Into<String>>, filter: Option<&[String]>) -> KnowledgeScope {
    todo!()
}

/// Whether the scope can see an entry (by its collections).
pub fn entry_in_scope(meta: &KnowledgeEntryMeta, scope: &KnowledgeScope) -> bool {
    todo!()
}

/// The entry's collections the caller can see (the request's narrowing does not hide labels).
pub fn visible_collections(meta: &KnowledgeEntryMeta, scope: &KnowledgeScope) -> Vec<String> {
    todo!()
}

/// The collection ids a request ran over (`searched`), in `order`.
pub fn scope_collection_ids(scope: &KnowledgeScope, order: &[String]) -> Vec<String> {
    todo!()
}
