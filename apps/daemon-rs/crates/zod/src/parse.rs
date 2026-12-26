//! `_parse` of every kind, synchronously. Port of the sync branches of zod/v3 `types.js`.
use crate::error::{ErrorMap, IssueData, PathSegment, ZodError, ZodIssue, ZodIssueCode, join_values, make_issue};
use crate::formats;
use crate::schema::{ArrayDef, CatchCtx, Check, DiscriminatedDef, Effect, Kind, NumberCheck, ObjectDef, ParseParams, RefinementCtx, Schema, Status, StringCheck, UnknownKeys};
use crate::val::Val;
use rt::json::{self, Map, Value};
use rt::{num, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};

/// A `ParseReturnType`: `{ status, value }`.
#[derive(Clone)]
pub(crate) enum Parsed {
    Aborted,
    Dirty(Option<Value>),
    Valid(Option<Value>),
}
impl Parsed {
    /// `{ status: status.value, value }`.
    pub fn of(status: Status, value: Option<Value>) -> Parsed {
        match status {
            Status::Valid => Parsed::Valid(value),
            Status::Dirty => Parsed::Dirty(value),
            Status::Aborted => Parsed::Aborted,
        }
    }
}

/// `ctx.common`.
pub(crate) struct Common {
    pub issues: RefCell<Vec<ZodIssue>>,
    pub error_map: Option<ErrorMap>,
}
impl Common {
    pub fn new(error_map: Option<ErrorMap>) -> Common {
        Common { issues: RefCell::default(), error_map }
    }
    /// `{ ...ctx.common, issues: [] }`.
    pub fn child(&self) -> Common {
        Common::new(self.error_map.clone())
    }
    pub fn take(&self) -> Vec<ZodIssue> {
        self.issues.take()
    }
}

/// Where a value sits, as a list on the stack.
#[derive(Clone, Copy)]
pub(crate) enum Path<'a> {
    Root(&'a [PathSegment]),
    Key(&'a Path<'a>, &'a str),
    Index(&'a Path<'a>, usize),
}
impl Path<'_> {
    pub fn to_vec(self) -> Vec<PathSegment> {
        let (mut up, last) = match self {
            Path::Root(path) => return path.to_vec(),
            Path::Key(up, key) => (up.to_vec(), key.into()),
            Path::Index(up, index) => (up.to_vec(), index.into()),
        };
        up.push(last);
        up
    }
}

/// The context of one `_parse` call.
#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub schema: &'a Schema,
    pub data: Option<&'a Value>,
    pub path: Path<'a>,
    pub common: &'a Common,
}
impl<'a> Ctx<'a> {
    /// `addIssueToContext`.
    pub fn issue(&self, issue: IssueData) {
        let issue = make_issue(issue, self.path.to_vec(), self.data, self.schema.0.error_map.as_ref(), self.common.error_map.as_ref());
        self.common.issues.borrow_mut().push(issue);
    }
    pub fn expected(&self, expected: &str) -> Parsed {
        self.issue(IssueData::new(ZodIssueCode::InvalidType).set("expected", expected).set("received", parsed_type(self.data)));
        Parsed::Aborted
    }
    fn child(&self, schema: &'a Schema, data: Option<&'a Value>, path: Path<'a>) -> Parsed {
        parse(Ctx { schema, data, path, common: self.common })
    }
    /// The same value through another schema.
    fn inner(&self, schema: &'a Schema) -> Parsed {
        parse(Ctx { schema, ..*self })
    }
}

pub(crate) fn run(schema: &Schema, data: Option<&Value>, params: &ParseParams) -> Result<Option<Value>, ZodError> {
    let common = Common::new(params.error_map.clone());
    finish(parse(Ctx { schema, data, path: Path::Root(&params.path), common: &common }), &common)
}
pub(crate) fn finish(result: Parsed, common: &Common) -> Result<Option<Value>, ZodError> {
    match result {
        Parsed::Valid(value) => Ok(value),
        _ => Err(ZodError::new(common.take())),
    }
}

/// `getParsedType`.
pub(crate) fn parsed_type(data: Option<&Value>) -> &'static str {
    match data {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Array(_)) => "array",
        Some(v) => json::type_of(v),
    }
}

