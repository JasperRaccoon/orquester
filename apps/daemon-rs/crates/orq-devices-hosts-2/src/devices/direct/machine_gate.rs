//! Port of apps/daemon/src/devices/direct/machine-gate.ts: the daemon's side of an owner's machine's stream gate (tailnet machines
//! spec §4.5; the gate itself is `gate.mjs`, an asset Node runs there). One per own-machine device host (`hosts/box_host.rs` makes
//! it; the iOS and Android box hosts call it after their hub is up). Over the machine's box link it:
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
use super::serve::MachineTailscaleCli;
use indexmap::IndexMap;
use orq_api_5::api_pkg::MachineProblem;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHostForward};
use orq_devices_1::devices::host::DeviceDirectStream;
use rt::abort::AbortController;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::Value;
use rt::time::Timer;
use rt::{Env, Promise, crypto};
use serde::{Deserialize, Serialize};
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

// What `gate.mjs` exports that the daemon runs too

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
    todo!()
}

/// The bearer of the gate's control routes.
pub fn control_token(secret: &[u8]) -> String {
    todo!()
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
    todo!()
}

/// Where the gate's events go (the hub proxy, through `wiring.rs`).
pub trait DirectStreamActivity {
    fn viewers(&self, host_id: &str, device: &str, count: i64);
    fn input(&self, host_id: &str, device: &str);
}

/// [`DirectStreamGateDeps::timing`]; absent ones keep their default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirectStreamGateTiming {
    pub start_ms: Option<i64>,
    pub poll_ms: Option<i64>,
    pub retry_ms: Option<i64>,
    pub serve_check_ms: Option<i64>,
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
    pub activity: Option<Rc<dyn DirectStreamActivity>>,
    pub logger: Rc<dyn Logger>,
    /// Tests: shorter waits.
    pub timing: DirectStreamGateTiming,
}

/// Where the gate runs on the machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatePlace {
    pub node_path: String,
    /// The machine's device root (`~/.orquester/devices`): the gate lives in `<root>/gate/`.
    pub root: String,
    /// The hub's `EXPO_DEVICE_HUB_STATE_DIR`.
    pub hub_state_dir: String,
    /// The probed PATH env.
    pub env: Env,
}

#[derive(Clone)]
struct Running {
    forward: Rc<dyn BoxHostForward>,
    /// The gate's port on the machine.
    port: u16,
}

/// Where the gate is served on the machine's tailnet name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TailnetPlace {
    url: String,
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
    tailnet: RefCell<Option<TailnetPlace>>,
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
            tailnet: RefCell::default(),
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
        todo!()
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
        todo!()
    }

    /// The machine stops being used (idle, teardown): stop the gate and remove Orquester's serve route there.
    pub async fn stop(&self) {
        todo!()
    }

    /// Stop watching (the daemon stops, the host goes): the gate keeps running there for the next start.
    pub async fn dispose(&self) {
        todo!()
    }
}
