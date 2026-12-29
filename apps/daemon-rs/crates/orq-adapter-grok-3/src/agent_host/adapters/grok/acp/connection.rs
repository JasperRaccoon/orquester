//! Port of apps/daemon/src/agent-host/adapters/grok/acp/connection.ts
//!
//! ACP client: a peer bound to a real child process. Ported from T3 Code (MIT):
//! `apps/server/src/provider/acp/AcpSessionRuntime.ts` (the spawn/handshake half) and `AcpStderr.ts`.
//!
//! Everything process-shaped lives here so [`AcpPeer`] stays transport-free and testable: spawning through `support/spawn.rs`, NDJSON line
//! framing, stderr capture/classification/redaction, the bounded handshake, and the "a dead child fails every parked request **before**
//! anything else" rule.
use indexmap::IndexSet;
use super::redact::{RedactAcpOptions, redact_acp_frame};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::meta::ACP_PROTOCOL_VERSION;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::InitializeResponse;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::{AcpFrameDirection, AcpPeer, AcpPeerOptions, AcpRequestOptions};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{
    ChildExitReason, DEFAULT_KILL_GRACE_MS, ProviderChild, SpawnProviderChildOptions, describe_exit, spawn_provider_child,
};
use orq_agent_host_support_1::agent_host::support::ndjson::{NdjsonLineReader, NdjsonWriter};
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifiedStderrLine, ClassifyOptions, StderrCapture, StderrLineClass};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use rt::time::set_timeout;
use rt::{Env, Result, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// Grok declares **no client capabilities**: the agent then never calls `fs/*` or `terminal/*` back, which is why those five client methods
/// have no handler anywhere in this adapter. Confirmed by every capture.
fn acp_client_capabilities() -> Value {
    json!({ "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false })
}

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
    /// Absolute path to the resolved binary. Never a bare name.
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
    /// The detail is ALREADY REDACTED, as a raw frame is.
    pub on_warning: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
    /// The child is gone: how it ended, and the redacted stderr tail. Called exactly once, AFTER every parked request has been failed, so a
    /// handler can settle the turn knowing nothing is still waiting.
    pub on_exit: Option<Box<dyn FnOnce(&ChildExitReason, &str)>>,
    /// Overrides `AGENT_HOST_DEADLINES.handshake_ms`.
    pub handshake_timeout_ms: Option<i64>,
    /// Passed to the peer: see `AcpPeerOptions::agent_own_reply_ids`.
    pub agent_own_reply_ids: Option<IndexSet<String>>,
    /// boxes: start the child elsewhere, in a box through `orq-agent` (`boxes/remote_child.rs`), with the same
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
}

impl AcpConnection {
    /// Spawn the child and wire its pipes. Does NOT perform the handshake. `Err` only for what Node's `spawn` throws at; a binary that cannot
    /// run is an exit.
    pub fn spawn(options: AcpConnectionOptions) -> Result<Rc<Self>> {
        let input = SpawnProviderChildOptions { command: options.command, args: options.args, env: options.env, cwd: options.cwd, kill_grace_ms: None };
        let child = match &options.spawn_child {
            Some(spawn_child) => spawn_child(input),
            None => spawn_provider_child(input),
        }?;

        let stderr = Rc::new(StderrCapture::new(ClassifyOptions { home_dirs: options.home_dirs.clone(), ..Default::default() }));
        // `NdjsonWriter` exists for exactly this: a wedged agent that stops reading stdin would otherwise buffer every outbound frame, prompt
        // bodies and permission replies included, with no ceiling.
        let writer = NdjsonWriter::new(Rc::new(child.stdin.clone()));
        let home_dirs: Rc<[String]> = options.home_dirs.into();
        let warned_home_dirs = home_dirs.clone();
        let peer = AcpPeer::new(AcpPeerOptions {
            on_frame: options.on_raw_frame.map(|on_raw_frame| -> Rc<dyn Fn(AcpFrameDirection, &Value)> {
                Rc::new(move |direction, frame| on_raw_frame(direction, &redact_acp_frame(frame, RedactAcpOptions { home_dirs: &home_dirs })))
            }),
            on_warning: options.on_warning.map(|on_warning| -> Rc<dyn Fn(&str, Option<&Value>)> {
                Rc::new(move |message, detail| {
                    let detail = detail.map(|detail| redact_acp_frame(detail, RedactAcpOptions { home_dirs: &warned_home_dirs }));
                    on_warning(message, detail.as_ref());
                })
            }),
            agent_own_reply_ids: options.agent_own_reply_ids,
            ..AcpPeerOptions::new(move |line| {
                writer.write_line(line);
                Ok(())
            })
        });

        let connection = Rc::new(Self {
            peer,
            child,
            stderr,
            client_info: options.client_info,
            handshake_timeout_ms: options.handshake_timeout_ms,
            on_stderr_line: RefCell::new(options.on_stderr_line),
            on_exit: RefCell::new(options.on_exit),
        });
        connection.attach();
        Ok(connection)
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

    /// `initialize`, then `authenticate` with the caller's id or the one [`resolve_auth_method_id`] picks; with neither, or with
    /// `skip_authenticate`, none is sent. `authenticate` cannot probe support: `13-errors-and-rpcs.ndjson` shows it accepting an unadvertised
    /// id with `{}`. `_meta.defaultAuthMethodId` tracks the login state (`"cached_token"` with a bound account home, `null` without one). An
    /// interactive sign-in is never selected by itself.
    pub async fn handshake(&self, input: AcpHandshakeInput) -> Result<InitializeResponse> {
        let timeout_ms = self.handshake_timeout_ms.unwrap_or(AGENT_HOST_DEADLINES.handshake_ms);
        let params = json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": acp_client_capabilities(),
            "clientInfo": { "name": self.client_info.name, "version": self.client_info.version },
        });
        let initialize = self.peer.request("initialize", Some(params), AcpRequestOptions::timeout(timeout_ms)).await?;

        if !input.skip_authenticate
            && let Some(method_id) = input.auth_method_id.or_else(|| resolve_auth_method_id(&initialize))
        {
            let timeout_ms = input.auth_timeout_ms.unwrap_or(AGENT_HOST_DEADLINES.auth_probe_ms);
            self.peer.request("authenticate", Some(json!({ "methodId": method_id })), AcpRequestOptions::timeout(timeout_ms)).await?;
        }
        match initialize {
            // TS reads fields off whatever came: only `null` throws.
            Value::Object(_) | Value::Null => json::from_value(initialize),
            _ => Ok(InitializeResponse::default()),
        }
    }

    /// Stop the child; the owning session classifies intentional exits. Resolves once it is gone.
    pub async fn stop(&self) {
        self.child.kill().await;
    }

    /// The listeners hold the connection weakly; the exit watcher holds it until the child is gone.
    fn attach(self: &Rc<Self>) {
        let reader = Rc::new(NdjsonLineReader::new());
        let (weak, lines) = (Rc::downgrade(self), reader.clone());
        self.child.stdout.on_data(move |chunk| {
            let Some(this) = weak.upgrade() else { return };
            for line in lines.push(chunk) {
                this.peer.handle_line(&line);
            }
        });
        let weak = Rc::downgrade(self);
        self.child.stdout.on_end(move || {
            let Some(this) = weak.upgrade() else { return };
            for line in reader.flush() {
                this.peer.handle_line(&line);
            }
            // A child that closes stdout but stays alive would leave the deadline-less `session/prompt` parked forever. Give the exit
            // watcher the kill grace to settle it properly; if the process really is still there after that, close the peer so every in-flight
            // request fails exactly once.
            let _ = set_timeout(DEFAULT_KILL_GRACE_MS, move || {
                if !this.child.has_exited() {
                    this.peer.close("grok: the agent closed its stdout while still running", None);
                }
            })
            .unref();
        });
        // An EPIPE on a child that has already gone is not actionable: the exit watcher is what decides the outcome.
        self.child.stdin.on_error(|_| {});

        let weak = Rc::downgrade(self);
        self.child.stderr.on_data(move |chunk| {
            if let Some(this) = weak.upgrade() {
                this.report_stderr(this.stderr.push(chunk));
            }
        });

        let (this, exited) = (self.clone(), self.child.exited.clone());
        rt::spawn(async move {
            if exited.is_settled() {
                // The caller gets the connection before it hears of the exit.
                rt::promise::after_microtasks(1).await;
            }
            let reason = exited.await;
            this.report_stderr(this.stderr.flush());
            this.on_stderr_line.take();
            // ORDER IS THE CONTRACT: every parked request is failed first, so an `on_exit` handler settling the turn cannot race a caller
            // still awaiting a reply that can never arrive.
            this.peer.close(&format!("grok: child {}", describe_exit(&reason)), Some(&this.stderr.excerpt()));
            let on_exit = this.on_exit.take();
            if let Some(on_exit) = on_exit {
                on_exit(&reason, &this.stderr.excerpt());
            }
        })
        .detach();
    }

    fn report_stderr(&self, lines: Vec<ClassifiedStderrLine>) {
        for line in lines.iter().filter(|line| line.class != StderrLineClass::Drop) {
            let on_stderr_line = self.on_stderr_line.borrow().clone();
            if let Some(on_stderr_line) = on_stderr_line {
                on_stderr_line(line);
            }
        }
    }
}

/// Auth methods that would start an INTERACTIVE sign-in. Selecting one on a headless stdio session asks the CLI to begin a browser login nobody
/// can see.
///
/// README observation 2: with a bound logged-in home the agent advertises `cached_token` and names it as `_meta.defaultAuthMethodId`; **without**
/// one the list collapses to `[{"id":"grok.com","description":"Sign in with Grok"}]` and `defaultAuthMethodId` is `null`. A "first advertised
/// method" fallback is precisely a rule for picking the sign-in on exactly the home where it must not be picked.
const INTERACTIVE_AUTH_METHOD_IDS: [&str; 3] = ["grok.com", "x.ai", "browser"];

/// Non-interactive ids, in preference order, when the agent names no default.
const NON_INTERACTIVE_AUTH_METHOD_IDS: [&str; 2] = ["cached_token", "xai.api_key"];

/// `_meta.defaultAuthMethodId` when the agent names one and it is not a sign-in, else a non-interactive advertised id, else `None`: send no
/// `authenticate` at all and let the first model call surface the login failure.
fn resolve_auth_method_id(initialize: &Value) -> Option<String> {
    let preferred = json::non_empty(json::get_str(initialize, &["_meta", "defaultAuthMethodId"]));
    if let Some(preferred) = preferred.filter(|id| !INTERACTIVE_AUTH_METHOD_IDS.contains(id)) {
        return Some(preferred.to_owned());
    }
    let methods = json::get_array(initialize, &["authMethods"]).map(Vec::as_slice).unwrap_or_default();
    let advertised: Vec<&str> = methods.iter().filter_map(|method| method.get("id")?.as_str()).collect();
    NON_INTERACTIVE_AUTH_METHOD_IDS.into_iter().find(|id| advertised.contains(id)).map(str::to_owned)
}

#[cfg(test)]
#[path = "connection_test.rs"]
mod connection_test;