/// A recursive schema over input as deep as `rt::json` reads needs more than a thread's 2 MB.
pub(crate) fn deep<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(1 << 20, 16 << 20, f)
}
pub(crate) fn parse(cx: Ctx) -> Parsed {
    match cx.schema.0.kind {
        // Every recursion passes one of these.
        Kind::Object(_) | Kind::Array(_) | Kind::Lazy(_) | Kind::Tuple { .. } | Kind::Record { .. } => deep(|| parse_here(cx)),
        _ => parse_here(cx),
    }
}
fn parse_here(cx: Ctx) -> Parsed {
    match &cx.schema.0.kind {
        Kind::Array(def) => array(cx, def),
        Kind::Object(def) => object(cx, def),
        Kind::Union(options) => union(cx, options),
        Kind::DiscriminatedUnion(def) => match discriminate(cx, def) {
            Some(option) => cx.inner(option),
            None => Parsed::Aborted,
        },
        Kind::Intersection(left, right) => {
            let (left, right) = (cx.inner(left), cx.inner(right));
            intersect(cx, left, right)
        }
        Kind::Tuple { items, rest } => tuple(cx, items, rest.as_ref()),
        Kind::Record { key, value } => record(cx, key, value),
        Kind::Lazy(getter) => cx.inner(&getter()),
        Kind::Effects(schema, effect) => effects(cx, schema, effect),
        Kind::Optional(_) if cx.data.is_none() => Parsed::Valid(None),
        Kind::Nullable(_) if cx.data == Some(&Value::Null) => Parsed::Valid(Some(Value::Null)),
        Kind::Optional(s) | Kind::Nullable(s) | Kind::Branded(s) | Kind::Readonly(s) => cx.inner(s),
        Kind::Default(s, value) => match cx.data {
            Some(_) => cx.inner(s),
            None => parse(Ctx { schema: s, data: value().as_ref(), ..cx }),
        },
        Kind::Catch(s, value) => {
            let common = cx.common.child();
            match parse(Ctx { schema: s, common: &common, ..cx }) {
                Parsed::Valid(v) => Parsed::Valid(v),
                _ => Parsed::Valid(value(CatchCtx { error: ZodError::new(common.take()), input: Val(cx.data.cloned()) }).0),
            }
        }
        Kind::Pipeline(from, to) => match cx.inner(from) {
            Parsed::Valid(v) => parse(Ctx { schema: to, data: v.as_ref(), ..cx }),
            other => other,
        },
        _ => leaf(cx),
    }
}

/// The kinds without inner schemas, which parse the same in sync and async mode.
pub(crate) fn leaf(cx: Ctx) -> Parsed {
    let same = || Parsed::Valid(cx.data.cloned());
    match &cx.schema.0.kind {
        Kind::String { checks, coerce } => string(cx, checks, *coerce),
        Kind::Number { checks, coerce } => number(cx, checks, *coerce),
        Kind::Boolean { coerce: true } => Parsed::Valid(Some(json::truthy_opt(cx.data).into())),
        Kind::Boolean { .. } if matches!(cx.data, Some(Value::Bool(_))) => same(),
        Kind::Boolean { .. } => cx.expected("boolean"),
        Kind::Undefined | Kind::Void if cx.data.is_none() => Parsed::Valid(None),
        Kind::Undefined => cx.expected("undefined"),
        Kind::Void => cx.expected("void"),
        Kind::Null if cx.data == Some(&Value::Null) => same(),
        Kind::Null => cx.expected("null"),
        Kind::Any | Kind::Unknown => same(),
        Kind::Never => cx.expected("never"),
        Kind::Literal(value) => {
            if strict_equal(cx.data, value.as_ref()) {
                return same();
            }
            let mut issue = IssueData::blank(ZodIssueCode::InvalidLiteral);
            if let Some(received) = cx.data {
                issue = issue.set("received", received.clone());
            }
            issue = issue.slot("code");
            if let Some(expected) = value {
                issue = issue.set("expected", expected.clone());
            }
            cx.issue(issue);
            Parsed::Aborted
        }
        Kind::Enum(values) => match cx.data {
            Some(Value::String(s)) if values.iter().any(|v| v == s) => same(),
            data => not_in_enum(cx, values.iter().map(|v| v.as_str().into()).collect(), matches!(data, Some(Value::String(_)))),
        },
        Kind::NativeEnum(all) => {
            let number = |v: &Value| all.get(&json::string(v)).is_some_and(Value::is_number);
            let values: Vec<Value> = all.values().filter(|v| !number(v)).cloned().collect();
            match cx.data {
                Some(v) if (v.is_string() || v.is_number()) && values.iter().any(|x| strict_equal(Some(x), Some(v))) => same(),
                data => not_in_enum(cx, values, matches!(data, Some(Value::String(_) | Value::Number(_)))),
            }
        }
        Kind::EmptyV4 if matches!(cx.data, Some(Value::Object(_))) => Parsed::Valid(Some(Map::new().into())),
        Kind::EmptyV4 => {
            // zod 4's English, which the SDK's `types.js` sets.
            let received = match cx.data {
                None => "undefined",
                Some(Value::Null) => "null",
                Some(Value::Array(_)) => "array",
                Some(v) => json::type_of(v),
            };
            let message = format!("Invalid input: expected object, received {received}");
            let issue = IssueData::blank(ZodIssueCode::InvalidType).set("expected", "object").slot("code").slot("path").message(message);
            cx.issue(issue);
            Parsed::Aborted
        }
        _ => Parsed::Aborted,
    }
}

