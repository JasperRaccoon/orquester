//! Port of apps/daemon/src/devices/android/hub.ts: the local expo-device-hub, used only to stream
//! and drive emulators by serial (`--platform android --hide-boot-device`), on a reserved loopback port with `--require-token`. It
//! runs detached (output to `logs/hub.log`, the token redacted by `hub-launcher.mjs`) so a daemon restart reattaches to it; its
//! pid and port are in the host's state file. Supervision polls (a reattached hub is not our child): a dead or unhealthy hub is
//! restarted with exponential backoff, reset after 60 s healthy. A machine that cannot be read says nothing about its hub: the hub
//! stays recorded, and is stopped before another one starts. So is one that no record names (the way to the machine failed while it
//! started), found by its own state file.
//!
//! Capture sessions linger for minutes after the last viewer leaves (ffmpeg keeps re-encoding a still screen) and the hub has no
//! API to end one without killing the emulator, so the hub is restarted ("recycled") once it has capture children and nobody
//! watches: [`RECYCLE_AFTER_LAST_VIEWER_MS`] after the proxy reports its last stream closed (`set_viewers(0)`), or, without counts
//! (a hub reattached after a restart), after [`RECYCLE_IDLE_MS`] with no loopback connection and no viewer signal. One hub streams
//! every device, so it waits until no device is watched.
//!
//! The token: with `--require-token` the hub CLI generates its own (it overwrites `EXPO_DEVICE_HUB_SESSION_TOKEN`), and publishes
//! it in `<EXPO_DEVICE_HUB_STATE_DIR>/server-<port>.json` (0600), where this reads it. It is never in argv, logs, or anything
//! returned to a client.
use super::emulator::ProcessMarker;
use super::executor::{DetachedSpawn, DeviceExecutor, local_executor};
use super::procs::{delay, descendants_of, established_on_port, is_process_alive, process_matches, wait_for_exit};
use super::state::HubRecord;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fetch::RequestInit;
use rt::process::{SIGKILL, SIGTERM};
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Env, Error, LocalBoxFuture, Promise, json, num};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// `hub-launcher.mjs` on this machine.
pub static HUB_LAUNCHER: LazyLock<String> = LazyLock::new(|| rt::assets::path("devices/android/hub-launcher.mjs"));
pub const HUB_READY_TIMEOUT_MS: i64 = 30_000;
pub const HUB_TICK_MS: i64 = 5_000;
pub const HUB_HEALTHY_RESET_MS: i64 = 60_000;
const HUB_BACKOFF_MAX_MS: i64 = 60_000;
pub const RECYCLE_IDLE_MS: i64 = 60_000;
/// After the proxy reports the last viewer gone: a short grace for a reconnect (a reload, a tab switch).
pub const RECYCLE_AFTER_LAST_VIEWER_MS: i64 = 15_000;

rt::string_enum! {
    pub enum HubStatus {
        Stopped = "stopped",
        Starting = "starting",
        Running = "running",
        Failed = "failed",
    }
}

#[derive(Clone)]
pub struct HubDeps {
    pub node_path: String,
    /// The installed hub's `cli.mjs`, or `None` when it is not installed.
    pub cli: Rc<dyn Fn() -> Option<String>>,
    pub env: Env,
    pub hub_state_dir: String,
    pub log_path: String,
    /// Marks this appdir's processes (`/proc/<pid>/environ`).
    pub marker: ProcessMarker,
    /// Record (or clear) the running hub in the host's state file.
    pub persist: Rc<dyn Fn(Option<HubRecord>) -> LocalBoxFuture<'static, rt::Result<()>>>,
    pub on_change: Rc<dyn Fn()>,
    pub logger: Rc<dyn Logger>,
    /// Where the hub runs (absent: this machine). Paths above are its paths.
    pub executor: Option<Rc<dyn DeviceExecutor>>,
    /// The launcher script where it runs (absent: [`HUB_LAUNCHER`]; a box host uploads it).
    pub launcher: Option<String>,
    /// How this daemon reaches the hub's port (absent: `http://127.0.0.1:<port>`); a box host forwards it over the box link. Its
    /// `close` ends the forward when the hub goes.
    pub endpoint: Option<Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<HubEndpoint>>>>,
}

