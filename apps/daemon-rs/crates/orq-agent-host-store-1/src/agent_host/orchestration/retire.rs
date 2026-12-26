//! Port of apps/daemon/src/agent-host/orchestration/retire.ts
//!
//! Agent host: retiring (spec 2026-11-01 P2.3 R18, R19, R21; P2.5 I1, I2, I4).
//!
//! When the host's code changed, the daemon retires this host instead of stopping it: `POST /retire` keeps only the threads with live work,
//! releases every other one, and from then on releases each kept thread at its first idle moment; a new host serves everything else and
//! adopts each released thread. The policy lives here; the orchestrator supplies the mechanics ([`RetireSeams`]): what live work a thread
//! has, how a continuing goal is held, and the release itself.
//!
//! - **The owned set** (R18) is every loaded thread with live work (an active turn, live background work, a pending wake, a continuing goal
//!   not held yet) and every thread a request or an effect is in flight for. Every other loaded thread is released before `/retire`
//!   answers; an unloaded thread has nothing in memory, so it is foreign at once.
//! - **Release on idle** (R19): the end of a request, of an effect, and every event of a thread look at it again ([`Retirement::poke`]); a
//!   backstop timer does too, for live work that ends with no event. A continuing goal is HELD first (paused between its turns, marked for
//!   the adopting host, goals §5.7), and its thread then releases once its turn is over.
//! - **One writer** (I1, I4): a release runs with the thread marked `releasing`, so a request that arrives meanwhile waits and then answers
//!   409 `THREAD_NOT_OWNED`; the provider session is closed and the last rows written BEFORE the thread leaves the owned set, which is what
//!   the daemon's adoption waits for (I2).
use super::ownership::ThreadOwnership;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result, time};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

rt::string_enum! {
    /// What keeps a thread owned while the host retires.
    pub enum RetireLiveWork { Turn = "turn", Background = "background", Wake = "wake", Goal = "goal", Busy = "busy" }
}

/// How often a retiring host looks at its owned threads with no event to prompt it: live work can end silently (a background task's liveness
/// TTL, a goal's continuation grace).
pub const RETIRE_RELEASE_BACKSTOP_MS: i64 = 15_000;

/// The mechanics the orchestrator supplies.
#[derive(Clone)]
pub struct RetireSeams {
    pub ownership: Rc<ThreadOwnership>,
    pub logger: Rc<dyn AdapterLogger>,
    /// Threads with a runtime in memory, or one loading.
    pub loaded_thread_ids: Rc<dyn Fn() -> Vec<String>>,
    /// The live work of a thread (`None`: idle, or not loaded).
    pub live_work: Rc<dyn Fn(&str) -> Option<RetireLiveWork>>,
    /// A kept thread whose goal continues: hold it (pause it between its turns, marked for the next host). Called for every kept thread; a
    /// no-op for one without such a goal. Fire and forget; a hold that does not land is tried again at the thread's next look.
    pub hold_goal: Rc<dyn Fn(&str)>,
    /// Release one thread: close its provider session (cursor kept), write its last rows, drop it from memory. Runs between
    /// [`ThreadOwnership::begin_release`] and its finisher; answers false (nothing released) when live work appeared meanwhile.
    pub release: Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<bool>>>,
    /// Told once a thread left the owned set: its open streams end (clients re-read elsewhere).
    pub on_released: Option<Rc<dyn Fn(&str)>>,
    /// The host stopped retiring: what a retirement held for the next host is let go of here.
    pub on_unretired: Option<Rc<dyn Fn()>>,
}

/// The retirement policy over its seams. Shared as `Rc<Retirement>`.
pub struct Retirement {
    seams: RetireSeams,
    /// Every release running.
    in_flight: RefCell<Vec<Promise<()>>>,
    backstop: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
}

/// The policy, listening to `seams.ownership` from here on (through a `Weak`).
pub fn create_retirement(seams: RetireSeams) -> Rc<Retirement> {
    let ownership = seams.ownership.clone();
    let retirement =
        Rc::new(Retirement { seams, in_flight: RefCell::default(), backstop: RefCell::default(), stopped: Cell::new(false) });
    let policy = Rc::downgrade(&retirement);
    ownership.on_settled(move |thread_id| {
        if let Some(policy) = policy.upgrade() {
            policy.poke(thread_id);
        }
    });
    retirement
}

