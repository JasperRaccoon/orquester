//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 1568-1769, 2356-2392): the one teardown and the host's stop.
use super::ClaudeSession;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderSessionStatus, RuntimeSessionExitKind, RuntimeTurnState};
use rt::Promise;
use std::rc::Rc;

/// [`ClaudeSession::teardown`]'s argument.
#[derive(Clone, Debug)]
pub struct ClaudeTeardownInput {
    pub reason: String,
    /// `Stopped` or `Error`.
    pub status: ProviderSessionStatus,
    pub exit_kind: RuntimeSessionExitKind,
    pub recoverable: bool,
    /// How an open turn ends: `Interrupted` (the default) or `Failed`.
    pub turn_state: Option<RuntimeTurnState>,
    /// `reason` when absent.
    pub turn_error: Option<String>,
    /// `Some(false)`: no `session.exited`.
    pub emit_exit: Option<bool>,
}

impl ClaudeSession {
    /// §3.1: a dead child never leaves a running turn. Pending requests are settled **before** the process is signalled (§4.1 "settle before
    /// interrupt"), then every live task is closed `stopped`, then the turn is settled, and `session.exited` is the very last event.
    ///
    /// ONE teardown per session, and every caller waits for all of it: a second call joins the first. Teardown awaits the goal reads in flight
    /// (goals §6.1.4), so between `closed` and `session.exited` there is time, and a replacement session started in that gap had the old
    /// `session.exited` land after its own events (the host unbound a live thread on it) and the old `on_closed` overwrite the new start record.
    /// [`Self::until_closed`] is how the adapter waits the gap out before it starts anything.
    pub fn teardown(self: &Rc<Self>, input: ClaudeTeardownInput) -> Promise<()> {
        todo!()
    }

    /// Settles once this session has fully exited (`session.exited` emitted and `on_closed` run), or at once for a session that is not closing.
    /// Nothing may start this thread's next session before it does.
    pub fn until_closed(&self) -> Promise<()> {
        self.teardown_done.borrow().clone().unwrap_or_else(|| Promise::resolved(()))
    }

    /// A host-initiated stop: the process really does go away. On a session already closing (its stream ended, a watchdog fired, another stop) it
    /// waits for that teardown instead: "stopped" means FULLY exited, because the caller may be about to start this thread's next session.
    /// `reason`: `Session stopped.` when absent.
    pub fn stop(self: &Rc<Self>, reason: Option<&str>) -> Promise<()> {
        todo!()
    }
}
