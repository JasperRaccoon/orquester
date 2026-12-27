//! Port of apps/daemon/src/workflows/gates/parking.ts
//!
//! Parked runs (spec 2026-11-10 §6.2). A run is PARKED when every block it has in flight waits on a gate, a timer, or a child run that is
//! itself parked (so it propagates up through sub-workflows). Gate and Wait blocks count as waiting for their whole life in flight (they
//! do nothing else), so a run never flickers out of parked while one of them starts or ends.
//!
//! - A parked top-level run does not count toward `maxConcurrentRuns`. When it would un-park (a block of its tree is about to work again)
//!   while the cap is full, it is HELD (still parked, its work not started) until the queue admits it again, ahead of runs that never
//!   started.
//! - Parked time is excluded from `runTimeoutMinutes`: `parked_ms` (finished stretches) and `parked_since` (the current one) are persisted
//!   with the run, so a restart re-arms the run timeout at `started_at + minutes + parked_ms`; a stretch still open at the restart (the run
//!   was parked when the daemon stopped) carries on, the downtime counted as parked.
//! - A parked run still counts for its own workflow's `overlap` / `maxConcurrent` (the engine's overlap decision counts every active run of
//!   the workflow).
use indexmap::IndexMap;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{Clock, PersistedRun, WaitingOn, WorkflowLogger};
use orq_workflows_2::workflows::run_context::sleep_until;
use rt::abort::{AbortController, AbortSignal};
use rt::date::{self, Date};
use rt::{Deferred, Promise, num};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

/// One active run, as parking sees it (the engine's `ActiveRun` implements it). Two are the same run when `Rc::ptr_eq` says so.
pub trait ParkingRun {
    /// The live record. Drop the borrow before calling anything else of the engine.
    fn run(&self) -> &RefCell<PersistedRun>;
    /// The ids of the blocks in flight (a copy, in order).
    fn in_flight(&self) -> Vec<String>;
    /// Held: parked, its next work waiting for the run cap.
    fn held(&self) -> bool;
    fn set_held(&self, held: bool);
}

/// What parking needs of its engine, whose runs are `R`. The engine owns the parking: an implementation holds the engine weakly.
pub trait ParkingDeps<R: ParkingRun> {
    fn clock(&self) -> Rc<dyn Clock>;
    fn logger(&self) -> Rc<dyn WorkflowLogger>;
    fn max_concurrent_runs(&self) -> i64;
    fn get(&self, run_id: &str) -> Option<Rc<R>>;
    fn all(&self) -> Vec<Rc<R>>;
    fn node_type(&self, r: &Rc<R>, node_id: &str) -> Option<WorkflowNodeType>;
    /// Walking, not ending, not finished: only such a run can be parked.
    fn walking(&self, r: &Rc<R>) -> bool;
    /// A top-level run that counts toward the cap now (started, not finished, not parked).
    fn counts(&self, r: &Rc<R>) -> bool;
    fn timeout_minutes(&self, r: &Rc<R>) -> Option<f64>;
    /// Aborted when the run finalizes or the engine stops.
    fn lifetime(&self, r: &Rc<R>) -> AbortSignal;
    /// The run's parked fields changed: publish its summary and persist.
    fn changed(&self, r: &Rc<R>);
    /// The run timeout passed (parked time excluded).
    fn on_timeout(&self, r: &Rc<R>, minutes: f64);
    /// Re-walk a released run (the engine's `step`).
    fn resume(&self, r: &Rc<R>);
    /// Let the queue look again (a top-level run parked or un-parked): the engine's pump, deferred.
    fn wake(&self);
}

/// Blocks that do nothing but wait while in flight.
const WAITING_TYPES: [WorkflowNodeType; 2] = [WorkflowNodeType::Gate, WorkflowNodeType::Wait];

/// Those waiting to be admitted, by run id, in order: each is told once. Shared with the abort listeners that take one out.
type Admissions = Rc<RefCell<IndexMap<String, Vec<Rc<dyn Fn(bool)>>>>>;

/// The parked and held runs of one engine.
pub struct Parking<R: ParkingRun + 'static> {
    deps: Rc<dyn ParkingDeps<R>>,
    /// The armed run timeouts, by run id.
    timers: RefCell<IndexMap<String, Rc<AbortController>>>,
    /// Held runs, oldest first.
    held_order: RefCell<Vec<String>>,
    admissions: Admissions,
}

/// The parking of one engine.
pub fn create_parking<R: ParkingRun + 'static>(deps: Rc<dyn ParkingDeps<R>>) -> Rc<Parking<R>> {
    Rc::new(Parking { deps, timers: RefCell::default(), held_order: RefCell::default(), admissions: Admissions::default() })
}

fn waits_only(r#type: Option<WorkflowNodeType>) -> bool {
    r#type.is_some_and(|r#type| WAITING_TYPES.contains(&r#type))
}

