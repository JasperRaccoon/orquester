//! Port of apps/daemon/src/session-profiles/errors.ts
//!
//! Agent Profiles, the one error type: every refusal a route can answer, with its HTTP status and wire code. Routes send it as
//! `{error: {code, message}}` (the agent-profile shape); the shared infra's `AgentProfileError` (a bad name, an unparseable
//! frontmatter) is answered the same way. Anything else is a 500 `SESSION_PROFILE_ERROR`. No message ever quotes a secret value.
use orq_api_5::api_pkg::SessionProfileErrorCode;
use rt::ErrorClass;
use rt::json::{Map, Value};
use std::borrow::Cow;

/// A refusal of the Agent Profiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProfileError {
    pub status: i64,
    pub code: SessionProfileErrorCode,
    pub message: String,
}
impl SessionProfileError {
    pub fn new(status: i64, code: SessionProfileErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for SessionProfileError {
    fn name(&self) -> Cow<'static, str> {
        "SessionProfileError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}

/// TS `sessionProfileErrors`: `Err(session_profile_errors::not_found(id).into())`.
pub mod session_profile_errors {
    use super::{SessionProfileError, SessionProfileErrorCode as Code};
    use rt::str16;

    pub fn invalid(message: impl Into<String>) -> SessionProfileError {
        SessionProfileError::new(400, Code::InvalidRequest, message)
    }
    pub fn invalid_name(message: impl Into<String>) -> SessionProfileError {
        SessionProfileError::new(400, Code::InvalidName, message)
    }
    pub fn invalid_item(message: impl Into<String>) -> SessionProfileError {
        SessionProfileError::new(400, Code::InvalidItem, message)
    }
    pub fn kind_not_supported(message: impl Into<String>) -> SessionProfileError {
        SessionProfileError::new(400, Code::KindNotSupported, message)
    }
    pub fn not_found(profile_id: &str) -> SessionProfileError {
        SessionProfileError::new(404, Code::ProfileNotFound, format!("No Agent Profile \"{}\".", str16::slice(profile_id, 0, 80)))
    }
    pub fn item_not_found(item_id: &str) -> SessionProfileError {
        SessionProfileError::new(404, Code::ItemNotFound, format!("No item \"{}\".", str16::slice(item_id, 0, 80)))
    }
    pub fn name_taken(name: &str) -> SessionProfileError {
        SessionProfileError::new(409, Code::ProfileNameTaken, format!("An Agent Profile named \"{name}\" already exists."))
    }
    pub fn item_exists(kind: &str, name: &str) -> SessionProfileError {
        SessionProfileError::new(409, Code::ItemExists, format!("This profile already has a {kind} named \"{name}\" for those agents."))
    }
    pub fn conflict() -> SessionProfileError {
        SessionProfileError::new(409, Code::ProfileConflict, "The profile changed since you loaded it. It has been refreshed.")
    }
    /// A launch's profile is not prepared for its agent (preparation failed, or the daemon is stopping); `reason` says why.
    pub fn not_ready(reason: impl Into<String>) -> SessionProfileError {
        SessionProfileError::new(409, Code::ProfileNotReady, reason)
    }
    /// The agent has no preparer yet: its profile chats cannot launch (never a Global fallback).
    pub fn unsupported_agent(agent_label: &str) -> SessionProfileError {
        SessionProfileError::new(400, Code::ProfileUnsupportedAgent, format!("Agent Profiles are not supported for {agent_label} yet."))
    }
    /// The delete guard (§5.5): the workflows using the profile are not the ones the caller confirmed.
    pub fn workflow_uses_changed(message: impl Into<String>) -> SessionProfileError {
        SessionProfileError::new(409, Code::WorkflowUsesChanged, message)
    }
    pub fn unreadable(profile_id: &str, detail: &str) -> SessionProfileError {
        SessionProfileError::new(500, Code::ProfileUnreadable, format!("Agent Profile \"{profile_id}\" could not be read: {detail}"))
    }
}
