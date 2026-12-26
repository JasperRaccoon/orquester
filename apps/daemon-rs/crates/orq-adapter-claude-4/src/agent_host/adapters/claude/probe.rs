//! Port of apps/daemon/src/agent-host/adapters/claude/probe.ts
//!
//! Claude adapter: the capability probe and the provider snapshot (spec §4.1, §4.5 "Probe", §4.6.2, §3.2 "snapshots refresh on a slow
//! interval").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeProvider.ts:172-401` (the never-yielding prompt generator, the probe
//! options and the command dedupe).
//!
//! **The probe never authenticates and never opens a real session.** The prompt never yields, so the CLI finishes its local initialisation IPC
//! and never starts an API request; the adapter then reads `initialization_result()` and aborts the child. Usage has its own deadline so a
//! slow optional call cannot discard the initialisation that already succeeded.
use super::deps::{ClaudeQueryFactory, ClaudeSpawnFn};
use claude_sdk::OnStderr;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::ClaudeScopedLimitNames;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AdapterGoalCommand, AdapterGoalSupport, GoalAction, ProviderCompaction, ProviderSnapshot, SessionModelSwitch, SlashCommand,
    WorkspaceSnapshot,
};
use rt::json::Value;
use rt::{Env, Result};
use std::borrow::Cow;

/// Bedrock initialises far slower than first-party auth (T3's 25 s budget).
const CLAUDE_PROBE_TIMEOUT_MS: i64 = 25_000;
/// The usage call took 8.9 s in the capture, even with the behaviour scan on.
const CLAUDE_USAGE_PROBE_TIMEOUT_MS: i64 = 20_000;
/// `binaryPath\0configDir\0cwd` for this long (§4.5).
pub const CLAUDE_PROBE_CACHE_MS: i64 = 5 * 60_000;

/// The registry ids this one adapter serves (§4.1 `refIds`).
pub const CLAUDE_REF_IDS: [&str; 1] = ["claude"];

/// §4.1. Claude switches model in session and compacts with a slash command.
///
/// - `supports_background_tasks`: `query.background_tasks(tool_use_id?)`, "the control-request equivalent of pressing Ctrl+B in the terminal"
///   (SDK 0.3.278 `sdk.d.ts`).
/// - `supports_task_stop`: `query.stop_task(task_id)`, the `stop_task` control: one task (a workflow run, a subagent, a shell) stopped while
///   the rest keep running.
/// - `approval_feedback_to_subagents`: a subagent's approval is denied with the user's own words (`can_use_tool`'s deny `message`), so a
///   message over it reaches the Task tool's agent.
/// - `wakes_on_background_completion`: a background agent or shell that ends while no turn runs wakes the parent: the CLI streams its reply and
///   the adapter opens a synthetic turn for it.
/// - `goals`: the CLI parses `/goal` itself, so it is forwarded verbatim. Its goal is a Stop hook that re-runs only at a turn end: "continue"
///   nudges an idle goal on, and "clear" is `/goal clear`. There is no pause, and the CLI never starts a turn on its own (goals §4.5, §6.1.7).
pub const CLAUDE_CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(true),
    supports_session_fork: None,
    show_plan_mode_toggle: true,
    reports_context_window: true,
    compaction: ProviderCompaction::SlashCommand { command: Cow::Borrowed("/compact") },
    supports_background_tasks: Some(true),
    supports_task_stop: Some(true),
    approval_feedback_to_subagents: Some(true),
    wakes_on_background_completion: Some(true),
    background_shells_outlive_session: None,
    goals: Some(AdapterGoalSupport {
        command: AdapterGoalCommand::Provider,
        actions: Cow::Borrowed(&[GoalAction::Continue, GoalAction::Clear]),
        continues_across_turns: false,
    }),
};

/// What [`probe_claude_capabilities`] read from the CLI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeProbeResult {
    pub email: Option<String>,
    pub organization: Option<String>,
    pub subscription_type: Option<String>,
    pub api_provider: Option<String>,
    pub slash_commands: Vec<SlashCommand>,
    /// The SDK's `ModelInfo[]`, for `to_provider_models`.
    pub models: Value,
    /// The usage response, for `usage_response_to_limits`; `None` when the call failed or gave nothing.
    pub usage: Option<Value>,
}

/// The initialisation's `commands` (`None` when it has none) as the `/` menu's rows, deduped without regard to case. An entry with no name is
/// left out; anything that is not an array gives none.
pub fn parse_initialization_commands(commands: Option<&Value>) -> Vec<SlashCommand> {
    todo!()
}

/// §4.6.3: `/compact` is a host route with no CLI equivalent on this surface, so it is synthesised for every provider that can serve it. It is
/// deduped behind the CLI's own rows, so a CLI that ever advertises its own `/compact` wins.
pub fn with_synthesised_commands(commands: &[SlashCommand]) -> Vec<SlashCommand> {
    todo!()
}

