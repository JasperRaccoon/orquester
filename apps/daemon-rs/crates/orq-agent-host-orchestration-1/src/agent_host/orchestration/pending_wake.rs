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
//! next host, which hands the agent the results itself under the continuation rules.
//!
//! Pure functions only; the orchestrator owns the state and its writes.
use super::continuation_prompt::{
    ContinuationCause, ContinuationPromptInput, continuation_prompt, ends_like_continuation_prompt, is_continuation_prompt,
};
use orq_agent_host_support_1::agent_host::host_protocol::CONTINUATION_PROMPT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ContinuationStoppedWork, ContinuationStoppedWorkKind, INERT_TASK_TYPES, PendingWake, PendingWakeTask, RuntimeEvent, RuntimeEventBody, RuntimeSubagent,
    RuntimeSubagentAgentKind, RuntimeSubagentStatus, TaskAgentLinkage, Turn, is_usage_limit_continue_message,
};
use rt::{date, str16};
use std::rc::Rc;

/// How long a pending wake is held at all. A provider wakes within seconds of the end (Claude: 1-5 s across 88 ends of the owner's log);
/// one that has not after this long is not going to, and a mark left that long would make a much later restart hand the agent a result it
/// chose not to act on. Well past the daemon's drain cap (`PENDING_WAKE_DRAIN_CAP_MS`, 2 min), so a restart that went ahead at the cap
/// still finds the mark.
pub const PENDING_WAKE_EXPIRY_MS: i64 = 15 * 60_000;

/// At most this many tasks are kept whole and named; of a later one only its id and end are, and it is counted.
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
    struct End<'a> {
        task_id: &'a str,
        status: &'static str,
        linkage: &'a TaskAgentLinkage,
        summary: Option<&'a str>,
        exit_code: Option<i64>,
    }
    let end = match &event.body {
        RuntimeEventBody::TaskUpdated(payload) => {
            End { task_id: &payload.task_id, status: payload.status?.as_str(), linkage: &payload.linkage, summary: payload.error.as_deref(), exit_code: None }
        }
        RuntimeEventBody::TaskCompleted(payload) => {
            if payload.left_running == Some(true) {
                return None;
            }
            End {
                task_id: &payload.task_id,
                status: payload.status.as_str(),
                linkage: &payload.linkage,
                summary: payload.summary.as_deref(),
                exit_code: payload.exit_code,
            }
        }
        _ => return None,
    };
    let End { task_id, status, linkage, summary, exit_code } = end;
    if !TERMINAL_WAKE_STATUSES.contains(&status) || linkage.timeline_bypass == Some(true) || task_id.is_empty() {
        return None;
    }
    if linkage.task_type.as_deref().is_some_and(|kind| INERT_TASK_TYPES.contains(&kind)) {
        return None;
    }
    let owner = linkage.agent_id.as_deref().or(event.agent_id.as_deref());
    if owner.is_some_and(|owner| !str16::trim(owner).is_empty() && owner != task_id) {
        return None;
    }
    Some(PendingWakeTask {
        task_id: task_id.to_owned(),
        status: status.to_owned(),
        completed_at: completed_at.to_owned(),
        title: non_blank(linkage.title.as_deref()).map(str::to_owned),
        task_type: linkage.task_type.clone(),
        result: cap_text(summary, PENDING_WAKE_RESULT_MAX_CHARS),
        output_file: non_blank(linkage.output_file.as_deref()).map(str::to_owned),
        exit_code,
        origin: rt::Origin::new(),
    })
}

