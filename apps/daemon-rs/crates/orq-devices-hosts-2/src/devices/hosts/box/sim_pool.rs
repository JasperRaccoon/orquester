//! Port of apps/daemon/src/devices/hosts/box/sim-pool.ts: the pre-slimmed simulator pool of one Mac device host (devices phase 2 §2
//! goal 7). Up to `size` shut-down, slimmed, booted-once simulators per profile, so a lease's boot starts from one (a renamed
//! `orq-pool-*` simulator boots in a fraction of a fresh one's time: its first-boot data migration and the slimming are done).
//!
//! Refills run in the background, one simulator at a time, holding the host's boot slot (never beside another boot): a refill starts
//! only while no lease boot is running or queued, and a lease boot preempts one in progress ([`SimPool::preempt`]: aborted, its
//! simulator deleted by `make`). A profile whose refill fails [`MAX_REFILL_FAILURES`] times in a row is left alone until
//! [`SimPool::reset`] (the next prepare).
//!
//! Pool simulators are not primed with agent-device: on the integration Mac the first `open` + `snapshot -i` took 5.5 s on an unprimed
//! slim simulator and 5.4 s on a primed one (the XCTest runner is built once per host, not per simulator), so priming would only cost
//! refill time.
//!
//! Names (`simctl.rs`): `orq-poolprep-<id>` while being made, `orq-pool-<profileId>.<id>` when ready, so a daemon restart adopts ready
//! ones ([`SimPool::adopt`]) and deletes half-made ones.
use super::simctl::POOL_SIM_PREFIX;
use async_trait::async_trait;
use indexmap::IndexMap;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::{LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolSim {
    pub udid: String,
    pub profile_id: String,
    pub runtime_id: String,
}

#[async_trait(?Send)]
pub trait SimPoolOps {
    /// Make one ready pool simulator of the profile; on failure or abort it deletes what it made.
    async fn make(&self, profile_id: &str, signal: &AbortSignal) -> rt::Result<PoolSim>;
}

/// [`SimPoolDeps::exclusive`]: `(signal, work)`. The work is a future that runs only once it is polled.
pub type ExclusiveFn = Rc<dyn Fn(AbortSignal, LocalBoxFuture<'static, rt::Result<()>>) -> LocalBoxFuture<'static, rt::Result<()>>>;

/// What [`SimPool::new`] needs.
#[derive(Clone)]
pub struct SimPoolDeps {
    pub ops: Rc<dyn SimPoolOps>,
    /// Ready simulators kept per profile.
    pub size: usize,
    /// The profiles to keep stocked now.
    pub targets: Rc<dyn Fn() -> Vec<String>>,
    /// Whether a refill may start now: the host is ready and no lease boot runs or waits.
    pub idle: Rc<dyn Fn() -> bool>,
    /// Run `work` holding the host's boot slot (fails when `signal` aborts while waiting).
    pub exclusive: ExclusiveFn,
    /// Only `warn` is used.
    pub logger: Rc<dyn Logger>,
}

const MAX_REFILL_FAILURES: i64 = 2;

/// `orq-pool-<profileId>.<id>`.
pub fn pool_simulator_name(profile_id: &str, id: &str) -> String {
    format!("{POOL_SIM_PREFIX}{profile_id}.{id}")
}

/// The profile of a ready pool simulator's name, or `None`.
pub fn profile_of_pool_simulator(name: &str) -> Option<&str> {
    let (profile, _) = name.strip_prefix(POOL_SIM_PREFIX)?.rsplit_once('.')?;
    (!profile.is_empty()).then_some(profile)
}

pub struct SimPool {
    this: Weak<Self>,
    deps: SimPoolDeps,
    /// Per profile.
    ready: RefCell<IndexMap<String, Vec<PoolSim>>>,
    failures: RefCell<IndexMap<String, i64>>,
    running: RefCell<Option<Promise<()>>>,
    refilling: RefCell<Option<AbortController>>,
    stopped: Cell<bool>,
}
impl SimPool {
    /// An empty pool; [`Self::kick`] fills it.
    pub fn new(deps: SimPoolDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            ready: RefCell::default(),
            failures: RefCell::default(),
            running: RefCell::default(),
            refilling: RefCell::default(),
            stopped: Cell::new(false),
        })
    }

    /// Ready simulators per profile.
    pub fn counts(&self) -> IndexMap<String, usize> {
        self.ready.borrow().iter().map(|(profile, sims)| (profile.clone(), sims.len())).collect()
    }

    /// Whether a refill is running now.
    pub fn busy(&self) -> bool {
        self.refilling.borrow().is_some()
    }

    /// Simulators found ready in the box (after a restart).
    pub fn adopt(&self, sims: impl IntoIterator<Item = PoolSim>) {
        todo!()
    }

    /// A ready simulator of the profile on the runtime, now the caller's; `None` when none.
    pub fn take(&self, profile_id: &str, runtime_id: &str) -> Option<PoolSim> {
        todo!()
    }

    /// Ready simulators the pool no longer wants (a runtime that is not the newest any more, a profile turned off), now the caller's.
    pub fn surplus(&self, keep: impl Fn(&PoolSim) -> bool) -> Vec<PoolSim> {
        todo!()
    }

    /// A lease boot is coming: abort a refill in progress so the boot slot frees now.
    pub fn preempt(&self) {
        todo!()
    }

    /// Forget refill failures (the host was prepared again).
    pub fn reset(&self) {
        todo!()
    }

    /// Refill in the background if something is missing and the host is idle.
    pub fn kick(&self) {
        todo!()
    }

    /// Stop refilling (dispose, helpers stopped); ready simulators stay in the box for the next prepare.
    pub fn stop(&self) {
        todo!()
    }

    /// The profile to refill next: the first target below size that has not failed too often.
    pub fn next(&self) -> Option<String> {
        todo!()
    }
}
