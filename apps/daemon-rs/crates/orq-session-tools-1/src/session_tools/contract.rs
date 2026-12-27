//! Port of apps/daemon/src/session-tools/contract.ts
//!
//! The chat transport's shared types (unified MCP design 2026-10-15 §3.1, §9.4): the one port a chat tool reaches besides
//! `DaemonApi` (`request_secret`'s secret requests), the per-call timeout providers are told, and the result type. Used by both
//! processes (the agent host reads the timeout): types and constants only.
use mcp_sdk::types::CallToolResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::SecretRequestOutcome;
use rt::Promise;
use rt::abort::AbortSignal;

/// A request for a secret, as the asking tool states it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionSecretRequestInput {
    pub name: String,
    pub prompt: String,
    pub purpose: Option<String>,
}

/// How a request ended: the value only when the user provided it. Not serialisable on purpose, the value goes to one waiter only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionSecretRequestResult {
    Provided { value: String },
    Declined,
    Cancelled,
    TimedOut,
}

impl SessionSecretRequestResult {
    /// TS's `result.outcome`.
    pub fn outcome(&self) -> SecretRequestOutcome {
        match self {
            Self::Provided { .. } => SecretRequestOutcome::Provided,
            Self::Declined => SecretRequestOutcome::Declined,
            Self::Cancelled => SecretRequestOutcome::Cancelled,
            Self::TimedOut => SecretRequestOutcome::TimedOut,
        }
    }
}

/// The daemon's secret requests (`agent_chat/secret_requests.rs`), used as `Rc<dyn SessionSecretRequests>`.
pub trait SessionSecretRequests {
    /// Opens a private card in `thread_id` and waits for the user's answer, `signal`, or the request's own deadline. The value is
    /// held in memory and handed to this one waiter only. As in TS the card is open when this returns, awaited or not, and the
    /// wait never rejects. `delivered` resolves true once the call's result reached the agent host, false when it was dropped.
    fn request(
        &self,
        thread_id: &str,
        input: SessionSecretRequestInput,
        signal: AbortSignal,
        delivered: Option<Promise<bool>>,
    ) -> Promise<SessionSecretRequestResult>;
}

/// How long a provider lets a session-tool call run before it gives up on it, where the provider takes a per-server setting
/// (Codex `tool_timeout_sec`, OpenCode's registration `timeout`): a tool that waits, for the user or another thread, ends its own
/// wait first, by its own deadline, well inside this. Claude's default (~27 h) and Grok's (6 000 s) already exceed it.
pub const SESSION_TOOL_CALL_TIMEOUT_MS: i64 = 65 * 60 * 1000;

/// The MCP `CallToolResult` a chat call answers with; build it with `results.rs`.
pub type SessionToolResult = CallToolResult;
