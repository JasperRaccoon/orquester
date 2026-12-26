//! Port of apps/daemon/src/workflows/agent/prompt.ts
//!
//! The texts an agent block sends (spec §5.1, §5.3, §5.4, §5.5).
//!
//! Rendering is two passes, in this order and never the other: `{{…}}` expressions against the run context first, with every inserted
//! value escaped for the saved-prompt `{variables}` pass (`escape_prompt_variables`) so text a trigger delivered can never inject a
//! `{diff}`, and data someone else wrote (a PR, a release, an HTTP response…) framed as untrusted (prompt_safety.rs); then the
//! `{variables}` themselves, daemon-side ([`PromptRenderer`]), in the workflow's time zone. A failed variable read fails the block naming
//! it: a prompt is never sent missing its variables.
use orq_api_5::api_pkg::{
    AgentFailureReason, ExpressionContext, PromptLiveInput, PromptTrustInput, RenderAgentPromptOptions, RenderResult, WORKFLOW_LIMITS,
    create_prompt_trust, git_status_section, render_agent_prompt_template,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{HANDOFF_PREAMBLE_BYTES, HandoffBudgetInput, handoff_budget_bytes};
use orq_config_3::config_pkg::{AgentBlockConfig, AgentPrompt};
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, PromptRenderInput, PromptRendered, PromptRenderer};
use orq_workflows_2::workflows::run_context::{tail_utf8, truncate_utf8};
use rt::{Result, crypto, json, str16};
use serde_json::Value;

/// §5.1 step 3: appended to every prompt this block sends while `autonomyNote` is on.
const AUTONOMY_NOTE: &str = "You are running unattended inside an automated workflow. No human will answer. Never ask questions or wait for confirmation; make reasonable decisions and complete the task fully.";

/// What every continue after a stop adds: the stop took the agent's subagents and background commands with it (the wording of
/// `USAGE_LIMIT_CONTINUE_MESSAGE`).
macro_rules! revive_stopped_work {
    () => {
        "If subagents or background commands you started were stopped, relaunch the ones whose results you still need with the same instructions; check before repeating anything that changes state."
    };
}

/// §5.4 step 3: the first message after an in-session account switch.
const CONTINUE_AFTER_SWITCH: &str = concat!(
    "You were interrupted by a usage limit and have been moved to another account. Continue the task from exactly where you stopped. ",
    revive_stopped_work!()
);

/// §5.4 step 3 for an account whose login was refused (the account moved for a sign-in failure).
const CONTINUE_AFTER_AUTH_SWITCH: &str = concat!(
    "Your previous account's login failed and you have been moved to another account. Continue the task from exactly where you stopped. ",
    revive_stopped_work!()
);

/// §5.4: the same session resumed on the same account once its usage limit reset: nothing moved.
const CONTINUE_AFTER_RESET: &str = concat!(
    "You were interrupted by a usage limit, which has now reset. Continue the task from exactly where you stopped. ",
    revive_stopped_work!()
);

/// §5.5: the custom answer to a question that allows one.
pub const AUTONOMOUS_ANSWER: &str = "No user is available. Choose the most reasonable option yourself and proceed autonomously.";

/// §5.4 step 4: the handoff paragraph (the agent is named), saying why the previous agent stopped: a usage limit, a refused login, or
/// (with no known reason) neither.
fn handoff_notice(agent: &str, reason: Option<AgentFailureReason>) -> String {
    let why = match reason {
        Some(AgentFailureReason::UsageLimit) => "was cut off by a usage limit",
        Some(AgentFailureReason::Auth) => "was stopped because its account's login failed",
        Some(AgentFailureReason::Unknown(_)) | None => "was stopped before it finished",
    };
    format!(
        "A previous agent ({agent}) {why}. Its partial work may already be in the working tree — inspect it and continue from there. Subagents or background commands it started stopped with it: run again the ones whose results you still need, and check before repeating anything that changes state."
    )
}

/// The prompt plus the autonomy note, when the block wants it.
pub fn with_autonomy_note(text: &str, autonomy_note: bool) -> String {
    if autonomy_note { format!("{text}\n\n{AUTONOMY_NOTE}") } else { text.to_owned() }
}

