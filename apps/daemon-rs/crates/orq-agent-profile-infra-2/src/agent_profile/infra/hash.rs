//! Port of apps/daemon/src/agent-profile/infra/hash.ts
//!
//! Content hashes and item ids (spec §4.3).
//!
//! Ids are derived from content, never from positions: `<kind>:<name>` for named items and `hook:<event>:<16 hex>` for hooks, whose only
//! identity is what they run. Revisions are content hashes too, of an item's own content and on/off state, so a stale edit is caught
//! without a per-agent counter.
use orq_api_5::api_pkg::agent_profile::ProfileItemKind;
use rt::crypto::sha256_hex;
use rt::json::{self, Map, Value};
use rt::sort::sort;
use std::borrow::Cow;
use toml_patch::TomlValue;

/// Hex characters kept from a sha256 for revisions and hook ids: 64 bits, far past what a per-item conflict check or a handful of hooks
/// per event can collide on, and short enough to read in a URL.
const PROFILE_HASH_LENGTH: usize = 16;

/// `JSON.stringify` with every object's keys sorted (by UTF-16 units), recursively: the same value always serializes to the same text
/// whatever order its keys were written in. Leave out the keys that are `undefined` in TS; parsed TOML goes through [`hashable_toml`].
pub fn stable_stringify(value: &Value) -> String {
    match value {
        Value::Array(entries) => format!("[{}]", entries.iter().map(stable_stringify).collect::<Vec<_>>().join(",")),
        Value::Object(record) => {
            let mut keys: Vec<&String> = record.keys().collect();
            sort(&mut keys);
            let parts: Vec<String> = keys.iter().filter_map(|key| Some(format!("{}:{}", json::quote(key), stable_stringify(record.get(*key)?)))).collect();
            format!("{{{}}}", parts.join(","))
        }
        scalar => json::stringify(scalar),
    }
}

/// Parsed TOML as the JSON whose [`stable_stringify`] text is the one TS gives the parsed value itself: a date is its ISO string, a
/// non-finite number `null`, and a bigint its decimal digits as a string (where `TomlValue::to_json` fails).
pub fn hashable_toml(value: &TomlValue) -> Value {
    match value {
        TomlValue::BigInt(digits) => Value::String(digits.to_string()),
        TomlValue::Array(entries) => Value::Array(entries.iter().map(hashable_toml).collect()),
        TomlValue::Table(table) => Value::Object(table.iter().map(|(key, entry)| (key.clone(), hashable_toml(entry))).collect()),
        // Only a bigint fails there.
        scalar => scalar.to_json().unwrap_or(Value::Null),
    }
}

fn short_sha256(data: &[u8]) -> String {
    let mut hex = sha256_hex(data);
    hex.truncate(PROFILE_HASH_LENGTH);
    hex
}

/// What [`content_hash`] hashes: a string or bytes as they are (a file's text), any other value through [`stable_stringify`], so key
/// order never moves it.
#[derive(Clone, Debug)]
pub struct HashInput<'a>(Cow<'a, [u8]>);
impl<'a> From<&'a str> for HashInput<'a> {
    fn from(text: &'a str) -> Self {
        Self(Cow::Borrowed(text.as_bytes()))
    }
}
impl<'a> From<&'a String> for HashInput<'a> {
    fn from(text: &'a String) -> Self {
        text.as_str().into()
    }
}
impl<'a> From<&'a [u8]> for HashInput<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self(Cow::Borrowed(bytes))
    }
}
impl<'a> From<&'a Vec<u8>> for HashInput<'a> {
    fn from(bytes: &'a Vec<u8>) -> Self {
        bytes.as_slice().into()
    }
}
impl<'a> From<&'a Value> for HashInput<'a> {
    fn from(value: &'a Value) -> Self {
        match value {
            Value::String(text) => text.into(),
            other => Self(Cow::Owned(stable_stringify(other).into_bytes())),
        }
    }
}
/// So a `json!({ … })` can be passed as it is.
impl From<Value> for HashInput<'static> {
    fn from(value: Value) -> Self {
        Self(Cow::Owned(HashInput::from(&value).0.into_owned()))
    }
}

/// A revision: the first 16 hex characters of a sha256.
pub fn content_hash<'a>(value: impl Into<HashInput<'a>>) -> String {
    short_sha256(&value.into().0)
}

/// A named item's id: `<kind>:<name>` (`mcp:jira-cloud`, `plugin:superpowers@claude-plugins-official`).
pub fn item_id(kind: ProfileItemKind, name: &str) -> String {
    format!("{kind}:{name}")
}

/// A hook's id: `hook:<event>:<16 hex of sha256(stable_stringify({matcher, handler}))>` where `handler` is every field of `hook` but
/// `matcher` (spec §4.3). An absent, null or empty matcher hashes as `null`: "" and no matcher mean the same to every CLI. Leave unset
/// optional fields out. Pass the same normalized shape for a given agent every time: the id is a hash of it.
pub fn hook_item_id(event: &str, hook: &Map<String, Value>) -> String {
    let matcher = hook.get("matcher").filter(|matcher| matcher.as_str().is_some_and(|text| !text.is_empty())).cloned().unwrap_or(Value::Null);
    let handler: Map<String, Value> = hook.iter().filter(|(field, _)| *field != "matcher").map(|(field, value)| (field.clone(), value.clone())).collect();
    let normalized = Value::Object([("matcher".to_owned(), matcher), ("handler".to_owned(), Value::Object(handler))].into_iter().collect());
    format!("hook:{event}:{}", short_sha256(stable_stringify(&normalized).as_bytes()))
}

/// [`parse_item_id`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemIdParts {
    pub kind: ProfileItemKind,
    pub name: String,
}

/// Splits an id at its first `:` into a known kind and a non-empty name; `None` for anything else. A hook's name is `<event>:<hash>`.
pub fn parse_item_id(id: &str) -> Option<ItemIdParts> {
    let (kind, name) = id.split_once(':')?;
    if name.is_empty() {
        return None;
    }
    Some(ItemIdParts { kind: ProfileItemKind::from_name(kind)?, name: name.to_owned() })
}

#[cfg(test)]
#[path = "hash_test.rs"]
mod hash_test;