impl Retirement {
    /// R18: answers the threads kept. Repeatable: a second call answers the current owned set.
    pub fn retire(self: &Rc<Self>) -> Promise<Vec<String>> {
        let policy = self.clone();
        rt::spawn(async move {
            let ownership = &policy.seams.ownership;
            if ownership.retiring() {
                return ownership.owned_thread_ids().unwrap_or_default();
            }
            // Everything loaded starts owned, an idle one too, until its release below has closed its session and written its last rows (a
            // thread that is foreign may not be written at all). Every thread a request is in flight for stays owned: its request finishes
            // here.
            let mut kept = (policy.seams.loaded_thread_ids)();
            kept.extend(ownership.in_flight_thread_ids());
            ownership.retire(kept);
            policy.seams.logger.info("agent-host: retiring; threads with live work stay until they are idle", None);
            let mut releases = Vec::new();
            for thread_id in ownership.owned_thread_ids().unwrap_or_default() {
                if ownership.in_flight(&thread_id) > 0 || policy.held_by_live_work(&thread_id) {
                    continue;
                }
                releases.extend(policy.start_release(&thread_id));
            }
            for release in releases {
                release.await;
            }
            if !policy.stopped.get() && ownership.owned_thread_ids().is_some_and(|owned| !owned.is_empty()) {
                let weak = Rc::downgrade(&policy);
                let look_again = move || {
                    if let Some(policy) = weak.upgrade() {
                        policy.poke_all();
                    }
                };
                policy.backstop.replace(Some(time::set_interval(RETIRE_RELEASE_BACKSTOP_MS, look_again).unref()));
            }
            ownership.owned_thread_ids().unwrap_or_default()
        })
    }
    /// R21: the released threads are owned again. Answers nothing new to release.
    pub fn unretire(&self) {
        self.clear_backstop();
        if !self.seams.ownership.retiring() {
            return;
        }
        self.seams.ownership.unretire();
        self.seams.logger.info("agent-host: no longer retiring; every thread is served here again", None);
        if let Some(on_unretired) = &self.seams.on_unretired {
            on_unretired();
        }
    }
    /// Look at one thread again (an event, an effect's end). Cheap when not retiring.
    pub fn poke(self: &Rc<Self>, thread_id: &str) {
        let ownership = &self.seams.ownership;
        if self.stopped.get() || !ownership.retiring() || ownership.is_foreign(thread_id) || ownership.releasing(thread_id) {
            return;
        }
        if ownership.in_flight(thread_id) > 0 || self.held_by_live_work(thread_id) {
            return;
        }
        if let Some(release) = self.start_release(thread_id) {
            release.detach();
        }
    }
    /// Every release in flight, settled (§9: tests and the stop wait on this, never a timer).
    pub async fn drain(&self) {
        loop {
            let running = self.in_flight.borrow().clone();
            if running.is_empty() {
                return;
            }
            for release in running {
                release.await;
            }
            self.in_flight.borrow_mut().retain(|release| !release.is_settled());
        }
    }
    /// Every owned thread looked at once more, then [`Self::drain`]: the orchestrator's drain ends here, so a release that an effect's end
    /// owes is never left for a microtask after it.
    pub async fn settle(self: &Rc<Self>) {
        self.poke_all();
        self.drain().await;
    }
    /// The host stops: nothing more is released.
    pub fn stop(&self) {
        self.stopped.set(true);
        self.clear_backstop();
    }

    /// Whether live work keeps the thread here. A continuing goal is held at once, its turn running or not: the pause stops only its NEXT
    /// turn, so the thread is idle at the end of this one.
    fn held_by_live_work(&self, thread_id: &str) -> bool {
        let work = (self.seams.live_work)(thread_id);
        if work.is_some_and(|work| work != RetireLiveWork::Busy) {
            (self.seams.hold_goal)(thread_id);
        }
        work.is_some()
    }

    fn start_release(self: &Rc<Self>, thread_id: &str) -> Option<Promise<()>> {
        let finish = self.seams.ownership.begin_release(thread_id)?;
        let (policy, id) = (self.clone(), thread_id.to_owned());
        let run = rt::spawn(async move {
            let Retirement { seams, .. } = &*policy;
            let released = match (seams.release)(id.clone()).await {
                Ok(released) => released,
                Err(error) => {
                    seams.logger.warn(&format!("agent-host: could not release {id}; it stays on this host"), Some((&error).into()));
                    false
                }
            };
            finish(released);
            if released {
                seams.logger.info("agent-host: released a thread to the next host", Some(json!({ "threadId": id }).into()));
                if let Some(on_released) = &seams.on_released {
                    on_released(&id);
                }
                if seams.ownership.owned_thread_ids().is_some_and(|owned| owned.is_empty()) {
                    policy.clear_backstop();
                }
            }
        });
        self.in_flight.borrow_mut().push(run.clone());
        let (policy, ran) = (self.clone(), run.clone());
        rt::spawn(async move {
            ran.clone().await;
            policy.in_flight.borrow_mut().retain(|release| !release.ptr_eq(&ran));
        })
        .detach();
        Some(run)
    }

    fn poke_all(self: &Rc<Self>) {
        for thread_id in self.seams.ownership.owned_thread_ids().unwrap_or_default() {
            self.poke(&thread_id);
        }
    }

    fn clear_backstop(&self) {
        if let Some(timer) = self.backstop.take() {
            timer.clear();
        }
    }
}
