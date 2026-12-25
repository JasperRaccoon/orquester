//! `zodToJsonSchema`. Port of zod-to-json-schema 3.25 with the options the daemon and the MCP SDK pass; its target is
//! JSON Schema draft 7 (`jsonSchema7`) and every other option has the package's default.
use crate::formats::{CIDR_V4, CIDR_V6, JWT};
use crate::parse::parsed_type;
use crate::schema::{ArrayDef, Check, Format, IpVersion, Kind, NumberCheck, ObjectDef, Schema, StringCheck, UnknownKeys};
use rt::json::{self, Map, Value};
use serde_json::json;
use std::cell::RefCell;

type Json = Map<String, Value>;

/// `$refStrategy`: what stands where a schema object is met a second time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefStrategy {
    /// `{ "$ref": "#/properties/a" }`.
    #[default]
    Root,
    /// `{ "$ref": "1/a" }`, counted from the place itself.
    Relative,
    /// The schema again; a recursive one becomes `{}`.
    None,
    /// `{}`.
    Seen,
}
/// `pipeStrategy`: which side of a `.pipe()` is described.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PipeStrategy {
    /// Both, as `allOf`.
    #[default]
    All,
    Input,
    Output,
}
/// The options of `zod_to_json_schema`; `Default` is no options.
#[derive(Clone, Copy, Debug, Default)]
pub struct JsonSchemaOptions {
    pub ref_strategy: RefStrategy,
    pub pipe_strategy: PipeStrategy,
    /// Leaves options that accept anything out of an `anyOf`.
    pub strict_unions: bool,
}

/// `zodToJsonSchema(schema, options)`, `$schema` last.
///
/// A schema object used twice becomes a `$ref` unless `ref_strategy` is `None`, so a TS `const` schema must be one Rust
/// schema (`zod::schema!`) and not a function that builds a new one per call. Every field is also parsed with
/// `undefined`, as the package does to tell whether it is optional: closures must bear that.
pub fn zod_to_json_schema(schema: &Schema, options: &JsonSchemaOptions) -> Value {
    let refs = Refs { options, seen: &RefCell::default(), path: vec!["#".into()], property: None };
    let mut out = parse_def(schema, &refs).unwrap_or_default();
    out.insert("$schema".into(), "http://json-schema.org/draft-07/schema#".into());
    out.into()
}

struct Refs<'a> {
    options: &'a JsonSchemaOptions,
    seen: &'a RefCell<Vec<(Schema, Vec<String>)>>,
    path: Vec<String>,
    property: Option<Vec<String>>,
}
impl Refs<'_> {
    fn at(&self, steps: &[&str]) -> Self {
        let path = self.path.iter().cloned().chain(steps.iter().map(|s| s.to_string())).collect();
        Refs { options: self.options, seen: self.seen, path, property: self.property.clone() }
    }
}