/// The hub's port as this daemon reaches it.
#[derive(Clone)]
pub struct HubEndpoint {
    pub origin: String,
    pub close: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>,
}

/// The hub's arguments after the CLI path.
pub fn hub_args(port: i64) -> Vec<String> {
    ["--platform", "android", "--host", "127.0.0.1", "--port", &port.to_string(), "--require-token", "--hide-sidebar", "--hide-boot-device"].map(String::from).into()
}

/// The restart delay after `failures` failures in a row.
fn hub_backoff_ms(failures: i64) -> i64 {
    num::min(HUB_BACKOFF_MAX_MS as f64, 1_000.0 * 2_f64.powf(failures.saturating_sub(1).max(0) as f64)) as i64
}

/// The argument of [`should_recycle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecycleInput {
    pub capture_children: i64,
    pub connections: i64,
    /// Streams the proxy has open now; `None`: no count reported since the hub started.
    pub open_viewers: Option<i64>,
    /// When the proxy's count last dropped to 0.
    pub last_viewer_left_at: Option<i64>,
    pub last_viewer_at: Option<i64>,
    pub idle_since: Option<i64>,
    pub now: i64,
}

/// Whether a hub's capture sessions should be ended now (pure: the supervisor feeds it each tick).
pub fn should_recycle(input: &RecycleInput) -> bool {
    if input.capture_children == 0 {
        return false;
    }
    if let Some(open) = input.open_viewers {
        let Some(left_at) = input.last_viewer_left_at.filter(|_| open <= 0) else { return false };
        return input.now - left_at >= RECYCLE_AFTER_LAST_VIEWER_MS;
    }
    if input.connections > 0 {
        return false;
    }
    if input.last_viewer_at.is_some_and(|at| input.now - at < RECYCLE_IDLE_MS) {
        return false;
    }
    input.idle_since.is_some_and(|since| input.now - since >= RECYCLE_IDLE_MS)
}

/// Starts, watches, reattaches to and recycles one hub.
pub struct HubSupervisor {
    deps: HubDeps,
    x: Rc<dyn DeviceExecutor>,
    launcher: String,
    record: RefCell<Option<HubRecord>>,
    session_token: RefCell<Option<String>>,
    status: Cell<HubStatus>,
    detail: RefCell<Option<String>>,
    failures: Cell<i64>,
    healthy_since: Cell<Option<i64>>,
    timer: RefCell<Option<Timer>>,
    supervising: Cell<bool>,
    busy: RefCell<Promise<()>>,
    last_viewer_at: Cell<Option<i64>>,
    idle_since: Cell<Option<i64>>,
    open_viewers: Cell<Option<i64>>,
    last_viewer_left_at: Cell<Option<i64>>,
    /// The way to the hub's port, and the port (forwarded for a box).
    endpoint: RefCell<Option<(i64, HubEndpoint)>>,
}
impl HubSupervisor {
    pub fn new(deps: HubDeps) -> Rc<Self> {
        let x = deps.executor.clone().unwrap_or_else(|| local_executor());
        let launcher = deps.launcher.clone().unwrap_or_else(|| HUB_LAUNCHER.clone());
        Rc::new(Self {
            deps,
            x,
            launcher,
            record: RefCell::default(),
            session_token: RefCell::default(),
            status: Cell::new(HubStatus::Stopped),
            detail: RefCell::default(),
            failures: Cell::default(),
            healthy_since: Cell::default(),
            timer: RefCell::default(),
            supervising: Cell::default(),
            busy: RefCell::new(Promise::resolved(())),
            last_viewer_at: Cell::default(),
            idle_since: Cell::default(),
            open_viewers: Cell::default(),
            last_viewer_left_at: Cell::default(),
            endpoint: RefCell::default(),
        })
    }

