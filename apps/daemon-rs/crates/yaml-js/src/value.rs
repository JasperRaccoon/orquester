//! The JavaScript values `parse` returns and `stringify` takes.
use crate::date;
use crate::js;
use indexmap::IndexMap;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, Serializer};
use std::fmt;
use std::sync::Arc;

/// A plain JS object: own enumerable string keys in insertion order (integer-like keys are listed first, as in JS).
pub type Object = IndexMap<String, Value>;

/// A JS value. `clone` copies the reference of a container, as assignment does in JS.
#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    /// A `Date`, in epoch milliseconds (`NaN`: an invalid date).
    Date(Arc<f64>),
    /// A `Buffer` (`!!binary`).
    Bytes(Arc<Vec<u8>>),
    Array(Arc<Vec<Value>>),
    Object(Arc<Object>),
    /// A `Map` (`!!omap`, or `map_as_map`).
    Map(Arc<Vec<(Value, Value)>>),
    /// A `Set` (`!!set`).
    Set(Arc<Vec<Value>>),
}

static UNDEFINED: Value = Value::Undefined;

impl Value {
    /// `new Date(ms)`.
    pub fn date(ms: f64) -> Self {
        Value::Date(Arc::new(ms))
    }
    /// A new array.
    pub fn array(items: Vec<Value>) -> Self {
        Value::Array(Arc::new(items))
    }
    /// A new object.
    pub fn object(entries: Object) -> Self {
        Value::Object(Arc::new(entries))
    }
    /// `typeof v === "string"`, with it.
    pub fn as_str(&self) -> Option<&str> {
        if let Value::String(s) = self { Some(s) } else { None }
    }
    /// `typeof v === "number"`, with it.
    pub fn as_f64(&self) -> Option<f64> {
        if let Value::Number(n) = self { Some(*n) } else { None }
    }
    /// `Number.isInteger(v)` and in `i64` range, with it.
    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().filter(|n| n.fract() == 0.0 && n.abs() < 9.2e18).map(|n| n as i64)
    }
    /// `typeof v === "boolean"`, with it.
    pub fn as_bool(&self) -> Option<bool> {
        if let Value::Bool(b) = self { Some(*b) } else { None }
    }
    /// `Array.isArray(v)`, with it.
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        if let Value::Array(a) = self { Some(a) } else { None }
    }
    /// A plain object (not an array, `Date`, `Buffer`, `Map` or `Set`), with it.
    pub fn as_object(&self) -> Option<&Object> {
        if let Value::Object(o) = self { Some(o) } else { None }
    }
    /// The epoch milliseconds of a `Date`.
    pub fn as_date(&self) -> Option<f64> {
        if let Value::Date(d) = self { Some(**d) } else { None }
    }
    /// `v === undefined`.
    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }
    /// `v === null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
    /// `v == null`: null or undefined.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Null | Value::Undefined)
    }
    /// `!!v`.
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
            _ => true,
        }
    }
    /// `v !== null && typeof v === "object"` (arrays, dates, buffers, maps and sets too).
    pub fn is_object_type(&self) -> bool {
        self.ref_id().is_some()
    }
    /// An own property of a plain object, `None` when it is absent or `self` is not one.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_object()?.get(key)
    }
    /// The object for editing, copied first when shared (`{ ...obj }`); `None` when `self` is not a plain object.
    pub fn make_mut_object(&mut self) -> Option<&mut Object> {
        if let Value::Object(o) = self { Some(Arc::make_mut(o)) } else { None }
    }
    /// The array for editing, copied first when shared (`[...arr]`); `None` when `self` is not an array.
    pub fn make_mut_array(&mut self) -> Option<&mut Vec<Value>> {
        if let Value::Array(a) = self { Some(Arc::make_mut(a)) } else { None }
    }
    /// `a === b`: containers compare by reference.
    pub fn strict_equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            _ => self.ref_id().is_some() && self.ref_id() == other.ref_id(),
        }
    }
    /// The key equality of `Map` and `Set`: `===`, but `NaN` equals itself.
    pub(crate) fn same_value_zero(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan() => true,
            _ => self.strict_equals(other),
        }
    }
    /// The identity of an object-typed value.
    pub(crate) fn ref_id(&self) -> Option<usize> {
        Some(match self {
            Value::Date(v) => Arc::as_ptr(v) as usize,
            Value::Bytes(v) => Arc::as_ptr(v) as usize,
            Value::Array(v) => Arc::as_ptr(v) as usize,
            Value::Object(v) => Arc::as_ptr(v) as usize,
            Value::Map(v) => Arc::as_ptr(v) as usize,
            Value::Set(v) => Arc::as_ptr(v) as usize,
            _ => return None,
        })
    }
    /// `JSON.parse(JSON.stringify(v))`: dates become ISO strings, `NaN` and `undefined` items null, `undefined` members are dropped.
    /// Integral numbers become JSON integers.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as J;
        js::grow(|| match self {
            Value::Undefined | Value::Null => J::Null,
            Value::Bool(b) => J::Bool(*b),
            Value::Number(n) => number_to_json(*n),
            Value::String(s) => J::String(s.clone()),
            Value::Date(ms) => date::to_iso_string(**ms).map_or(J::Null, J::String),
            Value::Bytes(b) => serde_json::json!({ "type": "Buffer", "data": **b }),
            Value::Array(a) => J::Array(a.iter().map(Value::to_json).collect()),
            Value::Object(o) => {
                J::Object(js::ordered_entries(o).into_iter().filter(|(_, v)| !v.is_undefined()).map(|(k, v)| (k.clone(), v.to_json())).collect())
            }
            Value::Map(_) | Value::Set(_) => J::Object(Default::default()),
        })
    }
}

