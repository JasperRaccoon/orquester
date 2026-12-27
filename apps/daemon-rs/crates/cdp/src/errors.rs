//! `common/Errors.ts`: what puppeteer rejects with. Tell them apart with `error.is::<TimeoutError>()`.
use crate::value::JsValue;
use rt::{Error, ErrorClass};
use std::borrow::Cow;

/// `TimeoutError`: a navigation, a launch or a wait took longer than its timeout.
pub struct TimeoutError(pub String);
impl ErrorClass for TimeoutError {
    fn name(&self) -> Cow<'static, str> {
        "TimeoutError".into()
    }
    fn message(&self) -> String {
        self.0.clone()
    }
}

/// `ProtocolError`: Chromium refused a command, or took too long to answer it.
#[derive(Clone, Default)]
pub struct ProtocolError {
    /// `Protocol error (Page.navigate): …`.
    pub message: String,
    /// What Chromium itself said, or empty.
    pub original_message: String,
}
impl ErrorClass for ProtocolError {
    fn name(&self) -> Cow<'static, str> {
        "ProtocolError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// `TargetCloseError`: the page, its session or the connection was closed, before or while the command ran.
pub struct TargetCloseError(pub String);
impl ErrorClass for TargetCloseError {
    fn name(&self) -> Cow<'static, str> {
        "TargetCloseError".into()
    }
    fn message(&self) -> String {
        self.0.clone()
    }
}

/// `ConnectionClosedError`: the connection to the browser was already closed (`Connection closed.`).
pub struct ConnectionClosedError(pub String);
impl ErrorClass for ConnectionClosedError {
    fn name(&self) -> Cow<'static, str> {
        "ConnectionClosedError".into()
    }
    fn message(&self) -> String {
        self.0.clone()
    }
}

/// Something thrown that is not an `Error`: `throw "text"` in an evaluated script. `String(error)` is the value's.
pub struct ThrownValue(pub JsValue);
impl ErrorClass for ThrownValue {
    fn name(&self) -> Cow<'static, str> {
        "".into()
    }
    fn message(&self) -> String {
        self.0.to_string()
    }
}

/// `isTargetClosedError`.
pub(crate) fn is_target_closed(error: &Error) -> bool {
    error.is::<TargetCloseError>()
}

/// `assert(value, message)`.
pub(crate) fn ensure(value: bool, message: impl FnOnce() -> String) -> rt::Result<()> {
    if value { Ok(()) } else { Err(Error::new(message())) }
}
