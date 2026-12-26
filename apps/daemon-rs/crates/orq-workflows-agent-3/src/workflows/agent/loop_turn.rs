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
use orq_api_5::api_pkg::SessionSummary;
use orq_chat_client_1::chat_client::DaemonApi;
use orq_workflows_1::workflows::contracts::{Clock, NodeLoopContext, WorkflowLogger};
use rt::Result;
use rt::abort::AbortSignal;
use std::rc::Rc;

rt::string_enum! {
    /// How the block's pass talks to its agent: in its previous chat, or a new one.
    pub enum LoopTurnMode { Continue = "continue", New = "new" }
}

/// "Workflow loop: pass 2 of up to 3."
pub fn loop_header(r#loop: &NodeLoopContext) -> String {
    format!("Workflow loop: pass {} of up to {}.", r#loop.loop_pass, r#loop.max_passes)
}

/// The previous chat's id: the previous pass's output's, else the one it recorded.
pub fn previous_session_id(r#loop: &NodeLoopContext) -> Option<String> {
    todo!()
}

/// The block's prompt (after `{{…}}`, before `{variables}`) for a later loop pass: the `continue` follow-up turn, or a new chat's prompt. Without
/// a loop (pass 1) it is the prompt itself.
pub fn loop_template(r#loop: Option<&NodeLoopContext>, mode: LoopTurnMode, prompt: &str, frame_id: &str) -> String {
    todo!()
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
    todo!()
}

/// The note a pass records when its `continue` started a new chat (§7.3).
pub fn new_chat_note(reason: &str) -> String {
    format!("new chat: previous session unavailable ({reason})")
}
