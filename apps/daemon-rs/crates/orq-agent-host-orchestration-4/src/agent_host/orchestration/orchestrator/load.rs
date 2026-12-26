//! The readiness gate and the thread runtimes: loaded once, off `state.json` plus the log's tail or off the whole log, and snapshotted
//! (orchestrator.ts 1161–1500, 9835–9899).
use super::state::*;
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ProviderSessionBinding, ThreadFoldState};

/// [`Core::fold_from_disk`]'s answer.
pub(crate) struct FoldedThread {
    pub state: ThreadFoldState,
    pub derived: LogDerived,
    /// Events folded here: on top of the snapshot, or all of them.
    pub folded: i64,
    /// Byte length of the log the state covers; `None` when it is not known.
    pub log_bytes: Option<i64>,
    pub truncated: bool,
}

/// [`Core::load_usable_snapshot`]'s answer.
pub(crate) struct UsableSnapshot {
    pub state: ThreadFoldState,
    pub seq: i64,
    pub log_bytes: i64,
    pub derived: LogDerived,
}

/// [`Core::read_foreign_thread`]'s answer.
pub(crate) struct ForeignThread {
    pub loaded: FoldedThread,
    pub head: Option<ThreadHead>,
    pub binding: Option<ProviderSessionBinding>,
}

impl Core {
    /// TS's `whenReady`. Once the gate is open `task` runs at once; before, tasks queue and run in arrival order, one at a time, once it opens; a gate
    /// that failed answers each with its error rather than hanging (§3.1).
    pub(crate) fn when_ready<T, F>(self: &Rc<Self>, task: impl FnOnce() -> F + 'static) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static {
        todo!()
    }

    /// Opens the gate, then starts the goal resumes the reconcile collected (goals §5.5): after readiness, never on it.
    pub(crate) fn open_gate(self: &Rc<Self>) {
        todo!()
    }

    /// The adapter registered under the id; fails with "No adapter registered for '…'.".
    pub(crate) fn adapter_for(self: &Rc<Self>, adapter_id: AgentAdapterId) -> Result<Rc<dyn AgentAdapter>> {
        todo!()
    }

    /// One runtime per thread, even under concurrent first touches: the in-flight load is memoised before its first wait. Two runtimes would drop the
    /// first one's subscribers and let two `commit`s interleave. A foreign thread fails with `THREAD_NOT_OWNED`. The boot-time settle a thread was
    /// spared runs before the runtime is published, and a thread deleted while it loaded is not published at all.
    pub(crate) fn load_runtime(self: &Rc<Self>, thread_id: &str) -> Promise<Result<Rc<ThreadRuntime>>> {
        todo!()
    }

    /// One thread's fold state, off disk: `state.json` plus the log's tail when the snapshot still matches the log, the whole log otherwise (design
    /// 2026-09-23, A2). The log is the only authority. Either way the fold yields to the event loop every 500 events.
    pub(crate) async fn fold_from_disk(self: &Rc<Self>, thread_id: &str) -> Result<FoldedThread> {
        todo!()
    }

    /// `state.json`, validated beyond what the store checks: the state must deserialize field-wise, be this thread's, sit at the file's own `seq`, and
    /// carry the orchestrator's `extras`. Anything else is a cache miss, never an error: the log is folded instead.
    pub(crate) async fn load_usable_snapshot(self: &Rc<Self>, thread_id: &str) -> Option<UsableSnapshot> {
        todo!()
    }

    /// Write `state.json` for the runtime as it stands, off the command path: fire-and-forget on the store's own per-thread queue, a failure logged and
    /// nothing else. `log_bytes` must be the log's length right after the last event the state holds.
    pub(crate) fn write_fold_snapshot(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, log_bytes: i64) {
        todo!()
    }

    /// Host updates (spec 2026-11-01 P2.3 R16): another host's thread, read in place through the store's write-free read. For a read that creates a
    /// thread here (a fork of a parent a retiring host still serves); the view is never published and never written.
    pub(crate) async fn read_foreign_thread(self: &Rc<Self>, thread_id: &str) -> Result<ForeignThread> {
        todo!()
    }

    /// A runtime built from disk, not published. `read_only`: another host's thread ([`Self::read_foreign_thread`]).
    pub(crate) async fn build_runtime(self: &Rc<Self>, thread_id: &str, read_only: bool) -> Result<Rc<ThreadRuntime>> {
        todo!()
    }
}

/// `reverted_to` and `title_manual` after `events`, exactly as the whole log gives them.
pub(crate) fn advance_log_derived(from: LogDerived, events: &[Rc<DomainEvent>]) -> LogDerived {
    todo!()
}

/// A fold snapshot's `extras`; `None` when they are not this orchestrator's.
pub(crate) fn parse_log_derived(extras: Option<&Value>) -> Option<LogDerived> {
    todo!()
}
