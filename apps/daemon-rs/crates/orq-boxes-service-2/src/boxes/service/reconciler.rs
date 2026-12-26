//! Port of apps/daemon/src/boxes/service/reconciler.ts
//!
//! The reconciler (spec §9.2–9.5): compares what each connected provider reports with the box records, at start, every 5 minutes, after a provider error,
//! whenever a box drops, at the next box deadline or retry, and 60 s after a drop. It runs while the plugin is on, and while it is off as long as any
//! record is not `destroyed` (deadlines and retries still hold; setup is not resumed).
//!
//! - An instance carrying Orquester's marker with no live record (none, or `destroyed`) is destroyed once this process has seen it for
//!   [`ORPHAN_GRACE_MS`], logged and broadcast. Only this installation's instances count: those whose name carries its installation id
//!   (`orq-<installationId>-<boxId>`), and older ones without an installation id whose box id has a record here. Anything else (another appdir's box on
//!   the same provider account, another tool's `orq-…` name, a record this build cannot parse) is left alone. While the store's orphan sweep is paused (a
//!   corrupt boxes.json was moved aside), instances with no record at all are kept.
//! - A live record whose instance is gone becomes `destroyed` (`provider-gone`); one the provider has reported failed for [`PROVIDER_ERROR_GRACE_MS`]
//!   while `orq-agent` is not connected is destroyed (`provider-error`). A transient error reading never destroys a box.
//! - A `provisioning` record nobody in this process is setting up (a restart interrupted it) is resumed when it is a project box with an instance, else
//!   torn down; `destroying` records resume their destroy; `destroy-failed` records are retried with a backoff ([`DESTROY_RETRY_MS`]).
//! - A `ready` box disconnected for [`UNREACHABLE_AFTER_MS`] while its instance runs becomes `unreachable`; it is `ready` again as soon as it reconnects.
//! - A box past its `deadlineAt` (temporary boxes, macOS jobs) is destroyed (`time-limit`), whether or not its provider could be listed.
//!
//! - Bring-your-own machines (`provider: "byo"`) are never destroyed, marked gone or unreachable: nothing is listed for them, and a disconnected one is
//!   `offline` (the lifecycle's doing). A chat's lease past its deadline is released (`release`), and a project's setup a restart interrupted is resumed.
//!
//! [`decide_reconcile`] is the pure decision; [`BoxReconciler`] gathers its inputs and acts.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxHub, BoxProviderRegistry, ProviderInstanceRef, ProviderInstanceStatus, ProviderManagedInstance,
};
use orq_boxes_service_1::boxes::service::lifecycle::{BoxClock, BoxConnectivity, BoxLifecycle, instance_marker};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::store::BoxStore;
use rt::console::Logger;
use rt::time::Timer;
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub const RECONCILE_INTERVAL_MS: i64 = 5 * 60_000;
pub const ORPHAN_GRACE_MS: i64 = 10 * 60_000;
pub const UNREACHABLE_AFTER_MS: i64 = 60_000;
/// How long a provider must keep reporting a box failed before it is destroyed.
pub const PROVIDER_ERROR_GRACE_MS: i64 = 10 * 60_000;
/// The waits before each retry of a failed destroy; the last repeats.
pub const DESTROY_RETRY_MS: &[i64] = &[60_000, 2 * 60_000, 5 * 60_000, 10 * 60_000, 30 * 60_000, 60 * 60_000];
const LIST_TIMEOUT_MS: i64 = 60_000;

