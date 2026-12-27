//! `ZodError`, its issues, and the English error map. Port of zod/v3 `ZodError.js`, `locales/en.js`, `helpers/parseUtil.js`.
use indexmap::IndexMap;
use rt::json::{self, Map, Value};
use rt::num;
use serde::ser::{Serialize, SerializeMap, Serializer};
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// `z.ZodIssueCode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ZodIssueCode {
    InvalidType,
    InvalidLiteral,
    Custom,
    InvalidUnion,
    InvalidUnionDiscriminator,
    InvalidEnumValue,
    UnrecognizedKeys,
    InvalidArguments,
    InvalidReturnType,
    InvalidDate,
    InvalidString,
    TooSmall,
    TooBig,
    InvalidIntersectionTypes,
    NotMultipleOf,
    NotFinite,
}
impl ZodIssueCode {
    /// The code as it is on the wire: `"invalid_type"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidType => "invalid_type",
            Self::InvalidLiteral => "invalid_literal",
            Self::Custom => "custom",
            Self::InvalidUnion => "invalid_union",
            Self::InvalidUnionDiscriminator => "invalid_union_discriminator",
            Self::InvalidEnumValue => "invalid_enum_value",
            Self::UnrecognizedKeys => "unrecognized_keys",
            Self::InvalidArguments => "invalid_arguments",
            Self::InvalidReturnType => "invalid_return_type",
            Self::InvalidDate => "invalid_date",
            Self::InvalidString => "invalid_string",
            Self::TooSmall => "too_small",
            Self::TooBig => "too_big",
            Self::InvalidIntersectionTypes => "invalid_intersection_types",
            Self::NotMultipleOf => "not_multiple_of",
            Self::NotFinite => "not_finite",
        }
    }
}
impl fmt::Display for ZodIssueCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl Serialize for ZodIssueCode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}
impl PartialEq<&str> for ZodIssueCode {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// One step of an issue's `path`: an object key or an array index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}
impl PathSegment {
    /// `typeof segment === "string"`: the key, else `None`.
    pub fn as_key(&self) -> Option<&str> {
        match self {
            Self::Key(k) => Some(k),
            Self::Index(_) => None,
        }
    }
    /// `typeof segment === "number"`: the index, else `None`.
    pub fn as_index(&self) -> Option<usize> {
        match self {
            Self::Key(_) => None,
            Self::Index(i) => Some(*i),
        }
    }
}
impl fmt::Display for PathSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(k) => f.write_str(k),
            Self::Index(i) => write!(f, "{i}"),
        }
    }
}
impl Serialize for PathSegment {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Key(k) => s.serialize_str(k),
            Self::Index(i) => s.serialize_u64(*i as u64),
        }
    }
}
impl From<&str> for PathSegment {
    fn from(key: &str) -> Self {
        Self::Key(key.into())
    }
}
impl From<&String> for PathSegment {
    fn from(key: &String) -> Self {
        Self::Key(key.clone())
    }
}
impl From<String> for PathSegment {
    fn from(key: String) -> Self {
        Self::Key(key)
    }
}
impl From<usize> for PathSegment {
    fn from(index: usize) -> Self {
        Self::Index(index)
    }
}
impl PartialEq<str> for PathSegment {
    fn eq(&self, other: &str) -> bool {
        self.as_key() == Some(other)
    }
}
impl PartialEq<&str> for PathSegment {
    fn eq(&self, other: &&str) -> bool {
        self.as_key() == Some(other)
    }
}
impl PartialEq<usize> for PathSegment {
    fn eq(&self, other: &usize) -> bool {
        self.as_index() == Some(*other)
    }
}
/// `path.join(separator)`.
pub fn path_join(path: &[PathSegment], separator: &str) -> String {
    path.iter().map(PathSegment::to_string).collect::<Vec<_>>().join(separator)
}

