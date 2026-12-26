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
    BoxHub, BoxProviderRegistry, ProviderCallOptions, ProviderCredentials, ProviderInstanceRef, ProviderInstanceState, ProviderInstanceStatus,
    ProviderManagedInstance,
};
use orq_boxes_service_1::boxes::service::lifecycle::{BoxClock, BoxConnectivity, BoxLifecycle, DESTROY_CONFIRM_MS, PENDING_DESTROY_REASON, instance_marker};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::errors::error_line;
use orq_root_4::boxes::service::store::BoxStore;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::time::{Timer, set_interval, set_timeout};
use rt::{Deferred, Promise, Result};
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

/// Another installation's instance: it names an installation id that is not this one.
fn foreign(instance: &ProviderManagedInstance, installation_id: Option<&str>) -> bool {
    let marked = instance_marker(&instance.name, instance.box_id.as_deref()).and_then(|marker| marker.installation_id);
    marked.is_some() && marked.as_deref() != installation_id
}

fn match_instance<'i>(record: &StoredBox, instances: &'i [ProviderManagedInstance], installation_id: Option<&str>) -> Option<&'i ProviderManagedInstance> {
    instances.iter().find(|instance| {
        instance.state != ProviderInstanceState::Gone
            && !foreign(instance, installation_id)
            && (instance_box_id(instance).as_deref() == Some(record.id.as_str()) || instance.name == record.name)
    })
}

const LIVE_STATES: &[&str] = &["provisioning", "ready", "unreachable", "destroy-failed"];

/// The instances the record's provider listed; `None` when it is not connected or listing failed.
fn listed_instances<'i>(input: &'i ReconcileInput, record: &StoredBox) -> Option<&'i [ProviderManagedInstance]> {
    let provider = BoxProviderId::parse(&record.provider)?;
    input.listings.get(&provider)?.as_deref()
}

/// The records whose live status must be fetched: live, with an instance ref, missing from a listing that worked. Reads `records`, `listings`, `busy` and
/// `installation_id`.
pub fn status_targets(input: &ReconcileInput) -> Vec<Rc<StoredBox>> {
    let missing = |record: &&Rc<StoredBox>| {
        if !LIVE_STATES.contains(&record.state.as_str()) || record.provider_ref.is_none() || (input.busy)(&record.id) {
            return false;
        }
        listed_instances(input, record).is_some_and(|instances| match_instance(record, instances, input.installation_id.as_deref()).is_none())
    };
    input.records.iter().filter(missing).cloned().collect()
}

/// `deadlineAt` as epoch ms; `None` when there is none or it is no date.
fn deadline_ms(record: &StoredBox) -> Option<i64> {
    let deadline = record.deadline_at.as_ref()?.as_deref().filter(|deadline| !deadline.is_empty())?;
    rt::date::parse_ms(deadline)
}

fn deadline_passed(record: &StoredBox, now: i64) -> bool {
    deadline_ms(record).is_some_and(|deadline| deadline <= now)
}

fn retry_delay(attempt: i64) -> i64 {
    let last = DESTROY_RETRY_MS.len() - 1;
    DESTROY_RETRY_MS[usize::try_from(attempt).unwrap_or_default().min(last)]
}

