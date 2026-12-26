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
use orq_agent_host_support_1::agent_host::host_protocol::BoxTokenRequest;
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxSyncScope, BoxTranscriptRequest};
use rt::abort::AbortSignal;
use rt::{ErrorClass, Result};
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

/// An `AgentTokenGrant` off the wire, field-wise; `None` when it is not one.
pub fn parse_agent_token_grant(value: &Value) -> Option<AgentTokenGrant> {
    todo!()
}

/// The token broker over the daemon's socket. Fails with [`BoxDaemonCallError`].
pub fn create_daemon_box_token_source(options: DaemonBoxTokenSourceOptions) -> Rc<dyn BoxTokenSource> {
    todo!()
}

/// The sync seams over the daemon's socket. Fails with [`BoxDaemonCallError`].
pub fn create_daemon_box_sync_client(options: DaemonBoxSyncClientOptions) -> Rc<dyn BoxSyncClient> {
    todo!()
}
