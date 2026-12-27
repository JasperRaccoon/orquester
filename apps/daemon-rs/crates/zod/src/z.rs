//! The `z` namespace: one constructor per schema kind, and the names TS reads off `z`.
use crate::schema::{ArrayDef, DiscriminatedDef, Effect, Kind, Limit, ObjectDef, UnknownKeys, ordered};
use rt::json::{Map, Value};
use std::rc::Rc;

pub use crate::error::{IssueData, PathSegment, ZodError, ZodIssue, ZodIssueCode, default_error_map, set_error_map};
pub use crate::schema::{DatetimeOptions, IpVersion, ParseParams, RefinementCtx, Schema, ZodParams, ZodRawShape, ZodTypeAny};
pub use crate::val::{NEVER, UNDEFINED, Val};

/// `z.string()`.
pub fn string() -> Schema {
    Kind::String { checks: vec![], coerce: false }.into()
}
/// `z.number()`.
pub fn number() -> Schema {
    Kind::Number { checks: vec![], coerce: false }.into()
}
/// `z.boolean()`.
pub fn boolean() -> Schema {
    Kind::Boolean { coerce: false }.into()
}
/// `z.undefined()`: only a missing value.
pub fn undefined() -> Schema {
    Kind::Undefined.into()
}
/// `z.null()`.
pub fn null() -> Schema {
    Kind::Null.into()
}
/// `z.any()`.
pub fn any() -> Schema {
    Kind::Any.into()
}
/// `z.unknown()`: anything, a missing value too.
pub fn unknown() -> Schema {
    Kind::Unknown.into()
}
/// `z.never()`.
pub fn never() -> Schema {
    Kind::Never.into()
}
/// `z.void()`.
pub fn void() -> Schema {
    Kind::Void.into()
}
/// `z.literal(value)`; `z::literal(Value::Null)` for `null`.
pub fn literal(value: impl Into<Value>) -> Schema {
    Kind::Literal(Some(value.into())).into()
}
/// `z.enum([...])`.
pub fn enum_<S: AsRef<str>>(values: impl IntoIterator<Item = S>) -> Schema {
    Kind::Enum(values.into_iter().map(|v| v.as_ref().to_string()).collect()).into()
}
/// `z.nativeEnum(values)`: the TS enum object, reverse mappings included.
pub fn native_enum<K: AsRef<str>>(values: impl IntoIterator<Item = (K, Value)>) -> Schema {
    let mut values: Map<String, Value> = values.into_iter().map(|(k, v)| (k.as_ref().to_string(), v)).collect();
    rt::json::order_keys(&mut values);
    Kind::NativeEnum(Rc::new(values)).into()
}
/// `z.array(item)`.
pub fn array(item: Schema) -> Schema {
    Kind::Array(ArrayDef { item, min: None, max: None, exact: None, last: Limit::None }).into()
}
/// A raw shape on its own (`{ a: z.string() }`): kept, spread and passed to `object`.
pub fn shape<K: AsRef<str>>(fields: impl IntoIterator<Item = (K, Schema)>) -> ZodRawShape {
    fields.into_iter().map(|(k, s)| (k.as_ref().to_string(), s)).collect()
}
/// `z.object({ … })`, from an array of pairs or a `ZodRawShape`. Unknown keys are stripped.
pub fn object<K: AsRef<str>>(fields: impl IntoIterator<Item = (K, Schema)>) -> Schema {
    Kind::Object(ObjectDef { shape: Rc::new(ordered(shape(fields))), unknown_keys: UnknownKeys::Strip, catchall: None }).into()
}
/// `z.strictObject({ … })`.
pub fn strict_object<K: AsRef<str>>(fields: impl IntoIterator<Item = (K, Schema)>) -> Schema {
    object(fields).strict()
}
/// `z.union([a, b])`: the first option without issues.
pub fn union(options: impl IntoIterator<Item = Schema>) -> Schema {
    Kind::Union(options.into_iter().collect()).into()
}
/// `z.discriminatedUnion(key, [ … ])`: options are objects. Panics with zod's text when an option has no value for `key`,
/// or two have the same.
pub fn discriminated_union(discriminator: &str, options: impl IntoIterator<Item = Schema>) -> Schema {
    let options: Vec<Schema> = options.into_iter().collect();
    let mut map: Vec<(Option<Value>, usize)> = vec![];
    for (i, option) in options.iter().enumerate() {
        let values = option.shape().get(discriminator).map(discriminators).unwrap_or_default();
        if values.is_empty() {
            panic!("A discriminator value for key `{discriminator}` could not be extracted from all schema options");
        }
        for value in values {
            if map.iter().any(|(known, _)| *known == value) {
                let value = value.as_ref().map_or("undefined".into(), rt::json::string);
                panic!("Discriminator property {discriminator} has duplicate value {value}");
            }
            map.push((value, i));
        }
    }
    Kind::DiscriminatedUnion(Rc::new(DiscriminatedDef { discriminator: discriminator.into(), options, map })).into()
}
fn discriminators(schema: &Schema) -> Vec<Option<Value>> {
    let after = |first: Option<Value>, inner: &Schema| std::iter::once(first).chain(discriminators(inner)).collect();
    match &schema.0.kind {
        Kind::Lazy(getter) => discriminators(&getter()),
        Kind::Effects(s, _) | Kind::Default(s, _) | Kind::Catch(s, _) | Kind::Branded(s) | Kind::Readonly(s) => discriminators(s),
        Kind::Literal(value) => vec![value.clone()],
        Kind::Enum(values) => values.iter().map(|v| Some(v.as_str().into())).collect(),
        Kind::NativeEnum(values) => values.values().cloned().map(Some).collect(),
        Kind::Undefined => vec![None],
        Kind::Null => vec![Some(Value::Null)],
        Kind::Optional(s) => after(None, s),
        Kind::Nullable(s) => after(Some(Value::Null), s),
        _ => vec![],
    }
}
/// `z.intersection(a, b)`: both parse the value, the results are merged.
pub fn intersection(left: Schema, right: Schema) -> Schema {
    Kind::Intersection(left, right).into()
}
/// `z.tuple([a, b])`; `.rest(schema)` allows more items.
pub fn tuple(items: impl IntoIterator<Item = Schema>) -> Schema {
    Kind::Tuple { items: items.into_iter().collect(), rest: None }.into()
}
/// `z.record(key, value)`: an object with any keys that `key` accepts.
pub fn record(key: Schema, value: Schema) -> Schema {
    Kind::Record { key, value }.into()
}
/// `z.record(value)`: any string keys.
pub fn record_of(value: Schema) -> Schema {
    record(string(), value)
}
/// `z.lazy(() => schema)`: for recursive schemas; the getter runs on every use.
pub fn lazy(getter: impl Fn() -> Schema + 'static) -> Schema {
    Kind::Lazy(Rc::new(getter)).into()
}
/// `z.optional(schema)`: like `.optional()`, but does not take the description along.
pub fn optional(schema: Schema) -> Schema {
    Kind::Optional(schema).into()
}
/// `z.nullable(schema)`: like `.nullable()`, but does not take the description along.
pub fn nullable(schema: Schema) -> Schema {
    Kind::Nullable(schema).into()
}
/// `z.pipeline(a, b)`.
pub fn pipeline(from: Schema, to: Schema) -> Schema {
    from.pipe(to)
}
/// `z.preprocess((value) => …, schema)`: `value` is raw input, `undefined` included.
pub fn preprocess<R: Into<Val>>(f: impl Fn(Val) -> R + 'static, schema: Schema) -> Schema {
    preprocess_ctx(move |v, _| f(v), schema)
}
/// `z.preprocess((value, ctx) => …, schema)`.
pub fn preprocess_ctx<R: Into<Val>>(f: impl Fn(Val, &RefinementCtx) -> R + 'static, schema: Schema) -> Schema {
    Kind::Effects(schema, Effect::Preprocess(Rc::new(move |v, ctx| f(v, ctx).into()))).into()
}
/// `z.custom(check, message)`: `z.any()` with a fatal refinement.
pub fn custom(check: impl Fn(&Val) -> bool + 'static, message: Option<&str>) -> Schema {
    let message = message.map(String::from);
    any().super_refine(move |v, ctx| {
        if !check(v) {
            let issue = IssueData::new(ZodIssueCode::Custom);
            ctx.add_issue(message.iter().fold(issue, |i, m| i.message(m.as_str())).fatal());
        }
    })
}
/// `z.coerce`: the input goes through `String()`, `Number()` or `Boolean()` first.
pub mod coerce {
    use super::{Kind, Schema};
    /// `z.coerce.string()`.
    pub fn string() -> Schema {
        Kind::String { checks: vec![], coerce: true }.into()
    }
    /// `z.coerce.number()`. An infinite result without a check that refuses it reads as `Null`.
    pub fn number() -> Schema {
        Kind::Number { checks: vec![], coerce: true }.into()
    }
    /// `z.coerce.boolean()`: `"false"` is true.
    pub fn boolean() -> Schema {
        Kind::Boolean { coerce: true }.into()
    }
}