fn number_to_json(n: f64) -> serde_json::Value {
    if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_992.0 {
        return serde_json::Value::from(n as i64);
    }
    serde_json::Number::from_f64(n).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

/// Deep equality (`assert.deepEqual`): object key order does not matter, `NaN` equals `NaN`.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Value::Date(a), Value::Date(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Value::Bytes(a), Value::Bytes(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            (Value::Map(a), Value::Map(b)) => a == b,
            (Value::Set(a), Value::Set(b)) => a == b,
            _ => self.strict_equals(other),
        }
    }
}
impl PartialEq<str> for Value {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}
impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}
impl PartialEq<String> for Value {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == Some(other)
    }
}
impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}
impl PartialEq<i64> for Value {
    fn eq(&self, other: &i64) -> bool {
        self.as_f64() == Some(*other as f64)
    }
}
impl PartialEq<i32> for Value {
    fn eq(&self, other: &i32) -> bool {
        self.as_f64() == Some(f64::from(*other))
    }
}
impl PartialEq<f64> for Value {
    fn eq(&self, other: &f64) -> bool {
        self.as_f64() == Some(*other)
    }
}

/// `v[key]`; `undefined` when absent (where JS would throw on a null `v` too).
impl std::ops::Index<&str> for Value {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&UNDEFINED)
    }
}
/// `v[i]` of an array; `undefined` when absent.
impl std::ops::Index<usize> for Value {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        self.as_array().and_then(|a| a.get(i)).unwrap_or(&UNDEFINED)
    }
}

macro_rules! from_number {
    ($($t:ty)*) => {$(impl From<$t> for Value { fn from(n: $t) -> Self { Value::Number(n as f64) } })*};
}
from_number!(f64 f32 i64 i32 u64 u32 u16 u8 usize isize);
impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_owned())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}
impl From<&String> for Value {
    fn from(s: &String) -> Self {
        Value::String(s.clone())
    }
}
impl From<Object> for Value {
    fn from(o: Object) -> Self {
        Value::object(o)
    }
}
impl From<Vec<Value>> for Value {
    fn from(a: Vec<Value>) -> Self {
        Value::array(a)
    }
}
/// `None` is null.
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}
impl From<&Value> for Value {
    fn from(v: &Value) -> Self {
        v.clone()
    }
}
impl From<&serde_json::Value> for Value {
    fn from(v: &serde_json::Value) -> Self {
        use serde_json::Value as J;
        match v {
            J::Null => Value::Null,
            J::Bool(b) => Value::Bool(*b),
            J::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
            J::String(s) => Value::String(s.clone()),
            J::Array(a) => Value::array(a.iter().map(Value::from).collect()),
            J::Object(o) => Value::from(o),
        }
    }
}
impl From<serde_json::Value> for Value {
    fn from(v: serde_json::Value) -> Self {
        Value::from(&v)
    }
}
impl From<&serde_json::Map<String, serde_json::Value>> for Value {
    fn from(o: &serde_json::Map<String, serde_json::Value>) -> Self {
        Value::object(o.iter().map(|(k, v)| (k.clone(), Value::from(v))).collect())
    }
}

/// As `JSON.stringify` writes it (see [`Value::to_json`]).
impl Serialize for Value {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(Value::Number(v as f64))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(Value::Number(v as f64))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(Value::Number(v))
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(Value::from(v))
            }
            fn visit_string<E>(self, v: String) -> Result<Value, E> {
                Ok(Value::String(v))
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_none<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
                Value::deserialize(d)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(v) = a.next_element()? {
                    items.push(v);
                }
                Ok(Value::array(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut o = Object::new();
                while let Some((k, v)) = a.next_entry()? {
                    o.insert(k, v);
                }
                Ok(Value::object(o))
            }
        }
        d.deserialize_any(V)
    }
}
