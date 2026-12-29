//! Port of apps/daemon/src/agent-profile/request-fields.ts
//!
//! Field checks of a request body or query, shared by the agent-profile and session-profile routes. Every refusal is 400 `INVALID_REQUEST`
//! naming the field, never its value. A value is an `Option<&Value>`: `None` is TS's `undefined`.
use super::errors::profile_errors;
use rt::json::{Map, Value};
use rt::str16;

/// Longest name, and the default limit of a [`StringRule`].
pub const NAME_MAX: usize = 256;

pub type Record = Map<String, Value>;

fn invalid(message: String) -> rt::Error {
    profile_errors::invalid(message).into()
}

pub fn record<'v>(value: Option<&'v Value>, field: &str) -> rt::Result<&'v Record> {
    value.and_then(Value::as_object).ok_or_else(|| invalid(format!("{field} must be an object.")))
}

pub fn object_body(body: Option<Value>) -> rt::Result<Record> {
    match body {
        Some(Value::Object(body)) => Ok(body),
        _ => Err(invalid("The request body must be a JSON object.".to_owned())),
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
