//! Port of apps/daemon/src/workflows/agent/loop-turn.ts
//!
//! An agent block's later pass in a loop (spec 2026-11-10 §7.3).
//!
//! A loop edge's `session` applies to every agent block of its reset set:
//! - `continue`: a follow-up turn in the chat of the block's previous pass: a header ("Workflow loop: pass 2 of up to 3"), the feedback (the
//!   loop's target only) and the block's prompt rendered again against the new upstream outputs. A block that is not the target is told the
//!   earlier steps ran again and to re-check its earlier findings.
//! - `new`: a new chat: the prompt rendered again, the feedback (target only) and the previous pass's report or answer.
//!
//! A `continue` that cannot continue (no previous chat, the chat closed, its agent no longer available, or the chat still busy) starts a new chat
//! with the `new` text, and the pass records "new chat: previous session unavailable (<reason>)". A block whose own `session` continues an upstream
//! block's chat (`fromNode`) keeps doing so, with the `continue` text.
//!
//! Everything here is composed BEFORE the saved-prompt `{variables}` pass, like the `{{…}}` values: inserted text is escaped for it
//! (`escape_prompt_variables`), and the feedback, text a reviewer or a gate's decider wrote, is framed as untrusted data. The gate's
//! reviewer-agent decider can use the same two texts ([`loop_template`]) and session choice ([`choose_loop_session`]) for its own later pass.
use orq_api_5::api_pkg::{
    SessionSummary, WorkflowBlockStatus, WorkflowLoopSessionMode, escape_prompt_variables, frame_untrusted_value, prompt_data_note,
};
use orq_chat_client_1::chat_client::{DaemonApi, ToolError, list_sessions};
use orq_config_3::config_pkg::NO_LOOP_LIMIT;
use orq_workflows_1::workflows::contracts::{Clock, NodeLoopContext, WorkflowLogger};
use orq_workflows_agent_1::workflows::agent::prompt::clip_utf8;
use orq_workflows_agent_2::workflows::agent::watch::{IdleWaitResult, WaitForIdleInput, wait_for_idle};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{Result, json, str16};
use serde_json::{Map, Value};
use std::rc::Rc;

rt::string_enum! {
    /// How the block's pass talks to its agent: in its previous chat, or a new one.
    pub enum LoopTurnMode { Continue = "continue", New = "new" }
}

/// The previous pass's answer quoted into a new chat is cut past this (its report is ≤ 2 000 chars).
const PREVIOUS_TEXT_BYTES: usize = 8 * 1024;
/// Its outputs as JSON, likewise.
const PREVIOUS_OUTPUTS_BYTES: usize = 8 * 1024;
/// How long a `continue` waits for the previous chat to settle (a reset stopped it mid-turn).
const IDLE_WAIT_MS: f64 = 120_000.0;

