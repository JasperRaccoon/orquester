//! `util.inspect` of what the daemon passes to a logger beside its text (`logger.warn("x failed", { id, error })`), as `console`
//! prints it: plain data, so no classes, symbols or cycles.
use crate::errors::inspect_string;
use rt_core::Error;
use rt_js::{json::Value, num, str16};

const BREAK_LENGTH: usize = 80;
/// Deeper objects and arrays print as `[Object]` and `[Array]`.
const MAX_DEPTH: usize = 2;
/// An object holding at least this many levels is never put on one line.
const COMPACT: usize = 3;
const MAX_ARRAY_LENGTH: usize = 100;

/// One value of a logged object.
#[derive(Clone, Debug)]
pub enum Logged<'a> {
    Undefined,
    /// Printed as this port prints every logged error (`{error:?}`), not with a JS stack.
    Error(&'a Error),
    Value(Value),
}
impl<T: Into<Value>> From<T> for Logged<'_> {
    fn from(value: T) -> Self {
        Logged::Value(value.into())
    }
}
/// `x ?? undefined`.
impl<'a> Logged<'a> {
    pub fn or_undefined(value: Option<impl Into<Value>>) -> Logged<'a> {
        value.map_or(Logged::Undefined, |value| Logged::Value(value.into()))
    }
}

/// `util.inspect({ …fields })`. Append it to the line: `format!("x failed {}", inspect_fields(&[("id", id.into())]))`.
pub fn inspect_fields(fields: &[(&str, Logged<'_>)]) -> String {
    let mut deepest = 0;
    let output = fields
        .iter()
        .map(|(key, value)| {
            let shown = match value {
                Logged::Undefined => "undefined".to_owned(),
                Logged::Error(error) => format!("{error:?}"),
                Logged::Value(value) => inspect_at(value, 1, 2, &mut deepest),
            };
            format!("{}: {shown}", property_name(key))
        })
        .collect::<Vec<_>>();
    reduce(output, ['{', '}'], 0, deepest)
}
/// `util.inspect(value)`. Not reproduced: an array of more than six short elements, which Node lays out in columns, has one per line.
pub fn inspect(value: &Value) -> String {
    inspect_at(value, 0, 0, &mut 0)
}

/// `deepest`: the depth of the last object or array formatted.
fn inspect_at(value: &Value, depth: usize, indent: usize, deepest: &mut usize) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), |n| if n == 0.0 && n.is_sign_negative() { "-0".into() } else { num::to_string(n) }),
        Value::String(text) => {
            let length = str16::len(text);
            if length > 16 && length + indent + 4 > BREAK_LENGTH {
                text.split_inclusive('\n').map(inspect_string).collect::<Vec<_>>().join(&format!(" +\n{}", " ".repeat(indent + 2)))
            } else {
                inspect_string(text)
            }
        }
        Value::Array(list) if list.is_empty() => "[]".into(),
        Value::Object(map) if map.is_empty() => "{}".into(),
        Value::Array(_) if depth > MAX_DEPTH => "[Array]".into(),
        Value::Object(_) if depth > MAX_DEPTH => "[Object]".into(),
        Value::Array(list) => {
            *deepest = depth;
            let mut output: Vec<String> = list.iter().take(MAX_ARRAY_LENGTH).map(|item| inspect_at(item, depth + 1, indent + 2, deepest)).collect();
            if let Some(more) = list.len().checked_sub(MAX_ARRAY_LENGTH).filter(|more| *more > 0) {
                output.push(format!("... {more} more item{}", if more > 1 { "s" } else { "" }));
            }
            reduce(output, ['[', ']'], indent, *deepest - depth)
        }
        Value::Object(map) => {
            *deepest = depth;
            let output = map.iter().map(|(key, value)| format!("{}: {}", property_name(key), inspect_at(value, depth + 1, indent + 2, deepest))).collect();
            reduce(output, ['{', '}'], indent, *deepest - depth)
        }
    }
}

fn property_name(key: &str) -> String {
    let plain = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain { key.to_owned() } else { inspect_string(key) }
}

