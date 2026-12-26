//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 724-1042, 3339-3350, 3423-3439): a turn sent or steered, the interrupt, and
//! the background work it closes.
use super::CodexSession;
use orq_agent_host_boxes_1::agent_host::adapter::SendTurnResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AttachmentRef, InteractionMode, ModelSelection};
use rt::{Promise, Result};
use std::rc::Rc;

/// [`CodexSession::send_turn`]'s input.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexSendTurnInput {
    pub input: String,
    pub attachments: Vec<AttachmentRef>,
    pub model_selection: Option<ModelSelection>,
    pub interaction_mode: InteractionMode,
    pub continuation: Option<bool>,
}
impl CodexSendTurnInput {
    /// A turn of `input` alone, in the default mode.
    pub fn text(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            attachments: Vec::new(),
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        }
    }
}

/// [`CodexSession::interrupt_turn`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodexInterruptOptions {
    /// Pause an active goal before anything else.
    pub pause_goal: bool,
}

impl CodexSession {
    /// Start a turn, or STEER the one already running. The answer's `resume_cursor` is always there: `{threadId}`.
    ///
    /// `turn/start` on a thread with an active turn injects into it and is neither an error nor a second turn (§4.1): the reply's turn id is the
    /// active one, which is why the returned id is taken from the response rather than minted here.
    pub fn send_turn(self: &Rc<Self>, input: CodexSendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }

    /// Stop. Order matters and is the spec's, not the server's (§4.5): settle approvals, settle user inputs, interrupt every live child, then the
    /// parent's `turn/interrupt`.
    ///
    /// **Two shapes of Stop**, and the difference is the whole of R6's blocker:
    ///
    /// - *Turn-scoped*: `turn_id` names a turn. A no-op when that turn is no longer the active one (§4.1), so a Stop racing a settling turn cannot
    ///   kill the next one.
    /// - *Session-scoped*: no `turn_id`, which §6.2 uses for "stop the background work". Background work **outlives the turn that launched it**
    ///   (§3.1), so an early return when no turn is active left subagent fleets and watch loops running with nothing to close them, and the UI's
    ///   Stop sat on "Stopping…" for ever because the liveness registry never cleared.
    ///
    /// `pause_goal` is set by the adapter's `interrupt_turn`, which both the user's Stop and the host's turn watchdog go through: an active goal is
    /// paused before anything else (goals §6.2.4), so a goal whose turn stalls is interrupted AND paused. Before the settle too: a `cancel` ends the
    /// turn by itself (fixtures README obs. 3), and an active goal's next continuation starts the moment it does. [`Self::stop`] passes nothing: a
    /// deploy's drain-restart must let Codex continue the goal on resume. This session's own liveness watchdog passes nothing either, and never
    /// fires while the goal is active.
    pub fn interrupt_turn(self: &Rc<Self>, turn_id: Option<&str>, options: CodexInterruptOptions) -> Promise<Result<()>> {
        todo!()
    }
}
