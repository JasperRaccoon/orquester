//! Port of apps/daemon/src/desktops/errors.ts
use rt::ErrorClass;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// A refusal the routes answer verbatim: `status` with `{ code, message, hint? }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopError {
    /// 400, 404, 409, 500 or 503.
    pub status: u16,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}
impl DesktopError {
    /// A refusal without a hint.
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { status, code: code.into(), message: message.into(), hint: None }
    }

    /// The constructor's fourth argument.
    pub fn with_hint(self, hint: Option<String>) -> Self {
        Self { hint, ..self }
    }
}
impl ErrorClass for DesktopError {
    fn name(&self) -> Cow<'static, str> {
        "DesktopError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("status".to_string(), Value::from(self.status))]);
        props.extend(self.hint.iter().map(|hint| ("hint".to_string(), hint.as_str().into())));
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "hint", "name"]
    }
}
