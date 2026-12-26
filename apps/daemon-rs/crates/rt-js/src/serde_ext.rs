//! Serde helpers for fields whose TypeScript type has no direct serde equivalent.
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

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
/// A tolerated field: a value of the wrong shape reads as `T::default()`. `#[serde(default, deserialize_with = "rt::serde_ext::lenient")]`.
/// On an `Option<T>` field a wrong shape is `None`.
pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).unwrap_or_default())
}
/// A tolerated list: entries of the wrong shape are dropped, anything that is no array is empty.
/// `#[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]`.
pub fn lenient_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(list) => list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect(),
        _ => Vec::new(),
    })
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