fn parse_def(schema: &Schema, refs: &Refs) -> Option<Json> {
    let seen = refs.seen.borrow().iter().find(|(s, _)| s.same(schema)).map(|(_, path)| path.clone());
    if let Some(found) = seen.and_then(|path| reference(path, refs)) {
        return Some(found);
    }
    {
        let mut seen = refs.seen.borrow_mut();
        seen.retain(|(s, _)| !s.same(schema));
        seen.push((schema.clone(), refs.path.clone()));
    }
    let mut out = select(schema, refs)?;
    if let Some(text) = schema.description().filter(|d| !d.is_empty()) {
        out.insert("description".into(), text.into());
    }
    Some(out)
}
fn reference(path: Vec<String>, refs: &Refs) -> Option<Json> {
    let to = |target: String| Some(Json::from_iter([("$ref".to_string(), target.into())]));
    match refs.options.ref_strategy {
        RefStrategy::Root => to(path.join("/")),
        RefStrategy::Relative => {
            let same = refs.path.iter().zip(&path).take_while(|(a, b)| a == b).count();
            let up = std::iter::once((refs.path.len() - same).to_string());
            to(up.chain(path[same..].iter().cloned()).collect::<Vec<_>>().join("/"))
        }
        RefStrategy::None | RefStrategy::Seen => {
            if path.len() < refs.path.len() && refs.path.starts_with(&path) {
                eprintln!("Recursive reference detected at {}! Defaulting to any", refs.path.join("/"));
                return Some(Json::new());
            }
            (refs.options.ref_strategy == RefStrategy::Seen).then(Json::new)
        }
    }
}
fn object(value: Value) -> Option<Json> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// `selectParser`.
fn select(schema: &Schema, refs: &Refs) -> Option<Json> {
    match &schema.0.kind {
        Kind::String { checks, .. } => Some(string(checks)),
        Kind::Number { checks, .. } => Some(number(checks)),
        Kind::Boolean { .. } => object(json!({ "type": "boolean" })),
        Kind::Undefined | Kind::Never => object(json!({ "not": {} })),
        Kind::Null => object(json!({ "type": "null" })),
        Kind::Any | Kind::Unknown => Some(Json::new()),
        Kind::Void => None,
        Kind::Array(def) => Some(array(def, refs)),
        Kind::Object(def) => Some(object_def(def, refs)),
        Kind::EmptyV4 => object(json!({ "type": "object", "properties": {} })),
        Kind::Union(options) => union(options, refs),
        Kind::DiscriminatedUnion(def) => union(&def.options, refs),
        Kind::Intersection(left, right) => intersection(left, right, refs),
        Kind::Tuple { items, rest } => {
            let list = items.iter().enumerate().filter_map(|(i, s)| parse_def(s, &refs.at(&["items", &i.to_string()])));
            let list: Vec<Value> = list.map(Into::into).collect();
            let mut out = object(json!({ "type": "array", "minItems": items.len() }))?;
            match rest {
                Some(rest) => {
                    out.insert("items".into(), list.into());
                    if let Some(rest) = parse_def(rest, &refs.at(&["additionalItems"])) {
                        out.insert("additionalItems".into(), rest.into());
                    }
                }
                None => {
                    out.insert("maxItems".into(), items.len().into());
                    out.insert("items".into(), list.into());
                }
            }
            Some(out)
        }
        Kind::Record { key, value } => {
            let values = parse_def(value, &refs.at(&["additionalProperties"])).map_or(true.into(), Value::from);
            let mut out = object(json!({ "type": "object", "additionalProperties": values }))?;
            let names = match &key.0.kind {
                Kind::String { checks, .. } if !checks.is_empty() => Some(string(checks)),
                Kind::Enum(values) => object(json!({ "enum": &**values })),
                Kind::Branded(inner) => match &inner.0.kind {
                    Kind::String { checks, .. } if !checks.is_empty() => parse_def(inner, refs),
                    _ => None,
                },
                _ => None,
            };
            if let Some(mut names) = names {
                json::delete(&mut names, "type");
                out.insert("propertyNames".into(), names.into());
            }
            Some(out)
        }
        Kind::Lazy(getter) => parse_def(&getter(), refs),
        Kind::Literal(value) => match value {
            Some(v @ (Value::String(_) | Value::Number(_) | Value::Bool(_))) => object(json!({ "type": json::type_of(v), "const": v })),
            Some(Value::Array(_)) => object(json!({ "type": "array" })),
            _ => object(json!({ "type": "object" })),
        },
        Kind::Enum(values) => object(json!({ "type": "string", "enum": &**values })),
        Kind::NativeEnum(all) => {
            let values: Vec<&Value> = all.values().filter(|v| !all.get(&json::string(v)).is_some_and(Value::is_number)).collect();
            let kind = match (values.iter().any(|v| v.is_string()), values.iter().any(|v| v.is_number())) {
                (true, false) => json!("string"),
                (false, true) => json!("number"),
                _ => json!(["string", "number"]),
            };
            object(json!({ "type": kind, "enum": values }))
        }
        Kind::Optional(inner) => {
            if refs.property.as_ref() == Some(&refs.path) {
                return parse_def(inner, refs);
            }
            let inner = parse_def(inner, &refs.at(&["anyOf", "1"]));
            Some(inner.and_then(|inner| object(json!({ "anyOf": [{ "not": {} }, inner] }))).unwrap_or_default())
        }
        Kind::Nullable(inner) => match primitive(inner) {
            Some(kind) => object(json!({ "type": [kind, "null"] })),
            None => {
                let inner = parse_def(inner, &refs.at(&["anyOf", "0"]))?;
                object(json!({ "anyOf": [inner, { "type": "null" }] }))
            }
        },
        Kind::Default(inner, value) => {
            let mut out = parse_def(inner, refs).unwrap_or_default();
            if let Some(value) = value().0 {
                out.insert("default".into(), value);
            }
            Some(out)
        }
        Kind::Effects(s, _) | Kind::Catch(s, _) | Kind::Branded(s) | Kind::Readonly(s) => parse_def(s, refs),
        Kind::Pipeline(from, to) => match refs.options.pipe_strategy {
            PipeStrategy::Input => parse_def(from, refs),
            PipeStrategy::Output => parse_def(to, refs),
            PipeStrategy::All => {
                let a = parse_def(from, &refs.at(&["allOf", "0"]));
                let b = parse_def(to, &refs.at(&["allOf", if a.is_some() { "1" } else { "0" }]));
                object(json!({ "allOf": a.into_iter().chain(b).collect::<Vec<_>>() }))
            }
        },
    }
}

