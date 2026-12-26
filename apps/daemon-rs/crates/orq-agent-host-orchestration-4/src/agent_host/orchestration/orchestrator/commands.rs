//! Commands (§6.2): each one's invariants and the events it decides to, behind its receipt (orchestrator.ts 723–732, 3637–4743, 10521–10548,
//! 10628–10649).
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_agent_host_boxes_1::agent_host::adapter::HostGoalCommand;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ComposerContextRecord, ModelSelection, ThreadMessageSentBy};
use serde_json::Map;

/// A `/goal …` message ([`Core::decide_goal_command`]).
pub(crate) struct GoalRequest {
    /// The message as typed.
    pub input: String,
    pub command: HostGoalCommand,
    pub context: Option<Vec<ComposerContextRecord>>,
    pub model_selection: Option<ModelSelection>,
}

impl Core {
    /// The approvals a redirect declines (`declineApprovals`): every pending approval nobody has answered yet, when the user saw them all. Refused when an
    /// unanswered approval is pending that `listed` does not name.
    pub(crate) fn redirect_declines(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, listed: Option<&[String]>) -> Result<Vec<String>> {
        todo!()
    }

    /// The declined requests whose feedback goes to the subagent that asked rather than to the turn.
    pub(crate) fn subagent_feedback_requests(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        declined: &[String],
    ) -> IndexSet<String> {
        todo!()
    }

    /// A turn runs, or one is on its way to the provider.
    pub(crate) fn turn_is_active(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        todo!()
    }

    /// The `/turn` delivery preconditions (`ifIdle`; `ifReady` allows a steer).
    pub(crate) fn thread_ready_for_delivery(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, allow_steer: bool) -> bool {
        todo!()
    }

    /// The daemon's idle compaction of `turn_id`. Every refusal is an [`idle_compaction_refusal`].
    pub(crate) fn decide_idle_compaction(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, command_id: &str, turn_id: &str) -> Result<Decision> {
        todo!()
    }

    /// `/compact`, the command or the message.
    pub(crate) fn decide_compaction(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        command_id: &str,
        text: &str,
        sent_by: Option<ThreadMessageSentBy>,
    ) -> Result<Decision> {
        todo!()
    }

    /// A `/goal …` message the host answers through the provider's goal command.
    pub(crate) fn decide_goal_command(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        command_id: &str,
        request: GoalRequest,
    ) -> Result<Decision> {
        todo!()
    }

    /// The decider: one command's invariants checked against the thread as it stands, and what it appends and starts. Runs on the command queue; writes
    /// nothing itself.
    pub(crate) async fn decide(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        name: AgentChatCommandName,
        body: &Map<String, Value>,
        command_id: &str,
    ) -> Result<Decision> {
        todo!()
    }

    /// Receipt first, decide, commit with the receipt, then the decision's `schedule` or `effect`.
    pub(crate) fn command(
        self: &Rc<Self>,
        thread_id: &str,
        name: AgentChatCommandName,
        body: Value,
    ) -> Promise<Result<CommandReceiptResponse>> {
        todo!()
    }

    /// The receipt a command id already has, as [`Self::command`], `set_identity` and `append_notice` answer it: its `seq`, its recorded rejection
    /// replayed, or `COMMAND_ID_CONFLICT` when it is another thread's. `None`: a new command.
    pub(crate) async fn recorded_answer(self: &Rc<Self>, thread_id: &str, command_id: &str) -> Result<Option<i64>> {
        todo!()
    }

    /// Records a rejection the client may be answered again with. Nothing for an error that is not a recorded `AgentChatCommandError`; a failed write is
    /// logged.
    pub(crate) async fn record_rejection(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, command_id: &str, error: &Error) {
        todo!()
    }
}

/// A question's answers that answer nothing: none at all, or an empty record.
pub(crate) fn is_unanswered(answers: Option<&Value>) -> bool {
    todo!()
}

/// The thread's latest plan still waits for the user: `/turn` may implement it.
pub(crate) fn has_actionable_proposed_plan(runtime: &ThreadRuntime) -> bool {
    todo!()
}

/// TS's `TurnNotIdleRefusal`: the `/turn` delivery precondition (`ifIdle` or `ifReady`) was refused. 409 `TURN_NOT_IDLE`, which is not a recorded
/// rejection code: a refusal of the moment, the same command id may land later.
pub(crate) fn turn_not_idle_refusal() -> AgentChatCommandError {
    idle_compaction_refusal("The thread cannot take this message yet.")
}

/// TS's `IdleCompactionRefusal`: an idle compaction's precondition (`CompactCommandBody.idle`) refused. 409 `TURN_NOT_IDLE`, never recorded as a receipt:
/// the same fixed id `idle-compact:<chat>:<turn>` may come again inside the window once the chat is idle (the daemon's scheduler re-posts it), and a
/// recorded refusal would replay to that retry and lose the turn's compaction.
pub(crate) fn idle_compaction_refusal(message: impl Into<String>) -> AgentChatCommandError {
    AgentChatCommandError::new(orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatErrorCode::TurnNotIdle, message)
}
