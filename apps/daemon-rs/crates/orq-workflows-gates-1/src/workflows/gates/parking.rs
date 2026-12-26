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
use orq_workflows_1::workflows::contracts::{Clock, PersistedRun, WorkflowLogger};
use rt::Promise;
use rt::abort::{AbortController, AbortSignal};
use std::cell::RefCell;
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
    timers: RefCell<IndexMap<String, AbortController>>,
    /// Held runs, oldest first.
    held_order: RefCell<Vec<String>>,
    admissions: Admissions,
}

/// The parking of one engine.
pub fn create_parking<R: ParkingRun + 'static>(deps: Rc<dyn ParkingDeps<R>>) -> Rc<Parking<R>> {
    Rc::new(Parking { deps, timers: RefCell::default(), held_order: RefCell::default(), admissions: Admissions::default() })
}

impl<R: ParkingRun + 'static> Parking<R> {
    /// Whether the run is parked now (computed).
    pub fn is_parked(&self, r: &Rc<R>) -> bool {
        todo!()
    }

    /// Recompute (after a block's wait state changed, or a walk step): flips, persists, re-arms, propagates.
    pub fn refresh(self: &Rc<Self>, r: &Rc<R>) {
        todo!()
    }

    /// Starting `types` would un-park the run's tree while the cap is full: hold it instead. `None`: work of any type.
    pub fn must_hold(&self, r: &Rc<R>, types: Option<&[Option<WorkflowNodeType>]>) -> bool {
        todo!()
    }

    /// Hold the run (until [`release_held`](Self::release_held) admits it).
    pub fn hold(self: &Rc<Self>, r: &Rc<R>) {
        todo!()
    }

    /// For work that resumes inside a block (a retry after its delay): resolves true once admitted, false on abort. Held from this call on,
    /// awaited or not.
    pub fn admission(self: &Rc<Self>, r: &Rc<R>, signal: &AbortSignal) -> Promise<bool> {
        todo!()
    }

    /// The queue's turn: release held runs, oldest first, while the cap has room.
    pub fn release_held(self: &Rc<Self>) {
        todo!()
    }

    /// The walk starts (also after a restart): arm the run timeout.
    pub fn start(self: &Rc<Self>, r: &Rc<R>) {
        todo!()
    }

    /// The run ends: close an open stretch, stop the timer, forget it.
    pub fn finish(&self, r: &Rc<R>) {
        todo!()
    }
}