/// `reduceToSingleString`: on one line when it fits and holds fewer than [`COMPACT`] `levels`, else one entry per line.
fn reduce(output: Vec<String>, [open, close]: [char; 2], indent: usize, levels: usize) -> String {
    if output.is_empty() {
        return format!("{open}{close}");
    }
    if levels < COMPACT {
        let start = output.len() + indent + 1 + 10;
        let total = output.len() + start + output.iter().map(|entry| str16::len(entry)).sum::<usize>();
        if total <= BREAK_LENGTH && !output.iter().any(|entry| entry.contains('\n')) {
            return format!("{open} {} {close}", output.join(", "));
        }
    }
    let line = format!("\n{}", " ".repeat(indent));
    format!("{open}{line}  {}{line}{close}", output.join(&format!(",{line}  ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_js::json;

    /// Recorded with `util.inspect` on Node 24.22.1.
    #[test]
    fn plain_data_prints_as_node_prints_it() {
        for (value, expected) in CASES {
            assert_eq!(inspect(&json::parse(value).unwrap()), *expected, "{value}");
        }
    }

    #[test]
    fn fields_may_be_undefined_or_errors() {
        let error = Error::new("gone");
        let line = inspect_fields(&[("sessionId", "a".into()), ("status", 409.into()), ("code", Logged::or_undefined(None::<String>)), ("error", Logged::Error(&error))]);
        assert_eq!(line, "{ sessionId: 'a', status: 409, code: undefined, error: Error: gone }");
        assert_eq!(inspect_fields(&[]), "{}");
    }

    const CASES: &[(&str, &str)] = &[
        ("{\"parentId\":\"p\",\"mergeId\":\"m1\",\"attempts\":1,\"reason\":\"no\"}", "{ parentId: 'p', mergeId: 'm1', attempts: 1, reason: 'no' }"),
        ("{\"parentId\":\"8d1c4a52-7e0b-4c1b-9a53-0a4a5b8c1d2e\",\"mergeId\":\"0f8fad5b-d9cb-469f-a165-70867728950e\",\"attempts\":3,\"reason\":\"codex thread/start timed out after 30000ms\"}", "{\n  parentId: '8d1c4a52-7e0b-4c1b-9a53-0a4a5b8c1d2e',\n  mergeId: '0f8fad5b-d9cb-469f-a165-70867728950e',\n  attempts: 3,\n  reason: 'codex thread/start timed out after 30000ms'\n}"),
        ("{\"mergeIds\":[\"0f8fad5b-d9cb-469f-a165-70867728950e\"]}", "{ mergeIds: [ '0f8fad5b-d9cb-469f-a165-70867728950e' ] }"),
        ("{\"mergeIds\":[\"0f8fad5b-d9cb-469f-a165-70867728950e\",\"8d1c4a52-7e0b-4c1b-9a53-0a4a5b8c1d2e\"]}", "{\n  mergeIds: [\n    '0f8fad5b-d9cb-469f-a165-70867728950e',\n    '8d1c4a52-7e0b-4c1b-9a53-0a4a5b8c1d2e'\n  ]\n}"),
        ("{\"a\":{\"b\":{\"c\":{\"d\":1}}}}", "{ a: { b: { c: [Object] } } }"),
        ("{\"a\":{\"b\":{\"c\":{}}}}", "{ a: { b: { c: {} } } }"),
        ("{\"a\":[{\"b\":1}]}", "{ a: [ { b: 1 } ] }"),
        ("[]", "[]"),
        ("{}", "{}"),
        ("{\"1\":\"x\\\"'\",\"a-b\":\"it's\"}", "{ '1': `x\"'`, 'a-b': \"it's\" }"),
        ("{\"a\":null,\"b\":true,\"c\":1.5,\"d\":\"\"}", "{ a: null, b: true, c: 1.5, d: '' }"),
        ("{\"reason\":\"line one of a message\\nline two of the same message, which goes on\\nand on past the width of the line\"}", "{\n  reason: 'line one of a message\\n' +\n    'line two of the same message, which goes on\\n' +\n    'and on past the width of the line'\n}"),
        ("{\"reason\":\"short\\nline\"}", "{ reason: 'short\\nline' }"),
        ("[[1,2],{\"a\":\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}]", "[\n  [ 1, 2 ],\n  {\n    a: 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'\n  }\n]"),
        ("\"plain\\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"", "'plain\\n' +\n  'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'"),
        ("{\"x\":\"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\"}", "{ x: 'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy' }"),
        ("{\"x\":\"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\"}", "{ x: 'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy' }"),
        ("{\"x\":\"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\"}", "{ x: 'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy' }"),
        ("{\"x\":\"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\"}", "{\n  x: 'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy'\n}"),
    ];
}
