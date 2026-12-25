//! The JavaScript values a parquet cell becomes.
use indexmap::IndexSet;
use rt_core::{Error, Result};
use rt_js::date::Date;
use std::rc::Rc;

/// A cell, or a part of a nested one. Cheap to clone.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    /// No such column, or a missing part of a nested value.
    #[default]
    Undefined,
    Null,
    Bool(bool),
    /// INT32, FLOAT, DOUBLE, DECIMAL, FLOAT16.
    Number(f64),
    /// INT64, signed or not (and a raw INT96).
    BigInt(i128),
    /// `Date.getTime()`: NaN is an invalid date.
    Date(f64),
    String(Rc<str>),
    /// A `Uint8Array`.
    Bytes(Rc<[u8]>),
    /// A LIST or repeated column.
    Array(Rc<Vec<Value>>),
    /// A STRUCT, MAP, JSON object, geometry.
    Object(Rc<Object>),
}

impl Value {
    pub fn string(s: impl AsRef<str>) -> Value {
        Value::String(s.as_ref().into())
    }
    pub fn array(items: Vec<Value>) -> Value {
        Value::Array(Rc::new(items))
    }
    pub fn object(object: Object) -> Value {
        Value::Object(Rc::new(object))
    }
    /// `new Date(ms)`.
    pub fn date(ms: f64) -> Value {
        // Out of `Date`'s range is an invalid date; `+ 0.0` drops the sign of `-0`.
        Value::Date(if ms.abs() <= 8.64e15 { ms.trunc() + 0.0 } else { f64::NAN })
    }
    /// `value === null || value === undefined`.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }
    /// `Boolean(value)`.
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::BigInt(n) => *n != 0,
            Value::String(s) => !s.is_empty(),
            _ => true,
        }
    }
    /// `Number(value)` of a number or a bigint.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            Value::BigInt(n) => Some(*n as f64),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Value::String(s) = self { Some(s) } else { None }
    }
    /// A key of an object, an index of an array: `Undefined` when there is none.
    pub fn get(&self, key: &str) -> &Value {
        const UNDEFINED: &Value = &Value::Undefined;
        match self {
            Value::Object(o) => o.get(key),
            Value::Array(a) => key.parse().ok().and_then(|i: usize| a.get(i)).unwrap_or(UNDEFINED),
            _ => UNDEFINED,
        }
    }
    /// `String(value)`.
    pub fn to_js_string(&self) -> String {
        match self {
            Value::Undefined => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => rt_js::num::to_string(*n),
            Value::BigInt(n) => n.to_string(),
            Value::Date(ms) => date_string(&Date::new(*ms)),
            Value::String(s) => s.to_string(),
            Value::Bytes(b) => join(b.iter().map(u8::to_string)),
            Value::Array(a) => join(a.iter().map(|v| if v.is_nullish() { String::new() } else { v.to_js_string() })),
            Value::Object(_) => "[object Object]".into(),
        }
    }
    /// `JSON.stringify(value, replacer)`; `None` where JS gives `undefined`. The replacer sees every value after
    /// `toJSON` (a date is already a string) and returns what to write instead, or `None` to keep it. A bigint
    /// that reaches the output is a `TypeError`.
    pub fn json_stringify(&self, replacer: &dyn Fn(&Value) -> Option<Value>) -> Result<Option<String>> {
        let mut out = String::new();
        Ok(write_json(self, replacer, &mut out)?.then_some(out))
    }
}

/// `String(date)`. ICU's zone names are not here: any zone but UTC is named by its offset.
fn date_string(date: &Date) -> String {
    let Some(f) = date.local_fields() else { return "Invalid Date".into() };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (day, month) = (DAYS[f.weekday.rem_euclid(7) as usize], MONTHS[f.month.rem_euclid(12) as usize]);
    let year = if f.year < 0 { format!("-{:06}", -f.year) } else { format!("{:04}", f.year) };
    let offset = -date.get_timezone_offset();
    let (sign, hours, minutes) = (if offset < 0 { '-' } else { '+' }, offset.abs() / 60, offset.abs() % 60);
    let name = if rt_js::intl::local_time_zone() == "UTC" { "Coordinated Universal Time".into() } else { format!("GMT{sign}{hours:02}:{minutes:02}") };
    format!("{day} {month} {:02} {year} {:02}:{:02}:{:02} GMT{sign}{hours:02}{minutes:02} ({name})", f.day, f.hours, f.minutes, f.seconds)
}

fn join(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join(",")
}

