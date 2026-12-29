//! Port of packages/api/src/knowledge.test.ts
use super::*;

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
struct Dated {
    id: &'static str,
    saved_at: &'static str,
}
impl KnowledgeMergeCandidate for Dated {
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
    let keep = |entries: &[Dated]| knowledge_merge_keep(entries).map(|entry| entry.id);
    let a = Dated { id: "ke_bbbbbbbbbbbb", saved_at: "2026-10-01T10:00:00.000Z" };
    let b = Dated { id: "ke_aaaaaaaaaaaa", saved_at: "2026-10-20T10:00:00.000Z" };
    assert_eq!(keep(&[b, a]), Some("ke_bbbbbbbbbbbb"));
    assert_eq!(keep(&[a, b]), Some("ke_bbbbbbbbbbbb"));
    // 07:00Z: older than 10:00Z although it reads later as text.
    let offset = Dated { id: "ke_cccccccccccc", saved_at: "2026-10-01T12:00:00+05:00" };
    assert_eq!(keep(&[a, offset, b]), Some("ke_cccccccccccc"));
    let tie = Dated { id: "ke_aaaaaaaaaaaa", saved_at: a.saved_at };
    assert_eq!(keep(&[a, tie]), Some("ke_aaaaaaaaaaaa"));
    assert_eq!(keep(&[tie, a]), Some("ke_aaaaaaaaaaaa"));
    let undated = Dated { id: "ke_zzzzzzzzzzzz", saved_at: "" };
    assert_eq!(keep(&[a, undated]), Some("ke_zzzzzzzzzzzz"));
    assert_eq!(keep(&[]), None);
}

/// Not in the TS suite: an agent host may be older than the daemon it asks, and TS only casts the answers.
#[test]
fn an_answer_keeps_what_it_can_read_beside_odd_and_unknown_values() {
    let search: KnowledgeSearchResponse = rt::json::parse_as(
        r#"{"hits":[
            {"kind":"entry","score":0.5,"entry":{"id":"ke_1","title":"One","author":7,"linkState":"later","snippet":null},"match":{"band":"strong","via":["keyword","later"]}},
            {"kind":"later","score":1},
            {"kind":"concept","score":null,"concept":{"id":"c1","name":"C"}}
        ],"searched":["kc_1",2],"total":"3","nextCursor":null}"#,
    )
    .unwrap();
    let [KnowledgeSearchHit::Entry(entry), KnowledgeSearchHit::Concept(concept)] = search.hits.as_slice() else { panic!("{:?}", search.hits) };
    assert_eq!((entry.entry.id.as_str(), entry.entry.title.as_str(), &entry.entry.author, entry.entry.snippet.as_str()), ("ke_1", "One", &None, ""));
    let found = entry.r#match.as_ref().unwrap();
    assert_eq!((found.band, found.via.as_slice()), (KnowledgeMatchBand::Strong, &[KnowledgeMatchSignal::Keyword][..]));
    assert_eq!((concept.score, concept.concept.name.as_str()), (0.0, "C"));
    assert_eq!((search.searched, search.total, search.next_cursor), (vec!["kc_1".to_owned()], None, Some(None)));

    let item: KnowledgeItemResponse = rt::json::parse_as(
        r#"{"kind":"entry","entry":{"entry":{"id":"ke_1","body":"text"},"similar":[{"entry":{"id":"ke_2"},"reasons":[{"kind":"later"},{"kind":"contradicts","pairs":null},{"kind":"concepts","shared":2}]}]},"graphId":1}"#,
    )
    .unwrap();
    let KnowledgeItem::Entry { entry } = item.item else { panic!("not an entry") };
    assert_eq!((entry.entry.body.as_str(), item.graph_id), ("text", None));
    assert_eq!(
        entry.similar.unwrap()[0].reasons,
        [
            KnowledgeRelatedReason::Contradicts { source: KnowledgeContradictionSource::Graph, pairs: vec![], note: None },
            KnowledgeRelatedReason::Concepts { concepts: vec![], shared: 2, distinctive: None },
        ]
    );

    let next: KnowledgeWorkerNextResponse = rt::json::parse_as(r#"{"kind":"done","reason":"later"}"#).unwrap();
    assert_eq!(next, KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::RunFinished });
    let refused: KnowledgeWorkerSubmitResponse = rt::json::parse_as(r#"{"error":"again"}"#).unwrap();
    assert_eq!(refused, KnowledgeWorkerSubmitResponse::Refused { error: "again".into() });
}

