//! Port of apps/daemon/src/devices/direct/machine-gate.ts: the daemon's side of an owner's machine's stream gate (the gate itself
//! is `gate.mjs`, an asset Node runs there). One per own-machine device host (`hosts/box_host.rs` makes it; the iOS and Android
//! box hosts call it after their hub is up). Over the machine's box link it:
//!
//! 1. uploads `gate.mjs` and `hub-paths.mjs` into `<devices root>/gate/` and writes the gate's 0600 `config.json` (host id, machine
//!    id, the per-host secret, the hub's state dir, the port it had before): the secret is made here once and read back after a daemon
//!    restart, like the hub's token — never in an argument, an environment variable, a summary or a log;
//! 2. reuses the running gate (its `state.json`, then its `status` through a forward with the control bearer: same host, same
//!    version) or starts it as the detached `orq-agent` process [`GATE_PROC_ID`];
//! 3. long-polls the gate's `events` and hands them on ([`DirectStreamActivity`]: streams open per device → the hub proxy's viewer
//!    counts, input → control handoff), keeping the LAN addresses and telling the gate the machine's current id;
//! 4. keeps `tailscale serve` on the machine pointing its HTTPS name at the gate (`serve.rs`): on every ensure, then every
//!    [`SERVE_CHECK_MS`]; a check that finds the gate gone starts it again.
//!
//! Failures never fail the host: the direct routes are simply not offered, and a serve problem (operator rights, HTTPS certificates,
//! no free port) is reported with its fix.
use super::serve::{
    GateServeDecision, GateServeInput, GateServeProblemInput, GateServeRecord, MachineTailscaleCli, OwnGateServePortsInput, TAILSCALE_LOCATE_SCRIPT,
    decide_gate_serve, gate_serve_problem, machine_tailscale, own_gate_serve_ports, parse_gate_serve_record, parse_tailscale_locate,
    serialize_gate_serve_record,
};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxDetachSpec, BoxFsMkdirParams, BoxFsRmParams, BoxNoParams, BoxProcReleaseParams, BoxProcSignalParams, MachineProblem, box_methods};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxHostForward, BoxProcessExt, BoxReadFileOptions, BoxRequestOptions, BoxWriteFileOptions,
};
use orq_boxes_client_1::boxes::client::mux::BOX_DISCONNECTED;
use orq_boxes_service_1::boxes::tailscale::local::{
    ChangeRefusalReason, LocalTailscale, LocalTailscaleReadOptions, ProxyTarget, parse_proxy_target, tailnet_url,
};
use orq_devices_1::devices::android::procs::delay;
use orq_devices_1::devices::host::{DeviceDirectStream, DeviceTicketInput};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{ExecRemoteOptions, exec_remote};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fetch::{RequestInit, fetch};
use rt::json::{self, Map, Value};
use rt::path::posix;
use rt::time::{Timer, now_ms, set_interval, sleep};
use rt::uri::encode_uri_component;
use rt::{Env, Error, Promise, base64, crypto, num, str16};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// The gate's detached `orq-agent` process id.
pub const GATE_PROC_ID: &str = "orq-devices-gate";

/// The gate's detached process id on its machine: one gate per device host, and an Apple Silicon Mac has two (iOS `box:<id>` and
/// Android `box:<id>:android`), so the Android one gets its own.
pub fn gate_proc_id(host_id: &str) -> String {
    if host_id.ends_with(":android") { format!("{GATE_PROC_ID}-android") } else { GATE_PROC_ID.to_owned() }
}

const GATE_BUFFER_BYTES: i64 = 64 * 1024;
/// The gate's files, each with its text.
static GATE_SOURCES: LazyLock<[(&str, String); 2]> = LazyLock::new(|| {
    ["gate.mjs", "hub-paths.mjs"].map(|name| (name, rt::assets::read_to_string(&format!("devices/direct/{name}")).expect("a shipped asset")))
});
/// The gate code's version: a running gate of another version is replaced.
pub static GATE_VERSION: LazyLock<String> = LazyLock::new(|| {
    let [(_, gate), (_, paths)] = &*GATE_SOURCES;
    crypto::sha256_hex(format!("{gate}\0{paths}"))[..16].to_owned()
});

