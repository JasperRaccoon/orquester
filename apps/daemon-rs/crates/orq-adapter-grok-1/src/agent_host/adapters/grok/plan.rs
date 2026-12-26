//! Port of apps/daemon/src/agent-host/adapters/grok/plan.ts
//!
//! Grok adapter: plan mode and proposed plans (spec §4.5 Grok, §7.3's plan row). Ported from T3 Code (MIT):
//! `apps/server/src/provider/acp/XAiAcpExtension.ts:269-408` and `apps/server/src/provider/Layers/GrokAdapter.ts:233-272`.
//!
//! CLI 1.0.34 **declares** plan mode on every tool call (`"_meta":{"x.ai/tool":{"name":"enter_plan_mode","kind":"enter_plan",…}}`,
//! fixtures observation 15), so `kind` is the discriminant and T3's title heuristic only the fallback for a frame with no
//! `x.ai/tool` block.
//!
//! The plan is written to `$GROK_HOME/sessions/<percent-encoded-cwd>/<session-id>/plan.md`, with no `.grok` component at all, so
//! matching must be against `GROK_HOME` as the adapter set it, never against `~/.grok`.
use rt::Env;
use serde_json::Value;

/// Returned when the agent exits plan mode without having written one.
pub const XAI_EMPTY_PLAN_MARKDOWN: &str = "# No plan written yet\n\n(The agent exited plan mode without writing a plan.)";

/// The reply to `_x.ai/exit_plan_mode`. **We abandon the native gate**: the plan is captured into Orquester's own proposed-plan row
/// and the agent is told to stop, or the turn hangs on a dialog nobody can see.
///
/// The response is a FLAT `{outcome, feedback}` (`07-plan-mode-exit-plan.ndjson`), unlike `session/request_permission`, whose
/// reply nests as `{outcome:{outcome:…}}`.
pub const XAI_EXIT_PLAN_FEEDBACK: &str =
    "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.";

/// Whose session plans a path is matched against.
#[derive(Clone, Debug, Default)]
pub struct PlanPathHost {
    /// `process.platform`: matching is case-insensitive on `win32` alone.
    pub platform: String,
    /// The child's environment, as the adapter built it, `GROK_HOME` included.
    pub env: Env,
}

/// The parts of a tool call that can hold a plan write.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanToolCallInput<'a> {
    pub raw_input: Option<&'a Value>,
    pub content: Option<&'a Value>,
}

/// The plan markdown a tool call wrote, `""` when a plan write happened with an empty body (which resets the fallback without
/// emitting a row), or `None` when the call touched no plan at all.
///
/// Both shapes the captures produce are read: the `write` tool's `rawInput` (`{file_path, content}`) and the `tool_call_update`'s
/// `content[]` diff entry (`{type:"diff", path, newText}`).
pub fn plan_markdown_from_tool_call(input: PlanToolCallInput<'_>, host: &PlanPathHost) -> Option<String> {
    todo!()
}

/// What plan mode reads off a tool call.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanToolCallView<'a> {
    pub title: Option<&'a str>,
    pub status: Option<&'a str>,
    pub raw_input: Option<&'a Value>,
    /// The call's `_meta`.
    pub meta: Option<&'a Value>,
}

/// The next plan-mode flag. A **failed** `enter_plan_mode` must not leave the flag stuck on, and a merely `pending` one is not yet
/// a commitment.
pub fn next_plan_mode_active(active: bool, call: PlanToolCallView<'_>) -> bool {
    todo!()
}