    pub fn status(&self) -> HubStatus {
        self.status.get()
    }

    pub fn detail(&self) -> Option<String> {
        self.detail.borrow().clone()
    }

    /// The hub's origin as this daemon reaches it, while it runs.
    pub fn origin(&self) -> Option<String> {
        if self.status.get() != HubStatus::Running {
            return None;
        }
        let port = self.record.borrow().as_ref()?.port;
        self.endpoint.borrow().as_ref().filter(|(reached, _)| *reached == port).map(|(_, endpoint)| endpoint.origin.clone())
    }

    /// The recorded hub (pid, port), while one is known.
    pub fn current(&self) -> Option<HubRecord> {
        self.record.borrow().clone()
    }

    /// The hub's session token, while it runs.
    pub fn token(&self) -> Option<String> {
        if self.status.get() == HubStatus::Running { self.session_token.borrow().clone() } else { None }
    }

    pub fn pid(&self) -> Option<i64> {
        self.record.borrow().as_ref().map(|record| record.pid)
    }

    /// A viewer is watching a device of this hub (the service's viewer signal).
    pub fn note_viewer(&self) {
        self.last_viewer_at.set(Some(now_ms()));
        self.idle_since.set(None);
    }

    /// The proxy's count of open streams across every device of this hub.
    pub fn set_viewers(&self, count: i64) {
        let count = count.max(0);
        let previous = self.open_viewers.replace(Some(count));
        if count > 0 {
            self.last_viewer_at.set(Some(now_ms()));
        } else if previous.is_none_or(|previous| previous > 0) {
            self.last_viewer_left_at.set(Some(now_ms()));
        }
    }

    /// Reattach to a recorded hub that is still ours and healthy; false when it is not (one of ours is then stopped by the next start
    /// or stop). Fails when the machine cannot tell; the hub is then recorded all the same.
    pub async fn attach(self: &Rc<Self>, record: HubRecord) -> rt::Result<bool> {
        let ours = process_matches(record.pid, &self.deps.marker, &[&self.launcher], Some(&*self.x)).await;
        if matches!(ours, Ok(false)) {
            return Ok(false);
        }
        self.record.replace(Some(record.clone()));
        ours?;
        let Some(token) = self.read_token(&record).await? else { return Ok(false) };
        if !self.healthy(record.port).await {
            return Ok(false);
        }
        let HubRecord { pid, port, .. } = record;
        self.session_token.replace(Some(token));
        self.set_status(HubStatus::Running, None);
        self.healthy_since.set(Some(now_ms()));
        self.supervise();
        self.deps.logger.info(&format!("[devices] reattached to the device hub (pid {pid}, port {port})"));
        Ok(true)
    }

    /// Start (or keep) the hub, in turn with the other operations; resolves once it answers.
    pub fn start(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        self.serialize(async |hub| {
            let running = if hub.status.get() == HubStatus::Running { hub.pid() } else { None };
            if let Some(pid) = running
                && is_process_alive(pid, Some(&*hub.x)).await?
            {
                hub.supervise();
                return Ok(());
            }
            hub.supervise();
            hub.spawn_hub(None).await
        })
    }

    /// Stop supervising now, then stop the hub, in turn with the other operations.
    pub fn stop(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        self.detach();
        self.serialize(async |hub| {
            let killed = hub.kill().await;
            hub.set_status(HubStatus::Stopped, None);
            killed
        })
    }

    /// Stop supervising; the hub keeps running (a restarted daemon reattaches).
    pub fn detach(&self) {
        self.supervising.set(false);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }

    /// Forget the hub without stopping it (a box link dropped: it keeps running there and `attach` finds it again); the way to its
    /// port closes. It starts now.
    pub fn forget(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        self.detach();
        self.serialize(async |hub| {
            hub.record.replace(None);
            hub.session_token.replace(None);
            hub.close_endpoint().await;
            hub.set_status(HubStatus::Stopped, None);
            Ok(())
        })
    }

    /// Runs `f` once every operation before it ended.
    fn serialize(self: &Rc<Self>, f: impl AsyncFnOnce(Rc<Self>) -> rt::Result<()> + 'static) -> Promise<rt::Result<()>> {
        let (hub, busy) = (self.clone(), self.busy.borrow().clone());
        let next = rt::spawn(async move {
            busy.await;
            // `.then` never runs its callback on the caller's stack, even when nothing is waited for.
            rt::promise::after_microtasks(1).await;
            f(hub).await
        });
        let done = next.clone();
        self.busy.replace(rt::spawn(async move {
            let _ = done.await;
        }));
        next
    }

    fn set_status(&self, status: HubStatus, detail: Option<&str>) {
        if status == self.status.get() && detail == self.detail.borrow().as_deref() {
            return;
        }
        self.status.set(status);
        self.detail.replace(detail.map(String::from));
        (self.deps.on_change)();
    }

    fn supervise(self: &Rc<Self>) {
        if !self.supervising.replace(true) {
            self.schedule(HUB_TICK_MS);
        }
    }

    fn schedule(self: &Rc<Self>, ms: i64) {
        if !self.supervising.get() {
            return;
        }
        let hub = self.clone();
        let timer = set_timeout(ms, move || {
            hub.serialize(async |hub| {
                hub.tick().await;
                Ok(())
            })
            .detach();
        });
        if let Some(previous) = self.timer.replace(Some(timer.unref())) {
            previous.clear();
        }
    }

    async fn tick(self: &Rc<Self>) {
        if !self.supervising.get() {
            return;
        }
        if let Err(error) = self.supervise_once().await {
            // A failed start is counted by `spawn_hub`; anything else is a machine that did not answer, asked again next tick.
            if self.status.get() == HubStatus::Running {
                self.deps.logger.warn(&format!("[devices] the device hub could not be checked: {}", error.message()));
            }
        }
        self.schedule(if self.status.get() == HubStatus::Failed { hub_backoff_ms(self.failures.get()) } else { HUB_TICK_MS });
    }

    async fn supervise_once(self: &Rc<Self>) -> rt::Result<()> {
        let record = self.current();
        match (self.status.get(), record) {
            (HubStatus::Running, Some(record)) => {
                let alive = is_process_alive(record.pid, Some(&*self.x)).await?;
                if !alive || !self.healthy(record.port).await {
                    self.deps.logger.warn(&format!("[devices] the device hub {}; restarting it", if alive { "stopped answering" } else { "exited" }));
                    if alive {
                        self.kill().await?;
                    }
                    self.record.replace(None);
                    let _ = (self.deps.persist)(None).await;
                    self.fail("The device hub stopped; restarting it.");
                } else {
                    if self.healthy_since.get().is_some_and(|since| now_ms() - since >= HUB_HEALTHY_RESET_MS) {
                        self.failures.set(0);
                    }
                    self.maybe_recycle(&record).await?;
                }
            }
            (HubStatus::Failed, _) => self.spawn_hub(None).await?,
            _ => {}
        }
        Ok(())
    }

    fn fail(&self, message: &str) {
        self.failures.set(self.failures.get() + 1);
        self.healthy_since.set(None);
        self.set_status(HubStatus::Failed, Some(message));
    }

