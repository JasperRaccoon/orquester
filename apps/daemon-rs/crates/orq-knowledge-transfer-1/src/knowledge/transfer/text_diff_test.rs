//! Port of apps/daemon/src/knowledge/transfer/text-diff.test.ts
use super::paragraph_diff;
use orq_api_5::api_pkg::KnowledgeTextDiffPart::{self, Added, Removed, Same};
use orq_api_5::api_pkg::{KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, KnowledgeTextDiff};
use rt::str16;

fn doc(paragraphs: &[&str]) -> String {
    paragraphs.join("\n\n")
}
fn same(paragraphs: i64) -> KnowledgeTextDiffPart {
    Same { paragraphs }
}
fn removed(text: impl Into<String>) -> KnowledgeTextDiffPart {
    Removed { text: text.into() }
}
fn added(text: impl Into<String>) -> KnowledgeTextDiffPart {
    Added { text: text.into() }
}
fn whole(parts: Vec<KnowledgeTextDiffPart>) -> KnowledgeTextDiff {
    KnowledgeTextDiff { parts, truncated: false }
}

/// Both texts rebuilt from the diff (same paragraphs taken from `before` / `after`, which the tests write with plain "\n\n").
fn sides(diff: &KnowledgeTextDiff, before: &str, after: &str) -> (String, String) {
    let paragraphs = |text: &str| -> Vec<String> { if text.is_empty() { vec![] } else { text.split("\n\n").map(str::to_owned).collect() } };
    let (a, b) = (paragraphs(before), paragraphs(after));
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for part in &diff.parts {
        match part {
            Same { paragraphs } => {
                for _ in 0..*paragraphs {
                    left.push(a[left.len()].clone());
                    right.push(b[right.len()].clone());
                }
            }
            Removed { text } => left.extend(text.split("\n\n").map(str::to_owned)),
            Added { text } => right.extend(text.split("\n\n").map(str::to_owned)),
        }
    }
    (left.join("\n\n"), right.join("\n\n"))
}

fn changed_chars(diff: &KnowledgeTextDiff) -> usize {
    let lens = diff.parts.iter().map(|part| match part {
        Same { .. } => 0,
        Removed { text } | Added { text } => str16::len(text),
    });
    lens.sum()
}

#[test]
fn identical_texts_are_one_run_of_the_same_paragraphs_whatever_their_line_endings_and_trailing_spaces() {
    assert_eq!(paragraph_diff("One.\r\n\r\nTwo  \r\n\r\n\r\nThree.\n", "One.\n\nTwo\n \nThree.", None), whole(vec![same(3)]));
    assert_eq!(paragraph_diff("", "\n\n", None), whole(vec![]));
}

#[test]
fn an_inserted_paragraph_is_added_between_the_paragraphs_around_it() {
    assert_eq!(paragraph_diff(&doc(&["A", "B", "C"]), &doc(&["A", "B", "New", "C"]), None), whole(vec![same(2), added("New"), same(1)]));
}

#[test]
fn a_deleted_paragraph_is_removed_text_added_to_an_empty_body_is_all_added() {
    assert_eq!(paragraph_diff(&doc(&["A", "B", "C"]), &doc(&["B", "C"]), None), whole(vec![removed("A"), same(2)]));
    assert_eq!(paragraph_diff("", &doc(&["A", "B"]), None), whole(vec![added("A\n\nB")]));
}

#[test]
fn a_replaced_stretch_shows_its_removed_paragraphs_then_its_added_ones_each_run_as_one_part() {
    assert_eq!(
        paragraph_diff(&doc(&["A", "B", "C", "D"]), &doc(&["A", "X", "Y", "D"]), None),
        whole(vec![same(1), removed("B\n\nC"), added("X\n\nY"), same(1)])
    );
}

#[test]
fn changes_apart_from_each_other_are_separate_stretches_with_the_unchanged_paragraphs_between_them_counted() {
    let before = doc(&["A", "B", "C", "D", "E", "F"]);
    let after = doc(&["A", "X", "C", "D", "E", "Y", "F", "Z"]);
    let diff = paragraph_diff(&before, &after, None);
    assert_eq!(diff.parts, [same(1), removed("B"), added("X"), same(3), added("Y"), same(1), added("Z")]);
    assert_eq!(sides(&diff, &before, &after), (before, after));
}

#[test]
fn past_max_chars_the_diff_is_cut_at_a_paragraph_boundary_in_order_and_says_so() {
    let gone = ["r".repeat(40), "s".repeat(40)];
    let new = ["a".repeat(40), "b".repeat(40), "c".repeat(40)];
    let before = doc(&["Keep", &gone[0], &gone[1], "End"]);
    let after = doc(&["Keep", &new[0], &new[1], &new[2], "End"]);
    let diff = paragraph_diff(&before, &after, Some(150));
    assert!(diff.truncated);
    assert_eq!(diff.parts, [same(1), removed(gone.join("\n\n")), added(new[0].as_str())]);
    assert!(changed_chars(&diff) <= 150);

    let fits = paragraph_diff(&before, &after, Some(82 + 124));
    assert!(!fits.truncated);
}

#[test]
fn a_paragraph_longer_than_max_chars_is_cut_at_a_word_never_past_the_limit() {
    let diff = paragraph_diff("", "word ".repeat(100).trim(), Some(23));
    assert_eq!(diff, KnowledgeTextDiff { parts: vec![added("word word word word")], truncated: true });
}

// Not in the TS tests: its lengths are UTF-16 units, and a cut never splits a character.
#[test]
fn a_cut_without_a_word_to_cut_at_keeps_whole_characters() {
    let diff = paragraph_diff("", &"\u{1F600}".repeat(10), Some(5));
    assert_eq!(diff, KnowledgeTextDiff { parts: vec![added("\u{1F600}".repeat(2))], truncated: true });
    assert_eq!(paragraph_diff("", "A", Some(0)), KnowledgeTextDiff { parts: vec![], truncated: true });
}

#[test]
fn large_documents_a_few_scattered_edits_are_found_exactly_and_a_full_rewrite_is_shown_as_replaced() {
    let paragraphs: Vec<String> = (0..5_000).map(|i| format!("Paragraph {i}: {}", "lorem ipsum ".repeat(3)).trim().to_owned()).collect();
    let before = paragraphs.join("\n\n");
    let mut edited = paragraphs.clone();
    edited[100] = "Edited one.".to_owned();
    edited.remove(2_500);
    edited.insert(4_000, "Inserted one.".to_owned());
    let after = edited.join("\n\n");
    let diff = paragraph_diff(&before, &after, Some(usize::MAX));
    let changed: Vec<_> = diff.parts.iter().filter(|part| !matches!(part, Same { .. })).cloned().collect();
    assert_eq!(changed, [removed(paragraphs[100].as_str()), added("Edited one."), removed(paragraphs[2_500].as_str()), added("Inserted one.")]);
    assert!(sides(&diff, &before, &after) == (before.clone(), after));

    // Every other paragraph changed: thousands of edits, past what the search looks for.
    let rewritten = paragraphs.iter().enumerate().map(|(i, paragraph)| if i % 2 == 0 { format!("{paragraph} (rewritten)") } else { paragraph.clone() });
    let rewritten = rewritten.collect::<Vec<_>>().join("\n\n");
    let replaced = paragraph_diff(&before, &rewritten, Some(usize::MAX));
    assert!(sides(&replaced, &before, &rewritten) == (before.clone(), rewritten.clone()));
    let capped = paragraph_diff(&before, &rewritten, None);
    assert!(capped.truncated);
    assert!(changed_chars(&capped) <= KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS);
}
