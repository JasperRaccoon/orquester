//! Port of apps/daemon/src/agent-host/orchestration/ownership.ts
//!
//! Agent host: which threads this host may touch (spec 2026-11-01 P2.3 R15–R21, P2.5 I1/I2/I4).
//!
//! Every thread has exactly one writing host. A host knows two kinds of thread it does NOT own:
//!
//! - **foreign** at boot: the `{ "threadIds": string[] }` file the daemon names in `ORQUESTER_AGENT_HOST_FOREIGN_THREADS`, threads a retiring
//!   host still serves. They stay foreign until `POST /threads/:id/adopt` takes them in ([`ThreadOwnership::adopt`]).
//! - **released** while retiring: `POST /retire` keeps only the threads with live work (the owned set, [`ThreadOwnership::retire`]); every
//!   other thread, loaded or not, known or not, is foreign from then on, and each owned thread joins them once it is released at its first
//!   idle moment ([`ThreadOwnership::begin_release`]). `POST /unretire` takes them all back.
//!
//! A foreign thread is never folded, written, reconciled, swept, indexed, or given a provider session, and every request naming it answers
//! 409 `THREAD_NOT_OWNED` ([`ThreadOwnership::enter`]). A thread being released still counts as owned (I4: the session is closed BEFORE the
//! thread leaves the owned set), but a request that arrives meanwhile waits for the release, then answers as the release left it.
//!
//! Requests in flight are counted per thread ([`ThreadOwnership::enter`], [`ThreadOwnership::track`]): a thread with one is never released,
//! and its end is a moment the retiring host looks at the thread again ([`ThreadOwnership::on_settled`]).
use crate::agent_host::store::AgentThreadStore;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::ForkHandoffStore;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::LaunchConfigStore;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatErrorCode;
use rt::{Deferred, Promise, Result};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// P2.3 R15: the foreign-threads file, `{ "threadIds": string[] }`. Anything else fails: a host that cannot tell which threads another host
/// serves must not boot and guess.
pub fn parse_foreign_threads_file(raw: &str) -> Result<Vec<String>> {
    let _ = raw;
    todo!()
}

/// The 409 every route answers for a thread another host owns (P2.3 R16, R19).
pub fn thread_not_owned(thread_id: &str) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::ThreadNotOwned, format!("Thread '{thread_id}' belongs to another agent host."))
        .with_detail(json!({ "threadId": thread_id }))
}

/// The 409 a retiring host answers a thread creation with (P2.3 R18).
pub fn host_retiring() -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::HostRetiring, "This agent host is retiring and takes no new threads.")
}

/// Ends what [`ThreadOwnership::enter`] counted. Only the first call does anything.
pub type ThreadExit = Rc<dyn Fn()>;

/// [`ThreadOwnership::adopt`]'s finisher: opens the gate the thread's requests wait at.
pub type FinishAdoption = Box<dyn FnOnce()>;

/// [`ThreadOwnership::begin_release`]'s finisher: `true` makes the thread foreign, `false` keeps it owned (the release found live work).
pub type FinishRelease = Box<dyn FnOnce(bool)>;

/// [`ThreadOwnership::enter`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnterThreadOptions {
    /// A request that only READS a foreign thread (a fork of a parent another host serves) passes uncounted instead of failing.
    pub reads_foreign: bool,
}

/// [`create_thread_ownership`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadOwnershipInput {
    /// The threads another host serves at boot.
    pub foreign_thread_ids: Vec<String>,
}

/// Which threads this host owns, and what is in flight for each. Shared as `Rc<ThreadOwnership>`.
#[allow(dead_code)]
pub struct ThreadOwnership {
    /// Boot-foreign threads not adopted yet.
    foreign: RefCell<IndexSet<String>>,
    /// While retiring: the threads still owned. `None` while not retiring.
    owned: RefCell<Option<IndexSet<String>>>,
    /// A release or an adoption under way, per thread: requests wait for its finisher.
    releases: RefCell<IndexMap<String, Deferred<()>>>,
    counts: RefCell<IndexMap<String, i64>>,
    listeners: RefCell<Vec<Rc<dyn Fn(&str)>>>,
}

/// An ownership that owns every thread but the foreign ones named.
pub fn create_thread_ownership(input: ThreadOwnershipInput) -> Rc<ThreadOwnership> {
    Rc::new(ThreadOwnership {
        foreign: RefCell::new(input.foreign_thread_ids.into_iter().collect()),
        owned: RefCell::default(),
        releases: RefCell::default(),
        counts: RefCell::default(),
        listeners: RefCell::default(),
    })
}

