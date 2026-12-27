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
use rt::{Error, LocalBoxFuture, Promise};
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
        let mut ready = self.ready.borrow_mut();
        for sim in sims {
            let list = ready.entry(sim.profile_id.clone()).or_default();
            if !list.iter().any(|entry| entry.udid == sim.udid) {
                list.push(sim);
            }
        }
    }

    /// A ready simulator of the profile on the runtime, now the caller's; `None` when none.
    pub fn take(&self, profile_id: &str, runtime_id: &str) -> Option<PoolSim> {
        let mut ready = self.ready.borrow_mut();
        let list = ready.get_mut(profile_id)?;
        let at = list.iter().position(|sim| sim.runtime_id == runtime_id)?;
        Some(list.remove(at))
    }

    /// Ready simulators the pool no longer wants (a runtime that is not the newest any more, a profile turned off), now the caller's.
    pub fn surplus(&self, keep: impl Fn(&PoolSim) -> bool) -> Vec<PoolSim> {
        let all = std::mem::take(&mut *self.ready.borrow_mut());
        let mut out = Vec::new();
        let mut kept_by_profile = IndexMap::new();
        for (profile, list) in all {
            let (kept, dropped): (Vec<PoolSim>, Vec<PoolSim>) = list.into_iter().partition(&keep);
            out.extend(dropped);
            kept_by_profile.insert(profile, kept);
        }
        *self.ready.borrow_mut() = kept_by_profile;
        out
    }

    /// A lease boot is coming: abort a refill in progress so the boot slot frees now.
    pub fn preempt(&self) {
        let refilling = self.refilling.borrow().clone();
        if let Some(controller) = refilling {
            controller.abort_with(Error::new("preempted by a lease boot"));
        }
    }

    /// Forget refill failures (the host was prepared again).
    pub fn reset(&self) {
        self.failures.borrow_mut().clear();
        self.stopped.set(false);
    }

    /// Refill in the background if something is missing and the host is idle.
    pub fn kick(&self) {
        if self.running.borrow().is_some() || self.stopped.get() {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        let running = rt::spawn(async move {
            this.refill().await;
            *this.running.borrow_mut() = None;
        });
        if !running.is_settled() {
            *self.running.borrow_mut() = Some(running);
        }
    }

    /// Stop refilling (dispose, helpers stopped); ready simulators stay in the box for the next prepare.
    pub fn stop(&self) {
        self.stopped.set(true);
        self.preempt();
    }

    /// The profile to refill next: the first target below size that has not failed too often.
    pub fn next(&self) -> Option<String> {
        let targets = (self.deps.targets)();
        let (ready, failures) = (self.ready.borrow(), self.failures.borrow());
        targets.into_iter().find(|profile| {
            failures.get(profile).copied().unwrap_or(0) < MAX_REFILL_FAILURES && ready.get(profile).map_or(0, Vec::len) < self.deps.size
        })
    }
    async fn refill(self: &Rc<Self>) {
        loop {
            if self.stopped.get() || !(self.deps.idle)() {
                return;
            }
            let Some(profile) = self.next() else { return };
            let controller = AbortController::new();
            let signal = controller.signal();
            *self.refilling.borrow_mut() = Some(controller);
            let work = {
                let (this, profile, signal) = (self.clone(), profile.clone(), signal.clone());
                async move {
                    // A lease boot may have queued while this waited for the slot.
                    signal.throw_if_aborted()?;
                    // Made (even if a preempt came just too late): it is ready either way.
                    this.adopt([this.deps.ops.make(&profile, &signal).await?]);
                    this.failures.borrow_mut().shift_remove(&profile);
                    Ok(())
                }
            };
            let done = (self.deps.exclusive)(signal.clone(), Box::pin(work)).await;
            // Only this loop sets it, and one loop runs at a time.
            *self.refilling.borrow_mut() = None;
            if let Err(error) = done {
                if signal.aborted() {
                    return;
                }
                let failures = self.failures.borrow().get(&profile).copied().unwrap_or(0) + 1;
                self.failures.borrow_mut().insert(profile.clone(), failures);
                self.deps
                    .logger
                    .warn(&format!("[devices] making a pool simulator of {profile} failed ({failures}/{MAX_REFILL_FAILURES}) {}", error.message()));
            }
        }
    }
}

#[cfg(test)]
#[path = "sim_pool_test.rs"]
mod sim_pool_test;
