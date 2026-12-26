//! `normalize.ts` 904–1306 and 4838–4876: turns, the message held for the next one, and the session's end.
use super::ClaudeNormalizer;
use super::state::ToolInFlight;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventRaw, RuntimeItemStatus, RuntimeTurnState};

/// What [`ClaudeNormalizer::begin_turn`] opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeTurnStart {
    pub turn_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub synthetic: bool,
    /// The transcript uuid the turn starts at. `None`: the turn id itself.
    pub anchor_uuid: Option<String>,
}

/// Two consecutive deltas of the same block and kind as ONE frame, or `None` when they cannot merge. Replaying the merged frame emits exactly
/// what the two would have, joined (see `pre_turn_stream`).
pub(super) fn merge_delta_frames(previous: &SDKMessage, next: &SDKMessage) -> Option<SDKMessage> {
    todo!()
}

impl ClaudeNormalizer {
    /// Open a turn: a synthetic turn still open is settled first, and the message held for it is replayed into it.
    pub fn begin_turn(&self, input: ClaudeTurnStart) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Hold a parent stream frame that arrived with no turn open (see `pre_turn_stream`). Only a message whose `message_start` was itself held
    /// is kept: the tail of a stream that began inside a turn, an interrupt's leftovers, is processed as usual. Returns whether it was held.
    pub(super) fn hold_pre_turn_frame(&self, message: &SDKMessage) -> bool {
        todo!()
    }

    /// The CLI started answering by itself: the session is working from this `message_start` on, though the turn it opens only exists once the
    /// message's first block is complete. Said at once, as `session.state.changed {running}` with no turn.
    pub(super) fn wake_started(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The held message ended with no turn opening: back to `ready`, when the wake said `running`.
    pub(super) fn wake_dropped(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Feed the held message into the turn that just opened (see `pre_turn_stream`).
    pub(super) fn replay_pre_turn_stream(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Settle the in-flight turn. Every open tool item and assistant text block is closed first, so a running state never outlives its turn
    /// (§4.1). `result` is the CLI's `result` message, when one ended it.
    pub fn complete_turn(&self, status: RuntimeTurnState, error_message: Option<&str>, result: Option<&SDKMessage>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Every live task closed `stopped`, for a session that is going away (§3.1).
    pub fn close_live_tasks(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Whether a surfaced task's work still runs, as this CLI process accounts for it: live from its start until its terminal edge, the
    /// session's end, or, for background work, its absence from the CLI's own live set (`background_tasks_changed`, fixtures README
    /// observation 18b). `None` for a task this process never named.
    pub fn background_task_live(&self, task_id: &str) -> Option<bool> {
        todo!()
    }

    /// Whether a user's stop of this task can leave the CLI's `stoppedByUser` mark on a subagent (spec 2026-11-14 §2): a subagent
    /// (`local_agent`), or a task this process never typed. A shell's or monitor's mark means nothing, and a workflow's agents are not
    /// resumed one by one.
    pub fn stop_may_mark_subagent(&self, task_id: &str) -> bool {
        todo!()
    }

    /// True for a call of background work: its owner, or an agent that owner runs inside, is a live task the CLI runs in the background. A
    /// foreground agent the parent is waiting on ends inside the parent's turn and keeps its turn end; one nested in a background agent works
    /// on with it.
    pub(super) fn outlives_parent_turn(&self, tool: &ToolInFlight) -> bool {
        todo!()
    }

    /// `item.completed` for a call whose own result never came: its turn, its owner or its session ended first. Like every event of the call
    /// it rides the call's own turn and carries the call's owner.
    pub(super) fn forced_tool_completion(&self, tool: &ToolInFlight, status: RuntimeItemStatus, raw: RuntimeEventRaw) -> RuntimeEvent {
        todo!()
    }
}