/// "Workflow loop: pass 2 of up to 3."
pub fn loop_header(r#loop: &NodeLoopContext) -> String {
    // One more than the limit of a loop that has none (another version's frozen definition): `undefined + 1`.
    let most = if r#loop.max_passes > NO_LOOP_LIMIT { "NaN".to_owned() } else { r#loop.max_passes.to_string() };
    format!("Workflow loop: pass {} of up to {most}.", r#loop.loop_pass)
}

/// The target's feedback block, framed (none when this block is not the target or got no feedback).
fn feedback_section(r#loop: &NodeLoopContext, frame_id: &str) -> Option<String> {
    let feedback = r#loop.feedback.as_deref().filter(|feedback| r#loop.target && !str16::trim(feedback).is_empty())?;
    let framed = frame_untrusted_value(&feedback.into(), frame_id);
    Some(format!("Feedback from {}:\n{framed}\n\n{}", escape_prompt_variables(&r#loop.source_name), prompt_data_note(frame_id)))
}

/// The previous chat's id: the previous pass's output's, else the one it recorded.
pub fn previous_session_id(r#loop: &NodeLoopContext) -> Option<String> {
    let previous = r#loop.previous.as_ref()?;
    let output = previous.output.as_ref().and_then(|output| json::get_str(output, &["sessionId"]));
    json::non_empty(output).or(json::non_empty(previous.session_id.as_deref())).map(str::to_owned)
}

/// What the previous pass ended with, for a new chat: its report (outcome, summary, outputs), else its answer.
fn previous_section(r#loop: &NodeLoopContext) -> Option<String> {
    let previous = r#loop.previous.as_ref()?;
    let no_output = Map::new();
    let output = json::record(previous.output.as_ref()).unwrap_or(&no_output);
    let text = |key: &str| output.get(key).and_then(Value::as_str);
    let report = previous.report.as_ref();
    let ended = match previous.status {
        WorkflowBlockStatus::Succeeded => "finished",
        WorkflowBlockStatus::Failed => "failed",
        _ => "was stopped",
    };
    let outcome = json::non_empty(report.and_then(|report| report.outcome.as_deref()).or_else(|| text("outcome")));
    let outcome = outcome.map_or(String::new(), |outcome| format!(" with the outcome `{outcome}`"));
    let mut lines = vec![format!("Your previous pass (pass {}) {ended}{outcome}.", r#loop.pass - 1)];
    if previous.status != WorkflowBlockStatus::Succeeded
        && let Some(error) = previous.error.as_ref().filter(|error| !error.message.is_empty())
    {
        lines.push(format!("Why: {}", error.message));
    }
    let summary = report.map(|report| report.summary.as_str()).or_else(|| text("summary"));
    let outputs = report.and_then(|report| report.outputs.as_ref()).or_else(|| json::record(output.get("outputs")));
    if let Some(summary) = json::non_empty(summary.map(str16::trim)) {
        lines.push(format!("Its report:\n{summary}"));
    }
    if let Some(outputs) = outputs.filter(|outputs| !outputs.is_empty()) {
        lines.push(format!("Its outputs: {}", clip_utf8(&json::stringify(outputs), PREVIOUS_OUTPUTS_BYTES).text));
    }
    // A gate's pass (its reviewer agent's later pass): the decision it ended with.
    if let Some(choice) = json::non_empty(text("choice")) {
        let by = output.get("decidedBy").and_then(|by| json::get_str(by, &["label"])).map_or(String::new(), |label| format!(" (by {label})"));
        let comment = json::non_empty(text("comment").map(str16::trim))
            .map_or(String::new(), |comment| format!(": {}", clip_utf8(comment, PREVIOUS_TEXT_BYTES).text));
        lines.push(format!("The gate's decision then{by}: `{choice}`{comment}"));
    }
    if summary.is_none()
        && let Some(answer) = json::non_empty(text("text").map(str16::trim))
    {
        let clipped = clip_utf8(answer, PREVIOUS_TEXT_BYTES);
        lines.push(format!("Its final answer{}:\n{}", if clipped.truncated { " (cut)" } else { "" }, clipped.text));
    }
    Some(escape_prompt_variables(&lines.join("\n\n")))
}

/// The block's prompt (after `{{…}}`, before `{variables}`) for a later loop pass: the `continue` follow-up turn, or a new chat's prompt. Without
/// a loop (pass 1) it is the prompt itself.
pub fn loop_template(r#loop: Option<&NodeLoopContext>, mode: LoopTurnMode, prompt: &str, frame_id: &str) -> String {
    let Some(r#loop) = r#loop else { return prompt.to_owned() };
    let header = loop_header(r#loop);
    let feedback = feedback_section(r#loop, frame_id);
    let why = if r#loop.target {
        format!("{} sent this step back to be done again.", escape_prompt_variables(&r#loop.source_name))
    } else {
        format!("The earlier steps ran again ({} and what follows it).", escape_prompt_variables(&r#loop.target_name))
    };
    let mut parts = Vec::new();
    match mode {
        LoopTurnMode::Continue => {
            let ask = if r#loop.target {
                "Do this step again with that in mind. Its instructions, rendered with the latest inputs:"
            } else {
                "Re-check your earlier findings against the current state, then do this step again. Its instructions, rendered with the latest inputs:"
            };
            parts.push(format!("{header} {why}"));
            parts.extend(feedback);
            parts.push(format!("{ask}\n\n{prompt}"));
        }
        LoopTurnMode::New => {
            parts.push(prompt.to_owned());
            parts.push(format!("{header} This step already ran in this workflow run. {why}"));
            parts.extend(feedback);
            parts.extend(previous_section(r#loop));
        }
    }
    parts.join("\n\n")
}

/// The session a `continue` pass goes on in, or why it cannot (the pass then starts a new chat).
#[derive(Clone, Debug, PartialEq)]
pub enum LoopSessionChoice {
    Continue { session_id: String, summary: Box<SessionSummary> },
    /// No reason: the loop asks for a new chat, or the run was cancelled.
    New { reason: Option<String> },
}

/// What [`choose_loop_session`] chooses from.
#[derive(Clone)]
pub struct LoopSessionInput<'a> {
    pub r#loop: &'a NodeLoopContext,
    pub api: Rc<dyn DaemonApi>,
    pub clock: Rc<dyn Clock>,
    pub signal: AbortSignal,
    pub logger: Rc<dyn WorkflowLogger>,
}

/// The two functions of TS's `chooseLoopSession` input: the caller's own.
pub trait LoopSessionHost {
    /// The executor's catalogue check of the chat's agent: why it cannot take the turn, or `None` when it can.
    async fn agent_usable(&self, summary: &SessionSummary) -> Result<Option<String>>;
    /// Reads retried while the daemon is unavailable (the executor's `transient`).
    async fn retry<T>(&self, f: impl AsyncFn() -> Result<T>) -> Result<T>;
}

/// §7.3: where this pass talks to its agent. `New` when the loop says so; else the previous pass's chat when it is still there and settles (a
/// reset may have stopped it mid-turn); else a new chat and the reason. Fails only as `host` does (its `ToolError` from the listing is a reason).
pub async fn choose_loop_session(input: LoopSessionInput<'_>, host: &impl LoopSessionHost) -> Result<LoopSessionChoice> {
    let new_chat = |reason: &str| Ok(LoopSessionChoice::New { reason: Some(reason.to_owned()) });
    if input.r#loop.session == WorkflowLoopSessionMode::New {
        return Ok(LoopSessionChoice::New { reason: None });
    }
    let Some(session_id) = previous_session_id(input.r#loop) else { return new_chat("its previous pass started no chat") };
    let summary = match host.retry(async || list_sessions(input.api.as_ref(), None).await).await {
        Ok(sessions) => sessions.into_iter().find(|candidate| candidate.id == session_id),
        Err(error) if error.is::<ToolError>() => return new_chat(&format!("the chat could not be read: {}", error.message())),
        Err(error) => return Err(error),
    };
    let Some(summary) = summary else { return new_chat("the chat was closed or deleted") };
    if let Some(refused) = host.agent_usable(&summary).await? {
        return new_chat(&refused);
    }
    let until = Date::new(input.clock.now().get_time() + IDLE_WAIT_MS);
    let idle = wait_for_idle(WaitForIdleInput {
        api: input.api,
        session_id: session_id.clone(),
        clock: input.clock,
        signal: input.signal,
        until,
        logger: Some(input.logger),
    });
    match idle.await {
        IdleWaitResult::Cancelled => Ok(LoopSessionChoice::New { reason: None }),
        IdleWaitResult::Closed => new_chat("the chat was closed or deleted"),
        IdleWaitResult::Timeout => new_chat("the chat is still busy"),
        IdleWaitResult::Idle => Ok(LoopSessionChoice::Continue { session_id, summary: Box::new(summary) }),
    }
}

/// The note a pass records when its `continue` started a new chat (§7.3).
pub fn new_chat_note(reason: &str) -> String {
    format!("new chat: previous session unavailable ({reason})")
}

#[cfg(test)]
#[path = "loop_turn_test.rs"]
mod loop_turn_test;
