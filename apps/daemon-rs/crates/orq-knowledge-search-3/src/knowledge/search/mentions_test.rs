//! Port of apps/daemon/src/knowledge/search/mentions.test.ts
use super::super::test_kit::strings;
use super::*;
use orq_knowledge_search_1::knowledge::search::bm25::{Bm25Field, Bm25Index};
use orq_knowledge_transfer_1::knowledge::search::text::tokenize;

/// a phrase is named as words in order, across punctuation, never inside a longer word
#[test]
fn a_phrase_is_named_as_words_in_order() {
    let jason = "4) turn off mobile data, then Settings → [your apple id] → Find My → Find My iPhone → off";
    assert!(names_phrase(jason, "Find My iPhone"));
    assert!(names_phrase("find-my-iphone is off", "Find My iPhone"));
    assert!(!names_phrase("Find My is off on this iPhone", "Find My iPhone"), "the words, not in order");
    assert!(!names_phrase("a proxyless setup", "Proxy"));
    assert!(names_phrase("Use Shadowrocket (~$3).", "shadowrocket"));
    assert!(!names_phrase("an AI tool", "AI"), "one word under three letters names nothing");
}

/// a claim's figure is stated when one sentence holds its numbers and half its words
#[test]
fn a_claims_figure_is_stated_with_half_its_words() {
    const CLAIM: &str = "231 configurable settings in Candy Crush";
    let figure = claim_figure(CLAIM);
    assert_eq!(figure.numbers, ["231"]);
    assert_eq!(figure.words, ["configurable", "settings", "candy", "crush"]);
    let awxkm =
        "Subway Surfers (112 live rule versions shipped as JSON), Candy Crush (231 configurable settings) and Block Blast all change behaviour after review.";
    assert!(states_claim_number(awxkm, CLAIM));
    assert!(!states_claim_number("https://searchengineland.com/google-num100-impact-data-462231 settings", CLAIM), "not inside another number");
    assert!(states_claim_number("Candy Crush has 231 levels. Its settings are configurable.", CLAIM), "half the words: candy, crush");
    assert!(!states_claim_number("We saw 231 visitors.", CLAIM), "the number alone");
    assert!(!states_claim_number("Candy Crush has configurable settings.", "Configurable settings in Candy Crush"), "no figure to state");
    assert!(states_claim_number("Warm up for 3-5 days first.", "3-5 days of warming up"));
}

/// the keyword index lists the documents holding every term
#[test]
fn the_keyword_index_lists_the_documents_holding_every_term() {
    let mut index = Bm25Index::new();
    for (key, text) in [("a", "Find my iPhone off"), ("b", "Find a used iPhone"), ("c", "my notes")] {
        index.add(key, &[Bm25Field { tokens: tokenize(text), weight: 1.0 }]);
    }
    let mut both = index.keys_with_all(&strings(["find", "iphone"]));
    both.sort();
    assert_eq!(both, ["a", "b"]);
    assert_eq!(index.keys_with_all(&strings(["find", "off"])), ["a"]);
    assert!(index.keys_with_all(&strings(["nothing"])).is_empty());
    assert!(index.keys_with_all(&[]).is_empty());
}