/// [`probe_claude_capabilities`]'s argument.
#[derive(Clone)]
pub struct ProbeClaudeCapabilitiesInput {
    /// `deps.query`.
    pub query: ClaudeQueryFactory,
    pub executable_path: String,
    pub env: Env,
    pub cwd: Option<String>,
    pub on_stderr: Option<OnStderr>,
}

/// Open a never-yielding query and read everything the CLI can answer locally. `None` when the probe itself failed. The child is aborted and
/// the query closed before this resolves.
pub async fn probe_claude_capabilities(input: ProbeClaudeCapabilitiesInput) -> Option<ClaudeProbeResult> {
    todo!()
}

/// [`probe_claude_version`]'s argument.
#[derive(Clone)]
pub struct ProbeClaudeVersionInput {
    /// `deps.spawn`.
    pub spawn: ClaudeSpawnFn,
    pub executable_path: String,
    pub env: Env,
    pub cwd: String,
}

/// `claude --version`, through the same explicit-env spawn every child uses. `None` when it fails, times out or prints no version; `Err` only
/// for what `spawn` itself throws.
pub async fn probe_claude_version(input: ProbeClaudeVersionInput) -> Result<Option<String>> {
    todo!()
}

/// [`build_claude_snapshot`]'s argument.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildClaudeSnapshotInput {
    pub checked_at: String,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub probe: Option<ClaudeProbeResult>,
    pub cwd: Option<String>,
    pub config_dir: Option<String>,
    /// Workspace overlays already collected for other cwds (§4.6.4).
    pub workspace_snapshots: Option<Vec<WorkspaceSnapshot>>,
}

/// What [`build_claude_snapshot`] builds.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltClaudeSnapshot {
    pub snapshot: ProviderSnapshot,
    pub scoped_limit_names: ClaudeScopedLimitNames,
}

/// Assemble the §4.1 snapshot from one probe. `Err`: a usage response on which `usage_response_to_limits` throws.
pub fn build_claude_snapshot(input: BuildClaudeSnapshotInput) -> Result<BuiltClaudeSnapshot> {
    todo!()
}

/// The §3.2 PENDING snapshot: what `GET /providers` answers for Claude before any probe has run in this host process. Synchronous, no I/O.
///
/// *T3: `apps/server/src/provider/Layers/ClaudeProvider.ts:595-640` (`makePendingClaudeProvider`): `installed: false`, no version,
/// `auth: {status: "unknown"}`, the "has not been checked in this session yet" message, and the full bundled model catalog so the provider is
/// launchable from the first millisecond.*
///
/// `status` is `Unknown` rather than T3's `"warning"` (no such member here), and deliberately **not** `Error`, which would make the client
/// raise the "sign in again" toast for a provider nobody has looked at yet.
pub fn pending_claude_snapshot(checked_at: &str) -> ProviderSnapshot {
    todo!()
}

/// [`build_claude_workspace_snapshot`]'s argument.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildClaudeWorkspaceSnapshotInput {
    pub cwd: String,
    pub config_dir: String,
    /// The `CLAUDE_CODE_PLUGIN_CACHE_DIR` the CLI sees, when set.
    pub plugin_cache_dir: Option<String>,
    pub checked_at: String,
    /// The machine-level command list this overlay carries forward.
    pub slash_commands: Option<Vec<SlashCommand>>,
}

/// The per-cwd overlay of §4.6.4. Only **skills** are re-scoped for Claude: its command list is machine-level, already merged by the CLI.
///
/// The machine list is nevertheless **copied into the overlay**, exactly as T3's `ClaudeDriver.snapshotForCwd` returns
/// `{...machineSnapshot, skills}` and as the Codex and Grok adapters do here. The client resolves the catalog as
/// `workspaceSnapshot?.slashCommands ?? provider?.slashCommands`, and `??` does not fall back on an **empty array**: an overlay that hard-coded
/// `[]` left a Claude tab with no provider commands at all from its first turn onward, `/compact` included.
pub async fn build_claude_workspace_snapshot(input: BuildClaudeWorkspaceSnapshotInput) -> WorkspaceSnapshot {
    todo!()
}

/// At most 16 cwds are retained per provider, oldest evicted (§4.6.4).
pub const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// `existing` with `next` last in place of its cwd's row, the oldest past [`MAX_WORKSPACE_SNAPSHOTS`] evicted. A probe that comes back empty
/// never blanks a non-empty cached list, `slash_commands` and `skills` each on their own.
pub fn merge_workspace_snapshot(existing: &[WorkspaceSnapshot], next: WorkspaceSnapshot) -> Vec<WorkspaceSnapshot> {
    todo!()
}