/// How often the serve route is checked (and a gone gate started again) while the host runs.
pub const SERVE_CHECK_MS: i64 = 120_000;
const STATUS_TIMEOUT_MS: i64 = 5_000;
/// The gate answers a long poll within 25 s.
const EVENTS_TIMEOUT_MS: i64 = 40_000;
const START_MS: i64 = 20_000;
const POLL_MS: i64 = 250;
const RETRY_MS: i64 = 2_000;
/// How long the gate's process may take to end after each signal.
const STOP_MS: i64 = 5_000;

// What `gate.mjs` exports that the daemon runs too

const TICKET_VERSION: &str = "t1";

/// The base64url HMAC-SHA256 of `text`.
fn mac(secret: &[u8], text: &str) -> String {
    crypto::hmac_sha256(secret).update(text).digest_base64url()
}

/// What a stream ticket is signed over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamTicketClaims {
    pub host_id: String,
    /// The hub's device parameter (simulator UDID, emulator serial).
    pub device: String,
    /// Epoch ms.
    pub expires_at: i64,
    /// The page origin the ticket was issued to; `None`: issued without one (the desktop app).
    pub origin: Option<String>,
}

/// A ticket `gate.mjs` opens with the same secret.
pub fn sign_stream_ticket(secret: &[u8], claims: &StreamTicketClaims) -> String {
    let mut body = json!({ "h": claims.host_id, "d": claims.device, "e": claims.expires_at, "n": base64::encode_url(crypto::random_bytes(9)) });
    if let Some(origin) = claims.origin.as_deref().filter(|origin| !origin.is_empty()) {
        body["o"] = origin.into();
    }
    let signed = format!("{TICKET_VERSION}.{}", base64::encode_url(json::stringify(&body)));
    let mac = mac(secret, &signed);
    format!("{signed}.{mac}")
}

/// The bearer of the gate's control routes.
pub fn control_token(secret: &[u8]) -> String {
    mac(secret, "orq-gate-control")
}

/// What `GET /.orq/gate/events` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateEvents {
    pub boot: String,
    #[serde(with = "rt::serde_ext::int")]
    pub seq: i64,
    pub host_id: String,
    pub machine_id: Option<String>,
    /// Open streams per device.
    pub viewers: IndexMap<String, i64>,
    /// Devices that saw input since the caller's `after` (same boot only).
    pub inputs: Vec<String>,
    /// The machine's LAN IPv4 addresses.
    pub lan: Vec<String>,
}

/// A gate events answer, or `None` when it is not one.
pub fn parse_gate_events(value: &Value) -> Option<GateEvents> {
    let boot = value.get("boot")?.as_str()?.to_owned();
    let seq = value.get("seq").and_then(json::num).filter(|seq| num::is_integer(*seq))? as i64;
    let count_of = |count: &Value| json::num(count).filter(|count| num::is_integer(*count) && *count > 0.0).map(|count| count as i64);
    let viewers = match value.get("viewers")? {
        Value::Object(counts) => counts.iter().filter_map(|(device, count)| Some((device.clone(), count_of(count)?))).collect(),
        Value::Array(counts) => counts.iter().enumerate().filter_map(|(index, count)| Some((index.to_string(), count_of(count)?))).collect(),
        _ => return None,
    };
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let strings = |key: &str| value.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned);
    Some(GateEvents {
        boot,
        seq,
        host_id: text("hostId").unwrap_or_default(),
        machine_id: text("machineId"),
        viewers,
        inputs: strings("inputs").collect(),
        lan: strings("lan").filter(|ip| rt::re!(r"^\d{1,3}(\.\d{1,3}){3}$").test(ip)).collect(),
    })
}

/// Where the gate's events go (the hub proxy, through `wiring.rs`).
pub trait DirectStreamActivity {
    fn viewers(&self, host_id: &str, device: &str, count: i64);
    fn input(&self, host_id: &str, device: &str);
}

/// What [`DirectStreamGate::new`] needs.
#[derive(Clone)]
pub struct DirectStreamGateDeps {
    pub host_id: String,
    /// "jasper": for problem messages.
    pub machine_name: Rc<dyn Fn() -> String>,
    /// The machine's registry id now (`ts:` once matched); the gate's identity answers it.
    pub machine_id: Rc<dyn Fn() -> Option<String>>,
    pub connection: Rc<dyn Fn() -> Option<Rc<dyn BoxConnection>>>,
    /// The device root on the machine, from its home (`~/.orquester/devices`): the gate lives in `<root>/gate/`.
    pub root: Rc<dyn Fn(&str) -> String>,
    pub activity: Option<Rc<dyn DirectStreamActivity>>,
    pub logger: Rc<dyn Logger>,
    /// Tests: a shorter wait between two looks at the gate's process (`None`: [`POLL_MS`]).
    pub poll_ms: Option<i64>,
}

