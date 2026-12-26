//! Port of apps/daemon/src/agent-host/adapters/grok/acp/_generated/index.ts
//!
//! Barrel for the generated ACP catalog. See the README beside the TypeScript.
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;

pub mod meta;
pub mod methods;
pub mod schema;
pub mod xai;

pub use meta::*;
pub use methods::*;
pub use schema::*;
pub use xai::*;

/// `x?: T | null`, tolerated: `null` is `Some(None)`, a value of the wrong shape `None`.
fn nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_null() { Some(None) } else { serde_json::from_value(value).ok().map(Some) })
}

/// `x?: ReadonlyArray<T>`, tolerated: an entry of the wrong shape is dropped and the others stay, what is no array is `None`.
fn optional_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if value.is_array() { rt::serde_ext::lenient_vec(value).ok() } else { None })
}

#[cfg(test)]
mod frames_test;