/// A text cut to a byte budget.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClippedText {
    pub text: String,
    pub truncated: bool,
}

/// The longest prefix of `text` within `max_bytes` UTF-8 bytes, never splitting a code point.
pub fn clip_utf8(text: &str, max_bytes: usize) -> ClippedText {
    if text.len() <= max_bytes {
        return ClippedText { text: text.to_owned(), truncated: false };
    }
    ClippedText { text: truncate_utf8(text, max_bytes), truncated: true }
}

/// The longest SUFFIX of `text` within `max_bytes` UTF-8 bytes (the newest part of a transcript).
fn clip_utf8_tail(text: &str, max_bytes: usize) -> ClippedText {
    if text.len() <= max_bytes {
        return ClippedText { text: text.to_owned(), truncated: false };
    }
    ClippedText { text: tail_utf8(text, max_bytes), truncated: true }
}

/// What [`build_handoff_prompt`] puts together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandoffPromptInput<'a> {
    pub original_prompt: &'a str,
    pub previous_agent: &'a str,
    /// Why the previous agent stopped (its last hop's account failure), when known.
    pub previous_reason: Option<AgentFailureReason>,
    pub previous_messages: &'a str,
    /// `None` leaves the section out.
    pub git_status: Option<&'a str>,
    pub autonomy_note: bool,
    /// The most bytes of the previous agent's messages carried; default the 32 KiB cap.
    pub messages_budget_bytes: Option<i64>,
}

/// §5.4 step 4: the original rendered prompt, the handoff notice, the previous agent's last assistant messages (≤ 32 KiB, newest kept;
/// less when the next model's window leaves less, [`handoff_messages_budget`]) and `git status --short` (≤ 8 KiB).
pub fn build_handoff_prompt(input: HandoffPromptInput<'_>) -> String {
    let mut parts = vec![input.original_prompt.to_owned(), handoff_notice(input.previous_agent, input.previous_reason)];
    let cap = WORKFLOW_LIMITS.handoff_messages_bytes;
    let budget = input.messages_budget_bytes.map_or(cap, |budget| cap.min(budget.max(0) as usize));
    let messages = clip_utf8_tail(str16::trim(input.previous_messages), budget);
    if !messages.text.is_empty() {
        let cut = if messages.truncated { " (the oldest part cut)" } else { "" };
        parts.push(format!("The previous agent's last messages{cut}:\n\n{}", messages.text));
    }
    if let Some(status) = input.git_status {
        // The section a chat continued in another agent hands over too (handoff.rs).
        parts.push(git_status_section(status, Some(WORKFLOW_LIMITS.handoff_git_status_bytes as i64)));
    }
    with_autonomy_note(&parts.join("\n\n"), input.autonomy_note)
}

/// What [`handoff_messages_budget`] sizes with.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandoffMessagesBudgetInput<'a> {
    /// The next model's window in tokens, as its catalogue states it; `None` when unknown.
    pub context_window: Option<f64>,
    pub original_prompt: &'a str,
    pub git_status: Option<&'a str>,
}

/// How much of the previous agent's messages a handoff prompt may carry into a model with `context_window` tokens (unknown: the shared
/// fallback): what the window leaves after its reserve, the original prompt, the handoff's own words and the git section, never over the
/// 32 KiB cap.
pub fn handoff_messages_budget(input: HandoffMessagesBudgetInput<'_>) -> i64 {
    let git_status = if input.git_status.is_some() { WORKFLOW_LIMITS.handoff_git_status_bytes as i64 } else { 0 };
    handoff_budget_bytes(HandoffBudgetInput {
        context_window: input.context_window,
        reserved_bytes: Some(input.original_prompt.len() as i64 + HANDOFF_PREAMBLE_BYTES + git_status),
        cap_bytes: Some(WORKFLOW_LIMITS.handoff_messages_bytes as i64),
    })
}

