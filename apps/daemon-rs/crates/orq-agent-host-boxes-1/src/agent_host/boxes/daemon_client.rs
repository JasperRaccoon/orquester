//! Port of apps/daemon/src/agent-host/boxes/daemon-client.ts
//!
//! Agent host: the daemon calls a box launch makes (spec 2026-10-19 §7, §8.3, §8.5), over the daemon's unix socket with the host's own
//! bearer:
//!
//! - `daemon_routes_for_host::BOX_TOKEN`: the token broker's short-lived access token for one agent account (never a refresh token);
//! - `daemon_routes_for_host::BOX_SYNC`: the config and transcript sync seams (`BoxConfigSync`, `BoxTranscriptSync`), which live in the
//!   daemon.
//!
//! Every call is bounded. A token's value is never logged: errors carry the daemon's code and message only.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::{BoxSyncRequest, BoxTokenRequest, agent_host_auth_value, daemon_routes_for_host};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxSyncScope, BoxTranscriptRequest};
use rt::abort::AbortSignal;
use rt::http::{self, AgentChoice, HttpHeaders, IncomingMessage, RequestOptions};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, ErrorClass, Promise, Result, buffer, json};
use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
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
/// A full hash comparison may run before a CLI starts (spec §8.3).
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

/// What [`create_daemon_box_token_source`] is built from.
#[derive(Clone)]
pub struct DaemonBoxTokenSourceOptions {
    pub call: DaemonCallOptions,
    /// Default [`BOX_TOKEN_TIMEOUT_MS`].
    pub timeout_ms: Option<i64>,
}
impl From<DaemonCallOptions> for DaemonBoxTokenSourceOptions {
    fn from(call: DaemonCallOptions) -> Self {
        Self { call, timeout_ms: None }
    }
}

/// What [`create_daemon_box_sync_client`] is built from.
#[derive(Clone)]
pub struct DaemonBoxSyncClientOptions {
    pub call: DaemonCallOptions,
    /// Of a launch's calls. Default [`BOX_SYNC_TIMEOUT_MS`].
    pub timeout_ms: Option<i64>,
    /// Default [`BOX_TURN_SYNC_TIMEOUT_MS`].
    pub turn_timeout_ms: Option<i64>,
    /// Default [`BOX_TURN_START_TIMEOUT_MS`].
    pub turn_start_timeout_ms: Option<i64>,
}
impl From<DaemonCallOptions> for DaemonBoxSyncClientOptions {
    fn from(call: DaemonCallOptions) -> Self {
        Self { call, timeout_ms: None, turn_timeout_ms: None, turn_start_timeout_ms: None }
    }
}

type Settle = Rc<dyn Fn(Result<Value>)>;

/// Reads an answer's body (at most [`MAX_RESPONSE_BYTES`]) and settles the call with it. The first settle counts.
fn read_answer(response: &IncomingMessage, what: &str, settle: &Settle) {
    let body: Rc<RefCell<Vec<u8>>> = Rc::default();
    let received = Cell::new(0);
    let unavailable = |message: String| BoxDaemonCallError::new("UNAVAILABLE", message, None);
    response.on_data({
        let (body, settle, response) = (body.clone(), settle.clone(), response.downgrade());
        let too_large = unavailable(format!("Orquester's answer to {what} was too large."));
        move |chunk| {
            received.set(received.get() + chunk.len());
            if received.get() > MAX_RESPONSE_BYTES {
                if let Some(response) = response.upgrade() {
                    response.destroy();
                }
                settle(Err(too_large.clone().into()));
                return;
            }
            body.borrow_mut().extend_from_slice(chunk);
        }
    });
    response.on_error({
        let (settle, cut_off) = (settle.clone(), unavailable(format!("Orquester's answer to {what} was cut off.")));
        move |_| settle(Err(cut_off.clone().into()))
    });
    let (settle, what, status) = (settle.clone(), what.to_owned(), i64::from(response.status_code()));
    response.on_end(move || {
        let parsed = json::parse(&buffer::into_utf8(body.take())).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            settle(Ok(parsed));
            return;
        }
        let code = json::get_str(&parsed, &["code"]).unwrap_or(if status == 404 { "NOT_SUPPORTED" } else { "UNAVAILABLE" });
        let message = match json::get_str(&parsed, &["message"]) {
            Some(message) => message.to_owned(),
            None if status == 404 => format!("This Orquester build cannot {what} for a box."),
            None => format!("Orquester answered {status} to {what}."),
        };
        settle(Err(BoxDaemonCallError::new(code, message, Some(status)).into()));
    });
}

