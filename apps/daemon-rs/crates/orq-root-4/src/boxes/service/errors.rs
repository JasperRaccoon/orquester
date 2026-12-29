//! Port of apps/daemon/src/boxes/service/errors.ts
use orq_api_5::api_pkg::BoxErrorCode;
use rt::{Error, ErrorClass, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// TS `BoxErrorCode | "BOXES_UNAVAILABLE"`. A [`BoxErrorCode`] converts into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxServiceErrorCode {
    Api(BoxErrorCode),
    /// `BOXES_UNAVAILABLE`: the box stores cannot be read or written.
    BoxesUnavailable,
}
impl BoxServiceErrorCode {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Api(code) => code.as_str(),
            Self::BoxesUnavailable => "BOXES_UNAVAILABLE",
        }
    }
}
impl From<BoxErrorCode> for BoxServiceErrorCode {
    fn from(code: BoxErrorCode) -> Self {
        Self::Api(code)
    }
}
impl PartialEq<BoxErrorCode> for BoxServiceErrorCode {
    fn eq(&self, other: &BoxErrorCode) -> bool {
        matches!(self, Self::Api(code) if code == other)
    }
}

/// A refusal the box routes answer verbatim: `status` with `{ code, message }`. Messages never quote a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxError {
    /// 400, 404, 409, 500, 502 or 503.
    pub status: i64,
    pub code: BoxServiceErrorCode,
    pub message: String,
    /// Shell commands that fix the refusal, for the client to offer to copy (never a secret).
    pub commands: Option<Vec<String>>,
}
impl BoxError {
    /// `new BoxError(status, code, message)`.
    pub fn new(status: i64, code: impl Into<BoxServiceErrorCode>, message: impl Into<String>) -> Self {
        Self { status, code: code.into(), message: message.into(), commands: None }
    }
    /// The fourth constructor argument.
    pub fn with_commands(self, commands: Vec<String>) -> Self {
        Self { commands: Some(commands), ..self }
    }
}
impl ErrorClass for BoxError {
    fn name(&self) -> Cow<'static, str> {
        "BoxError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        props.insert("status".into(), self.status.into());
        if let Some(commands) = &self.commands {
            props.insert("commands".into(), commands.clone().into());
        }
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "commands", "name"]
    }
}

/// The refusal of what the request asks (400).
pub fn invalid(message: impl Into<String>) -> Error {
    BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into()
}

/// The refusal while the plugin is off.
pub fn boxes_disabled() -> Error {
    BoxError::new(409, BoxErrorCode::BoxesDisabled, "Ephemeral AI VMs is turned off in Settings → Plugins.").into()
}

/// One line from a thrown value, for a `stateReason` or a setup step message; "Unknown error" when it says nothing.
pub fn error_line(error: &Error) -> String {
    let line = error.message().split('\n').map(str16::trim).find(|part| !part.is_empty()).unwrap_or("Unknown error");
    if str16::len(line) > 300 { format!("{}…", &line[..str16::byte_index(line, 297)]) } else { line.to_owned() }
}

/// Whether it is what an aborted call fails with.
pub fn is_abort_error(error: &Error) -> bool {
    error.name() == "AbortError" || error.code() == Some("ABORT_ERR")
}
