//! The part of `zod/v4` (3.25.76) that the schemas of [`crate::types`] use: they come as data, `schemas.json`, which
//! `tests/oracle/schemas.mjs` writes from the SDK itself. Not for schemas of one's own: those are the `zod` crate's.
use rt::json::{self, Map, Value};
use rt::{Regex, url::Url};
use serde::Deserialize;
use serde_json::json;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

/// One of the SDK's schemas, by its exported name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schema(pub(crate) &'static str);

/// What a v4 schema throws: `message` is the issues as JSON, indented by two, and so is `String(error)`.
#[derive(Clone, Debug, PartialEq)]
pub struct ZodError {
    /// `error.issues`: `{ code, …, path, message }` each.
    pub issues: Vec<Value>,
    /// Thrown by `schema.parse`: its name has no `$` then.
    classic: bool,
}
impl rt::ErrorClass for ZodError {
    fn name(&self) -> Cow<'static, str> {
        if self.classic { "ZodError" } else { "$ZodError" }.into()
    }
    fn message(&self) -> String {
        json::stringify_pretty(&self.issues, 2)
    }
    fn prints_message(&self) -> bool {
        true
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["issues", "addIssue()", "addIssues()", "name"]
    }
}

impl Schema {
    /// The exported name.
    pub fn name(self) -> &'static str {
        self.0
    }
    /// `schema.parse(value)`: known keys first, in the schema's order.
    pub fn parse(self, value: &Value) -> rt::Result<Value> {
        self.safe_parse(value).map_err(|e| ZodError { classic: true, ..e }.into())
    }
    /// `schema.safeParse(value)`.
    pub fn safe_parse(self, value: &Value) -> Result<Value, ZodError> {
        self.safe_parse_opt(Some(value))
    }
    /// `schema.safeParse(value)` of what may be `undefined`.
    pub fn safe_parse_opt(self, value: Option<&Value>) -> Result<Value, ZodError> {
        let out = Run { build: true }.go(self.node(), value)?;
        Ok(out.map_or(Value::Null, Cow::into_owned))
    }
    /// `schema.safeParse(value).success`.
    pub fn accepts(self, value: &Value) -> bool {
        Run { build: false }.go(self.node(), Some(value)).is_ok()
    }
    /// The literal its `method` is, if it is a request's or a notification's.
    pub fn method(self) -> Option<&'static str> {
        let Kind::Object { shape, .. } = &node(self.node()).kind else { return None };
        match &node(*shape.get("method")?).kind {
            Kind::Literal { values } => values.first()?.as_str(),
            _ => None,
        }
    }
    fn node(self) -> usize {
        // Every name there is comes from `types`, whose test looks all of them up.
        FILE.names.get(self.0).copied().unwrap_or(usize::MAX)
    }
}
/// Whether the SDK has a schema by this name, for the test of `types`.
#[cfg(test)]
pub(crate) fn names() -> Vec<&'static str> {
    FILE.names.keys().map(String::as_str).collect()
}

#[derive(Deserialize)]
struct File {
    names: HashMap<String, usize>,
    nodes: Vec<Node>,
}
#[derive(Deserialize)]
struct Node {
    #[serde(flatten)]
    kind: Kind,
    #[serde(default)]
    checks: Vec<Check>,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Kind {
    String,
    Number,
    Boolean,
    Null,
    Unknown,
    /// `z.custom(v => v !== null && typeof v === "object")`.
    AssertObject,
    Literal {
        values: Vec<Value>,
    },
    Optional {
        of: usize,
    },
    Default {
        of: usize,
        value: Value,
    },
    Array {
        of: usize,
    },
    Record {
        of: usize,
    },
    Union {
        of: Vec<usize>,
        /// The discriminator.
        on: Option<String>,
    },
    Intersection {
        of: [usize; 2],
    },
    Pipe {
        of: [usize; 2],
    },
    Transform {
        #[serde(rename = "fn")]
        with: Transform,
    },
    Object {
        shape: indexmap::IndexMap<String, usize>,
        #[serde(default)]
        rest: Rest,
    },
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Transform {
    /// `{}` stands for `{ form: {} }` in the elicitation capability.
    EmptyElicitation,
    NullAsUndefined,
}
#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Rest {
    #[default]
    Strip,
    Loose,
    Strict,
}
#[derive(Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
enum Check {
    Min { n: f64 },
    Max { n: f64 },
    MaxLength { n: usize },
    Int,
    Base64 { message: String },
    StartsWith { prefix: String },
    Url,
    Datetime { pattern: String },
}

static FILE: LazyLock<File> = LazyLock::new(|| {
    // Its own test reads it.
    serde_json::from_str(include_str!("schemas.json")).unwrap_or(File { names: HashMap::new(), nodes: vec![] })
});
static UNKNOWN: Node = Node { kind: Kind::Unknown, checks: vec![] };
fn node(i: usize) -> &'static Node {
    FILE.nodes.get(i).unwrap_or(&UNKNOWN)
}
/// `_zod.optin` and `_zod.optout` are both `"optional"`, `(in, out)`.
fn optional(i: usize) -> (bool, bool) {
    match &node(i).kind {
        Kind::Optional { .. } => (true, true),
        Kind::Default { .. } => (true, false),
        Kind::Union { of, .. } => (of.iter().any(|o| optional(*o).0), of.iter().any(|o| optional(*o).1)),
        Kind::Pipe { of: [from, to] } => (optional(*from).0, optional(*to).1),
        _ => (false, false),
    }
}

