//! Effects: provider work, serialised per thread after the command's receipt landed (orchestrator.ts 2822–3635).
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_agent_host_boxes_1::agent_host::adapter::{ApprovalResponseOptions, GoalCommandOptions, HostGoalCommand, RollbackTarget};
use orq_agent_host_orchestration_2::agent_host::orchestration::turn_watchdog::TurnWatchdog;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, AttachmentRef, UserInputQuestion};
use orq_config_3::config_pkg::ForkHandoffRecord;
use serde_json::Map;

/// By question id: the files an answer carries.
pub(crate) type AttachmentsByQuestionId = IndexMap<String, Vec<AttachmentRef>>;

impl Core {
    /// The thread's stall watchdog, made on first use. Its closures hold a `Weak` of the core and of the runtime.
    pub(crate) fn watchdog_for(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Rc<TurnWatchdog> {
        todo!()
    }

    /// Run `task` on the thread's effect queue, counted in flight (P2.3 R19). Dropped for a runtime this host no longer serves; a failure is logged.
    pub(crate) fn run_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, task: EffectTask) -> Promise<()> {
        todo!()
    }

    /// Host updates (P2.5 I1, I4): this runtime is the one this host serves the thread with: still published, the thread owned. Every provider start
    /// checks it, so no stale runtime can ever start a CLI beside the one another host resumed.
    pub(crate) fn serves_runtime(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        todo!()
    }

    /// A transcript-handoff fork's record, read once per runtime ([`ThreadRuntime::fork_handoff`]).
    pub(crate) async fn fork_handoff_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Result<Option<ForkHandoffRecord>> {
        todo!()
    }

    /// Keep the handoff record (delivered or owed again) in memory and on disk. A failed write is logged.
    pub(crate) async fn save_fork_handoff(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, record: ForkHandoffRecord) {
        todo!()
    }

    /// The conversation a transcript-handoff fork still owes its provider: not yet delivered, or delivered by a turn that FAILED (the provider may never
    /// have taken it in).
    pub(crate) async fn pending_fork_handoff(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Result<Option<String>> {
        todo!()
    }

    /// A rewind dropped the turn that carried the handoff: the provider no longer has it.
    pub(crate) async fn rearm_rewound_fork_handoff(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        dropped_turn_ids: &IndexSet<String>,
    ) -> Result<()> {
        todo!()
    }

    /// `/turn`: the baseline, the session, the handoff, the send. A refusal becomes a timeline row and settles the pending turn.
    pub(crate) async fn send_turn_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn: QueuedTurn) -> Result<()> {
        todo!()
    }

    /// The messages queued behind a compaction are not sent; one row says why.
    pub(crate) async fn cancel_queued_turns(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, detail: &str) -> Result<()> {
        todo!()
    }

    /// Send what queued behind the compaction, in order.
    pub(crate) async fn drain_queued_turns(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }

    /// `/compact`, then the messages that queued behind it.
    pub(crate) async fn compact_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, message_id: String) -> Result<()> {
        todo!()
    }

    /// `/goal …` through the provider's goal command; its words, or its failure, become a row.
    pub(crate) async fn goal_command_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        command: HostGoalCommand,
        goal_options: GoalCommandOptions,
    ) -> Result<()> {
        todo!()
    }

    /// Goals §5.6: pause a goal the provider would continue after the Stop.
    pub(crate) async fn pause_continuing_goal(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        resume_in_flight: bool,
    ) -> Result<()> {
        todo!()
    }

    /// The adapter has a goal command and the thread an active goal it continues.
    pub(crate) fn goal_pause_applies(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: &Rc<dyn AgentAdapter>) -> bool {
        todo!()
    }

    /// No message of the user opened this turn.
    pub(crate) fn is_provider_initiated_turn(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: &str) -> bool {
        todo!()
    }

    /// Tell the session tools, then the adapter, that the turn is interrupted, inside its deadline.
    pub(crate) async fn interrupt_turn_now(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        turn_id: Option<&str>,
    ) -> Result<()> {
        todo!()
    }

    /// Stop a continuing goal: paused first, then the turn it runs interrupted, so no next one starts in between.
    pub(crate) async fn stop_continuing_goal(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        adapter: &Rc<dyn AgentAdapter>,
        turn_id: Option<&str>,
        resume_in_flight: bool,
    ) -> Result<()> {
        todo!()
    }

    /// `/interrupt`: settle, then interrupt. `housekeeping`: a stop that is not the user's own (`cascade: false`).
    pub(crate) async fn interrupt_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<String>, housekeeping: bool) -> Result<()> {
        todo!()
    }

    /// Hand an approval's answer to the provider; a failure is a row that reopens the card.
    pub(crate) async fn approval_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request_id: String,
        decision: ApprovalDecision,
        response_options: Option<ApprovalResponseOptions>,
    ) -> Result<()> {
        todo!()
    }

    /// Hand a blocking question's answers to the provider; a failure is a row that reopens the card.
    pub(crate) async fn answer_effect(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request_id: String,
        answers: Map<String, Value>,
        attachments_by_question_id: Option<AttachmentsByQuestionId>,
    ) -> Result<()> {
        todo!()
    }

    /// The refs with their stored name, type and size; refuses one that does not resolve, and a turn over the byte limits.
    pub(crate) async fn resolve_turn_attachments(self: &Rc<Self>, thread_id: &str, refs: &[AttachmentRef]) -> Result<Vec<AttachmentRef>> {
        todo!()
    }

    /// The highest checkpoint's turn count; 0 without one.
    pub(crate) fn max_checkpoint_turn_count(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> i64 {
        todo!()
    }

    /// Take the provider's conversation back to the target: a rollback in the live session, or a rewound start.
    pub(crate) async fn rewind_provider(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead, target: RollbackTarget) -> Result<()> {
        todo!()
    }

    /// `/revert` (§5.5): the provider first, then `thread.reverted`, then the refs above the target.
    pub(crate) async fn revert_effect(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, target_turn_count: i64) -> Result<()> {
        todo!()
    }
}

/// A message-mode answer as the user turn the agent receives: **every question is echoed before its answer**, joined by blank lines, and each question's
/// attachments follow as `Attached file: <name> (<path>)` lines naming the absolute host path (`path_by_id`). The provider parked no request, so the
/// text is all that tells the agent which question was answered. A multi-select answer is joined with commas.
pub(crate) fn answer_message_text(
    questions: &[UserInputQuestion],
    answers: &Map<String, Value>,
    attachments_by_question_id: Option<&AttachmentsByQuestionId>,
    path_by_id: &IndexMap<String, String>,
) -> String {
    todo!()
}