/// What to do about these records and instances.
pub fn decide_reconcile(input: &ReconcileInput) -> ReconcileDecision {
    let mut actions = Vec::new();
    let now = input.now;
    let installation_id = input.installation_id.as_deref();
    // Records that still own their instance (not orphans).
    let mut owned: IndexSet<&str> = IndexSet::new();
    let mut error_since = IndexMap::new();
    let mut retries = IndexMap::new();

    for record in &input.records {
        let box_id = record.id.clone();
        if record.state != "destroyed" {
            owned.insert(&record.id);
        }
        let previous_error = input.error_since.get(&record.id).copied();
        let previous_retry = input.retries.get(&record.id).copied();
        if (input.busy)(&record.id) {
            if let Some(since) = previous_error {
                error_since.insert(box_id.clone(), since);
            }
            // A retry in flight is `destroying`: its backoff carries over to the next failure.
            if let Some(retry) = previous_retry {
                retries.insert(box_id, retry);
            }
            continue;
        }
        if record.provider == BoxProviderId::Byo.as_str() {
            if record.purpose == "temporary" && deadline_passed(record, now) {
                actions.push(ReconcileAction::Release { box_id, reason: BoxDestroyedReason::TimeLimit });
            } else if record.state == "provisioning" && record.purpose == "project" && input.resume_allowed {
                actions.push(ReconcileAction::Resume { box_id, ref_: None });
            }
            continue;
        }
        let instances = listed_instances(input, record);
        let instance = instances.and_then(|instances| match_instance(record, instances, installation_id));
        let status = input.statuses.get(&record.id);
        let status_detail = || status.and_then(|status| status.detail.clone());
        let gone =
            instances.is_some() && record.provider_ref.is_some() && instance.is_none() && status.is_some_and(|status| status.state == ProviderInstanceState::Gone);
        let pending_reason = record.extra.get(PENDING_DESTROY_REASON).and_then(BoxDestroyedReason::from_value).unwrap_or(BoxDestroyedReason::Deleted);
        let found_ref = instance.filter(|_| record.provider_ref.is_none()).map(|instance| instance.ref_.clone());

        match record.state.as_str() {
            "destroying" => actions.push(ReconcileAction::Destroy { box_id, reason: pending_reason, message: None, ref_: None }),
            "destroy-failed" => {
                if gone {
                    actions.push(ReconcileAction::MarkGone { box_id, reason: pending_reason, message: None });
                    continue;
                }
                // First seen failed: the destroy that failed just ran, so the first retry waits.
                let Some(previous_retry) = previous_retry else {
                    retries.insert(box_id, DestroyRetry { attempt: 0, at: now + retry_delay(0) });
                    continue;
                };
                if now < previous_retry.at {
                    retries.insert(box_id, previous_retry);
                    continue;
                }
                actions.push(ReconcileAction::Destroy { box_id: box_id.clone(), reason: pending_reason, message: None, ref_: found_ref });
                let attempt = previous_retry.attempt + 1;
                retries.insert(box_id, DestroyRetry { attempt, at: now + retry_delay(attempt) });
            }
            "provisioning" => {
                if deadline_passed(record, now) {
                    actions.push(ReconcileAction::Destroy { box_id, reason: BoxDestroyedReason::TimeLimit, message: None, ref_: found_ref });
                    continue;
                }
                if instances.is_none() {
                    continue;
                }
                let reason = BoxDestroyedReason::ProvisioningFailed;
                if gone {
                    actions.push(ReconcileAction::MarkGone { box_id, reason, message: Some("The machine disappeared during setup.".into()) });
                } else if record.provider_ref.is_none() && instance.is_none() {
                    let message = Some("Setup was interrupted before the provider created the machine.".into());
                    actions.push(ReconcileAction::MarkGone { box_id, reason, message });
                } else if record.purpose == "temporary" {
                    // Nobody waits for it any more: the call that asked for it ended with the restart.
                    let message = Some("Setup was interrupted by a restart.".into());
                    actions.push(ReconcileAction::Destroy { box_id, reason, message, ref_: found_ref });
                } else if input.resume_allowed {
                    actions.push(ReconcileAction::Resume { box_id, ref_: found_ref });
                }
            }
            "ready" | "unreachable" => {
                // Checked before anything the listing says: a box past its time limit goes even when its provider cannot be listed.
                if deadline_passed(record, now) {
                    actions.push(ReconcileAction::Destroy { box_id, reason: BoxDestroyedReason::TimeLimit, message: None, ref_: None });
                    continue;
                }
                if instances.is_none() {
                    if let Some(since) = previous_error {
                        error_since.insert(box_id, since);
                    }
                    continue;
                }
                match instance.map(|instance| instance.state).or_else(|| status.map(|status| status.state)) {
                    Some(ProviderInstanceState::Gone) => {
                        actions.push(ReconcileAction::MarkGone { box_id, reason: BoxDestroyedReason::ProviderGone, message: status_detail() });
                    }
                    Some(ProviderInstanceState::Error) => {
                        let since = previous_error.unwrap_or(now);
                        error_since.insert(box_id.clone(), since);
                        // A box whose orq-agent is connected is plainly alive, whatever the provider's status says.
                        if now - since >= PROVIDER_ERROR_GRACE_MS && !(input.connected)(&record.id) {
                            let reason = BoxDestroyedReason::ProviderError;
                            actions.push(ReconcileAction::Destroy { box_id, reason, message: status_detail(), ref_: None });
                        }
                    }
                    Some(ProviderInstanceState::Running) if record.state == "ready" && !(input.connected)(&record.id) => {
                        let since = (input.disconnected_since)(&record.id);
                        if since.is_some_and(|since| now - since >= UNREACHABLE_AFTER_MS) {
                            actions.push(ReconcileAction::MarkUnreachable { box_id });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let mut first_seen = IndexMap::new();
    let mut kept = Vec::new();
    let paused = input.orphan_sweep_paused_until.is_some_and(|until| until > now);
    for (&provider, instances) in &input.listings {
        for instance in instances.iter().flatten() {
            if instance.state == ProviderInstanceState::Gone {
                continue;
            }
            let Some(marker) = instance_marker(&instance.name, instance.box_id.as_deref()) else { continue };
            let box_id = marker.box_id.as_str();
            if marker.installation_id.is_some() && marker.installation_id != input.installation_id {
                continue;
            }
            if owned.contains(box_id) || (input.busy)(box_id) {
                continue;
            }
            let recorded = input.records.iter().any(|record| record.id == box_id);
            // A record this build cannot parse is another version's box, not an orphan.
            if input.known_ids.contains(box_id) && !recorded {
                continue;
            }
            // Made before installation ids, with no record here: it may be another appdir's box.
            if marker.installation_id.is_none() && !recorded {
                continue;
            }
            let key = orphan_key(provider, instance);
            let since = input.first_seen.get(&key).copied().unwrap_or(now);
            first_seen.insert(key, since);
            if now - since < ORPHAN_GRACE_MS {
                continue;
            }
            if paused && !recorded {
                kept.push(KeptOrphan { provider, instance: instance.clone() });
                continue;
            }
            actions.push(ReconcileAction::DestroyOrphan { provider, instance: instance.clone() });
        }
    }
    ReconcileDecision { actions, first_seen, error_since, retries, kept }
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
        if self.active.replace(true) {
            return;
        }
        self.started_at.set(self.deps.clock.now());
        let this = Rc::downgrade(self);
        let interval = set_interval(RECONCILE_INTERVAL_MS, move || {
            if let Some(this) = this.upgrade() {
                this.request_run().detach();
            }
        });
        self.interval.replace(Some(interval.unref()));
        self.request_run().detach();
    }
    /// Disarm the timers; a run in progress ends on its own.
    pub fn stop(&self) {
        self.active.set(false);
        for timer in [self.interval.take(), self.deadline_timer.take()].into_iter().flatten() {
            timer.clear();
        }
        for timer in self.unreachable_timers.take().values() {
            timer.clear();
        }
    }
    /// Every orphan destroy started so far has finished (tests).
    pub async fn settled(&self) {
        loop {
            let running: Vec<Promise<()>> = self.orphan_destroys.borrow().values().cloned().collect();
            if running.is_empty() {
                return;
            }
            rt::promise::all_settled(running).await;
        }
    }
    /// Run soon (coalesced with a run in progress). No-op while stopped.
    pub fn request_run(self: &Rc<Self>) -> Promise<()> {
        if !self.active.get() {
            return Promise::resolved(());
        }
        if let Some(running) = self.running.borrow().clone() {
            self.again.set(true);
            return running;
        }
        // Kept before the run starts: one without providers ends in the same turn.
        let done = Deferred::new();
        let running = done.promise();
        self.running.replace(Some(running.clone()));
        let this = self.clone();
        rt::spawn(async move {
            loop {
                this.again.set(false);
                if let Err(error) = this.run_once().await {
                    this.deps.logger.error(&format!("Box reconcile failed {}", error_line(&error)));
                }
                if !(this.again.get() && this.active.get()) {
                    break;
                }
            }
            this.running.replace(None);
            this.arm_deadline();
            done.resolve(());
        })
        .detach();
        running
    }
    /// The hub saw a box connect or drop.
    pub fn connection_changed(self: &Rc<Self>, box_id: &str, connected: bool) {
        if let Some(timer) = self.unreachable_timers.borrow_mut().shift_remove(box_id) {
            timer.clear();
        }
        if connected {
            self.disconnected.borrow_mut().shift_remove(box_id);
            return;
        }
        self.disconnected.borrow_mut().insert(box_id.to_owned(), self.deps.clock.now());
        if !self.active.get() {
            return;
        }
        // Is it gone? Ask now; and once the unreachable window has passed, ask again.
        self.request_run().detach();
        let (this, id) = (Rc::downgrade(self), box_id.to_owned());
        let later = set_timeout(UNREACHABLE_AFTER_MS + 1_000, move || {
            if let Some(this) = this.upgrade() {
                this.unreachable_timers.borrow_mut().shift_remove(&id);
                this.request_run().detach();
            }
        });
        self.unreachable_timers.borrow_mut().insert(box_id.to_owned(), later.unref());
    }
    /// Re-arm the wake-up timer for the nearest future deadline, destroy retry or error grace (call after records change).
    pub fn arm_deadline(self: &Rc<Self>) {
        if let Some(timer) = self.deadline_timer.take() {
            timer.clear();
        }
        if !self.active.get() {
            return;
        }
        let now = self.deps.clock.now();
        let records = self.deps.store.list();
        let deadlines = records.iter().filter(|record| record.state != "destroyed").filter_map(|record| deadline_ms(record));
        let mut times: Vec<i64> = deadlines.collect();
        times.extend(self.retries.borrow().values().map(|retry| retry.at));
        times.extend(self.error_since.borrow().values().map(|since| since + PROVIDER_ERROR_GRACE_MS));
        let Some(next) = times.into_iter().filter(|at| *at > now).min() else { return };
        // A timer caps at ~24.8 days; a later deadline is re-armed by the periodic run.
        let this = Rc::downgrade(self);
        let timer = set_timeout((next - now + 500).min(i64::from(i32::MAX)), move || {
            if let Some(this) = this.upgrade() {
                this.request_run().detach();
            }
        });
        self.deadline_timer.replace(Some(timer.unref()));
    }
    /// One full pass: list, decide, act. Public for tests and for the routes' "check now".
    pub async fn run_once(self: &Rc<Self>) -> Result<Vec<ReconcileAction>> {
        let BoxReconcilerDeps { store, providers, hub, lifecycle, connectivity, logger, .. } = &self.deps;
        let mut listings = IndexMap::new();
        let mut credentials: IndexMap<BoxProviderId, ProviderCredentials> = IndexMap::new();
        for adapter in providers.values() {
            let Ok(Some(creds)) = connectivity.credentials(adapter.id()).await else { continue };
            let listed = adapter.list_managed(&creds, &call_options(LIST_TIMEOUT_MS)).await;
            credentials.insert(adapter.id(), creds);
            let listing = match listed {
                Ok(instances) => Some(instances),
                Err(error) => {
                    logger.warn(&format!("Box reconcile: listing {} failed {}", adapter.label(), error_line(&error)));
                    None
                }
            };
            listings.insert(adapter.id(), listing);
        }
        let connected: Rc<dyn Fn(&str) -> bool> = {
            let hub = hub.clone();
            Rc::new(move |box_id| hub.get(box_id).is_some_and(|connection| connection.connected()))
        };
        let disconnected_since: Rc<dyn Fn(&str) -> Option<i64>> = {
            let (this, connected) = (self.clone(), connected.clone());
            Rc::new(move |box_id| {
                if connected(box_id) {
                    return None;
                }
                Some(this.disconnected.borrow().get(box_id).copied().unwrap_or(this.started_at.get()))
            })
        };
        let busy: Rc<dyn Fn(&str) -> bool> = {
            let lifecycle = lifecycle.clone();
            Rc::new(move |box_id| lifecycle.busy(box_id))
        };
        let mut input = ReconcileInput {
            now: self.deps.clock.now(),
            records: store.list(),
            known_ids: store.ids(),
            installation_id: store.installation_id(),
            orphan_sweep_paused_until: store.orphan_sweep_paused_until(),
            listings,
            statuses: IndexMap::new(),
            connected,
            disconnected_since,
            busy,
            resume_allowed: (self.deps.enabled)(),
            first_seen: IndexMap::new(),
            error_since: IndexMap::new(),
            retries: IndexMap::new(),
        };
        let mut statuses = IndexMap::new();
        for record in status_targets(&input) {
            let Some(provider) = BoxProviderId::parse(&record.provider) else { continue };
            let (Some(adapter), Some(creds), Some(ref_)) = (providers.get(&provider), credentials.get(&provider), &record.provider_ref) else { continue };
            match adapter.status(creds, ref_, &call_options(LIST_TIMEOUT_MS)).await {
                Ok(status) => {
                    statuses.insert(record.id.clone(), status);
                }
                Err(error) => logger.warn(&format!("Box reconcile: status of box {} failed {}", record.id, error_line(&error))),
            }
        }
        // The records may have moved on while the provider calls ran.
        input.now = self.deps.clock.now();
        input.records = store.list();
        input.known_ids = store.ids();
        input.statuses = statuses;
        input.first_seen = self.first_seen.borrow().clone();
        input.error_since = self.error_since.borrow().clone();
        input.retries = self.retries.borrow().clone();
        let decision = decide_reconcile(&input);
        self.first_seen.replace(decision.first_seen);
        self.error_since.replace(decision.error_since);
        self.retries.replace(decision.retries);
        for KeptOrphan { provider, instance } in &decision.kept {
            if !self.kept_logged.borrow_mut().insert(orphan_key(*provider, instance)) {
                continue;
            }
            let label = providers.get(provider).map_or(provider.as_str(), |adapter| adapter.label());
            logger.warn(&format!(
                "Box reconcile: keeping {} at {label} although Orquester has no record of it: boxes.json was moved aside recently, so it may still be wanted. Destroy it in the provider's console if not.",
                instance.name
            ));
        }
        for action in &decision.actions {
            if let Err(error) = self.act(action, &credentials).await {
                logger.error(&format!("Box reconcile: {} failed {}", action.kind(), error_line(&error)));
            }
        }
        Ok(decision.actions)
    }

    async fn act(self: &Rc<Self>, action: &ReconcileAction, credentials: &IndexMap<BoxProviderId, ProviderCredentials>) -> Result<()> {
        let BoxReconcilerDeps { store, lifecycle, logger, .. } = &self.deps;
        match action {
            ReconcileAction::Destroy { box_id, reason, message, ref_ } => {
                if let Some(ref_) = ref_.clone() {
                    let attach = move |record: &mut StoredBox| {
                        record.provider_ref.get_or_insert(ref_);
                        Ok(())
                    };
                    store.update(box_id, attach).await?;
                }
                // Not awaited: a destroy waits for the provider's confirmation; the lifecycle tracks it.
                lifecycle.destroy(box_id, *reason, message.as_deref()).detach();
            }
            ReconcileAction::MarkGone { box_id, reason, message } => lifecycle.mark_gone(box_id, *reason, message.as_deref()).await?,
            ReconcileAction::Resume { box_id, ref_ } => lifecycle.resume(box_id, ref_.clone()).await?,
            ReconcileAction::Release { box_id, reason } => {
                lifecycle.release(box_id, *reason).await?;
            }
            ReconcileAction::MarkUnreachable { box_id } => lifecycle.mark_unreachable(box_id).await?,
            ReconcileAction::DestroyOrphan { provider, instance } => {
                let key = orphan_key(*provider, instance);
                let (Some(adapter), Some(creds)) = (self.deps.providers.get(provider), credentials.get(provider)) else { return Ok(()) };
                if self.orphan_destroys.borrow().contains_key(&key) {
                    return Ok(());
                }
                logger.warn(&format!(
                    "Box reconcile: destroying {} at {}: Orquester has no live record of it (seen for over {} min).",
                    instance.name,
                    adapter.label(),
                    ORPHAN_GRACE_MS / 60_000
                ));
                // In the background, with a destroy's full budget (a Blacksmith cancel and force-cancel take minutes).
                let done = Deferred::new();
                self.orphan_destroys.borrow_mut().insert(key.clone(), done.promise());
                let (this, adapter, creds, instance) = (self.clone(), adapter.clone(), creds.clone(), instance.clone());
                rt::spawn(async move {
                    match adapter.destroy(&creds, &instance.ref_, &call_options(DESTROY_CONFIRM_MS)).await {
                        Ok(()) => {
                            this.first_seen.borrow_mut().shift_remove(&key);
                            (this.deps.publish_changed)();
                        }
                        Err(error) => {
                            let line = format!("Box reconcile: destroying {} at {} failed {}", instance.name, adapter.label(), error_line(&error));
                            this.deps.logger.error(&line);
                        }
                    }
                    this.orphan_destroys.borrow_mut().shift_remove(&key);
                    done.resolve(());
                })
                .detach();
            }
        }
        Ok(())
    }
}

fn call_options(timeout_ms: i64) -> ProviderCallOptions {
    ProviderCallOptions { signal: AbortSignal::timeout(timeout_ms) }
}

#[cfg(test)]
#[path = "reconciler_test.rs"]
mod reconciler_test;
