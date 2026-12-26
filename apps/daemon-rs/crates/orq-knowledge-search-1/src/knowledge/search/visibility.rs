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
    let known: IndexSet<String> = known.into_iter().map(Into::into).collect();
    let (can_see, all) = match visibility {
        KnowledgeVisibility::All => (None, true),
        KnowledgeVisibility::Collections { ids } => (Some(Rc::new(ids.iter().filter(|id| known.contains(*id)).cloned().collect())), false),
    };
    let unfiled = all && filter.is_none_or(|filter| filter.iter().any(|id| id == UNFILED));
    let filter = filter.map(|filter| Rc::new(filter.iter().filter(|id| *id != UNFILED).cloned().collect()));
    KnowledgeScope { can_see, filter, unfiled, known: Rc::new(known) }
}

/// Whether a collection exists and the caller can see it.
fn can_see(scope: &KnowledgeScope, id: &str) -> bool {
    scope.known.contains(id) && scope.can_see.as_ref().is_none_or(|seen| seen.contains(id))
}

fn passes(scope: &KnowledgeScope, id: &str) -> bool {
    can_see(scope, id) && scope.filter.as_ref().is_none_or(|filter| filter.contains(id))
}

/// Whether the scope can see an entry (by its collections).
pub fn entry_in_scope(meta: &KnowledgeEntryMeta, scope: &KnowledgeScope) -> bool {
    let mut filed = false;
    for id in &meta.collections {
        if !scope.known.contains(id) {
            continue;
        }
        filed = true;
        if passes(scope, id) {
            return true;
        }
    }
    !filed && scope.unfiled
}

/// The entry's collections the caller can see (the request's narrowing does not hide labels).
pub fn visible_collections(meta: &KnowledgeEntryMeta, scope: &KnowledgeScope) -> Vec<String> {
    meta.collections.iter().filter(|id| can_see(scope, id)).cloned().collect()
}

/// The collection ids a request ran over (`searched`), in `order`.
pub fn scope_collection_ids(scope: &KnowledgeScope, order: &[String]) -> Vec<String> {
    order.iter().filter(|id| passes(scope, id)).cloned().collect()
}