struct Issue {
    /// Its own keys, in order; `path` among them when it was made with one.
    fields: Map<String, Value>,
    path: Vec<Value>,
    message: String,
    /// `continue`: what comes after may still look at the value.
    goes_on: bool,
}
impl Issue {
    fn new(fields: Value, message: impl Into<String>) -> Self {
        let Value::Object(fields) = fields else { return Self::new(json!({}), message) };
        Self { fields, path: vec![], message: message.into(), goes_on: false }
    }
    fn go_on(self) -> Self {
        Self { goes_on: true, ..self }
    }
    /// `invalid_type`.
    fn expected(expected: &str, input: Option<&Value>) -> Self {
        let message = format!("Invalid input: expected {expected}, received {}", type_name(input));
        Self::new(json!({ "expected": expected, "code": "invalid_type" }), message)
    }
    /// `util.finalizeIssue`.
    fn done(mut self) -> Value {
        self.fields.insert("path".into(), self.path.into());
        self.fields.insert("message".into(), self.message.into());
        Value::Object(self.fields)
    }
}
fn type_name(input: Option<&Value>) -> &'static str {
    match input {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Array(_)) => "array",
        Some(v) => json::type_of(v),
    }
}
fn printed(value: &Value) -> String {
    match value {
        Value::String(s) => format!("\"{s}\""),
        v => json::string(v),
    }
}
impl From<Vec<Issue>> for ZodError {
    fn from(issues: Vec<Issue>) -> Self {
        Self { issues: issues.into_iter().map(Issue::done).collect(), classic: false }
    }
}

