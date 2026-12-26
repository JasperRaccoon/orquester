//! Port of apps/daemon/src/boxes/remote/fs/errors.ts
//!
//! Errors of the box file features. A box project whose box cannot be reached answers with a box error (`BOX_NOT_READY` 409 while
//! it is not connected, `BOX_DESTROYED` 410 once it is gone) instead of a file error, so the UI can show the box's state rather
//! than "cannot read file".
use rt::json::{Map, Value};
use rt::{Error, ErrorClass};
use std::borrow::Cow;

rt::string_enum! {
    /// The `BoxErrorCode`s of a box that cannot be used.
    pub enum BoxFsUnavailableCode { BoxNotReady = "BOX_NOT_READY", BoxDestroyed = "BOX_DESTROYED" }
}

/// The box of a project cannot be used now, or ever again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxFsUnavailableError {
    pub code: BoxFsUnavailableCode,
    pub box_id: String,
    pub message: String,
}
impl BoxFsUnavailableError {
    /// `new BoxFsUnavailableError(code, boxId, message)`.
    pub fn new(code: BoxFsUnavailableCode, box_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code, box_id: box_id.into(), message: message.into() }
    }
    /// The HTTP status: 410 for a destroyed box, else 409.
    pub fn status(&self) -> i64 {
        match self.code {
            BoxFsUnavailableCode::BoxDestroyed => 410,
            BoxFsUnavailableCode::BoxNotReady => 409,
        }
    }
}
impl ErrorClass for BoxFsUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "BoxFsUnavailableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("boxId".to_owned(), Value::from(self.box_id.clone())), ("status".to_owned(), Value::from(self.status()))])
    }
}

/// Codes a box link uses when a request could not reach `orq-agent` (link down, closed mid-request).
const LINK_DOWN_CODES: &[&str] = &["BOX_NOT_CONNECTED", "BOX_DISCONNECTED", "BOX_LINK_CLOSED", "BOX_NOT_READY"];

/// The errno-style code of an error of `rt::fs` or answered by `orq-agent` (`{ code }`), if any.
pub fn errno_of(error: &Error) -> Option<&str> {
    error.code()
}

/// `error` as a 409 when it says the box link went down mid-operation (a [`BoxFsUnavailableError`] as it is); `None` for any other
/// error.
pub fn link_down_error(error: &Error, box_id: &str) -> Option<BoxFsUnavailableError> {
    if let Some(unavailable) = error.downcast_ref::<BoxFsUnavailableError>() {
        return Some(unavailable.clone());
    }
    if !LINK_DOWN_CODES.contains(&errno_of(error)?) {
        return None;
    }
    Some(BoxFsUnavailableError::new(
        BoxFsUnavailableCode::BoxNotReady,
        box_id,
        "The project's box is not connected right now. Try again once it is back.",
    ))
}

/// An error carrying an errno-style `code`, worded like node:fs's own (so file-route messages read the same).
pub fn fs_error(code: &str, message: &str) -> Error {
    Error::new(format!("{code}: {message}")).with_code(code)
}
