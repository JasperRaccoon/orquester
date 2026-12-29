//! Port of packages/api/src/agent-chat/history-cursor.test.ts
use super::*;
use rt::base64::{decode, encode, encode_url};
use serde_json::json;

const THREAD: &str = "5f3c9a2e-1b7d-4c1e-9f00-6a2b3c4d5e6f";

fn cursor() -> HistoryCursor {
    HistoryCursor {
        thread_id: THREAD.into(),
        before_anchor_at: "2026-09-23T10:11:12.345Z".into(),
        before_turn_id: "turn_01J8Z3".into(),
        before_seq: None,
    }
}

/// base64url of a JSON value.
fn wire(value: Value) -> String {
    encode_url(json::stringify(&value))
}

/// the encoding is base64url of JSON {t, a, i}, unpadded
#[test]
fn the_encoding_is_unpadded_base64url_of_json() {
    let encoded = encode_history_cursor(&cursor());
    assert!(rt::re!(r"^[A-Za-z0-9_-]+$").test(&encoded), "safe in a query string as-is");
    assert_eq!(
        String::from_utf8(decode(&encoded)).unwrap(),
        format!(r#"{{"t":"{THREAD}","a":"2026-09-23T10:11:12.345Z","i":"turn_01J8Z3"}}"#)
    );
}

/// non-ASCII ids survive the round trip (UTF-8, not Latin-1)
#[test]
fn non_ascii_ids_survive_the_round_trip() {
    let unicode = HistoryCursor {
        thread_id: "thread-ñ-🙂".into(),
        before_anchor_at: "2026-09-23T00:00:00.000Z".into(),
        before_turn_id: "turn/ü?&=+".into(),
        before_seq: None,
    };
    let encoded = encode_history_cursor(&unicode);
    assert!(rt::re!(r"^[A-Za-z0-9_-]+$").test(&encoded));
    assert_eq!(decode_history_cursor(&encoded, "thread-ñ-🙂"), Some(unicode));
}

/// a cursor minted for another thread decodes to null
#[test]
fn a_cursor_of_another_thread_decodes_to_none() {
    assert_eq!(decode_history_cursor(&encode_history_cursor(&cursor()), "another-thread"), None);
}

/// anything malformed decodes to null and never throws
///
/// TS also passes values that are no string (an array, null, undefined, a number): the signature takes only a string.
#[test]
fn anything_malformed_decodes_to_none() {
    let at = "2026-09-23T00:00:00.000Z";
    let malformed: Vec<String> = vec![
        "".into(),
        "!!!".into(),
        "a".into(),
        "abcde".into(),
        "%7B%7D".into(),
        "e30=".into(),
        encode_url("not json"),
        encode_url("[]"),
        encode_url("null"),
        encode_url("42"),
        encode_url("\"text\""),
        wire(json!({"t": THREAD, "a": at})),
        wire(json!({"t": THREAD, "i": "turn"})),
        wire(json!({"a": at, "i": "turn"})),
        wire(json!({"t": THREAD, "a": 42, "i": "turn"})),
        wire(json!({"t": THREAD, "a": at, "i": null})),
        wire(json!({"t": THREAD, "a": "", "i": "turn"})),
        wire(json!({"t": THREAD, "a": at, "i": ""})),
        // Invalid UTF-8 inside otherwise valid base64url.
        encode_url([0x7b, 0xff, 0xfe, 0x7d]),
    ];
    for value in malformed {
        assert_eq!(decode_history_cursor(&value, THREAD), None, "expected none for {value:?}");
    }
}

/// standard base64 (with + / and padding) is not base64url
#[test]
fn standard_base64_is_not_base64url() {
    // `?` and `>` encode to `/` and `+` in standard base64.
    let standard = encode(json::stringify(&json!({"t": THREAD, "a": "2026-09-23T00:00:00.000Z", "i": "??>>"})));
    assert!(rt::re!(r"[+/=]").test(&standard), "the fixture really uses the standard alphabet");
    assert_eq!(decode_history_cursor(&standard, THREAD), None);
}

/// fields beyond {t, a, i, s} are ignored, so a later field cannot break an old host
#[test]
fn fields_beyond_the_known_ones_are_ignored() {
    let cursor = cursor();
    let extended = wire(json!({"t": THREAD, "a": cursor.before_anchor_at, "i": cursor.before_turn_id, "v": 2}));
    assert_eq!(decode_history_cursor(&extended, THREAD), Some(cursor));
}

/// a cursor may carry a sequence bound inside its turn, and a bad one is rejected
#[test]
fn a_cursor_may_carry_a_sequence_bound() {
    let plain = HistoryCursor {
        thread_id: "t1".into(),
        before_anchor_at: "2026-09-23T00:00:00.000Z".into(),
        before_turn_id: "turn-9".into(),
        before_seq: None,
    };
    let bound = HistoryCursor { before_seq: Some(4210), ..plain.clone() };
    assert_eq!(decode_history_cursor(&encode_history_cursor(&bound), "t1"), Some(bound));
    assert_eq!(decode_history_cursor(&encode_history_cursor(&plain), "t1"), Some(plain), "no bound → no key");
    assert_eq!(decode_history_cursor(&wire(json!({"t": "t1", "a": "x", "i": "y", "s": -1})), "t1"), None);
    assert_eq!(decode_history_cursor(&wire(json!({"t": "t1", "a": "x", "i": "y", "s": 1.5})), "t1"), None);
}

/// Not in TS's suite: `TextDecoder` drops a byte order mark, `atob` takes stray low bits; a null or zero bound is no cursor.
#[test]
fn a_cursor_is_read_as_text_decoder_and_atob_read_it() {
    let text = json::stringify(&json!({"t": THREAD, "a": cursor().before_anchor_at, "i": cursor().before_turn_id}));
    assert_eq!(decode_history_cursor(&encode_url(format!("\u{feff}{text}")), THREAD), Some(cursor()));
    assert_eq!(decode_history_cursor(&encode_url(format!("\u{feff}\u{feff}{text}")), THREAD), None);
    // `{…} ` ends in two bytes of a triple, whose last character has two bits no byte takes.
    let spaced = format!("{text}{}", " ".repeat((4 - text.len() % 3) % 3 + 1));
    let mut encoded = encode_url(&spaced);
    assert_eq!(encoded.len() % 4, 3, "{encoded}");
    assert_eq!(encoded.pop(), Some('A'));
    encoded.push('B');
    assert_eq!(decode_history_cursor(&encoded, THREAD), Some(cursor()));
    assert_eq!(decode_history_cursor(&wire(json!({"t": "t1", "a": "x", "i": "y", "s": null})), "t1"), None);
    assert_eq!(decode_history_cursor(&wire(json!({"t": "t1", "a": "x", "i": "y", "s": 0})), "t1"), None);
}
