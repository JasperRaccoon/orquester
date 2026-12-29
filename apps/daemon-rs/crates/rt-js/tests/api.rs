//! What has no counterpart to record in Node: serde helpers, borrowed views, and the parts that are random.
use rt_js::json::{self, RawValue, parse, parse_as, stringify};
use rt_js::regex::Regex;
use rt_js::{crypto, date, num, re, serde_ext, sort, str16, url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: String,
    #[serde(with = "serde_ext::int")]
    created_at: i64,
    #[serde(default, with = "serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    limit: Option<i64>,
    #[serde(default, with = "serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    parent: Option<Option<String>>,
    #[serde(default, deserialize_with = "serde_ext::lenient")]
    title: Option<String>,
    #[serde(default, deserialize_with = "serde_ext::lenient_vec")]
    tags: Vec<String>,
    #[serde(deserialize_with = "serde_ext::required_nullable")]
    owner: Option<String>,
    #[serde(default, skip_serializing_if = "serde_ext::is_false")]
    pinned: bool,
    kind: Kind,
    #[serde(flatten)]
    rest: json::Map<String, Value>,
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum Kind {
    Plain,
    WithSize { size: f64 },
}

/// A list where TS reads an object has none of its fields; serde alone would take them from it in order.
#[test]
fn a_list_in_the_place_of_an_object_is_the_wrong_shape() {
    #[derive(Debug, Default, PartialEq, Deserialize)]
    struct Span {
        #[serde(default)]
        start: i64,
    }
    #[derive(Debug, Default, PartialEq, Deserialize)]
    struct Read {
        #[serde(default, deserialize_with = "serde_ext::lenient")]
        one: Option<Span>,
        #[serde(default, deserialize_with = "serde_ext::lenient")]
        boxed: Option<Box<Span>>,
        #[serde(default, deserialize_with = "serde_ext::lenient_vec")]
        list: Vec<Span>,
        #[serde(default, deserialize_with = "serde_ext::lenient_nullable")]
        nullable: Option<Option<Span>>,
    }
    let read: Read = parse_as(r#"{"one":[7],"boxed":[7],"list":[[7],{"start":2}],"nullable":[7]}"#).unwrap();
    assert_eq!(read, Read { list: vec![Span { start: 2 }], ..Default::default() });
    let read: Read = parse_as(r#"{"one":{"start":1},"boxed":{"start":3},"nullable":null}"#).unwrap();
    assert_eq!(read, Read { one: Some(Span { start: 1 }), boxed: Some(Box::new(Span { start: 3 })), list: vec![], nullable: Some(None) });
}

#[test]
fn typed_records_read_and_write_as_the_ts_ones() {
    let text = r#"{"id":"a","createdAt":1e3,"parent":null,"title":7,"tags":["x",1,"y"],"owner":null,"kind":{"type":"with-size","size":2},"zeta":1,"alpha":[1.5]}"#;
    let r: Record = parse_as(text).unwrap();
    assert_eq!((r.created_at, r.limit, &r.parent, &r.title), (1000, None, &Some(None), &None));
    assert_eq!(r.tags, ["x", "y"]);
    assert_eq!(r.kind, Kind::WithSize { size: 2.0 });
    assert_eq!(stringify(&r), r#"{"id":"a","createdAt":1000,"parent":null,"title":null,"tags":["x","y"],"owner":null,"kind":{"type":"with-size","size":2},"zeta":1,"alpha":[1.5]}"#);
    let absent: Record = parse_as(r#"{"id":"a","createdAt":5,"limit":3,"owner":"me","kind":{"type":"plain"}}"#).unwrap();
    assert_eq!((absent.parent, absent.limit), (None, Some(3)));
    assert!(parse_as::<Record>(r#"{"id":"a","createdAt":5,"kind":{"type":"plain"}}"#).is_err(), "owner has to be there");
    assert!(parse_as::<Record>(r#"{"id":"a","createdAt":5.5,"owner":null,"kind":{"type":"plain"}}"#).is_err());
    for huge in ["1e19", "1e30"] {
        let record: Record = parse_as(&format!(r#"{{"id":"a","createdAt":{huge},"owner":null,"kind":{{"type":"plain"}}}}"#)).unwrap();
        assert_eq!(record.created_at, i64::MAX, "a whole number past i64 loses no record");
    }
}

#[test]
fn a_present_null_is_not_an_absent_key() {
    #[derive(Serialize, Deserialize)]
    struct A {
        #[serde(default, deserialize_with = "serde_ext::present", skip_serializing_if = "Option::is_none")]
        detail: Option<Value>,
    }
    for (text, detail) in [("{}", None), (r#"{"detail":null}"#, Some(Value::Null)), (r#"{"detail":[1]}"#, Some(json!([1])))] {
        let a: A = parse_as(text).unwrap();
        assert_eq!((stringify(&a).as_str(), &a.detail), (text, &detail));
    }
}

/// What a struct could not read, or reads as a default, is written back as it was read, until that very part changes.
#[test]
fn a_struct_is_written_back_with_what_it_could_not_read() {
    #[derive(Serialize, Deserialize)]
    struct Part {
        #[serde(default)]
        n: i64,
    }
    #[derive(Serialize, Deserialize)]
    struct Whole {
        #[serde(default, deserialize_with = "serde_ext::lenient", skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default)]
        open: bool,
        parts: Vec<Part>,
    }
    let known = json!({ "title": "T", "open": true, "parts": [{ "n": 1 }] });
    let read: Whole = rt_js::json::from_ref(&known).unwrap();
    assert_eq!(serde_ext::AsRead::of(known, &read), None);

    let raw = json!({ "title": 5, "later": 1, "parts": [{ "n": 1, "m": 2 }, { "m": 3 }] });
    let mut now: Whole = rt_js::json::from_ref(&raw).unwrap();
    let read = serde_ext::AsRead::of(raw.clone(), &now).unwrap();
    let written = |now: &Whole| read.restore(rt_js::json::to_value(now));
    assert_eq!(written(&now), raw);
    now.open = true;
    now.parts[0].n = 7;
    now.parts.push(Part { n: 9 });
    assert_eq!(written(&now), json!({ "title": 5, "later": 1, "parts": [{ "n": 7 }, { "m": 3 }, { "n": 9 }], "open": true }));
    now.title = Some("U".into());
    now.parts.clear();
    now.title = None;
    let cut = read.cut(|whole| {
        whole.as_object_mut().unwrap().shift_remove("title");
    });
    assert_eq!(cut.restore(rt_js::json::to_value(&now)), json!({ "later": 1, "parts": [], "open": true }));
    now.title = Some("U".into());
    assert_eq!(written(&now), json!({ "title": "U", "later": 1, "parts": [], "open": true }));
}

#[test]
fn a_repeated_key_keeps_its_last_value() {
    #[derive(Deserialize)]
    struct A {
        a: i64,
    }
    assert_eq!(parse_as::<A>(r#"{"a":1,"a":2}"#).unwrap().a, 2);
    assert_eq!(parse(r#"{"b":1,"a":1,"b":2}"#).unwrap().to_string(), r#"{"b":2,"a":1}"#);
}

#[test]
fn raw_values_pass_through_untouched() {
    #[derive(Serialize, Deserialize)]
    struct Frame {
        method: String,
        params: Box<RawValue>,
    }
    let text = r#"{"method":"m","params":{"b": 1.0,"1":[ ]}}"#;
    let frame: Frame = parse_as(text).unwrap();
    assert_eq!(frame.params.get(), r#"{"b": 1.0,"1":[ ]}"#);
    assert_eq!(stringify(&frame), text);
}

#[test]
fn json_errors_are_v8s() {
    let message = |t: &str| parse(t).unwrap_err().to_string();
    assert_eq!(message("{\"a\":}"), "SyntaxError: Unexpected token '}', \"{\"a\":}\" is not valid JSON");
    assert_eq!(parse_as::<Record>("{").unwrap_err().message(), "Expected property name or '}' in JSON at position 1 (line 1 column 2)");
    let deep = |n: usize| "{\"a\":[".repeat(n) + &"]}".repeat(n);
    let fine = parse_as::<Value>(&deep(250)).unwrap();
    assert_eq!(parse(&stringify(&fine)).unwrap(), fine);
    assert_eq!(message(&deep(50_000)), "RangeError: Maximum call stack size exceeded");
    assert!(parse_as::<Value>(&deep(50_000)).is_err() && message(&"[".repeat(50_000)).starts_with("RangeError"));
}

#[test]
fn json_helpers() {
    let v = json!({ "a": { "b": [1, "x", null] }, "n": 2.0, "s": "", "t": true });
    assert_eq!(json::get(&v, &["a", "b"]).map(Value::is_array), Some(true));
    assert_eq!((json::get_int(&v, &["n"]), json::get_str(&v, &["s"]), json::get_bool(&v, &["t"])), (Some(2), Some(""), Some(true)));
    assert_eq!(json::get(&v, &["a", "x", "y"]), None);
    assert!(!json::truthy(&v["s"]) && json::truthy(&v["a"]) && !json::truthy_opt(None));
    assert!(json::deep_equal(&json!({ "a": 1, "b": 2 }), &json!({ "b": 2.0, "a": 1 })));
    let mut map = json!({ "a": 1, "b": 2, "c": 3 }).as_object().cloned().unwrap();
    json::spread(&mut map, &json!({ "b": 9, "d": 4 }));
    json::spread(&mut map, &Value::Null);
    json::set(&mut map, "c", 5);
    json::set_text(&mut map, "e", Some("text"));
    json::set_text(&mut map, "f", Some(""));
    json::set_text(&mut map, "f", None);
    assert_eq!(json::delete(&mut map, "a"), Some(json!(1)));
    // `delete` keeps the order of the rest, and a value written again keeps its place.
    assert_eq!(stringify(&map), r#"{"b":9,"c":5,"d":4,"e":"text"}"#);
    assert_eq!(json::object_of(&map), map);
    assert!(json::object_of("text").is_empty());
    assert_eq!(json::string(&json!([1, null, "x", [2]])), "1,,x,2");
}

#[test]
fn regex_positions() {
    let digits = re!(r"(?<n>\d+)", "g");
    let text = "é1 😀22";
    let last = digits.match_all(text).last().unwrap();
    assert_eq!((last.index(), last.last_index(), &text[last.range()], last.name("n")), (5, 7, "22", Some("22")));
    assert_eq!((digits.exec_from(text, 3).unwrap().index(), digits.exec_from(text, 99).is_none()), (5, true));
    assert_eq!(digits.exec_from(text, last.end()).map(|m| m.index()), None);
    let sticky = re!(r"\d", "y");
    assert!(sticky.exec("a1").is_none() && sticky.exec_from("a1", 1).is_some());
    let cut = re!("^.{2}").exec("a😀").unwrap();
    assert_eq!((cut.text(), cut.whole(0).unwrap().as_ref(), cut.last_index()), ("a", "a\u{FFFD}", 2));
}

/// A loop over a character no ASCII text can hold still matches nothing of it.
#[test]
fn regex_wide_character_loops_on_ascii_text() {
    for pattern in [r"^\uFEFF?\s*<!doctype[^>]*>", r"^\uFEFF*<", r"^…{0,2}<", r"^\u0100??<"] {
        for text in ["<!DOCTYPE html>x", "<!DOCTYPE html>é"] {
            assert_eq!(Regex::new(pattern, "i").unwrap().exec(text).map(|m| m.index()), Some(0), "{pattern} {text}");
        }
    }
    assert!(!Regex::new(r"^\uFEFF+<", "").unwrap().test("<"));
}

/// Unicode 17 took the symbols that never became emoji out of `\p{Extended_Pictographic}`; answers of Node 24.
#[test]
fn regex_pictographic_is_unicode_17s() {
    for (text, expected) in [("★", false), ("♪", false), ("☃", true), ("©", true), ("🦝", true), ("a", false)] {
        for (pattern, flags) in [(r"^\p{Extended_Pictographic}$", "u"), (r"^[\p{ExtPict}_]$", "u"), (r"^[\p{ExtPict}_]$", "iu")] {
            assert_eq!(Regex::new(pattern, flags).unwrap().test(text), expected, "/{pattern}/{flags} {text}");
        }
        for (pattern, flags) in [(r"^\P{ExtPict}$", "u"), (r"^[^\p{ExtPict}]$", "u"), (r"^[\P{ExtPict}]$", "iu")] {
            assert_eq!(Regex::new(pattern, flags).unwrap().test(text), !expected, "/{pattern}/{flags} {text}");
        }
    }
}

#[test]
fn regex_replacements() {
    let re = Regex::new("(?<k>a)(x)?", "g").unwrap();
    assert_eq!(re.replace("bab", "[$<k>|$1|$2|$3|$$|$`|$']"), "b[a|a||$3|$|b|b]b");
    assert_eq!(re.replace_with("a-a", |m| m.index().to_string()), "0-2");
    // The first alternative's name, or the second's: whichever took part.
    let either = Regex::new(r"(?<q>a)|(?<q>b)", "g").unwrap();
    assert_eq!(either.match_all("ab").map(|m| m.name("q").unwrap().to_owned()).collect::<Vec<_>>(), ["a", "b"]);
}

#[test]
fn sorting_survives_a_comparator_that_contradicts_itself() {
    let mut list: Vec<i64> = (0..5000).map(|i| i * 7919 % 101).collect();
    let mut calls = 0;
    sort::sort_by(&mut list, |_, _| {
        calls += 1;
        if calls % 3 == 0 { Ordering::Less } else { Ordering::Greater }
    });
    list.sort_unstable();
    assert_eq!(list.len(), 5000);
    let mut stable: Vec<(i64, usize)> = (0..1000).map(|i| (i % 3, i as usize)).collect();
    sort::sort_by_num(&mut stable, |a, b| (a.0 - b.0) as f64);
    assert!(stable.is_sorted());
    let mut nan = vec![3.0, 1.0, 2.0];
    sort::sort_by_num(&mut nan, |_, _| f64::NAN);
    assert_eq!(nan, [3.0, 1.0, 2.0]);
}

#[test]
fn random_things_have_the_right_shape() {
    let uuid = crypto::random_uuid();
    assert!(re!("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$").test(&uuid), "{uuid}");
    assert_ne!(uuid, crypto::random_uuid());
    assert_eq!((crypto::random_bytes(9).len(), crypto::random_hex(9).len()), (9, 18));
    let drawn: std::collections::BTreeSet<i64> = (0..1000).map(|_| crypto::random_int(3, 6)).collect();
    assert_eq!(drawn.into_iter().collect::<Vec<_>>(), [3, 4, 5]);
    assert!((0..1000).all(|_| (0.0..1.0).contains(&num::random())));
}

#[test]
fn generated_keys_sign_and_travel() {
    let pairs = [crypto::generate_key_pair_ed25519(), crypto::generate_key_pair_rsa(1024).unwrap()];
    for (pair, algorithm) in pairs.iter().zip([None, Some("sha256")]) {
        let again = crypto::create_private_key(&pair.private_key.export_pem(crypto::KeyFormat::Pkcs8).unwrap()).unwrap();
        let public = crypto::create_public_key(&pair.public_key.export_pem(crypto::KeyFormat::Spki).unwrap()).unwrap();
        let signature = crypto::sign(algorithm, b"data", &again).unwrap();
        assert!(crypto::verify(algorithm, b"data", &public, &signature).unwrap());
        assert!(!crypto::verify(algorithm, b"other", &public, &signature).unwrap());
        assert!(!format!("{:?}", pair.private_key).contains(&pair.private_key.export_jwk()["d"].as_str().unwrap()[..16]));
    }
    let (a, b) = (crypto::EcdhP256::generate(), crypto::EcdhP256::generate());
    assert_eq!(a.compute_secret(&b.public_key()).unwrap(), b.compute_secret(&a.public_key()).unwrap());
}

#[test]
fn dates_and_urls() {
    let now = date::now_iso();
    assert_eq!(date::iso(date::parse_ms(&now).unwrap()), now);
    assert_eq!((date::parse_ms("nope"), date::Date::parse("nope").to_json()), (None, None));
    assert_eq!(date::Date::new(f64::NAN).to_iso_string().unwrap_err().to_string(), "RangeError: Invalid time value");
    let e = url::Url::parse("nope").unwrap_err();
    assert_eq!((e.to_string(), e.code()), ("TypeError: Invalid URL".into(), Some("ERR_INVALID_URL")));
    let mut u = url::Url::parse("https://a.b/c?x=1").unwrap();
    u.set_param("x", "é");
    u.append_param("y", "2");
    assert_eq!(u.href(), "https://a.b/c?x=%C3%A9&y=2");
    assert_eq!(str16::slice("a😀b", 0, 2), "a\u{FFFD}");
    assert_eq!(str16::one_line("\u{FEFF} a\r\n\u{A0}b\u{85}c \t"), "a b\u{85}c");
}

/// excerpt keeps a text at the limit, cuts a longer one and never halves a character
#[test]
fn excerpts() {
    assert_eq!(str16::excerpt("abcd", 4), "abcd");
    assert_eq!(str16::excerpt("abcde", 4), "abcd…");
    assert_eq!(str16::excerpt("abc😀d", 4), "abc…");
}