/// One thing a pass does.
#[derive(Clone, Debug, PartialEq)]
pub enum ReconcileAction {
    DestroyOrphan { provider: BoxProviderId, instance: ProviderManagedInstance },
    /// `ref_`: the instance found for a record that had none yet (attached before the destroy).
    Destroy { box_id: String, reason: BoxDestroyedReason, message: Option<String>, ref_: Option<ProviderInstanceRef> },
    MarkGone { box_id: String, reason: BoxDestroyedReason, message: Option<String> },
    Resume { box_id: String, ref_: Option<ProviderInstanceRef> },
    /// A bring-your-own machine lent to a chat whose time limit passed: given back, never destroyed.
    Release { box_id: String, reason: BoxDestroyedReason },
    MarkUnreachable { box_id: String },
}
impl ReconcileAction {
    /// The TypeScript `kind` (log lines name it).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::DestroyOrphan { .. } => "destroy-orphan",
            Self::Destroy { .. } => "destroy",
            Self::MarkGone { .. } => "mark-gone",
            Self::Resume { .. } => "resume",
            Self::Release { .. } => "release",
            Self::MarkUnreachable { .. } => "mark-unreachable",
        }
    }
    /// The box it acts on; `None` for an orphan.
    pub fn box_id(&self) -> Option<&str> {
        match self {
            Self::DestroyOrphan { .. } => None,
            Self::Destroy { box_id, .. }
            | Self::MarkGone { box_id, .. }
            | Self::Resume { box_id, .. }
            | Self::Release { box_id, .. }
            | Self::MarkUnreachable { box_id } => Some(box_id),
        }
    }
}

/// The next retry of a `destroy-failed` record's destroy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DestroyRetry {
    /// Retries issued so far.
    pub attempt: i64,
    /// Epoch ms.
    pub at: i64,
}

/// What [`decide_reconcile`] reads.
#[derive(Clone)]
pub struct ReconcileInput {
    pub now: i64,
    pub records: Vec<Rc<StoredBox>>,
    /// Every record id in boxes.json, parsed or not.
    pub known_ids: IndexSet<String>,
    /// This appdir's installation id; `None` while no box was made since it exists.
    pub installation_id: Option<String>,
    /// Until when instances of this installation without any record are kept (`None`: not paused).
    pub orphan_sweep_paused_until: Option<i64>,
    /// Per connected provider: its managed instances, or `None` when listing failed. Absent = not connected.
    pub listings: IndexMap<BoxProviderId, Option<Vec<ProviderManagedInstance>>>,
    /// Live statuses fetched for records the listing did not show (see [`status_targets`]), by box id.
    pub statuses: IndexMap<String, ProviderInstanceStatus>,
    pub connected: Rc<dyn Fn(&str) -> bool>,
    /// Since when the box has been disconnected, or `None` when it is connected.
    pub disconnected_since: Rc<dyn Fn(&str) -> Option<i64>>,
    /// Setup or a destroy is running for the box in this process.
    pub busy: Rc<dyn Fn(&str) -> bool>,
    /// Whether interrupted setups may be resumed (the plugin is on).
    pub resume_allowed: bool,
    /// When this process first saw each orphan candidate ([`orphan_key`]).
    pub first_seen: IndexMap<String, i64>,
    /// Since when each record's instance has read `error`.
    pub error_since: IndexMap<String, i64>,
    /// The next destroy retry of each `destroy-failed` record.
    pub retries: IndexMap<String, DestroyRetry>,
}

/// An orphan past its grace that stays.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptOrphan {
    pub provider: BoxProviderId,
    pub instance: ProviderManagedInstance,
}

/// [`decide_reconcile`]'s answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconcileDecision {
    pub actions: Vec<ReconcileAction>,
    /// The orphan candidates seen now, with their first-seen times (replaces the input's).
    pub first_seen: IndexMap<String, i64>,
    /// Replaces the input's `error_since`.
    pub error_since: IndexMap<String, i64>,
    /// Replaces the input's `retries`.
    pub retries: IndexMap<String, DestroyRetry>,
    /// Orphans past their grace kept only because the sweep is paused.
    pub kept: Vec<KeptOrphan>,
}

/// What an orphan candidate is remembered by.
pub fn orphan_key(provider: BoxProviderId, instance: &ProviderManagedInstance) -> String {
    format!("{provider}\0{}\0{}", instance.name, rt::json::stringify(&instance.ref_))
}

/// The box id an instance carries (its tag, else its name), when it has this build's id format.
pub fn instance_box_id(instance: &ProviderManagedInstance) -> Option<String> {
    instance_marker(&instance.name, instance.box_id.as_deref()).map(|marker| marker.box_id)
}

