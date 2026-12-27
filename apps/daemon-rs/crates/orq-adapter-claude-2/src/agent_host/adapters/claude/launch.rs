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
use super::models::{CLAUDE_OPTION_IDS, find_model, resolve_boolean_option, resolve_effort_level};
use super::profile_launch::{CLAUDE_PROFILE_ENV, ClaudeProfileLaunch, ClaudeProfileLaunchContents, ClaudeProfileLaunchFiles};
use super::questions::CLAUDE_QUESTION_PREVIEW_FORMAT;
use super::session_tools::{ClaudeSessionToolsLaunch, claude_denied_mcp_servers, claude_disallowed_tools, claude_session_tools_hooks};
use claude_sdk::{
    AskUserQuestionConfig, CanUseTool, EffortLevel, McpServerConfig, OnStderr, OnUserDialog, Options, PermissionMode, SettingSource,
    Skills, SpawnClaudeCodeProcess, SystemPrompt, ThinkingConfig, ThinkingDisplay, ToolConfig, Tools,
};
use indexmap::IndexMap;
use orq_agent_isolation_1::agent_isolation::claude_names::Doc;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, ProviderModel, RuntimeMode};
use rt::abort::AbortController;
use rt::env::Env;
use rt::json::{self, Value};
use rt::{num, str16};
use serde_json::json;
use std::rc::Rc;

/// Session-level instructions appended to the `claude_code` preset. **Model and effort are deliberately left out**: they change per turn,
/// while this prompt is fixed for the life of the session (§4.5).
const CLAUDE_RUNTIME_INSTRUCTIONS: &str = "You are running inside Orquester's agent chat, not a terminal. \
Your output is rendered as structured chat rows: messages, reasoning, tool calls, \
command output, diffs and subagent activity. There is no TUI and no alternate screen. \
Write normal prose and Markdown; do not draw boxes, spinners or ANSI art, \
and do not ask the user to press a key. \
File edits, commands and subagents work exactly as they do in the CLI.";

/// §4.4, Claude's column. `approval-required` is deliberately **absent**: the mode is left undefined so gating is entirely `can_use_tool`.
fn permission_mode_for(mode: RuntimeMode) -> Option<PermissionMode> {
    match mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Other(_) => None,
        RuntimeMode::AutoAcceptEdits => Some(PermissionMode::AcceptEdits),
        RuntimeMode::Auto => Some(PermissionMode::Auto),
        RuntimeMode::FullAccess => Some(PermissionMode::BypassPermissions),
    }
}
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

/// What a chat's `ENABLE_TOOL_SEARCH` becomes at the flag tier: `true` for an auto mode, else nothing. In auto mode Claude Code sends every
/// MCP tool schema in full while they fit under a share of the context window (on a 1M model the `orquester` tools do), so each request
/// carries them, and a server that connects late changes the tool list and misses the prompt cache. `auto:0` already means on and `auto:100`
/// off, so those stay; `true` (on) is the CLI's default.
///
/// Claude Code 2.1.307's reading: `auto`, or `auto:N` with N clamped to 0..100 and an unparsable N meaning `auto`.
fn claude_tool_search_override(value: Option<&str>) -> Option<&'static str> {
    let value = value?;
    if value == "auto" {
        return Some("true");
    }
    let percent = parse_claude_integer(value.strip_prefix("auto:")?);
    // An unparsable N (NaN) is `auto`; the rest is the clamp to 0..100 and its open interval.
    (percent.is_nan() || (percent > 0.0 && percent < 100.0)).then_some("true")
}

