//! Port of apps/daemon/src/mcp/reads.ts
use orq_api_5::api_pkg::{RegistryKind, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, CommandReceiptResponse, ThreadHeadQuery, ThreadHeadResponse, ThreadSnapshotPayload, agent_chat_command_path,
    agent_chat_routes, parse_thread_goal, thread_head_query_params,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error, expect_ok};
use rt::{Result, console, crypto, json, time};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::rc::Rc;

/// A summary off the wire. TS only casts it, so a field that does not read is left out rather than losing the row, and a goal's
/// `continuing` counts only when it is really `true`.
pub fn read_session(row: Value) -> Result<SessionSummary> {
    let error = match json::from_ref(&row) {
        Ok(session) => return Ok(session),
        Err(error) => error,
    };
    let Value::Object(fields) = row else { return Err(error) };
    let mut readable = Map::new();
    for (key, mut value) in fields {
        if let Some(continuing) = value.as_object_mut().filter(|_| key == "goal").and_then(|goal| goal.get_mut("continuing")) {
            *continuing = (*continuing == true).into();
        }
        let alone = Value::Object(Map::from_iter([(key.clone(), value.clone())]));
        if json::from_value::<SessionSummary>(alone).is_ok() {
            readable.insert(key, value);
        }
    }
    json::from_value(readable.into())
}

/// The sessions, of one project when given (an empty path is none).
pub async fn list_sessions(api: &dyn DaemonApi, project_path: Option<&str>) -> Result<Vec<SessionSummary>> {
    let query = json::non_empty(project_path).map(|path| [("projectPath".to_owned(), path.to_owned())].into());
    let res = api.request(DaemonMethod::Get, "/api/sessions", DaemonRequestOptions { query, ..Default::default() }).await?;
    expect_ok::<Vec<Value>>(res)?.into_iter().map(read_session).collect()
}

/// The session `session_id`; a SESSION_NOT_FOUND `ToolError` when no tab has it.
pub async fn find_session(api: &dyn DaemonApi, session_id: &str) -> Result<SessionSummary> {
    let found = list_sessions(api, None).await?.into_iter().find(|s| s.id == session_id);
    found.ok_or_else(|| ToolError::new("SESSION_NOT_FOUND", format!("No session with id \"{session_id}\". Use list_sessions.")).into())
}

/// [`find_session`], refusing a terminal tab with NOT_A_CHAT_SESSION.
pub async fn require_chat_session(api: &dyn DaemonApi, session_id: &str) -> Result<SessionSummary> {
    let session = find_session(api, session_id).await?;
    if session.kind != RegistryKind::AgentChat {
        let kind = if session.kind == RegistryKind::Shell { "terminal" } else { "legacy terminal agent" };
        let message = format!("Session \"{session_id}\" is a {kind} tab; this tool needs a chat session.");
        return Err(ToolError::new("NOT_A_CHAT_SESSION", message).into());
    }
    Ok(session)
}

/// The thread's whole retained window; any answer that is not a snapshot is an INTERNAL `ToolError`.
pub async fn read_thread(api: &dyn DaemonApi, session_id: &str) -> Result<ThreadSnapshotPayload> {
    let res = api.request(DaemonMethod::Get, &agent_chat_routes::thread(session_id), DaemonRequestOptions::default()).await?;
    let mut body: Value = expect_ok(res)?;
    if json::get_str(&body, &["kind"]) != Some("snapshot") {
        return Err(ToolError::new("INTERNAL", "Expected a thread snapshot.").into());
    }
    let mut thread = body.get_mut("thread").map(Value::take).unwrap_or_default();
    // Every reader takes the goal through `parse_thread_goal`: one that does not read is none, never an unreadable snapshot.
    if let Some(goal) = thread.get_mut("goal") {
        *goal = json::to_value(&parse_thread_goal(goal));
    }
    json::from_value(thread)
}

/// The thread's head, for a reader that needs its status, its running or latest turns, its open requests, its goal, its modes or
/// (with `reply_chars`) its last reply, and none of the retained window [`read_thread`] carries. TS's default `query` is
/// `&ThreadHeadQuery::default()`.
pub async fn read_thread_head(api: &dyn DaemonApi, session_id: &str, query: &ThreadHeadQuery) -> Result<ThreadHeadResponse> {
    let params = thread_head_query_params(query);
    let opts = DaemonRequestOptions { query: (!params.is_empty()).then_some(params), ..Default::default() };
    let body: Value = expect_ok(api.request(DaemonMethod::Get, &agent_chat_routes::thread_head(session_id), opts).await?)?;
    if !json::truthy_opt(body.get("head")) {
        return Err(ToolError::new("INTERNAL", "Expected a thread head.").into());
    }
    json::from_value(body)
}

fn default_retry_delay(attempt: i64) -> i64 {
    4_000.min(250 * 2_i64.pow(attempt as u32))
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
    let path = match name.into() {
        SendCommandName::Account => agent_chat_routes::account(session_id),
        SendCommandName::Command(name) => agent_chat_command_path(session_id, name),
    };
    // The command landed: an answer without a readable `seq` must not read as a failure.
    let receipt: Value = post_idempotent(api, &path, body, opts).await?;
    Ok(CommandReceiptResponse { seq: json::get_int(&receipt, &["seq"]).unwrap_or_default() })
}

/// POST a body carrying a fresh `commandId` to any route that is idempotent by it (a §6.2 command, a fork, a merge back), retrying
/// 503 HOST_UNAVAILABLE and a request that failed with the SAME id up to 3 times: [`send_command`]'s rule. TS only casts the
/// answer: `T = Value` never fails on a success.
pub async fn post_idempotent<T: DeserializeOwned>(api: &dyn DaemonApi, path: &str, body: impl Serialize, opts: SendCommandOptions) -> Result<T> {
    let delay = |attempt| opts.retry_delay_ms.as_ref().map_or_else(|| default_retry_delay(attempt), |delay| delay(attempt));
    let mut payload = Map::new();
    json::spread(&mut payload, &json::to_value(&body));
    payload.insert("commandId".into(), opts.command_id.clone().unwrap_or_else(crypto::random_uuid).into());
    let mut attempt = 0;
    loop {
        // Wait only between attempts: never before the first, never after the last.
        if attempt > 0 {
            time::sleep(delay(attempt - 1)).await;
        }
        let request = DaemonRequestOptions { body: Some(payload.clone().into()), ..Default::default() };
        let failure = match api.request(DaemonMethod::Post, path, request).await {
            Ok(res) if res.status < 400 => return json::from_value(res.body),
            Ok(res) => daemon_error(&res, None),
            Err(error) => {
                // The exception text can carry a host path: log it here, never hand it to the caller.
                console::error(&format!("[mcp] daemon call failed {error:?}"));
                ToolError::new("HOST_UNAVAILABLE", "The daemon call failed.")
            }
        };
        if failure.code != "HOST_UNAVAILABLE" || attempt == RETRIES {
            return Err(failure.into());
        }
        attempt += 1;
    }
}

#[cfg(test)]
#[path = "reads_test.rs"]
mod reads_test;
