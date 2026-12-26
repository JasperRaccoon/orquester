//! Port of apps/daemon/src/agent-host/adapters/grok/acp/connection.ts
//!
//! ACP client: a peer bound to a real child process (spec §3.1, §4.5 Grok). Ported from T3 Code (MIT):
//! `apps/server/src/provider/acp/AcpSessionRuntime.ts` (the spawn/handshake half) and `AcpStderr.ts`.
//!
//! Everything process-shaped lives here so [`AcpPeer`] stays transport-free and testable: spawning through `support/spawn.rs`, NDJSON line
//! framing, stderr capture/classification/redaction, the bounded handshake, and the "a dead child fails every parked request **before**
//! anything else" rule of §3.1.
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::InitializeResponse;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::{AcpFrameDirection, AcpPeer};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild, SpawnProviderChildOptions};
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifiedStderrLine, StderrCapture};
use rt::{Env, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `initialize`'s `clientInfo`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpClientInfo {
    pub name: String,
    pub version: String,
}

/// `spawn_provider_child`'s shape: [`AcpConnectionOptions::spawn_child`].
pub type AcpSpawnChild = Rc<dyn Fn(SpawnProviderChildOptions) -> Result<Rc<ProviderChild>>>;

/// What [`AcpConnection::spawn`] starts, and who hears of it. The callbacks may call back into the connection. The connection keeps them
/// until the child's exit was reported.
pub struct AcpConnectionOptions {
    /// Absolute path to the resolved binary. Never a bare name (§10).
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    pub cwd: String,
    pub client_info: AcpClientInfo,
    /// Home dirs collapsed to `~` in every redacted string.
    pub home_dirs: Vec<String>,
    /// One untranslated, ALREADY REDACTED frame, tagged with its direction.
    pub on_raw_frame: Option<Rc<dyn Fn(AcpFrameDirection, &Value)>>,
    /// One classified stderr line; the `drop` ones are not reported.
    pub on_stderr_line: Option<Rc<dyn Fn(&ClassifiedStderrLine)>>,
    pub on_warning: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
    /// The child is gone: how it ended, and the redacted stderr tail. Called exactly once, AFTER every parked request has been failed, so a
    /// handler can settle the turn knowing nothing is still waiting (§3.1).
    pub on_exit: Option<Box<dyn FnOnce(&ChildExitReason, &str)>>,
    /// Overrides `AGENT_HOST_DEADLINES.handshake_ms`.
    pub handshake_timeout_ms: Option<i64>,
    /// Passed to the peer: see `AcpPeerOptions::agent_own_reply_ids`.
    pub agent_own_reply_ids: Option<IndexSet<String>>,
    /// boxes (spec 2026-10-19 §8.5): start the child elsewhere, in a box through `orq-agent` (`boxes/remote_child.rs`), with the same
    /// `ProviderChild` shape. Absent: `spawn_provider_child`.
    pub spawn_child: Option<AcpSpawnChild>,
}
impl AcpConnectionOptions {
    /// The required fields; no home dir, callback or override.
    pub fn new(command: impl Into<String>, args: Vec<String>, env: Env, cwd: impl Into<String>, client_info: AcpClientInfo) -> Self {
        Self {
            command: command.into(),
            args,
            env,
            cwd: cwd.into(),
            client_info,
            home_dirs: Vec::new(),
            on_raw_frame: None,
            on_stderr_line: None,
            on_warning: None,
            on_exit: None,
            handshake_timeout_ms: None,
            agent_own_reply_ids: None,
            spawn_child: None,
        }
    }
}

/// [`AcpConnection::handshake`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpHandshakeInput {
    /// The auth method to send instead of the one the agent's answer names.
    pub auth_method_id: Option<String>,
    /// Send no `authenticate` at all.
    pub skip_authenticate: bool,
    /// boxes: a box's `grok.com` sign-in runs `orq-agent token grok`, which may wait on the broker. Default: the auth probe's deadline.
    pub auth_timeout_ms: Option<i64>,
}

/// An [`AcpPeer`] and the child process it talks to.
pub struct AcpConnection {
    pub peer: Rc<AcpPeer>,
    child: Rc<ProviderChild>,
    /// Shared with the pipes' listeners.
    stderr: Rc<StderrCapture>,
    client_info: AcpClientInfo,
    handshake_timeout_ms: Option<i64>,
    on_stderr_line: RefCell<Option<Rc<dyn Fn(&ClassifiedStderrLine)>>>,
    /// Taken when the exit is reported.
    on_exit: RefCell<Option<Box<dyn FnOnce(&ChildExitReason, &str)>>>,
    exit_seen: Cell<bool>,
}

impl AcpConnection {
    /// Spawn the child and wire its pipes. Does NOT perform the handshake. `Err` only for what Node's `spawn` throws at; a binary that cannot
    /// run is an exit.
    pub fn spawn(options: AcpConnectionOptions) -> Result<Rc<Self>> {
        todo!()
    }

    /// The child's local pid; `None` for one that did not start, or runs in a box.
    pub fn pid(&self) -> Option<i64> {
        self.child.pid
    }

    /// Whether the child is gone.
    pub fn has_exited(&self) -> bool {
        self.child.has_exited()
    }

    /// The redacted 4 KiB rolling stderr tail, for an exit error's excerpt.
    pub fn stderr_tail(&self) -> String {
        self.stderr.excerpt()
    }

    /// `initialize`, then **unconditionally** `authenticate`: the agent's own `authMethods` are not consulted for *whether* to call it, because
    /// `13-errors-and-rpcs.ndjson` shows `authenticate` accepting an unadvertised id with `{}`, so it can never be used to probe support.
    /// Which id is sent DOES come from the handshake: `_meta.defaultAuthMethodId` is the field that actually tracks the login state
    /// (`"cached_token"` with a bound account home, `null` without one). An interactive sign-in is never selected by itself: no usable id
    /// means no `authenticate`.
    pub async fn handshake(&self, input: AcpHandshakeInput) -> Result<InitializeResponse> {
        todo!()
    }

    /// Stop the child; the owning session classifies intentional exits. Resolves once it is gone.
    pub async fn stop(&self) {
        self.child.kill().await;
    }
}
