pub mod output;
pub mod search;
pub mod session_access;
pub mod sessions;
pub mod watch;

use orq_api_agent_chat_13::api_pkg::agent_chat::ApprovalPreviewFieldRow;
use rt::json::{self, Map, Value};
use serde::Serialize;

/// `object[key] = value`.
fn set(object: &mut Map<String, Value>, key: &str, value: impl Serialize) {
    object.insert(key.to_owned(), json::to_value(&value));
}

/// `{ ...target, ...source }`.
fn spread(target: &mut Map<String, Value>, source: Map<String, Value>) {
    for (key, value) in source {
        target.insert(key, value);
    }
}

/// `{ ...value }` of something that serialises to an object.
fn object_of(value: &impl Serialize) -> Map<String, Value> {
    match json::to_value(value) {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// A card's `fields` row.
fn row(label: &str, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { label: label.to_owned(), value: value.into(), state: None }
}
