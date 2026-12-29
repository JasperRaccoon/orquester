//! Serde helpers for fields whose TypeScript type has no direct serde equivalent.
use indexmap::IndexMap;
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::borrow::Cow;

/// A TS `number` that is a count, an id or a timestamp, as `i64`: also reads `1.0` and `1e3`; a fraction, or a string, is an error.
/// One past the `i64` range reads as its nearest end. `#[serde(with = "rt::serde_ext::int")]`. (Text read with
/// `rt::json::parse*` already gives plain `i64` fields those.)
pub mod int {
    use super::*;
    pub fn serialize<S: Serializer>(v: &i64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i64(*v)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
        d.deserialize_any(Whole)
    }
    pub(super) struct Whole;
    impl serde::de::Visitor<'_> for Whole {
        type Value = i64;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a whole number")
        }
        fn visit_i64<E>(self, v: i64) -> Result<i64, E> {
            Ok(v)
        }
        fn visit_u64<E>(self, v: u64) -> Result<i64, E> {
            Ok(i64::try_from(v).unwrap_or(i64::MAX))
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<i64, E> {
            if crate::num::is_integer(v) { Ok(v as i64) } else { Err(E::invalid_type(serde::de::Unexpected::Float(v), &self)) }
        }
    }
}
/// `int` for `Option<i64>` (`null` is `None`). With `x?:` add `default, skip_serializing_if = "Option::is_none"`.
pub mod int_opt {
    use super::*;
    pub fn serialize<S: Serializer>(v: &Option<i64>, s: S) -> Result<S::Ok, S::Error> {
        v.serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
        #[derive(Deserialize)]
        struct W(#[serde(with = "super::int")] i64);
        Ok(Option::<W>::deserialize(d)?.map(|w| w.0))
    }
}
/// `x?: T | null` as `Option<Option<T>>`: absent is `None`, `null` is `Some(None)`.
/// `#[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]`.
pub mod double_option {
    use super::*;
    pub fn serialize<S: Serializer, T: Serialize>(v: &Option<Option<T>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(v) => v.serialize(s),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }
}
/// A JSON value of which only an object reads as a struct: serde also takes a list, as the struct's fields in order.
struct Json(Value);
impl<'de> Deserializer<'de> for Json {
    type Error = serde_json::Error;
    fn deserialize_any<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_any(visitor)
    }
    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        if self.0.is_array() {
            return Err(serde::de::Error::invalid_type(serde::de::Unexpected::Seq, &visitor));
        }
        self.0.deserialize_struct(name, fields, visitor)
    }
    fn deserialize_option<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.0.is_null() { visitor.visit_none() } else { visitor.visit_some(self) }
    }
    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(self, _: &'static str, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }
    fn deserialize_enum<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.deserialize_enum(name, variants, visitor)
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit unit_struct seq tuple
        tuple_struct map identifier ignored_any
    }
}
/// `value` as the tolerant readers take it: `None` for the wrong shape.
pub fn read<T: DeserializeOwned>(value: Value) -> Option<T> {
    T::deserialize(Json(value)).ok()
}
/// A tolerated field: a value of the wrong shape reads as `T::default()`. `#[serde(default, deserialize_with = "rt::serde_ext::lenient")]`.
/// On an `Option<T>` field a wrong shape is `None`.
pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(read(Value::deserialize(d)?).unwrap_or_default())
}
/// A required field of an enum without a default of its own: the fallback, for a missing one, and the reader that takes it
/// for a spelling this build does not know.
#[macro_export]
macro_rules! lenient_enum {
    ($(#[$meta:meta])* $fallback:ident, $read:ident: $name:ident::$variant:ident) => {
        $(#[$meta])*
        const fn $fallback() -> $name {
            $name::$variant
        }
        fn $read<'de, D: $crate::origin::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<$name, D::Error> {
            Ok($crate::serde_ext::lenient::<D, Option<$name>>(d)?.unwrap_or($name::$variant))
        }
    };
}
/// A tolerated list: entries of the wrong shape are dropped, anything that is no array is empty.
/// `#[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]`.
pub fn lenient_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(list) => list.into_iter().filter_map(read).collect(),
        _ => Vec::new(),
    })
}
/// [`lenient_vec`] for `x?: T[]`: anything that is no array is absent.
pub fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_array() { lenient_vec(value).ok() } else { None })
}
/// [`lenient_list`] for an optional map: entries of the wrong shape are dropped, anything that is no object is absent.
pub fn lenient_map_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<IndexMap<String, T>>, D::Error> {
    let Value::Object(entries) = Value::deserialize(d)? else { return Ok(None) };
    Ok(Some(entries.into_iter().filter_map(|(key, value)| Some((key, read(value)?))).collect()))
}
/// [`lenient`] for `x?: T | null`: `null` is `Some(None)`, a value of the wrong shape is absent.
pub fn lenient_nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(read(Value::deserialize(d)?))
}
/// [`lenient`] for a count: also reads `1.0`; any other shape is `None`.
pub fn lenient_int_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(crate::json::int(&Value::deserialize(d)?))
}
/// [`lenient_int_opt`] for a required count: any other shape is 0.
pub fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(lenient_int_opt(d)?.unwrap_or_default())
}
/// `T | null` whose key must be there: serde alone reads a missing key as `None`. `#[serde(deserialize_with = "rt::serde_ext::required_nullable")]`.
pub fn required_nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}
/// `x?: unknown` (or any `T` that reads `null`) as `Option<T>`: absent is `None`, a present `null` is `Some(Value::Null)`, where serde
/// alone reads it as `None`. `#[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]`.
pub fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
/// `skip_serializing_if` for a boolean TS only writes when true.
pub fn is_false(v: &bool) -> bool {
    !*v
}

