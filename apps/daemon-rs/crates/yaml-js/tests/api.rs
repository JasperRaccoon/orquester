//! What the vectors cannot show: error classes, warnings, deep nesting, sharing, conversions, callbacks.
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use yaml_js::*;

fn opts() -> Options {
    Options::default()
}

#[test]
fn a_parse_error_is_an_error_with_its_class() {
    let e = parse("name: a\nname: b\n", &opts()).unwrap_err();
    assert_eq!((e.name(), e.code()), ("YAMLParseError", Some("DUPLICATE_KEY")));
    assert_eq!(e.message(), "Map keys must be unique at line 2, column 1:\n\nname: a\nname: b\n^\n");
    let y = e.downcast_ref::<YAMLError>().expect("YAMLError");
    assert_eq!((y.pos, y.line_pos.map(|p| p[0])), ([8, 9], Some(LinePos { line: 2, col: 1 })));
    let plain = parse_document("name: a\nname: b\n", &Options { pretty_errors: false, ..opts() }).unwrap();
    assert_eq!(plain.errors[0].message, "Map keys must be unique");
}

#[test]
fn warnings_reach_the_handler_unless_only_errors_are_logged() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    set_warning_handler(Some(Box::new(move |w| sink.borrow_mut().push(w.to_owned()))));
    assert_eq!(parse("a: !x b", &opts()).unwrap().to_json(), json!({"a": "b"}));
    parse("a: !x b", &Options { log_level: LogLevel::Error, ..opts() }).unwrap();
    set_warning_handler(None);
    assert_eq!(*seen.borrow(), ["[TAG_RESOLVE_FAILED] YAMLWarning: Unresolved tag: !x at line 1, column 4:\n\na: !x b\n   ^^\n"]);
}

/// Hostile nesting is an error, as in the original; 1 MiB is half the stack of a runtime thread.
#[test]
fn deep_nesting_does_not_overflow_the_stack() {
    let run = || {
        for src in ["[".repeat(200_000), "{a: ".repeat(200_000), "- ".repeat(200_000), "? ".repeat(200_000), format!("{}{}", "[".repeat(50_000), "]".repeat(50_000))] {
            let doc = parse_document(&src, &Options { pretty_errors: false, ..opts() }).unwrap();
            assert!(doc.errors.iter().any(|e| e.code == "RESOURCE_EXHAUSTION"), "{:?}", doc.errors.first());
            drop(doc.clone());
        }
        let fits = format!("{}{}", "[".repeat(1400), "]".repeat(1400));
        let value = parse(&fits, &opts()).unwrap();
        let flow = Options { collection_style: CollectionStyle::Flow, line_width: 0, flow_collection_padding: false, ..opts() };
        assert_eq!(value.to_json(), value.clone().to_json());
        assert_eq!(parse(&stringify(&value, &flow).unwrap(), &opts()).unwrap(), value);
    };
    std::thread::Builder::new().stack_size(1024 * 1024).spawn(run).expect("thread").join().expect("no overflow");
}

#[test]
fn an_alias_bomb_is_refused() {
    let mut src = "a: &a [x, x, x, x, x, x, x, x, x]\n".to_owned();
    for (prev, next) in "abcdefgh".chars().zip("bcdefghi".chars()) {
        src += &format!("{next}: &{next} [{}]\n", vec![format!("*{prev}"); 9].join(", "));
    }
    let e = parse(&src, &opts()).unwrap_err();
    assert_eq!((e.name(), e.message()), ("ReferenceError", "Excessive alias count indicates a resource exhaustion attack"));
}

#[test]
fn shared_values_become_aliases_and_json_values_do_not() {
    let shared = parse("[1]", &opts()).unwrap();
    let both = Value::object([("a".into(), shared.clone()), ("b".into(), shared)].into_iter().collect());
    assert_eq!(stringify(&both, &opts()).unwrap(), "a: &a1\n  - 1\nb: *a1\n");
    assert_eq!(stringify(json!({"a": [1], "b": [1]}), &opts()).unwrap(), "a:\n  - 1\nb:\n  - 1\n");
    let e = parse("&a [*a]", &opts()).unwrap_err();
    assert_eq!((e.name(), e.message()), ("TypeError", "Converting circular structure to JSON"));
}