/// `primitiveMappings` for a schema without checks.
fn primitive(schema: &Schema) -> Option<&'static str> {
    match &schema.0.kind {
        Kind::String { checks, .. } if checks.is_empty() => Some("string"),
        Kind::Number { checks, .. } if checks.is_empty() => Some("number"),
        Kind::Boolean { .. } => Some("boolean"),
        Kind::Null => Some("null"),
        _ => None,
    }
}
/// One type as itself, several as a list; each once.
fn one_or_many(types: impl Iterator<Item = &'static str>) -> Value {
    let mut unique: Vec<&str> = vec![];
    types.for_each(|t| if !unique.contains(&t) { unique.push(t) });
    match unique[..] {
        [one] => one.into(),
        _ => unique.into(),
    }
}
fn union(options: &[Schema], refs: &Refs) -> Option<Json> {
    let primitives: Vec<_> = options.iter().filter_map(primitive).collect();
    if primitives.len() == options.len() {
        return match options.is_empty() {
            true => Some(Json::new()),
            false => object(json!({ "type": one_or_many(primitives.into_iter()) })),
        };
    }
    let literal = |s: &Schema| matches!(s.0.kind, Kind::Literal(_)) && s.description().is_none_or(str::is_empty);
    if options.iter().all(literal) {
        let scalar = |s: &Schema| s.value().filter(|v| !v.is_array() && !v.is_object()).cloned();
        let values: Vec<Value> = options.iter().filter_map(scalar).collect();
        if values.len() == options.len() {
            let kind = one_or_many(values.iter().map(|v| parsed_type(Some(v))));
            let mut unique: Vec<Value> = vec![];
            values.into_iter().for_each(|v| if !unique.contains(&v) { unique.push(v) });
            return object(json!({ "type": kind, "enum": unique }));
        }
    } else if options.iter().all(|s| matches!(s.0.kind, Kind::Enum(_))) {
        let mut all: Vec<&str> = vec![];
        for option in options {
            // Only what the options before this one had is left out.
            let before = all.len();
            let new = option.values().iter().filter(|v| !all[..before].contains(&v.as_str())).map(String::as_str).collect::<Vec<_>>();
            all.extend(new);
        }
        return object(json!({ "type": "string", "enum": all }));
    }
    let any_of = options.iter().enumerate().filter_map(|(i, s)| parse_def(s, &refs.at(&["anyOf", &i.to_string()])));
    let any_of: Vec<Json> = any_of.filter(|o| !refs.options.strict_unions || !o.is_empty()).collect();
    if any_of.is_empty() { None } else { object(json!({ "anyOf": any_of })) }
}
fn intersection(left: &Schema, right: &Schema, refs: &Refs) -> Option<Json> {
    let mut all_of: Vec<Value> = vec![];
    for (schema, step) in [(left, "0"), (right, "1")] {
        let Some(mut side) = parse_def(schema, &refs.at(&["allOf", step])) else { continue };
        match side.get("allOf") {
            Some(Value::Array(inner)) if side.get("type").and_then(Value::as_str) != Some("string") => all_of.extend(inner.iter().cloned()),
            _ => {
                if side.get("additionalProperties") == Some(&Value::Bool(false)) {
                    json::delete(&mut side, "additionalProperties");
                }
                all_of.push(side.into());
            }
        }
    }
    if all_of.is_empty() { None } else { object(json!({ "allOf": all_of })) }
}
fn array(def: &ArrayDef, refs: &Refs) -> Json {
    let mut out = Json::from_iter([("type".to_string(), "array".into())]);
    if !matches!(def.item.0.kind, Kind::Any) {
        if let Some(items) = parse_def(&def.item, &refs.at(&["items"])) {
            out.insert("items".into(), items.into());
        }
    }
    let mut set = |key: &str, limit: &Option<Check<f64>>| {
        if let Some(limit) = limit {
            out.insert(key.into(), json::number(limit.kind));
        }
    };
    set("minItems", &def.min);
    set("maxItems", &def.max);
    set("minItems", &def.exact);
    set("maxItems", &def.exact);
    out
}
fn object_def(def: &ObjectDef, refs: &Refs) -> Json {
    let mut properties = Json::new();
    let mut required: Vec<&str> = vec![];
    for (name, field) in def.shape.iter() {
        let optional = field.is_optional();
        let mut inside = refs.at(&["properties", name]);
        inside.property = Some(inside.path.clone());
        let Some(json) = parse_def(field, &inside) else { continue };
        properties.insert(name.clone(), json.into());
        if !optional {
            required.push(name);
        }
    }
    let mut out = Json::from_iter([("type".to_string(), "object".into()), ("properties".to_string(), properties.into())]);
    if !required.is_empty() {
        out.insert("required".into(), required.into());
    }
    let additional = match &def.catchall {
        Some(schema) => parse_def(schema, &refs.at(&["additionalProperties"])).map(Value::from),
        None => Some((def.unknown_keys == UnknownKeys::Passthrough).into()),
    };
    if let Some(additional) = additional {
        out.insert("additionalProperties".into(), additional);
    }
    out
}
fn number(checks: &[Check<NumberCheck>]) -> Json {
    let mut out = Json::from_iter([("type".to_string(), "number".into())]);
    for check in checks {
        let (key, value) = match check.kind {
            NumberCheck::Int => ("type", "integer".into()),
            NumberCheck::Min { value, inclusive } => (if inclusive { "minimum" } else { "exclusiveMinimum" }, json::number(value)),
            NumberCheck::Max { value, inclusive } => (if inclusive { "maximum" } else { "exclusiveMaximum" }, json::number(value)),
            NumberCheck::MultipleOf(value) => ("multipleOf", json::number(value)),
            NumberCheck::Finite => continue,
        };
        out.insert(key.into(), value);
    }
    out
}

