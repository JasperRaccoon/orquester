//! Port of apps/daemon/src/agent-host/adapters/claude/launch.ts
//!
//! Claude adapter: the SDK launch configuration (spec §4.4, §4.5 "Launch").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts:4913-4965` (the whole `Options` object). T3's launch-arg
//! strip and folded permission mode (`:4834-4838`, `:4886-4891`) are deliberately NOT ported: a registry row's `args` are the terminal
//! launcher's flags and never reach a chat launch, so the permission mode is the runtime mode's alone and `effort` the model selection's
//! alone.
//!
//! This module is pure so every row of §4.4's Claude column is a test (`launch_test.rs`) rather than something only a live CLI could show.
use super::profile_launch::{ClaudeProfileLaunch, ClaudeProfileLaunchContents, ClaudeProfileLaunchFiles};
use super::session_tools::ClaudeSessionToolsLaunch;
use claude_sdk::{CanUseTool, EffortLevel, OnStderr, OnUserDialog, Options, PermissionMode, SpawnClaudeCodeProcess};
use indexmap::IndexMap;
use orq_agent_isolation_1::agent_isolation::claude_names::Doc;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, ProviderModel, RuntimeMode};
use rt::abort::AbortController;
use rt::env::Env;

/// A profile chat's part of [`BuildClaudeQueryOptionsInput`].
#[derive(Clone)]
pub struct ClaudeQueryProfile {
    pub launch: ClaudeProfileLaunch,
    /// Where its launch files go (a box's paths for a box chat).
    pub files: ClaudeProfileLaunchFiles,
}

/// [`build_claude_query_options`]'s argument.
#[derive(Clone)]
pub struct BuildClaudeQueryOptionsInput {
    pub cwd: String,
    /// The registry-resolved `claude`, never the SDK's bundled copy (§10).
    pub executable_path: String,
    /// The complete child env, built by `support/env.rs`, never a spread.
    pub env: Env,
    /// The `env.NODE_OPTIONS` the chat's own settings files set (the one the CLI would use), read only while `env` carries a NODE_OPTIONS:
    /// the flag-tier value replaces it, so it goes first.
    pub settings_node_options: Option<String>,
    /// The `ENABLE_TOOL_SEARCH` the CLI would otherwise run with: its settings files' over the process env's (`settings_env.rs`). An auto
    /// mode is turned into `true` at the flag tier.
    pub tool_search_setting: Option<String>,
    pub runtime_mode: RuntimeMode,
    pub model_selection: Option<ModelSelection>,
    /// The user's autocompact windows, in tokens by canonical model id (`StartSessionInput::auto_compact_limits`).
    pub auto_compact_limits: Option<IndexMap<String, i64>>,
    /// The catalogue the snapshot published, for per-model option gating.
    pub models: Vec<ProviderModel>,
    /// The thread's attachments dir, granted beside `cwd` as `[cwd, attachmentsDir]`: every attachment path the turn text names (inserted by
    /// the composer, or listed in the adapter's `Attached files:` block) points into it (§4.1).
    pub attachments_dir: String,
    pub can_use_tool: CanUseTool,
    pub on_user_dialog: Option<OnUserDialog>,
    /// stderr is captured, not discarded (§3.1).
    pub stderr: Option<OnStderr>,
    /// Resume an existing native session, or start a host-generated one.
    pub resume: Option<String>,
    /// A transcript uuid to resume at, set only by a rollback.
    pub resume_session_at: Option<String>,
    pub session_id: Option<String>,
    /// The thread's `orquester` session-tool server and its instruction block (design 2026-10-14 §1.2, §1.4), present only when a toolkit is
    /// registered. `session_tools.rs`.
    pub session_tools: Option<ClaudeSessionToolsLaunch>,
    /// An Agent Profile chat (spec 2026-10-18 §6.1, `profile_launch.rs`) and where its launch files go. Absent = Global: the options are
    /// exactly what they were before profiles existed.
    pub profile: Option<ClaudeQueryProfile>,
    /// boxes (spec 2026-10-19 §8.5): the CLI runs in a box. The SDK's spawn hook starts the command it built there
    /// (`boxes/claude_process.rs`), and `cwd`, `executable_path`, `env`, `attachments_dir` and the profile files above are already the BOX's.
    pub spawn_claude_code_process: Option<SpawnClaudeCodeProcess>,
    /// boxes (spec 2026-10-19 §8.4): the account's own stdio servers bridged to the host, under their own names: a dynamic server replaces a
    /// same-named one of another scope.
    pub bridged_mcp_servers: Option<IndexMap<String, Doc>>,
}

impl BuildClaudeQueryOptionsInput {
    /// The required fields; every other one absent.
    pub fn new(
        cwd: impl Into<String>,
        executable_path: impl Into<String>,
        env: Env,
        runtime_mode: RuntimeMode,
        models: Vec<ProviderModel>,
        attachments_dir: impl Into<String>,
        can_use_tool: CanUseTool,
    ) -> Self {
        Self {
            cwd: cwd.into(),
            executable_path: executable_path.into(),
            env,
            settings_node_options: None,
            tool_search_setting: None,
            runtime_mode,
            model_selection: None,
            auto_compact_limits: None,
            models,
            attachments_dir: attachments_dir.into(),
            can_use_tool,
            on_user_dialog: None,
            stderr: None,
            resume: None,
            resume_session_at: None,
            session_id: None,
            session_tools: None,
            profile: None,
            spawn_claude_code_process: None,
            bridged_mcp_servers: None,
        }
    }
}

/// What [`build_claude_query_options`] builds.
#[derive(Clone)]
pub struct BuiltClaudeQueryOptions {
    pub options: Options,
    /// The session's base permission mode, restored after a plan turn: the runtime mode's (§4.4), or `Default` where Supervised leaves it
    /// unset.
    pub base_permission_mode: PermissionMode,
    pub effort: Option<EffortLevel>,
    pub model: Option<String>,
    /// A profile chat's launch files, to be written (0600) at `input.profile.files` BEFORE the query starts: the flag-tier settings and, when
    /// there are servers, the `--mcp-config` file. They hold secrets, which is why `options` names their paths instead of carrying them in
    /// argv.
    pub profile_files: Option<ClaudeProfileLaunchContents>,
}

/// Env of a launch with no built-in tools (a managed profile that works through MCP tools only): every MCP tool loaded up front (no tool
/// search to reach a deferred one), and tool results up to 60k tokens, since such a chat's tool results ARE its work (the Knowledge
/// indexer's tasks). Its `ENABLE_TOOL_SEARCH` is also set at the flag tier, since the user env carried there beats this.
pub const CLAUDE_NO_BUILTIN_TOOLS_ENV: [(&str, &str); 2] = [("ENABLE_TOOL_SEARCH", "false"), ("MAX_MCP_OUTPUT_TOKENS", "60000")];

/// The SDK options of one session (§4.4, §4.5).
pub fn build_claude_query_options(input: BuildClaudeQueryOptionsInput) -> BuiltClaudeQueryOptions {
    todo!()
}

/// [`build_claude_probe_options`]'s argument.
#[derive(Clone)]
pub struct BuildClaudeProbeOptionsInput {
    pub executable_path: String,
    pub env: Env,
    pub cwd: Option<String>,
    pub abort_controller: AbortController,
    pub stderr: Option<OnStderr>,
}

/// The probe's options (§4.5 "Probe"). Every one of them matters: the probe fires every few minutes, so a `SessionStart` hook would run on
/// every health check, and an MCP connection would be opened for nothing.
pub fn build_claude_probe_options(input: BuildClaudeProbeOptionsInput) -> Options {
    todo!()
}
