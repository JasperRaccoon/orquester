//! The vectors of `tests/oracle/gen.mjs`: what the npm package did, against the port.
//! `YAML_JS_GOLDEN_DIR=dir` runs the files of another directory too (`gen.mjs --fuzz N SEED dir`).
use rt_core::Error;
use serde_json::Value as Json;
use std::collections::HashMap;
use std::sync::Arc;
use yaml_js::*;

fn style(s: &str) -> ScalarType {
    match s {
        "PLAIN" => ScalarType::Plain,
        "QUOTE_DOUBLE" => ScalarType::QuoteDouble,
        "QUOTE_SINGLE" => ScalarType::QuoteSingle,
        "BLOCK_LITERAL" => ScalarType::BlockLiteral,
        "BLOCK_FOLDED" => ScalarType::BlockFolded,
        other => panic!("style {other}"),
    }
}

fn js_yaml_bool() -> Tag {
    Tag {
        identify: Some(Arc::new(|v| matches!(v, Value::Bool(_)))),
        default: TagDefault::True,
        test: Some(Arc::new(|s| matches!(s, "true" | "True" | "TRUE" | "false" | "False" | "FALSE"))),
        resolve: Some(Arc::new(|s, _| Ok(Value::Bool(s.starts_with(['t', 'T']))))),
        ..Tag::new("tag:yaml.org,2002:bool")
    }
}

fn options(json: &Json) -> Options {
    let mut o = Options::default();
    let Some(map) = json.as_object() else { return o };
    for (k, v) in map {
        let b = || v.as_bool().unwrap_or_else(|| panic!("{k}"));
        let i = || v.as_i64().unwrap_or_else(|| panic!("{k}"));
        let s = || v.as_str().unwrap_or_else(|| panic!("{k}")).to_owned();
        match k.as_str() {
            "prettyErrors" => o.pretty_errors = b(),
            "strict" => o.strict = b(),
            "stringKeys" => o.string_keys = b(),
            "uniqueKeys" => o.unique_keys = b(),
            "logLevel" => {
                o.log_level = match v.as_str() {
                    Some("silent") => LogLevel::Silent,
                    Some("error") => LogLevel::Error,
                    _ => panic!("{v}"),
                }
            }
            "version" => {
                o.version = match v.as_str() {
                    Some("1.1") => Version::V1_1,
                    Some("1.2") => Version::V1_2,
                    Some("next") => Version::Next,
                    _ => panic!("{v}"),
                }
            }
            "compat" => o.compat = Some(Compat::Schema(s())),
            "customTags" => {
                o.custom_tags = Some(match v {
                    Json::String(_) => CustomTags::Map(Arc::new(|tags| {
                        let rest = tags.into_iter().filter(|t| t.tag() != Some("tag:yaml.org,2002:bool"));
                        std::iter::once(js_yaml_bool().into()).chain(rest).collect()
                    })),
                    _ => CustomTags::List(
                        v.as_array()
                            .into_iter()
                            .flatten()
                            .map(|t| match t.as_str() {
                                Some("!up") => Tag { resolve: Some(Arc::new(|s, _| Ok(s.to_uppercase().into()))), ..Tag::new("!up") }.into(),
                                name => name.unwrap_or_default().into(),
                            })
                            .collect(),
                    ),
                })
            }
            "merge" => o.merge = b(),
            "resolveKnownTags" => o.resolve_known_tags = Some(b()),
            "schema" => o.schema = Some(s()),
            "sortMapEntries" => o.sort_map_entries = if b() { SortMapEntries::Yes } else { SortMapEntries::No },
            "aliasDuplicateObjects" => o.alias_duplicate_objects = b(),
            "anchorPrefix" => o.anchor_prefix = s(),
            "flow" => o.flow = b(),
            "keepUndefined" => o.keep_undefined = b(),
            "mapAsMap" => o.map_as_map = b(),
            "maxAliasCount" => o.max_alias_count = i(),
            "blockQuote" => {
                o.block_quote = match v.as_str() {
                    Some("folded") => BlockQuote::Folded,
                    Some("literal") => BlockQuote::Literal,
                    _ if b() => BlockQuote::True,
                    _ => BlockQuote::False,
                }
            }
            "collectionStyle" => o.collection_style = if v == "flow" { CollectionStyle::Flow } else { CollectionStyle::Block },
            "defaultKeyType" => o.default_key_type = Some(style(&s())),
            "defaultStringType" => o.default_string_type = style(&s()),
            "directives" => o.directives = Some(b()),
            "doubleQuotedAsJSON" => o.double_quoted_as_json = b(),
            "doubleQuotedMinMultiLineLength" => o.double_quoted_min_multi_line_length = i(),
            "falseStr" => o.false_str = s(),
            "trueStr" => o.true_str = s(),
            "nullStr" => o.null_str = s(),
            "flowCollectionPadding" => o.flow_collection_padding = b(),
            "indent" => o.indent = i() as usize,
            "indentSeq" => o.indent_seq = b(),
            "lineWidth" => o.line_width = i(),
            "minContentWidth" => o.min_content_width = i(),
            "simpleKeys" => o.simple_keys = b(),
            "singleQuote" => o.single_quote = Some(b()),
            "trailingComma" => o.trailing_comma = b(),
            "verifyAliasOrder" => o.verify_alias_order = b(),
            other => panic!("option {other}"),
        }
    }
    o
}

