//! Port of apps/daemon/src/boxes/service/byo.ts
//!
//! Bring-your-own machines (Devices phase 3 §2.1): pairing, settings, removal, and lending a machine to a project or a chat. The provider side is
//! `providers::byo`; the pairing script is `bootstrap::byo_pairing_script`; connection state and release live in the lifecycle
//! (`BoxLifecycle::connection_changed`, `BoxLifecycle::release`).
//!
//! - **Pairing.** "Add your machine" writes a `pairing` record (`purpose: "machine"`) and a one-time code valid [`PAIRING_TTL_MS`]; only the code's
//!   SHA-256 is kept. The owner runs `curl -fsSL <daemon URL>/api/boxes/pair/<code> | sh` (Windows: `irm <url> | iex` in an elevated PowerShell,
//!   `byo_windows_pairing_command`): the first fetch spends the code, mints the machine's single-use bootstrap token (the hub's usual path: exchanged
//!   for the box credential on the first connect) and answers the script with it. A wrong, spent or expired code answers 404 like any other, and failures
//!   are throttled per client ([`PairingThrottle`]). The code never reaches a log line.
//! - **Lending.** A project or a chat takes an idle, connected machine: its record takes their purpose (`project` with setup from `connect` on;
//!   `temporary` with the chat's time limit), and "destroying" it gives it back. A chat reaches the owner's machine only after the owner approved a "Use
//!   your machine" card (`mcp::tools::boxes`).
//! - **Removal.** A connected machine is told to uninstall its service and exit (`agent.shutdown` with `uninstall`); then its credential is revoked and
//!   the record deleted. A machine in use must be released first.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BYO_PAIRING_TTL_MINUTES, BoxConnectionMode, BoxSummary, ByoMachineKind, ByoPairingResponse, RemoveByoMachineResponse};
use orq_boxes_1::boxes::contracts::BoxHub;
use orq_boxes_service_1::boxes::service::lifecycle::{BoxClock, BoxLifecycle, StoredBoxProject};
use orq_boxes_service_1::boxes::service::settings::BoxSettings;
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::box_exec::BoxSetupLog;
use orq_root_4::boxes::service::store::BoxStore;
use rt::console::Logger;
use rt::{LocalBoxFuture, Regex, Result, re};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const PAIRING_TTL_MS: i64 = BYO_PAIRING_TTL_MINUTES * 60_000;
/// The bootstrap token the spent code mints: the script has this long to download and connect.
const PAIRING_BOOTSTRAP_TTL_MS: i64 = 30 * 60_000;
/// 18 random bytes, base64url.
fn pairing_code_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9_-]{24}$")
}
const MAX_NAME_CHARS: usize = 60;
/// How long a removed machine gets to acknowledge the uninstall before its link is cut.
const UNINSTALL_ACK_MS: i64 = 15_000;
/// How long a removed Linux machine gets to remove what pairing added (`byo_unpair_cleanup_script`).
const UNPAIR_CLEANUP_MS: i64 = 20_000;

const PAIRING_WAITING_REASON: &str = "Waiting for the pairing command to run on the machine.";

/// "Pair over SSH" (`machines/pairing`): what the daemon runs on the machine itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByoSshPairingRequest {
    pub kind: ByoMachineKind,
    pub name: String,
    /// The URL the machine dials: the daemon's tailnet HTTPS address for a tailnet peer, else the configured route's.
    pub daemon_url: String,
    pub connect_route: BoxConnectionMode,
}

/// The `pairing` record and the unattended pairing script, which carries the machine's bootstrap token (deliver it over stdin only). `Debug` leaves the
/// script out.
#[derive(Clone, PartialEq, Eq)]
pub struct ByoSshPairing {
    pub box_id: String,
    pub script: String,
}
impl std::fmt::Debug for ByoSshPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ByoSshPairing").field("box_id", &self.box_id).finish_non_exhaustive()
    }
}

/// The pair route's answer: the script, or a refusal that says nothing about which codes exist.
#[derive(Clone, PartialEq, Eq)]
pub enum PairingScriptOutcome {
    /// `ok: true`. The script carries the machine's bootstrap token.
    Script { script: String, content_type: String },
    /// `ok: false`.
    Refused(PairingRefusal),
}
/// Why the pair route answers no script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRefusal {
    /// 404, 429 or 503.
    pub status: u16,
    pub code: String,
    pub message: String,
    pub retry_after_seconds: Option<i64>,
}

#[derive(Clone, Copy, Debug)]
struct ThrottleWindow {
    count: i64,
    since: i64,
}

/// Failed pairing fetches per client (an IPv4 address as is, an IPv6 address by its /64): [`Self::MAX_FAILURES`] within [`Self::WINDOW_MS`], then refused
/// until the window ends. Codes carry 144 random bits, so this only keeps a guesser from making noise. At most [`Self::MAX_CLIENTS`] clients are
/// remembered: the map is ordered by window start, so expired windows leave from its front and, when full, the oldest window goes (every check O(1)
/// amortized).
pub struct PairingThrottle {
    now: Rc<dyn Fn() -> i64>,
    /// Ordered by `since`; the front leaves first (a queue of keys beside it, or an ordered map, is the next stage's choice).
    failures: RefCell<IndexMap<String, ThrottleWindow>>,
}
impl PairingThrottle {
    pub const MAX_FAILURES: i64 = 10;
    pub const WINDOW_MS: i64 = 15 * 60_000;
    pub const MAX_CLIENTS: usize = 4096;
    /// `now`: epoch ms.
    pub fn new(now: Rc<dyn Fn() -> i64>) -> Self {
        Self { now, failures: RefCell::default() }
    }
    /// How long `client` must wait; 0 when it may try.
    pub fn retry_after_ms(&self, client: &str) -> i64 {
        todo!()
    }
    /// `client` sent a code that is not valid.
    pub fn record_failure(&self, client: &str) {
        todo!()
    }
}