/// `a === b` where a schema value is a primitive: two objects are never the same one.
fn strict_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(Value::Array(_) | Value::Object(_)), _) => false,
        (a, b) => a == b,
    }
}

fn not_in_enum(cx: Ctx, values: Vec<Value>, right_type: bool) -> Parsed {
    cx.issue(if right_type {
        let received = cx.data.cloned().unwrap_or(Value::Null);
        IssueData::blank(ZodIssueCode::InvalidEnumValue).set("received", received).slot("code").set("options", values)
    } else {
        let expected = join_values(&values, " | ");
        IssueData::blank(ZodIssueCode::InvalidType).set("expected", expected).set("received", parsed_type(cx.data)).slot("code")
    });
    Parsed::Aborted
}

fn text(message: &Option<std::rc::Rc<str>>) -> Option<String> {
    message.as_deref().map(String::from)
}

/// `{ code, minimum | maximum, type, inclusive, exact, message }`.
fn size_issue(big: bool, limit: f64, kind: &str, inclusive: bool, exact: bool) -> IssueData {
    let (code, key) = if big { (ZodIssueCode::TooBig, "maximum") } else { (ZodIssueCode::TooSmall, "minimum") };
    IssueData::new(code).set(key, json::number(limit)).set("type", kind).set("inclusive", inclusive).set("exact", exact)
}