/// `decode` of run.mjs.
fn decode(json: &Json, defs: &mut HashMap<u64, Value>) -> Value {
    let list = |v: &Json| v.as_array().cloned().unwrap_or_default();
    match json {
        Json::Array(a) => Value::array(a.iter().map(|v| decode(v, defs)).collect()),
        Json::Object(o) => {
            let v = o.get("v").unwrap_or(&Json::Null);
            match o["$"].as_str().unwrap_or_default() {
                "u" => Value::Undefined,
                "n" => Value::Number(match v.as_str() {
                    Some("NaN") => f64::NAN,
                    Some("Infinity") => f64::INFINITY,
                    Some("-Infinity") => f64::NEG_INFINITY,
                    // Not a JSON number: `serde_json` reads those with an error in the last place.
                    s => s.unwrap_or_default().parse().expect("number"),
                }),
                "d" => Value::date(v.as_f64().unwrap_or(f64::NAN)),
                "b" => {
                    use base64::Engine;
                    Value::Bytes(Arc::new(base64::engine::general_purpose::STANDARD.decode(v.as_str().unwrap_or_default()).expect("base64")))
                }
                "m" => Value::Map(Arc::new(list(v).iter().map(|e| (decode(&e[0], defs), decode(&e[1], defs))).collect())),
                "s" => Value::Set(Arc::new(list(v).iter().map(|e| decode(e, defs)).collect())),
                "o" => Value::object(list(v).iter().map(|e| (e[0].as_str().unwrap_or_default().to_owned(), decode(&e[1], defs))).collect()),
                "def" => {
                    let value = decode(v, defs);
                    defs.insert(o["id"].as_u64().unwrap_or_default(), value.clone());
                    value
                }
                "ref" => defs[&o["id"].as_u64().unwrap_or_default()].clone(),
                other => panic!("{other}"),
            }
        }
        other => other.clone().into(),
    }
}
fn value(json: &Json) -> Value {
    decode(json, &mut HashMap::new())
}

fn address(v: &Value) -> Option<usize> {
    Some(match v {
        Value::Array(a) => Arc::as_ptr(a) as *const () as usize,
        Value::Object(a) => Arc::as_ptr(a) as *const () as usize,
        Value::Map(a) => Arc::as_ptr(a) as *const () as usize,
        Value::Set(a) => Arc::as_ptr(a) as *const () as usize,
        Value::Date(a) => Arc::as_ptr(a) as *const () as usize,
        Value::Bytes(a) => Arc::as_ptr(a) as *const () as usize,
        _ => return None,
    })
}
/// Same value, key order, bits of the numbers, and sharing.
fn same(a: &Value, b: &Value, ids: &mut HashMap<usize, usize>) -> bool {
    if let (Some(x), Some(y)) = (address(a), address(b))
        && *ids.entry(x).or_insert(y) != y
    {
        return false;
    }
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan(),
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Date(a), Value::Date(b)) => a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan(),
        (Value::Bytes(a), Value::Bytes(b)) => a == b,
        (Value::Array(a), Value::Array(b)) | (Value::Set(a), Value::Set(b)) => a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same(a, b, ids)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| a.0 == b.0 && same(a.1, b.1, ids)),
        (Value::Map(a), Value::Map(b)) => a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| same(&a.0, &b.0, ids) && same(&a.1, &b.1, ids)),
        _ => false,
    }
}

type Check = Result<(), String>;

