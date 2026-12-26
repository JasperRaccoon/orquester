//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 1215-1643, 3384-3421): the thread's goal (goals §6.2).
use super::CodexSession;
use orq_agent_host_boxes_1::agent_host::adapter::{GoalCommandOptions, GoalCommandResult, HostGoalCommand};
use rt::{Promise, Result};
use std::rc::Rc;

/// One deadline shared by every step of one goal operation (a `/goal` command, a pause, a carry), on the wall clock the timers run on.
struct GoalBudget {
    /// What an expiry names: the whole operation, not the request that ran out.
    label: String,
    total_ms: i64,
    /// Epoch ms.
    deadline_at: i64,
}

impl CodexSession {
    /// A host-parsed `/goal …` (goals §4.6, §5.1, §6.2.3), mapped onto `thread/goal/*` the way Codex's own TUI maps it. A provider refusal fails
    /// in the provider's own words.
    ///
    /// ONE deadline (`CODEX_GOAL_COMMAND_MS`) covers the whole command, so a wedged goal store cannot hold the thread's effect queue (Stop, the next
    /// turn) for a deadline per request. Within it the command first waits, briefly, for this home's goal to settle: a resume snapshot still on its
    /// way or a carry still landing (fix round 1).
    ///
    /// A `pause` skips that wait: pausing is idempotent, and a Stop's pause must never stall behind a snapshot that may not come, past the host's
    /// own `AGENT_HOST_DEADLINES.goal_pause_ms`. A model picked together with the command is applied before any goal request.
    ///
    /// The goal itself moves only through `thread.goal.updated` rows; the summary is text only for `status`, for a goal a command found missing (or,
    /// on `resume`, out of budget) and for a `clear` that found nothing to clear. A `resume` handed `only_if_paused` (the host's own, of a goal it
    /// held for a deploy, goals §5.7) sets the goal going only when Codex's reply to the `get` says `paused`, and otherwise answers `not_paused`
    /// with no text.
    pub fn goal_command(self: &Rc<Self>, command: HostGoalCommand, options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        todo!()
    }
}