fn string(cx: Ctx, checks: &[Check<StringCheck>], coerce: bool) -> Parsed {
    let mut data: Cow<str> = match cx.data {
        Some(Value::String(s)) => Cow::Borrowed(s),
        Some(v) if coerce => Cow::Owned(json::string(v)),
        None if coerce => Cow::Borrowed("undefined"),
        _ => return cx.expected("string"),
    };
    let mut dirty = false;
    for check in checks {
        let invalid = |validation: Value, code_first: bool| {
            let issue = IssueData::blank(ZodIssueCode::InvalidString);
            match code_first {
                true => issue.slot("code").set("validation", validation),
                false => issue.set("validation", validation).slot("code"),
            }
        };
        let part = |key: &str, part: &str| Value::from(Map::from_iter([(key.to_string(), part.into())]));
        let issue = match &check.kind {
            StringCheck::Min(n) => ((str16::len(&data) as f64) < *n).then(|| size_issue(false, *n, "string", true, false)),
            StringCheck::Max(n) => (data.len() as f64 > *n && str16::len(&data) as f64 > *n).then(|| size_issue(true, *n, "string", true, false)),
            StringCheck::Length(n) => {
                let len = str16::len(&data) as f64;
                (len != *n).then(|| size_issue(len > *n, *n, "string", true, true))
            }
            StringCheck::Format(format) => (!formats::matches(format, &data)).then(|| {
                let name = formats::name(format);
                invalid(name.into(), matches!(name, "datetime" | "date" | "time"))
            }),
            StringCheck::Regex(re) => (!re.test(&data)).then(|| invalid("regex".into(), false)),
            StringCheck::Includes(p, from) => {
                let found = match from {
                    Some(from) => str16::index_of_from(&data, p, *from).is_some(),
                    None => data.contains(&**p),
                };
                (!found).then(|| {
                    let mut validation = part("includes", p);
                    if let Some(from) = from {
                        validation["position"] = (*from).into();
                    }
                    invalid(validation, true)
                })
            }
            StringCheck::StartsWith(p) => (!data.starts_with(&**p)).then(|| invalid(part("startsWith", p), true)),
            StringCheck::EndsWith(p) => (!data.ends_with(&**p)).then(|| invalid(part("endsWith", p), true)),
            StringCheck::Trim => {
                let trimmed = str16::trim(&data);
                if trimmed.len() != data.len() {
                    data = Cow::Owned(trimmed.to_string());
                }
                None
            }
            StringCheck::ToLowerCase => {
                data = Cow::Owned(data.to_lowercase());
                None
            }
            StringCheck::ToUpperCase => {
                data = Cow::Owned(data.to_uppercase());
                None
            }
        };
        if let Some(issue) = issue {
            dirty = true;
            let issue = issue.opt_message(text(&check.message));
            match &data {
                Cow::Borrowed(_) if !coerce => cx.issue(issue),
                changed => cx_with(cx, &Value::String(changed.to_string())).issue(issue),
            }
        }
    }
    let value = match (data, cx.data) {
        (Cow::Borrowed(_), Some(v @ Value::String(_))) => v.clone(),
        (data, _) => Value::String(data.into_owned()),
    };
    Parsed::of(if dirty { Status::Dirty } else { Status::Valid }, Some(value))
}
fn cx_with<'a>(cx: Ctx<'a>, data: &'a Value) -> Ctx<'a> {
    Ctx { data: Some(data), ..cx }
}

/// `(val % step)` on the decimals as written: 0.3 is a multiple of 0.1.
fn float_safe_remainder(value: f64, step: f64) -> f64 {
    let decimals = |n: f64| num::to_string(n).split('.').nth(1).map_or(0, str::len);
    let digits = decimals(value).max(decimals(step));
    let whole = |n: f64| num::parse_int(&num::to_fixed(n, digits).replacen('.', "", 1), 10);
    (whole(value) % whole(step)) / 10f64.powi(digits as i32)
}

fn number(cx: Ctx, checks: &[Check<NumberCheck>], coerce: bool) -> Parsed {
    let n = match cx.data {
        Some(v) if coerce => num::number_value(v),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        None if coerce => f64::NAN,
        _ => return cx.expected("number"),
    };
    let coerced = coerce.then(|| json::number(n));
    let cx = Ctx { data: coerced.as_ref().or(cx.data), ..cx };
    if n.is_nan() {
        cx.issue(IssueData::new(ZodIssueCode::InvalidType).set("expected", "number").set("received", "nan"));
        return Parsed::Aborted;
    }
    let mut status = Status::Valid;
    for check in checks {
        let issue = match check.kind {
            NumberCheck::Int => (!num::is_integer(n))
                .then(|| IssueData::new(ZodIssueCode::InvalidType).set("expected", "integer").set("received", "float")),
            NumberCheck::Min { value, inclusive } => {
                (if inclusive { n < value } else { n <= value }).then(|| size_issue(false, value, "number", inclusive, false))
            }
            NumberCheck::Max { value, inclusive } => {
                (if inclusive { n > value } else { n >= value }).then(|| size_issue(true, value, "number", inclusive, false))
            }
            NumberCheck::MultipleOf(step) => (float_safe_remainder(n, step) != 0.0)
                .then(|| IssueData::new(ZodIssueCode::NotMultipleOf).set("multipleOf", json::number(step))),
            NumberCheck::Finite => (!n.is_finite()).then(|| IssueData::new(ZodIssueCode::NotFinite)),
        };
        if let Some(issue) = issue {
            cx.issue(issue.opt_message(text(&check.message)));
            status = Status::Dirty;
        }
    }
    Parsed::of(status, cx.data.cloned())
}

