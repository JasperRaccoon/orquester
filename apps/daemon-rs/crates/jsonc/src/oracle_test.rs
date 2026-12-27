//! Every function against the output of the real `jsonc-parser` (`tests/oracle/generate.mjs`).
use crate::json::stringify;
use crate::*;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap()
}
fn items(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
fn path_of(v: &Value) -> JSONPath {
    items(v).iter().map(|s| s.as_str().map_or_else(|| Segment::Index(int(s)), Segment::from)).collect()
}
fn path_json(path: &[Segment]) -> Value {
    path.iter().map(|s| s.as_key().map_or_else(|| json!(s.as_index()), |k| json!(k))).collect()
}
fn text_of(v: Option<&Value>) -> Value {
    json!(v.map(stringify))
}
fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}
fn parse_options(v: &Value) -> ParseOptions {
    ParseOptions {
        disallow_comments: flag(v, "disallowComments"),
        allow_trailing_comma: flag(v, "allowTrailingComma"),
        allow_empty_content: flag(v, "allowEmptyContent"),
    }
}
fn formatting_options(v: &Value) -> FormattingOptions {
    FormattingOptions {
        tab_size: v.get("tabSize").and_then(Value::as_i64),
        insert_spaces: flag(v, "insertSpaces"),
        eol: v.get("eol").and_then(Value::as_str).map(|s| Cow::Owned(s.to_owned())),
        insert_final_newline: flag(v, "insertFinalNewline"),
        keep_lines: flag(v, "keepLines"),
    }
}
fn node_json(n: &Node) -> Value {
    fn add(n: &Node, out: &mut Vec<Value>) {
        out.push(json!([n.node_type().to_string(), text_of(n.value()), n.offset(), n.length(), n.colon_offset(), n.children_len()]));
        n.children().iter().for_each(|child| add(child, out));
    }
    let mut out = Vec::new();
    add(n, &mut out);
    Value::Array(out)
}
fn attempt<T: Into<Value>>(r: rt_core::Result<T>) -> Value {
    r.map_or_else(|e| json!({ "throws": e.to_string() }), Into::into)
}
fn edits_json(doc: &str, edits: rt_core::Result<EditResult>) -> Value {
    attempt(edits.map(|edits| {
        let list: Vec<Value> = edits.iter().map(|e| json!([e.offset, e.length, e.content])).collect();
        json!({ "edits": list, "applied": attempt(apply_edits(doc, &edits)) })
    }))
}
/// The result fields of a golden record.
fn result_of(v: &Value) -> Value {
    match v.get("throws") {
        Some(t) => json!({ "throws": t }),
        None => json!({ "edits": v["edits"], "applied": v["applied"] }),
    }
}

fn scan(doc: &str, ignore_trivia: bool) -> Value {
    let mut s = create_scanner(doc, ignore_trivia);
    let mut tokens = Vec::new();
    loop {
        let kind = s.scan();
        assert_eq!(kind, s.get_token());
        tokens.push(json!([
            kind as i32,
            s.get_position(),
            s.get_token_offset(),
            s.get_token_length(),
            s.get_token_start_line(),
            s.get_token_start_character(),
            s.get_token_error() as i32,
            s.get_token_value()
        ]));
        if kind == SyntaxKind::EOF {
            return Value::Array(tokens);
        }
    }
}

fn visit_all(doc: &str, options: ParseOptions, suppress: bool, omit: &[Value]) -> Value {
    let events: RefCell<Vec<Value>> = RefCell::default();
    let push = |event: Value| events.borrow_mut().push(event);
    let begin = |name: &'static str| {
        let events = &events;
        Some(Box::new(move |o: i64, l: i64, line: i64, c: i64, path: PathSupplier| {
            let mut events = events.borrow_mut();
            events.push(json!([name, o, l, line, c, path_json(&path())]));
            !(suppress && events.len() % 3 == 0)
        }) as Box<dyn FnMut(i64, i64, i64, i64, PathSupplier) -> bool>)
    };
    let plain = |name: &'static str| {
        Some(Box::new(move |o: i64, l: i64, line: i64, c: i64| push(json!([name, o, l, line, c]))) as Box<dyn FnMut(i64, i64, i64, i64)>)
    };
    let mut v = JSONVisitor {
        on_object_begin: begin("objectBegin"),
        on_object_property: Some(Box::new(|p, o, l, line, c, path| push(json!(["objectProperty", p, o, l, line, c, path_json(&path())])))),
        on_object_end: plain("objectEnd"),
        on_array_begin: begin("arrayBegin"),
        on_array_end: plain("arrayEnd"),
        on_literal_value: Some(Box::new(|v, o, l, line, c, path| push(json!(["literalValue", stringify(v), o, l, line, c, path_json(&path())])))),
        on_separator: Some(Box::new(|s, o, l, line, c| push(json!(["separator", s, o, l, line, c])))),
        on_comment: plain("comment"),
        on_error: Some(Box::new(|e, o, l, line, c| push(json!(["error", e as i32, o, l, line, c])))),
    };
    for name in omit {
        match name.as_str().unwrap() {
            "onObjectBegin" => v.on_object_begin = None,
            "onObjectProperty" => v.on_object_property = None,
            "onObjectEnd" => v.on_object_end = None,
            "onArrayBegin" => v.on_array_begin = None,
            "onArrayEnd" => v.on_array_end = None,
            "onLiteralValue" => v.on_literal_value = None,
            "onSeparator" => v.on_separator = None,
            "onComment" => v.on_comment = None,
            "onError" => v.on_error = None,
            other => panic!("{other}"),
        }
    }
    let result = visit(doc, &mut v, options).unwrap();
    drop(v);
    json!([result, events.into_inner()])
}

