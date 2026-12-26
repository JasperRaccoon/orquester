//! Port of apps/daemon/src/knowledge/search/excerpts.test.ts
use crate::knowledge::linking::fixtures::tiktok_guides::{GMAIL_PASSAGE, LONG_GUIDE, SHORT_GUIDE, SHORT_GUIDE_CONCEPTS};
use orq_knowledge_search_3::knowledge::search::excerpts::{
    EXCERPT_GAP, EXCERPT_OPENING_CHARS, Excerpt, ExcerptConcept, ExcerptQuery, PASSAGE_MAX_CHARS, PASSAGE_MIN_CHARS, relevant_excerpt, split_passages,
};
use rt::str16;
use std::borrow::Cow;

fn query() -> ExcerptQuery {
    let concepts = SHORT_GUIDE_CONCEPTS.iter().map(|c| ExcerptConcept { name: c.name.clone(), weight: 1.0 }).collect();
    ExcerptQuery { text: format!("{}\n{}", SHORT_GUIDE.title, SHORT_GUIDE.body), concepts, focus: Vec::new() }
}
/// `body.slice(start, end)`: the spans count UTF-16 units.
fn cut(body: &str, start: usize, end: usize) -> Cow<'_, str> {
    str16::slice(body, start as i64, end as i64)
}
fn about(text: &str) -> ExcerptQuery {
    ExcerptQuery { text: text.into(), ..Default::default() }
}
/// The excerpt's parts without the separators.
fn parts(text: &str) -> Vec<&str> {
    text.split(&format!("\n{EXCERPT_GAP}")).map(str::trim).filter(|part| !part.is_empty()).collect()
}

// splitPassages

/// cuts at lines, joins short ones with the next, cuts a long line at sentence ends; the passages cover the body in order
#[test]
fn passages_are_cut_at_lines_and_sentence_ends_and_cover_the_body() {
    let steps = [
        "Step 1: Reset",
        "Wipe the phone and take the SIM out. ".repeat(8).trim(),
        "Step 2: Region",
        "Short.",
        "x ".repeat(120).trim(),
    ]
    .join("\n\n");
    let spans = split_passages(&steps);
    // "Step 1: Reset" joins the paragraph after it; "Step 2: Region" joins "Short." and the last line.
    assert_eq!(spans.len(), 2);
    assert!(cut(&steps, spans[0].start, spans[0].end).starts_with("Step 1: Reset\n\nWipe the phone"));
    assert!(cut(&steps, spans[1].start, spans[1].end).starts_with("Step 2: Region\n\nShort."));

    let long = (0..40).map(|i| format!("Sentence number {i} says something about proxies.")).collect::<Vec<_>>().join(" ");
    let spans = split_passages(&long);
    assert!(spans.len() > 1);
    for span in spans {
        assert!(span.end - span.start <= PASSAGE_MAX_CHARS, "at most the max");
        assert!(cut(&long, span.start, span.end).ends_with('.'), "cut after a sentence end");
    }
    for body in [&steps, &long, &LONG_GUIDE.body] {
        let mut at = 0;
        for span in split_passages(body) {
            assert!(span.start >= at && span.end > span.start, "in order, not overlapping");
            assert_eq!(cut(body, at, span.start).trim(), "", "only whitespace between passages");
            at = span.end;
        }
        assert_eq!(str16::slice_from(body, at as i64).trim(), "");
    }
    // Short lines (step headings) never stand alone.
    assert!(split_passages(&LONG_GUIDE.body).iter().all(|span| span.end - span.start >= PASSAGE_MIN_CHARS), "no passage under the minimum");
}

// relevantExcerpt

/// leaves a body within the budget as it is
#[test]
fn a_body_within_the_budget_is_left_as_it_is() {
    let excerpt = relevant_excerpt(&format!("  {}\n", SHORT_GUIDE.body), &query(), 3_000);
    assert_eq!(excerpt, Excerpt { text: SHORT_GUIDE.body.clone(), excerpted: false, chars: str16::len(&SHORT_GUIDE.body) });
}

