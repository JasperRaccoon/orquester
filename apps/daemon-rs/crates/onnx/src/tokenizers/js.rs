//! Reading a loosely typed config the way the package's JavaScript does.
use rt_core::{Error, Result};
use serde_json::Value;

/// `value ?? fallback` for a boolean option (any other value by its truthiness).
pub fn or(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        None | Some(Value::Null) => fallback,
        Some(v) => truthy(v),
    }
}
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
/// `${value}`.
pub fn string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(v) => v.to_string(),
    }
}
/// A string option, `None` when it is absent, null or not a string.
pub fn text<'a>(config: &'a Value, key: &str) -> Option<&'a str> {
    config.get(key).and_then(Value::as_str)
}
/// V8's text for `value.property` on undefined.
pub fn property_of_undefined(property: &str) -> Error {
    Error::type_error(format!("Cannot read properties of undefined (reading '{property}')"))
}
/// An array, or V8's text for iterating something else.
pub fn array_of<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a Vec<Value>> {
    value.and_then(Value::as_array).ok_or_else(|| Error::type_error(format!("{name} is not iterable")))
}