fn check_error(want: &Json, got: &Error) -> Check {
    let (name, message, code) = (want[0].as_str(), want[1].as_str(), want.get(2).and_then(Json::as_str));
    if (Some(got.name()), Some(got.message()), got.code()) == (name, message, code) {
        return Ok(());
    }
    Err(format!("error\n want {want}\n  got [{:?}, {:?}, {:?}]", got.name(), got.message(), got.code()))
}
fn check_value(want: &Json, got: &rt_core::Result<Value>) -> Check {
    if want.get("circular").is_some() {
        return match got {
            Err(e) if e.message() == "Converting circular structure to JSON" => Ok(()),
            _ => Err(format!("want circular, got {got:?}")),
        };
    }
    match (want.get("e"), got) {
        (Some(e), Err(got)) => check_error(e, got),
        (None, Ok(got)) if same(&value(&want["v"]), got, &mut HashMap::new()) => Ok(()),
        _ => Err(format!("value\n want {want}\n  got {got:?}")),
    }
}
fn check_text(want: &Json, got: &rt_core::Result<String>) -> Check {
    match (want.get("e"), got) {
        (Some(e), Err(got)) => check_error(e, got),
        (None, Ok(got)) if want["s"].as_str() == Some(got) => Ok(()),
        (None, Ok(got)) => {
            let want = want["s"].as_str().unwrap_or_default();
            let at = want.char_indices().zip(got.chars()).find(|((_, a), b)| a != b).map_or(want.len().min(got.len()), |((i, _), _)| i);
            let from = want[..at].char_indices().rev().nth(80).map_or(0, |(i, _)| i);
            Err(format!("text, after {:?}\n want {:?}\n  got {:?}", &want[from..at], &want[at..], &got[at..]))
        }
        _ => Err(format!("text\n want {want}\n  got {got:?}")),
    }
}
fn check_problems(what: &str, want: Option<&Json>, got: &[YAMLError]) -> Check {
    let got: Vec<Json> = got.iter().map(|e| serde_json::json!([e.code, e.message, e.pos, e.line_pos.map(|p| p.map(|p| [p.line, p.col]))])).collect();
    let empty = Json::Array(vec![]);
    let (want, got) = (want.unwrap_or(&empty), Json::Array(got));
    if *want == got { Ok(()) } else { Err(format!("{what}\n want {want}\n  got {got}")) }
}
fn check_doc(want: &Json, doc: &Document, so: &Json) -> Check {
    check_problems("errors", want.get("errors"), &doc.errors)?;
    check_problems("warnings", want.get("warnings"), &doc.warnings)?;
    check_value(&want["js"], &doc.to_js())?;
    if want["text"].is_null() { Ok(()) } else { check_text(&want["text"], &doc.to_string_with(&options(so))) }
}

fn path(json: &Json) -> Vec<Value> {
    json.as_array().into_iter().flatten().map(|k| k.clone().into()).collect()
}
fn text(json: &Json) -> String {
    json.as_str().unwrap_or_default().to_owned()
}
/// One edit, with the JSON the oracle recorded for it.
fn edit(doc: &mut Document, op: &Json) -> rt_core::Result<Json> {
    let a = |i: usize| &op[i + 1];
    let arg = |i: usize| -> Value { value(a(i)) };
    let null = |()| Json::Null;
    match op[0].as_str().unwrap_or_default() {
        "set" => doc.set(arg(0), arg(1)).map(null),
        "setIn" => doc.set_in(&path(a(0)), arg(1)).map(null),
        "setNode" => {
            let node = doc.create_node(arg(1), &options(op.get(3).unwrap_or(&Json::Null)))?;
            doc.set_in(&path(a(0)), node).map(null)
        }
        "addIn" => doc.add_in(&path(a(0)), arg(1)).map(null),
        "addPair" => {
            let pair = doc.create_pair(arg(1), arg(2), &Options::default())?;
            doc.add_in(&path(a(0)), pair).map(null)
        }
        "delete" => doc.delete(arg(0)).map(Json::Bool),
        "deleteIn" => doc.delete_in(&path(a(0))).map(Json::Bool),
        "hasIn" => Ok(doc.has_in(&path(a(0))).into()),
        "alias" => {
            if doc.get_in(&path(a(0))).and_then(Node::base).is_none() {
                return Ok("no node".into());
            }
            let alias = doc.create_alias(&path(a(0)), a(1).as_str())?;
            let source = alias.source.clone();
            doc.set_in(&path(a(2)), alias)?;
            Ok(source.into())
        }
        "comment" => {
            let Some(base) = doc.get_in_mut(&path(a(0))).and_then(Node::base_mut) else { return Ok("no node".into()) };
            match a(1).as_str() {
                Some("comment") => base.comment = Some(text(a(2))),
                Some("commentBefore") => base.comment_before = Some(text(a(2))),
                _ => base.space_before = true,
            }
            Ok(Json::Null)
        }
        "docComment" => {
            let to = if a(0) == "comment" { &mut doc.comment } else { &mut doc.comment_before };
            *to = Some(text(a(1)));
            Ok(Json::Null)
        }
        "rename" => {
            let (from, to, mut n) = (arg(0), arg(1), 0);
            doc.visit_mut(&mut |node| {
                if let Node::Scalar(s) = node
                    && s.value.strict_equals(&from)
                {
                    s.value = to.clone();
                    n += 1;
                }
                Visit::Continue
            });
            Ok(n.into())
        }
        "schema" => {
            let version = if a(0) == "1.1" { Version::V1_1 } else { Version::V1_2 };
            doc.set_schema(version, &options(op.get(2).unwrap_or(&Json::Null))).map(null)
        }
        other => panic!("{other}"),
    }
}

