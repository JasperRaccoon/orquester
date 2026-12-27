//! Port of apps/daemon/src/knowledge/search/facets.test.ts
use super::search::KnowledgeSearchStore;
use super::test_fakes::FakeStore;
use orq_api_5::api_pkg::{KNOWLEDGE_FACET_MAX_VALUES, KnowledgeEntryMeta, KnowledgeFacetCount, KnowledgeFacets, KnowledgeVisibility};
use orq_knowledge_search_1::knowledge::search::facets::compute_knowledge_facets;
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, entry_in_scope, knowledge_scope};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use std::rc::Rc;

/// What an entry of [`fixture`] is; "" for what it does not have.
struct Entry {
    id: &'static str,
    collections: &'static [&'static str],
    kind: &'static str,
    author: &'static str,
    handle: &'static str,
    posted_at: &'static str,
    saved_at: &'static str,
}
const NONE: Entry = Entry { id: "", collections: &[], kind: "", author: "", handle: "", posted_at: "", saved_at: "" };

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

fn fixture() -> Rc<FakeStore> {
    let store = FakeStore::new();
    store.collection("kc_seo", "SEO");
    store.collection("kc_ads", "Ads");
    store.collection("kc_secret", "Secret");
    let entries = [
        Entry { id: "ke_000000000001", collections: &["kc_seo"], kind: "Thread", author: "Om Patel", handle: "om_patel5", posted_at: "2025-03-01", ..NONE },
        Entry {
            id: "ke_000000000002",
            collections: &["kc_seo", "kc_ads"],
            kind: "thread ",
            author: "Om  Patel",
            handle: "@Om_Patel5",
            saved_at: "2026-01-02T00:00:00.000Z",
            ..NONE
        },
        Entry { id: "ke_000000000003", collections: &["kc_ads"], kind: "article", author: "Jane Doe", saved_at: "2026-02-02T00:00:00.000Z", ..NONE },
        Entry { id: "ke_000000000004", kind: "note", handle: "anon", saved_at: "2024-05-05T00:00:00.000Z", ..NONE },
        Entry { id: "ke_000000000005", collections: &["kc_secret"], kind: "secret-kind", author: "Hidden Author", saved_at: "2023-05-05T00:00:00.000Z", ..NONE },
        Entry { id: "ke_000000000006", collections: &["kc_gone"], kind: "thread", saved_at: "2026-03-03T00:00:00.000Z", ..NONE },
    ];
    for entry in entries {
        let extra = |meta: &mut KnowledgeEntryMeta| {
            entry.kind.clone_into(&mut meta.kind);
            meta.author = some(entry.author);
            meta.handle = some(entry.handle);
            meta.posted_at = some(entry.posted_at);
            if !entry.saved_at.is_empty() {
                entry.saved_at.clone_into(&mut meta.saved_at);
            }
        };
        store.put(entry.id, &format!("body of {}", entry.id), entry.collections, extra, true);
    }
    store
}

fn scope_of(store: &FakeStore, visibility: &KnowledgeVisibility, filter: Option<&[String]>) -> KnowledgeScope {
    knowledge_scope(visibility, store.list_collections().into_iter().map(|collection| collection.id), filter)
}

fn facets_for(store: &FakeStore, scope: &KnowledgeScope) -> KnowledgeFacets {
    let metas: Vec<Rc<KnowledgeEntryMeta>> = store.list_meta().iter().filter(|meta| entry_in_scope(meta, scope)).cloned().collect();
    compute_knowledge_facets(&metas, scope, &store.list_collections())
}

fn counts<'a>(facet: &'a [KnowledgeFacetCount]) -> Vec<(&'a str, &'a str, i64)> {
    facet.iter().map(|value| (value.value.as_str(), value.label.as_str(), value.count)).collect()
}