fn string(checks: &[Check<StringCheck>]) -> Json {
    let mut out = Json::from_iter([("type".to_string(), "string".into())]);
    for check in checks {
        match &check.kind {
            StringCheck::Min(n) => min_length(&mut out, *n),
            StringCheck::Max(n) => max_length(&mut out, *n),
            StringCheck::Length(n) => {
                min_length(&mut out, *n);
                max_length(&mut out, *n);
            }
            StringCheck::Regex(re) => add(&mut out, "pattern", "allOf", re.source().into()),
            StringCheck::StartsWith(part) => add(&mut out, "pattern", "allOf", format!("^{}", escape(part)).into()),
            StringCheck::EndsWith(part) => add(&mut out, "pattern", "allOf", format!("{}$", escape(part)).into()),
            StringCheck::Includes(part, _) => add(&mut out, "pattern", "allOf", escape(part).into()),
            StringCheck::Trim | StringCheck::ToLowerCase | StringCheck::ToUpperCase => {}
            StringCheck::Format(format) => string_format(&mut out, format),
        }
    }
    out
}
fn min_length(out: &mut Json, n: f64) {
    let known = out.get("minLength").and_then(Value::as_f64);
    out.insert("minLength".into(), json::number(known.map_or(n, |k| k.max(n))));
}
fn max_length(out: &mut Json, n: f64) {
    let known = out.get("maxLength").and_then(Value::as_f64);
    out.insert("maxLength".into(), json::number(known.map_or(n, |k| k.min(n))));
}
fn string_format(out: &mut Json, format: &Format) {
    let mut named = |name: &str| add(out, "format", "anyOf", name.into());
    match format {
        Format::Email => named("email"),
        Format::Url => named("uri"),
        Format::Uuid => named("uuid"),
        Format::Datetime { .. } => named("date-time"),
        Format::Date => named("date"),
        Format::Time { .. } => named("time"),
        Format::Duration => named("duration"),
        Format::Ip(version) => {
            if *version != Some(IpVersion::V6) {
                named("ipv4");
            }
            if *version != Some(IpVersion::V4) {
                named("ipv6");
            }
        }
        Format::Base64 => {
            out.insert("contentEncoding".into(), "base64".into());
        }
        // The same text as zod's own pattern, but for the `i` flag these are written without.
        _ => {
            let mut pattern = |source: &str| add(out, "pattern", "allOf", source.into());
            match format {
                Format::Cuid => pattern(r"^[cC][^\s-]{8,}$"),
                Format::Cuid2 => pattern("^[0-9a-z]+$"),
                Format::Ulid => pattern("^[0-9A-HJKMNP-TV-Z]{26}$"),
                Format::Nanoid => pattern("^[a-zA-Z0-9_-]{21}$"),
                Format::Base64url => pattern("^([0-9a-zA-Z-_]{4})*(([0-9a-zA-Z-_]{2}(==)?)|([0-9a-zA-Z-_]{3}(=)?))?$"),
                Format::Jwt(_) => pattern(JWT),
                Format::Emoji => pattern(r"^(\p{Extended_Pictographic}|\p{Emoji_Component})+$"),
                Format::Cidr(version) => {
                    if *version != Some(IpVersion::V6) {
                        pattern(CIDR_V4);
                    }
                    if *version != Some(IpVersion::V4) {
                        pattern(CIDR_V6);
                    }
                }
                _ => {}
            }
        }
    }
}
/// `addFormat` / `addPattern`: a second one moves both into `list`.
fn add(out: &mut Json, key: &str, list: &str, value: Value) {
    if !out.contains_key(key) && !out.contains_key(list) {
        out.insert(key.into(), value);
        return;
    }
    let first = json::delete(out, key);
    if let Value::Array(all) = out.entry(list).or_insert_with(|| json!([])) {
        all.extend(first.into_iter().chain([value]).map(|v| json!({ key: v })));
    }
}
/// `RegExp(escapeNonAlphaNumeric(literal)).source`; the package's alphabet has no `w` or `W`, so those are escaped too. An
/// emoji is escaped by halves, each of which reads as U+FFFD here.
fn escape(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    for c in literal.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '\u{10000}'.. => out.push_str("\\\u{fffd}\\\u{fffd}"),
            'A'..='Z' | 'a'..='z' | '0'..='9' if !matches!(c, 'w' | 'W') => out.push(c),
            _ => out.extend(['\\', c]),
        }
    }
    out
}
