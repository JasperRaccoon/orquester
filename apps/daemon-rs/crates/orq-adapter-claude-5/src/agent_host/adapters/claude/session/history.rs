//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 2394-2646, 2963-2974): the thread as the provider holds it, and the rewind.
use super::ClaudeSession;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeResumeCursor;
use orq_agent_host_boxes_1::agent_host::adapter::RollbackTarget;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderThreadTurnSnapshot, ThreadSnapshot};
use rt::{Promise, Result};
use std::rc::Rc;

/// What a rewind restarts from ([`ClaudeSession::plan_rollback`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSessionRollback {
    /// The fork's; `None` when every turn went (a fresh session).
    pub cursor: Option<ClaudeResumeCursor>,
    /// The in-memory turns kept, for the restarted session's [`ClaudeSession::seed_turns`].
    pub retained_turns: Vec<ProviderThreadTurnSnapshot>,
}

impl ClaudeSession {
    /// The thread as the PROVIDER holds it (§4.1).
    ///
    /// A live session has its turns in memory. A **resumed** one does not: a resume replays nothing onto the message stream, so the in-memory turns
    /// are empty while the CLI holds the whole conversation. That case reads the native transcript out-of-band and groups it into turns, which is
    /// what `project_history` then turns into a timeline.
    ///
    /// Best-effort by construction: a transcript that cannot be read answers with an empty snapshot rather than failing the read.
    pub fn read_thread(self: &Rc<Self>) -> Promise<ThreadSnapshot> {
        todo!()
    }

    /// Compute the fork for a rollback of `num_turns` and answer the cursor the restarted session must use. Fails with the §4.5 refusal when the
    /// boundary cannot be established: refuse rather than guess.
    ///
    /// With a `target` the cut is resolved from its turn ID and `num_turns` is only compared against it; without one (a caller that predates
    /// `RollbackTarget`) the count decides.
    pub fn plan_rollback(self: &Rc<Self>, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<ClaudeSessionRollback>> {
        todo!()
    }

    /// Seed a restarted session with the turns a rollback kept.
    pub fn seed_turns(&self, turns: &[ProviderThreadTurnSnapshot]) {
        self.normalizer.turns.borrow_mut().extend_from_slice(turns);
    }
}