/// Every function gives what the original gives, on fixed edge cases and generated documents.
#[test]
fn matches_the_original() {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/oracle.json");
    let file = std::env::var("JSONC_GOLDEN").unwrap_or_else(|_| default.to_owned());
    let golden: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert!(items(&golden).len() > 150);
    for case in items(&golden) {
        let doc = case["doc"].as_str().unwrap();
        let same = |what: &str, input: &Value, mine: Value, theirs: &Value| {
            assert!(mine == *theirs, "{what} of {doc:?} with {input}\n  mine: {mine}\ntheirs: {theirs}");
        };
        for (i, tokens) in items(&case["scan"]).iter().enumerate() {
            same("scan", &json!(i), scan(doc, i == 1), tokens);
        }
        for p in items(&case["parses"]) {
            let options = parse_options(&p["options"]);
            let mut errors = Vec::new();
            let value = parse(doc, Some(&mut errors), options).unwrap();
            let list: Vec<Value> = errors.iter().map(|e| json!([e.error as i32, print_parse_error_code(e.error), e.offset, e.length])).collect();
            same("parse", &p["options"], json!([text_of(value.as_ref()), list]), &json!([p["value"], p["errors"]]));
            let mut tree_errors = Vec::new();
            let tree = parse_tree(doc, Some(&mut tree_errors), options).unwrap();
            assert_eq!(errors, tree_errors);
            same("parseTree", &p["options"], json!(tree.as_ref().map(node_json)), &p["tree"]);
            same("getNodeValue", &p["options"], text_of(tree.as_ref().and_then(get_node_value).as_ref()), &p["nodeValue"]);
        }
        for v in items(&case["visits"]) {
            let mine = visit_all(doc, parse_options(&v["options"]), flag(v, "suppress"), items(&v["omit"]));
            same("visit", &json!([v["options"], v["suppress"], v["omit"]]), mine, &json!([v["result"], v["events"]]));
        }
        for l in items(&case["locations"]) {
            let mine = get_location(doc, int(&l["offset"])).unwrap();
            let got = json!([path_json(&mine.path), mine.is_at_property_key, mine.previous_node.as_ref().map(node_json)]);
            same("getLocation", &l["offset"], got, &json!([l["path"], l["key"], l["previous"]]));
            for m in items(&l["matches"]) {
                same("matches", &json!([l["offset"], m[0]]), json!(mine.matches(&path_of(&m[0]))), &m[1]);
            }
        }
        let root = parse_tree(doc, None, ParseOptions::default()).unwrap();
        for a in items(&case["at"]) {
            let n = find_node_at_offset(root.as_ref().unwrap(), int(&a[0]), a[1] == json!(true));
            let mine = n.map(|n| json!([n.node_type().to_string(), n.offset(), n.length(), path_json(&get_node_path(&n))]));
            same("findNodeAtOffset", &json!([a[0], a[1]]), json!(mine), &a[2]);
        }
        for f in items(&case["found"]) {
            let n = root.as_ref().and_then(|root| find_node_at_location(root, &path_of(&f[0])));
            same("findNodeAtLocation", &f[0], json!(n.map(|n| json!([n.node_type().to_string(), n.offset(), n.length()]))), &f[1]);
        }
        for f in items(&case["formats"]) {
            let range = f["range"].is_object().then(|| Range { offset: int(&f["range"]["offset"]), length: int(&f["range"]["length"]) });
            let mine = edits_json(doc, Ok(format(doc, range, &formatting_options(&f["options"]))));
            same("format", &json!([f["range"], f["options"]]), mine, &result_of(f));
        }
        for m in items(&case["modifies"]) {
            let value: Option<Value> = m["value"].as_str().map(|s| serde_json::from_str(s).unwrap());
            let names: Rc<RefCell<Option<Vec<String>>>> = Rc::default();
            let options = ModificationOptions {
                formatting_options: m["formattingOptions"].is_object().then(|| formatting_options(&m["formattingOptions"])),
                is_array_insertion: flag(m, "isArrayInsertion"),
                get_insertion_index: m["insertionIndex"].as_i64().map(|index| {
                    let names = names.clone();
                    Rc::new(move |properties: &[String]| {
                        *names.borrow_mut() = Some(properties.to_vec());
                        index
                    }) as Rc<dyn Fn(&[String]) -> i64>
                }),
            };
            let mine = edits_json(doc, modify(doc, &path_of(&m["path"]), value.as_ref(), &options));
            let input = json!([m["path"], m["value"], m["formattingOptions"], m["isArrayInsertion"], m["insertionIndex"]]);
            same("modify", &input, json!([mine, *names.borrow()]), &json!([result_of(m), m["names"]]));
        }
        for r in items(&case["raw"]) {
            let edit = |e: &Value| Edit { offset: int(&e[0]), length: int(&e[1]), content: e[2].as_str().unwrap().to_owned() };
            let edits: Vec<Edit> = items(&r["edits"]).iter().map(edit).collect();
            same("applyEdits", &r["edits"], attempt(apply_edits(doc, &edits)), &r["applied"]);
        }
        for s in items(&case["strip"]) {
            same("stripComments", &s[0], json!(strip_comments(doc, s[0].as_str())), &s[1]);
        }
    }
}

