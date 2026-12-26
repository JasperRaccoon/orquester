//! What a struct cannot say of the JSON object it was read from, so that writing it again gives back that object.
//!
//! TS casts JSON and passes the very object on: keys it does not know, spellings it does not know, an explicit null,
//! a missing required key and the keys' order all survive, also through `{ ...row, status }`. A struct that is read and
//! sent on keeps the same with an [`Origin`] field:
//!
//! ```ignore
//! #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
//! #[serde(rename_all = "camelCase", remote = "Self")]
//! pub struct Row {
//!     #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
//!     pub id: String,
//!     #[serde(skip)]
//!     pub origin: rt::Origin,
//! }
//! rt::as_read!(Row);
//! ```
//!
//! Copying the struct and changing a field is TS's spread: a changed field is written with its new value, at the place its
//! key had; all else as it was read. A struct made here has `Origin::default()` (its fields' order), or
//! [`Origin::ordered`] where TS's literal lists its keys in another one. An object that reads and writes the same, which is
//! nearly every one, costs nothing to keep.
use serde::ser::{self, Impossible, Serialize, SerializeMap, Serializer};
use serde_json::{Map, Value, map};
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

/// See the module. Equal when the objects differ from what their structs say in the same way, whatever their keys' order.
#[derive(Clone, Default)]
pub struct Origin(Option<Arc<Read>>);

#[derive(Clone, Default)]
struct Read {
    /// Every key of the object, in its order.
    keys: Vec<Cow<'static, str>>,
    odd: Vec<Odd>,
    /// Keys written after all others: see [`Origin::then`].
    last: Vec<&'static str>,
}

/// A key whose value the struct does not write as it was read.
#[derive(Clone)]
struct Odd {
    key: String,
    /// As read; `None`: the object had no such key.
    raw: Option<Value>,
    /// What the struct wrote for it right after the read: while it still does, the field was not changed.
    typed: Option<Value>,
}

impl Origin {
    /// Nothing kept, in a `const`.
    pub const fn new() -> Self {
        Origin(None)
    }