/// The issues about an array's length, or `None` when the data is no array.
pub(crate) fn array_size<'a>(cx: Ctx<'a>, def: &ArrayDef) -> Option<(&'a [Value], Status)> {
    let Some(Value::Array(data)) = cx.data else {
        cx.expected("array");
        return None;
    };
    let len = data.len() as f64;
    let mut status = Status::Valid;
    let mut report = |issue: IssueData, check: &Check<f64>| {
        cx.issue(issue.opt_message(text(&check.message)));
        status = Status::Dirty;
    };
    if let Some(c) = def.exact.as_ref().filter(|c| len != c.kind) {
        report(size_issue(len > c.kind, c.kind, "array", true, true), c);
    }
    if let Some(c) = def.min.as_ref().filter(|c| len < c.kind) {
        report(size_issue(false, c.kind, "array", true, false), c);
    }
    if let Some(c) = def.max.as_ref().filter(|c| len > c.kind) {
        report(size_issue(true, c.kind, "array", true, false), c);
    }
    Some((data, status))
}
fn array(cx: Ctx, def: &ArrayDef) -> Parsed {
    let Some((data, status)) = array_size(cx, def) else { return Parsed::Aborted };
    let items = data.iter().enumerate().map(|(i, item)| cx.child(&def.item, Some(item), Path::Index(&cx.path, i)));
    merge_array(status, items.collect())
}
/// `ParseStatus.mergeArray`. An `undefined` item is held as `null`, which is how it stringifies.
pub(crate) fn merge_array(mut status: Status, results: Vec<Parsed>) -> Parsed {
    let mut out = Vec::with_capacity(results.len());
    for result in results {
        match result {
            Parsed::Aborted => return Parsed::Aborted,
            Parsed::Dirty(v) => {
                status = Status::Dirty;
                out.push(v.unwrap_or(Value::Null));
            }
            Parsed::Valid(v) => out.push(v.unwrap_or(Value::Null)),
        }
    }
    Parsed::of(status, Some(out.into()))
}
/// `ParseStatus.mergeObjectSync`. A key whose value is `undefined` is left out.
pub(crate) fn merge_object(mut status: Status, pairs: Vec<(Parsed, Parsed)>) -> Parsed {
    let mut out = Map::with_capacity(pairs.len());
    for (key, value) in pairs {
        let (Parsed::Dirty(k) | Parsed::Valid(k)) = &key else { return Parsed::Aborted };
        if matches!(value, Parsed::Aborted) {
            return Parsed::Aborted;
        }
        if matches!(key, Parsed::Dirty(_)) || matches!(value, Parsed::Dirty(_)) {
            status = Status::Dirty;
        }
        let k = match k {
            Some(Value::String(k)) => k.clone(),
            Some(k) => json::string(k),
            None => "undefined".into(),
        };
        if let Parsed::Dirty(Some(v)) | Parsed::Valid(Some(v)) = value {
            if k != "__proto__" {
                out.insert(k, v);
            }
        }
    }
    json::order_keys(&mut out);
    Parsed::of(status, Some(out.into()))
}
pub(crate) fn known(key: &str) -> Parsed {
    Parsed::Valid(Some(key.into()))
}

