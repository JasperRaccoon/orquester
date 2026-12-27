//! Values that come out of a page: `JSHandle`, and what `evaluate` gives.
use crate::isolated_world::{IsolatedWorld, evaluate_in};
use crate::{Async, fail};
use rt::Error;
use serde_json::{Value, json};
use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

/// A value `evaluate` returned: JSON, or one of those JSON has no word for.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum JsValue {
    #[default]
    Undefined,
    /// `null`, booleans, strings, finite numbers, arrays and objects.
    Json(Value),
    /// `NaN`, `Infinity`, `-Infinity` and `-0`.
    Number(f64),
    /// Its digits.
    BigInt(String),
}
impl JsValue {
    /// The number, when `typeof value === "number"`; it may be `NaN` or infinite.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Json(v) => v.as_f64(),
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }
    /// The string, when it is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Json(v) => v.as_str(),
            _ => None,
        }
    }
    /// As JSON has it: `undefined`, `NaN` and the infinities are `null`, a bigint is its digits.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Undefined => Value::Null,
            Self::Json(v) => v.clone(),
            Self::Number(n) => rt::json::number(*n),
            Self::BigInt(s) => Value::String(s.clone()),
        }
    }
    /// `undefined` or `null`.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Json(Value::Null))
    }
}
/// `String(value)`.
impl fmt::Display for JsValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined => f.write_str("undefined"),
            Self::Json(v) => f.write_str(&rt::json::string(v)),
            Self::Number(n) => f.write_str(&rt::num::to_string(*n)),
            Self::BigInt(s) => f.write_str(s),
        }
    }
}

/// A string field, when it is there and not empty (what `if (object.field)` asks).
pub(crate) fn text<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str().filter(|s| !s.is_empty())
}
/// A string field, `""` when it is missing.
pub(crate) fn text_or_empty<'a>(object: &'a Value, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or_default()
}
/// `!!object.key`.
pub(crate) fn flag(object: &Value, key: &str) -> bool {
    rt::json::truthy_opt(object.get(key))
}
/// `{ a, b: undefined }` as JSON keeps it: what is `null` here was `undefined` there.
pub(crate) fn defined(mut object: Value) -> Value {
    if let Value::Object(map) = &mut object {
        map.retain(|_, v| !v.is_null());
    }
    object
}

/// `valueFromPrimitiveRemoteObject`.
pub(crate) fn primitive(object: &Value) -> rt::Result<JsValue> {
    let Some(special) = text(object, "unserializableValue") else {
        return Ok(object.get("value").map_or(JsValue::Undefined, |v| JsValue::Json(v.clone())));
    };
    if text(object, "type") == Some("bigint") {
        return Ok(JsValue::BigInt(special.replacen('n', "", 1)));
    }
    Ok(JsValue::Number(match special {
        "-0" => -0.0,
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        other => return Err(Error::new(format!("Unsupported unserializable value: {other}"))),
    }))
}

/// `JSHandle`: a value that stays in the page, as a console message's arguments do.
#[derive(Clone)]
pub struct JSHandle(Rc<Handle>);
struct Handle {
    world: Option<Rc<IsolatedWorld>>,
    object: Value,
    disposed: Cell<bool>,
}
impl JSHandle {
    pub(crate) fn new(world: Option<Rc<IsolatedWorld>>, object: Value) -> Self {
        Self(Rc::new(Handle { world, object, disposed: Cell::new(false) }))
    }
    /// The protocol's `Runtime.RemoteObject`.
    pub fn remote_object(&self) -> &Value {
        &self.0.object
    }
    /// `handle.id`: `None` for a primitive.
    pub fn id(&self) -> Option<&str> {
        text(&self.0.object, "objectId")
    }
    /// `handle.disposed`.
    pub fn disposed(&self) -> bool {
        self.0.disposed.get()
    }
    /// `handle.jsonValue()`.
    pub fn json_value(&self) -> Async<JsValue> {
        let Some(id) = self.id() else { return rt::Promise::resolved(primitive(&self.0.object)) };
        if self.disposed() {
            return fail(Error::new("JSHandle is disposed!"));
        }
        let Some(world) = self.0.world.clone() else { return fail(Error::new("Could not serialize referenced object")) };
        let params = json!([{ "objectId": id }]);
        rt::spawn(async move {
            match evaluate_in(world, "object => {\n            return object;\n        }".into(), params).await? {
                JsValue::Undefined => Err(Error::new("Could not serialize referenced object")),
                value => Ok(value),
            }
        })
    }
    /// `handle.dispose()`: the page may forget the value. It never fails.
    pub fn dispose(&self) -> Async<()> {
        if !self.0.disposed.replace(true)
            && let Some(client) = self.0.world.as_ref().and_then(|w| w.client()) {
                release_object(&client, &self.0.object);
            }
        rt::Promise::resolved(Ok(()))
    }
    /// How a console message's text shows it (`valueFromJSHandle`).
    pub(crate) fn shown(&self) -> JsValue {
        let object = &self.0.object;
        if self.id().is_none() {
            return primitive(object).unwrap_or_default();
        }
        let description = text_or_empty(object, "description");
        let shown = match text(object, "subtype") {
            Some("error") if !description.is_empty() => description.split('\n').next().unwrap_or_default().to_owned(),
            subtype => {
                let kind = subtype.or(text(object, "type")).unwrap_or("undefined");
                let class = object.get("className").map_or("undefined".into(), rt::json::string);
                format!("[{kind} {class}]")
            }
        };
        JsValue::Json(Value::String(shown))
    }
}
/// `String(handle)`: `JSHandle:5`, `JSHandle@object`.
impl fmt::Display for JSHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.id() {
            None => write!(f, "JSHandle:{}", primitive(&self.0.object).unwrap_or_default()),
            Some(_) => write!(f, "JSHandle@{}", text(&self.0.object, "subtype").unwrap_or(text_or_empty(&self.0.object, "type"))),
        }
    }
}

/// `releaseObject`: sent and forgotten.
pub(crate) fn release_object(client: &Rc<crate::connection::CdpCDPSession>, object: &Value) {
    if let Some(id) = text(object, "objectId") {
        client.call("Runtime.releaseObject", json!({ "objectId": id })).detach();
    }
}
