//! What a query fails with. Every error carries `telemetryMessage` (no user content in it) and `errorClass` in its props.
use rt::json::{Map, Value};
use rt::{Error, ErrorClass};
use std::borrow::Cow;

/// `AbortError`: the query's `abort_controller` was aborted. Its `name` is `Error`, as in the SDK: tell it with
/// `error.is::<AbortError>()`.
#[derive(Clone, Debug)]
pub struct AbortError {
    pub message: String,
}
impl ErrorClass for AbortError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("telemetryMessage".to_string(), self.message.as_str().into()), ("errorClass".to_string(), "aborted".into())])
    }
}

pub(crate) fn aborted(message: &str) -> Error {
    AbortError { message: message.into() }.into()
}
pub(crate) fn classed(error: Error, telemetry: &str, class: &str) -> Error {
    error.with_prop("telemetryMessage", telemetry).with_prop("errorClass", class)
}
/// Reading `key` of what is not there.
pub(crate) fn unreadable(of: Option<&Value>, key: &str) -> Error {
    let what = if of.is_some() { "null" } else { "undefined" };
    Error::type_error(format!("Cannot read properties of {what} (reading '{key}')"))
}
