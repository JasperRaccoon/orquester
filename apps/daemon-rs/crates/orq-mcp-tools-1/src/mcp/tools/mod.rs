pub mod agent_profile;
pub mod agent_profile_preview;
pub mod boxes;

use orq_api_5::api_pkg::{ApprovalPreviewFieldRow, ApprovalPreviewSection, ApprovalPreviewWarningLevel};
use rt::json::{self, Map, Value};
use serde::Serialize;

/// `object[key] = value`.
fn set(object: &mut Map<String, Value>, key: &str, value: impl Serialize) {
    object.insert(key.to_owned(), json::to_value(&value));
}

/// `if (value) object[key] = value`.
fn set_text(object: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = json::non_empty(value) {
        set(object, key, value);
    }
}

/// A card's `fields` row.
fn row(label: impl Into<String>, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { label: label.into(), value: value.into(), state: None }
}

/// A card's `caution` warning.
fn caution(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Caution, text: text.into() }
}
