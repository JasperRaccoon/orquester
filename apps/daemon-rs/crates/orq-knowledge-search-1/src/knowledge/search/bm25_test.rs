//! Port of apps/daemon/src/knowledge/search/bm25.test.ts
use super::*;
use std::collections::BTreeMap;

/// a query term may be a group of alternatives: a document scores the best of them, once
#[test]
fn a_group_of_alternatives_scores_its_best_once() {
    let field = |tokens: &[&str]| [Bm25Field { tokens: tokens.iter().map(|token| (*token).to_owned()).collect(), weight: 1.0 }];
    let mut index = Bm25Index::new();
    index.add("both", &field(&["phone", "iphone", "account"]));
    index.add("one", &field(&["iphone", "account", "note"]));
    index.add("none", &field(&["account", "note", "other"]));
    let score = |terms: &[&[&str]]| -> BTreeMap<String, f64> {
        let terms: Vec<Vec<String>> = terms.iter().map(|group| group.iter().map(|term| (*term).to_owned()).collect()).collect();
        index.search(&terms, &|_| true, 10).into_iter().map(|hit| (hit.key, hit.score)).collect()
    };
    let grouped = score(&[&["phone", "iphone", "device"], &["account"]]);
    assert_eq!(grouped.keys().collect::<Vec<_>>(), ["both", "none", "one"]);
    let apart = score(&[&["phone"], &["iphone"], &["account"]]);
    assert!(grouped["both"] < apart["both"], "two alternatives held count once, not twice");
    assert_eq!(grouped["one"], apart["one"], "one alternative held scores as that term alone");
    assert_eq!(score(&[&["phone"], &["phone"]]), score(&[&["phone"]]), "a repeated group counts once");
    assert!(index.has("iphone"));
    assert!(!index.has("device"));
    assert_eq!(index.document_frequency("account"), 3);
    assert_eq!(index.size(), 3);
}
