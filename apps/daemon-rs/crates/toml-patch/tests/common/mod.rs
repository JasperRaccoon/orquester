//! The vectors of tests/golden: their encoding (tests/oracle/encode.mjs) and the calls they record.
use serde_json::{Value, json};
use toml_patch::*;

pub fn encode(value: &TomlValue) -> Value {
    match value {
        TomlValue::Null => Value::Null,
        TomlValue::Bool(b) => json!(b),
        TomlValue::Number(n) if n.is_nan() => json!({"$n": if n.is_sign_negative() { "-nan" } else { "nan" }}),
        TomlValue::Number(n) if *n == 0.0 && n.is_sign_negative() => json!({"$n": "-0"}),
        TomlValue::Number(n) if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 => json!(*n as i64),
        TomlValue::Number(n) if n.is_finite() => json!({"$n": ryu_js::Buffer::new().format_finite(*n)}),
        TomlValue::Number(n) => json!({"$n": if *n > 0.0 { "Infinity" } else { "-Infinity" }}),
        TomlValue::BigInt(b) => json!({"$b": b.to_string()}),
        TomlValue::String(s) => json!(s),
        TomlValue::Date(d) => {
            let ms = d.get_time();
            let ms = if ms.is_nan() { Value::Null } else { json!(ms as i64) };
            json!({"$d": [format!("{:?}", d.kind()), ms, d.to_iso_string().ok()]})
        }
        TomlValue::Array(a) => a.iter().map(encode).collect(),
        TomlValue::Table(t) => encode_table(t),
    }
}
pub fn encode_table(table: &TomlTable) -> Value {
    Value::Object(table.iter().map(|(k, v)| (k.clone(), encode(v))).collect())
}

pub fn decode(value: &Value) -> TomlValue {
    match value {
        Value::Array(items) => TomlValue::Array(items.iter().map(decode).collect()),
        Value::Object(map) => {
            if let Some(n) = map.get("$n").and_then(Value::as_str) {
                return TomlValue::Number(match n {
                    "nan" => f64::NAN,
                    "-nan" => -f64::NAN,
                    "Infinity" => f64::INFINITY,
                    "-Infinity" => f64::NEG_INFINITY,
                    _ => n.parse().unwrap(),
                });
            }
            if let Some(b) = map.get("$b").and_then(Value::as_str) {
                return TomlValue::BigInt(BigInt::parse(b).unwrap());
            }
            if let Some(d) = map.get("$d") {
                let (text, space) = (d[2].as_str().unwrap_or_default(), d[3] == true);
                return TomlValue::Date(match d[0].as_str().unwrap() {
                    "Date" => TomlDate::new(d[1].as_f64().unwrap_or(f64::NAN)),
                    "LocalDate" => TomlDate::local_date(text),
                    "LocalTime" => TomlDate::local_time(text),
                    "LocalDateTime" => TomlDate::local_date_time(text, space),
                    _ => TomlDate::offset_date_time(text, space),
                });
            }
            TomlValue::Table(map.iter().map(|(k, v)| (k.clone(), decode(v))).collect())
        }
        plain => plain.into(),
    }
}
/// An encoded value without what only `decode` needs.
fn shown(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(shown).collect(),
        Value::Object(map) => match map.get("$d") {
            Some(d) => json!({"$d": [d[0], d[1], d[4]]}),
            None => Value::Object(map.iter().map(|(k, v)| (k.clone(), shown(v))).collect()),
        },
        plain => plain.clone(),
    }
}

fn format(value: &Value) -> rt_core::Result<FormatArg> {
    Ok(match value {
        Value::Object(map) => match map.get("$full").and_then(Value::as_object) {
            Some(full) => PartialTomlFormat::from_json(full)?.resolve(&TomlFormat::default()).into(),
            None => PartialTomlFormat::from_json(map)?.into(),
        },
        _ => PartialTomlFormat::default().into(),
    })
}
fn options(value: &Value) -> ParseOptions {
    let integers_as_big_int = match &value["integersAsBigInt"] {
        Value::Bool(true) => IntegersAsBigInt::Always,
        Value::Bool(false) => IntegersAsBigInt::Never,
        _ => IntegersAsBigInt::AsNeeded,
    };
    ParseOptions { integers_as_big_int, temporal: value["temporal"] == true }
}