/// Not in the TS suite: the file name, the citation and the lists the daemon writes with these.
#[test]
fn file_names_citations_and_filter_lists_are_cut_and_escaped_as_the_ts_ones() {
    assert_eq!(knowledge_graph_file_name(" ..a/b\u{1}\n c?? "), "a b c.orquester-graph.zip");
    assert_eq!(knowledge_graph_file_name("..."), "graph.orquester-graph.zip");
    assert_eq!(knowledge_graph_file_name(&format!("{} b", "x".repeat(79))), format!("{}.orquester-graph.zip", "x".repeat(79)));

    fn entry<'a>(title: &'a str, author: Option<&'a str>, handle: Option<&'a str>) -> KnowledgeCitationEntry<'a> {
        KnowledgeCitationEntry { id: "ke_abcdefghijkl", title, author, handle }
    }
    assert_eq!(knowledge_citation(entry("A  [b]\n\\", Some("Om"), Some(""))), "[A \\[b\\] \\\\ · Om](orquester-knowledge:entry/ke_abcdefghijkl)");
    assert_eq!(knowledge_citation(entry(" ", Some("Om"), Some("om"))), "[ke_abcdefghijkl · @om](orquester-knowledge:entry/ke_abcdefghijkl)");
    let label = |title: &str| knowledge_citation(entry(title, None, None)).split(']').next().unwrap().to_owned();
    assert_eq!(label(&"é".repeat(80)), format!("[{}", "é".repeat(80)));
    assert_eq!(label(&"é".repeat(81)), format!("[{}…", "é".repeat(79)));
    assert_eq!(parse_knowledge_citation_href("orquester-knowledge:entry/ke_abcdefghijkl").as_deref(), Some("ke_abcdefghijkl"));
    assert_eq!(parse_knowledge_citation_href("orquester-knowledge:entry/ke_abcdefghijkl\n"), None);

    assert_eq!(encode_knowledge_filter_list(&["a", "b"]).as_deref(), Some("a,b"));
    assert_eq!(encode_knowledge_filter_list(&["Smith, John"]).as_deref(), Some(r#"["Smith, John"]"#));
    assert_eq!(encode_knowledge_filter_list(&[" [x"]).as_deref(), Some(r#"[" [x"]"#));
    assert_eq!(encode_knowledge_filter_list::<&str>(&[]), None);
}

/// knowledgeCitation: a long title is cut before an emoji, never through it
#[test]
fn knowledge_citation_cuts_a_long_title_before_an_emoji() {
    let cited = |title: &str| knowledge_citation(KnowledgeCitationEntry { id: "ke_abcdefghijkl", title, ..Default::default() });
    let x = |count: usize| "x".repeat(count);
    assert_eq!(cited(&format!("{}😀 more", x(78))), format!("[{}…](orquester-knowledge:entry/ke_abcdefghijkl)", x(78)));
    assert_eq!(cited(&format!("{}😀 more", x(77))), format!("[{}😀…](orquester-knowledge:entry/ke_abcdefghijkl)", x(77)));
}

/// Not in the TS suite: a legacy account id's policy, and back.
#[test]
fn a_legacy_account_id_means_a_fixed_order_and_none_the_least_used() {
    let ids = ["a", "b"];
    let fixed = knowledge_legacy_account_policy(Some("b"), &ids);
    assert_eq!((fixed.strategy, fixed.accounts.clone(), fixed.include_system), (AccountPolicyStrategy::Fixed, Some(vec!["b".to_owned(), "a".to_owned()]), false));
    assert_eq!(knowledge_legacy_account_id(&fixed), Some("b"));
    assert!(knowledge_legacy_account_policy(Some("system"), &ids).include_system);
    let automatic = knowledge_legacy_account_policy(None, &ids);
    assert_eq!((automatic.include_system, knowledge_legacy_account_id(&automatic)), (false, None));
    assert!(knowledge_legacy_account_policy::<&str>(None, &[]).include_system);
}
