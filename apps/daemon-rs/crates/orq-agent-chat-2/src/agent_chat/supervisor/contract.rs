//! The types and injection seams of `supervisor.ts`.
use crate::agent_chat::host_client::{AgentHostClient, AgentHostClientOptions};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::AgentHostHealthResponse;
use orq_config_3::config_pkg::RuntimePlatform;
use rt::LocalBoxFuture;
use rt::console::Logger;
use rt::process::Signal;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// `Stopped`: never started, or intentionally stopped. `Starting`: a spawn is in flight and readiness has not been reached.
/// `Healthy`: adopted, the socket answers with our token and the gate is open. `Foreign`: something else owns the socket and
/// rejects our token (§3.1 case 4); we log, and never kill or adopt. `Error`: latched after five failed respawns, or a failed
/// restart.
pub use orq_api_agent_chat_13::api_pkg::agent_chat::AgentHostStatusState as AgentHostState;

/// What an authenticated `GET /health` came to.
#[derive(Clone, Debug, PartialEq)]
pub enum ProbeOutcome {
    /// `{ ok: true, health }`.
    Healthy { health: AgentHostHealthResponse },
    /// The socket answered but rejected our token: a foreign process.
    Rejected,
    /// The socket answered, our token was fine, but it is not ready/healthy.
    NotReady { status: Option<i64> },
    /// Nothing is listening.
    Unreachable,
}
impl ProbeOutcome {
    /// The health of an `ok` outcome.
    pub fn health(&self) -> Option<&AgentHostHealthResponse> {
        match self {
            Self::Healthy { health } => Some(health),
            _ => None,
        }
    }
    /// `outcome.ok`.
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Healthy { .. })
    }
    /// Something answered on the socket.
    pub fn is_reachable(&self) -> bool {
        !matches!(self, Self::Unreachable)
    }
}

/// A directly-spawned host child (the no-tmux fallback).
pub trait DirectHostHandle {
    /// SIGTERM when `None`. A child that is already gone is no error.
    fn kill(&self, signal: Option<Signal>);
    fn pid(&self) -> Option<i64>;
    /// `Some(false)` once the child has exited; `None` when the spawner cannot tell.
    fn is_alive(&self) -> Option<bool> {
        None
    }
}

/// [`SupervisorTmux::new_service_session`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewServiceSessionOptions {
    pub name: String,
    pub cwd: String,
    pub env: IndexMap<String, String>,
    pub bin: String,
    pub args: Vec<String>,
}

/// The daemon's tmux, as far as supervision needs it.
#[async_trait(?Send)]
pub trait SupervisorTmux {
    /// False only when the session (or the server) is gone; an error when tmux cannot tell.
    async fn has_service_session(&self, name: &str) -> rt::Result<bool>;
    /// The live service sessions whose names start with `prefix`; an error when tmux cannot tell. `Ok(None)`: not implemented, and
    /// a registry the daemon cannot read is then checked one generation at a time.
    async fn list_service_sessions(&self, _prefix: &str) -> rt::Result<Option<Vec<String>>> {
        Ok(None)
    }
    async fn kill_service_session(&self, name: &str) -> rt::Result<()>;
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> rt::Result<()>;
}

rt::string_enum! {
    /// What `POST /threads/:id/adopt` came to.
    pub enum AdoptOutcome {
        Adopted = "adopted",
        /// It was not foreign there: nothing done.
        Owned = "owned",
        /// No such thread: nothing to adopt.
        Missing = "missing",
    }
}

/// Cancels a timer of [`SupervisorAdapters::set_timer`]; a later call does nothing.
pub type CancelTimer = Rc<dyn Fn()>;