/// `POST` `body` to `path`, now. Settles with the 2xx answer's JSON (null when it does not read), or fails with a [`BoxDaemonCallError`].
fn post_json(
    options: &DaemonCallOptions,
    path: &str,
    body: &impl Serialize,
    timeout_ms: i64,
    signal: Option<&AbortSignal>,
    what: &str,
) -> Promise<Result<Value>> {
    let payload = json::stringify(body);
    let request = http::request(RequestOptions {
        socket_path: Some((options.socket_path)()),
        agent: AgentChoice::New,
        path: Some(path.to_owned()),
        method: Some("POST".to_owned()),
        headers: HttpHeaders::from([
            ("host", "daemon.localhost".to_owned()),
            ("authorization", agent_host_auth_value(&options.token)),
            ("content-type", "application/json".to_owned()),
            ("content-length", payload.len().to_string()),
        ])
        .into(),
        ..Default::default()
    });
    let request = match request {
        Ok(request) => request,
        Err(error) => return Promise::resolved(Err(error)),
    };
    let answer = Deferred::new();
    let timer: Rc<RefCell<Option<Timer>>> = Rc::default();
    let listener: Rc<Cell<Option<u64>>> = Rc::default();
    let settle: Settle = Rc::new({
        let (answer, timer, listener, signal) = (answer.clone(), timer.clone(), listener.clone(), signal.cloned());
        move |result| {
            if !answer.resolve(result) {
                return;
            }
            if let Some(timer) = timer.take() {
                timer.clear();
            }
            if let (Some(signal), Some(id)) = (&signal, listener.take()) {
                signal.off(id);
            }
        }
    });
    // Heard from the start: a request destroyed before it has a socket still fails with "socket hang up".
    request.on_error({
        let (settle, what) = (settle.clone(), what.to_owned());
        move |error| {
            let message = format!("Orquester could not be reached to {what}: {}", error.message());
            settle(Err(BoxDaemonCallError::new("UNAVAILABLE", message, None).into()));
        }
    });
    request.on_response({
        let (settle, what) = (settle.clone(), what.to_owned());
        move |response| read_answer(response, &what, &settle)
    });
    let give_up = |code: &str, message: String| {
        let (request, settle, error) = (request.clone(), settle.clone(), BoxDaemonCallError::new(code, message, None));
        move || {
            request.destroy();
            settle(Err(error.clone().into()));
        }
    };
    timer.replace(Some(set_timeout(timeout_ms, give_up("TIMEOUT", format!("Orquester did not {what} in time.")))));
    if let Some(signal) = signal {
        let on_abort = give_up("ABORTED", format!("Stopped waiting for Orquester to {what}."));
        if signal.aborted() {
            on_abort();
            return answer.promise();
        }
        listener.set(Some(signal.on_abort(move |_| on_abort())));
    }
    request.end_with(payload);
    answer.promise()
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
pub fn create_daemon_box_token_source(options: DaemonBoxTokenSourceOptions) -> Rc<dyn BoxTokenSource> {
    Rc::new(DaemonBoxTokenSource(options))
}

struct DaemonBoxTokenSource(DaemonBoxTokenSourceOptions);
#[async_trait(?Send)]
impl BoxTokenSource for DaemonBoxTokenSource {
    async fn get_token(&self, request: &BoxTokenRequest, signal: Option<&AbortSignal>) -> Result<AgentTokenGrant> {
        let timeout_ms = self.0.timeout_ms.unwrap_or(BOX_TOKEN_TIMEOUT_MS);
        let what = format!("issue a {} login token", request.agent.as_str());
        let value = post_json(&self.0.call, daemon_routes_for_host::BOX_TOKEN, request, timeout_ms, signal, &what).await?;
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
    fn launch_timeout_ms(&self) -> i64 {
        self.0.timeout_ms.unwrap_or(BOX_SYNC_TIMEOUT_MS)
    }
    fn turn_timeout_ms(&self) -> i64 {
        self.0.turn_timeout_ms.unwrap_or(BOX_TURN_SYNC_TIMEOUT_MS)
    }
}
#[async_trait(?Send)]
impl BoxSyncClient for DaemonBoxSyncClient {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::EnsureSynced { box_id: box_id.to_owned(), scope: scope.clone() };
        self.call(body, self.launch_timeout_ms(), signal, "sync the agent configuration into the box").await
    }
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::PushForResume { box_id: box_id.to_owned(), transcript: request.clone() };
        self.call(body, self.launch_timeout_ms(), signal, "copy the chat's transcript into the box").await
    }
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::PullAfterTurn { box_id: box_id.to_owned(), transcript: request.clone() };
        self.call(body, self.turn_timeout_ms(), signal, "copy the chat's transcript back from the box").await
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()> {
        let body = BoxSyncRequest::TurnEnded { box_id: box_id.to_owned(), thread_id: thread_id.to_owned() };
        self.call(body, self.turn_timeout_ms(), signal, "collect the turn's configuration changes").await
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