    /// The keys of a struct made here in the order TS's literal has them; a key not listed follows them.
    pub fn ordered(keys: &[&'static str]) -> Self {
        Origin(Some(Arc::new(Read { keys: keys.iter().map(|key| Cow::Borrowed(*key)).collect(), ..Read::default() })))
    }

    /// The keys of `{ ...row, key: value }` for a row that has no `key`: it comes last.
    pub fn then(&self, key: &'static str) -> Self {
        let mut read = self.0.as_deref().cloned().unwrap_or_default();
        read.last.retain(|last| *last != key);
        read.last.push(key);
        Origin(Some(Arc::new(read)))
    }

    /// Every key of the object, in its order; none for a plain one.
    pub fn keys(&self) -> &[Cow<'static, str>] {
        self.0.as_deref().map_or(&[], |read| &read.keys)
    }

    /// The same with its keys in this order; a key not listed follows them.
    pub fn in_order(&self, keys: Vec<Cow<'static, str>>) -> Self {
        let odd = self.0.as_deref().map(|read| read.odd.clone()).unwrap_or_default();
        Origin(Some(Arc::new(Read { keys, odd, last: Vec::new() })))
    }

    /// JS's `delete`: the key's place and what it was read as are gone, so it comes last when it is set again.
    pub fn without(&self, key: &str) -> Self {
        let Some(read) = self.0.as_deref() else { return self.clone() };
        let mut read = read.clone();
        read.keys.retain(|kept| kept != key);
        read.odd.retain(|odd| odd.key != key);
        read.last.retain(|last| *last != key);
        Origin(Some(Arc::new(read)))
    }

    /// The value a key had that the struct does not hold as it was read: one it does not know, or an odd one.
    pub fn odd(&self, key: &str) -> Option<&Value> {
        self.0.as_deref()?.odd.iter().find(|odd| odd.key == key)?.raw.as_ref()
    }

    /// True when nothing is kept.
    pub fn is_plain(&self) -> bool {
        self.0.is_none()
    }

    /// The origin of `value`, just read from `object`. `value` must not have one yet: it is asked what it writes by itself.
    pub fn of<T: Serialize>(object: &Map<String, Value>, value: &T) -> Self {
        if value.serialize(IsObject(object)).is_ok() {
            return Origin(None);
        }
        let Ok(Value::Object(typed)) = serde_json::to_value(value) else { return Origin(None) };
        let mut odd: Vec<Odd> = object
            .iter()
            .filter(|(key, raw)| !typed.get(*key).is_some_and(|typed| same(typed, raw)))
            .map(|(key, raw)| Odd { key: key.clone(), raw: Some(raw.clone()), typed: typed.get(key).cloned() })
            .collect();
        for (key, value) in typed.iter().filter(|(key, _)| !object.contains_key(*key)) {
            odd.push(Odd { key: key.clone(), raw: None, typed: Some(value.clone()) });
        }
        let in_order = odd.is_empty() && typed.keys().eq(object.keys());
        if in_order {
            return Origin(None);
        }
        Origin(Some(Arc::new(Read { keys: object.keys().map(|key| Cow::Owned(key.clone())).collect(), odd, last: Vec::new() })))
    }

    /// Writes `value`, which writes itself without its origin, as the object it was read from with what changed since.
    pub fn write<T: Serialize, S: Serializer>(&self, value: &T, serializer: S) -> Result<S::Ok, S::Error> {
        let Some(read) = &self.0 else { return value.serialize(serializer) };
        let mut typed = match serde_json::to_value(value) {
            Ok(Value::Object(typed)) => typed,
            Ok(other) => return other.serialize(serializer),
            Err(error) => return Err(ser::Error::custom(error)),
        };
        let last: Vec<_> = read.last.iter().filter_map(|key| Some((*key, typed.shift_remove(*key)?))).collect();
        let mut out = serializer.serialize_map(None)?;
        for key in &read.keys {
            let now = typed.shift_remove(key.as_ref());
            match (read.odd.iter().find(|odd| odd.key == key.as_ref()), now) {
                (Some(Odd { raw: Some(raw), typed: before, .. }), now) if *before == now => out.serialize_entry(key, raw)?,
                (_, Some(now)) => out.serialize_entry(key, &now)?,
                (_, None) => {}
            }
        }
        for (key, now) in &typed {
            // A key the object did not have, and the struct writes, stays out until its field changes.
            if !read.odd.iter().any(|odd| odd.key == *key && odd.raw.is_none() && odd.typed.as_ref() == Some(now)) {
                out.serialize_entry(key, now)?;
            }
        }
        for (key, now) in &last {
            out.serialize_entry(key, now)?;
        }
        out.end()
    }
}

impl PartialEq for Origin {
    fn eq(&self, other: &Self) -> bool {
        fn raws(origin: &Origin) -> impl Iterator<Item = (&str, &Value)> {
            origin.0.iter().flat_map(|read| &read.odd).filter_map(|odd| Some((odd.key.as_str(), odd.raw.as_ref()?)))
        }
        raws(self).count() == raws(other).count() && raws(self).all(|(key, raw)| raws(other).any(|(k, r)| k == key && r == raw))
    }
}
impl Eq for Origin {}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for odd in self.0.iter().flat_map(|read| &read.odd) {
            map.entry(&odd.key, &odd.raw);
        }
        map.finish()
    }
}

/// Serde for structs with an [`Origin`] field `origin`, derived with `#[serde(remote = "Self")]`. See the module.
#[macro_export]
macro_rules! as_read {
    ($($name:ident),+ $(,)?) => {$(
        const _: () = {
            use $crate::origin::{Origin, serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error}, serde_json::{self, Value}};

            /// The struct without its origin.
            struct Fields<'a>(&'a $name);
            impl Serialize for Fields<'_> {
                fn serialize<S: Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                    $name::serialize(self.0, serializer)
                }
            }
            impl Serialize for $name {
                fn serialize<S: Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                    if self.origin.is_plain() { $name::serialize(self, serializer) } else { self.origin.write(&Fields(self), serializer) }
                }
            }
            impl $name {
                /// Reads the object where it is; `Deserialize` takes a copy of it first.
                pub fn from_json(raw: &Value) -> ::std::result::Result<Self, serde_json::Error> {
                    let mut value = $name::deserialize(raw)?;
                    if let Value::Object(object) = raw {
                        let origin = Origin::of(object, &Fields(&value));
                        value.origin = origin;
                    }
                    Ok(value)
                }
            }
            impl<'de> Deserialize<'de> for $name {
                fn deserialize<D: Deserializer<'de>>(deserializer: D) -> ::std::result::Result<Self, D::Error> {
                    $name::from_json(&<Value as Deserialize>::deserialize(deserializer)?).map_err(D::Error::custom)
                }
            }
        };
    )+};
}
#[doc(hidden)]
pub use {serde, serde_json};