/// What the gate runs with on the machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatePlace {
    pub node_path: String,
    /// The hub's `EXPO_DEVICE_HUB_STATE_DIR`.
    pub hub_state_dir: String,
    /// The probed PATH env.
    pub env: Env,
}

/// The gate's files on the machine.
struct GateFiles {
    dir: String,
    config: String,
    state: String,
    serve: String,
}
impl GateFiles {
    fn of(root: &str) -> Self {
        let dir = posix::join(&[root, "gate"]);
        let file = |name: &str| posix::join(&[&dir, name]);
        Self { config: file("config.json"), state: file("state.json"), serve: file("serve.json"), dir }
    }
}

const PRIVATE_FILE: BoxWriteFileOptions = BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) };

/// A small file, or `None` when it cannot be read; fails when the machine could not be reached.
async fn read_text(link: &dyn BoxConnection, path: &str) -> rt::Result<Option<String>> {
    let options = BoxReadFileOptions { length: Some(512 * 1024), ..Default::default() };
    let read = async { link.read_file(path, options).await?.collect_text().await };
    match read.await {
        Ok(text) => Ok(Some(text)),
        // The link may be back already: its loss is no answer about the file.
        Err(error) if error.code() == Some(BOX_DISCONNECTED) || !link.connected() => Err(error),
        Err(_) => Ok(None),
    }
}

fn parse_object(text: Option<&str>) -> Option<Map<String, Value>> {
    match json::parse(text?).ok()? {
        Value::Object(value) => Some(value),
        _ => None,
    }
}

fn text_is(body: &Map<String, Value>, key: &str, value: &str) -> bool {
    body.get(key).and_then(Value::as_str) == Some(value)
}

fn port_of(state: &Map<String, Value>) -> Option<u16> {
    let port = state.get("port").and_then(json::num).filter(|port| num::is_integer(*port))?;
    u16::try_from(port as i64).ok()
}

/// The options of [`DirectStreamGate::request`].
struct GateRequest<'a> {
    method: &'a str,
    query: &'a str,
    timeout_ms: i64,
    signal: Option<&'a AbortSignal>,
}
impl Default for GateRequest<'_> {
    fn default() -> Self {
        Self { method: "GET", query: "", timeout_ms: STATUS_TIMEOUT_MS, signal: None }
    }
}

#[derive(Clone)]
struct Running {
    forward: Rc<dyn BoxHostForward>,
    /// The gate's port on the machine.
    port: u16,
}