/// Ends the current parked stretch at `now`: its time joins `parked_ms`.
fn close_stretch(run: &mut PersistedRun, now: Date) {
    let since = run.parked_since.as_deref().map_or(f64::NAN, date::parse);
    if since.is_finite() {
        run.parked_ms = Some((run.parked_ms.unwrap_or(0) + num::max(0.0, now.get_time() - since) as i64).max(0));
    }
    run.summary.parked = None;
    run.parked_since = None;
    run.note_keys();
}

impl<R: ParkingRun + 'static> Parking<R> {
    fn parent_of(&self, r: &Rc<R>) -> Option<Rc<R>> {
        let parent_run_id = r.run().borrow().parent_run_id.clone()?;
        self.deps.get(&parent_run_id)
    }

    fn root_of(&self, r: &Rc<R>) -> Rc<R> {
        let mut cursor = r.clone();
        let mut seen = HashSet::from([id_of(r)]);
        while let Some(parent) = self.parent_of(&cursor) {
            if !seen.insert(id_of(&parent)) {
                break;
            }
            cursor = parent;
        }
        cursor
    }

    /// Whether the top-level runs that count toward the cap now, `root` left out, fill it.
    fn cap_is_full(&self, root: &Rc<R>) -> bool {
        let running = self.deps.all().iter().filter(|other| !Rc::ptr_eq(other, root) && self.deps.counts(other)).count();
        running as i64 >= self.deps.max_concurrent_runs()
    }

    /// Whether the run is parked now (computed).
    pub fn is_parked(&self, r: &Rc<R>) -> bool {
        if !self.deps.walking(r) {
            return false;
        }
        if r.held() {
            return true;
        }
        let in_flight = r.in_flight();
        if in_flight.is_empty() {
            return false;
        }
        in_flight.iter().all(|id| {
            if waits_only(self.deps.node_type(r, id)) {
                return true;
            }
            let child = {
                let run = r.run().borrow();
                match run.blocks.get(id).and_then(|block| block.waiting_on.as_ref()) {
                    Some(WaitingOn::ChildRun(wait)) => wait.run_id.clone(),
                    Some(wait) => return matches!(wait.kind(), "gate" | "timer"),
                    None => return false,
                }
            };
            self.deps.get(&child).is_some_and(|child| child.run().borrow().parked == Some(true))
        })
    }

    fn cancel_timer(&self, r: &Rc<R>) {
        let timer = self.timers.borrow_mut().shift_remove(&id_of(r));
        if let Some(timer) = timer {
            timer.abort();
        }
    }

    fn arm_timeout(self: &Rc<Self>, r: &Rc<R>) {
        self.cancel_timer(r);
        let minutes = self.deps.timeout_minutes(r);
        let lifetime = self.deps.lifetime(r);
        let Some(minutes) = minutes.filter(|minutes| *minutes > 0.0) else { return };
        let deadline = {
            let run = r.run().borrow();
            if run.parked == Some(true) || lifetime.aborted() {
                return;
            }
            let started_at = date::parse(run.started_at.as_ref().unwrap_or(&run.queued_at));
            Date::new(started_at + minutes * 60_000.0 + run.parked_ms.unwrap_or(0).max(0) as f64)
        };
        let timer = Rc::new(AbortController::new());
        let ended = timer.clone();
        let on_end = lifetime.on_abort(move |_| ended.abort());
        self.timers.borrow_mut().insert(id_of(r), timer.clone());
        let reached = sleep_until(&self.deps.clock(), deadline, &timer.signal());
        let (parking, r) = (self.clone(), r.clone());
        rt::spawn(async move {
            // A deadline already past (the run resumes after a restart) times out after the caller's own work, never within it.
            if reached.is_settled() {
                rt::promise::after_microtasks(1).await;
            }
            let reached = reached.await;
            lifetime.off(on_end);
            {
                let mut timers = parking.timers.borrow_mut();
                let id = id_of(&r);
                if timers.get(&id).is_some_and(|current| Rc::ptr_eq(current, &timer)) {
                    timers.shift_remove(&id);
                }
            }
            if reached && !lifetime.aborted() {
                parking.deps.on_timeout(&r, minutes);
            }
        })
        .detach();
    }

    fn settle(&self, r: &Rc<R>, admitted: bool) {
        let waiting = self.admissions.borrow_mut().shift_remove(&id_of(r));
        for resolve in waiting.into_iter().flatten() {
            resolve(admitted);
        }
    }

    fn drop_held(&self, run_id: &str) {
        let mut held = self.held_order.borrow_mut();
        if let Some(at) = held.iter().position(|id| id == run_id) {
            held.remove(at);
        }
    }

    fn unhold(&self, r: &Rc<R>) {
        r.set_held(false);
        self.drop_held(&id_of(r));
    }

    /// Recompute (after a block's wait state changed, or a walk step): flips, persists, re-arms, propagates.
    pub fn refresh(self: &Rc<Self>, r: &Rc<R>) {
        let parked = self.is_parked(r);
        if parked == (r.run().borrow().parked == Some(true)) {
            return;
        }
        let now = self.deps.clock().now();
        if parked {
            {
                let mut run = r.run().borrow_mut();
                run.summary.parked = Some(true);
                run.parked_since = now.to_iso_string().ok();
            }
            self.cancel_timer(r);
        } else {
            close_stretch(&mut r.run().borrow_mut(), now);
            self.arm_timeout(r);
        }
        self.deps.changed(r);
        if let Some(parent) = self.parent_of(r) {
            self.refresh(&parent);
        }
        let depth = r.run().borrow().depth;
        if depth == 0 {
            self.deps.wake();
        }
    }

    /// Starting `types` would un-park the run's tree while the cap is full: hold it instead. `None`: work of any type.
    pub fn must_hold(&self, r: &Rc<R>, types: Option<&[Option<WorkflowNodeType>]>) -> bool {
        // Starting only blocks that wait at once never un-parks anything.
        if types.is_some_and(|types| types.iter().all(|r#type| waits_only(*r#type))) {
            return false;
        }
        let root = self.root_of(r);
        {
            let run = root.run().borrow();
            if run.parked != Some(true) || run.depth != 0 {
                return false;
            }
        }
        self.cap_is_full(&root)
    }

    /// Hold the run (until [`release_held`](Self::release_held) admits it).
    pub fn hold(self: &Rc<Self>, r: &Rc<R>) {
        if r.held() {
            return;
        }
        r.set_held(true);
        self.held_order.borrow_mut().push(id_of(r));
        self.refresh(r);
    }

    /// For work that resumes inside a block (a retry after its delay): resolves true once admitted, false on abort. Held from this call on,
    /// awaited or not.
    pub fn admission(self: &Rc<Self>, r: &Rc<R>, signal: &AbortSignal) -> Promise<bool> {
        if !self.must_hold(r, None) {
            return Promise::resolved(true);
        }
        self.hold(r);
        if signal.aborted() {
            return Promise::resolved(false);
        }
        let admission = Deferred::new();
        let listener = Rc::new(Cell::new(None));
        let done: Rc<dyn Fn(bool)> = {
            let (admission, signal, listener) = (admission.clone(), signal.clone(), listener.clone());
            Rc::new(move |admitted| {
                if let Some(id) = listener.take() {
                    signal.off(id);
                }
                admission.resolve(admitted);
            })
        };
        let run_id = id_of(r);
        self.admissions.borrow_mut().entry(run_id.clone()).or_default().push(done.clone());
        let (admissions, aborted) = (self.admissions.clone(), admission.clone());
        listener.set(Some(signal.on_abort(move |_| {
            if let Some(waiting) = admissions.borrow_mut().get_mut(&run_id) {
                waiting.retain(|other| !Rc::ptr_eq(other, &done));
            }
            aborted.resolve(false);
        })));
        admission.promise()
    }

    /// The queue's turn: release held runs, oldest first, while the cap has room.
    pub fn release_held(self: &Rc<Self>) {
        let held = self.held_order.borrow().clone();
        for id in held {
            let Some(r) = self.deps.get(&id).filter(|r| r.held()) else {
                self.drop_held(&id);
                continue;
            };
            if !self.deps.walking(&r) {
                self.unhold(&r);
                self.settle(&r, false);
                continue;
            }
            // Room for its top-level run (which is parked while held): admit it.
            if self.cap_is_full(&self.root_of(&r)) {
                break;
            }
            self.unhold(&r);
            self.settle(&r, true);
            self.deps.resume(&r);
            self.refresh(&r);
        }
    }

    /// The walk starts (also after a restart): arm the run timeout.
    pub fn start(self: &Rc<Self>, r: &Rc<R>) {
        let now = self.deps.clock().now();
        {
            let mut run = r.run().borrow_mut();
            if run.parked != Some(true) {
                run.parked_since = None;
            } else if run.parked_since.is_none() {
                run.parked_since = now.to_iso_string().ok();
            }
        }
        self.arm_timeout(r);
    }

    /// The run ends: close an open stretch, stop the timer, forget it.
    pub fn finish(&self, r: &Rc<R>) {
        self.cancel_timer(r);
        self.unhold(r);
        self.settle(r, false);
        let now = self.deps.clock().now();
        let mut run = r.run().borrow_mut();
        if run.parked == Some(true) || run.parked_since.is_some() {
            close_stretch(&mut run, now);
        }
    }
}

fn id_of<R: ParkingRun>(r: &Rc<R>) -> String {
    r.run().borrow().id.clone()
}

#[cfg(test)]
#[path = "parking_test.rs"]
mod parking_test;