impl ThreadOwnership {
    /// True between an accepted `/retire` and an `/unretire`.
    pub fn retiring(&self) -> bool {
        self.owned.borrow().is_some()
    }
    /// True while another host may be serving threads beside this one: this host retires, or it booted with foreign threads it has not
    /// adopted yet. Shared files then need a merge, not an overwrite (the receipts ring).
    pub fn shared(&self) -> bool {
        self.retiring() || !self.foreign.borrow().is_empty()
    }
    /// Owned by another host: boot-foreign and not adopted, or (retiring) released.
    pub fn is_foreign(&self, thread_id: &str) -> bool {
        self.foreign.borrow().contains(thread_id) || self.owned.borrow().as_ref().is_some_and(|owned| !owned.contains(thread_id))
    }
    /// While retiring: the threads this host still owns, releasing ones included, sorted. Else `None`.
    pub fn owned_thread_ids(&self) -> Option<Vec<String>> {
        todo!()
    }
    /// R17: take a foreign thread in, owned at once (the adoption's own reconcile writes it), while requests for it wait for the returned
    /// finisher. `None` when it was not foreign (nothing to do). Fails with [`host_retiring`] on a retiring host: only the primary adopts.
    pub fn adopt(self: &Rc<Self>, thread_id: &str) -> Result<Option<FinishAdoption>> {
        let _ = thread_id;
        todo!()
    }
    /// R18: retire, keeping `owned`, and answer the owned set, sorted. Repeatable: a second call keeps the current owned set.
    pub fn retire(&self, owned: impl IntoIterator<Item = String>) -> Vec<String> {
        let _ = owned.into_iter();
        todo!()
    }
    /// R21: stop retiring; every released thread is owned again (the boot-foreign ones stay foreign).
    pub fn unretire(&self) {
        *self.owned.borrow_mut() = None;
    }
    /// R19: start releasing an owned thread, when nothing is in flight for it. `None` when the thread cannot be released now (not retiring,
    /// not owned, already releasing, a request in flight). Requests arriving meanwhile wait for the finisher.
    pub fn begin_release(self: &Rc<Self>, thread_id: &str) -> Option<FinishRelease> {
        let _ = thread_id;
        todo!()
    }
    /// True while the finisher of [`Self::begin_release`] (or of [`Self::adopt`]) has not run for the thread.
    pub fn releasing(&self, thread_id: &str) -> bool {
        self.releases.borrow().contains_key(thread_id)
    }
    /// The gate of one request for a thread: waits out a release or an adoption in flight, then fails with [`thread_not_owned`] for a foreign
    /// thread, else counts the request in flight until the returned exit runs. With nothing to wait for, the request is already counted when
    /// this returns.
    pub fn enter(self: &Rc<Self>, thread_id: &str, options: EnterThreadOptions) -> Promise<Result<ThreadExit>> {
        let _ = (thread_id, options);
        todo!()
    }
    /// Count internal work (an effect) for an owned thread while `work` runs; answers what it answers.
    pub fn track<T: Clone + 'static>(self: &Rc<Self>, thread_id: &str, work: Promise<T>) -> Promise<T> {
        let _ = (thread_id, work);
        todo!()
    }
    /// Requests and tracked work in flight for the thread.
    pub fn in_flight(&self, thread_id: &str) -> i64 {
        self.counts.borrow().get(thread_id).copied().unwrap_or(0)
    }
    /// Every thread with a request or tracked work in flight.
    pub fn in_flight_thread_ids(&self) -> Vec<String> {
        self.counts.borrow().keys().cloned().collect()
    }
    /// Told whenever a thread's last request or tracked work ends. For the ownership's life: a listener that would keep its owner alive holds
    /// a `Weak`.
    pub fn on_settled(&self, listener: impl Fn(&str) + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }
}

/// A store [`guard_thread_writes`] wraps. TS wraps any object in a `Proxy` over a table of its writing methods; here each trait has its own
/// wrapper, which passes reads through and refuses these writes:
///
/// - the thread store: `append`, `save_fold_snapshot`, `save_head`, `upsert_session_binding`, `put_receipt`, `put_attachment`,
///   `prune_attachments` (when it names a thread), `delete_thread`, `copy_pages` (by the thread copied INTO), and `log_raw_frame`, which is
///   dropped rather than refused (a diagnostic, never awaited);
/// - `launch.json` and `fork-handoff.json`: `save`.
pub trait GuardThreadWrites {
    /// `self` behind the guard.
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self>;
}
impl GuardThreadWrites for dyn AgentThreadStore {
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self> {
        let _ = ownership;
        todo!()
    }
}
impl GuardThreadWrites for dyn LaunchConfigStore {
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self> {
        let _ = ownership;
        todo!()
    }
}
impl GuardThreadWrites for dyn ForkHandoffStore {
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self> {
        let _ = ownership;
        todo!()
    }
}

/// I1 (spec 2026-11-01 P2.5) at the one place every thread write passes: the store, wrapped so a write naming a thread this host does not own
/// never reaches its files, whatever path asked for it (a timer that still holds a released runtime, a late adapter row, a route), and
/// fails with [`thread_not_owned`]. Reads pass through untouched. A thread being released is still owned, so its last rows land.
pub fn guard_thread_writes<S: GuardThreadWrites + ?Sized>(store: Rc<S>, ownership: Rc<ThreadOwnership>) -> Rc<S> {
    store.guarded(ownership)
}