/// `task` merged into `wake` (a new mark when there is none): one entry per task (a later row of the same end fills what an earlier one
/// lacked: Claude's `task.completed` carries the summary its `task.updated` did not) and at most [`PENDING_WAKE_MAX_TASKS`] kept
/// whole. A later one stays as a bare entry, so the second row of its end is not counted again.
pub fn with_wake_task(wake: Option<&PendingWake>, task: PendingWakeTask) -> PendingWake {
    let Some(wake) = wake else {
        return PendingWake { since: task.completed_at.clone(), tasks: vec![task], more_tasks: None, prepared: None, attempt: None, origin: rt::Origin::new() };
    };
    let mut wake = wake.clone();
    if let Some(at) = wake.tasks.iter().position(|entry| entry.task_id == task.task_id) {
        if at >= PENDING_WAKE_MAX_TASKS {
            return wake;
        }
        let existing = &mut wake.tasks[at];
        // The later row's status stands; the first end's time stays.
        existing.status = task.status;
        existing.title = existing.title.take().or(task.title);
        existing.task_type = existing.task_type.take().or(task.task_type);
        existing.output_file = existing.output_file.take().or(task.output_file);
        existing.exit_code = existing.exit_code.or(task.exit_code);
        if let Some(result) = task.result
            && existing.result.as_deref().is_none_or(|known| str16::len(&result) > str16::len(known))
        {
            existing.result = Some(result);
        }
    } else if wake.tasks.len() >= PENDING_WAKE_MAX_TASKS {
        wake.tasks.push(PendingWakeTask { task_id: task.task_id, status: task.status, completed_at: task.completed_at, ..Default::default() });
    } else {
        wake.tasks.push(task);
    }
    wake
}

/// How many finished tasks the wake holds past the ones it names, with those an older host only counted.
fn unlisted_tasks(wake: &PendingWake) -> i64 {
    wake.more_tasks.unwrap_or(0) + wake.tasks.len().saturating_sub(PENDING_WAKE_MAX_TASKS) as i64
}

/// Whether the agent already took the wake: a turn started, or the user asked for one, at or after its first end. Either way the provider
/// had it, or the user's message wins; it is never handed over again.
pub fn wake_consumed(wake: &PendingWake, turns: &[Turn]) -> bool {
    let since = date::parse(&wake.since);
    if !since.is_finite() {
        return true;
    }
    let stamps = |turn: &Turn| [turn.started_at.as_deref().map_or(f64::NAN, date::parse), date::parse(&turn.requested_at)];
    turns.iter().any(|turn| stamps(turn).into_iter().any(|at| at.is_finite() && at >= since))
}

/// Whether a pending wake has outlived [`PENDING_WAKE_EXPIRY_MS`] at `now_ms`.
pub fn wake_expired(wake: &PendingWake, now_ms: i64) -> bool {
    let since = date::parse(&wake.since);
    !since.is_finite() || now_ms as f64 - since >= PENDING_WAKE_EXPIRY_MS as f64
}

/// Background work the restart stopped: every roster task that ended `stopped` (the roster reads it `interrupted`) at or after the wake's
/// first end (the old host's teardown closed it, or this host's first load did for a process that died without one), other than the wake's
/// own tasks. A row the adapter closed as LEFT RUNNING (a Grok shell) was not stopped: its process runs on.
pub fn stopped_background_work(roster: &[Rc<RuntimeSubagent>], wake: &PendingWake) -> Vec<Rc<RuntimeSubagent>> {
    let since = date::parse(&wake.since);
    let stopped = |row: &&Rc<RuntimeSubagent>| {
        if row.status != RuntimeSubagentStatus::Interrupted || row.left_running == Some(true) || wake.tasks.iter().any(|task| task.task_id == row.id) {
            return false;
        }
        let ended = row.completed_at.as_deref().map_or(f64::NAN, date::parse);
        ended.is_finite() && since.is_finite() && ended >= since
    };
    roster.iter().filter(stopped).cloned().collect()
}

fn display_name(title: Option<&str>, id: &str) -> String {
    match non_blank(title) {
        Some(title) => format!("\"{title}\""),
        None => format!("task {id}"),
    }
}

fn task_name(task: &PendingWakeTask) -> String {
    display_name(task.title.as_deref(), &task.task_id)
}

fn stopped_name(row: &RuntimeSubagent) -> String {
    let kind = if row.agent_kind == RuntimeSubagentAgentKind::Background { "background task" } else { "agent" };
    format!("{} ({kind})", display_name(Some(&row.title), &row.id))
}