/// What a schema gives, `None` for `undefined`, or its issues.
type Out<'a> = Result<Option<Cow<'a, Value>>, Vec<Issue>>;
struct Run {
    /// Whether the value matters, or only that there is one.
    build: bool,
}
impl Run {
    fn go<'a>(&self, at: usize, input: Option<&'a Value>) -> Out<'a> {
        let Node { kind, checks } = node(at);
        if checks.is_empty() {
            return self.kind(kind, input);
        }
        let (value, mut issues) = match self.kind(kind, input) {
            Ok(v) => (v, vec![]),
            Err(issues) => (input.map(Cow::Borrowed), issues),
        };
        let mut aborted = !issues.is_empty();
        let mut out = value;
        for check in checks {
            let Some(value) = out.as_deref() else { break };
            // The length is looked at whatever came before, of anything that has one.
            if aborted && !matches!(check, Check::MaxLength { .. }) {
                continue;
            }
            match check.look(value) {
                Ok(None) => {}
                Ok(Some(new)) => out = Some(Cow::Owned(new)),
                Err(issue) => {
                    aborted |= !issue.goes_on;
                    issues.push(issue);
                }
            }
        }
        if issues.is_empty() { Ok(out) } else { Err(issues) }
    }
    fn kind<'a>(&self, kind: &'static Kind, input: Option<&'a Value>) -> Out<'a> {
        let same = || Ok(input.map(Cow::Borrowed));
        let expect = |ok: bool, what: &str| if ok { same() } else { Err(vec![Issue::expected(what, input)]) };
        match kind {
            Kind::Unknown => same(),
            Kind::String => expect(input.is_some_and(Value::is_string), "string"),
            Kind::Number => expect(input.is_some_and(Value::is_number), "number"),
            Kind::Boolean => expect(input.is_some_and(Value::is_boolean), "boolean"),
            Kind::Null => expect(input.is_some_and(Value::is_null), "null"),
            Kind::AssertObject => {
                if input.is_some_and(|v| v.is_object() || v.is_array()) {
                    return same();
                }
                Err(vec![Issue::new(json!({ "code": "custom", "path": [] }), "Invalid input")])
            }
            Kind::Literal { values } => {
                if input.is_some_and(|v| values.contains(v)) {
                    return same();
                }
                let message = match values.as_slice() {
                    [one] => format!("Invalid input: expected {}", printed(one)),
                    all => format!("Invalid option: expected one of {}", all.iter().map(printed).collect::<Vec<_>>().join("|")),
                };
                Err(vec![Issue::new(json!({ "code": "invalid_value", "values": values }), message)])
            }
            Kind::Optional { of } => match input {
                None if !optional(*of).0 => Ok(None),
                _ => self.go(*of, input),
            },
            Kind::Default { of, value } => match input {
                None => Ok(Some(Cow::Borrowed(value))),
                _ => Ok(Some(self.go(*of, input)?.unwrap_or(Cow::Borrowed(value)))),
            },
            Kind::Transform { with } => Ok(with.of(input).map(Cow::Borrowed)),
            Kind::Pipe { of: [from, to] } => match (&node(*from).kind, input) {
                (Kind::Transform { with }, _) => self.go(*to, with.of(input)),
                _ => {
                    self.go(*from, input)?;
                    self.go(*to, input)
                }
            },
            Kind::Array { of } => {
                let Some(Value::Array(list)) = input else { return Err(vec![Issue::expected("array", input)]) };
                let mut out = Vec::with_capacity(if self.build { list.len() } else { 0 });
                let mut issues = vec![];
                for (i, item) in list.iter().enumerate() {
                    match self.go(*of, Some(item)) {
                        Ok(v) if self.build => out.push(v.map_or(Value::Null, Cow::into_owned)),
                        Ok(_) => {}
                        Err(e) => prefixed(&mut issues, i.into(), e),
                    }
                }
                self.finish(input, Value::Array(out), issues)
            }
            Kind::Record { of } => {
                let Some(Value::Object(map)) = input else { return Err(vec![Issue::expected("record", input)]) };
                let mut out = Map::new();
                let mut issues = vec![];
                // A plain object is one whose constructor is not another's.
                if map.get("constructor").is_some_and(|c| !plain_constructor(c)) {
                    return Err(vec![Issue::expected("record", input)]);
                }
                for (key, item) in map.iter().filter(|(k, _)| *k != "__proto__") {
                    self.entry(&mut out, &mut issues, key, *of, Some(item));
                }
                self.finish(input, Value::Object(out), issues)
            }
            Kind::Object { shape, rest } => {
                let Some(Value::Object(map)) = input else { return Err(vec![Issue::expected("object", input)]) };
                let mut out = Map::new();
                let mut issues = vec![];
                for (key, of) in shape {
                    let item = map.get(key);
                    if item.is_none() && optional(*of) == (true, true) {
                        // What is not there is not wrong.
                        if let (Ok(Some(v)), true) = (self.go(*of, None), self.build) {
                            out.insert(key.clone(), v.into_owned());
                        }
                        continue;
                    }
                    self.entry(&mut out, &mut issues, key, *of, item);
                }
                let others = || map.iter().filter(|(k, _)| !shape.contains_key(*k));
                match rest {
                    Rest::Strip => {}
                    Rest::Loose if self.build => out.extend(others().filter(|(k, _)| *k != "__proto__").map(|(k, v)| (k.clone(), v.clone()))),
                    Rest::Loose => {}
                    Rest::Strict => {
                        let keys: Vec<Value> = others().map(|(k, _)| k.clone().into()).collect();
                        if !keys.is_empty() {
                            let s = if keys.len() > 1 { "s" } else { "" };
                            let list = keys.iter().map(printed).collect::<Vec<_>>().join(", ");
                            issues.push(Issue::new(json!({ "code": "unrecognized_keys", "keys": keys }), format!("Unrecognized key{s}: {list}")));
                        }
                    }
                }
                json::order_keys(&mut out);
                self.finish(input, Value::Object(out), issues)
            }
            Kind::Union { of, on: Some(on) } => {
                let Some(Value::Object(map)) = input else {
                    let mut issue = Issue::expected("object", input);
                    // This one is written the other way round.
                    issue.fields = Map::from_iter([("code".into(), "invalid_type".into()), ("expected".into(), "object".into())]);
                    return Err(vec![issue]);
                };
                let tag = map.get(on);
                let is_it = |option: &&usize| match &node(**option).kind {
                    Kind::Object { shape, .. } => shape.get(on).is_some_and(|t| self.go(*t, tag).is_ok()),
                    _ => false,
                };
                match of.iter().find(is_it) {
                    Some(option) => self.go(*option, input),
                    None => {
                        let fields = json!({ "code": "invalid_union", "errors": [], "note": "No matching discriminator", "path": [] });
                        let mut issue = Issue::new(fields, "Invalid input");
                        issue.path.push(on.clone().into());
                        Err(vec![issue])
                    }
                }
            }
            Kind::Union { of, on: None } => {
                let mut errors = vec![];
                for option in of {
                    match self.go(*option, input) {
                        Ok(v) => return Ok(v),
                        Err(e) if self.build => errors.push(Value::Array(ZodError::from(e).issues)),
                        Err(_) => {}
                    }
                }
                Err(vec![Issue::new(json!({ "code": "invalid_union", "errors": errors }), "Invalid input")])
            }
            Kind::Intersection { of: [left, right] } => {
                let (left, right) = (self.go(*left, input), self.go(*right, input));
                match (left, right) {
                    (Ok(l), Ok(r)) => Ok(match (l, r) {
                        (Some(l), Some(r)) => merged(&l, &r).map(Cow::Owned),
                        _ => None,
                    }),
                    (l, r) => Err(l.err().into_iter().chain(r.err()).flatten().collect()),
                }
            }
        }
    }
    fn finish<'a>(&self, input: Option<&'a Value>, out: Value, issues: Vec<Issue>) -> Out<'a> {
        match issues.is_empty() {
            true => Ok(if self.build { Some(Cow::Owned(out)) } else { input.map(Cow::Borrowed) }),
            false => Err(issues),
        }
    }
    fn entry(&self, out: &mut Map<String, Value>, issues: &mut Vec<Issue>, key: &str, of: usize, item: Option<&Value>) {
        match self.go(of, item) {
            Ok(Some(v)) if self.build => {
                out.insert(key.into(), v.into_owned());
            }
            Ok(_) => {}
            Err(e) => prefixed(issues, key.into(), e),
        }
    }
}
fn prefixed(issues: &mut Vec<Issue>, key: Value, new: Vec<Issue>) {
    issues.extend(new.into_iter().map(|mut i| {
        i.path.insert(0, key.clone());
        i
    }));
}
/// `isPlainObject` with an own `constructor`: its `prototype` must be an object with an `isPrototypeOf` of its own.
fn plain_constructor(c: &Value) -> bool {
    json::get_object(c, &["prototype"]).is_some_and(|p| p.contains_key("isPrototypeOf"))
}
impl Transform {
    fn of<'a>(&self, input: Option<&'a Value>) -> Option<&'a Value> {
        static FORM: LazyLock<Value> = LazyLock::new(|| json!({ "form": {} }));
        match (self, input) {
            (Self::EmptyElicitation, Some(Value::Object(o))) if o.is_empty() => Some(&FORM),
            (Self::NullAsUndefined, Some(Value::Null)) => None,
            _ => input,
        }
    }
}
impl Check {
    /// The value it puts in place of this one, if it does.
    fn look(&self, value: &Value) -> Result<Option<Value>, Issue> {
        let number = json::num(value).unwrap_or_default();
        let text = value.as_str().unwrap_or_default();
        match self {
            Self::Min { n } if number < *n => {
                let fields = json!({ "origin": "number", "code": "too_small", "minimum": json::number(*n), "inclusive": true });
                Err(Issue::new(fields, format!("Too small: expected number to be >={}", rt::num::to_string(*n))).go_on())
            }
            Self::Max { n } if number > *n => {
                let fields = json!({ "origin": "number", "code": "too_big", "maximum": json::number(*n), "inclusive": true });
                Err(Issue::new(fields, format!("Too big: expected number to be <={}", rt::num::to_string(*n))).go_on())
            }
            Self::MaxLength { n } => {
                let (origin, unit, length) = match value {
                    Value::Array(a) => ("array", Some("items"), a.len() as f64),
                    Value::String(s) => ("string", Some("characters"), rt::str16::len(s) as f64),
                    // An object with a `length`: compared as JS would.
                    v => match json::get(v, &["length"]) {
                        Some(length) => ("unknown", None, rt::num::number_value(length)),
                        None => return Ok(None),
                    },
                };
                if length <= *n as f64 {
                    return Ok(None);
                }
                let fields = json!({ "origin": origin, "code": "too_big", "maximum": n, "inclusive": true });
                let message = match unit {
                    Some(unit) => format!("Too big: expected {origin} to have <={n} {unit}"),
                    None => format!("Too big: expected {origin} to be <={n}"),
                };
                Err(Issue::new(fields, message).go_on())
            }
            Self::Int if !rt::num::is_integer(number) => {
                let message = "Invalid input: expected int, received number";
                Err(Issue::new(json!({ "expected": "int", "format": "safeint", "code": "invalid_type" }), message))
            }
            Self::Int if !rt::num::is_safe_integer(number) => {
                const MAX: i64 = 9007199254740991;
                let note = "Integers must be within the safe integer range.";
                let (fields, message) = if number > 0.0 {
                    (json!({ "code": "too_big", "maximum": MAX, "note": note, "origin": "int" }), format!("Too big: expected int to be <{MAX}"))
                } else {
                    (json!({ "code": "too_small", "minimum": -MAX, "note": note, "origin": "int" }), format!("Too small: expected int to be >-{MAX}"))
                };
                Err(Issue::new(fields, message).go_on())
            }
            Self::Base64 { message } if rt::base64::atob(text).is_err() => {
                Err(Issue::new(json!({ "code": "custom", "path": [] }), message).go_on())
            }
            Self::StartsWith { prefix } if !text.starts_with(prefix) => {
                let fields = json!({ "origin": "string", "code": "invalid_format", "format": "starts_with", "prefix": prefix });
                Err(Issue::new(fields, format!("Invalid string: must start with \"{prefix}\"")).go_on())
            }
            Self::Url => match Url::parse(text) {
                Ok(url) => {
                    let href = url.href();
                    let short = href.strip_suffix('/').filter(|_| !text.ends_with('/')).unwrap_or(href);
                    Ok((short != text).then(|| short.into()))
                }
                Err(_) => Err(Issue::new(json!({ "code": "invalid_format", "format": "url" }), "Invalid URL").go_on()),
            },
            Self::Datetime { pattern } => {
                thread_local!(static SEEN: std::cell::RefCell<HashMap<String, Option<Regex>>> = std::cell::RefCell::default());
                let ok = SEEN.with_borrow_mut(|seen| {
                    seen.entry(pattern.clone()).or_insert_with(|| Regex::new(pattern, "").ok()).as_ref().is_some_and(|r| r.test(text))
                });
                if ok {
                    return Ok(None);
                }
                // `RegExp.prototype.toString`.
                let fields = json!({ "origin": "string", "code": "invalid_format", "format": "datetime", "pattern": format!("/{pattern}/") });
                Err(Issue::new(fields, "Invalid ISO datetime").go_on())
            }
            _ => Ok(None),
        }
    }
}
/// `mergeValues` of two readings of one value: they never disagree, one may only lack keys of the other.
fn merged(a: &Value, b: &Value) -> Option<Value> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut out = x.clone();
            for (key, value) in y {
                let value = match x.get(key) {
                    Some(old) => merged(old, value).unwrap_or(Value::Null),
                    None => value.clone(),
                };
                out.insert(key.clone(), value);
            }
            Some(Value::Object(out))
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            Some(Value::Array(x.iter().zip(y).map(|(x, y)| merged(x, y).unwrap_or(Value::Null)).collect()))
        }
        _ => Some(a.clone()),
    }
}