/// The keys the shape does not name, where they matter.
pub(crate) fn extra_keys<'a>(def: &ObjectDef, data: &'a Map<String, Value>) -> Vec<(&'a String, &'a Value)> {
    if def.catchall.is_none() && def.unknown_keys == UnknownKeys::Strip {
        return vec![];
    }
    data.iter().filter(|(key, _)| !def.shape.contains_key(*key)).collect()
}
/// `unrecognized_keys` of a strict object.
pub(crate) fn unrecognized(cx: Ctx, extra: &[(&String, &Value)]) -> Status {
    if extra.is_empty() {
        return Status::Valid;
    }
    let keys: Vec<Value> = extra.iter().map(|(k, _)| k.as_str().into()).collect();
    cx.issue(IssueData::new(ZodIssueCode::UnrecognizedKeys).set("keys", keys));
    Status::Dirty
}
fn object(cx: Ctx, def: &ObjectDef) -> Parsed {
    let Some(Value::Object(data)) = cx.data else { return cx.expected("object") };
    let extra = extra_keys(def, data);
    let mut pairs = Vec::with_capacity(def.shape.len() + extra.len());
    for (key, schema) in def.shape.iter() {
        pairs.push((known(key), cx.child(schema, data.get(key), Path::Key(&cx.path, key))));
    }
    let mut status = Status::Valid;
    match (&def.catchall, def.unknown_keys) {
        (Some(schema), _) => {
            for (key, value) in extra {
                pairs.push((known(key), cx.child(schema, Some(value), Path::Key(&cx.path, key))));
            }
        }
        (None, UnknownKeys::Passthrough) => pairs.extend(extra.into_iter().map(|(k, v)| (known(k), Parsed::Valid(Some(v.clone()))))),
        (None, UnknownKeys::Strict) => status = unrecognized(cx, &extra),
        (None, UnknownKeys::Strip) => {}
    }
    merge_object(status, pairs)
}
fn record(cx: Ctx, key: &Schema, value: &Schema) -> Parsed {
    let Some(Value::Object(data)) = cx.data else { return cx.expected("object") };
    let pairs = data.iter().map(|(k, v)| {
        let path = Path::Key(&cx.path, k);
        (cx.child(key, Some(&k.as_str().into()), path), cx.child(value, Some(v), path))
    });
    merge_object(Status::Valid, pairs.collect())
}

/// Checks a tuple's length; `None` when it does not parse further.
pub(crate) fn tuple_size<'a>(cx: Ctx<'a>, items: usize, rest: bool) -> Option<(&'a [Value], Status)> {
    let Some(Value::Array(data)) = cx.data else {
        cx.expected("array");
        return None;
    };
    let small = data.len() < items;
    if !small && (rest || data.len() == items) {
        return Some((data, Status::Valid));
    }
    let (code, key) = if small { (ZodIssueCode::TooSmall, "minimum") } else { (ZodIssueCode::TooBig, "maximum") };
    cx.issue(IssueData::new(code).set(key, items).set("inclusive", true).set("exact", false).set("type", "array"));
    (!small).then_some((data, Status::Dirty))
}
fn tuple(cx: Ctx, items: &[Schema], rest: Option<&Schema>) -> Parsed {
    let Some((data, status)) = tuple_size(cx, items.len(), rest.is_some()) else { return Parsed::Aborted };
    let results = data.iter().enumerate().filter_map(|(i, item)| Some(cx.child(items.get(i).or(rest)?, Some(item), Path::Index(&cx.path, i))));
    merge_array(status, results.collect())
}

fn union(cx: Ctx, options: &[Schema]) -> Parsed {
    let mut dirty = None;
    let mut failed = vec![];
    for option in options {
        let common = cx.common.child();
        let result = parse(Ctx { schema: option, common: &common, ..cx });
        let issues = common.take();
        match result {
            Parsed::Valid(v) => return Parsed::Valid(v),
            Parsed::Dirty(v) if dirty.is_none() => dirty = Some((v, issues)),
            _ => failed.push(issues),
        }
    }
    if let Some((value, issues)) = dirty {
        cx.common.issues.borrow_mut().extend(issues);
        return Parsed::Dirty(value);
    }
    no_option(cx, failed)
}
pub(crate) fn no_option(cx: Ctx, failed: Vec<Vec<ZodIssue>>) -> Parsed {
    let mut issue = IssueData::new(ZodIssueCode::InvalidUnion).slot("unionErrors");
    issue.union_errors = failed.into_iter().map(ZodError::new).collect();
    cx.issue(issue);
    Parsed::Aborted
}
/// The option a discriminated union parses with, or an issue.
pub(crate) fn discriminate<'a>(cx: Ctx, def: &'a DiscriminatedDef) -> Option<&'a Schema> {
    let Some(Value::Object(data)) = cx.data else {
        cx.expected("object");
        return None;
    };
    let value = data.get(&*def.discriminator);
    if let Some((_, option)) = def.map.iter().find(|(known, _)| strict_equal(value, known.as_ref())) {
        return def.options.get(*option);
    }
    let options: Vec<Value> = def.map.iter().map(|(v, _)| v.clone().unwrap_or(Value::Null)).collect();
    cx.issue(IssueData::new(ZodIssueCode::InvalidUnionDiscriminator).set("options", options).path([&*def.discriminator]));
    None
}

