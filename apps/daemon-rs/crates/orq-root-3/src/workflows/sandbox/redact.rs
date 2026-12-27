//! Port of apps/daemon/src/workflows/sandbox/redact.ts
//!
//! Automated workflows, secret redaction (spec §5.7).
//!
//! Every VALUE of every secret (≥ 4 characters; shorter ones are noise the UI warns about) is replaced by `«secret:NAME»` in
//! everything persisted or broadcast: block outputs, errors, logs and run events. Values only: object keys are left as written.
//! Longest values first, so a secret that contains another is replaced whole.
//!
//! Growing log files use byte-aware windows in `log_reader.rs`.
use indexmap::IndexMap;
use orq_workflows_1::workflows::contracts::Redactor;
use rt::json::{Map, Value};
use rt::{buffer, sort, str16};
use std::rc::Rc;

/// Values shorter than this (UTF-16 units) are never redacted (spec §5.7).
pub const MIN_REDACTED_SECRET_LENGTH: usize = 4;

/// One occurrence of a secret; `end` is excluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretMatch {
    pub start: usize,
    pub end: usize,
    pub name: String,
}

/// A [`Redactor`] that also says where the secrets are. An `Rc<dyn SecretRedactor>` coerces to `Rc<dyn Redactor>`.
pub trait SecretRedactor: Redactor {
    /// The longest redacted value, in UTF-8 bytes (0 with nothing to redact).
    fn max_secret_bytes(&self) -> usize;
    /// Every occurrence in `text`, left to right, non-overlapping, the longest value at a position. Positions in UTF-16 units.
    fn matches(&self, text: &str) -> Vec<SecretMatch>;
    /// The same over raw bytes (UTF-8), positions in bytes: for log files, whose bytes need not be valid UTF-8 and whose offsets
    /// must never drift through a decode/encode round trip.
    fn byte_matches(&self, bytes: &[u8]) -> Vec<SecretMatch>;
}

/// What stands for a secret's value.
pub fn secret_placeholder(name: &str) -> String {
    format!("«secret:{name}»")
}

/// `createRedactor`'s object.
struct ValueRedactor {
    /// `(value, name)`, the longest value first; the first name (sorted) wins for a value shared by two secrets. TS also builds a
    /// `RegExp` of the values: its matches are the byte search's.
    values: Vec<(String, String)>,
    max_secret_bytes: usize,
}

impl ValueRedactor {
    fn deep(&self, value: Value, depth: usize) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(&text)),
            value if depth > 256 => value,
            Value::Array(items) => items.into_iter().map(|item| self.deep(item, depth + 1)).collect(),
            Value::Object(fields) => {
                let mut out = Map::new();
                for (key, item) in fields {
                    // `out["__proto__"] = …` sets no key in JS.
                    if key != "__proto__" {
                        out.insert(key, self.deep(item, depth + 1));
                    }
                }
                Value::Object(out)
            }
            value => value,
        }
    }
}

impl Redactor for ValueRedactor {
    fn text(&self, value: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for found in self.byte_matches(value.as_bytes()) {
            out.push_str(value.get(at..found.start).unwrap_or(""));
            out.push_str(&secret_placeholder(&found.name));
            at = found.end;
        }
        out.push_str(value.get(at..).unwrap_or(""));
        out
    }
    fn value(&self, value: Value) -> Value {
        if self.values.is_empty() { value } else { self.deep(value, 0) }
    }
}
impl SecretRedactor for ValueRedactor {
    fn max_secret_bytes(&self) -> usize {
        self.max_secret_bytes
    }
    fn matches(&self, text: &str) -> Vec<SecretMatch> {
        self.byte_matches(text.as_bytes())
            .into_iter()
            .map(|found| SecretMatch { start: str16::unit_index(text, found.start), end: str16::unit_index(text, found.end), name: found.name })
            .collect()
    }
    fn byte_matches(&self, bytes: &[u8]) -> Vec<SecretMatch> {
        if self.values.is_empty() || bytes.len() < MIN_REDACTED_SECRET_LENGTH {
            return Vec::new();
        }
        let mut all: Vec<(usize, usize, &String)> = Vec::new();
        for (value, name) in &self.values {
            let mut from = 0;
            while let Some(at) = buffer::index_of(bytes, value.as_bytes(), from) {
                all.push((at, at + value.len(), name));
                from = at + 1;
            }
        }
        // Leftmost first, the longest at a position (the regex's own choice), then non-overlapping.
        all.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut picked = Vec::new();
        let mut last_end = 0;
        for (start, end, name) in all {
            if start >= last_end {
                picked.push(SecretMatch { start, end, name: name.clone() });
                last_end = end;
            }
        }
        picked
    }
}

/// A redactor of `secrets` (name → value).
pub fn create_redactor(secrets: &IndexMap<String, String>) -> Rc<dyn SecretRedactor> {
    let mut names: Vec<&String> = secrets.keys().collect();
    sort::sort(&mut names);
    let mut by_value: IndexMap<&String, &String> = IndexMap::new();
    for name in names {
        let Some(value) = secrets.get(name).filter(|value| str16::len(value) >= MIN_REDACTED_SECRET_LENGTH) else { continue };
        by_value.entry(value).or_insert(name);
    }
    let mut values: Vec<(String, String)> = by_value.into_iter().map(|(value, name)| (value.clone(), name.clone())).collect();
    sort::sort_by(&mut values, |(a, _), (b, _)| str16::len(b).cmp(&str16::len(a)).then_with(|| str16::compare(a, b)));
    let max_secret_bytes = values.iter().map(|(value, _)| value.len()).max().unwrap_or(0);
    Rc::new(ValueRedactor { values, max_secret_bytes })
}

/// Every secret value in a context value replaced by its placeholder, in strings and in object keys, since `{{ trigger }}` renders
/// keys too.
pub fn redact_context_value(value: Value, redactor: &dyn SecretRedactor) -> Value {
    redact_context(value, redactor, 0)
}

fn redact_context(value: Value, redactor: &dyn SecretRedactor, depth: usize) -> Value {
    match value {
        Value::String(text) => Value::String(redactor.text(&text)),
        value if depth > 256 => value,
        Value::Array(items) => items.into_iter().map(|item| redact_context(item, redactor, depth + 1)).collect(),
        Value::Object(fields) => {
            let mut out = Map::new();
            for (key, item) in fields {
                out.insert(redactor.text(&key), redact_context(item, redactor, depth + 1));
            }
            Value::Object(out)
        }
        value => value,
    }
}

#[cfg(test)]
#[path = "redact_test.rs"]
mod redact_test;
