//! Port of apps/daemon/src/mcp/reads.ts
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, CommandReceiptResponse, ThreadHeadQuery, ThreadHeadResponse, ThreadSnapshotPayload};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::Result;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::rc::Rc;

/// The sessions, of one project when given (an empty path is none).
pub async fn list_sessions(api: &dyn DaemonApi, project_path: Option<&str>) -> Result<Vec<SessionSummary>> {
    todo!()
}

/// The session `session_id`; a SESSION_NOT_FOUND `ToolError` when no tab has it.
pub async fn find_session(api: &dyn DaemonApi, session_id: &str) -> Result<SessionSummary> {
    todo!()
}

/// [`find_session`], refusing a terminal tab with NOT_A_CHAT_SESSION.
pub async fn require_chat_session(api: &dyn DaemonApi, session_id: &str) -> Result<SessionSummary> {
    todo!()
}

/// The thread's whole retained window; any answer that is not a snapshot is an INTERNAL `ToolError`.
pub async fn read_thread(api: &dyn DaemonApi, session_id: &str) -> Result<ThreadSnapshotPayload> {
    todo!()
}

/// The thread's head, for a reader that needs its status, its running or latest turns, its open requests, its goal, its modes or
/// (with `reply_chars`) its last reply, and none of the retained window [`read_thread`] carries. TS's default `query` is
/// `&ThreadHeadQuery::default()`.
pub async fn read_thread_head(api: &dyn DaemonApi, session_id: &str, query: &ThreadHeadQuery) -> Result<ThreadHeadResponse> {
    todo!()
}

const RETRIES: i64 = 3;

/// What [`send_command`] posts: a §6.2 command, or the account switch, which is a route of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SendCommandName {
    Command(AgentChatCommandName),
    /// `"account"`.
    Account,
}

impl From<AgentChatCommandName> for SendCommandName {
    fn from(name: AgentChatCommandName) -> Self {
        Self::Command(name)
    }
}

/// [`send_command`]'s and [`post_idempotent`]'s options.
#[derive(Clone, Default)]
pub struct SendCommandOptions {
    /// The wait in ms before the retry after `attempt` (from 0). Default: 250 ms doubling, at most 4 s.
    pub retry_delay_ms: Option<Rc<dyn Fn(i64) -> i64>>,
    /// Only for a caller that persisted the id BEFORE the POST, so a re-post after a crash is deduplicated by the host's receipts
    /// (the workflow engine, through chat-client). The MCP never passes it. Default: a fresh id.
    pub command_id: Option<String>,
}

impl SendCommandOptions {
    /// `{ retryDelayMs: () => 0 }`.
    pub fn without_delay() -> Self {
        Self { retry_delay_ms: Some(Rc::new(|_| 0)), command_id: None }
    }
}

/// POST a chat command with a fresh commandId; retry 503 HOST_UNAVAILABLE (and a request that failed) with the SAME id up to 3
/// times: the GUI's rule. `body` serialises to an object. The minted id always wins: a `commandId` in `body` is overwritten;
/// `opts.command_id` is the one exception.
pub async fn send_command(
    api: &dyn DaemonApi,
    session_id: &str,
    name: impl Into<SendCommandName>,
    body: impl Serialize,
    opts: SendCommandOptions,
) -> Result<CommandReceiptResponse> {
    todo!()
}

/// POST a body carrying a fresh `commandId` to any route that is idempotent by it (a §6.2 command, a fork, a merge back), retrying
/// 503 HOST_UNAVAILABLE and a request that failed with the SAME id up to 3 times: [`send_command`]'s rule. TS only casts the
/// answer: `T = Value` never fails on a success.
pub async fn post_idempotent<T: DeserializeOwned>(api: &dyn DaemonApi, path: &str, body: impl Serialize, opts: SendCommandOptions) -> Result<T> {
    todo!()
}