/// One device host's stream gate.
pub struct DirectStreamGate {
    this: Weak<Self>,
    deps: DirectStreamGateDeps,
    /// `change`.
    events: Emitter<()>,
    secret: RefCell<Option<Rc<[u8]>>>,
    running: RefCell<Option<Running>>,
    place: RefCell<Option<GatePlace>>,
    ensuring: RefCell<Option<Promise<()>>>,
    poll: RefCell<Option<AbortController>>,
    serve_timer: RefCell<Option<Timer>>,
    located: RefCell<Option<MachineTailscaleCli>>,
    tailnet_url: RefCell<Option<String>>,
    serve_problem: RefCell<Option<MachineProblem>>,
    lan: RefCell<Vec<String>>,
    boot: RefCell<Option<String>>,
    seq: Cell<i64>,
    viewers: RefCell<IndexMap<String, i64>>,
    closed: Cell<bool>,
}
impl DirectStreamGate {
    /// A gate that is not started yet.
    pub fn new(deps: DirectStreamGateDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            events: Emitter::default(),
            secret: RefCell::default(),
            running: RefCell::default(),
            place: RefCell::default(),
            ensuring: RefCell::default(),
            poll: RefCell::default(),
            serve_timer: RefCell::default(),
            located: RefCell::default(),
            tailnet_url: RefCell::default(),
            serve_problem: RefCell::default(),
            lan: RefCell::default(),
            boot: RefCell::default(),
            seq: Cell::new(0),
            viewers: RefCell::default(),
            closed: Cell::new(false),
        })
    }

    /// The direct routes while the gate runs; `None` otherwise.
    pub fn stream(&self) -> Option<DeviceDirectStream> {
        let secret = self.secret.borrow().clone()?;
        let port = self.running.borrow().as_ref()?.port;
        let host_id = self.deps.host_id.clone();
        Some(DeviceDirectStream {
            tailnet_url: self.tailnet_url.borrow().clone(),
            lan_urls: self.lan.borrow().iter().map(|ip| format!("http://{ip}:{port}")).collect(),
            issue_ticket: Rc::new(move |DeviceTicketInput { device, expires_at, origin }| {
                sign_stream_ticket(&secret, &StreamTicketClaims { host_id: host_id.clone(), device, expires_at, origin })
            }),
        })
    }

    /// The serve route's problem with its fix (the host lists it with its own).
    pub fn problems(&self) -> Vec<MachineProblem> {
        self.serve_problem.borrow().iter().cloned().collect()
    }

    /// The routes or the problem changed. `off()` on the answer unsubscribes.
    pub fn on_change(&self, listener: impl Fn() + 'static) -> Subscription {
        self.events.on(move |()| listener())
    }

    /// Start or reuse the gate and check its serve route (joins one in progress). It runs whether or not the answer is awaited, and
    /// never fails.
    pub fn ensure(&self, place: GatePlace) -> Promise<()> {
        self.closed.set(false);
        *self.place.borrow_mut() = Some(place.clone());
        if let Some(ensuring) = &*self.ensuring.borrow() {
            return ensuring.clone();
        }
        let Some(this) = self.this.upgrade() else { return Promise::resolved(()) };
        let ensuring = rt::spawn(async move {
            if let Err(error) = this.run_ensure(&place).await {
                this.warn("the direct stream gate on", "did not start", &error);
            }
            *this.ensuring.borrow_mut() = None;
        });
        if !ensuring.is_settled() {
            *self.ensuring.borrow_mut() = Some(ensuring.clone());
        }
        ensuring
    }

    /// The machine stops being used (idle, teardown): stop the gate and remove Orquester's serve route there, an earlier daemon run's too.
    pub async fn stop(&self) {
        let ensuring = self.ensuring.borrow().clone();
        if let Some(ensuring) = ensuring {
            ensuring.await;
        }
        self.closed.set(true);
        self.stop_timers();
        let link = (self.deps.connection)().filter(|link| link.connected());
        let running = self.running.borrow().clone();
        if let Some(link) = link {
            if let Err(error) = self.unserve(&link).await {
                self.warn("removing the serve route on", "failed", &error);
            }
            // Best effort: the gate may be gone already.
            if let Some(running) = running {
                let _ = self.request(&running, "stop", GateRequest { method: "POST", ..Default::default() }).await;
            }
            self.stop_process(&*link).await;
        }
        self.forget().await;
        *self.tailnet_url.borrow_mut() = None;
        *self.serve_problem.borrow_mut() = None;
        self.emit_change();
    }

    /// Stop watching (the daemon stops, the host goes): the gate keeps running there for the next start.
    pub async fn dispose(&self) {
        self.closed.set(true);
        self.stop_timers();
        self.forget().await;
        self.events.remove_all();
    }
    fn warn(&self, what: &str, outcome: &str, error: &Error) {
        self.deps.logger.warn(&format!("[devices] {what} {} {outcome} {}", self.deps.host_id, error.message()));
    }

    async fn run_ensure(self: &Rc<Self>, place: &GatePlace) -> rt::Result<()> {
        let Some(link) = (self.deps.connection)().filter(|link| link.connected()) else { return Ok(()) };
        let files = self.files(&*link);
        let running = self.running.borrow().clone();
        let alive = match running {
            Some(running) => self.alive(&running).await,
            None => false,
        };
        if !alive {
            self.forget().await;
            self.start(&*link, place, &files).await?;
        }
        if self.closed.get() {
            // Disposed meanwhile, when there was no forward to close yet.
            self.forget().await;
            return Ok(());
        }
        self.watch_events();
        if self.serve_timer.borrow().is_none() {
            let this = self.this.clone();
            let timer = set_interval(SERVE_CHECK_MS, move || {
                if let Some(this) = this.upgrade() {
                    rt::spawn(async move { this.tick().await }).detach();
                }
            });
            *self.serve_timer.borrow_mut() = Some(timer.unref());
        }
        if let Err(error) = self.check_serve(&link, place, &files).await {
            self.warn("checking tailscale serve on", "failed", &error);
        }
        self.emit_change();
        Ok(())
    }

    /// End the gate's process on the machine and forget it: while one with its id runs, no other starts.
    async fn stop_process(&self, link: &dyn BoxConnection) {
        let proc_id = gate_proc_id(&self.deps.host_id);
        let runs = async || {
            let procs = link.request(box_methods::ProcList, BoxNoParams::default(), BoxRequestOptions::default()).await;
            procs.unwrap_or_default().iter().any(|proc| proc.proc_id == proc_id && proc.running)
        };
        for signal in ["SIGTERM", "SIGKILL"] {
            if !runs().await {
                break;
            }
            let params = BoxProcSignalParams { proc_id: proc_id.clone(), signal: signal.to_owned() };
            let _ = link.request(box_methods::ProcSignal, params, BoxRequestOptions::default()).await;
            let deadline = now_ms() + STOP_MS;
            while now_ms() < deadline && runs().await {
                sleep(self.deps.poll_ms.unwrap_or(POLL_MS)).await;
            }
        }
        let _ = link.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id }, BoxRequestOptions::default()).await;
    }

    /// Reuse the gate the state file names (same host and version), else start one.
    async fn start(&self, link: &dyn BoxConnection, place: &GatePlace, files: &GateFiles) -> rt::Result<()> {
        let mkdir = BoxFsMkdirParams { path: files.dir.clone(), recursive: Some(true), mode: Some(0o700) };
        link.request(box_methods::FsMkdir, mkdir, BoxRequestOptions::default()).await?;
        for (name, source) in &*GATE_SOURCES {
            let path = posix::join(&[&files.dir, name]);
            if read_text(link, &path).await?.as_ref() != Some(source) {
                link.write_file(&path, source.as_str().into(), PRIVATE_FILE).await?;
            }
        }
        let config = parse_object(read_text(link, &files.config).await?.as_deref());
        let stored = config.filter(|config| text_is(config, "hostId", &self.deps.host_id));
        let stored = stored.and_then(|config| Some(base64::decode(config.get("secret")?.as_str()?))).filter(|secret| secret.len() >= 32);
        let secret: Rc<[u8]> = stored.unwrap_or_else(|| crypto::random_bytes(32)).into();
        *self.secret.borrow_mut() = Some(secret.clone());

        let state_port = parse_object(read_text(link, &files.state).await?.as_deref()).as_ref().and_then(port_of);
        if let Some(port) = state_port
            && let Some(found) = self.connect(link, port).await
        {
            let status = self.request(&found, "status", GateRequest::default()).await.ok();
            if status.as_ref().is_some_and(|status| self.is_ours(status)) {
                *self.running.borrow_mut() = Some(found);
                return Ok(());
            }
            // Another version: it is asked to stop; one that does not answer is stopped by its process below.
            if status.is_some() {
                let _ = self.request(&found, "stop", GateRequest { method: "POST", ..Default::default() }).await;
            }
            let _ = found.forward.close().await;
        }

        let config = json!({
            "hostId": self.deps.host_id,
            "machineId": (self.deps.machine_id)(),
            "secret": base64::encode_url(&secret),
            "hubStateDir": place.hub_state_dir,
            "statePath": files.state,
            // The port it had: the serve route keeps pointing at it.
            "port": state_port.unwrap_or(0),
            "version": *GATE_VERSION,
        });
        link.write_file(&files.config, format!("{}\n", json::stringify(&config)).into(), PRIVATE_FILE).await?;
        let rm = BoxFsRmParams { path: files.state.clone(), force: Some(true), ..Default::default() };
        let _ = link.request(box_methods::FsRm, rm, BoxRequestOptions::default()).await;
        self.stop_process(link).await;
        let proc = link.exec(BoxExecOptions {
            command: place.node_path.clone(),
            args: vec![posix::join(&[&files.dir, "gate.mjs"]), files.config.clone()],
            cwd: Some(files.dir.clone()),
            env: Some(place.env.clone()),
            detach: Some(BoxDetachSpec { proc_id: gate_proc_id(&self.deps.host_id), buffer_bytes: Some(GATE_BUFFER_BYTES) }),
            ..Default::default()
        })?;
        let exited: Rc<RefCell<Option<String>>> = Rc::default();
        let stderr: Rc<RefCell<String>> = Rc::default();
        proc.stdout().resume();
        let tail = stderr.clone();
        proc.stderr().on_text(move |text| {
            let text = format!("{}{text}", tail.borrow());
            *tail.borrow_mut() = str16::slice_from(&text, -2000).into_owned();
        });
        let ended = exited.clone();
        proc.once_exit(move |code, signal| {
            let how = code.map(|code| code.to_string()).or_else(|| signal.map(str::to_owned));
            *ended.borrow_mut() = Some(format!("exit {}", how.unwrap_or_else(|| "?".to_owned())));
        });
        let failed = exited.clone();
        proc.once_error(move |error| *failed.borrow_mut() = Some(error.message().to_owned()));
        let deadline = now_ms() + START_MS;
        loop {
            if let Some(exited) = &*exited.borrow() {
                let stderr = stderr.borrow();
                let last = str16::trim(&stderr).rsplit('\n').next().unwrap_or_default();
                return Err(Error::new(format!("the gate exited at start ({exited}): {last}")));
            }
            // The gate starts on without the link, which may come back before the deadline.
            let started = parse_object(read_text(link, &files.state).await.ok().flatten().as_deref()).filter(|state| text_is(state, "version", &GATE_VERSION));
            if let Some(port) = started.as_ref().and_then(port_of)
                && let Some(found) = self.connect(link, port).await
            {
                let status = self.request(&found, "status", GateRequest::default()).await;
                if status.is_ok_and(|status| text_is(&status, "hostId", &self.deps.host_id)) {
                    *self.running.borrow_mut() = Some(found);
                    return Ok(());
                }
                let _ = found.forward.close().await;
            }
            if now_ms() > deadline {
                return Err(Error::new(format!("the gate did not start within {} s", START_MS / 1000)));
            }
            // The gate signals readiness only through its state file: look again shortly.
            sleep(self.deps.poll_ms.unwrap_or(POLL_MS)).await;
        }
    }

    async fn connect(&self, link: &dyn BoxConnection, port: u16) -> Option<Running> {
        let forward = link.forward_to_host(port, Default::default()).await.ok()?;
        Some(Running { forward, port })
    }

    /// Whether a status answer is this host's gate, of this version.
    fn is_ours(&self, status: &Map<String, Value>) -> bool {
        text_is(status, "hostId", &self.deps.host_id) && text_is(status, "version", &GATE_VERSION)
    }

    async fn alive(&self, running: &Running) -> bool {
        self.request(running, "status", GateRequest::default()).await.is_ok_and(|status| self.is_ours(&status))
    }

    async fn request(&self, running: &Running, name: &str, init: GateRequest<'_>) -> rt::Result<Map<String, Value>> {
        let secret = self.secret.borrow().clone().ok_or_else(|| Error::new("no gate secret"))?;
        let signals: Vec<AbortSignal> = std::iter::once(AbortSignal::timeout(init.timeout_ms)).chain(init.signal.cloned()).collect();
        let options = RequestInit {
            method: Some(init.method.to_owned()),
            headers: [("authorization", format!("Bearer {}", control_token(&secret)))].into(),
            signal: Some(AbortSignal::any(&signals)),
            ..Default::default()
        };
        let url = format!("http://127.0.0.1:{}/.orq/gate/{name}{}", running.forward.host_port(), init.query);
        let response = fetch(url, options).await?;
        if !response.ok() {
            return Err(Error::new(format!("the gate answered {}", response.status())));
        }
        let text = response.text().await?;
        parse_object(Some(&text)).ok_or_else(|| Error::new("the gate's answer is not JSON"))
    }

    /// Long-poll the gate's events while it runs.
    fn watch_events(self: &Rc<Self>) {
        if self.poll.borrow().is_some() || self.running.borrow().is_none() {
            return;
        }
        let abort = AbortController::new();
        let signal = abort.signal();
        *self.poll.borrow_mut() = Some(abort);
        let this = self.clone();
        // An aborted loop's controller was already taken out (and may have a successor); one that ends by itself took its own out.
        rt::spawn(async move { this.poll_loop(&signal).await }).detach();
    }

    async fn poll_loop(&self, signal: &AbortSignal) {
        let mut failures = 0;
        while !signal.aborted() {
            let Some(running) = self.running.borrow().clone() else {
                *self.poll.borrow_mut() = None;
                return;
            };
            let boot = self.boot.borrow().clone().unwrap_or_default();
            let machine_id = (self.deps.machine_id)().unwrap_or_default();
            let query =
                format!("?boot={}&after={}&machineId={}", encode_uri_component(&boot), self.seq.get(), encode_uri_component(&machine_id));
            let init = GateRequest { query: &query, timeout_ms: EVENTS_TIMEOUT_MS, signal: Some(signal), ..Default::default() };
            let answer = self.request(&running, "events", init).await;
            let events = answer.and_then(|answer| {
                parse_gate_events(&Value::Object(answer)).ok_or_else(|| Error::new("the gate's events are not readable"))
            });
            let error = match events {
                Ok(events) => {
                    failures = 0;
                    self.apply(events);
                    continue;
                }
                Err(error) => error,
            };
            if signal.aborted() {
                return;
            }
            failures += 1;
            if failures >= 3 || !(self.deps.connection)().is_some_and(|link| link.connected()) {
                // The gate (or the link) is gone: no direct route until the next ensure starts it again.
                self.deps.logger.info(&format!("[devices] lost the direct stream gate on {}: {}", self.deps.host_id, error.message()));
                self.forget().await;
                self.emit_change();
                return;
            }
            let _ = delay(RETRY_MS, Some(signal)).await;
        }
    }

    fn apply(&self, events: GateEvents) {
        *self.boot.borrow_mut() = Some(events.boot);
        self.seq.set(events.seq);
        self.report_viewers(events.viewers);
        if let Some(activity) = &self.deps.activity {
            for device in &events.inputs {
                activity.input(&self.deps.host_id, device);
            }
        }
        if events.lan != *self.lan.borrow() {
            *self.lan.borrow_mut() = events.lan;
            self.emit_change();
        }
    }

    fn report_viewers(&self, next: IndexMap<String, i64>) {
        let before = self.viewers.replace(next.clone());
        let Some(activity) = &self.deps.activity else { return };
        let count = |viewers: &IndexMap<String, i64>, device: &str| viewers.get(device).copied().unwrap_or(0);
        for device in before.keys().chain(next.keys()).collect::<IndexSet<_>>() {
            let now = count(&next, device);
            if count(&before, device) != now {
                activity.viewers(&self.deps.host_id, device, now);
            }
        }
    }

    /// The periodic check: the gate again when it is gone, its serve route otherwise.
    async fn tick(&self) {
        let place = self.place.borrow().clone();
        let link = (self.deps.connection)().filter(|link| link.connected());
        let (Some(place), Some(link)) = (place, link) else { return };
        if self.closed.get() || self.ensuring.borrow().is_some() {
            return;
        }
        if self.running.borrow().is_none() {
            self.ensure(place).await;
            return;
        }
        if let Err(error) = self.check_serve(&link, &place, &self.files(&*link)).await {
            self.warn("checking tailscale serve on", "failed", &error);
        }
    }

    fn files(&self, link: &dyn BoxConnection) -> GateFiles {
        GateFiles::of(&(self.deps.root)(&link.sys().home))
    }

    fn live_target(&self) -> Option<ProxyTarget> {
        parse_proxy_target(&format!("http://127.0.0.1:{}", self.running.borrow().as_ref()?.port))
    }

    async fn tailscale(&self, link: &Rc<dyn BoxConnection>, env: &Env) -> rt::Result<(MachineTailscaleCli, Rc<dyn LocalTailscale>)> {
        // Located again while missing: Tailscale may have been installed since.
        let known = self.located.borrow().clone().filter(|located| located.cli.is_some());
        let located = match known {
            Some(located) => located,
            None => {
                let args = vec!["-c".to_owned(), TAILSCALE_LOCATE_SCRIPT.to_owned()];
                let spec = BoxExecOptions { command: "/bin/sh".to_owned(), args, env: Some(env.clone()), ..Default::default() };
                let result = exec_remote(&**link, spec, ExecRemoteOptions { timeout_ms: Some(15_000), ..Default::default() }).await?;
                let located = parse_tailscale_locate(&result.stdout);
                *self.located.borrow_mut() = Some(located.clone());
                located
            }
        };
        let cli = machine_tailscale(link.clone(), located.clone(), env.clone());
        Ok((located, cli))
    }

    async fn check_serve(&self, link: &Rc<dyn BoxConnection>, place: &GatePlace, files: &GateFiles) -> rt::Result<()> {
        let Some(live) = self.live_target() else { return Ok(()) };
        let (located, cli) = self.tailscale(link, &place.env).await?;
        let snapshot = cli.snapshot(LocalTailscaleReadOptions { fresh: true }).await;
        let record = parse_gate_serve_record(read_text(&**link, &files.serve).await?.as_deref());
        let record_target_alive = match &record {
            Some(record) if record.target.port != live.port => Some(self.listening(&**link, record.target.port).await),
            _ => None,
        };
        let decision = decide_gate_serve(&GateServeInput { snapshot: &snapshot, live: &live, record: record.as_ref(), record_target_alive });
        let machine = (self.deps.machine_name)();
        let before = (self.tailnet_url.borrow().clone(), self.serve_problem.borrow().clone());
        // `decide_gate_serve` serves only a machine with a name.
        let place_on = |port: u16| tailnet_url(snapshot.dns_name.as_deref().unwrap_or_default(), port);
        let save = async |port: u16| {
            let text = serialize_gate_serve_record(&GateServeRecord { port, target: live.clone() });
            link.write_file(&files.serve, text.into(), PRIVATE_FILE).await
        };
        let (tailnet, problem) = match decision {
            GateServeDecision::Unavailable { problem } => (None, gate_serve_problem(&GateServeProblemInput::Unavailable { problem }, &machine)),
            GateServeDecision::NoPort => (None, gate_serve_problem(&GateServeProblemInput::NoPort, &machine)),
            GateServeDecision::Serving { port, adopt } => {
                if adopt || record.is_none_or(|record| record.port != port) {
                    save(port).await?;
                }
                (Some(place_on(port)), None)
            }
            GateServeDecision::Create { port } => match cli.serve_proxy(port, &live.url).await {
                Ok(_) => {
                    save(port).await?;
                    (Some(place_on(port)), None)
                }
                Err(refusal) => {
                    let problem = match refusal.reason {
                        ChangeRefusalReason::Permission => GateServeProblemInput::Permission {
                            user: located.user.unwrap_or(snapshot.user),
                            mac_app: located.cli.is_some_and(|cli| cli.contains("Tailscale.app")),
                            command: refusal.command,
                        },
                        ChangeRefusalReason::Failed => GateServeProblemInput::Failed { message: refusal.message, command: refusal.command },
                    };
                    (None, gate_serve_problem(&problem, &machine))
                }
            },
        };
        let after = (tailnet, problem);
        *self.tailnet_url.borrow_mut() = after.0.clone();
        *self.serve_problem.borrow_mut() = after.1.clone();
        if after != before {
            self.emit_change();
        }
        Ok(())
    }

    /// Remove Orquester's own serve route(s) on the machine, then its record: the record stays while a route may.
    async fn unserve(&self, link: &Rc<dyn BoxConnection>) -> rt::Result<()> {
        let files = self.files(&**link);
        let record = parse_gate_serve_record(read_text(&**link, &files.serve).await?.as_deref());
        let live = self.live_target();
        if record.is_none() && live.is_none() {
            return Ok(());
        }
        let env = self.place.borrow().as_ref().map(|place| place.env.clone()).unwrap_or_default();
        let (_, cli) = self.tailscale(link, &env).await?;
        let snapshot = cli.snapshot(LocalTailscaleReadOptions { fresh: true }).await;
        if !snapshot.serve_known {
            return Err(Error::new("its Tailscale Serve configuration could not be read"));
        }
        let mut removed = true;
        for port in own_gate_serve_ports(&OwnGateServePortsInput { live: live.as_ref(), record: record.as_ref(), routes: &snapshot.routes }) {
            if let Err(refusal) = cli.unserve(port).await {
                removed = false;
                let host_id = &self.deps.host_id;
                self.deps.logger.warn(&format!("[devices] tailscale serve --https={port} off on {host_id} failed: {}", refusal.message));
            }
        }
        if removed {
            let rm = BoxFsRmParams { path: files.serve, force: Some(true), ..Default::default() };
            let _ = link.request(box_methods::FsRm, rm, BoxRequestOptions::default()).await;
        }
        Ok(())
    }

    async fn listening(&self, link: &dyn BoxConnection, port: u16) -> bool {
        let socket = link.open_tcp(port, None).await;
        socket.map(|socket| socket.destroy()).is_ok()
    }

    fn abort_poll(&self) {
        let poll = self.poll.take();
        if let Some(poll) = poll {
            poll.abort();
        }
    }

    fn stop_timers(&self) {
        self.abort_poll();
        if let Some(timer) = self.serve_timer.take() {
            timer.clear();
        }
    }

    /// Drop the forward and the viewers the gate reported (the hub proxy counts them gone).
    async fn forget(&self) {
        let running = self.running.take();
        self.abort_poll();
        *self.boot.borrow_mut() = None;
        self.seq.set(0);
        self.report_viewers(IndexMap::new());
        if let Some(running) = running {
            let _ = running.forward.close().await;
        }
    }

    fn emit_change(&self) {
        self.events.emit(&());
    }
}

#[cfg(test)]
#[path = "machine_gate_test.rs"]
mod machine_gate_test;