    async fn maybe_recycle(&self, record: &HubRecord) -> rt::Result<()> {
        let capture_children = descendants_of(record.pid, &self.x.proc_stats().await?).len() as i64;
        let connections = established_on_port(&self.x.tcp_rows().await?, record.port);
        let now = now_ms();
        if capture_children == 0 || connections > 0 {
            self.idle_since.set(None);
        } else if self.idle_since.get().is_none() {
            self.idle_since.set(Some(now));
        }
        let input = RecycleInput {
            capture_children,
            connections,
            open_viewers: self.open_viewers.get(),
            last_viewer_left_at: self.last_viewer_left_at.get(),
            last_viewer_at: self.last_viewer_at.get(),
            idle_since: self.idle_since.get(),
            now,
        };
        if !should_recycle(&input) {
            return Ok(());
        }
        let since = input.last_viewer_left_at.or(input.idle_since).unwrap_or(now);
        let seconds = num::round_i64((now - since) as f64 / 1000.0);
        self.deps.logger.info(&format!("[devices] recycling the device hub: {capture_children} capture process(es) with no viewer for {seconds} s"));
        self.kill().await?;
        self.spawn_hub(Some(record.port)).await
    }

    /// Start a hub, once the recorded one is gone; a failure counts once towards the backoff.
    async fn spawn_hub(&self, preferred_port: Option<i64>) -> rt::Result<()> {
        self.launch(preferred_port).await.inspect_err(|error| self.fail(error.message()))
    }

    async fn launch(&self, preferred_port: Option<i64>) -> rt::Result<()> {
        let Some(cli) = (self.deps.cli)() else { return Err(Error::new("expo-device-hub is not installed.")) };
        self.set_status(HubStatus::Starting, None);
        self.kill().await?;
        self.reap_strays().await?;
        let port = match preferred_port {
            Some(port) if self.x.is_port_free(port).await? => port,
            _ => self.x.pick_free_port().await?,
        };
        let args: Vec<String> = [self.launcher.clone(), cli].into_iter().chain(hub_args(port)).collect();
        let options = DetachedSpawn { env: self.deps.env.clone(), cwd: None, log_path: self.deps.log_path.clone() };
        let Ok(pid) = self.x.spawn_detached(&self.deps.node_path, &args, options).await else {
            return Err(Error::new("The device hub did not start."));
        };
        let record = HubRecord { pid, port, started_at: rt::date::iso(now_ms()) };
        self.record.replace(Some(record.clone()));
        (self.deps.persist)(Some(record.clone())).await?;
        let deadline = now_ms() + HUB_READY_TIMEOUT_MS;
        while now_ms() < deadline {
            if !is_process_alive(pid, Some(&*self.x)).await? {
                break;
            }
            if let Ok(Some(token)) = self.read_token(&record).await
                && self.healthy(port).await
            {
                self.session_token.replace(Some(token));
                self.healthy_since.set(Some(now_ms()));
                self.last_viewer_at.set(None);
                self.idle_since.set(None);
                self.open_viewers.set(self.open_viewers.get().map(|_| 0));
                self.last_viewer_left_at.set(None);
                self.set_status(HubStatus::Running, None);
                self.deps.logger.info(&format!("[devices] device hub started (pid {pid}, port {port})"));
                return Ok(());
            }
            delay(250, None).await?;
        }
        self.x.signal(Some(pid), pid, SIGKILL).await?;
        self.record.replace(None);
        self.close_endpoint().await;
        let _ = (self.deps.persist)(None).await;
        Err(Error::new(format!("The device hub did not start (see {}).", self.deps.log_path)))
    }

    /// Stop the recorded hub; it stays recorded when the machine cannot be asked.
    async fn kill(&self) -> rt::Result<()> {
        let (record, token) = (self.record.take(), self.session_token.take());
        let Some(record) = record else { return Ok(()) };
        if let Err(error) = self.end_ours(record.pid).await {
            self.record.replace(Some(record));
            self.session_token.replace(token);
            return Err(error);
        }
        self.close_endpoint().await;
        let _ = (self.deps.persist)(None).await;
        Ok(())
    }