/// The message sent after an account switch, naming why the previous account stopped: a refused login reads as one, never as a usage
/// limit.
pub fn continue_message(autonomy_note: bool, reason: Option<AgentFailureReason>) -> String {
    let message = if reason == Some(AgentFailureReason::Auth) { CONTINUE_AFTER_AUTH_SWITCH } else { CONTINUE_AFTER_SWITCH };
    with_autonomy_note(message, autonomy_note)
}

/// The message sent when the same session resumes on the same account after its limit reset.
pub fn continue_after_reset_message(autonomy_note: bool) -> String {
    with_autonomy_note(CONTINUE_AFTER_RESET, autonomy_note)
}

/// `{ ok: true, template } | { ok: false, message }`: `Err` is the message the block fails with, not a throw.
pub type PromptSourceResult = std::result::Result<String, String>;

/// The block's prompt template: its text, or a saved prompt's body plus the optional `append`.
pub fn prompt_source(config: &AgentBlockConfig, prompts: &dyn PromptRenderer) -> PromptSourceResult {
    let (prompt_id, append) = match &config.prompt {
        AgentPrompt::Text { text, .. } => return Ok(text.clone()),
        AgentPrompt::Saved { prompt_id, append, .. } => (prompt_id.as_str(), append.as_deref()),
        // Every kind but `text` reads as a saved prompt.
        AgentPrompt::Other(prompt) => (json::get_str(prompt, &["promptId"]).unwrap_or("undefined"), json::get_str(prompt, &["append"])),
    };
    let Some(saved) = prompts.saved_prompt_body(prompt_id) else {
        return Err(format!("The saved prompt \"{prompt_id}\" no longer exists."));
    };
    let append = append.filter(|append| !str16::trim(append).is_empty()).map_or(String::new(), |append| format!("\n\n{append}"));
    Ok(format!("{}{append}", saved.body))
}

/// Pass 1: `{{…}}` against the run context, every inserted value escaped for the `{variables}` pass and every untrusted one framed.
/// Rendered with the shared renderer rather than `ctx.render` because only the renderer takes the insertion hook. `frame_id`: `None` for
/// a fresh one, which keeps inserted text from guessing its delimiter. (The answer's `truncated` is never set.)
pub fn render_expressions(template: &str, ctx: &NodeExecutionContext, frame_id: Option<&str>) -> RenderResult {
    let context = ctx.expression_context();
    let trigger = context.trigger.clone().unwrap_or(Value::Null);
    let trust = create_prompt_trust(PromptTrustInput {
        workflow: &ctx.workflow,
        node_id: &ctx.node.id,
        trigger: &trigger,
        live_inputs: ctx.live_inputs().into_iter().map(|live| PromptLiveInput { node_id: live.node_id, name: live.name }).collect(),
    });
    let context = ExpressionContext { secrets: (*ctx.secrets).clone(), ..context };
    let fresh;
    let frame_id = match frame_id {
        Some(frame_id) => frame_id,
        None => {
            fresh = crypto::random_hex(6);
            &fresh
        }
    };
    let rendered = render_agent_prompt_template(template, &context, RenderAgentPromptOptions { trust: &trust, frame_id });
    RenderResult { text: rendered.text, warnings: rendered.warnings, truncated: None }
}

/// What [`render_variables`] renders with.
#[derive(Clone, Copy)]
pub struct RenderVariablesInput<'a> {
    pub prompts: &'a dyn PromptRenderer,
    pub project_path: &'a str,
    pub time_zone: &'a str,
    pub agent_label: Option<&'a str>,
    pub model_label: Option<&'a str>,
}

/// Pass 2: the saved-prompt `{variables}`, daemon-side. The inner `Err` is the reason the block fails with.
pub async fn render_variables(text: &str, input: RenderVariablesInput<'_>) -> Result<PromptRendered> {
    let label = |label: Option<&str>| json::non_empty(label).map(str::to_owned);
    let request = PromptRenderInput {
        body: text.to_owned(),
        project_path: input.project_path.to_owned(),
        time_zone: input.time_zone.to_owned(),
        agent_label: label(input.agent_label),
        model_label: label(input.model_label),
    };
    input.prompts.render(request).await
}
