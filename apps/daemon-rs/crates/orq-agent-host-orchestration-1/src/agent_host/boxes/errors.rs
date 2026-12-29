//! Port of apps/daemon/src/agent-host/boxes/errors.ts
//!
//! The one error a box launch fails with. Its message is what the chat shows: written for the user, naming
//! the box step that failed and what to do. Never a token, never a secret.
use orq_boxes_client_1::boxes::client::mux::BOX_DISCONNECTED;
use rt::{Error, ErrorClass, str16};
use std::borrow::Cow;

rt::string_enum! {
    /// [`BoxLaunchError::code`].
    pub enum BoxLaunchErrorCode {
        BoxUnavailable = "BOX_UNAVAILABLE",
        BoxNotConnected = "BOX_NOT_CONNECTED",
        BoxSystemAccount = "BOX_SYSTEM_ACCOUNT",
        BoxCliInstallFailed = "BOX_CLI_INSTALL_FAILED",
        BoxCliVersion = "BOX_CLI_VERSION",
        BoxTokenUnavailable = "BOX_TOKEN_UNAVAILABLE",
        /// A real login is at the path a box login would be written to: it is left alone.
        BoxLoginInUse = "BOX_LOGIN_IN_USE",
        BoxSyncFailed = "BOX_SYNC_FAILED",
        BoxUnsupported = "BOX_UNSUPPORTED",
    }
}

/// A failed box launch.
#[derive(Clone, Debug)]
pub struct BoxLaunchError {
    pub code: BoxLaunchErrorCode,
    pub message: String,
    pub cause: Option<Error>,
}
impl BoxLaunchError {
    /// `new BoxLaunchError(code, message)`.
    pub fn new(code: BoxLaunchErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), cause: None }
    }
    /// The `{ cause }` option.
    pub fn with_cause(self, cause: Error) -> Self {
        Self { cause: Some(cause), ..self }
    }
}
impl ErrorClass for BoxLaunchError {
    fn name(&self) -> Cow<'static, str> {
        "BoxLaunchError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn cause(&self) -> Option<Error> {
        self.cause.clone()
    }
}

/// A failure that only says the box's link went away: the daemon's (`BOX_NOT_READY`, `BOX_DISCONNECTED`) or this host's own.
pub fn is_link_drop(error: Option<&Error>) -> bool {
    matches!(error.and_then(Error::code), Some(BOX_DISCONNECTED | "BOX_NOT_READY"))
}

/// One line of a failure detail, for a user-facing message (no stack, bounded).
pub fn describe_box_failure(error: &Error) -> String {
    let line = str16::trim(error.message()).split('\n').next().unwrap_or_default();
    if str16::len(line) > 300 { format!("{}…", str16::slice(line, 0, 300)) } else { line.to_owned() }
}