/// Every side effect of the supervisor. The optional ones change what it does when they are absent.
#[derive(Clone)]
pub struct SupervisorAdapters {
    /// Authenticated `GET /health` on the socket of host `generation` (spec 2026-11-01 P2.2; 0 = the legacy names), through
    /// [`AgentHostSupervisor::client_for`](super::AgentHostSupervisor::client_for).
    pub probe: Rc<dyn Fn(i64) -> LocalBoxFuture<'static, ProbeOutcome>>,
    /// Ask host `generation` to write continuation markers and drain (§3.3, §6.3).
    pub request_stop: Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<()>>>,
    /// Host updates (P2.3 R18): `POST /retire` on host `generation` → the threads it keeps. `None` when the host predates the
    /// route (its route-miss 404); an error on any other failure. Bounded. Without it the supervisor never retires a host: every
    /// update is a Phase 1 restart.
    pub request_retire: Option<Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<Option<Vec<String>>>>>>,
    /// P2.3 R21: `POST /unretire`: undo a retire whose replacement failed. Bounded.
    pub request_unretire: Option<Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<()>>>>,
    /// P2.3 R17: `POST /threads/:id/adopt` on host `generation`: `(generation, thread_id)`. Bounded; an error is retried.
    pub request_adopt: Option<Rc<dyn Fn(i64, String) -> LocalBoxFuture<'static, rt::Result<AdoptOutcome>>>>,
    /// Agent goals §5.7: `POST /goals/hold`: a deploy's drain is blocked, so ask the host to hold every continuing goal between two
    /// of its turns. Each call renews a lease the host drops `GOAL_HOLD_LEASE_MS` after the last one. Every thread the host holds
    /// after the request, or `None` when the host predates the route (its route-miss 404). Must be bounded. Never awaited by a
    /// transition: one request at a time, the next evaluation asks again. Without it the drain waits as it did before §5.7.
    pub request_hold_goals: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Option<Vec<String>>>>>>,
    /// Agent goals §5.7, a host that predates `POST /goals/hold`: one blocking thread's running turn, read off the host's own
    /// snapshot (`GET /threads/:id/thread`). `None` when it cannot be read. Bounded.
    pub inspect_legacy_goal_turn: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<Option<LegacyGoalTurn>>>>>,
    /// The chat adapter the daemon's own tab record names for a thread, or `None` when it cannot tell. A cheap pre-filter for the
    /// legacy handover: a thread it names as anything but Codex cannot be a Codex goal loop, so no snapshot is read.
    pub thread_adapter: Option<Rc<dyn Fn(&str) -> Option<String>>>,
    /// `POST /threads/:id/session/stop` on the host. Bounded.
    pub stop_thread_session: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<()>>>>,
    /// `POST /goals/resume-sessions` (agent goals §5.7): resume these threads' provider sessions WITHOUT a turn. The threads the
    /// host took, or `None` when it predates the route. Bounded.
    pub resume_goal_sessions: Option<Rc<dyn Fn(Vec<String>) -> LocalBoxFuture<'static, rt::Result<Option<Vec<String>>>>>>,
    /// `None` on a host without a usable tmux: the host then dies with the daemon.
    pub tmux: Option<Rc<dyn SupervisorTmux>>,
    /// No-tmux fallback: a direct, non-detached child, from `(bin, args, env)`.
    pub spawn_direct: Rc<dyn Fn(&str, &[String], &IndexMap<String, String>) -> rt::Result<Rc<dyn DirectHostHandle>>>,
    pub now: Rc<dyn Fn() -> i64>,
    pub sleep: Rc<dyn Fn(i64) -> LocalBoxFuture<'static, ()>>,
    /// Run the function once after `ms`; the returned one cancels it. Defaults to an unref'd `set_timeout`. For deadlines that must
    /// fire without a health tick: the update grace (spec 2026-11-01 P1.4 R12).
    pub set_timer: Option<Rc<dyn Fn(i64, Box<dyn FnOnce()>) -> CancelTimer>>,
    /// The host reported a NEW `providers_revision`: its own background / session-start refresh changed a snapshot (§4.6.4). The
    /// daemon raises the coarse `agent.providers.changed` from here; without it a client keeps a stale catalog after a CLI upgrade
    /// or an expired login until a page reload.
    pub on_providers_revision: Option<Rc<dyn Fn()>>,
    /// The daemon's OWN view of which threads have live background work: the `background_liveness` its §6.4 summary poll reads per
    /// thread. It is unioned with the host's `background_work_thread_ids`, so a host from before that field is still drained only
    /// once its fleets are done. `None` means "not known yet", which holds such a host; no reader at all means "none".
    pub background_work_thread_ids: Option<Rc<dyn Fn() -> Option<Vec<String>>>>,
    /// The machine's 1-minute load average divided by its CPU count. Absent (or 0, as on Windows) means "never saturated": a silent
    /// host is restarted on the miss count alone.
    pub load_per_cpu: Option<Rc<dyn Fn() -> f64>>,
    /// `log`, `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}
impl SupervisorAdapters {
    /// The required effects, on the real clock (`now`, `sleep`), with every optional one absent.
    pub fn new(
        probe: Rc<dyn Fn(i64) -> LocalBoxFuture<'static, ProbeOutcome>>,
        request_stop: Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<()>>>,
        tmux: Option<Rc<dyn SupervisorTmux>>,
        spawn_direct: Rc<dyn Fn(&str, &[String], &IndexMap<String, String>) -> rt::Result<Rc<dyn DirectHostHandle>>>,
    ) -> Self {
        Self {
            probe,
            request_stop,
            request_retire: None,
            request_unretire: None,
            request_adopt: None,
            request_hold_goals: None,
            inspect_legacy_goal_turn: None,
            thread_adapter: None,
            stop_thread_session: None,
            resume_goal_sessions: None,
            tmux,
            spawn_direct,
            now: Rc::new(rt::time::now_ms),
            sleep: Rc::new(|ms| Box::pin(rt::time::sleep(ms))),
            set_timer: None,
            on_providers_revision: None,
            background_work_thread_ids: None,
            load_per_cpu: None,
            logger: None,
        }
    }
}

/// Agent goals §5.7 on a host from before the goal hold: one blocking thread's running turn, as that host's own snapshot records it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LegacyGoalTurn {
    /// A Codex goal's continuation: a Codex thread whose running turn AND the turn before it had no user message behind them (turns
    /// Codex started by itself), with no approval or question open.
    pub goal_loop: bool,
    /// The running turn's id, when known.
    pub turn_id: Option<String>,
    /// When the running turn started (epoch ms), when known.
    pub started_at: Option<i64>,
}

