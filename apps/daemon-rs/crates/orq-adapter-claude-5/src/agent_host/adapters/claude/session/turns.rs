//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 133-134, 2141-2354): a turn sent or steered, compaction, background work
//! and the interrupt.
use super::ClaudeSession;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeResumeCursor;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AttachmentRef, InteractionMode, ModelSelection};
use rt::{Promise, Result};
use std::rc::Rc;

/// The literal turn a `/compact` compaction sends (§4.1 `compaction`).
const COMPACT_COMMAND: &str = "/compact";

/// [`ClaudeSession::send_turn`]'s argument.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSendTurnInput {
    pub text: String,
    pub attachments: Vec<AttachmentRef>,
    pub model_selection: Option<ModelSelection>,
    pub interaction_mode: InteractionMode,
}

/// What a send answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSentTurn {
    /// The new turn's id, or the steered one's.
    pub turn_id: String,
    pub resume_cursor: Option<ClaudeResumeCursor>,
}

impl ClaudeSession {
    /// Start a turn. While a real one runs the message is a steer: it is queued into the live agent loop and the work continues as the SAME turn.
    /// A stale SYNTHETIC turn (background output between prompts) is closed first instead (§4.5). Fails on a closed session, and when an attachment
    /// cannot be read.
    pub fn send_turn(self: &Rc<Self>, input: ClaudeSendTurnInput) -> Promise<Result<ClaudeSentTurn>> {
        todo!()
    }

    /// `/compact` as an ordinary turn, awaited to a terminal turn state (§4.1), within `CLAUDE_COMPACT_DEADLINE_MS`.
    pub fn compact(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }

    /// The user's Ctrl+B: move the running foreground call(s) to the background. The CLI answers each blocked tool call with a "running in the
    /// background" result and the turn continues; the task then shows up in `background_tasks_changed` / `task_started` (`local_bash`) and the
    /// roster lists it as a background row. Nothing to move answers `false`.
    pub fn background_tasks(self: &Rc<Self>, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        todo!()
    }

    /// Stop ONE background task (a workflow run, a subagent, a shell) with the SDK's `stop_task` control, leaving the turn and every other task
    /// running. The CLI then reports the task `killed` and `stopped` (fixtures README observation 24e), which closes its roster row like any other
    /// stop. The initialize option `perTaskStopAffordance` stays off: it would change what the session-scoped Stop
    /// ([`Self::interrupt_turn`]) kills.
    pub fn stop_task(self: &Rc<Self>, task_id: &str) -> Promise<Result<()>> {
        todo!()
    }

    /// Interrupt has **two** scopes. Never fails.
    ///
    /// §4.1, turn-scoped: an interrupt that NAMES a turn is a no-op when that turn is no longer the active one, so a Stop that races a settling
    /// turn cannot kill the next one.
    ///
    /// §6.2, session-scoped: *"`/interrupt` is also the only way to stop background work, and it stops all of it. It is addressed to the session,
    /// not to a turn, so it is **valid with no turn running**"*. The client omits `turnId` whenever the session is not `running`, and this must
    /// then kill every live subagent, background shell and watch loop. Returning early here left the fleet running and the client's "Stopping…"
    /// latch set forever, because `backgroundLiveness` never dropped to `null`.
    ///
    /// T3 does the same by construction: its `interruptTurn` **is** `stopSessionInternal` (`ClaudeAdapter.ts:5289-5297`), i.e. unconditional.
    pub fn interrupt_turn(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<()> {
        todo!()
    }
}
