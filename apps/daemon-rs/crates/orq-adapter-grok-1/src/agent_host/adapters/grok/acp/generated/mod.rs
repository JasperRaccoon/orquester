//! The generated ACP types and the readers they share. See the README beside the TypeScript.
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;

pub mod meta;
pub mod schema;
pub mod xai;

/// `x?: T | null`, tolerated: `null` is `Some(None)`, a value of the wrong shape `None`. A `true` where an object belongs is that object
/// without fields: a capability TS only asks the truth of (`resume: true`) is there.
fn nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    if value.is_null() {
        return Ok(Some(None));
    }
    let empty = (value == Value::Bool(true)).then(|| Value::Object(Default::default()));
    Ok(serde_json::from_value(value).ok().or_else(|| serde_json::from_value(empty?).ok()).map(Some))
}

/// `x?: ReadonlyArray<T>`, tolerated: an entry of the wrong shape is dropped and the others stay, what is no array is `None`.
fn optional_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_array() { rt::serde_ext::lenient_vec(value).ok() } else { None })
}

#[cfg(test)]
mod frames_test;