#[test]
fn values_convert_to_and_from_json() {
    let v = parse("%YAML 1.1\n---\nd: 2024-01-01\nl: [.nan, 1.0, -0, 1e21]\ns: !!set {x}\n2: a\n1: b", &opts()).unwrap();
    assert_eq!(v["d"].as_date(), Some(1_704_067_200_000.0));
    assert_eq!(serde_json::to_string(&v.to_json()).unwrap(), r#"{"1":"b","2":"a","d":"2024-01-01T00:00:00.000Z","l":[null,1,0,1e+21],"s":{}}"#);
    let json = json!({"a": [1, 2.5, null, true, "x"], "b": {"c": {}}});
    assert_eq!(Value::from(json.clone()).to_json(), json);
    assert_eq!(serde_json::from_value::<Value>(json.clone()).unwrap().to_json(), json);
    #[derive(serde::Deserialize, PartialEq, Debug)]
    struct Front {
        name: String,
        tags: Vec<String>,
    }
    let front: Front = serde_json::from_value(parse_json("name: x\ntags: [a]", &opts()).unwrap()).unwrap();
    assert_eq!(front, Front { name: "x".into(), tags: vec!["a".into()] });
}

#[test]
fn custom_tags_resolve_and_stringify() {
    let celsius = Tag {
        identify: Some(Arc::new(|v| matches!(v, Value::Number(_)))),
        default: TagDefault::True,
        test: Some(Arc::new(|s| s.ends_with('C') && s.len() > 1)),
        resolve: Some(Arc::new(|s, on_error| {
            let n = s.trim_end_matches('C').parse::<f64>();
            Ok(n.map_or_else(|_| { on_error("not a temperature".into()); Value::Null }, Value::Number))
        })),
        stringify: Some(Arc::new(|s| format!("{}C", s.value.as_f64().unwrap_or_default()))),
        ..Tag::new("!celsius")
    };
    let front = celsius.clone();
    let o = Options { custom_tags: Some(CustomTags::Map(Arc::new(move |tags| [front.clone().into()].into_iter().chain(tags).collect()))), ..opts() };
    let v = parse("- 20C\n- 3", &o).unwrap();
    assert_eq!(v.to_json(), json!([20, 3]));
    assert_eq!(stringify(&v, &o).unwrap(), "- 20C\n- 3C\n");
    assert_eq!(parse("x C", &o).unwrap_err().message(), "not a temperature at line 1, column 1:\n\nx C\n^^^\n");
    let e = parse("a", &Options { custom_tags: Some(CustomTags::List(vec!["nope".into()])), ..opts() }).unwrap_err();
    assert!(e.message().starts_with("Unknown custom tag \"nope\"; use one of "), "{e}");
}

#[test]
fn entries_sort_with_a_comparator() {
    let by_value = |a: &Pair, b: &Pair| {
        let n = |p: &Pair| p.value.value().and_then(Value::as_f64).unwrap_or_default();
        n(b).total_cmp(&n(a))
    };
    let o = Options { sort_map_entries: SortMapEntries::By(Arc::new(by_value)), ..opts() };
    assert_eq!(stringify(json!({"a": 1, "b": 3, "c": 2}), &o).unwrap(), "b: 3\nc: 2\na: 1\n");
}

#[test]
fn an_edit_keeps_the_rest_of_the_document() {
    let mut doc = parse_document("# head\nname: app # n\nitems:\n  - a # first\n  - b\n", &opts()).unwrap();
    doc.set("name", "other").unwrap();
    doc.add_in(&["items".into()], json!({"id": 3})).unwrap();
    if let Some(Node::Scalar(s)) = doc.get_in_mut(&["items".into(), 1.into()]) {
        s.r#type = Some(ScalarType::QuoteDouble);
        s.base.comment = Some(" second".into());
    }
    assert_eq!(doc.to_string(), "# head\nname: other # n\nitems:\n  - a # first\n  - \"b\" # second\n  - id: 3\n");
}

/// A date used as a key is `String(date)`: local time and, for the common zones, V8's long zone name.
#[test]
fn a_date_key_is_the_text_of_the_date() {
    let v = parse("2024-01-01: x", &Options { version: Version::V1_1, ..opts() }).unwrap();
    let key = v.as_object().and_then(|o| o.keys().next()).expect("key");
    let local = rt_js::date::Date::from_ms(1_704_067_200_000);
    let clock = format!("{:02}:{:02}:00 GMT", local.get_hours(), local.get_minutes());
    assert!(key.contains(&clock) && key.ends_with(')') && !key.contains("()"), "{key}");
}
