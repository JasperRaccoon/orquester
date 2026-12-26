//! Port of apps/daemon/src/agent-host/main.ts
//!
//! Agent host: the process entry and composition root (spec §3.1, §3.3, §8).
//!
//! A separate long-lived process (the daemon binary's `agent-host` subcommand, `AGENT_HOST_SUBCOMMAND` of the supervisor), in a tmux service session
//! (`orqsvc-agent-host`) so `KillMode=process` cannot take it down with a deploy. It hosts the adapters, owns every provider child, owns the
//! per-thread event logs, and serves the unix-socket HTTP API the daemon proxies.
//!
//! **Readiness is a gate, not a race** (§3.1, §8). The socket may be bound, but `GET /health` is answered only once the store is open, the adapters
//! are acquired and the §3.3 reconcile has been scheduled. Every fallible startup step sits before that boundary; a failure fails the gate, and every
//! queued and subsequent command answers with that error rather than hanging.
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterFactory, AdapterLogger};
use orq_agent_host_boxes_1::agent_host::boxes::BoxConnector;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::Orchestrator;
use orq_agent_host_server_1::agent_host::server::AgentHostServer;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::{Env, Promise, Result};
use std::rc::Rc;

/// The PATH a provider child runs with: deliberately wider than the daemon's own, which under systemd omits the per-user bin dirs sessions get
/// (§3.1). Mirrors `session_path()` in `tmux`.
pub fn host_session_path(_env: &Env) -> String {
    todo!()
}

/// [`read_host_boot_inputs`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostBootInputs {
    pub generation: i64,
    pub socket_path: String,
    pub token_path: String,
    pub foreign_thread_ids: Vec<String>,
}

/// Host updates (spec 2026-11-01 P2.3 R15): what the daemon told this host instance to be: its generation, socket, token file and the threads other
/// live hosts own. Without the variables it is generation 0 on the legacy names with no foreign threads, as every host before generations. A malformed
/// generation, or a foreign-threads file that is named but cannot be read or parsed, fails the boot: a host must never guess which threads are
/// another's.
pub async fn read_host_boot_inputs(_env: &Env, _appdir: &str) -> Result<HostBootInputs> {
    todo!()
}

/// A running host.
pub struct AgentHost {
    pub host_instance_id: String,
    pub orchestrator: Rc<dyn Orchestrator>,
    pub server: Rc<AgentHostServer>,
    /// Settles when the command gate is open (or fails with the startup error).
    pub ready: Promise<Result<()>>,
}
impl AgentHost {
    /// Tear the host down: every provider child stopped, every `session.exited` written, the socket and the stores closed. It has started when this
    /// returns; a repeat resolves at once.
    pub fn stop(&self) -> Promise<Result<()>> {
        todo!()
    }
}

/// [`start_agent_host`]'s options.
#[derive(Clone, Default)]
pub struct StartAgentHostOptions {
    /// `None`: `ORQUESTER_APPDIR`, else `~/.orquester`.
    pub appdir: Option<String>,
    /// `None`: this process's.
    pub env: Option<Env>,
    /// `None`: stderr, prefixed `[agent-host]`.
    pub logger: Option<Rc<dyn AdapterLogger>>,
    /// Called once an intentional `POST /stop` has fully torn the host down: every provider child stopped, every `session.exited` written. The daemon
    /// waits for this PROCESS to exit (its tmux service session ends with it) before spawning the replacement, so the process entry exits here rather
    /// than trusting an event loop that may still hold a handle to wind down on its own.
    pub on_stopped: Option<Rc<dyn Fn()>>,
    /// boxes (spec 2026-10-19 §8.5): opens a box's local relay socket, `connect_box_relay` in production. `None`: a box thread's start fails with a
    /// message saying this host cannot reach boxes (never runs its CLI here instead).
    pub box_connector: Option<BoxConnector>,
    /// The factory of each adapter id named here instead of the registry's (`adapters`): a stand-in provider for a host booted by a test fixture.
    /// Empty in production.
    pub adapter_factories: IndexMap<AgentAdapterId, AdapterFactory>,
}

/// Builds the host and binds its socket; [`AgentHost::ready`] settles later. Fails on bad boot inputs, before anything is bound.
pub async fn start_agent_host(_options: StartAgentHostOptions) -> Result<Rc<AgentHost>> {
    todo!()
}

/// The process entry. `args` are those after the subcommand: `--appdir <dir>` or `--appdir=<dir>`. Resolves to the exit code the process must exit with
/// at once: 0 after an intentional stop, SIGINT or SIGTERM (a stop that hangs is cut off after 3 s), 1 when the host failed to start.
pub async fn run_agent_host(_args: &[String]) -> i32 {
    todo!()
}