/// The same JSON: numbers by value, and objects with their keys in the same order.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a == b || a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().zip(b).all(|((k, a), (l, b))| k == l && same(a, b)),
        (a, b) => a == b,
    }
}

/// The serializer that only says whether a value writes this JSON ([`same`]), without building any. It may also say no when
/// in doubt: what it is asked for is then worked out with the JSON itself.
#[derive(Clone, Copy)]
struct Is<'a>(&'a Value);
/// [`Is`] for a value that is known to be an object.
struct IsObject<'a>(&'a Map<String, Value>);

#[derive(Debug)]
struct Differs;
impl fmt::Display for Differs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("differs")
    }
}
impl std::error::Error for Differs {}
impl ser::Error for Differs {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Differs
    }
}
fn yes(is: bool) -> Result<(), Differs> {
    if is { Ok(()) } else { Err(Differs) }
}

struct IsList<'a>(std::slice::Iter<'a, Value>);
struct IsEntries<'a> {
    left: map::Iter<'a>,
    value: Option<&'a Value>,
}
impl<'a> IsEntries<'a> {
    fn entry<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), Differs> {
        match self.left.next() {
            Some((k, raw)) if k == key => value.serialize(Is(raw)),
            _ => Err(Differs),
        }
    }
}

macro_rules! list {
    ($($trait:ident $method:ident;)+) => {$(
        impl ser::$trait for IsList<'_> {
            type Ok = ();
            type Error = Differs;
            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Differs> {
                value.serialize(Is(self.0.next().ok_or(Differs)?))
            }
            fn end(mut self) -> Result<(), Differs> {
                yes(self.0.next().is_none())
            }
        }
    )+};
}
list! {
    SerializeSeq serialize_element;
    SerializeTuple serialize_element;
    SerializeTupleStruct serialize_field;
}
impl ser::SerializeStruct for IsEntries<'_> {
    type Ok = ();
    type Error = Differs;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), Differs> {
        self.entry(key, value)
    }
    fn end(mut self) -> Result<(), Differs> {
        yes(self.left.next().is_none())
    }
}
impl SerializeMap for IsEntries<'_> {
    type Ok = ();
    type Error = Differs;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Differs> {
        let (name, value) = self.left.next().ok_or(Differs)?;
        self.value = Some(value);
        key.serialize(IsKey(name))
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Differs> {
        value.serialize(Is(self.value.take().ok_or(Differs)?))
    }
    fn end(mut self) -> Result<(), Differs> {
        yes(self.left.next().is_none())
    }
}

/// The parts of a [`Serializer`] that only answer [`Differs`].
macro_rules! differs {
    ($($method:ident($($arg:ty),*);)+) => {$(
        fn $method(self $(, _: $arg)*) -> Result<(), Differs> {
            Err(Differs)
        }
    )+};
    (@newtype) => {
        fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, value: &T) -> Result<(), Differs> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(self, _: &'static str, _: u32, _: &'static str, _: &T) -> Result<(), Differs> {
            Err(Differs)
        }
    };
    (@variants) => {
        type SerializeTupleVariant = Impossible<(), Differs>;
        type SerializeStructVariant = Impossible<(), Differs>;
        fn serialize_tuple_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self::SerializeTupleVariant, Differs> {
            Err(Differs)
        }
        fn serialize_struct_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self::SerializeStructVariant, Differs> {
            Err(Differs)
        }
    };
    (@compounds $($kind:ident $method:ident($($arg:ty),*);)+) => {$(
        type $kind = Impossible<(), Differs>;
        fn $method(self $(, _: $arg)*) -> Result<Self::$kind, Differs> {
            Err(Differs)
        }
    )+};
}
/// Every number as the `f64` JS has, or exact as an integer.
macro_rules! numbers {
    ($($method:ident $number:ty;)+) => {$(
        fn $method(self, v: $number) -> Result<(), Differs> {
            #[allow(clippy::cast_lossless)]
            yes(match self.0 {
                Value::Number(raw) => raw.as_f64() == Some(v as f64),
                raw => (v as f64).is_nan() && raw.is_null(),
            })
        }
    )+};
}