pub(crate) fn intersect(cx: Ctx, left: Parsed, right: Parsed) -> Parsed {
    let status = match (&left, &right) {
        (Parsed::Valid(_), Parsed::Valid(_)) => Status::Valid,
        _ => Status::Dirty,
    };
    let (Parsed::Valid(left) | Parsed::Dirty(left), Parsed::Valid(right) | Parsed::Dirty(right)) = (left, right) else {
        return Parsed::Aborted;
    };
    match merge_values(left, right) {
        Some(value) => Parsed::of(status, value),
        None => {
            cx.issue(IssueData::new(ZodIssueCode::InvalidIntersectionTypes));
            Parsed::Aborted
        }
    }
}
/// `mergeValues`: `None` when the two cannot be one value.
fn merge_values(a: Option<Value>, b: Option<Value>) -> Option<Option<Value>> {
    match (a, b) {
        (Some(Value::Object(mut a)), Some(Value::Object(b))) => {
            for (key, value) in b {
                let merged = match a.get_mut(&key) {
                    Some(mine) => merge_values(Some(mine.take()), Some(value))??,
                    None => value,
                };
                a.insert(key, merged);
            }
            json::order_keys(&mut a);
            Some(Some(a.into()))
        }
        (Some(Value::Array(a)), Some(Value::Array(b))) => {
            if a.len() != b.len() {
                return None;
            }
            let items: Option<Vec<Value>> = a.into_iter().zip(b).map(|(a, b)| merge_values(Some(a), Some(b))?).collect();
            Some(Some(items?.into()))
        }
        (a, b) => strict_equal(a.as_ref(), b.as_ref()).then_some(a),
    }
}

/// The `checkCtx` of an effect.
pub(crate) fn refinement_ctx<'a>(cx: &Ctx<'a>, status: Status) -> RefinementCtx<'a> {
    RefinementCtx {
        issues: &cx.common.issues,
        path: cx.path.to_vec(),
        data: cx.data,
        error_map: cx.schema.0.error_map.as_ref(),
        contextual: cx.common.error_map.as_ref(),
        status: Cell::new(status),
    }
}
fn effects(cx: Ctx, schema: &Schema, effect: &Effect) -> Parsed {
    match effect {
        Effect::Preprocess(f) => {
            let ctx = refinement_ctx(&cx, Status::Valid);
            let data = f(Val(cx.data.cloned()), &ctx);
            if ctx.status.get() == Status::Aborted {
                return Parsed::Aborted;
            }
            after_preprocess(ctx.status.get(), parse(Ctx { schema, data: data.as_ref(), ..cx }))
        }
        Effect::Refinement(f) => {
            let (status, value) = match cx.inner(schema) {
                Parsed::Aborted => return Parsed::Aborted,
                Parsed::Dirty(v) => (Status::Dirty, v),
                Parsed::Valid(v) => (Status::Valid, v),
            };
            let ctx = refinement_ctx(&cx, status);
            let value = Val(value);
            f(&value, &ctx);
            Parsed::of(ctx.status.get(), value.0)
        }
        Effect::Transform(f) => {
            let Parsed::Valid(value) = cx.inner(schema) else { return Parsed::Aborted };
            let ctx = refinement_ctx(&cx, Status::Valid);
            let value = f(Val(value), &ctx);
            Parsed::of(ctx.status.get(), value.0)
        }
    }
}
pub(crate) fn after_preprocess(status: Status, result: Parsed) -> Parsed {
    match result {
        Parsed::Valid(v) if status == Status::Dirty => Parsed::Dirty(v),
        other => other,
    }
}
