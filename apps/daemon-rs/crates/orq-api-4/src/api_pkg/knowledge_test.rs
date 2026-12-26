//! Port of packages/api/src/knowledge.test.ts
use super::{KnowledgeMergeCandidate, knowledge_merge_keep, knowledge_worker_char_size, knowledge_worker_text_size};

/// knowledgeWorkerTextSize: a text's UTF-8 bytes once JSON-escaped, without the quotes, so sizes add up
#[test]
fn knowledge_worker_text_size_a_text_s_utf_8_bytes_once_json_escaped_without_the_quotes_so_sizes_add_up() {
    let samples = [
        "",
        "plain ascii",
        "quote \" and \\ backslash",
        "lines\n\r\ttabs\u{8}\u{c}",
        "\u{1}\u{1f} controls",
        "é · ≤ — 中文",
        "emoji 😀 and 𝄞",
    ];
    let by_unit = |units: &[u16]| (0..units.len()).map(|i| knowledge_worker_char_size(units, i)).sum::<usize>();
    for text in samples {
        assert_eq!(knowledge_worker_text_size(text), rt::json::stringify(text).len() - 2, "{text:?}");
        assert_eq!(by_unit(&rt::str16::units(text)), knowledge_worker_text_size(text), "{text:?}, unit by unit");
    }
    assert_eq!(knowledge_worker_text_size(&samples.concat()), samples.iter().map(|text| knowledge_worker_text_size(text)).sum::<usize>());
    // A lone surrogate, which no `str` holds, is written `\udXXX`: six bytes beside those of the text around it.
    for (before, lone, after) in [("lone ", vec![0xd800], " high"), ("lone ", vec![0xdc00], " low"), ("", vec![0xdc00, 0xd800], " reversed")] {
        let units = [rt::str16::units(before), lone.clone(), rt::str16::units(after)].concat();
        assert_eq!(by_unit(&units), before.len() + lone.len() * 6 + after.len());
    }
}

#[derive(Clone, Copy)]
struct Entry {
    id: &'static str,
    saved_at: &'static str,
}
impl KnowledgeMergeCandidate for Entry {
    fn id(&self) -> &str {
        self.id
    }
    fn saved_at(&self) -> &str {
        self.saved_at
    }
}

/// knowledgeMergeKeep: the oldest by savedAt instant; the same instant keeps the smaller id; an unreadable date counts as oldest
#[test]
fn knowledge_merge_keep_the_oldest_by_saved_at_instant_the_same_instant_keeps_the_smaller_id_an_unreadable_date_counts_as_oldest() {
    let keep = |entries: &[Entry]| knowledge_merge_keep(entries).map(|entry| entry.id);
    let a = Entry { id: "ke_bbbbbbbbbbbb", saved_at: "2026-10-01T10:00:00.000Z" };
    let b = Entry { id: "ke_aaaaaaaaaaaa", saved_at: "2026-10-20T10:00:00.000Z" };
    assert_eq!(keep(&[b, a]), Some("ke_bbbbbbbbbbbb"));
    assert_eq!(keep(&[a, b]), Some("ke_bbbbbbbbbbbb"));
    // 07:00Z: older than 10:00Z although it reads later as text.
    let offset = Entry { id: "ke_cccccccccccc", saved_at: "2026-10-01T12:00:00+05:00" };
    assert_eq!(keep(&[a, offset, b]), Some("ke_cccccccccccc"));
    let tie = Entry { id: "ke_aaaaaaaaaaaa", saved_at: a.saved_at };
    assert_eq!(keep(&[a, tie]), Some("ke_aaaaaaaaaaaa"));
    assert_eq!(keep(&[tie, a]), Some("ke_aaaaaaaaaaaa"));
    let undated = Entry { id: "ke_zzzzzzzzzzzz", saved_at: "" };
    assert_eq!(keep(&[a, undated]), Some("ke_zzzzzzzzzzzz"));
    assert_eq!(keep(&[]), None);
}