/// Claude Code 2.1.307's integer parsing for auto:N: scientific notation counts only as an integer, grouped digits (1_000, 1,000, 1 000) are
/// joined, and anything else goes to parseInt.
fn parse_claude_integer(text: &str) -> f64 {
    let value = str16::trim(text);
    let short = str16::len(value) <= 32;
    if short && rt::re!(r"^[+-]?(\d+(\.\d*)?|\.\d+)[eE][+-]?\d+$").test(value) {
        let number = num::number(value);
        return if num::is_integer(number) { number } else { f64::NAN };
    }
    if short && rt::re!(r"^[+-]?\d{1,3}([_,\u00A0\u202F ])\d{3}(?:\1\d{3})*$").test(value) {
        return num::parse_int(&rt::re!(r"[_,\u00A0\u202F ]", "g").replace(value, ""), 10);
    }
    num::parse_int(value, 10)
}
/// The SDK options of one session (§4.4, §4.5).
pub fn build_claude_query_options(input: BuildClaudeQueryOptionsInput) -> BuiltClaudeQueryOptions {
    let selection = input.model_selection.as_ref();
    let model = find_model(&input.models, selection.map(|selection| selection.model.as_str()));
    let model_slug = selection.map(|selection| str16::trim(&selection.model).to_owned());
    let effort = resolve_effort_level(selection, model);
    let thinking = resolve_boolean_option(selection, model, CLAUDE_OPTION_IDS.thinking);
    let fast_mode = resolve_boolean_option(selection, model, CLAUDE_OPTION_IDS.fast_mode) == Some(true);
    let ultracode = resolve_boolean_option(selection, model, CLAUDE_OPTION_IDS.ultracode) == Some(true);

    // The runtime mode is the ONLY authority (§4.4). A registry row's `--dangerously-skip-permissions` is the terminal launcher's and never
    // reaches this function; `full-access` keeps its meaning through the `BypassPermissions` + `allow_dangerously_skip_permissions` pair below.
    let permission_mode = permission_mode_for(input.runtime_mode);

    // Summaries are what §4.2's `reasoning_summary_text` carries; Claude never returns the raw chain of thought.
    let wants_thinking_summaries = thinking != Some(false);

    // The SDK deletes NODE_OPTIONS from the CLI's env (0.3.278 `sdk.mjs`), so the host's value (the plugins' tsc preload) reaches the CLI's
    // commands, hooks and MCP servers through the flag-tier `env` instead. That tier wins per key over the settings files, so their value is
    // kept in front.
    let node_options = input.env.get("NODE_OPTIONS").map(|own| match input.settings_node_options.as_deref() {
        Some(settings) if !str16::trim(settings).is_empty() => format!("{settings} {own}"),
        _ => own.clone(),
    });

    // Settings env beats the process env in the CLI, so the tool-search choice rides the flag tier too: off for a chat without built-in tools
    // (no ToolSearch to reach a deferred tool), and on in place of an auto mode.
    let profile = input.profile.as_ref();
    let no_builtin_tools = profile.is_some_and(|profile| profile.launch.disable_builtin_tools == Some(true));
    let tool_search = if no_builtin_tools { Some("false") } else { claude_tool_search_override(input.tool_search_setting.as_deref()) };
    let mut settings_env = Doc::new();
    if let Some(node_options) = node_options {
        settings_env.insert("NODE_OPTIONS".into(), node_options.into());
    }
    if let Some(tool_search) = tool_search {
        settings_env.insert("ENABLE_TOOL_SEARCH".into(), tool_search.into());
    }

    let mut settings = Doc::new();
    if !settings_env.is_empty() {
        settings.insert("env".into(), settings_env.into());
    }
    if let Some(thinking) = thinking {
        settings.insert("alwaysThinkingEnabled".into(), thinking.into());
    }
    if wants_thinking_summaries {
        settings.insert("showThinkingSummaries".into(), true.into());
    }
    if fast_mode {
        settings.insert("fastMode".into(), true.into());
    }
    // Ultracode is xhigh effort PLUS the setting, exactly as T3's manifest paired them; the SDK requires an xhigh-capable model for it.
    if ultracode {
        settings.insert("ultracode".into(), true.into());
    }
    // Per model, so a model switched to in-session and the subagents' models each get their own. The flag tier merges with the settings files
    // model by model and key by key.
    if let Some(limits) = input.auto_compact_limits.as_ref().filter(|limits| !limits.is_empty()) {
        let models: Doc = limits.iter().map(|(model, tokens)| (model.clone(), json!({ "autoCompactWindow": tokens }))).collect();
        settings.insert("modelSettings".into(), models.into());
    }
    // Unified MCP §12.1: the daemon-pointing servers never connect in this chat, and a user server named `orquester` never races ours
    // (`session_tools.rs`). `deniedMcpServers` merges from every settings source, so the user's own denials stay.
    if let Some(tools) = &input.session_tools {
        settings.insert("deniedMcpServers".into(), json::to_value(&claude_denied_mcp_servers(&tools.deny)));
    }
    let effective_effort = if ultracode { Some(EffortLevel::XHigh) } else { effort };

    // Only flags the adapter authors itself. `effort` rides the SDK's own option: the SDK appends `extra_args` after its own flags and the CLI
    // keeps the LAST `--effort`, so a second one here would overrule the chip.
    let mut extra_args: IndexMap<String, Option<String>> = IndexMap::new();
    if wants_thinking_summaries {
        extra_args.insert("thinking-display".into(), Some("summarized".into()));
    }

    // The "Orquester" block rides the same non-user-visible channel as the runtime instructions: the preset's `append`, never a user message.
    let mut append = CLAUDE_RUNTIME_INSTRUCTIONS.to_owned();
    let session_instructions = input.session_tools.as_ref().map(|tools| tools.instructions.as_str());
    let profile_instructions = profile.map(|profile| profile.launch.instructions.as_str());
    for block in [session_instructions, profile_instructions].into_iter().flatten().filter(|block| !block.is_empty()) {
        append.push_str("\n\n");
        append.push_str(block);
    }

    let profile_files = profile.map(|profile| build_profile_files(&profile.launch, &settings));
    if let (Some(profile), Some(ClaudeProfileLaunchContents { mcp_config: Some(_), .. })) = (profile, &profile_files) {
        extra_args.insert("mcp-config".into(), Some(profile.files.mcp_config.clone()));
    }

    let mut env = input.env.clone();
    if profile.is_some() {
        env.extend(CLAUDE_PROFILE_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())));
    }
    // A profile without built-in tools also loads its MCP tools up front: with no ToolSearch to reach deferred ones, a deferred tool could
    // never be called.
    if no_builtin_tools {
        env.extend(CLAUDE_NO_BUILTIN_TOOLS_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())));
    }

    // boxes: the bridged ones first, so the session tools' own entry can never be replaced by one.
    let mut mcp_servers: IndexMap<String, McpServerConfig> =
        input.bridged_mcp_servers.unwrap_or_default().into_iter().map(|(name, config)| (name, Value::Object(config).into())).collect();
    if let Some(tools) = &input.session_tools {
        mcp_servers.insert(tools.server.name.clone(), tools.server.clone().into());
    }

    let options = Options {
        model: model_slug.clone().filter(|slug| !slug.is_empty()),
        path_to_claude_code_executable: Some(input.executable_path),
        system_prompt: Some(SystemPrompt::claude_code(Some(append))),
        // A profile chat drops the user source: no user CLAUDE.md, rules, skills, commands, agents, MCP servers, hooks or settings (its runtime
        // settings come back through `settings`, §6.0). A managed profile without built-in tools (the Knowledge indexer) loads NO filesystem
        // settings (SDK isolation mode, `[]`): no CLAUDE.md walked up from its cwd (a `~/CLAUDE.md` above a `~/.orquester` appdir), no project
        // hooks or settings. Its own settings ride `settings`.
        setting_sources: Some(match profile {
            None => vec![SettingSource::User, SettingSource::Project, SettingSource::Local],
            Some(_) if no_builtin_tools => vec![],
            Some(_) => vec![SettingSource::Project, SettingSource::Local],
        }),
        effort: effective_effort,
        thinking: wants_thinking_summaries.then_some(ThinkingConfig::Adaptive { display: Some(ThinkingDisplay::Summarized) }),
        permission_mode,
        allow_dangerously_skip_permissions: (permission_mode == Some(PermissionMode::BypassPermissions)).then_some(true),
        settings: match profile {
            Some(profile) => Some(profile.files.settings.clone().into()),
            None => (!settings.is_empty()).then(|| settings.into()),
        },
        // §4.5: `resume` (cursor uuid) **or** `session_id` (a fresh v4 uuid), never both: the CLI's behaviour with both is undefined. Enforced
        // here, in the pure module the rows are tested against, rather than only in the caller.
        session_id: input.session_id.filter(|_| input.resume.is_none()),
        resume: input.resume,
        resume_session_at: input.resume_session_at,
        include_partial_messages: Some(true),
        // A model-written one-liner per `task_progress` ("Analyzing the auth module…") for the roster's activity line; forks the subagent's
        // cache, so the cost is small.
        agent_progress_summaries: Some(true),
        // Said explicitly rather than left to the CLI's default: the question card renders option previews in this format (`questions.rs`), and
        // a default that moved would hand it fragments it shows as the wrong thing.
        tool_config: Some(ToolConfig {
            ask_user_question: Some(AskUserQuestionConfig { preview_format: Some(CLAUDE_QUESTION_PREVIEW_FORMAT.to_string()) }),
        }),
        can_use_tool: Some(input.can_use_tool),
        supported_dialog_kinds: input.on_user_dialog.is_some().then(|| vec!["resume_return".to_owned()]),
        on_user_dialog: input.on_user_dialog,
        env: Some(env),
        // The attachments grant lets the agent read every attachment it does not get inline (a PDF, a CSV, a pasted-text file) at the absolute
        // path the turn text names (§4.1), without an approval prompt. It is a leaf directory holding only attachment files.
        additional_directories: Some(vec![input.cwd.clone(), input.attachments_dir]),
        cwd: Some(input.cwd),
        // The only SDK-registered MCP server is the thread's own in-process `orquester` session-tool server (design 2026-10-14 §1.2): none
        // without a registered toolkit. The daemon's terminal-shaped `/mcp` server stays out of scope (§2). `strict_mcp_config` stays unset so
        // the user's own `.mcp.json` and user-scope servers keep loading as before.
        //
        // A profile chat sets `strict_mcp_config`: only `mcp_servers` and the `--mcp-config` file (the profile's servers, its plugins' lifted
        // ones and the project's `.mcp.json`) load: no user, local, plugin or claude.ai server. The in-process `orquester` server rides
        // `mcp_servers` as ever, so the session tools and their `allowed_tools`/`disallowed_tools` work unchanged.
        mcp_servers: Some(mcp_servers),
        strict_mcp_config: profile.map(|_| true),
        plugins: profile.map(|profile| profile.launch.plugins.clone()).filter(|plugins| !plugins.is_empty()),
        skills: profile.and_then(|profile| profile.launch.skills.clone()).map(Skills::List),
        // A managed profile that works only through MCP tools (the Knowledge Graph indexer): no built-in tool (Bash, Read, Edit, Agent, Skill…)
        // is offered at all.
        tools: no_builtin_tools.then(|| Tools::List(vec![])),
        // Session tools never raise an approval card (§1.3): each one is pre-approved by name in every permission mode (`session_tools.rs`).
        allowed_tools: input.session_tools.as_ref().map(|tools| tools.allowed_tools.clone()),
        // ...and the turn-time hints that ride with them (a turn naming another chat).
        hooks: input.session_tools.as_ref().map(claude_session_tools_hooks),
        // ...and the server-level rule of every denied server (§12.1): no tool of it reaches the model.
        disallowed_tools: input.session_tools.as_ref().map(|tools| claude_disallowed_tools(&tools.deny)).filter(|rules| !rules.is_empty()),
        extra_args: (!extra_args.is_empty()).then_some(extra_args),
        stderr: input.stderr,
        spawn_claude_code_process: input.spawn_claude_code_process,
        ..Default::default()
    };

    BuiltClaudeQueryOptions {
        options,
        base_permission_mode: permission_mode.unwrap_or(PermissionMode::Default),
        effort: effective_effort,
        model: model_slug,
        profile_files,
    }
}