    async fn end_ours(&self, pid: i64) -> rt::Result<()> {
        if process_matches(pid, &self.deps.marker, &[], Some(&*self.x)).await? { self.end_process(pid).await } else { Ok(()) }
    }

    /// SIGTERM, then SIGKILL when it does not end.
    async fn end_process(&self, pid: i64) -> rt::Result<()> {
        self.x.signal(Some(pid), pid, SIGTERM).await?;
        if !wait_for_exit(pid, 10_000, Some(200), Some(&*self.x)).await? {
            self.x.signal(Some(pid), pid, SIGKILL).await?;
            wait_for_exit(pid, 5_000, Some(200), Some(&*self.x)).await?;
        }
        Ok(())
    }

    /// Stop the hubs of this appdir whose start got no answer (only the state file each one wrote names them), and drop those files.
    async fn reap_strays(&self) -> rt::Result<()> {
        for name in self.x.list(&self.deps.hub_state_dir).await? {
            if !rt::re!(r"^server-\d+\.json$").test(&name) {
                continue;
            }
            let state = self.read_state(&name).await?;
            let pid = state.as_ref().and_then(|state| json::get_num(state, &["pid"])).filter(|pid| num::is_integer(*pid)).map(|pid| pid as i64);
            if let Some(pid) = pid
                && process_matches(pid, &self.deps.marker, &[&self.launcher], Some(&*self.x)).await?
            {
                self.deps.logger.warn(&format!("[devices] stopping a stray device hub (pid {pid})"));
                self.end_process(pid).await?;
            }
            self.x.remove(&rt::path::join(&[&self.deps.hub_state_dir, &name])).await?;
        }
        Ok(())
    }

    /// The token a hub published, when it is this record's; fails when the machine cannot be read.
    async fn read_token(&self, record: &HubRecord) -> rt::Result<Option<String>> {
        let state = self.read_state(&format!("server-{}.json", record.port)).await?;
        let state = state.filter(|state| json::get_num(state, &["pid"]) == Some(record.pid as f64));
        Ok(state.and_then(|state| json::get_str(&state, &["token"]).filter(|token| !token.is_empty()).map(String::from)))
    }

    /// What a hub wrote in its state dir, or `None` when there is no such file or it is not JSON.
    async fn read_state(&self, name: &str) -> rt::Result<Option<json::Value>> {
        let text = self.x.read_text(&rt::path::join(&[&self.deps.hub_state_dir, name])).await?;
        Ok(text.and_then(|text| json::parse(&text).ok()))
    }

    /// The way to `port` (opened once per port; a box forwards it).
    async fn endpoint_for(&self, port: i64) -> rt::Result<String> {
        let known = self.endpoint.borrow().as_ref().filter(|(reached, _)| *reached == port).map(|(_, endpoint)| endpoint.origin.clone());
        if let Some(origin) = known {
            return Ok(origin);
        }
        self.close_endpoint().await;
        let opened = match &self.deps.endpoint {
            Some(endpoint) => endpoint(port).await?,
            None => HubEndpoint { origin: format!("http://127.0.0.1:{port}"), close: Rc::new(|| Box::pin(async { Ok(()) })) },
        };
        let origin = opened.origin.clone();
        self.endpoint.replace(Some((port, opened)));
        Ok(origin)
    }

    async fn close_endpoint(&self) {
        let endpoint = self.endpoint.take();
        if let Some((_, endpoint)) = endpoint {
            let _ = (endpoint.close)().await;
        }
    }

    async fn healthy(&self, port: i64) -> bool {
        let Ok(origin) = self.endpoint_for(port).await else { return false };
        let init = RequestInit { signal: Some(AbortSignal::timeout(2_000)), ..Default::default() };
        let Ok(response) = rt::fetch(format!("{origin}/healthz"), init).await else { return false };
        let _ = response.bytes().await;
        response.ok()
    }
}

#[cfg(test)]
#[path = "hub_test.rs"]
mod hub_test;