fn mode(mode: MultilineContainerMode) -> Value {
    match mode {
        MultilineContainerMode::Auto => json!("auto"),
        MultilineContainerMode::Parent => json!("parent"),
        MultilineContainerMode::Always(on) => json!(on),
        MultilineContainerMode::FromDepth(depth) => json!(depth),
    }
}
fn format_json(f: &TomlFormat) -> Value {
    json!({
        "newLine": f.new_line.as_str(), "trailingNewline": f.trailing_newline, "trailingComma": f.trailing_comma,
        "bracketSpacing": f.bracket_spacing, "leadingBom": f.leading_bom, "inlineTableStart": f.inline_table_start,
        "truncateZeroTimeInDates": f.truncate_zero_time_in_dates, "useTabsForIndentation": f.use_tabs_for_indentation,
        "indentWidth": f.indent_width, "minimumDecimals": f.minimum_decimals,
        "minimumTimeDecimals": f.minimum_time_decimals, "updateOrder": f.update_order,
        "multilineTable": mode(f.multiline_table), "multilineArray": mode(f.multiline_array),
        "escapeSequenceUpperCase": f.escape_sequence_upper_case,
    })
}

/// Runs a recorded call as `Ok(result)` or `Err([name, message])`.
pub fn run(call: &Value) -> rt_core::Result<Value> {
    let text = |i: usize| call[i].as_str().unwrap();
    match text(0) {
        "parse" => Ok(encode_table(&parse_with(text(1), options(&call[2]))?)),
        "stringify" => Ok(json!(stringify_with(&decode(&call[1]), format(&call[2])?)?)),
        "patch" => Ok(json!(patch_with(text(1), &decode(&call[2]), format(&call[3])?)?)),
        "document" => document(call),
        "detect" => Ok(format_json(&TomlFormat::auto_detect(text(1)))),
        other => unreachable!("{other}"),
    }
}

/// The state after each step, up to the first that fails.
fn document(call: &Value) -> rt_core::Result<Value> {
    let state =
        |doc: &TomlDocument| Ok(json!([doc.to_toml_string(), encode_table(&doc.to_js_object()?), dump(doc.cst())]));
    let mut doc = TomlDocument::with_options(call[1].as_str().unwrap(), options(&call[2]))?;
    let mut states = vec![state(&doc)?];
    for step in call[3].as_array().unwrap() {
        let result = match step[0].as_str().unwrap() {
            "patch" => format(&step[2]).and_then(|format| doc.patch_with(&decode(&step[1]), format)),
            "update" => doc.update(step[1].as_str().unwrap()),
            _ => doc.overwrite(step[1].as_str().unwrap()),
        };
        match result.and_then(|()| state(&doc)) {
            Ok(state) => states.push(json!({"ok": state})),
            Err(e) => {
                states.push(json!({"err": [e.name(), e.message()]}));
                break;
            }
        }
    }
    Ok(json!(states))
}
fn dump(nodes: &[Node]) -> Value {
    let dump_one = |node: &Node| {
        let Location { start, end } = node.loc();
        let at = format!("{} {}:{}-{}:{}", node.node_type().as_str(), start.line, start.column, end.line, end.column);
        let children: Vec<Node> =
            node.key().into_iter().chain(node.value()).chain(node.item()).chain(node.items()).collect();
        let mut all = vec![json!(at), json!(&*node.raw())];
        if let Value::Array(children) = dump(&children) {
            all.extend(children);
        }
        Value::Array(all)
    };
    nodes.iter().map(dump_one).collect()
}

pub fn vectors(path: &str) -> Vec<Value> {
    let vectors: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(!vectors.is_empty());
    vectors
}
/// Checks every vector of a golden file, reporting the first few that differ.
pub fn check(path: &str) {
    let vectors = vectors(path);
    let mut failures = Vec::new();
    for (i, vector) in vectors.iter().enumerate() {
        let call = &vector["call"];
        let result = std::panic::catch_unwind(|| match run(call) {
            Ok(value) => ("ok", value),
            Err(e) => ("err", json!([e.name(), e.message()])),
        })
        .unwrap_or_else(|_| ("panic", Value::Null));
        let (kind, want) = match vector.get("ok") {
            Some(ok) => ("ok", if call[0] == "detect" { ok.clone() } else { shown(ok) }),
            None => ("err", vector["err"].clone()),
        };
        // Strings, so that key order counts.
        if (result.0, result.1.to_string()) != (kind, want.to_string()) {
            failures.push((
                i,
                call.to_string().len(),
                difference(call, &format!("{kind} {}", pretty(&want)), &format!("{} {}", result.0, pretty(&result.1))),
            ));
        }
    }
    let count = failures.len();
    failures.sort_by_key(|(_, size, _)| *size);
    let shown: Vec<String> = failures.into_iter().take(6).map(|(i, _, text)| format!("#{i} {text}")).collect();
    assert!(count == 0, "{path}: {count} of {} differ\n{}", vectors.len(), shown.join("\n"));
}
/// Both texts from shortly before the first character that differs.
fn difference(call: &Value, want: &str, got: &str) -> String {
    let same = want.chars().zip(got.chars()).take_while(|(want, got)| want == got).count().saturating_sub(200);
    let tail = |text: &str| text.chars().skip(same).take(600).collect::<String>();
    format!("--- {call}\nwant {}\n got {}", tail(want), tail(got))
}
fn pretty(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), |s| format!("\n{s}<EOF>"))
}
