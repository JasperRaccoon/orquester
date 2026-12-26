//! The version handover's drain: when a stale host may be restarted, what it waits on, the goal hold and the legacy goal handover
//! (`supervisor.ts`).
use super::{AgentHostSupervisor, LegacyGoalTurn};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentHostStatusResponse;
use serde_json::Value;

impl AgentHostSupervisor {
    /// `GET /api/agent-host/status`: the host and the drain-restart a deploy left pending: why, since when, and what it waits on
    /// per thread, off the last fresh probe (at most one health interval old). Thread titles are the caller's to add.
    pub fn restart_status(&self) -> AgentHostStatusResponse {
        todo!()
    }

    /// Re-evaluate the drain window (§3.1 case 3). Called when a turn settles, so a deploy's version handover happens the moment
    /// the host goes quiet rather than on the next 15 s tick. Still blocked, it renews the agent goals §5.7 hold instead.
    pub fn handle_turn_settled(&self, thread_id: Option<&str>) {
        todo!()
    }

    /// A thread's background work ended (the daemon's summary poll). It reopens the drain window as a settled turn does, but for a
    /// host that cannot report a pending wake, that thread first gets [`BACKGROUND_END_GRACE_MS`](super::BACKGROUND_END_GRACE_MS)
    /// for the provider to start the turn that hands the agent its result.
    pub fn handle_background_work_ended(&self, thread_id: Option<&str>) {
        todo!()
    }
}

/// Agent goals §5.7: [`LegacyGoalTurn`] off what a host from before the goal hold answered `GET /threads/:id/thread`
/// (`{kind: "snapshot", thread}`), another version's wire data, read field-wise. `None` when it names no running turn to judge (the
/// turn settled since `/health` was read, or the body is not a snapshot). A turn "Codex started by itself" is a turn row without a
/// `userMessageId`, and a goal CONTINUES only when it started within 3 s of the previous turn's end.
pub fn legacy_goal_turn_of(body: &Value) -> Option<LegacyGoalTurn> {
    todo!()
}
