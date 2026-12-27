//! Port of apps/daemon/src/agent-profile/errors.ts
//!
//! The agent profile's one error type (spec §4.5): every refusal a route can answer, with its HTTP status and wire code. Routes send
//! it as `{error: {code, message}}`; anything else is a 500 `AGENT_PROFILE_ERROR`.
use orq_api_5::api_pkg::AgentProfileErrorCode;
use rt::ErrorClass;
use rt::json::{Map, Value};
use std::borrow::Cow;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentProfileError {
    pub status: i64,
    pub code: AgentProfileErrorCode,
    pub message: String,
}
impl AgentProfileError {
    /// `new AgentProfileError(status, code, message)`.
    pub fn new(status: i64, code: AgentProfileErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for AgentProfileError {
    fn name(&self) -> Cow<'static, str> {
        "AgentProfileError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        [("status".to_owned(), Value::from(self.status))].into_iter().collect()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}

/// TS `profileErrors`: one constructor per refusal (`return Err(profile_errors::not_found(id).into())`).
pub mod profile_errors {
    use super::{AgentProfileError, AgentProfileErrorCode as Code};

    pub fn invalid(message: impl Into<String>) -> AgentProfileError {
        AgentProfileError::new(400, Code::InvalidRequest, message)
    }
    pub fn invalid_name(message: impl Into<String>) -> AgentProfileError {
        AgentProfileError::new(400, Code::InvalidName, message)
    }
    pub fn invalid_item(message: impl Into<String>) -> AgentProfileError {
        AgentProfileError::new(400, Code::InvalidItem, message)
    }
    pub fn unknown_agent(agent: &str) -> AgentProfileError {
        AgentProfileError::new(404, Code::UnknownAgent, format!("Unknown agent \"{agent}\"."))
    }
    pub fn not_installed(label: &str) -> AgentProfileError {
        AgentProfileError::new(404, Code::AgentNotInstalled, format!("{label} is not installed on this host."))
    }
    pub fn kind_not_supported(label: &str, kind: &str) -> AgentProfileError {
        AgentProfileError::new(400, Code::KindNotSupported, format!("{label} has no {kind} items."))
    }
    pub fn not_found(id: &str) -> AgentProfileError {
        AgentProfileError::new(404, Code::ItemNotFound, format!("No item \"{id}\"."))
    }
    pub fn exists(name: &str) -> AgentProfileError {
        AgentProfileError::new(409, Code::ItemExists, format!("\"{name}\" already exists."))
    }
    pub fn locked(name: &str) -> AgentProfileError {
        AgentProfileError::new(403, Code::ItemLocked, format!("\"{name}\" is managed by Orquester or the agent itself and cannot be changed here."))
    }
    pub fn not_editable(name: &str) -> AgentProfileError {
        AgentProfileError::new(403, Code::NotEditable, format!("\"{name}\" cannot be edited here."))
    }
    pub fn not_toggleable(name: &str) -> AgentProfileError {
        AgentProfileError::new(403, Code::NotToggleable, format!("\"{name}\" cannot be turned on or off here."))
    }
    pub fn not_deletable(name: &str) -> AgentProfileError {
        AgentProfileError::new(403, Code::NotDeletable, format!("\"{name}\" cannot be deleted here."))
    }
    /// `conflict()` with its default message.
    pub fn conflict() -> AgentProfileError {
        conflict_with("It changed on disk since you loaded it. The list has been refreshed.")
    }
    /// `conflict(message)`.
    pub fn conflict_with(message: impl Into<String>) -> AgentProfileError {
        AgentProfileError::new(409, Code::ProfileConflict, message)
    }
    pub fn unreadable(path: &str, detail: &str) -> AgentProfileError {
        AgentProfileError::new(409, Code::ConfigUnreadable, format!("{path} could not be read ({detail}). Fix the file before changing it here."))
    }
    pub fn stash_conflict(path: &str) -> AgentProfileError {
        AgentProfileError::new(409, Code::StashConflict, format!("Cannot turn it back on: {path} is now taken by something else."))
    }
    pub fn cli_failed(command: &str, detail: &str) -> AgentProfileError {
        AgentProfileError::new(502, Code::AgentCliFailed, format!("{command} failed: {detail}"))
    }
    pub fn verify_failed(path: &str, detail: &str) -> AgentProfileError {
        AgentProfileError::new(500, Code::WriteVerifyFailed, format!("{path} no longer parsed after the write and was restored ({detail})."))
    }
    pub fn import_not_found(import_id: &str) -> AgentProfileError {
        AgentProfileError::new(404, Code::ImportNotFound, format!("Import \"{import_id}\" expired or does not exist. Scan again."))
    }
    pub fn import_failed(message: impl Into<String>) -> AgentProfileError {
        AgentProfileError::new(400, Code::ImportFailed, message)
    }
    pub fn upload_too_large(limit: i64) -> AgentProfileError {
        AgentProfileError::new(413, Code::UploadTooLarge, format!("The upload is larger than {limit} bytes."))
    }
}
