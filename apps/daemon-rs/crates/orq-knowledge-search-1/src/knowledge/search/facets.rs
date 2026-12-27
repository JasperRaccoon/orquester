//! Port of apps/daemon/src/knowledge/search/facets.ts
//!
//! Facet counts (retrieval spec docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md, "Facets (R4)"): kinds, authors,
//! collections and years over a set of entries the caller can see. Shared by `POST /api/knowledge/facets` and search's `facets: true`.
use super::filters::{entry_year, normalize_author};
use super::visibility::{KnowledgeScope, UNFILED, visible_collections};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KNOWLEDGE_FACET_MAX_VALUES, KnowledgeCollection, KnowledgeEntryMeta, KnowledgeFacetCount, KnowledgeFacets};
use rt::{intl, re, sort, str16};
use std::collections::HashMap;
use std::rc::Rc;

/// One facet value being counted: the spellings seen for it, so the most used one names it.
#[derive(Default)]
struct Bucket {
    count: i64,
    /// Raw spelling → uses, in first-seen order.
    spellings: IndexMap<String, i64>,
    /// Author buckets: display names seen with a handle → uses.
    names: IndexMap<String, i64>,
}

fn bump(buckets: &mut IndexMap<String, Bucket>, key: String, spelling: String, name: Option<String>) {
    let bucket = buckets.entry(key).or_default();
    bucket.count += 1;
    *bucket.spellings.entry(spelling).or_default() += 1;
    if let Some(name) = name {
        *bucket.names.entry(name).or_default() += 1;
    }
}

/// The most used key of a tally; the first seen on a tie.
fn most_used(tally: &IndexMap<String, i64>) -> String {
    let mut best = "";
    let mut uses = -1;
    for (value, n) in tally {
        if *n > uses {
            best = value;
            uses = *n;
        }
    }
    best.to_owned()
}

fn collapse(value: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(value, " ")).to_owned()
}

/// Most frequent first, then by label, then by value; at most `KNOWLEDGE_FACET_MAX_VALUES`.
fn top_by_count(mut values: Vec<KnowledgeFacetCount>) -> Vec<KnowledgeFacetCount> {
    sort::sort_by(&mut values, |a, b| {
        b.count.cmp(&a.count).then_with(|| intl::locale_compare(&a.label, &b.label)).then_with(|| str16::compare(&a.value, &b.value))
    });
    values.truncate(KNOWLEDGE_FACET_MAX_VALUES);
    values
}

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
    let mut kinds: IndexMap<String, Bucket> = IndexMap::new();
    let mut authors: IndexMap<String, Bucket> = IndexMap::new();
    let mut by_collection: IndexMap<String, i64> = IndexMap::new();
    let mut years: IndexMap<String, i64> = IndexMap::new();
    let mut unfiled = 0;
    let sees_unfiled = scope.can_see.is_none();

    for meta in metas {
        let kind = collapse(&meta.kind);
        if !kind.is_empty() {
            bump(&mut kinds, kind.to_lowercase(), kind, None);
        }

        let handle = collapse(meta.handle.as_deref().unwrap_or("")).trim_start_matches('@').to_owned();
        let author = collapse(meta.author.as_deref().unwrap_or(""));
        if !handle.is_empty() {
            bump(&mut authors, format!("@{}", normalize_author(&handle)), handle, (!author.is_empty()).then_some(author));
        } else if !author.is_empty() {
            bump(&mut authors, normalize_author(&author), author, None);
        }

        for id in visible_collections(meta, scope).into_iter().collect::<IndexSet<_>>() {
            *by_collection.entry(id).or_default() += 1;
        }
        if sees_unfiled && !meta.collections.iter().any(|id| scope.known.contains(id)) {
            unfiled += 1;
        }

        *years.entry(entry_year(meta)).or_default() += 1;
    }

    let kind_counts = kinds.values().map(|bucket| {
        let value = most_used(&bucket.spellings);
        KnowledgeFacetCount { label: value.clone(), value, count: bucket.count }
    });

    let author_counts = authors.iter().map(|(key, bucket)| {
        let value = most_used(&bucket.spellings);
        if !key.starts_with('@') {
            return KnowledgeFacetCount { label: value.clone(), value, count: bucket.count };
        }
        let name = most_used(&bucket.names);
        let label = if name.is_empty() { format!("@{value}") } else { format!("{name} (@{value})") };
        KnowledgeFacetCount { value, label, count: bucket.count }
    });

    let names: HashMap<&str, &str> = collections.iter().map(|c| (c.id.as_str(), c.name.as_str())).collect();
    let mut collection_counts: Vec<KnowledgeFacetCount> = by_collection
        .into_iter()
        .map(|(id, count)| KnowledgeFacetCount { label: names.get(id.as_str()).map_or_else(|| id.clone(), |name| (*name).to_owned()), value: id, count })
        .collect();
    if unfiled > 0 {
        collection_counts.push(KnowledgeFacetCount { value: UNFILED.to_owned(), label: "Unfiled".to_owned(), count: unfiled });
    }

    let mut year_counts: Vec<KnowledgeFacetCount> =
        years.into_iter().map(|(year, count)| KnowledgeFacetCount { label: year.clone(), value: year, count }).collect();
    sort::sort_by(&mut year_counts, |a, b| str16::compare(&b.value, &a.value));
    year_counts.truncate(KNOWLEDGE_FACET_MAX_VALUES);

    KnowledgeFacets {
        kinds: top_by_count(kind_counts.collect()),
        authors: top_by_count(author_counts.collect()),
        collections: top_by_count(collection_counts),
        years: year_counts,
    }
}
