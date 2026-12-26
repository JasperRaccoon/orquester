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
use orq_api_5::api_pkg::{
    ScheduleTriggerPayload, WorkflowNodeType, WorkflowRunSkipReason, WorkflowTriggerKind, WorkflowTriggerPayload, describe_schedule,
    next_schedule_run, validate_cron,
};
use orq_config_3::config_pkg::{ScheduleCursor, SchedulePreset, TriggerScheduleConfig};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer, EnabledTrigger, FireRequest, TriggerHost, WorkflowLogger};
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use rt::date::Date;
use rt::events::Subscription;
use rt::{Promise, Result};
use serde_json::json;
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

/// An enabled `trigger.schedule` node.
struct Trigger {
    workflow_id: String,
    node_id: String,
    key: String,
    cron: String,
    preset: SchedulePreset,
    timezone: String,
}

fn schedule_cursor_key(workflow_id: &str, node_id: &str) -> String {
    format!("{workflow_id}:{node_id}")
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
    /// Read-only mirror of the persisted cursors, replaced whole.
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
        if self.started.replace(true) {
            return self.chain.borrow().clone();
        }
        self.stopped.set(false);
        self.cursors.replace(Rc::new(self.deps.state.get().schedules));
        let this = self.clone();
        let subscription = self.deps.host.on_definitions_changed(Rc::new(move || this.rearm().detach()));
        self.unsubscribe.replace(Some(subscription));
        self.rearm()
    }

    /// Cancels the timer; a tick in flight finishes but fires nothing more.
    pub fn stop(&self) {
        self.stopped.set(true);
        self.cancel_timer();
        let subscription = self.unsubscribe.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
    }

    /// Re-reads the definitions (also wired to `host.on_definitions_changed`). Under way when this returns; never fails (it logs).
    pub fn rearm(self: &Rc<Self>) -> Promise<()> {
        let this = self.clone();
        self.enqueue(async move {
            if this.stopped.get() {
                return Ok(());
            }
            this.reconcile().await;
            let ticked = this.tick().await;
            this.arm();
            ticked
        })
    }

    /// For rail summaries; `None` when the trigger has no cursor (disabled, unknown).
    pub fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<ScheduleTriggerState> {
        let cursors = self.cursors.borrow();
        let cursor = cursors.get(&schedule_cursor_key(workflow_id, node_id))?;
        Some(ScheduleTriggerState { next_run_at: cursor.next_run_at.clone(), last_fired_at: cursor.last_fired_at.clone() })
    }

    /// Resolves once every queued reconcile/tick has finished (tests).
    pub async fn idle(&self) {
        loop {
            let seen = self.chain.borrow().clone();
            seen.clone().await;
            if seen.ptr_eq(&self.chain.borrow()) {
                return;
            }
        }
    }

    /// Runs `work` after everything queued before it, never within the caller's turn.
    fn enqueue(self: &Rc<Self>, work: impl Future<Output = Result<()>> + 'static) -> Promise<()> {
        let (previous, logger) = (self.chain.borrow().clone(), self.deps.logger.clone());
        let next = rt::spawn(async move {
            previous.await;
            rt::promise::tick().await;
            if let Err(error) = work.await {
                logger.error("workflow scheduler: tick failed", json!({ "error": error.message() }));
            }
        });
        self.chain.replace(next.clone());
        next
    }

    fn triggers(&self) -> Vec<Trigger> {
        let enabled = self.deps.host.enabled_triggers(WorkflowNodeType::TriggerSchedule);
        let trigger = |EnabledTrigger { workflow, node }: EnabledTrigger| {
            let TriggerScheduleConfig { cron, preset, .. } = node.config_of::<TriggerScheduleConfig>()?.clone();
            let timezone = Some(&workflow.settings.timezone).filter(|timezone| !timezone.is_empty()).map_or("UTC", String::as_str);
            Some(Trigger {
                workflow_id: workflow.id.clone(),
                node_id: node.id.clone(),
                key: schedule_cursor_key(&workflow.id, &node.id),
                cron,
                preset,
                timezone: timezone.to_owned(),
            })
        };
        enabled.into_iter().filter(|enabled| enabled.node.disabled != Some(true)).filter_map(trigger).collect()
    }

    fn compute_next(&self, key: &str, cron: &str, timezone: &str, from: Date) -> Option<String> {
        if let Some(problem) = validate_cron(cron, timezone) {
            let schedule = format!("{cron}\0{timezone}");
            let old = self.warned.borrow_mut().insert(key.to_owned(), schedule.clone());
            if old.as_ref() != Some(&schedule) {
                let meta = json!({ "trigger": key, "problem": problem });
                self.deps.logger.warn("workflow scheduler: a schedule trigger cannot be scheduled", meta);
            }
            return None;
        }
        self.warned.borrow_mut().shift_remove(key);
        next_schedule_run(cron, timezone, Some(from))
    }

    /// Applies `mutate` to the live state (memory, and `cursors`, move at once) and waits for the write. False when the write failed: the
    /// change stays in memory and rides the next write, and the caller must neither stop the timer nor fire on an unpersisted cursor.
    async fn write_cursors(&self, mutate: impl FnOnce(&mut IndexMap<String, ScheduleCursor>)) -> bool {
        let written = self.deps.state.update(|draft| {
            mutate(&mut draft.schedules);
            self.cursors.replace(Rc::new(draft.schedules.clone()));
            Ok(())
        });
        let Err(error) = written.await else {
            return true;
        };
        self.deps.logger.error("workflow scheduler: could not persist schedule cursors", json!({ "error": error.message() }));
        false
    }

    /// New / changed triggers get a cursor computed from now; gone ones are pruned.
    async fn reconcile(&self) {
        let now = self.deps.clock.now();
        let live = self.triggers();
        let current = self.deps.state.get().schedules;
        let mut updates: IndexMap<String, ScheduleCursor> = IndexMap::new();
        for Trigger { key, cron, timezone, .. } in &live {
            let cursor = current.get(key);
            if cursor.is_some_and(|cursor| cursor.cron == *cron && cursor.timezone == *timezone) {
                continue;
            }
            let fresh = ScheduleCursor {
                cron: cron.clone(),
                timezone: timezone.clone(),
                next_run_at: self.compute_next(key, cron, timezone, now),
                last_fired_at: cursor.and_then(|cursor| cursor.last_fired_at.clone()),
                extra: Default::default(),
            };
            updates.insert(key.clone(), fresh);
        }
        let stale: Vec<String> = current.keys().filter(|key| !live.iter().any(|trigger| trigger.key == **key)).cloned().collect();
        for key in &stale {
            self.warned.borrow_mut().shift_remove(key);
        }
        if updates.is_empty() && stale.is_empty() {
            self.cursors.replace(Rc::new(current));
            return;
        }
        self.write_cursors(|draft| {
            draft.retain(|key, _| !stale.contains(key));
            draft.extend(updates);
        })
        .await;
    }

    /// Handles every due trigger once.
    async fn tick(&self) -> Result<()> {
        let Self { deps, stopped, .. } = self;
        if stopped.get() {
            return Ok(());
        }
        let now = deps.clock.now();
        let grace_ms = (MISSED_RUN_GRACE_MINUTES * 60_000) as f64;
        for trigger in self.triggers() {
            if stopped.get() {
                return Ok(());
            }
            let Some(cursor) = self.cursors.borrow().get(&trigger.key).cloned() else {
                continue;
            };
            let Some(next_run_at) = &cursor.next_run_at else {
                continue;
            };
            let scheduled_for = Date::parse(next_run_at);
            if !scheduled_for.is_valid() || scheduled_for.get_time() > now.get_time() {
                continue;
            }
            let late = now.get_time() - scheduled_for.get_time();
            let fire = late <= grace_ms;
            let next_run_at = self.compute_next(&trigger.key, &cursor.cron, &cursor.timezone, now);
            let fired_at = now.to_iso_string()?;
            let persisted = self.write_cursors(|draft| {
                // An edit that landed meanwhile owns the cursor.
                let live = draft.get_mut(&trigger.key).filter(|live| live.next_run_at == cursor.next_run_at && live.cron == cursor.cron);
                let Some(live) = live else { return };
                live.next_run_at = next_run_at;
                if fire {
                    live.last_fired_at = Some(fired_at.clone());
                }
            });
            let persisted = persisted.await;
            if stopped.get() {
                return Ok(());
            }
            // The advanced cursor is in memory but not on disk: skip this one run (a crash now must not repeat it: "lose, never
            // repeat"); the next time is still armed.
            if !persisted {
                continue;
            }
            let scheduled_for = scheduled_for.to_iso_string()?;
            let request = FireRequest {
                workflow_id: trigger.workflow_id,
                trigger_node_id: Some(trigger.node_id),
                kind: WorkflowTriggerKind::Schedule,
                payload: WorkflowTriggerPayload::Schedule(ScheduleTriggerPayload { fired_at, scheduled_for, ..Default::default() }),
                text: Some(format!("Scheduled · {}", describe_schedule(&trigger.preset, &trigger.cron))),
            };
            let started = if fire {
                deps.host.fire(request).await.map(|_| ())
            } else {
                deps.host.record_skipped(request, WorkflowRunSkipReason::Missed).await
            };
            if let Err(error) = started {
                let meta = json!({ "trigger": trigger.key, "error": error.message() });
                deps.logger.error("workflow scheduler: could not start a scheduled run", meta);
            }
        }
        Ok(())
    }

    fn cancel_timer(&self) {
        let timer = self.timer.take();
        if let Some(timer) = timer {
            timer.cancel();
        }
    }

    fn arm(self: &Rc<Self>) {
        self.cancel_timer();
        if self.stopped.get() || !self.started.get() {
            return;
        }
        let now = self.deps.clock.now().get_time();
        let triggers = self.triggers();
        let cursors = self.cursors.borrow().clone();
        let next_run = |trigger: &Trigger| {
            let at = Date::parse(cursors.get(&trigger.key)?.next_run_at.as_deref()?);
            at.is_valid().then(|| at.get_time())
        };
        let Some(earliest) = triggers.iter().filter_map(next_run).reduce(f64::min) else {
            return;
        };
        let delay = SCHEDULER_MAX_TIMER_MS.min((earliest - now).max(0.0) as i64);
        let this = self.clone();
        let on_due = move || {
            this.timer.take();
            let ticking = this.clone();
            let tick = this.enqueue(async move {
                let ticked = ticking.tick().await;
                // Always: the timer was just consumed, and a tick that failed must not stop every schedule until the next edit or restart.
                ticking.arm();
                ticked
            });
            tick.detach();
        };
        let timer = self.deps.clock.set_timeout(Box::new(on_due), delay);
        self.timer.replace(Some(timer));
    }
}

#[cfg(test)]
#[path = "scheduler_test.rs"]
mod scheduler_test;
