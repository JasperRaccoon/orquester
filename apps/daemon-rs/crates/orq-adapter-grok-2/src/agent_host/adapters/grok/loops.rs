//! Port of apps/daemon/src/agent-host/adapters/grok/loops.ts
//!
//! Grok adapter: loops, the scheduler's prompts (`/loop`, `scheduler_create`, reported as `_x.ai/scheduled_task_*`), each a roster
//! row typed `scheduled` and never live work: each fire is a subagent the CLI spawns itself (fixture 29, observation 52). The
//! session's goal is no roster row: it is the thread's goal (`goal.rs`, goals §6.3; fixture 30, observations 53 and 57).
use super::normalizer_state::GrokNormalizerState;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventRaw, TaskAgentLinkage};
use serde_json::{Map, Value};

/// One scheduled prompt (a `/loop`, a `scheduler_create`) by its scheduler task id (fixture 29, observation 52). It runs nothing of
/// its own: each fire is a background subagent the CLI spawns itself, an agent row under its own id, whose end wakes the parent. So
/// its row is typed `scheduled`, which the liveness registry never counts (`INERT_TASK_TYPES`): a week-long loop must not hold a
/// deploy's drain between its fires. It ends when the CLI deletes it, and with the process it lives in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopTrack {
    pub task_id: String,
    /// The CLI's `human_schedule`: `"every 1 minute"`.
    pub schedule: String,
    /// The prompt's first line.
    pub prompt: String,
    pub fires: i64,
    /// Its run: the CLI re-creating an ended loop is a new run, a new launch id.
    pub run: i64,
    /// The launch that numbers its runs (`GrokNormalizerDeps::launch_nonce`): every launch counts from 1, so a run's launch id names
    /// the launch too.
    pub launch: String,
    /// The turn it was created on: every row of the loop rides it, as a shell's do.
    pub turn_id: Option<String>,
    pub live: bool,
}

/// How many loops the normaliser remembers, the live never forgotten.
const LOOPS_REMEMBERED: usize = 256;

/// `_x.ai/scheduled_task_created` / `_fired` / `_deleted`: the scheduler's own reports of one scheduled prompt, keyed by its task id
/// (fixture 29, observation 52). Created: the loop's row starts, typed `scheduled`, titled by its schedule. Fired: the fire notes
/// itself on that row, status-less and in place; the fire itself is the background subagent the CLI spawns right after. Deleted: the
/// row ends, `stopped` for a `scheduler_delete` (`reason: "deleted"`), `completed` for one that ran its course (`expired`). A report
/// naming a loop this process never saw created starts its row first; a loop already ended ends nothing again, a fire after the
/// adapter's own end notes itself on the ended row, and only the CLI re-creating it opens a new run.
pub fn scheduled_task(state: &GrokNormalizerState, update: &Map<String, Value>, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
}

/// What [`loop_linkage`] answers; the row's `task_id` is the track's.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopLinkage {
    /// `task_type` (`scheduled`), `title` and `tool_use_id` (`loop-run:<task>:<launch>:<run>`).
    pub linkage: TaskAgentLinkage,
    /// For the rows whose payload has a description.
    pub description: String,
}

/// Every row of a loop: nobody's work but the thread's, never live work (`INERT_TASK_TYPES`). The roster folds its type to a `loop`
/// row, chipped as one; its title is its cadence, then what it does.
pub fn loop_linkage(track: &LoopTrack) -> LoopLinkage {
    todo!()
}