/// a long body: the opening, then the passages most relevant to the other entry (the Gmail passage deep inside), in document order, within the budget
#[test]
fn a_long_body_gives_its_opening_and_most_relevant_passages() {
    let budget = 3_000;
    let body = &LONG_GUIDE.body;
    assert!(body.find(GMAIL_PASSAGE).is_some_and(|at| str16::len(&body[..at]) > 4_000), "the key passage is deep inside");
    let excerpt = relevant_excerpt(body, &query(), budget);
    assert!(excerpt.excerpted);
    assert_eq!(excerpt.chars, str16::len(body));
    let text = &excerpt.text;
    assert!(text.contains(GMAIL_PASSAGE), "{text}");
    assert!(text.starts_with("Step-by-step phone setup for TikTok"), "the opening first");
    assert!(text.contains(&format!("\n{EXCERPT_GAP}\n")), "gaps are marked");
    assert!(text.ends_with(EXCERPT_GAP), "it stops before the body does");
    let pieces = parts(text);
    assert!(pieces.iter().map(|part| str16::len(part)).sum::<usize>() <= budget, "within the budget");
    let mut at = None;
    for part in pieces {
        let found = body.find(part);
        assert!(found > at, "verbatim, in document order");
        at = found;
    }
    // Filler that shares nothing particular with the other entry is left out.
    assert!(!text.contains("Daily routine, part 6"));
    assert_eq!(relevant_excerpt(body, &query(), budget), excerpt, "deterministic");
}

/// nothing in common with the other entry: only the opening, about its length
#[test]
fn nothing_in_common_gives_only_the_opening() {
    let text = relevant_excerpt(&LONG_GUIDE.body, &about("zzz qqq"), 3_000).text;
    assert_eq!(parts(&text).len(), 1);
    assert!(str16::len(parts(&text)[0]) <= EXCERPT_OPENING_CHARS, "{text}");
    assert!(text.starts_with("Step-by-step phone setup") && text.ends_with(EXCERPT_GAP));
}

/// passages naming a focus concept come first, even when other passages share more words
#[test]
fn passages_naming_a_focus_concept_come_first() {
    let mut lines = vec!["Opening line of a long note.".to_owned()];
    let proxy = |i| format!("Proxy settings {i}: socks5 address port user password iproyal shadowrocket fraud score low risk, all the steps again.");
    lines.extend((0..30).map(proxy));
    lines.push("Late remark: keep location services off on every device you own.".to_owned());
    let body = lines.join("\n");
    let other = "set up socks5 proxy address port user password at iproyal in shadowrocket, check the fraud score reads low risk";
    let plain = relevant_excerpt(&body, &about(other), 600);
    assert!(!plain.text.contains("Late remark"));
    let focused = relevant_excerpt(&body, &ExcerptQuery { focus: vec!["Location services off".into()], ..about(other) }, 600).text;
    assert!(focused.contains("Late remark: keep location services off"), "{focused}");
    assert!(focused.starts_with("Opening line"));
}

/// a word or concept already shown counts less again: the excerpts cover different points
#[test]
fn a_word_already_shown_counts_less_again() {
    let pad = |line: &str| {
        let fill = "Nothing in this sentence is about the other guide at all, it only fills the line to length.";
        format!("{line} {}", fill.repeat(2))
    };
    let proxy = |letter: &str| {
        pad(&format!("Proxy note {letter}: an isp proxy from iproyal over socks5, with its fraud score read on ipqualityscore and scamalytics."))
    };
    let filler = |i: usize| pad(&format!("Filler {i}."));
    let mut lines = vec![pad("Opening line of a long note.")];
    lines.extend((0..8).map(filler));
    lines.push(proxy("a"));
    lines.extend((8..12).map(filler));
    lines.extend([proxy("b"), pad("Email note: pick Gmail, an outlook email gets flagged."), proxy("c")]);
    lines.extend((12..18).map(filler));
    let body = lines.join("\n");
    // The opening and two passages fit: one proxy note (the most words in common), then the email note rather than a second proxy note saying the same again.
    let budget = str16::len(&lines[0]) + 2 * str16::len(&proxy("a")) + 10;
    let text = relevant_excerpt(&body, &about(&SHORT_GUIDE.body), budget).text;
    assert_eq!(text.matches("Proxy note").count(), 1, "{text}");
    assert!(text.contains("Email note: pick Gmail"), "{text}");
}