/// What [`AgentHostSupervisor::new`](super::AgentHostSupervisor::new) takes.
#[derive(Clone)]
pub struct SupervisorOptions {
    /// `<appdir>`: passed to the host as `--appdir`.
    pub appdir: String,
    /// `<appdir>/daemon/agent-host.token`: generation 0's.
    pub token_path: String,
    /// cwd for the host process.
    pub cwd: String,
    /// The explicit launch environment (§3.1/§8: never a spread of the daemon's own; [`build_agent_host_env`]).
    ///
    /// [`build_agent_host_env`]: super::build_agent_host_env
    pub env: IndexMap<String, String>,
    /// The binary that runs the host (`process.execPath` in production: the daemon's own executable).
    pub node_bin: String,
    pub adapters: SupervisorAdapters,
    /// The stamp of the agent-host code in the DAEMON's checkout (`support/code_stamp`). A healthy host reporting a different known
    /// stamp is a §3.1 case-3 drain-restart exactly like a protocol mismatch.
    pub code_stamp: Option<String>,
    /// [`PENDING_WAKE_DRAIN_CAP_MS`](super::PENDING_WAKE_DRAIN_CAP_MS) unless set: how long one pending wake holds a drain.
    pub pending_wake_cap_ms: Option<i64>,
    /// [`BACKGROUND_END_GRACE_MS`](super::BACKGROUND_END_GRACE_MS) unless set: the older host's grace after background work ends.
    pub background_end_grace_ms: Option<i64>,
    /// The platform the host sockets are named for (`agent_host_socket_path`); the daemon's own unless set. Generation 0's socket
    /// is the one `env` already names.
    pub platform: Option<RuntimePlatform>,
    /// Builds each generation's plain client ([`HostEndpoint::client`](crate::agent_chat::host_directory::HostEndpoint)); a real
    /// one unless set.
    pub create_client: Option<Rc<dyn Fn(AgentHostClientOptions) -> Rc<AgentHostClient>>>,
}

/// The primary host as supervised ([`AgentHostSupervisor::status`](super::AgentHostSupervisor::status)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostStatus {
    pub state: AgentHostState,
    pub host_instance_id: Option<String>,
    pub protocol_version: Option<i64>,
    /// True while a version-mismatch host is adopted and waiting to drain (§3.1 case 3).
    pub pending_version_restart: bool,
    pub pid: Option<i64>,
    pub reason: Option<String>,
}

/// [`AgentHostSupervisor::init`](super::AgentHostSupervisor::init)'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SupervisorInitOptions {
    /// Update a stale host as the step AFTER the boot, so `init()` returns with the old host adopted and serving.
    pub update_after_boot: bool,
}

/// [`build_agent_host_env`](super::build_agent_host_env)'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentHostEnvInput {
    /// The SESSION path (wider than the daemon's own under systemd).
    pub session_path: String,
    pub tmpdir: Option<String>,
    pub home: Option<String>,
    pub npm_config_prefix: Option<String>,
    pub appdir: String,
    pub socket_path: String,
    /// The DAEMON's own unix socket, which the host calls back on for session tools (design 2026-10-14 §1.1). Without it the host
    /// falls back to the appdir's default socket path.
    pub daemon_socket_path: Option<String>,
}