/// The JSON a struct was cast from, held when the struct cannot say all of it: TS's `JSON.parse(text) as Foo` IS that JSON, so
/// writing it back writes everything it held. A struct read with [`lenient`] fields keeps one beside them and serialises through
/// [`AsRead::restore`].
#[derive(Clone, Debug, PartialEq)]
pub struct AsRead {
    raw: Value,
    /// `raw` as the struct gives it back.
    read: Value,
    /// See [`AsRead::in_order`].
    order: Vec<Cow<'static, str>>,
}
impl AsRead {
    /// Nothing the struct cannot say, only its keys in this order ([`AsRead::in_order`]).
    pub fn ordered(keys: Vec<Cow<'static, str>>) -> Self {
        Self { raw: Value::Null, read: Value::Null, order: Vec::new() }.in_order(keys)
    }
    /// The outermost object with these keys first, in this order, whatever order it was read in; the others follow.
    pub fn in_order(self, keys: Vec<Cow<'static, str>>) -> Self {
        Self { order: keys, ..self }
    }
    /// `None` when `typed`, just read from `raw`, gives all of it back.
    pub fn of(raw: Value, typed: &impl Serialize) -> Option<Self> {
        let read = crate::json::to_value(typed);
        (read != raw).then_some(Self { raw, read, order: Vec::new() })
    }
    /// The JSON the struct was read from.
    pub fn raw(&self) -> &Value {
        &self.raw
    }
    /// Whether the struct could not read this key, or does not know it.
    pub fn lost(&self, key: &str) -> bool {
        self.raw.get(key).is_some() && self.read.get(key).is_none()
    }
    /// The same for a struct that says less than the one that was read: `cut` takes out of the JSON what that one leaves out.
    pub fn cut(&self, cut: impl Fn(&mut Value)) -> Self {
        let mut kept = self.clone();
        cut(&mut kept.raw);
        cut(&mut kept.read);
        kept
    }
    /// `now`, the struct as it stands, with what reading it lost: every part that has not changed since is the JSON as it was
    /// read, and a key of the outermost object that the struct could not read stays.
    pub fn restore(&self, now: Value) -> Value {
        let mut now = restored(&self.raw, &self.read, now, true);
        if let Value::Object(now) = &mut now {
            crate::json::keys_first(now, self.order.iter().map(|key| &**key));
        }
        now
    }
}
fn restored(raw: &Value, read: &Value, now: Value, outermost: bool) -> Value {
    if now == *read {
        return raw.clone();
    }
    match (raw, read, now) {
        (Value::Object(raw), Value::Object(read), Value::Object(mut now)) => {
            let mut out = serde_json::Map::new();
            for (key, raw) in raw {
                let value = match (read.get(key), now.shift_remove(key)) {
                    (Some(read), Some(now)) => restored(raw, read, now, false),
                    (None, Some(now)) => now,
                    (None, None) if outermost => raw.clone(),
                    (_, None) => continue,
                };
                out.insert(key.clone(), value);
            }
            // Left of `now`: what was set since, and the defaults reading put in, which were never there.
            out.extend(now.into_iter().filter(|(key, now)| read.get(key) != Some(now)));
            crate::json::order_keys(&mut out);
            out.into()
        }
        (Value::Array(raw), Value::Array(read), Value::Array(now)) if raw.len() == read.len() => {
            let mut known = raw.iter().zip(read);
            now.into_iter()
                .map(|now| match known.next() {
                    Some((raw, read)) => restored(raw, read, now, false),
                    None => now,
                })
                .collect()
        }
        (.., now) => now,
    }
}
