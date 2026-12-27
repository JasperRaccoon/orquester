//! `util.inspect` of plain data and of errors, as `console` prints them: what the daemon passes to a logger beside its text
//! (`logger.error("x failed", error)`, `logger.warn("x failed", { id, error })`). No classes, symbols or cycles.
use crate::error::{Error, Own};
use serde_json::Value;

const BREAK_LENGTH: usize = 80;
/// Deeper objects and arrays print as `[Object]` and `[Array]`, an error as its class.
const MAX_DEPTH: usize = 2;
/// An object holding at least this many levels is never put on one line.
const COMPACT: usize = 3;
const MAX_ARRAY_LENGTH: usize = 100;
/// Where Node lists an error's stack frames, which make it more than one line long. There are none here: [`finish`].
const FRAMES: &str = "\n    at \u{fdd0}";
/// Stands in an error's prop for a key that is there and undefined, which JSON cannot say.
pub const UNDEFINED: &str = "\u{fdd1}";

/// One value of a logged object.
#[derive(Clone, Debug)]
pub enum Logged<'a> {
    Undefined,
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
                Logged::Error(error) => error_at(error, 1, 2, &mut deepest),
                Logged::Value(value) => value_at(value, 1, 2, &mut deepest),
            };
            format!("{}: {shown}", property_name(key))
        })
        .collect::<Vec<_>>();
    finish(reduce(output, "", ['{', '}'], 0, deepest))
}
/// `util.inspect(value)`.
pub fn inspect(value: &Value) -> String {
    value_at(value, 0, 0, &mut 0)
}
/// `util.inspect(error)`: `Name: message`, then its own properties, its cause and an `AggregateError`'s errors, each on a line of
/// its own. This is also `{error:?}`. A JavaScript stack cannot be had: where text follows the frames, one line
/// `    at <anonymous>` holds their place, so every other line is Node's; where none does, there is no such line.
pub fn inspect_error(error: &Error) -> String {
    finish(error_at(error, 0, 0, &mut 0))
}
fn finish(text: String) -> String {
    if !text.contains('\u{fdd0}') {
        return text;
    }
    text.split('\n').filter(|line| !line.ends_with('\u{fdd0}')).collect::<Vec<_>>().join("\n").replace('\u{fdd0}', "<anonymous>")
}

/// `formatError` and what `formatRaw` puts behind it.
fn error_at(error: &Error, depth: usize, indent: usize, deepest: &mut usize) -> String {
    let base = if error.is_frameless() { format!("[{}]", improved(error)) } else { improved(error) + FRAMES };
    let base = base.replace('\n', &format!("\n{}", " ".repeat(indent)));
    let mut keys: Vec<(String, Own<'_>)> = error.own().into_iter().filter(|(key, _)| *key != "name").map(|(key, value)| (property_name(key), value)).collect();
    if let Some(cause) = error.cause()
        && !keys.iter().any(|(key, _)| key == "cause")
    {
        keys.push(("[cause]".into(), Own::Error(cause)));
    }
    if let Some(errors) = error.errors() {
        keys.push(("[errors]".into(), Own::Errors(errors)));
    }
    if keys.is_empty() {
        return base;
    }
    if depth > MAX_DEPTH {
        return format!("[{}]", error.class_name());
    }
    *deepest = depth;
    let mut output = vec![];
    for (key, value) in keys {
        let shown = match value {
            Own::Undefined => "undefined".into(),
            Own::Function => "[Function (anonymous)]".into(),
            Own::Error(error) => error_at(error, depth + 1, indent + 2, deepest),
            Own::Errors([]) => "[]".into(),
            Own::Errors(_) if depth + 1 > MAX_DEPTH => "[Array]".into(),
            Own::Errors(errors) => {
                *deepest = depth + 1;
                let output = errors.iter().map(|error| error_at(error, depth + 2, indent + 4, deepest)).collect();
                reduce(output, "", ['[', ']'], indent + 2, *deepest - depth - 1)
            }
            Own::Value(value) => value_at(&value, depth + 1, indent + 2, deepest),
        };
        output.push(format!("{key}: {shown}"));
    }
    reduce(output, &base, ['{', '}'], indent, *deepest - depth)
}
/// `improveStack` of the first line: the class is shown where its errors do not name it.
fn improved(error: &Error) -> String {
    let (head, name, class) = (error.head(), error.name(), error.class_name());
    if name == class || !name.ends_with("Error") {
        return head;
    }
    match head.strip_prefix(name) {
        Some(rest) if rest.is_empty() || rest.starts_with([':', '\n']) => {
            if class.contains(name) { format!("{class}{rest}") } else { format!("{class} [{name}]{rest}") }
        }
        _ => head,
    }
}

/// `deepest`: the depth of the last object or array formatted.
fn value_at(value: &Value, depth: usize, indent: usize, deepest: &mut usize) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), |n| if n == 0.0 && n.is_sign_negative() { "-0".into() } else { ryu_js::Buffer::new().format(n).to_owned() }),
        Value::String(text) if text == UNDEFINED => "undefined".into(),
        Value::String(text) => {
            let length = utf16_len(text);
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
            let mut output: Vec<String> = list.iter().take(MAX_ARRAY_LENGTH).map(|item| value_at(item, depth + 1, indent + 2, deepest)).collect();
            if let Some(more) = list.len().checked_sub(MAX_ARRAY_LENGTH).filter(|more| *more > 0) {
                output.push(format!("... {more} more item{}", if more > 1 { "s" } else { "" }));
            }
            let entries = output.len();
            if entries > 6 {
                output = group(output, list, indent);
            }
            // What is laid out in columns is never put on one line.
            let levels = if output.len() == entries { *deepest - depth } else { COMPACT };
            reduce(output, "", ['[', ']'], indent, levels)
        }
        Value::Object(map) => {
            *deepest = depth;
            let output = map.iter().map(|(key, value)| format!("{}: {}", property_name(key), value_at(value, depth + 1, indent + 2, deepest))).collect();
            reduce(output, "", ['{', '}'], indent, *deepest - depth)
        }
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}
fn property_name(key: &str) -> String {
    let plain = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match key {
        "__proto__" => "['__proto__']".into(),
        _ if plain => key.to_owned(),
        _ => inspect_string(key),
    }
}

