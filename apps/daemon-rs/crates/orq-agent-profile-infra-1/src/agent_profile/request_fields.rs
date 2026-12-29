//! Port of apps/daemon/src/agent-profile/request-fields.ts
//!
//! Field and draft checks of a request body or query, shared by the agent-profile and session-profile routes. Every refusal is 400
//! `INVALID_REQUEST` naming the field, never its value. A value is an `Option<&Value>`: `None` is TS's `undefined`.
use super::errors::profile_errors;
use orq_api_5::api_pkg::{HookDraft, MarkdownDocumentDraft, SecretEntryDraft};
use rt::json::{Map, Value};
use rt::str16;
use std::collections::HashSet;

/// A JSON body carrying a skill, a command or an instruction file: room for large markdown.
pub const BODY_LIMIT: i64 = 4 * 1024 * 1024;
pub const TEXT_MAX: usize = BODY_LIMIT as usize;
pub const URL_MAX: usize = 4096;
pub const LIST_MAX: usize = 500;

/// Longest name, and the default limit of a [`StringRule`].
pub const NAME_MAX: usize = 256;

pub type Record = Map<String, Value>;

fn invalid(message: impl Into<String>) -> rt::Error {
    profile_errors::invalid(message).into()
}

pub fn record<'v>(value: Option<&'v Value>, field: &str) -> rt::Result<&'v Record> {
    value.and_then(Value::as_object).ok_or_else(|| invalid(format!("{field} must be an object.")))
}

pub fn object_body(body: Option<Value>) -> rt::Result<Record> {
    match body {
        Some(Value::Object(body)) => Ok(body),
        _ => Err(invalid("The request body must be a JSON object.")),
    }
}

/// `stringField`'s options.
#[derive(Clone, Copy)]
pub struct StringRule {
    pub allow_empty: bool,
    max: usize,
    multiline: bool,
}
impl Default for StringRule {
    fn default() -> Self {
        Self::max(NAME_MAX)
    }
}
impl StringRule {
    pub const fn max(max: usize) -> Self {
        Self { allow_empty: false, max, multiline: false }
    }
    pub const fn or_empty(self) -> Self {
        Self { allow_empty: true, ..self }
    }
    pub const fn multiline(self) -> Self {
        Self { multiline: true, ..self }
    }
}

pub fn check_string(value: &str, field: &str, rule: StringRule) -> rt::Result<()> {
    if !rule.allow_empty && str16::trim(value).is_empty() {
        return Err(invalid(format!("{field} is required.")));
    }
    if str16::len(value) > rule.max {
        return Err(invalid(format!("{field} is longer than {} characters.", rule.max)));
    }
    if !rule.multiline && value.contains(|c: char| c.is_ascii_control()) {
        return Err(invalid(format!("{field} must not contain control characters.")));
    }
    Ok(())
}

pub fn string_field<'v>(value: Option<&'v Value>, field: &str, rule: StringRule) -> rt::Result<&'v str> {
    let value = value.and_then(Value::as_str).ok_or_else(|| invalid(format!("{field} must be a string.")))?;
    check_string(value, field, rule)?;
    Ok(value)
}

pub fn owned_string(value: Option<&Value>, field: &str, rule: StringRule) -> rt::Result<String> {
    string_field(value, field, rule).map(str::to_owned)
}

pub fn optional_string(value: Option<&Value>, field: &str, rule: StringRule) -> rt::Result<Option<String>> {
    value.map(|value| owned_string(Some(value), field, rule)).transpose()
}

/// The 413 text of a JSON body over its route's `body_limit`.
pub fn body_too_large_text(body_limit: i64) -> String {
    format!("The request body is larger than {} MiB.", body_limit / 1024 / 1024)
}

pub fn join<T: ToString>(names: &[T]) -> String {
    names.iter().map(T::to_string).collect::<Vec<_>>().join(", ")
}

pub fn upload_name(value: Option<&Value>) -> rt::Result<String> {
    let name = owned_string(value, "name query parameter", StringRule::max(NAME_MAX))?;
    if name.contains(['\\', '/']) || name == "." || name == ".." {
        return Err(invalid("name must be a file name, not a path."));
    }
    Ok(name)
}

/// `{key, value}` (set or replace) or `{key, keep: true}` (unchanged); an absent key is removed. Messages name the key and the
/// index, NEVER the value.
pub fn parse_secret_entries(raw: &Value, field: &str) -> rt::Result<Vec<SecretEntryDraft>> {
    let list = raw.as_array().ok_or_else(|| invalid(format!("{field} must be an array of {{key, value}} or {{key, keep: true}}.")))?;
    if list.len() > LIST_MAX {
        return Err(invalid(format!("{field} has more than {LIST_MAX} entries.")));
    }
    let mut seen = HashSet::new();
    let parse = |(index, entry): (usize, &Value)| {
        let at = format!("{field}[{index}]");
        let entry = entry.as_object().ok_or_else(|| invalid(format!("{at} must be {{key, value}} or {{key, keep: true}}.")))?;
        let key = owned_string(entry.get("key"), &format!("{at}.key"), StringRule::default())?;
        if !seen.insert(key.clone()) {
            return Err(invalid(format!("{field} names the key \"{key}\" twice.")));
        }
        let keep = entry.get("keep");
        if let Some(value) = entry.get("value") {
            if keep.is_some() {
                return Err(invalid(format!("{at} must carry either value or keep, not both.")));
            }
            let value = value.as_str().ok_or_else(|| invalid(format!("{at}.value must be a string.")))?;
            if str16::len(value) > URL_MAX * 4 {
                return Err(invalid(format!("{at}.value is too long.")));
            }
            return Ok(SecretEntryDraft::Value { key, value: value.to_owned() });
        }
        if keep != Some(&Value::Bool(true)) {
            return Err(invalid(format!("{at} must carry a value or keep: true.")));
        }
        Ok(SecretEntryDraft::Keep { key, keep: true })
    };
    list.iter().enumerate().map(parse).collect()
}

pub fn parse_document_draft(raw: Option<&Value>, field: &str) -> rt::Result<MarkdownDocumentDraft> {
    let raw = record(raw, field)?;
    let name = owned_string(raw.get("name"), &format!("{field}.name"), StringRule::default())?;
    let frontmatter = match raw.get("frontmatter") {
        None => Record::new(),
        frontmatter => record(frontmatter, &format!("{field}.frontmatter"))?.clone(),
    };
    let rule = StringRule::max(TEXT_MAX).or_empty().multiline();
    Ok(MarkdownDocumentDraft { name, frontmatter, body: owned_string(raw.get("body"), &format!("{field}.body"), rule)? })
}

pub fn parse_hook_draft(raw: Option<&Value>, field: &str) -> rt::Result<HookDraft> {
    let raw = record(raw, field)?;
    let event = owned_string(raw.get("event"), &format!("{field}.event"), StringRule::default())?;
    let rule = StringRule::max(TEXT_MAX).multiline();
    let command = owned_string(raw.get("command"), &format!("{field}.command"), rule)?;
    let rule = StringRule::max(URL_MAX).or_empty();
    let matcher = optional_string(raw.get("matcher"), &format!("{field}.matcher"), rule)?;
    let timeout_sec = match raw.get("timeoutSec") {
        None => None,
        Some(value) => {
            let seconds = value.as_f64().filter(|seconds| seconds.is_finite() && *seconds > 0.0);
            Some(seconds.ok_or_else(|| invalid(format!("{field}.timeoutSec must be a positive number of seconds.")))?)
        }
    };
    Ok(HookDraft { event, matcher, command, timeout_sec })
}
