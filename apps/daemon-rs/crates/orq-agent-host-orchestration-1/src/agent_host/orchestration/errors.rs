//! Port of apps/daemon/src/agent-host/orchestration/errors.ts
//!
//! Command rejections (spec §6.2 "Failures").
//!
//! Ported from T3 Code (MIT): `apps/server/src/orchestration/Errors.ts` (`OrchestrationCommandInvariantError`,
//! `…CommandIdConflictError`, `…CommandPreviouslyRejectedError`), collapsed into one error class because the wire carries a closed code
//! list rather than a tagged union.
//!
//! A *provider-side* failure is never one of these: `/turn` answers as soon as the command is recorded, and a provider that then refuses
//! appends an activity with tone `error` (§6.2).
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatErrorBody, AgentChatErrorCode, AgentChatErrorEnvelope};
use rt::{Error, ErrorClass};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// A refused command: a code, the user's message, and an optional detail.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentChatCommandError {
    pub code: AgentChatErrorCode,
    pub message: String,
    pub detail: Option<Value>,
}
impl AgentChatCommandError {
    /// `new AgentChatCommandError(code, message)`.
    pub fn new(code: AgentChatErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), detail: None }
    }
    /// TS's optional last argument, of the constructor and of each function below.
    pub fn with_detail(self, detail: impl Into<Value>) -> Self {
        Self { detail: Some(detail.into()), ..self }
    }
    /// The HTTP status of its code.
    pub fn status(&self) -> i64 {
        status_for_code(self.code)
    }
    /// True when the rejection is persisted as a receipt and replayed on retry, so retrying the same `commandId` never turns a
    /// validation failure into a second attempt (§5.1 "Receipts").
    ///
    /// `COMMAND_ID_CONFLICT` is not, because the conflicting receipt already exists and belongs to another thread; `HOST_UNAVAILABLE` is
    /// not, because §6.2 tells the client to retry the same `commandId` once the host is back.
    pub fn recorded(&self) -> bool {
        use AgentChatErrorCode as Code;
        matches!(self.code, Code::InvalidCommand | Code::ThreadNotFound | Code::CommandRejected | Code::CompactionUnavailable)
    }
    /// The body the failed command answers.
    pub fn to_envelope(&self) -> AgentChatErrorEnvelope {
        AgentChatErrorEnvelope { error: AgentChatErrorBody { code: self.code, message: self.message.clone(), detail: self.detail.clone() } }
    }
}
impl ErrorClass for AgentChatCommandError {
    fn name(&self) -> Cow<'static, str> {
        "AgentChatCommandError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        self.detail.iter().map(|detail| ("detail".to_owned(), detail.clone())).collect()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "detail", "name"]
    }
}

/// `error instanceof AgentChatCommandError`; `error.downcast_ref::<AgentChatCommandError>()` reads its fields.
pub fn is_agent_chat_command_error(value: &Error) -> bool {
    value.is::<AgentChatCommandError>()
}

/// 400: the body failed validation.
pub fn invalid_command(message: impl Into<String>) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::InvalidCommand, message)
}

/// 404: `Thread '…' was not found.`
pub fn thread_not_found(thread_id: &str) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::ThreadNotFound, format!("Thread '{thread_id}' was not found."))
}

/// 409: an invariant refuses the command.
pub fn command_rejected(message: impl Into<String>) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::CommandRejected, message)
}

/// 409: a turn is running or another compaction is in flight.
pub fn compaction_unavailable(message: impl Into<String>) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::CompactionUnavailable, message)
}

/// Rebuild the recorded rejection of a previously-rejected `commandId` (§6.2). A code this build does not know is `COMMAND_REJECTED`.
pub fn replay_recorded_rejection(code: &str, message: &str, detail: Option<Value>) -> AgentChatCommandError {
    let code = AgentChatErrorCode::from_name(code).unwrap_or(AgentChatErrorCode::CommandRejected);
    AgentChatCommandError { code, message: message.to_owned(), detail }
}

/// The HTTP status of `code`.
pub const fn status_for_code(code: AgentChatErrorCode) -> i64 {
    match code {
        AgentChatErrorCode::InvalidCommand => 400,
        AgentChatErrorCode::ThreadNotFound => 404,
        AgentChatErrorCode::CommandIdConflict | AgentChatErrorCode::CommandRejected | AgentChatErrorCode::CompactionUnavailable => 409,
        AgentChatErrorCode::HostUnavailable => 503,
        // The thread index is missing or being rebuilt: only `GET …/history` answers it (`GET /search` answers 200 `indexed:false`
        // instead), and nothing about the live thread is affected. A read, never a recorded rejection; it clears itself.
        AgentChatErrorCode::IndexUnavailable => 503,
        // `GET …/items/:itemId/output` and `GET …/prompts/:messageId` alone. Codes of their own, so a route miss on an older host (a
        // generic 404 `THREAD_NOT_FOUND`) can be told apart. Reads, never recorded.
        AgentChatErrorCode::ItemNotFound | AgentChatErrorCode::PromptNotFound => 404,
        // `turn` with `ifIdle: true` while a turn is active (unified MCP §8.3): a refusal of the moment, never recorded; the same
        // command id may land at the next idle point.
        AgentChatErrorCode::TurnNotIdle => 409,
        // `POST …/agent-rows` alone: no open stream with that id on the thread; the client asks again on its next stream. A read.
        AgentChatErrorCode::StreamNotFound => 404,
        AgentChatErrorCode::ThreadNotOwned | AgentChatErrorCode::HostRetiring => 409,
    }
}