/// One entry of `error.issues`. Serialises to the object JS holds, key order included.
#[derive(Clone, Debug, PartialEq)]
pub struct ZodIssue {
    pub code: ZodIssueCode,
    pub path: Vec<PathSegment>,
    pub message: String,
    /// `issue.unionErrors` of an `invalid_union`; empty for every other code.
    pub union_errors: Vec<ZodError>,
    /// Every key in JS order; the four fields above are placeholders here.
    raw: Map<String, Value>,
}
impl ZodIssue {
    /// Any key of the issue: `issue.get("expected")`, `"received"`, `"keys"`, `"options"`, `"minimum"`, `"fatal"`, …
    pub fn get(&self, key: &str) -> Option<Value> {
        self.raw.contains_key(key).then(|| match key {
            "code" => self.code.as_str().into(),
            "path" => json::to_value(&self.path),
            "message" => self.message.as_str().into(),
            "unionErrors" => json::to_value(&self.union_errors),
            _ => self.raw[key].clone(),
        })
    }
    /// `issue.keys` of an `unrecognized_keys`; empty for every other code.
    pub fn keys(&self) -> Vec<String> {
        let keys = self.raw.get("keys").and_then(Value::as_array);
        keys.into_iter().flatten().filter_map(|k| k.as_str().map(String::from)).collect()
    }
    /// `issue.path.join(separator)`.
    pub fn path_join(&self, separator: &str) -> String {
        path_join(&self.path, separator)
    }
}
impl Serialize for ZodIssue {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.raw.len()))?;
        for (key, value) in &self.raw {
            match key.as_str() {
                "code" => m.serialize_entry(key, &self.code)?,
                "path" => m.serialize_entry(key, &self.path)?,
                "message" => m.serialize_entry(key, &self.message)?,
                "unionErrors" => m.serialize_entry(key, &self.union_errors)?,
                _ => m.serialize_entry(key, value)?,
            }
        }
        m.end()
    }
}

/// What `ctx.addIssue(…)` and the object form of a `.refine` message take. Keys keep the order they are set in, as in the
/// JS literal: `{code, path, message}` is `IssueData::new(Custom).path(["a"]).message("x")`.
#[derive(Clone, Debug)]
pub struct IssueData {
    pub(crate) code: ZodIssueCode,
    pub(crate) path: Vec<PathSegment>,
    pub(crate) message: Option<String>,
    pub(crate) union_errors: Vec<ZodError>,
    pub(crate) raw: Map<String, Value>,
}
impl IssueData {
    /// `{ code }`.
    pub fn new(code: ZodIssueCode) -> Self {
        Self::blank(code).slot("code")
    }
    /// `{ code: z.ZodIssueCode.custom, message }`.
    pub fn custom(message: impl Into<String>) -> Self {
        Self::new(ZodIssueCode::Custom).message(message)
    }
    /// `{ code: z.ZodIssueCode.custom, path, message }`.
    pub fn custom_at<P: Into<PathSegment>>(path: impl IntoIterator<Item = P>, message: impl Into<String>) -> Self {
        Self::new(ZodIssueCode::Custom).path(path).message(message)
    }
    /// `message`: replaces the error map's text.
    pub fn message(self, message: impl Into<String>) -> Self {
        self.opt_message(Some(message.into()))
    }
    /// `message` that may be undefined (`None`): then the error map gives the text, in this place of the key order.
    pub fn opt_message(mut self, message: Option<String>) -> Self {
        self.message = message;
        self.slot("message")
    }
    /// `path`, relative to the value being refined.
    pub fn path<P: Into<PathSegment>>(mut self, path: impl IntoIterator<Item = P>) -> Self {
        self.path = path.into_iter().map(Into::into).collect();
        self.slot("path")
    }
    /// `fatal: true`: later refinements do not run.
    pub fn fatal(self) -> Self {
        self.set("fatal", true)
    }
    /// Any other key (`params`, `expected`, …).
    pub fn set(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.raw.insert(key.into(), value.into());
        self
    }
    /// An issue whose first key is not `code`.
    pub(crate) fn blank(code: ZodIssueCode) -> Self {
        Self { code, path: vec![], message: None, union_errors: vec![], raw: Map::new() }
    }
    /// Gives `code`, `path`, `message` or `unionErrors` its place in the key order.
    pub(crate) fn slot(self, key: &str) -> Self {
        self.set(key, Value::Null)
    }
}

/// What an error map sees beside the issue.
pub struct ErrorMapCtx<'a> {
    /// `ctx.data`: the value at the issue's path, `None` when undefined.
    pub data: Option<&'a Value>,
    /// `ctx.defaultError`: the text of the map below this one.
    pub default_error: &'a str,
}
/// `z.ZodErrorMap`: returns the message. The issue it gets has no `message` yet.
pub type ErrorMap = Rc<dyn Fn(&ZodIssue, &ErrorMapCtx) -> String>;

thread_local! { static OVERRIDE: RefCell<Option<ErrorMap>> = const { RefCell::new(None) }; }
/// `z.setErrorMap(map)`, for this thread.
pub fn set_error_map(map: ErrorMap) {
    OVERRIDE.with(|o| *o.borrow_mut() = Some(map));
}