/// Writes nothing and says `false` for what JSON leaves out.
fn write_json(value: &Value, replacer: &dyn Fn(&Value) -> Option<Value>, out: &mut String) -> Result<bool> {
    let dated;
    let value = if let Value::Date(ms) = value {
        dated = Date::new(*ms).to_json().map_or(Value::Null, Value::string);
        &dated
    } else {
        value
    };
    let replaced = replacer(value);
    let entries = |out: &mut String, entries: &mut dyn Iterator<Item = (&str, &Value)>| {
        out.push('{');
        let mut first = true;
        for (key, item) in entries {
            let start = out.len();
            if !first {
                out.push(',');
            }
            out.push_str(&rt_js::json::quote(key));
            out.push(':');
            if write_json(item, replacer, out)? {
                first = false;
            } else {
                out.truncate(start);
            }
        }
        out.push('}');
        Ok::<_, Error>(true)
    };
    match replaced.as_ref().unwrap_or(value) {
        Value::Undefined => return Ok(false),
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) if n.is_finite() => out.push_str(&rt_js::num::to_string(*n)),
        Value::Number(_) => out.push_str("null"),
        Value::BigInt(_) => return Err(Error::type_error("Do not know how to serialize a BigInt")),
        Value::Date(ms) => out.push_str(&Date::new(*ms).to_json().map_or("null".into(), |s| rt_js::json::quote(&s))),
        Value::String(s) => out.push_str(&rt_js::json::quote(s)),
        Value::Bytes(b) => {
            let items: Vec<_> = b.iter().enumerate().map(|(i, b)| (i.to_string(), Value::Number((*b).into()))).collect();
            return entries(out, &mut items.iter().map(|(k, v)| (k.as_str(), v)));
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if !write_json(item, replacer, out)? {
                    out.push_str("null");
                }
            }
            out.push(']');
        }
        Value::Object(o) => return entries(out, &mut o.iter()),
    }
    Ok(true)
}

/// A JS object: its keys (shared by the rows of a read) in JS order, integer keys first.
#[derive(Clone, Debug, Default)]
pub struct Object {
    pub(crate) keys: Rc<IndexSet<Rc<str>>>,
    pub(crate) values: Vec<Value>,
}
impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

/// The keys of an object in the order JS lists them, without repeats. `__proto__` is never a key.
pub(crate) fn key_set<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Rc<IndexSet<Rc<str>>> {
    let mut keys: IndexSet<Rc<str>> = names.into_iter().map(|n| n.as_ref().into()).filter(|k: &Rc<str>| **k != *"__proto__").collect();
    if keys.iter().any(|k| array_index(k).is_some()) {
        keys.sort_by_key(|k| array_index(k).map_or(u64::MAX, u64::from));
    }
    Rc::new(keys)
}
fn array_index(key: &str) -> Option<u32> {
    if key.len() > 10 || !key.as_bytes().first()?.is_ascii_digit() || key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse().ok().filter(|i| *i != u32::MAX)
}

impl Object {
    /// Later entries win over earlier ones of the same key.
    pub fn from_entries<S: AsRef<str>>(entries: Vec<(S, Value)>) -> Object {
        let keys = key_set(entries.iter().map(|(k, _)| k.as_ref()));
        let mut values = vec![Value::Undefined; keys.len()];
        for (key, value) in entries {
            if let Some(slot) = keys.get_index_of(key.as_ref()).and_then(|i| values.get_mut(i)) {
                *slot = value;
            }
        }
        Object { keys, values }
    }
    /// `object[key]`: `Undefined` when it is not there.
    pub fn get(&self, key: &str) -> &Value {
        self.keys.get_index_of(key).and_then(|i| self.values.get(i)).unwrap_or(&Value::Undefined)
    }
    /// `key in object`.
    pub fn has(&self, key: &str) -> bool {
        self.keys.contains(key)
    }
    /// `Object.entries(object)`.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.keys.iter().map(|k| &**k).zip(&self.values)
    }
    /// `Object.keys(object)`.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(|k| &**k)
    }
    pub fn len(&self) -> usize {
        self.values.len()
    }
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// What `JSON.parse` gives.
impl From<serde_json::Value> for Value {
    fn from(value: serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(b),
            serde_json::Value::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(s) => Value::string(s),
            serde_json::Value::Array(a) => Value::array(a.into_iter().map(Value::from).collect()),
            serde_json::Value::Object(o) => Value::object(Object::from_entries(o.into_iter().map(|(k, v)| (k, Value::from(v))).collect())),
        }
    }
}