/// The records whose live status must be fetched: live, with an instance ref, missing from a listing that worked. Reads `records`, `listings`, `busy` and
/// `installation_id`.
pub fn status_targets(input: &ReconcileInput) -> Vec<Rc<StoredBox>> {
    todo!()
}

/// What to do about these records and instances.
pub fn decide_reconcile(input: &ReconcileInput) -> ReconcileDecision {
    todo!()
}

/// What [`BoxReconciler`] uses.
#[derive(Clone)]
pub struct BoxReconcilerDeps {
    pub store: Rc<BoxStore>,
    pub providers: BoxProviderRegistry,
    pub hub: Rc<dyn BoxHub>,
    pub lifecycle: Rc<BoxLifecycle>,
    pub connectivity: Rc<dyn BoxConnectivity>,
    pub clock: Rc<dyn BoxClock>,
    pub logger: Rc<dyn Logger>,
    /// The plugin switch: interrupted setups are resumed only while it is on.
    pub enabled: Rc<dyn Fn() -> bool>,
    /// An orphan was destroyed: tell the clients.
    pub publish_changed: Rc<dyn Fn()>,
}

/// Runs [`decide_reconcile`] on its schedule and acts on it.
pub struct BoxReconciler {
    deps: BoxReconcilerDeps,
    first_seen: RefCell<IndexMap<String, i64>>,
    error_since: RefCell<IndexMap<String, i64>>,
    retries: RefCell<IndexMap<String, DestroyRetry>>,
    disconnected: RefCell<IndexMap<String, i64>>,
    unreachable_timers: RefCell<IndexMap<String, Timer>>,
    /// Orphan destroys in flight, by [`orphan_key`].
    orphan_destroys: RefCell<IndexMap<String, Promise<()>>>,
    /// Kept orphans already logged (the sweep is paused), by [`orphan_key`].
    kept_logged: RefCell<IndexSet<String>>,
    interval: RefCell<Option<Timer>>,
    deadline_timer: RefCell<Option<Timer>>,
    running: RefCell<Option<Promise<()>>>,
    again: Cell<bool>,
    active: Cell<bool>,
    /// Boxes never seen connected by this process count as disconnected since it started.
    started_at: Cell<i64>,
}
impl BoxReconciler {
    pub fn new(deps: BoxReconcilerDeps) -> Rc<Self> {
        let started_at = Cell::new(deps.clock.now());
        Rc::new(Self {
            deps,
            first_seen: RefCell::default(),
            error_since: RefCell::default(),
            retries: RefCell::default(),
            disconnected: RefCell::default(),
            unreachable_timers: RefCell::default(),
            orphan_destroys: RefCell::default(),
            kept_logged: RefCell::default(),
            interval: RefCell::default(),
            deadline_timer: RefCell::default(),
            running: RefCell::default(),
            again: Cell::new(false),
            active: Cell::new(false),
            started_at,
        })
    }
    pub fn is_active(&self) -> bool {
        self.active.get()
    }
    /// Arm the timers and run once now.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }
    /// Disarm the timers; a run in progress ends on its own.
    pub fn stop(&self) {
        todo!()
    }
    /// Every orphan destroy started so far has finished (tests).
    pub async fn settled(&self) {
        todo!()
    }
    /// Run soon (coalesced with a run in progress). No-op while stopped.
    pub fn request_run(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
    /// The hub saw a box connect or drop.
    pub fn connection_changed(self: &Rc<Self>, box_id: &str, connected: bool) {
        todo!()
    }
    /// Re-arm the wake-up timer for the nearest future deadline, destroy retry or error grace (call after records change).
    pub fn arm_deadline(self: &Rc<Self>) {
        todo!()
    }
    /// One full pass: list, decide, act. Public for tests and for the routes' "check now".
    pub async fn run_once(self: &Rc<Self>) -> Result<Vec<ReconcileAction>> {
        todo!()
    }
}
