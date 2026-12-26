//! Port of apps/daemon/src/agent-host/orchestration/continuation-prompt.ts
//!
//! The text of every continue prompt the host sends on its own (spec 2026-11-01 P1.3 R8): the continuation of a turn a restart cut
//! short, the revival of a thread whose subagents a restart stopped after its turn had ended (R2b), the resume after an unexpected stop
//! (R3), and the closing of a pending wake's delivery (`pending_wake.rs`).
//!
//! The agent is told what was cut and what was stopped, by name, so it can relaunch the subagents and background commands whose results
//! it still needs: a restart kills them, and they never report back.
//!
//! Pure: the orchestrator decides what was stopped (`continuation_policy.rs`).
use orq_agent_host_support_1::agent_host::host_protocol::CONTINUATION_PROMPT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ContinuationStoppedWork, ContinuationStoppedWorkKind};

rt::string_enum! {
    /// Why the host continues: a restart's handover, an unexpected stop, a missed wake.
    pub enum ContinuationCause { Restart = "restart", Crash = "crash", Wake = "wake" }
}

/// At most this many stopped items are named; the rest are counted.
pub const CONTINUATION_PROMPT_MAX_LISTED: usize = 12;

/// What [`continuation_prompt`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContinuationPromptInput<'a> {
    pub cause: ContinuationCause,
    /// R2b: no turn was cut: the turn had ended, but subagents or background commands it started were still running. Ignored for a wake.
    pub revival: bool,
    /// What the restart stopped, in order. Past [`CONTINUATION_PROMPT_MAX_LISTED`] it is counted.
    pub stopped: &'a [ContinuationStoppedWork],
    /// Stopped items not listed in `stopped` at all (a capped record): counted with the rest.
    pub more_stopped: i64,
    /// R5: the cut turn was waiting on an approval or a question, which the restart cancelled.
    pub request_cancelled: bool,
}
impl<'a> ContinuationPromptInput<'a> {
    /// `{ cause, stopped }`.
    pub const fn new(cause: ContinuationCause, stopped: &'a [ContinuationStoppedWork]) -> Self {
        Self { cause, revival: false, stopped, more_stopped: 0, request_cancelled: false }
    }
}

const RESTART_CUT: &str = "Orquester restarted while you were working, so your last turn was cut short.";
const CRASH_CUT: &str = "Orquester stopped unexpectedly while you were working, so your last turn was cut short.";
const RESTART_REVIVAL: &str = "Orquester restarted while your";
const CRASH_REVIVAL: &str = "Orquester stopped unexpectedly while your";
const REQUEST_CANCELLED: &str = "The approval or question you were waiting on was cancelled by the restart: ask again if the action is still needed.";
const NOTHING_LISTED: &str = "If you had subagents running, relaunch any whose results you still need.";
const DO_NOT_WAIT: &str = "Do not wait for the old ones: they will not report back.";
/// The last sentence of every prompt [`continuation_prompt`] builds: what recognises one.
const CHECK_BEFORE_REPEATING: &str =
    "A command or action that was in progress may or may not have taken effect: check before repeating anything that changes state.";

/// The opening sentences a [`continuation_prompt`] of a restart or a crash starts with.
const OPENINGS: [&str; 4] = [RESTART_CUT, CRASH_CUT, RESTART_REVIVAL, CRASH_REVIVAL];

/// The continue prompt. For a wake it is the closing part of the wake prompt, which already says what finished: it starts at "Continue
/// where you left off."
pub fn continuation_prompt(input: ContinuationPromptInput<'_>) -> String {
    let listed = &input.stopped[..input.stopped.len().min(CONTINUATION_PROMPT_MAX_LISTED)];
    let unrecorded = input.more_stopped.max(0);
    let more = (input.stopped.len() - listed.len()) as i64 + unrecorded;
    let total = listed.len() as i64 + more;
    // An item counted but never recorded may be of either kind.
    let stopped = |kind| unrecorded > 0 || input.stopped.iter().any(|item| item.kind == kind);
    let subagents = stopped(ContinuationStoppedWorkKind::Subagent);
    let background = stopped(ContinuationStoppedWorkKind::Background);
    let what = phrase(subagents, background);

    let mut sentences: Vec<String> = Vec::new();
    if input.cause != ContinuationCause::Wake {
        let crash = input.cause == ContinuationCause::Crash;
        if input.revival && total > 0 {
            sentences.push(format!("{} {what} were still running.", if crash { CRASH_REVIVAL } else { RESTART_REVIVAL }));
        } else {
            sentences.push(if crash { CRASH_CUT } else { RESTART_CUT }.to_owned());
        }
    }
    sentences.push(CONTINUATION_PROMPT.to_owned());
    if input.request_cancelled {
        sentences.push(REQUEST_CANCELLED.to_owned());
    }
    if total == 0 {
        sentences.push(NOTHING_LISTED.to_owned());
    } else {
        let label = |item: &ContinuationStoppedWork| match item.kind {
            ContinuationStoppedWorkKind::Subagent => format!("\"{}\" (subagent)", item.name),
            ContinuationStoppedWorkKind::Background => format!("\"{}\" (background command)", item.name),
        };
        let mut names: Vec<String> = listed.iter().map(label).collect();
        if more > 0 {
            names.push(format!("and {more} more"));
        }
        sentences.push(format!("The restart stopped these {what}: {}.", names.join(", ")));
        sentences.push(relaunch(subagents, background));
        sentences.push(DO_NOT_WAIT.to_owned());
    }
    sentences.push(CHECK_BEFORE_REPEATING.to_owned());
    sentences.join(" ")
}

/// Whether `text` is a continue prompt the host sent after a restart: this build's [`continuation_prompt`] of a restart or a crash, or
/// the literal an older host sent (`CONTINUATION_PROMPT`), which old logs and provider transcripts hold (R10). Never a message the user
/// wrote around it.
pub fn is_continuation_prompt(text: &str) -> bool {
    let trimmed = rt::str16::trim(text);
    if trimmed == CONTINUATION_PROMPT {
        return true;
    }
    OPENINGS.iter().any(|opening| trimmed.starts_with(opening)) && ends_like_continuation_prompt(trimmed)
}

/// Whether `text` ends as every [`continuation_prompt`] does: the wake prompt's recogniser reads it.
pub fn ends_like_continuation_prompt(text: &str) -> bool {
    rt::str16::trim(text).ends_with(CHECK_BEFORE_REPEATING)
}

fn phrase(subagents: bool, background: bool) -> &'static str {
    match (subagents, background) {
        (true, true) => "subagents and background commands",
        (false, true) => "background commands",
        _ => "subagents",
    }
}

fn relaunch(subagents: bool, background: bool) -> String {
    const AGENTS: &str = "Relaunch the subagents whose results you still need, with the same instructions";
    match (subagents, background) {
        (true, true) => format!("{AGENTS}, and restart the background commands you still need."),
        (false, true) => "Restart the background commands you still need.".to_owned(),
        _ => format!("{AGENTS}."),
    }
}

#[cfg(test)]
#[path = "continuation_prompt_test.rs"]
mod continuation_prompt_test;