/// `makeIssue`: later maps win; each sees the text so far.
pub(crate) fn make_issue(data: IssueData, mut path: Vec<PathSegment>, input: Option<&Value>, schema: Option<&ErrorMap>, contextual: Option<&ErrorMap>) -> ZodIssue {
    let IssueData { code, path: own, message, union_errors, mut raw } = data;
    path.extend(own);
    for slot in ["path", "message"] {
        if !raw.contains_key(slot) {
            raw.insert(slot.into(), Value::Null);
        }
    }
    let mut issue = ZodIssue { code, path, message: String::new(), union_errors, raw };
    issue.message = message.unwrap_or_else(|| {
        let global = OVERRIDE.with(|o| o.borrow().clone());
        let mut text = default_error_map(&issue);
        for map in [global.as_ref(), schema, contextual].into_iter().flatten() {
            text = map(&issue, &ErrorMapCtx { data: input, default_error: &text });
        }
        text
    });
    issue
}

/// `util.joinValues`: strings in quotes, `null` and `undefined` as nothing (`Array.join`).
pub(crate) fn join_values(values: &[Value], separator: &str) -> String {
    let texts = values.iter().map(|v| match v {
        Value::String(s) => format!("'{s}'"),
        Value::Null => String::new(),
        v => json::string(v),
    });
    texts.collect::<Vec<_>>().join(separator)
}

/// `z.defaultErrorMap`: zod's English text for an issue.
pub fn default_error_map(issue: &ZodIssue) -> String {
    let text = |key: &str| issue.raw.get(key).map_or("undefined".into(), json::string);
    let list = |key: &str| issue.raw.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let on = |key: &str| issue.raw.get(key).is_some_and(json::truthy);
    let kind = || issue.raw.get("type").and_then(Value::as_str).unwrap_or("");
    let number_bound = |more: &str| match (on("exact"), on("inclusive")) {
        (true, _) => "exactly equal to ".into(),
        (_, true) => format!("{more} than or equal to "),
        _ => format!("{more} than "),
    };
    match issue.code {
        ZodIssueCode::InvalidType if issue.raw.get("received").and_then(Value::as_str) == Some("undefined") => "Required".into(),
        ZodIssueCode::InvalidType => format!("Expected {}, received {}", text("expected"), text("received")),
        ZodIssueCode::InvalidLiteral => {
            format!("Invalid literal value, expected {}", issue.raw.get("expected").map_or("undefined".into(), json::stringify))
        }
        ZodIssueCode::UnrecognizedKeys => format!("Unrecognized key(s) in object: {}", join_values(list("keys"), ", ")),
        ZodIssueCode::InvalidUnion | ZodIssueCode::Custom => "Invalid input".into(),
        ZodIssueCode::InvalidUnionDiscriminator => format!("Invalid discriminator value. Expected {}", join_values(list("options"), " | ")),
        ZodIssueCode::InvalidEnumValue => {
            format!("Invalid enum value. Expected {}, received '{}'", join_values(list("options"), " | "), text("received"))
        }
        ZodIssueCode::InvalidArguments => "Invalid function arguments".into(),
        ZodIssueCode::InvalidReturnType => "Invalid function return type".into(),
        ZodIssueCode::InvalidDate => "Invalid date".into(),
        ZodIssueCode::InvalidString => match issue.raw.get("validation") {
            Some(Value::Object(v)) => {
                let of = |key: &str| v.get(key).map(json::string);
                if let Some(part) = of("includes") {
                    let at = of("position").map(|p| format!(" at one or more positions greater than or equal to {p}"));
                    format!("Invalid input: must include \"{part}\"{}", at.unwrap_or_default())
                } else if let Some(part) = of("startsWith") {
                    format!("Invalid input: must start with \"{part}\"")
                } else {
                    format!("Invalid input: must end with \"{}\"", of("endsWith").unwrap_or_default())
                }
            }
            Some(Value::String(v)) if v == "regex" => "Invalid".into(),
            _ => format!("Invalid {}", text("validation")),
        },
        ZodIssueCode::TooSmall => {
            let how = |inclusive: &'static str, exclusive: &'static str| match (on("exact"), on("inclusive")) {
                (true, _) => "exactly",
                (_, true) => inclusive,
                _ => exclusive,
            };
            match kind() {
                "array" => format!("Array must contain {} {} element(s)", how("at least", "more than"), text("minimum")),
                "string" => format!("String must contain {} {} character(s)", how("at least", "over"), text("minimum")),
                "number" | "bigint" => format!("Number must be {}{}", number_bound("greater"), text("minimum")),
                _ => "Invalid input".into(),
            }
        }
        ZodIssueCode::TooBig => {
            let how = |inclusive: &'static str, exclusive: &'static str| match (on("exact"), on("inclusive")) {
                (true, _) => "exactly",
                (_, true) => inclusive,
                _ => exclusive,
            };
            match kind() {
                "array" => format!("Array must contain {} {} element(s)", how("at most", "less than"), text("maximum")),
                "string" => format!("String must contain {} {} character(s)", how("at most", "under"), text("maximum")),
                "number" => format!("Number must be {} {}", how("less than or equal to", "less than"), text("maximum")),
                "bigint" => format!("BigInt must be {} {}", how("less than or equal to", "less than"), text("maximum")),
                _ => "Invalid input".into(),
            }
        }
        ZodIssueCode::InvalidIntersectionTypes => "Intersection results could not be merged".into(),
        ZodIssueCode::NotMultipleOf => format!("Number must be a multiple of {}", text("multipleOf")),
        ZodIssueCode::NotFinite => "Number must be finite".into(),
    }
}

