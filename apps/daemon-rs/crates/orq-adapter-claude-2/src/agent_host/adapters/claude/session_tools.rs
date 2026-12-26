//! Port of apps/daemon/src/agent-host/adapters/claude/session-tools.ts
//!
//! Claude adapter: the `orquester` session-tool server (design 2026-10-14 §1.2, §1.3; unified MCP design 2026-10-15 §9.3, §9.4, §12.1).
//!
//! An in-process SDK server (`mcpServers.orquester = {type: "sdk", name, instance}`) bound to its thread when the session launches: no
//! network and no credential. SDK 0.3.278 serialises `mcpServers` into `--mcp-config` argv for every server type but this one, which
//! crosses as `{type: "sdk", name}` and is served over the SDK's control channel.
//!
//! The instance is the host's own `orquester` server (`session_tools/mcp_server.rs`): it advertises the same JSON schema and forwards the
//! arguments raw; the daemon is the one validator.
//!
//! **The list is the thread's** (its manifest), and it changes IN-SESSION: Claude Code 2.1.285 re-lists on
//! `notifications/tools/list_changed` from an in-process server (Task 6 probe), so a new list the daemon pushes mid-chat reaches the
//! model's next request ([`ClaudeSessionToolsLaunch::names`] follows it, for `can_use_tool`).
//!
//! Pre-approved in every permission mode: `allowed_tools` names each launched tool (`mcp__orquester__<tool>`), so the CLI never asks, and
//! `can_use_tool` short-circuits the session's current names should it ask anyway (`session.rs`, a tool turned on later included). Each
//! tool, never the server-wide `mcp__orquester` rule.
//!
//! **Denials (§12.1).** Every MCP server the manifest names is denied twice over: `disallowed_tools` `mcp__<name>` (the server-level rule;
//! probed: it removes every tool of the server from the model's context) and the flag-settings `deniedMcpServers: [{serverName}]` (probed:
//! the server is never even connected, the SDK's own server untouched). A user-config server named `orquester` is ALWAYS denied this way:
//! probed, such a server and ours race, and its tools can land in our very `mcp__orquester__*` namespace, where by-name pre-approval would
//! wave them through.
use claude_sdk::{HookCallbackMatcher, HookEvent, McpSdkServerConfigWithInstance};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_session_tools_2::agent_host::session_tools::SessionToolsHost;
use rt::Result;
use rt::abort::AbortSignal;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// True for one of `names` (bare) as Claude names it.
pub fn is_claude_session_tool(tool_name: &str, names: &IndexSet<String>) -> bool {
    todo!()
}

/// What `build_claude_query_options` attaches. A clone is the same launch.
#[derive(Clone)]
pub struct ClaudeSessionToolsLaunch {
    pub server: McpSdkServerConfigWithInstance,
    /// The "Orquester" instruction block, appended to the system prompt.
    pub instructions: String,
    /// `allowedTools`: each launched tool by its Claude name.
    pub allowed_tools: Vec<String>,
    /// The MCP servers the manifest denies in this chat (§12.1), by their config names.
    pub deny: Vec<String>,
    /// What [`Self::names`] reads.
    pub names: Rc<dyn Fn() -> Rc<IndexSet<String>>>,
    /// What [`Self::release`] runs.
    pub release: Rc<dyn Fn()>,
}

impl ClaudeSessionToolsLaunch {
    /// The bare names the session advertises NOW (an in-session refresh moves them).
    pub fn names(&self) -> Rc<IndexSet<String>> {
        (self.names)()
    }

    /// The session ended: it advertises nothing any more. Idempotent.
    pub fn release(&self) {
        (self.release)();
    }
}

/// `disallowedTools` for a launch's denials: the server-level rule of each denied server but ours.
pub fn claude_disallowed_tools(deny: &[String]) -> Vec<String> {
    todo!()
}

/// One entry of the flag settings' `deniedMcpServers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDeniedMcpServer {
    pub server_name: String,
}

/// The flag settings' `deniedMcpServers`: every denied server, and always a user server named `orquester`.
pub fn claude_denied_mcp_servers(deny: &[String]) -> Vec<ClaudeDeniedMcpServer> {
    todo!()
}

/// What the thread's fallback is keyed on (agent `claude`, its account home, its project): `SessionToolsLaunch` without its `agent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSessionToolsLaunchKey {
    /// `"system"` or the managed account id (`launch_home_key`).
    pub home: String,
    pub project: String,
}

/// [`create_claude_session_tools_launch`]'s argument.
#[derive(Clone)]
pub struct CreateClaudeSessionToolsLaunchInput {
    pub session_tools: Rc<dyn SessionToolsHost>,
    pub thread_id: String,
    pub launch: ClaudeSessionToolsLaunchKey,
    /// The session's own life: see [`create_claude_session_tools_launch`].
    pub signal: AbortSignal,
}

/// The server for one thread's session. `signal` is the session's own life: a stopped session aborts every call it still has in flight,
/// besides the per-call cancel the CLI sends on an interrupt. Fails with `SessionToolsDenialsUnknownError`.
pub async fn create_claude_session_tools_launch(input: CreateClaudeSessionToolsLaunchInput) -> Result<ClaudeSessionToolsLaunch> {
    todo!()
}

/// The SDK hooks a chat with session tools gets (`Options::hooks`): a user turn that refers to another chat is told, as the turn's
/// `additionalContext` (never its text), that Orquester can read that chat, only while `search_sessions` is advertised to it
/// (`session_tools/mention_hint.rs`). Reads only [`ClaudeSessionToolsLaunch::names`], at each turn.
pub fn claude_session_tools_hooks(launch: &ClaudeSessionToolsLaunch) -> IndexMap<HookEvent, Vec<HookCallbackMatcher>> {
    todo!()
}