/// What [`ByoMachines`] uses.
#[derive(Clone)]
pub struct ByoMachinesDeps {
    pub store: Rc<BoxStore>,
    pub hub: Rc<dyn BoxHub>,
    /// Only `route` is used.
    pub settings: Rc<BoxSettings>,
    /// Only `provision_leased` is used.
    pub lifecycle: Rc<BoxLifecycle>,
    pub setup_log: Rc<BoxSetupLog>,
    pub clock: Rc<dyn BoxClock>,
    pub logger: Rc<dyn Logger>,
    pub enabled: Rc<dyn Fn() -> bool>,
    pub summarize: Rc<dyn Fn(&StoredBox) -> Option<BoxSummary>>,
}

/// A chat's lease of a machine ([`ByoMachines::lease_temporary`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TemporaryLease {
    pub thread_id: Option<String>,
    pub purpose_note: String,
    pub lifetime_minutes: Option<i64>,
}

/// [`ByoMachines::set_before_remove`]'s hook, called with the box id.
pub type BeforeRemoveMachine = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>;

/// What "Pair over SSH" (`machines/pairing`) needs of [`ByoMachines`] (TS `Pick<ByoMachines, "addForSsh" | "remove">`).
#[async_trait(?Send)]
pub trait ByoSshMachines {
    /// See [`ByoMachines::add_for_ssh`].
    async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing>;
    /// See [`ByoMachines::remove`].
    async fn remove(&self, box_id: &str) -> Result<RemoveByoMachineResponse>;
}

/// The owner's own machines. Request bodies come as the JSON sent (`Value::Null`: none).
pub struct ByoMachines {
    deps: ByoMachinesDeps,
    throttle: PairingThrottle,
    before_remove: RefCell<Option<BeforeRemoveMachine>>,
}
impl ByoMachines {
    pub fn new(deps: ByoMachinesDeps) -> Rc<Self> {
        let clock = deps.clock.clone();
        Rc::new(Self { deps, throttle: PairingThrottle::new(Rc::new(move || clock.now())), before_remove: RefCell::default() })
    }
    /// Run before a connected machine is told to uninstall (agent SSH: the keys Orquester added to it go while it can still be reached). A failure is
    /// logged; the removal goes on.
    pub fn set_before_remove(&self, hook: BeforeRemoveMachine) {
        self.before_remove.replace(Some(hook));
    }
    /// "Add your machine" (`AddByoMachineRequest`): the `pairing` record and its one-time command.
    pub async fn add(&self, body: &Value) -> Result<ByoPairingResponse> {
        todo!()
    }
    /// "Pair over SSH" (tailnet machines spec §4.2): the `pairing` record and its unattended script with a fresh bootstrap token, as if its one-time code
    /// had just been spent; no code exists. The caller runs the script on the machine over SSH (stdin only) and calls [`Self::remove`] when that failed.
    pub async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing> {
        todo!()
    }
    /// A new command for a machine still `pairing`; the previous code stops working.
    pub async fn new_pairing(&self, box_id: &str) -> Result<ByoPairingResponse> {
        todo!()
    }
    /// Rename, or switch "Use for device simulators" (`UpdateByoMachineRequest`).
    pub async fn update(&self, box_id: &str, body: &Value) -> Result<BoxSummary> {
        todo!()
    }
    /// "Remove machine": a connected machine uninstalls its service and exits first; then its credential is revoked and its record deleted. `uninstalled`
    /// is false when it was not connected (its owner removes the service by hand: `orq-agent uninstall-service`). A Windows machine's uninstall also
    /// removes its desktop-session helper's task and, once orq-agent exited, its data dir (`apps/box-agent` `Agent.uninstall`). A connected Linux machine
    /// first removes what pairing added (its OOM drop-ins, `byo_unpair_cleanup_script`); `leftovers` lists the files it could not remove (no passwordless
    /// sudo), absent when none.
    pub async fn remove(&self, box_id: &str) -> Result<RemoveByoMachineResponse> {
        todo!()
    }
    /// The pair route: spend the code and answer the machine's script with a fresh bootstrap token. `client` keys the throttle (the request's address).
    pub async fn pairing_script(&self, code: &str, client: &str) -> PairingScriptOutcome {
        todo!()
    }
    /// Lend an idle, connected machine to a chat until its time limit (an approved `create_box`).
    pub async fn lease_temporary(&self, box_id: &str, lease: TemporaryLease) -> Result<Rc<StoredBox>> {
        todo!()
    }
    /// Place a new project on an idle, connected machine and start its setup (from `connect` on).
    pub async fn lease_project(&self, box_id: &str, project: StoredBoxProject) -> Result<Rc<StoredBox>> {
        todo!()
    }
}
#[async_trait(?Send)]
impl ByoSshMachines for ByoMachines {
    async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing> {
        ByoMachines::add_for_ssh(self, request).await
    }
    async fn remove(&self, box_id: &str) -> Result<RemoveByoMachineResponse> {
        ByoMachines::remove(self, box_id).await
    }
}
