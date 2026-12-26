//! Port of apps/daemon/src/workflows/triggers/scheduler.ts
//!
//! Automated workflows: the schedule trigger (spec §6.1).
//!
//! croner only COMPUTES fire times (`next_schedule_run`); this module owns the one timer. Per enabled `trigger.schedule` node a cursor lives in
//! `workflow-state.json` under `<workflowId>:<nodeId>`: `{cron, timezone, nextRunAt, lastFiredAt}`. Rules:
//!
//!   - A cursor is (re)computed FROM NOW when the trigger is new, its cron or its workflow's time zone changed, or the workflow was
//!     re-enabled: a disabled workflow's cursors are pruned, so a re-enable is a new trigger and never fires a stale past time.
//!   - One self-rescheduling timer, armed at the earliest `next_run_at` but never more than 60 s ahead: a wall-clock jump (suspend, NTP) is
//!     noticed within a minute.
//!   - On every tick (and at boot) each due trigger is handled ONCE: fired when it is within `MISSED_RUN_GRACE_MINUTES` of its scheduled time,
//!     else recorded as a `missed` stub. Its next time is then computed from now: never a burst of catch-up runs after a long downtime.
//!   - The advanced cursor is persisted BEFORE the fire, so a crash between the two loses a run rather than repeating one.
use indexmap::IndexMap;
use orq_config_3::config_pkg::ScheduleCursor;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, TriggerHost, WorkflowLogger};
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use rt::Promise;
use rt::events::Subscription;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A due run later than this after its scheduled time is recorded as missed instead of fired.
const MISSED_RUN_GRACE_MINUTES: i64 = 15;
/// The timer never sleeps longer than this, so a clock jump is noticed.
const SCHEDULER_MAX_TIMER_MS: i64 = 60_000;

/// What [`create_scheduler`] takes.
#[derive(Clone)]
pub struct SchedulerDeps {
    pub host: Rc<dyn TriggerHost>,
    pub state: Rc<WorkflowStateStore>,
    pub clock: Rc<dyn Clock>,
    pub logger: Rc<dyn WorkflowLogger>,
}

/// A schedule trigger, for the rail.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScheduleTriggerState {
    pub next_run_at: Option<String>,
    pub last_fired_at: Option<String>,
}

/// The schedule trigger. Shared as `Rc<Scheduler>`.
pub struct Scheduler {
    deps: SchedulerDeps,
    /// The latest queued reconcile or tick; the next one runs after it.
    chain: RefCell<Promise<()>>,
    timer: RefCell<Option<ClockTimer>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    unsubscribe: RefCell<Option<Subscription>>,
    /// Read-only mirror of the persisted cursors.
    cursors: RefCell<Rc<IndexMap<String, ScheduleCursor>>>,
    /// Keys whose cron could not be scheduled, so the warning is logged once per (cron, zone).
    warned: RefCell<IndexMap<String, String>>,
}

/// A stopped scheduler over these deps.
pub fn create_scheduler(deps: SchedulerDeps) -> Rc<Scheduler> {
    Rc::new(Scheduler {
        deps,
        chain: RefCell::new(Promise::resolved(())),
        timer: RefCell::default(),
        started: Cell::new(false),
        stopped: Cell::new(false),
        unsubscribe: RefCell::default(),
        cursors: RefCell::default(),
        warned: RefCell::default(),
    })
}

impl Scheduler {
    /// Reconciles cursors, handles anything due (boot catch-up) and arms the timer. Under way when this returns; never fails (it logs).
    pub fn start(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Cancels the timer; a tick in flight finishes but fires nothing more.
    pub fn stop(&self) {
        todo!()
    }

    /// Re-reads the definitions (also wired to `host.on_definitions_changed`). Under way when this returns; never fails (it logs).
    pub fn rearm(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// For rail summaries; `None` when the trigger has no cursor (disabled, unknown).
    pub fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<ScheduleTriggerState> {
        todo!()
    }

    /// Resolves once every queued reconcile/tick has finished (tests).
    pub async fn idle(&self) {
        todo!()
    }
}
