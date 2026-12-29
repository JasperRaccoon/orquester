//! Port of apps/daemon/src/devices/android/agent-device-daemon.ts: the local agent-device daemon,
//! started under the host's private environment (its state, home and claims dirs in the appdir; idle timeout off; HTTP server
//! mode) by the cheapest command that brings it up (`agent-device devices --json`; there is no `daemon start`). It publishes
//! `<AGENT_DEVICE_STATE_DIR>/daemon.json` (0600: port and token); this writes the `--config` file (0600, `daemonBaseUrl` +
//! `daemonAuthToken`) the agent-device runner passes on every call, so the token never appears in argv. A restarted daemon reuses a
//! healthy agent-device daemon; a dead one is started again on the next check.
use super::exec::{ExecFn, ExecOptions, failure};
use super::executor::{DeviceExecutor, local_executor};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fetch::RequestInit;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::path::{dirname, join};
use rt::{Env, Error, LocalBoxFuture, Promise, json, num};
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
    let info = json::parse(text).ok()?;
    let port = json::get_num(&info, &["httpPort"]).filter(|port| num::is_integer(*port) && *port > 0.0)?;
    let token = json::get_str(&info, &["token"]).filter(|token| !token.is_empty())?;
    Some(AgentDeviceEndpoint { base_url: format!("http://127.0.0.1:{}", num::to_string(port)), token: token.to_owned() })
}

/// The `--config` file's content.
pub fn agent_device_config(endpoint: &AgentDeviceEndpoint) -> String {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Config<'a> {
        daemon_base_url: &'a str,
        daemon_auth_token: &'a str,
    }
    format!("{}\n", json::stringify_pretty(&Config { daemon_base_url: &endpoint.base_url, daemon_auth_token: &endpoint.token }, 2))
}

/// The base URL a daemon's port is reached at.
#[derive(Clone)]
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
        if let Some(starting) = self.starting.borrow().clone() {
            return starting;
        }
        let (this, signal) = (self.clone(), signal.cloned());
        let starting = rt::spawn(async move {
            let result = this.do_ensure(signal).await;
            this.starting.replace(None);
            result
        });
        if !starting.is_settled() {
            self.starting.replace(Some(starting.clone()));
        }
        starting
    }

    /// Whether the known daemon still answers; forgets it when not.
    pub async fn check(&self) -> bool {
        let Some(endpoint) = self.endpoint.borrow().clone() else { return false };
        if self.healthy(&endpoint).await {
            return true;
        }
        self.endpoint.replace(None);
        false
    }

    /// Forget the daemon without stopping it (a box link dropped; the next `ensure` finds it again).
    pub fn forget(&self) {
        *self.endpoint.borrow_mut() = None;
        *self.reached.borrow_mut() = None;
    }

    /// `agent-device daemon stop` for this state dir, once a start in flight ended; the config file goes.
    pub async fn stop(&self) -> rt::Result<()> {
        let starting = self.starting.borrow().clone();
        if let Some(starting) = starting {
            let _ = starting.await;
        }
        self.forget();
        if let Some(entry) = (self.deps.entry)() {
            let args = [entry.as_str(), "daemon", "stop", "--state-dir", &self.deps.state_dir].map(String::from).into();
            let options = ExecOptions { env: Some(self.deps.env.clone()), timeout_ms: Some(15_000), ..Default::default() };
            let _ = (self.deps.exec)(self.deps.node_path.clone(), args, options).await;
        }
        fs::rm(&self.deps.config_path, RmOptions::FORCE).await
    }

    /// Orquester shuts down: [`Self::stop`], but a start in flight is not waited for. The next run finds the daemon it starts.
    pub async fn close(&self) -> rt::Result<()> {
        if self.starting.borrow().is_some() { Ok(()) } else { self.stop().await }
    }

    fn failed(&self, message: String) -> Error {
        self.last_error.replace(Some(message.clone()));
        Error::new(message)
    }

    async fn do_ensure(&self, signal: Option<AbortSignal>) -> rt::Result<()> {
        if let Some(existing) = self.read_info().await?
            && self.healthy(&existing).await
        {
            return self.publish(existing).await;
        }
        let Some(entry) = (self.deps.entry)() else { return Err(self.failed("agent-device is not installed.".into())) };
        self.x.mkdir(&self.deps.state_dir, Some(0o700)).await?;
        let options = ExecOptions { env: Some(self.deps.env.clone()), timeout_ms: Some(90_000), signal, ..Default::default() };
        let result = (self.deps.exec)(self.deps.node_path.clone(), vec![entry, "devices".into(), "--json".into()], options).await?;
        if let Some(started) = self.read_info().await?
            && self.healthy(&started).await
        {
            let ready = format!("[devices] agent-device daemon ready ({})", started.base_url);
            self.publish(started).await?;
            self.deps.logger.info(&ready);
            return Ok(());
        }
        Err(self.failed(format!("agent-device did not start: {}", failure(&result))))
    }

    async fn publish(&self, endpoint: AgentDeviceEndpoint) -> rt::Result<()> {
        let path = &self.deps.config_path;
        let content = agent_device_config(&endpoint);
        let current = fs::read_file_to_string(path).await.unwrap_or_default();
        if current != content {
            fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE.mode(0o700)).await?;
            let temp = format!("{path}.{}.tmp", &rt::crypto::random_uuid()[..8]);
            fs::write_file_with(&temp, content, WriteFileOptions::new().mode(0o600)).await?;
            fs::rename(&temp, path).await?;
        }
        self.endpoint.replace(Some(endpoint));
        self.last_error.replace(None);
        Ok(())
    }

    /// `daemon.json` where it runs, its port mapped to how this daemon reaches it.
    async fn read_info(&self) -> rt::Result<Option<AgentDeviceEndpoint>> {
        let text = self.x.read_text(&join(&[&self.deps.state_dir, "daemon.json"])).await?;
        let info = parse_daemon_info(&text.unwrap_or_default());
        let (Some(info), Some(endpoint)) = (&info, &self.deps.endpoint) else { return Ok(info) };
        // As TS reads it back: "" (0) for port 80, http's own.
        let port = num::number(rt::url::Url::parse(&info.base_url)?.port()) as i64;
        let known = self.reached.borrow().clone().filter(|reached| reached.port == port);
        let base_url = match known {
            Some(reached) => reached.base_url,
            None => {
                let base_url = endpoint(port).await?;
                self.reached.replace(Some(Reached { port, base_url: base_url.clone() }));
                base_url
            }
        };
        Ok(Some(AgentDeviceEndpoint { base_url, token: info.token.clone() }))
    }

    async fn healthy(&self, endpoint: &AgentDeviceEndpoint) -> bool {
        let init = RequestInit { signal: Some(AbortSignal::timeout(2_000)), ..Default::default() };
        let Ok(response) = rt::fetch(format!("{}/health", endpoint.base_url), init).await else { return false };
        let _ = response.bytes().await;
        response.ok()
    }
}

#[cfg(test)]
#[path = "agent_device_daemon_test.rs"]
mod agent_device_daemon_test;