/// A profile chat's flag-tier settings (spec §6.0, §6.1): the account's carried runtime settings, then the chat's own keys (thinking, fast
/// mode, …), then the recipe's: the recipe wins. `deniedMcpServers` is the one list merged rather than replaced: the user's
/// server-command/URL denials (policy) and the session tools' denials both stay. Every plugin the account installed or the project enables is
/// switched off; the profile's own load by path and are unaffected.
fn build_profile_files(launch: &ClaudeProfileLaunch, chat_settings: &Doc) -> ClaudeProfileLaunchContents {
    let carried = &launch.carried_settings;
    let denied: Vec<Value> =
        [carried, chat_settings].into_iter().filter_map(|from| from.get("deniedMcpServers")?.as_array()).flatten().cloned().collect();
    // The chat's NODE_OPTIONS joins the carried env rather than replacing it.
    let mut env = Doc::new();
    for own in [carried, chat_settings].into_iter().filter_map(|from| from.get("env")) {
        json::spread(&mut env, own);
    }
    // One file here, so the CLI's own per-model merge of the two never happens: done by hand.
    let mut model_settings = json::record(carried.get("modelSettings")).cloned().unwrap_or_default();
    for (model, own) in json::record(chat_settings.get("modelSettings")).into_iter().flatten() {
        let merged = match (model_settings.get(model), own) {
            (Some(Value::Object(before)), Value::Object(_)) => {
                let mut merged = before.clone();
                json::spread(&mut merged, own);
                Value::Object(merged)
            }
            _ => own.clone(),
        };
        model_settings.insert(model.clone(), merged);
    }
    let mut settings = carried.clone();
    settings.extend(chat_settings.clone());
    if !model_settings.is_empty() {
        settings.insert("modelSettings".into(), model_settings.into());
    }
    if !env.is_empty() {
        settings.insert("env".into(), env.into());
    }
    if !denied.is_empty() {
        settings.insert("deniedMcpServers".into(), denied.into());
    }
    if !launch.disabled_plugin_ids.is_empty() {
        let mut off: Doc = launch.disabled_plugin_ids.iter().map(|id| (id.clone(), false.into())).collect();
        json::order_keys(&mut off);
        settings.insert("enabledPlugins".into(), off.into());
    }
    settings.insert("hooks".into(), json::to_value(&launch.hooks));
    settings.insert("autoMemoryEnabled".into(), false.into());
    settings.insert("syncClaudeAiSkills".into(), false.into());
    settings.insert("syncClaudeAiPlugins".into(), false.into());
    settings.insert("disableClaudeAiConnectors".into(), true.into());
    if launch.disable_workflows {
        settings.insert("disableWorkflows".into(), true.into());
    }
    // The project's servers and the profile's are one JS object there: integer-like names first.
    let mut servers: Doc = launch.mcp_servers.iter().map(|(name, def)| (name.clone(), Value::Object(def.clone()))).collect();
    json::order_keys(&mut servers);
    let mcp_config = (!servers.is_empty()).then(|| Doc::from_iter([("mcpServers".to_owned(), servers.into())]));
    ClaudeProfileLaunchContents { settings, mcp_config }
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
    let mut env = input.env;
    // Connected claude.ai MCP servers are discovered outside filesystem config; disable them independently for this health check.
    env.insert("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into());
    // A noninteractive health check cannot learn anything from IDE discovery, and skipping it avoids a process tree per refresh.
    env.insert("CLAUDE_CODE_AUTO_CONNECT_IDE".into(), "0".into());
    env.insert("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL".into(), "1".into());
    Options {
        persist_session: Some(false),
        path_to_claude_code_executable: Some(input.executable_path),
        abort_controller: Some(input.abort_controller),
        // Filesystem setting sources are kept so slash-command discovery is the real merged list the CLI would use...
        setting_sources: Some(vec![SettingSource::User, SettingSource::Project, SettingSource::Local]),
        // ...but the user's hooks must not run on a health check.
        settings: Some(json!({ "disableAllHooks": true })),
        allowed_tools: Some(vec![]),
        mcp_servers: Some(IndexMap::new()),
        strict_mcp_config: Some(true),
        env: Some(env),
        cwd: input.cwd,
        stderr: Some(input.stderr.unwrap_or_else(|| Rc::new(|_| {}))),
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "launch_options_test.rs"]
mod launch_options_test;