fn check(case: &Json) -> Check {
    let (o, src, out) = (options(&case["o"]), case["src"].as_str().unwrap_or_default(), &case["out"]);
    match case["k"].as_str().unwrap_or_default() {
        "stringify" => check_text(out, &stringify(value(&case["v"]), &o)),
        "parse" => {
            let o = if case["o"].get("logLevel").is_none() { Options { log_level: LogLevel::Error, ..o } } else { o };
            check_value(out, &parse(src, &o))
        }
        "all" => match (out.get("e"), parse_all_documents(src, &o)) {
            (Some(e), Err(got)) => check_error(e, &got),
            (None, Ok(docs)) => {
                let want = out["docs"].as_array().cloned().unwrap_or_default();
                if want.len() != docs.len() {
                    return Err(format!("{} documents, got {}", want.len(), docs.len()));
                }
                want.iter().zip(&docs).try_for_each(|(w, d)| check_doc(w, d, &case["so"]))
            }
            (_, got) => Err(format!("want {out}\n got {got:?}")),
        },
        kind => {
            let mut doc = match (out.get("e"), parse_document(src, &o)) {
                (Some(e), Err(got)) => return check_error(e, &got),
                (None, Ok(doc)) => doc,
                (_, got) => return Err(format!("want {out}\n got {got:?}")),
            };
            if out.get("skipped").is_some() {
                return if doc.errors.is_empty() { Err("want errors".into()) } else { Ok(()) };
            }
            if kind == "edit" {
                let (ops, results) = (case["ops"].as_array().cloned().unwrap_or_default(), &out["results"]);
                for (i, op) in ops.iter().enumerate() {
                    match (results[i].get("e"), edit(&mut doc, op)) {
                        (Some(e), Err(got)) => check_error(e, &got).map_err(|e| format!("op {i}: {e}"))?,
                        (None, Ok(got)) if got == results[i] => {}
                        (_, got) => return Err(format!("op {i} {op}\n want {}\n  got {got:?}", results[i])),
                    }
                }
            }
            check_doc(out, &doc, &case["so"])
        }
    }
}

fn run(file: &std::path::Path) {
    let cases: Vec<Json> = serde_json::from_slice(&std::fs::read(file).expect("golden file")).expect("golden JSON");
    assert!(!cases.is_empty());
    // The zone the vectors were made in; every test sets the same, before anything reads it.
    static ZONE: std::sync::Once = std::sync::Once::new();
    ZONE.call_once(|| unsafe { std::env::set_var("TZ", "UTC") });
    set_warning_handler(Some(Box::new(|_| {})));
    let failures: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(i, case)| {
            let result = std::panic::catch_unwind(|| check(case)).unwrap_or_else(|p| Err(format!("panic {:?}", p.downcast_ref::<String>())));
            result.err().map(|e| {
                let mut case = case.clone();
                case.as_object_mut().map(|c| c.shift_remove("out"));
                format!("#{i} {case}\n{e}")
            })
        })
        .collect();
    let shown: Vec<&str> = failures.iter().take(12).map(|f| f.char_indices().nth(1800).map_or(f.as_str(), |(i, _)| &f[..i])).collect();
    assert!(failures.is_empty(), "{}: {} of {} differ\n\n{}", file.display(), failures.len(), cases.len(), shown.join("\n\n"));
}
fn golden(name: &str) {
    run(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name));
}

/// Real documents: the daemon's workflow templates, cloud-init and mykg config, SKILL.md front matters, package YAML.
#[test]
fn corpus() {
    golden("corpus.json");
}
/// Every hand-written source under the parse and `toString` options, `parseAllDocuments` and `parse`.
#[test]
fn documents() {
    golden("documents.json");
}
/// Hostile strings as root, value, key and item.
#[test]
fn strings() {
    golden("strings.json");
}
/// Values of every type under every option.
#[test]
fn values() {
    golden("values.json");
}
/// Edits of parsed documents.
#[test]
fn edits() {
    golden("edits.json");
}
/// Random sources, values and edits.
#[test]
fn fuzz() {
    golden("fuzz.json");
}
/// A larger local run.
#[test]
fn extra_directory() {
    let Some(dir) = std::env::var_os("YAML_JS_GOLDEN_DIR") else { return };
    for entry in std::fs::read_dir(dir).expect("YAML_JS_GOLDEN_DIR") {
        run(&entry.expect("entry").path());
    }
}
