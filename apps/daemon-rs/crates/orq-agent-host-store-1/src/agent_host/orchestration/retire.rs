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
use rt::{LocalBoxFuture, Promise, Result};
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
#[allow(dead_code)]
pub struct Retirement {
    seams: RetireSeams,
    /// Every release running.
    in_flight: RefCell<Vec<Promise<()>>>,
    backstop: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
}

/// The policy, listening to `seams.ownership` from here on (through a `Weak`).
pub fn create_retirement(seams: RetireSeams) -> Rc<Retirement> {
    let _ = seams;
    todo!()
}

impl Retirement {
    /// R18: answers the threads kept. Repeatable: a second call answers the current owned set.
    pub fn retire(self: &Rc<Self>) -> Promise<Vec<String>> {
        todo!()
    }
    /// R21: the released threads are owned again. Answers nothing new to release.
    pub fn unretire(&self) {
        todo!()
    }
    /// Look at one thread again (an event, an effect's end). Cheap when not retiring.
    pub fn poke(self: &Rc<Self>, thread_id: &str) {
        let _ = thread_id;
        todo!()
    }
    /// Every release in flight, settled (§9: tests and the stop wait on this, never a timer).
    pub async fn drain(&self) {
        todo!()
    }
    /// Every owned thread looked at once more, then [`Self::drain`]: the orchestrator's drain ends here, so a release that an effect's end
    /// owes is never left for a microtask after it.
    pub async fn settle(self: &Rc<Self>) {
        todo!()
    }
    /// The host stops: nothing more is released.
    pub fn stop(&self) {
        todo!()
    }
}
