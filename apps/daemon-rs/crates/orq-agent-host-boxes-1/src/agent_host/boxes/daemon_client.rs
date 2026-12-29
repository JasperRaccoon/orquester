//! Port of apps/daemon/src/agent-host/boxes/daemon-client.ts
//!
//! Agent host: the daemon calls a box launch makes, over the daemon's unix socket with the host's own
//! bearer:
//!
//! - `daemon_routes_for_host::BOX_TOKEN`: the token broker's short-lived access token for one agent account (never a refresh token);
//! - `daemon_routes_for_host::BOX_SYNC`: the config and transcript sync seams (`BoxConfigSync`, `BoxTranscriptSync`), which live in the
//!   daemon.
//!
//! Every call is bounded. A token's value is never logged: errors carry the daemon's code and message only.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::daemon_request::{DaemonAnswer, DaemonRequest, post_to_daemon};
use orq_agent_host_support_1::agent_host::host_protocol::{BoxSyncRequest, BoxTokenRequest, daemon_routes_for_host};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxSyncScope, BoxTranscriptRequest};
use rt::abort::AbortSignal;
use rt::{ErrorClass, Result, json};
use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

/// The token broker, as a box launch sees it.
#[async_trait(?Send)]
pub trait BoxTokenSource {
    async fn get_token(&self, request: &BoxTokenRequest, signal: Option<&AbortSignal>) -> Result<AgentTokenGrant>;
}

/// The sync seams, as a box launch sees them (the daemon owns the implementations).
#[async_trait(?Send)]
pub trait BoxSyncClient {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: Option<&AbortSignal>) -> Result<()>;
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()>;
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()>;
    async fn turn_ended(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()>;
    /// A live turn started: the box changes it makes wait for its [`Self::turn_ended`].
    async fn turn_started(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()>;
}

/// A refusal or failure of a daemon box call, with the daemon's own code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxDaemonCallError {
    pub code: String,
    pub message: String,
    pub status: Option<i64>,
}
impl BoxDaemonCallError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, status: Option<i64>) -> Self {
        Self { code: code.into(), message: message.into(), status }
    }
}
impl ErrorClass for BoxDaemonCallError {
    fn name(&self) -> Cow<'static, str> {
        "BoxDaemonCallError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), Value::from(self.status))])
    }
}

/// A token is asked for at a spawn: the broker may refresh on demand first.
pub const BOX_TOKEN_TIMEOUT_MS: i64 = 60_000;
/// A full hash comparison may run before a CLI starts.
pub const BOX_SYNC_TIMEOUT_MS: i64 = 10 * 60_000;
/// A turn's transcript mirror and its config-change set.
pub const BOX_TURN_SYNC_TIMEOUT_MS: i64 = 2 * 60_000;
/// A turn's start mark: an in-memory note in the daemon, no box I/O.
pub const BOX_TURN_START_TIMEOUT_MS: i64 = 15_000;

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Where the daemon is, and the host's bearer. No `Debug`: the token must not reach a log.
#[derive(Clone)]
pub struct DaemonCallOptions {
    pub socket_path: Rc<dyn Fn() -> String>,
    pub token: String,
}

/// What [`create_daemon_box_sync_client`] is built from.
#[derive(Clone)]
pub struct DaemonBoxSyncClientOptions {
    pub call: DaemonCallOptions,
    /// Default [`BOX_TURN_START_TIMEOUT_MS`].
    pub turn_start_timeout_ms: Option<i64>,
}
impl From<DaemonCallOptions> for DaemonBoxSyncClientOptions {
    fn from(call: DaemonCallOptions) -> Self {
        Self { call, turn_start_timeout_ms: None }
    }
}

/// `POST` `payload` to `path`. The 2xx answer's JSON (null when it does not read), or a [`BoxDaemonCallError`].
async fn post_json(
    options: &DaemonCallOptions,
    path: &str,
    payload: &impl Serialize,
    timeout_ms: i64,
    signal: Option<&AbortSignal>,
    what: &str,
) -> Result<Value> {
    let answer = post_to_daemon(DaemonRequest {
        socket_path: (options.socket_path)(),
        token: &options.token,
        path,
        payload,
        max_bytes: MAX_RESPONSE_BYTES,
        timeout_ms: Some(timeout_ms),
        signal,
    });
    let failed = |code: &str, message: String| Err(BoxDaemonCallError::new(code, message, None).into());
    let (status, body) = match answer.await {
        DaemonAnswer::Answer { status, body } => (status, body),
        DaemonAnswer::TooLarge => return failed("UNAVAILABLE", format!("Orquester's answer to {what} was too large.")),
        DaemonAnswer::CutOff => return failed("UNAVAILABLE", format!("Orquester's answer to {what} was cut off.")),
        DaemonAnswer::Timeout => return failed("TIMEOUT", format!("Orquester did not {what} in time.")),
        DaemonAnswer::Aborted => return failed("ABORTED", format!("Stopped waiting for Orquester to {what}.")),
        DaemonAnswer::Unreachable { message } => {
            return failed("UNAVAILABLE", format!("Orquester could not be reached to {what}: {message}"));
        }
    };
    if (200..300).contains(&status) {
        return Ok(body);
    }
    let code = json::get_str(&body, &["code"]).unwrap_or(if status == 404 { "NOT_SUPPORTED" } else { "UNAVAILABLE" });
    let message = match json::get_str(&body, &["message"]) {
        Some(message) => message.to_owned(),
        None if status == 404 => format!("This Orquester build cannot {what} for a box."),
        None => format!("Orquester answered {status} to {what}."),
    };
    Err(BoxDaemonCallError::new(code, message, Some(status.into())).into())
}