/// kinds group case-insensitively; authors by handle with the label rules; years newest first
#[test]
fn kinds_authors_and_years() {
    let store = fixture();
    let facets = facets_for(&store, &scope_of(&store, &KnowledgeVisibility::All, None));
    assert_eq!(counts(&facets.kinds), [("thread", "thread", 3), ("article", "article", 1), ("note", "note", 1), ("secret-kind", "secret-kind", 1)]);
    assert_eq!(
        counts(&facets.authors),
        [("om_patel5", "Om Patel (@om_patel5)", 2), ("anon", "@anon", 1), ("Hidden Author", "Hidden Author", 1), ("Jane Doe", "Jane Doe", 1)]
    );
    let years: Vec<(&str, i64)> = facets.years.iter().map(|year| (year.value.as_str(), year.count)).collect();
    assert_eq!(years, [("2026", 3), ("2025", 1), ("2024", 1), ("2023", 1)]);
    // Unfiled: no collection, or only collections that no longer exist.
    assert_eq!(counts(&facets.collections), [("kc_ads", "Ads", 2), ("kc_seo", "SEO", 2), ("unfiled", "Unfiled", 2), ("kc_secret", "Secret", 1)]);
}

/// a profile caller counts only what it sees, never Unfiled or hidden collections
#[test]
fn a_profile_caller_counts_only_what_it_sees() {
    let store = fixture();
    let facets = facets_for(&store, &scope_of(&store, &KnowledgeVisibility::Collections { ids: vec!["kc_seo".into()] }, None));
    assert_eq!(counts(&facets.collections), [("kc_seo", "SEO", 2)], "kc_ads is not named even on a shared entry");
    assert_eq!(counts(&facets.authors), [("om_patel5", "Om Patel (@om_patel5)", 2)]);
    assert_eq!(facets.kinds.len(), 1);
    assert_eq!(facets.kinds[0].count, 2);
    assert_eq!(facets.kinds[0].value.to_lowercase(), "thread");
    let text = rt::json::stringify(&facets);
    assert!(!text.contains("Hidden") && !text.contains("secret"));
}

/// the request's narrowing keeps entries but not labels: an entry's other visible collections are counted
#[test]
fn narrowing_keeps_entries_but_not_labels() {
    let store = fixture();
    let facets = facets_for(&store, &scope_of(&store, &KnowledgeVisibility::All, Some(&["kc_ads".to_owned()])));
    assert_eq!(counts(&facets.collections), [("kc_ads", "Ads", 2), ("kc_seo", "SEO", 1)]);
}

/// ties order by label; each facet keeps at most KNOWLEDGE_FACET_MAX_VALUES values (years: the newest)
#[test]
fn ties_order_by_label_and_facets_are_capped() {
    let store = FakeStore::new();
    let put = |id: String, n: &str, posted_at: String| {
        let extra = |meta: &mut KnowledgeEntryMeta| {
            meta.kind = format!("kind {n}");
            meta.author = Some(format!("Author {n}"));
            meta.posted_at = Some(posted_at);
        };
        store.put(&id, "x", &[], extra, true);
    };
    for i in 0..KNOWLEDGE_FACET_MAX_VALUES + 5 {
        put(format!("ke_0000000000{i:02}"), &format!("{i:02}"), format!("{}-01-01", 1990 + i));
    }
    put("ke_00000000zzzz".into(), "34", "1990-06-01".into());
    let facets = facets_for(&store, &knowledge_scope(&KnowledgeVisibility::All, Vec::<String>::new(), None));
    for list in [&facets.kinds, &facets.authors, &facets.years] {
        assert_eq!(list.len(), KNOWLEDGE_FACET_MAX_VALUES);
    }
    let kinds: Vec<(&str, i64)> = facets.kinds.iter().take(3).map(|kind| (kind.value.as_str(), kind.count)).collect();
    assert_eq!(kinds, [("kind 34", 2), ("kind 00", 1), ("kind 01", 1)]);
    assert_eq!(facets.years[0].value, (1990 + KNOWLEDGE_FACET_MAX_VALUES + 4).to_string());
    assert_eq!(facets.years.last().unwrap().value, "1995");
    assert_eq!(counts(&facets.collections), [("unfiled", "Unfiled", KNOWLEDGE_FACET_MAX_VALUES as i64 + 6)]);
}

/// no entries: every facet is empty
#[test]
fn no_entries_no_facets() {
    let facets = compute_knowledge_facets(&[], &knowledge_scope(&KnowledgeVisibility::All, Vec::<String>::new(), None), &[]);
    assert_eq!(facets, KnowledgeFacets::default());
}