impl<'a> Serializer for Is<'a> {
    type Ok = ();
    type Error = Differs;
    type SerializeSeq = IsList<'a>;
    type SerializeTuple = IsList<'a>;
    type SerializeTupleStruct = IsList<'a>;
    type SerializeMap = IsEntries<'a>;
    type SerializeStruct = IsEntries<'a>;
    differs!(@variants);
    differs!(@newtype);
    numbers! {
        serialize_i8 i8; serialize_i16 i16; serialize_i32 i32; serialize_i64 i64;
        serialize_u8 u8; serialize_u16 u16; serialize_u32 u32; serialize_u64 u64;
        serialize_f32 f32; serialize_f64 f64;
    }
    differs! { serialize_bytes(&[u8]); }
    fn serialize_bool(self, v: bool) -> Result<(), Differs> {
        yes(self.0.as_bool() == Some(v))
    }
    fn serialize_char(self, v: char) -> Result<(), Differs> {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }
    fn serialize_str(self, v: &str) -> Result<(), Differs> {
        yes(self.0.as_str() == Some(v))
    }
    fn serialize_none(self) -> Result<(), Differs> {
        yes(self.0.is_null())
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Differs> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), Differs> {
        self.serialize_none()
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Differs> {
        self.serialize_none()
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<(), Differs> {
        self.serialize_str(variant)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<IsList<'a>, Differs> {
        Ok(IsList(self.0.as_array().ok_or(Differs)?.iter()))
    }
    fn serialize_tuple(self, _: usize) -> Result<IsList<'a>, Differs> {
        self.serialize_seq(None)
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<IsList<'a>, Differs> {
        self.serialize_seq(None)
    }
    fn serialize_map(self, len: Option<usize>) -> Result<IsEntries<'a>, Differs> {
        IsObject(self.0.as_object().ok_or(Differs)?).serialize_map(len)
    }
    fn serialize_struct(self, _: &'static str, _: usize) -> Result<IsEntries<'a>, Differs> {
        self.serialize_map(None)
    }
}

/// Everything but a string or an object is not what is asked.
macro_rules! no_scalars {
    () => {
        differs! {
            serialize_i8(i8); serialize_i16(i16); serialize_i32(i32); serialize_i64(i64);
            serialize_u8(u8); serialize_u16(u16); serialize_u32(u32); serialize_u64(u64);
            serialize_f32(f32); serialize_f64(f64); serialize_bool(bool); serialize_char(char);
            serialize_bytes(&[u8]); serialize_none(); serialize_unit(); serialize_unit_struct(&'static str);
        }
        differs!(@variants);
        differs!(@newtype);
        differs! { @compounds
            SerializeSeq serialize_seq(Option<usize>);
            SerializeTuple serialize_tuple(usize);
            SerializeTupleStruct serialize_tuple_struct(&'static str, usize);
        }
        fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Differs> {
            value.serialize(self)
        }
    };
}

impl<'a> Serializer for IsObject<'a> {
    type Ok = ();
    type Error = Differs;
    type SerializeMap = IsEntries<'a>;
    type SerializeStruct = IsEntries<'a>;
    no_scalars!();
    differs! { serialize_str(&str); serialize_unit_variant(&'static str, u32, &'static str); }
    fn serialize_map(self, _: Option<usize>) -> Result<IsEntries<'a>, Differs> {
        Ok(IsEntries { left: self.0.iter(), value: None })
    }
    fn serialize_struct(self, _: &'static str, _: usize) -> Result<IsEntries<'a>, Differs> {
        self.serialize_map(None)
    }
}

/// Whether a map's key is this one.
struct IsKey<'a>(&'a str);
impl Serializer for IsKey<'_> {
    type Ok = ();
    type Error = Differs;
    no_scalars!();
    differs! { @compounds
        SerializeMap serialize_map(Option<usize>);
        SerializeStruct serialize_struct(&'static str, usize);
    }
    fn serialize_str(self, v: &str) -> Result<(), Differs> {
        yes(self.0 == v)
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<(), Differs> {
        self.serialize_str(variant)
    }
}

#[cfg(test)]
mod tests {
    use super::Origin;
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    rt_core::string_enum! { #[derive(Default)] pub enum State { #[default] Idle = "idle", Busy = "busy" } }

    #[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", remote = "Self")]
    struct Row {
        #[serde(default, deserialize_with = "crate::serde_ext::lenient")]
        id: String,
        #[serde(default, deserialize_with = "crate::serde_ext::lenient")]
        state: State,
        #[serde(default, deserialize_with = "crate::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, deserialize_with = "crate::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
        cost: Option<f64>,
        #[serde(default, deserialize_with = "crate::serde_ext::lenient_vec")]
        rows: Vec<Row>,
        #[serde(skip)]
        origin: Origin,
    }
    as_read!(Row);

    fn read(text: &str) -> Row {
        crate::json::parse_as(text).unwrap()
    }

    #[test]
    fn an_object_is_written_as_it_was_read() {
        for text in [
            r#"{"id":"a","state":"busy","rows":[]}"#,
            r#"{"id":"a","state":"busy","cost":2,"rows":[{"id":"b","state":"idle","rows":[]}]}"#,
            r#"{"state":"paused","rows":[{"new":{"b":1,"a":[null]},"id":"b"}],"id":"a","note":null,"cost":"free"}"#,
            r#"{}"#,
            r#"{"rows":[7,{"id":"b"},"x"],"id":4}"#,
            r#"{"rows":null,"state":null}"#,
        ] {
            assert_eq!(crate::json::stringify(&read(text)), text);
        }
        assert!(read(r#"{"id":"a","state":"busy","cost":2,"rows":[]}"#).origin.is_plain());
    }

    #[test]
    fn a_copy_with_a_changed_field_is_the_spread() {
        let row = read(r#"{"new":1,"state":"paused","id":"a","note":null,"rows":[{"x":1,"id":"b"}]}"#);
        assert_eq!(
            crate::json::stringify(&Row { state: State::Busy, note: Some("n".into()), cost: Some(0.5), ..row.clone() }),
            r#"{"new":1,"state":"busy","id":"a","note":"n","rows":[{"x":1,"id":"b"}],"cost":0.5}"#
        );
        let mut kept = row.clone();
        kept.rows[0].note = Some("n".into());
        assert_eq!(crate::json::stringify(&kept), r#"{"new":1,"state":"paused","id":"a","note":null,"rows":[{"x":1,"id":"b","note":"n"}]}"#);
        assert_eq!(row.origin.odd("new"), Some(&Value::from(1)));
    }

    #[test]
    fn a_struct_made_here_takes_the_order_of_its_literal() {
        let row = Row { id: "a".into(), note: Some("n".into()), origin: Origin::ordered(&["note", "cost", "id"]), ..Row::default() };
        assert_eq!(crate::json::stringify(&row), r#"{"note":"n","id":"a","state":"idle","rows":[]}"#);
        let appended = Row { cost: Some(1.0), origin: row.origin.then("cost"), ..row.clone() };
        assert_eq!(crate::json::stringify(&appended), r#"{"note":"n","id":"a","state":"idle","rows":[],"cost":1}"#);
        assert_eq!(row, Row { origin: Origin::default(), ..row.clone() });
        let odd = read(r#"{"note":7,"x":1,"id":"a","rows":[]}"#);
        let moved = Row { origin: odd.origin.in_order(vec!["id".into(), "x".into(), "note".into()]), ..odd.clone() };
        assert_eq!(crate::json::stringify(&moved), r#"{"id":"a","x":1,"note":7,"rows":[]}"#);
        let deleted = Row { origin: moved.origin.without("note"), ..moved.clone() };
        assert_eq!(crate::json::stringify(&deleted), r#"{"id":"a","x":1,"rows":[]}"#);
        let again = Row { note: Some("n".into()), origin: moved.origin.without("id").in_order(vec!["x".into(), "note".into()]), ..moved };
        assert_eq!(crate::json::stringify(&again), r#"{"x":1,"note":"n","id":"a","rows":[]}"#);
        assert_ne!(read(r#"{"id":"a","x":1}"#), read(r#"{"id":"a"}"#));
    }
}