/// An `AgentTokenGrant` off the wire, field-wise; `None` when it is not one.
pub fn parse_agent_token_grant(value: &Value) -> Option<AgentTokenGrant> {
    let access_token = json::get_str(value, &["accessToken"]).filter(|token| !token.is_empty())?.to_owned();
    let expires_at = json::get_num(value, &["expiresAt"]).filter(|at| at.is_finite()).map(|at| at as i64);
    let entries = json::get_object(value, &["extra"]).into_iter().flatten();
    let extra: IndexMap<String, String> = entries.filter_map(|(key, entry)| Some((key.clone(), entry.as_str()?.to_owned()))).collect();
    Some(AgentTokenGrant { access_token, expires_at, extra: (!extra.is_empty()).then_some(extra) })
}

/// The token broker over the daemon's socket. Fails with [`BoxDaemonCallError`].
pub fn create_daemon_box_token_source(options: DaemonCallOptions) -> Rc<dyn BoxTokenSource> {
    Rc::new(DaemonBoxTokenSource(options))
}

struct DaemonBoxTokenSource(DaemonCallOptions);
#[async_trait(?Send)]
impl BoxTokenSource for DaemonBoxTokenSource {
    async fn get_token(&self, request: &BoxTokenRequest, signal: Option<&AbortSignal>) -> Result<AgentTokenGrant> {
        let what = format!("issue a {} login token", request.agent.as_str());
        let value = post_json(&self.0, daemon_routes_for_host::BOX_TOKEN, request, BOX_TOKEN_TIMEOUT_MS, signal, &what).await?;
        let unread = || BoxDaemonCallError::new("UNAVAILABLE", "Orquester's login token answer did not read.", Some(200));
        parse_agent_token_grant(&value).ok_or_else(|| unread().into())
    }
}

/// The sync seams over the daemon's socket. Fails with [`BoxDaemonCallError`].
pub fn create_daemon_box_sync_client(options: DaemonBoxSyncClientOptions) -> Rc<dyn BoxSyncClient> {
    Rc::new(DaemonBoxSyncClient(options))
}

struct DaemonBoxSyncClient(DaemonBoxSyncClientOptions);
impl DaemonBoxSyncClient {
    async fn call(&self, body: BoxSyncRequest, timeout_ms: i64, signal: Option<&AbortSignal>, what: &str) -> Result<()> {
        post_json(&self.0.call, daemon_routes_for_host::BOX_SYNC, &body, timeout_ms, signal, what).await.map(drop)
    }
}
#[async_trait(?Send)]
impl BoxSyncClient for DaemonBoxSyncClient {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::EnsureSynced { box_id: box_id.to_owned(), scope: scope.clone() };
        self.call(body, BOX_SYNC_TIMEOUT_MS, signal, "sync the agent configuration into the box").await
    }
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::PushForResume { box_id: box_id.to_owned(), transcript: request.clone() };
        self.call(body, BOX_SYNC_TIMEOUT_MS, signal, "copy the chat's transcript into the box").await
    }
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::PullAfterTurn { box_id: box_id.to_owned(), transcript: request.clone() };
        self.call(body, BOX_TURN_SYNC_TIMEOUT_MS, signal, "copy the chat's transcript back from the box").await
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::TurnEnded { box_id: box_id.to_owned(), thread_id: thread_id.to_owned() };
        self.call(body, BOX_TURN_SYNC_TIMEOUT_MS, signal, "collect the turn's configuration changes").await
    }
    async fn turn_started(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::TurnStarted { box_id: box_id.to_owned(), thread_id: thread_id.to_owned() };
        let timeout_ms = self.0.turn_start_timeout_ms.unwrap_or(BOX_TURN_START_TIMEOUT_MS);
        self.call(body, timeout_ms, signal, "note the turn's start for its configuration changes").await
    }
}

#[cfg(test)]
#[path = "daemon_client_test.rs"]
mod daemon_client_test;