/// What the next host sends the agent in place of the wake it missed: which background tasks finished while the agent host restarted,
/// their results (each capped on the mark), where their whole output is, ending with the continue prompt of a wake
/// (`continuation_prompt.rs`), which names what the restart stopped and asks the agent to relaunch what it still needs.
pub fn wake_prompt(wake: &PendingWake, stopped: &[Rc<RuntimeSubagent>]) -> String {
    let more = unlisted_tasks(wake);
    let mut lines = vec![WAKE_PROMPT_OPENINGS[if wake.tasks.len() == 1 && more == 0 { 0 } else { 1 }].to_owned()];
    for (index, task) in wake.tasks.iter().take(PENDING_WAKE_MAX_TASKS).enumerate() {
        let ended = if task.status == "failed" { "failed" } else { "completed" };
        let exit_code = task.exit_code.map_or_else(String::new, |code| format!(" (exit code {code})"));
        lines.push(String::new());
        lines.push(format!("{}. {} (task id {}) {ended}{exit_code}.", index + 1, task_name(task), task.task_id));
        if let Some(file) = &task.output_file {
            lines.push(format!("   Full output: {file}"));
        }
        lines.push(match &task.result {
            Some(result) => format!("   Result:\n{}", indent(result)),
            None => "   (No result text was reported.)".to_owned(),
        });
    }
    if more > 0 {
        lines.extend([String::new(), format!("{more} more background task(s) finished as well; check their output.")]);
    }
    // What the restart stopped, and what to do about it, in the words of every other continue prompt.
    let work: Vec<ContinuationStoppedWork> = stopped
        .iter()
        .map(|row| ContinuationStoppedWork {
            name: non_blank(Some(&row.title)).unwrap_or(&row.id).to_owned(),
            kind: match row.agent_kind {
                RuntimeSubagentAgentKind::Background => ContinuationStoppedWorkKind::Background,
                RuntimeSubagentAgentKind::Agent => ContinuationStoppedWorkKind::Subagent,
            },
            origin: rt::Origin::new(),
        })
        .collect();
    lines.extend([String::new(), continuation_prompt(ContinuationPromptInput::new(ContinuationCause::Wake, &work))]);
    lines.join("\n")
}

/// [`wake_prompt`]'s first line, for one task and for several.
const WAKE_PROMPT_OPENINGS: [&str; 2] = [
    "While the agent host restarted, a background task you started finished, and its completion notification may not have reached you. Its result:",
    "While the agent host restarted, background tasks you started finished, and their completion notifications may not have reached you. Their results:",
];

/// Whether a prompt is one Orquester sent on its own (the continuation after a restart; a [`wake_prompt`]; or the daemon's
/// usage-limit continue), never one the user wrote. Live, the host's are no message row; a history projection that finds one in the
/// provider's transcript must not replay it as the user's. This build's texts and the ones older builds sent (all three once ended in, or
/// were, the bare `CONTINUATION_PROMPT`), which old transcripts hold.
pub fn is_host_restart_prompt(text: &str) -> bool {
    let trimmed = str16::trim(text);
    is_continuation_prompt(trimmed)
        || is_usage_limit_continue_message(trimmed)
        || (WAKE_PROMPT_OPENINGS.iter().any(|opening| trimmed.starts_with(opening))
            && (trimmed.ends_with(CONTINUATION_PROMPT) || ends_like_continuation_prompt(trimmed)))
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
    let names = wake.tasks.iter().take(PENDING_WAKE_MAX_TASKS).map(task_name).collect::<Vec<_>>().join(", ");
    let more = match unlisted_tasks(wake) {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    let stopped_text = if stopped.is_empty() {
        String::new()
    } else {
        format!(" Stopped with the restart: {}.", stopped.iter().map(|row| stopped_name(row)).collect::<Vec<_>>().join(", "))
    };
    let next = match outcome {
        WakeNoteOutcome::Delivered => " The agent was given the result and continues.",
        WakeNoteOutcome::OptedOut => " The agent was not continued, because continuing after a restart is off for this project. Send a message to continue.",
        WakeNoteOutcome::NoCursor => " The agent could not be continued. Send a message to continue.",
        WakeNoteOutcome::Attempts => {
            " The agent host stopped again while handing the agent the result, so it was not tried again. Send a message to continue."
        }
    };
    format!("{names}{more} finished while the agent host restarted.{stopped_text}{next}")
}

fn indent(text: &str) -> String {
    text.split('\n').map(|line| format!("   {line}")).collect::<Vec<_>>().join("\n")
}

fn cap_text(value: Option<&str>, max: usize) -> Option<String> {
    let text = str16::trim(value?);
    if text.is_empty() {
        return None;
    }
    Some(if str16::len(text) <= max { text.to_owned() } else { format!("{}… (cut; see the full output)", str16::slice(text, 0, max as i64)) })
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !str16::trim(text).is_empty())
}