/// `z.ZodError`: what `parse` throws and `safe_parse` returns. Serialises as `JSON.stringify(error)` does.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZodError {
    pub issues: Vec<ZodIssue>,
}
impl ZodError {
    /// `new z.ZodError(issues)`.
    pub fn new(issues: Vec<ZodIssue>) -> Self {
        Self { issues }
    }
    /// `new z.ZodError([issue])` of an issue made by hand.
    pub fn of(issue: IssueData) -> Self {
        Self::new(vec![make_issue(issue, vec![], None, None, None)])
    }
    /// `error.message`: the issues as JSON, indented by two.
    pub fn message(&self) -> String {
        json::stringify_pretty(&self.issues, 2)
    }
    /// `error.isEmpty`.
    pub fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }
    /// `error.issues[0]`.
    pub fn first(&self) -> Option<&ZodIssue> {
        self.issues.first()
    }
    /// `error.flatten()`.
    pub fn flatten(&self) -> FlattenedError {
        self.flatten_with(|i| i.message.clone())
    }
    /// `error.flatten(mapper)`.
    pub fn flatten_with<T>(&self, mapper: impl Fn(&ZodIssue) -> T) -> FlattenedError<T> {
        let mut out = FlattenedError { form_errors: vec![], field_errors: IndexMap::new() };
        for issue in &self.issues {
            match issue.path.first() {
                Some(first) => out.field_errors.entry(first.to_string()).or_default().push(mapper(issue)),
                None => out.form_errors.push(mapper(issue)),
            }
        }
        // A JS object lists integer-like keys first.
        out.field_errors.sort_by_cached_key(|key, _| array_index(key).map_or(u64::MAX, u64::from));
        out
    }
    /// `error.format()`: `{ _errors: [], field: { _errors: [message] } }`.
    pub fn format(&self) -> Value {
        self.format_with(|i| i.message.as_str().into())
    }
    /// `error.format(mapper)`.
    pub fn format_with(&self, mapper: impl Fn(&ZodIssue) -> Value) -> Value {
        let mut root = node();
        self.format_into(&mut root, &mapper);
        json::normalize(&mut root);
        root
    }
    fn format_into(&self, root: &mut Value, mapper: &dyn Fn(&ZodIssue) -> Value) {
        for issue in &self.issues {
            if issue.code == ZodIssueCode::InvalidUnion {
                issue.union_errors.iter().for_each(|e| e.format_into(root, mapper));
                continue;
            }
            let mut at = &mut *root;
            for step in &issue.path {
                let Value::Object(fields) = at else { return };
                at = fields.entry(step.to_string()).or_insert_with(node);
            }
            if let Some(Value::Array(errors)) = at.get_mut("_errors") {
                errors.push(mapper(issue));
            }
        }
    }
}
fn node() -> Value {
    serde_json::json!({ "_errors": [] })
}
/// The value of an integer-like key, as `Object.keys` orders them.
fn array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && num::to_string(n.into()) == key).then_some(n)
}
impl fmt::Display for ZodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}
impl std::error::Error for ZodError {}
impl Serialize for ZodError {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("issues", &self.issues)?;
        m.serialize_entry("name", "ZodError")?;
        m.end()
    }
}
/// `throw zodError`: `error instanceof z.ZodError` is `error.downcast_ref::<ZodError>()`.
impl rt::ErrorClass for ZodError {
    fn name(&self) -> Cow<'static, str> {
        "ZodError".into()
    }
    fn message(&self) -> String {
        self.message()
    }
    fn prints_message(&self) -> bool {
        true
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("issues".to_string(), json::to_value(&self.issues))])
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["issues", "addIssue()", "addIssues()", "name"]
    }
}

/// `error.flatten()`: `{ formErrors, fieldErrors }`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlattenedError<T = String> {
    pub form_errors: Vec<T>,
    pub field_errors: IndexMap<String, Vec<T>>,
}
