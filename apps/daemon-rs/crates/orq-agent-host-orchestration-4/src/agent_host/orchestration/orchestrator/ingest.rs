//! What comes out of the adapters: the event consumption, ingestion's sink, the checkpoints on the runtime turn boundary and the provider-thread owners
//! (orchestrator.ts 6960–7341).
use super::state::*;
use super::*;
use orq_agent_host_1::agent_host::services::CaptureResult;

/// [`Core::capture_baseline`]'s input.
#[derive(Clone, Debug, Default)]
pub(crate) struct BaselineInput {
    /// The turn it precedes, when it has an id.
    pub turn_id: Option<String>,
    /// The baseline's own count: the ordinal of the turn it precedes, minus one (§5.5). `None`: the service derives it from the checkpoints.
    pub turn_count: Option<i64>,
}

impl Core {
    /// One activity per capture: `checkpoint.captured` when the ref landed clean, `checkpoint.capture.failed` when the capture failed **or** only the diff
    /// summary was unavailable. Never fails the turn (§5.4).
    pub(crate) async fn append_capture_outcome(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        result: &CaptureResult,
        turn_id: Option<&str>,
    ) -> Result<()> {
        todo!()
    }

    /// A turn's 1-based position among the thread's started turns (§5.5).
    pub(crate) fn turn_ordinal_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<&str>) -> Option<i64> {
        todo!()
    }

    /// The dispatch-time baseline's count (§5.4, §5.5): how many turns have started so far. A steer joins the RUNNING turn rather than starting one, so its
    /// baseline is that turn's own, already captured.
    pub(crate) fn dispatch_baseline_turn_count(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> i64 {
        todo!()
    }

    /// Awaitable on purpose (§5.4, R5 #6): the baseline must be "the tree as it was before the turn", so the `/turn` dispatch path waits for it. The
    /// `turn.started` call site stays fire-and-forget: by then it is only the idempotent backstop. A failure is logged.
    pub(crate) fn capture_baseline(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, input: BaselineInput) -> Promise<()> {
        todo!()
    }

    /// `turn_count` is the completing turn's ordinal (§5.5), read when the turn ended, not when the capture queue gets to it, by which time a revert may
    /// have truncated the row. `None`: the service falls back to a placeholder's count and then to its own derivation.
    pub(crate) fn capture_turn_end(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<&str>, turn_count: Option<i64>) {
        todo!()
    }

    pub(crate) fn consume(self: &Rc<Self>, adapter: Rc<dyn AgentAdapter>) -> Promise<()> {

        todo!()
    }

    /// The thread that currently owns a provider conversation, if any is live.
    pub(crate) fn owner_of_provider_thread(self: &Rc<Self>, provider_thread_id: &str) -> Option<String> {
        todo!()
    }

    pub(crate) fn release_provider_threads(self: &Rc<Self>, thread_id: &str) {

        todo!()
    }

    /// Claude refreshes its cursor mid-turn; keep the bound copy current, and the binding with it. The bound copy is process state and dies with the host;
    /// the binding is the only thing the next one can read.
    pub(crate) fn track_session_cursor(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, event: &RuntimeEvent) {
        todo!()
    }

    /// A turn ending is the other moment a provider's native boundary moves, and for a turn the host did not dispatch there is no `send_turn` result to
    /// record it from. Read the adapter's live session and save the cursor before anything can checkpoint the turn.
    pub(crate) fn persist_cursor_at_turn_end(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        todo!()
    }

    pub(crate) fn ingestion_sink(self: &Rc<Self>, thread_id: &str, events: Vec<AppendableDomainEvent>) -> Promise<Result<()>> {

        todo!()
    }
}
