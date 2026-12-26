//! Port of apps/daemon/src/agent-host/orchestration/pending-wake.ts
//!
//! Pending wakes: what keeps a background task's result from being lost to an agent-host restart (2026-10-23, thread bbd7145a).
//!
//! A background task the parent launched (a subagent, a background shell) that ends while no turn runs is handed to the agent by the
//! PROVIDER, which starts a turn by itself for it: Claude about a second after the end, Grok and OpenCode likewise
//! (`AdapterCapabilities.wakesOnBackgroundCompletion`). Between the end and that turn the thread reads idle with no background work, and a
//! deploy's drain-restart that landed there killed the CLI before it woke: the result was never delivered and the chat sat waiting until
//! the user typed "continue". So the host holds such an end as a pending wake (`ThreadHead::pending_wake`, on `meta.json`): the drain
//! waits on it, bounded (`/health` `pendingWakes`), and a host that stops anyway (the bound reached, a crash, a reboot) leaves it for the
//! next host, which hands the agent the results itself under the §3.3 continuation rules.
//!
//! Pure functions only; the orchestrator owns the state and its writes.
use orq_api_agent_chat_13::api_pkg::agent_chat::{PendingWake, PendingWakeTask, RuntimeEvent, RuntimeSubagent, Turn};
use std::rc::Rc;

/// How long a pending wake is held at all. A provider wakes within seconds of the end (Claude: 1-5 s across 88 ends of the owner's log);
/// one that has not after this long is not going to, and a mark left that long would make a much later restart hand the agent a result it
/// chose not to act on. Well past the daemon's drain cap (`PENDING_WAKE_DRAIN_CAP_MS`, 2 min), so a restart that went ahead at the cap
/// still finds the mark.
pub const PENDING_WAKE_EXPIRY_MS: i64 = 15 * 60_000;

/// At most this many tasks are listed on one mark; more are counted.
pub const PENDING_WAKE_MAX_TASKS: usize = 8;

/// A task's result text is cut to this many characters (UTF-16 units) on the mark.
pub const PENDING_WAKE_RESULT_MAX_CHARS: usize = 4_000;

/// Deliveries of one pending wake a restart may attempt in a row: a host that dies between preparing the delivery and sending it counts
/// on, never loops.
pub const MAX_WAKE_DELIVERY_ATTEMPTS: i64 = 2;

/// The summary of the visible row a host writes for a pending wake the previous host left: handed to the agent or not, its detail says
/// which ([`wake_note_detail`]).
pub const WAKE_NOTE_SUMMARY: &str = "Background work finished while the agent host restarted";

const TERMINAL_WAKE_STATUSES: [&str; 2] = ["completed", "failed"];

/// The task end `event` reports that the provider wakes the PARENT for, or `None`. Only a task's own end (`completed` or `failed`, on
/// `task.updated` or `task.completed`: Claude sends both, in that order), never a stop (the user's, or a teardown's: nothing wakes for
/// it), never an inert task (a plan, a scheduled prompt), never a subagent's own work (its shell's end wakes the subagent, not the
/// parent; an `agentId` naming the task itself is Grok's self-stamp and names no owner: `liveness.rs`), never a row that bypasses the
/// parent timeline.
pub fn waking_task_end(event: &RuntimeEvent, completed_at: &str) -> Option<PendingWakeTask> {
    todo!()
}

/// `task` merged into `wake` (a new mark when there is none): one entry per task (a later row of the same end fills what an earlier one
/// lacked: Claude's `task.completed` carries the summary its `task.updated` did not) and at most [`PENDING_WAKE_MAX_TASKS`] listed, the
/// rest counted.
pub fn with_wake_task(wake: Option<&PendingWake>, task: PendingWakeTask) -> PendingWake {
    todo!()
}

/// Whether the agent already took the wake: a turn started, or the user asked for one, at or after its first end. Either way the provider
/// had it, or the user's message wins; it is never handed over again.
pub fn wake_consumed(wake: &PendingWake, turns: &[Turn]) -> bool {
    todo!()
}

/// Whether a pending wake has outlived [`PENDING_WAKE_EXPIRY_MS`] at `now_ms`.
pub fn wake_expired(wake: &PendingWake, now_ms: i64) -> bool {
    todo!()
}

/// Background work the restart stopped: every roster task that ended `stopped` (the roster reads it `interrupted`) at or after the wake's
/// first end (the old host's teardown closed it, or this host's first load did for a process that died without one), other than the wake's
/// own tasks. A row the adapter closed as LEFT RUNNING (a Grok shell) was not stopped: its process runs on.
pub fn stopped_background_work(roster: &[Rc<RuntimeSubagent>], wake: &PendingWake) -> Vec<Rc<RuntimeSubagent>> {
    todo!()
}

/// What the next host sends the agent in place of the wake it missed: which background tasks finished while the agent host restarted,
/// their results (each capped on the mark), where their whole output is, ending with the continue prompt of a wake
/// (`continuation_prompt.rs`), which names what the restart stopped and asks the agent to relaunch what it still needs.
pub fn wake_prompt(wake: &PendingWake, stopped: &[Rc<RuntimeSubagent>]) -> String {
    todo!()
}

/// [`wake_prompt`]'s first line, for one task and for several.
const WAKE_PROMPT_OPENINGS: [&str; 2] = [
    "While the agent host restarted, a background task you started finished, and its completion notification may not have reached you. Its result:",
    "While the agent host restarted, background tasks you started finished, and their completion notifications may not have reached you. Their results:",
];

/// Whether a prompt is one Orquester sent on its own (the continuation after a restart, §3.3; a [`wake_prompt`]; or the daemon's
/// usage-limit continue), never one the user wrote. Live, the host's are no message row; a history projection that finds one in the
/// provider's transcript must not replay it as the user's. This build's texts and the ones older builds sent (all three once ended in, or
/// were, the bare `CONTINUATION_PROMPT`), which old transcripts hold (spec 2026-11-01 R10).
pub fn is_host_restart_prompt(text: &str) -> bool {
    todo!()
}

rt::string_enum! {
    /// What the next host did with a pending wake ([`wake_note_detail`]).
    pub enum WakeNoteOutcome {
        Delivered = "delivered",
        OptedOut = "opted-out",
        NoCursor = "no-cursor",
        Attempts = "attempts",
    }
}

/// The visible note's detail: what finished, what was stopped, and what happens now.
pub fn wake_note_detail(wake: &PendingWake, stopped: &[Rc<RuntimeSubagent>], outcome: WakeNoteOutcome) -> String {
    todo!()
}
