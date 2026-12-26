//! Port of apps/daemon/src/devices/android/agent-device-daemon.ts: the local agent-device daemon (devices spec §4, spikes §2),
//! started under the host's private environment (its state, home and claims dirs in the appdir; idle timeout off; HTTP server
//! mode) by the cheapest command that brings it up (`agent-device devices --json`; there is no `daemon start`). It publishes
//! `<AGENT_DEVICE_STATE_DIR>/daemon.json` (0600: port and token); this writes the `--config` file (0600, `daemonBaseUrl` +
//! `daemonAuthToken`) the agent-device runner passes on every call, so the token never appears in argv. A restarted daemon reuses a
//! healthy agent-device daemon; a dead one is started again on the next check.
use super::exec::ExecFn;
use super::executor::{DeviceExecutor, local_executor};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::{Env, LocalBoxFuture, Promise};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, PartialEq, Eq)]
pub struct AgentDeviceEndpoint {
    pub base_url: String,
    pub token: String,
}
/// Without the token.
impl std::fmt::Debug for AgentDeviceEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentDeviceEndpoint").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct AgentDeviceDaemonDeps {
    pub exec: ExecFn,
    pub node_path: String,
    /// The installed agent-device entry module, or `None`.
    pub entry: Rc<dyn Fn() -> Option<String>>,
    pub env: Env,
    /// Its state dir where it runs (`daemon.json`).
    pub state_dir: String,
    /// The `--config` file on this machine (always local: the agent-device CLI runs here).
    pub config_path: String,
    pub logger: Rc<dyn Logger>,
    /// Where the agent-device daemon runs (absent: this machine); `exec` must run there too.
    pub executor: Option<Rc<dyn DeviceExecutor>>,
    /// How this daemon reaches the agent-device daemon's port (absent: `http://127.0.0.1:<port>`); a box host forwards it. Called
    /// again when the port changes.
    pub endpoint: Option<Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<String>>>>,
}

/// `daemon.json` → the endpoint (HTTP mode: `httpPort`).
pub fn parse_daemon_info(text: &str) -> Option<AgentDeviceEndpoint> {
    todo!()
}

/// The `--config` file's content.
pub fn agent_device_config(endpoint: &AgentDeviceEndpoint) -> String {
    todo!()
}

/// The base URL a daemon's port is reached at.
struct Reached {
    port: i64,
    base_url: String,
}

/// Finds, starts and stops one agent-device daemon.
pub struct AgentDeviceDaemon {
    deps: AgentDeviceDaemonDeps,
    x: Rc<dyn DeviceExecutor>,
    endpoint: RefCell<Option<AgentDeviceEndpoint>>,
    starting: RefCell<Option<Promise<rt::Result<()>>>>,
    last_error: RefCell<Option<String>>,
    reached: RefCell<Option<Reached>>,
}
impl AgentDeviceDaemon {
    pub fn new(deps: AgentDeviceDaemonDeps) -> Rc<Self> {
        let x = deps.executor.clone().unwrap_or_else(|| local_executor());
        Rc::new(Self { deps, x, endpoint: RefCell::default(), starting: RefCell::default(), last_error: RefCell::default(), reached: RefCell::default() })
    }

    /// The config file while the daemon is known to run.
    pub fn config_path(&self) -> Option<String> {
        self.endpoint.borrow().is_some().then(|| self.deps.config_path.clone())
    }

    /// Why the last start failed.
    pub fn error(&self) -> Option<String> {
        self.last_error.borrow().clone()
    }

    /// Reuse a healthy daemon or start one; writes the config file. It starts now; concurrent calls share one run (and the first
    /// one's signal).
    pub fn ensure(self: &Rc<Self>, signal: Option<&AbortSignal>) -> Promise<rt::Result<()>> {
        todo!()
    }

    /// Whether the known daemon still answers; forgets it when not.
    pub async fn check(&self) -> bool {
        todo!()
    }

    /// Forget the daemon without stopping it (a box link dropped; the next `ensure` finds it again).
    pub fn forget(&self) {
        *self.endpoint.borrow_mut() = None;
        *self.reached.borrow_mut() = None;
    }

    /// `agent-device daemon stop` for this state dir; the config file goes.
    pub async fn stop(&self) -> rt::Result<()> {
        todo!()
    }
}