/// Nesting as deep as `MAX_DEPTH` works in every function on a 2 MiB stack; deeper throws what Node throws, however deep.
#[test]
fn deep_nesting_throws_instead_of_overflowing() {
    for (open, inner, close) in [("[", "", "]"), ("{\"a\":", "1", "}")] {
        let doc = |n: usize| format!("{}{inner}{}", open.repeat(n), close.repeat(n));
        let deepest = doc(MAX_DEPTH);
        let value = parse(&deepest, None, ParseOptions::default()).unwrap().unwrap();
        let tree = parse_tree(&deepest, None, ParseOptions::default()).unwrap().unwrap();
        assert_eq!(stringify(&value), deepest);
        assert_eq!(stringify(&get_node_value(&tree).unwrap()), deepest);
        let innermost = find_node_at_offset(&tree, (open.len() * MAX_DEPTH) as i64, false).unwrap();
        assert!(get_node_path(&innermost).len() >= MAX_DEPTH - 1);
        for n in [MAX_DEPTH + 1, 200_000] {
            let error = "RangeError: Maximum call stack size exceeded";
            assert_eq!(parse(&doc(n), None, ParseOptions::default()).unwrap_err().to_string(), error);
            assert_eq!(parse_tree(&doc(n), None, ParseOptions::default()).unwrap_err().to_string(), error);
            assert_eq!(modify(&doc(n), &["a".into()], None, &Default::default()).unwrap_err().to_string(), error);
        }
    }
}

/// A node outlives the handle on its root, and node equality is identity.
#[test]
fn nodes_keep_their_tree() {
    let node = {
        let root = parse_tree(r#"{"a":[1,1]}"#, None, ParseOptions::default()).unwrap().unwrap();
        find_node_at_location(&root, &["a".into(), 1.into()]).unwrap()
    };
    let siblings = node.parent().unwrap().children();
    assert_eq!(siblings.iter().position(|n| *n == node), Some(1));
    assert_eq!(get_node_path(&node), vec!["a".into(), 1.into()]);
    assert_eq!(node.parent().unwrap().parent().unwrap().node_type(), NodeType::Property);
}

/// The options the daemon edits config files with, as the `const` they are in TS.
const FORMATTING: FormattingOptions =
    FormattingOptions { tab_size: Some(2), insert_spaces: true, eol: Some(Cow::Borrowed("\n")), insert_final_newline: false, keep_lines: false };
const JSON_FORMAT: ModificationOptions =
    ModificationOptions { formatting_options: Some(FORMATTING), is_array_insertion: false, get_insertion_index: None };

/// A megabyte document parses, formats and is edited in one pass.
#[test]
fn large_documents() {
    let value: Value = (0..40_000).map(|i| json!({ "id": i, "name": format!("é{i}") })).collect();
    let compact = stringify(&value);
    let pretty = apply_edits(&compact, &format(&compact, None, &FORMATTING)).unwrap();
    assert_eq!(pretty, serde_json::to_string_pretty(&value).unwrap());
    assert_eq!(parse(&pretty, None, ParseOptions::default()).unwrap(), Some(value.clone()));
    assert_eq!(apply_edits("1", &modify("1", &[], Some(&value), &JSON_FORMAT).unwrap()).unwrap(), pretty);
}