/// `groupArrayElements`: more than six short entries in columns. A wide character counts as one column here.
fn group(output: Vec<String>, list: &[Value], indent: usize) -> Vec<String> {
    const SPACE: usize = 2;
    let count = if list.len() > MAX_ARRAY_LENGTH { output.len() - 1 } else { output.len() };
    let lengths: Vec<usize> = output[..count].iter().map(|entry| entry.chars().count()).collect();
    let (total, max) = (lengths.iter().map(|l| l + SPACE).sum::<usize>(), lengths.iter().copied().max().unwrap_or(0));
    let actual = max + SPACE;
    if actual * 3 + indent >= BREAK_LENGTH || (total as f64 / actual as f64 <= 5.0 && max > 6) {
        return output;
    }
    let bias = (actual as f64 - total as f64 / output.len() as f64).sqrt();
    let biased = (actual as f64 - 3.0 - bias).max(1.0);
    let square = ((2.5 * biased * count as f64).sqrt() / biased + 0.5).floor() as usize;
    let columns = square.min((BREAK_LENGTH - indent) / actual).min(COMPACT * 4).min(15);
    if columns <= 1 {
        return output;
    }
    let widths: Vec<usize> = (0..columns).map(|i| lengths.iter().skip(i).step_by(columns).copied().max().unwrap_or(0) + SPACE).collect();
    let numbers = list.iter().take(output.len()).all(Value::is_number);
    let mut lines: Vec<String> = output[..count]
        .chunks(columns)
        .map(|row| {
            let mut line = String::new();
            for (i, entry) in row.iter().enumerate() {
                let (last, width) = (i + 1 == row.len(), widths[i]);
                match (numbers, last) {
                    (true, true) => line.push_str(&format!("{entry:>0$}", width - SPACE)),
                    (true, false) => line.push_str(&format!("{:>1$}", format!("{entry}, "), width)),
                    (false, true) => line.push_str(entry),
                    (false, false) => line.push_str(&format!("{:<1$}", format!("{entry}, "), width)),
                }
            }
            line
        })
        .collect();
    lines.extend(output.into_iter().skip(count));
    lines
}

/// `reduceToSingleString`: on one line when it fits and holds fewer than [`COMPACT`] `levels`, else one entry per line.
/// `base` goes before the brace.
fn reduce(output: Vec<String>, base: &str, [open, close]: [char; 2], indent: usize, levels: usize) -> String {
    let braces = 1 + utf16_len(base);
    let base = if base.is_empty() { String::new() } else { format!("{base} ") };
    if output.is_empty() {
        return format!("{base}{open}{close}");
    }
    if levels < COMPACT && !base.contains('\n') {
        let start = output.len() + indent + braces + 10;
        let total = output.len() + start + output.iter().map(|entry| utf16_len(entry)).sum::<usize>();
        if total <= BREAK_LENGTH && !output.iter().any(|entry| entry.contains('\n')) {
            return format!("{base}{open} {} {close}", output.join(", "));
        }
    }
    let line = format!("\n{}", " ".repeat(indent));
    format!("{base}{open}{line}  {}{line}{close}", output.join(&format!(",{line}  ")))
}

