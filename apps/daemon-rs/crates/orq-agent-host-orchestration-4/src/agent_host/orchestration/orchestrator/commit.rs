//! The one write path, and what a thread's head, session state, goal and binding read as (orchestrator.ts 1502–1974).
use super::state::*;
use super::*;
use orq_agent_host_1::agent_host::services::AppendResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, HistoryImportProgress, ProviderSessionBindingPatch, ThreadActivityTone, ThreadSessionState,
};
use serde_json::Map;

/// What [`Core::append_activity`] makes a row of.
#[derive(Clone, Debug, Default)]
pub(crate) struct ActivityInput {
    /// `None`: a fresh event id.
    pub id: Option<String>,
    pub kind: String,
    pub summary: String,
    pub detail: Option<String>,
    /// `None`: `error`.
    pub tone: Option<ThreadActivityTone>,
    /// Absent or null alike: the session's active turn, else none (TS's `??`).
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    /// Spread over `detail` and `requestId`.
    pub payload: Option<Map<String, Value>>,
}

/// [`Core::persist_session`]'s options.
#[derive(Clone, Debug, Default)]
pub(crate) struct PersistSessionOptions {
    pub occurred_at: Option<String>,
    /// Write the row even when the state is the one the thread has.
    pub force: bool,
}

impl Core {
    /// The projected head with the head-only state merged on; `None` before `thread.created`.
    pub(crate) fn head_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<Rc<ThreadHead>> {
        todo!()
    }

    /// The head-only state, merged onto a projected head (§3.3, goals §5.5, §5.7, a fork's strategy), so every head rewrite, whoever triggers it,
    /// carries it. The same `Rc` when there is none.
    pub(crate) fn with_head_only_state(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>) -> Rc<ThreadHead> {
        todo!()
    }

    /// [`Self::head_of`], or `THREAD_NOT_FOUND`; `COMMAND_REJECTED` with the parse message for a thread whose log could not be read (§5.1).
    pub(crate) fn require_head(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<Rc<ThreadHead>> {
        todo!()
    }

    /// Tells every subscriber, in order.
    pub(crate) fn publish(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, events: &[Rc<DomainEvent>]) {
        todo!()
    }

    /// Tell the thread's streams where its history replay stands, so a resumed tab shows a loading screen rather than an empty thread. `done` ends it.
    pub(crate) fn report_history_import(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, progress: HistoryImportProgress) {
        todo!()
    }

    /// Rewrite `meta.json`. A failure is logged.
    pub(crate) async fn save_head_now(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        todo!()
    }

    /// The one write path. Events, their projection and (when given) the receipt land in one step, and nothing is published until they have. Runs on the
    /// thread's command queue: every caller is on it already, or is the only writer.
    pub(crate) async fn commit(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        events: Vec<AppendableDomainEvent>,
        receipt: Option<CommitReceipt>,
    ) -> Result<AppendResult> {
        todo!()
    }

    /// C: hand the index what just landed, with the byte positions the store wrote it at. Strictly after the append returned (the index may lag the log
    /// after a crash, never lead it) and never allowed to fail the command whose events are already on disk.
    pub(crate) fn observe_index(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, result: &AppendResult) {
        todo!()
    }

    /// Append outside a command (ingestion, provider failures, reconcile), on the command queue. Answers the thread's `seq`.
    pub(crate) fn append(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, events: Vec<AppendableDomainEvent>) -> Promise<Result<i64>> {
        todo!()
    }

    /// One activity row the host writes itself.
    pub(crate) fn append_activity(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, input: ActivityInput) -> Promise<Result<()>> {
        todo!()
    }

    /// §5.1: between a `/turn` command and the provider's first `turn.started` the turn exists as a **pending row**, which is adopted when the id
    /// arrives, never settled. A `ready` published in that window would settle it, so every writer's `ready` reads `starting` there.
    pub(crate) fn coerce_session_for_pending_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, session: ThreadSessionState) -> ThreadSessionState {
        todo!()
    }

    /// Append `thread.session-set`, unless it would say what the thread already has.
    pub(crate) async fn persist_session(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        session: ThreadSessionState,
        options: PersistSessionOptions,
    ) -> Result<()> {
        todo!()
    }

    /// The head's session state; `idle` with no turn before there is a head.
    pub(crate) fn current_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> ThreadSessionState {
        todo!()
    }

    /// The provider continues the thread's active goal by itself.
    pub(crate) fn goal_continues(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        todo!()
    }

    /// The thread has a provider session a goal could continue in.
    pub(crate) fn session_is_live(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        todo!()
    }

    /// Goals §5.7: the thread's goal is held for a deploy and may go on.
    pub(crate) fn goal_held(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        todo!()
    }

    /// The held goal's status still allows a resume (it has not ended, blocked or hit a limit).
    pub(crate) fn held_goal_may_go_on(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        todo!()
    }

    /// A paused goal set going again moments ago, whose provider has not said so yet ([`ThreadRuntime::goal_resumed_at`]).
    pub(crate) fn goal_just_resumed(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        todo!()
    }

    /// The goal's next turn is on its way: what `continuing` says on the summary, and what keeps a deploy waiting.
    pub(crate) fn goal_continuing_now(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, adapter: Option<&Rc<dyn AgentAdapter>>) -> bool {
        todo!()
    }

    /// The latest idle point a provider continues a goal from (epoch ms).
    pub(crate) fn last_continuation_point(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<i64> {
        todo!()
    }

    /// When the latest turn settled (epoch ms).
    pub(crate) fn last_turn_settled_at(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<i64> {
        todo!()
    }

    /// The ONE way this process writes the binding. Field-wise by construction: whatever the patch omits is left as it was persisted, so a caller that
    /// knows nothing about the cursor cannot erase it. Never fails: a binding that cannot be written costs at worst one resume.
    pub(crate) fn upsert_binding(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, patch: ProviderSessionBindingPatch) -> Promise<()> {
        todo!()
    }

    /// The cursor to resume from: the binding's, else the head's. A binding that says "no cursor" and one that has not learned one yet read alike, which
    /// is why nothing here ever writes a null cursor.
    pub(crate) fn persisted_resume_cursor(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Option<Value> {
        todo!()
    }
}

/// Two session states the timeline cannot tell apart.
pub(crate) fn session_state_equals(left: &ThreadSessionState, right: &ThreadSessionState) -> bool {
    todo!()
}
