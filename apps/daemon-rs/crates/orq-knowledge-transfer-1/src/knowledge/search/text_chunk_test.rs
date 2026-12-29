//! Port of apps/daemon/src/knowledge/search/text.chunk.test.ts
//!
//! The chunker: word windows with overlap, capped by an estimate of multilingual-e5-small tokens so token-dense text is
//! never truncated by the model; spans are body offsets that cover the whole body. (The real tokenizer's counts are checked in
//! embedder.model.test.ts when the model is installed.)
use super::{EmbeddingHeaderFields, TextSpan, best_snippet, chunk_body, embedding_header};
use rt::{json, str16};
use serde_json::{Value, json};

fn is_space(unit: u16) -> bool {
    char::from_u32(unit.into()).is_some_and(str16::is_whitespace)
}

/// Every span is a non-empty, in-order slice that starts and ends on a non-space; together they cover every non-space character.
fn assert_spans(body: &str, spans: &[TextSpan]) {
    assert!(!spans.is_empty());
    let units = str16::units(body);
    let mut covered = vec![false; units.len()];
    let mut previous: Option<TextSpan> = None;
    for span in spans {
        assert!(span.end <= units.len() && span.start < span.end, "{span:?}");
        let (first, last) = (units[span.start], units[span.end - 1]);
        assert!(!is_space(first) && !is_space(last), "span {span:?} starts or ends on a space");
        // A span never starts or ends inside a surrogate pair.
        assert!(!(0xdc00..=0xdfff).contains(&first) && !(0xd800..=0xdbff).contains(&last), "{span:?}");
        if let Some(previous) = previous {
            assert!(span.start > previous.start, "spans move forward");
            let gap = units[previous.end..].iter().take_while(|unit| is_space(**unit)).count();
            assert!(span.start <= previous.end + gap, "no gap between spans");
        }
        covered[span.start..span.end].fill(true);
        previous = Some(*span);
    }
    for (index, unit) in units.iter().enumerate() {
        assert!(is_space(*unit) || covered[index], "character {index} is in no span");
    }
}

#[test]
fn a_short_body_is_one_span_over_the_whole_body_as_before() {
    assert_eq!(chunk_body("  Annual billing with a discount lifts cash flow.  "), [TextSpan { start: 0, end: 51 }]);
    assert_eq!(chunk_body(""), [TextSpan { start: 0, end: 0 }]);
}

#[test]
fn overlapping_prose_windows_cover_the_whole_body_in_order() {
    let vocabulary: Vec<&str> =
        "paywalls convert better when the annual plan shows its saving; las páginas de destino convierten mejor con pruebas sociales".split(' ').collect();
    let body: String = (0..500).map(|i| format!("{}{}", vocabulary[(i * 7) % vocabulary.len()], if i % 25 == 24 { "\n\n" } else { " " })).collect();
    let spans = chunk_body(&body);
    assert_spans(&body, &spans);
    assert!(spans.len() > 1);
    assert_eq!(spans[0].start, 0);
    let last = spans.last().unwrap();
    assert_eq!(str16::slice(&body, last.start as i64, last.end as i64).split_whitespace().last(), body.split_whitespace().last());
    for pair in spans.windows(2) {
        assert!(pair[1].start < pair[0].end, "adjacent windows share body text");
    }
}

#[test]
fn token_dense_json_code_and_urls_are_split_without_losing_body_text() {
    let records: Vec<Value> = (0..60)
        .map(|i| json!({ "id": format!("ke_{}", rt::num::to_string_radix(f64::from(i), 36)), "score": rt::json::number(f64::from(i) / 7.0), "tags": ["seo", "ads"] }))
        .collect();
    let json = json::stringify_pretty(&records, 1);
    let code = (0..30)
        .map(|i| format!("const value{i} = items.filter((x) => x.id !== {i}).map((x) => ({{ ...x, rank: x.rank * 2 }}));"))
        .collect::<Vec<_>>()
        .join("\n");
    let urls = (0..20)
        .map(|i| format!("https://example.com/blog/{i}/post?utm_source=tiktok&utm_campaign=q{}#h{i}", i % 4))
        .collect::<Vec<_>>()
        .join(" ");
    for body in [json, code, urls] {
        let spans = chunk_body(&body);
        assert!(spans.len() > 1);
        assert_spans(&body, &spans);
    }
}

#[test]
fn spaceless_text_mixed_prose_and_emoji_are_split_without_gaps_or_broken_surrogate_pairs() {
    let minified = json::stringify(&(0..100).map(|i| json!({ "id": i, "v": format!("x{i}") })).collect::<Vec<_>>());
    let bytes: Vec<u8> = (0..3_000_u64).map(|i| (i * 2_654_435_761 % 256) as u8).collect();
    let base64 = rt::base64::encode(&bytes);
    let cjk = "付费墙测试显示年度订阅的转化率更高。我们在抖音上投放广告，并优化了落地页。".repeat(20);
    let emoji = "🚀🔥💯🎉👉🙏✨😂".repeat(70);
    let mixed = format!("Intro sentence about paywalls. {base64} And a closing sentence about landing pages.");
    for body in [minified, mixed, cjk, emoji] {
        let spans = chunk_body(&body);
        assert!(spans.len() > 1, "{}…: {} span(s)", str16::slice(&body, 0, 20), spans.len());
        assert_spans(&body, &spans);
    }
}

#[test]
fn context_headers_retain_title_byline_and_kind_without_splitting_unicode() {
    let header = |title: &str, author: Option<&str>, handle: Option<&str>, kind: &str| embedding_header(EmbeddingHeaderFields { title, author, handle, kind });
    let plain = header("Cloudflare case study", Some("Kevin"), Some("@kev"), "note");
    for context in ["Cloudflare case study", "Kevin", "@kev", "note"] {
        assert!(plain.contains(context), "{context}");
    }
    assert!(!plain.contains("@@"));
    let title = "付费墙测试显示年度订阅的转化率更高我们在抖音上投放广告并优化了落地页".repeat(7);
    let author = "María José Fernández de la Cruz y Montenegro, Growth Lead at Example Corporation International ".repeat(2);
    let long = header(&title, Some(&author), Some("mariajose_growth"), "article");
    assert!(long.starts_with(&*str16::slice(&title, 0, 20)), "long titles retain their opening");
    assert!(long.contains("María José Fernández"), "long bylines retain identifying context");
    assert!(long.contains("article"));
    assert!(str16::len(&long) < str16::len(&title) + str16::len(&author), "long context is bounded");
    let emoji = header(&"🚀".repeat(400), None, None, "note");
    assert!(emoji.starts_with('🚀') && emoji.contains("note"));
    assert!(!emoji.contains('\u{fffd}'), "a half of a surrogate pair");
}

#[test]
fn a_long_snippet_is_never_cut_inside_an_emoji() {
    assert_eq!(best_snippet(&"🚀".repeat(200), &[], None, None), format!("{}…", "🚀".repeat(119)));
}
