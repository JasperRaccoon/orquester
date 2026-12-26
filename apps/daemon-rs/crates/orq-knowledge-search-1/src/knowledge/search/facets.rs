//! Port of apps/daemon/src/knowledge/search/facets.ts
//!
//! Facet counts (retrieval spec docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md, "Facets (R4)"): kinds, authors,
//! collections and years over a set of entries the caller can see. Shared by `POST /api/knowledge/facets` and search's `facets: true`.
use super::visibility::KnowledgeScope;
use orq_api_5::api_pkg::{KnowledgeCollection, KnowledgeEntryMeta, KnowledgeFacets};
use std::rc::Rc;

/// Count `metas` (already visible and filtered) by:
/// - kind: compared case-insensitively and trimmed (the filter's rule); named by its most used spelling;
/// - author: by handle when the entry has one (label "Name (@handle)", or "@handle" with no name), else by display name (label "Name"); value =
///   the handle, else the name (what the `authors` filter takes);
/// - collection: the entry's collections the caller can see (label = the collection's name), plus `unfiled` for entries with no existing
///   collection when the caller sees everything;
/// - year: of `posted_at`, else `saved_at`, newest year first.
///
/// Kinds, authors and collections are ordered by count (desc), then label. Each list keeps at most `KNOWLEDGE_FACET_MAX_VALUES` values.
pub fn compute_knowledge_facets(metas: &[Rc<KnowledgeEntryMeta>], scope: &KnowledgeScope, collections: &[KnowledgeCollection]) -> KnowledgeFacets {
    todo!()
}