/// `util.inspect(string)` for one line: single quotes unless the text holds one, control characters escaped.
pub fn inspect_string(s: &str) -> String {
    let quote = if !s.contains('\'') {
        '\''
    } else if !s.contains('"') {
        '"'
    } else if !s.contains('`') && !s.contains("${") {
        '`'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\x0B"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)) => out.push_str(&format!("\\x{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorClass;
    use serde_json::json;
    use std::borrow::Cow;

    /// Recorded with `util.inspect` on Node 24.22.1.
    #[test]
    fn plain_data_prints_as_node_prints_it() {
        for (value, expected) in CASES {
            assert_eq!(inspect(&serde_json::from_str(value).unwrap()), *expected, "{value}");
        }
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

    /// `class Named` whose errors call themselves `name`.
    struct Class(&'static str, &'static str);
    impl ErrorClass for Class {
        fn name(&self) -> Cow<'static, str> {
            self.1.into()
        }
        fn message(&self) -> String {
            "it is gone".into()
        }
        fn code(&self) -> Option<String> {
            Some("GONE".into())
        }
        fn class_name(&self) -> Cow<'static, str> {
            self.0.into()
        }
        fn own_keys(&self) -> &'static [&'static str] {
            &["detail", "code", "name"]
        }
    }

    /// Recorded with `util.inspect` on Node 24.22.1, the stack frames taken out: a line of them that ends in ` {` or `,` is `at <anonymous>` here.
    #[test]
    fn errors_print_as_node_prints_them() {
        let missing = || crate::error::system_error(libc::ENOENT, "open", Some("/x"), None);
        let nested = ["d", "c", "b", "a"].into_iter().fold(Error::new("e"), |cause, message| Error::new(message).with_cause(cause));
        let cases = [
            (Error::type_error("no"), "TypeError: no"),
            (
                missing().frameless(),
                "[Error: ENOENT: no such file or directory, open '/x'] {
  errno: -2,
  code: 'ENOENT',
  syscall: 'open',
  path: '/x'
}",
            ),
            (Error::new("x").with_code("Y").frameless(), "[Error: x] { code: 'Y' }"),
            (
                Error::type_error("fetch failed").with_cause(missing()),
                "TypeError: fetch failed
    at <anonymous> {
  [cause]: Error: ENOENT: no such file or directory, open '/x'
      at <anonymous> {
    errno: -2,
    code: 'ENOENT',
    syscall: 'open',
    path: '/x'
  }
}",
            ),
            (
                nested,
                "Error: a
    at <anonymous> {
  [cause]: Error: b
      at <anonymous> {
    [cause]: Error: c
        at <anonymous> {
      [cause]: [Error]
    }
  }
}",
            ),
            (
                Error::aggregate(vec![missing(), Error::new("two")], "").with_code("ENOENT"),
                "AggregateError [ENOENT]: 
    at <anonymous> {
  code: 'ENOENT',
  [errors]: [
    Error: ENOENT: no such file or directory, open '/x'
        at <anonymous> {
      errno: -2,
      code: 'ENOENT',
      syscall: 'open',
      path: '/x'
    },
    Error: two
  ]
}",
            ),
            (
                Error::new("line one\nline two").with_prop("list", (0..20).map(|i| i * 7).collect::<Vec<_>>()).with_prop("o", json!({ "a": { "b": {} }, "c": { "d": [1] } })),
                "Error: line one
line two
    at <anonymous> {
  list: [
     0,   7,  14,  21,  28,  35, 42,
    49,  56,  63,  70,  77,  84, 91,
    98, 105, 112, 119, 126, 133
  ],
  o: { a: { b: {} }, c: { d: [Array] } }
}",
            ),
            (Class("Named", "NamedError").into(), "Named [NamedError]: it is gone\n    at <anonymous> {\n  detail: undefined,\n  code: 'GONE'\n}"),
            (Class("QuietError", "Error").into(), "QuietError: it is gone\n    at <anonymous> {\n  detail: undefined,\n  code: 'GONE'\n}"),
            (Class("Refusal", "Error").into(), "Refusal [Error]: it is gone\n    at <anonymous> {\n  detail: undefined,\n  code: 'GONE'\n}"),
        ];
        for (error, expected) in cases {
            assert_eq!(format!("{error:?}"), expected);
        }
    }

    #[test]
    fn the_fields_of_a_logged_object_may_be_undefined_or_errors() {
        let (plain, refused) = (Error::new("gone"), Error::new("no").with_code("E"));
        assert_eq!(
            inspect_fields(&[("id", "a".into()), ("status", Logged::Undefined), ("error", Logged::Error(&plain))]),
            "{\n  id: 'a',\n  status: undefined,\n  error: Error: gone\n}"
        );
        assert_eq!(inspect_fields(&[("error", Logged::Error(&refused))]), "{\n  error: Error: no\n      at <anonymous> {\n    code: 'E'\n  }\n}");
    }
}
