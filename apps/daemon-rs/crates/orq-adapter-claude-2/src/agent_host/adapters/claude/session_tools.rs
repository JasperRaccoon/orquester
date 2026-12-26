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
use claude_sdk::{HookCallbackMatcher, HookEvent, McpSdkServerConfigWithInstance, hook_callback};
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::Tool;
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::{
    InvokeSessionTool, SessionToolInvocation, SessionToolsListSource, SessionToolsMcpServer, build_session_tools_mcp_server,
};
use orq_agent_host_session_tools_2::agent_host::session_tools::mention_hint::session_mention_hint;
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    LiveSessionToolsListener, PreparedSessionTools, SessionToolsCallInput, SessionToolsHost, SessionToolsLaunch,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, SESSION_TOOLS_SERVER_NAME};
use rt::abort::AbortSignal;
use rt::json;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Promise, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// How long a live apply waits for the CLI's own `tools/list` after the notification (Task 6 probe: 2.1.285 re-lists within ~70 ms). Past it
/// the apply answers truthfully that only a restart is certain (`next-idle`), and the host restarts the session at its next idle point.
const CLAUDE_RELIST_TIMEOUT_MS: i64 = 5_000;

const TOOL_PREFIX: &str = "mcp__orquester__";
const _: () = assert!(matches!(SESSION_TOOLS_SERVER_NAME.as_bytes(), b"orquester"));

/// True for one of `names` (bare) as Claude names it.
pub fn is_claude_session_tool(tool_name: &str, names: &IndexSet<String>) -> bool {
    tool_name.strip_prefix(TOOL_PREFIX).is_some_and(|name| names.contains(name))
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
    // Per UTF-16 unit, as a JS pattern without the `u` flag replaces.
    let safe = |c: char| {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c.to_string() } else { "_".repeat(c.len_utf16()) }
    };
    let rules = deny.iter().filter(|name| *name != SESSION_TOOLS_SERVER_NAME);
    let rules = rules.map(|name| format!("mcp__{}", name.chars().map(safe).collect::<String>()));
    rules.collect::<IndexSet<_>>().into_iter().collect()
}

/// One entry of the flag settings' `deniedMcpServers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDeniedMcpServer {
    pub server_name: String,
}

/// The flag settings' `deniedMcpServers`: every denied server, and always a user server named `orquester`.
pub fn claude_denied_mcp_servers(deny: &[String]) -> Vec<ClaudeDeniedMcpServer> {
    let names: IndexSet<&str> = std::iter::once(SESSION_TOOLS_SERVER_NAME).chain(deny.iter().map(String::as_str)).collect();
    names.into_iter().map(|name| ClaudeDeniedMcpServer { server_name: name.to_owned() }).collect()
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

/// Woken by the CLI's next `tools/list`, each true; false for one whose time runs out first.
#[derive(Default)]
struct ListWaiters(RefCell<Vec<(Deferred<bool>, Timer)>>);

impl ListWaiters {
    fn relisted(self: &Rc<Self>) -> Promise<bool> {
        let waiter = Deferred::new();
        let promise = waiter.promise();
        let (waiters, timed_out) = (Rc::downgrade(self), waiter.clone());
        let timer = set_timeout(CLAUDE_RELIST_TIMEOUT_MS, move || {
            if let Some(waiters) = waiters.upgrade() {
                waiters.0.borrow_mut().retain(|(other, _)| !other.promise().ptr_eq(&timed_out.promise()));
            }
            timed_out.resolve(false);
        });
        self.0.borrow_mut().push((waiter, timer));
        promise
    }

    fn wake(&self) {
        for (waiter, timer) in self.0.take() {
            timer.clear();
            waiter.resolve(true);
        }
    }
}

/// The thread's list, each read of it waking whoever waits for the CLI to re-list.
struct WakingListSource {
    waiters: Rc<ListWaiters>,
    source: Rc<dyn SessionToolsListSource>,
}

impl SessionToolsListSource for WakingListSource {
    fn list(&self) -> Rc<[Tool]> {
        self.waiters.wake();
        self.source.list()
    }
    fn accepts(&self, name: &str) -> bool {
        self.source.accepts(name)
    }
}
/// The server for one thread's session. `signal` is the session's own life: a stopped session aborts every call it still has in flight,
/// besides the per-call cancel the CLI sends on an interrupt. Fails with `SessionToolsDenialsUnknownError`.
pub async fn create_claude_session_tools_launch(input: CreateClaudeSessionToolsLaunchInput) -> Result<ClaudeSessionToolsLaunch> {
    let CreateClaudeSessionToolsLaunchInput { session_tools, thread_id, launch, signal } = input;
    let names: Rc<RefCell<Rc<IndexSet<String>>>> = Rc::default();
    let instance: Rc<RefCell<Option<SessionToolsMcpServer>>> = Rc::default();
    let waiters: Rc<ListWaiters> = Rc::default();
    let source = session_tools.list_source(&thread_id);
    let listener: LiveSessionToolsListener = {
        let (names, instance, waiters) = (names.clone(), instance.clone(), waiters.clone());
        Rc::new(move |next: Rc<PreparedSessionTools>| {
            names.replace(Rc::new(next.names.clone()));
            let (instance, waiters) = (instance.clone(), waiters.clone());
            Box::pin(async move {
                let connected = instance.borrow().clone().filter(|instance| instance.is_connected());
                let Some(instance) = connected else {
                    return Ok(false);
                };
                // Resolved by the CLI's own re-list (probed on 2.1.285), bounded: the caller answers truthfully.
                let listed = waiters.relisted();
                instance.tools_changed().await;
                Ok(listed.await)
            })
        })
    };
    let launch = SessionToolsLaunch { agent: AgentAdapterId::Claude, home: launch.home, project: launch.project };
    let in_process = session_tools.launch_in_process(&thread_id, launch, listener).await?;
    let (prepared, release) = (in_process.prepared, in_process.release);
    names.replace(Rc::new(prepared.names.clone()));
    let invoke: InvokeSessionTool = {
        let signal = signal.clone();
        Rc::new(move |invocation: SessionToolInvocation| {
            let result = session_tools.call(SessionToolsCallInput {
                thread_id: thread_id.clone(),
                name: invocation.name,
                arguments: invocation.arguments,
                call_id: invocation.call_id,
                signal: Some(AbortSignal::any(&[invocation.signal, signal.clone()])),
            });
            Box::pin(async move { Ok(result.await) })
        })
    };
    let server = build_session_tools_mcp_server(Rc::new(WakingListSource { waiters, source }), invoke);
    instance.replace(Some(server.clone()));
    let released = release.clone();
    signal.on_abort(move |_| released());
    Ok(ClaudeSessionToolsLaunch {
        server: McpSdkServerConfigWithInstance::new(SESSION_TOOLS_SERVER_NAME, server.instance()),
        instructions: prepared.instructions.clone(),
        allowed_tools: prepared.tools.iter().map(|tool| format!("{TOOL_PREFIX}{}", tool.name)).collect(),
        deny: prepared.deny.clone(),
        names: Rc::new(move || names.borrow().clone()),
        release,
    })
}

/// The SDK hooks a chat with session tools gets (`Options::hooks`): a user turn that refers to another chat is told, as the turn's
/// `additionalContext` (never its text), that Orquester can read that chat, only while `search_sessions` is advertised to it
/// (`session_tools/mention_hint.rs`). Reads only [`ClaudeSessionToolsLaunch::names`], at each turn.
pub fn claude_session_tools_hooks(launch: &ClaudeSessionToolsLaunch) -> IndexMap<HookEvent, Vec<HookCallbackMatcher>> {
    let names = launch.names.clone();
    let hint = hook_callback(move |input, _, _| {
        let asked = json::get_str(&input, &["hook_event_name"]) == Some("UserPromptSubmit") && names().contains("search_sessions");
        let hint = json::get_str(&input, &["prompt"]).filter(|_| asked).and_then(session_mention_hint);
        async move {
            Ok(match hint {
                Some(hint) => {
                    json!({ "hookSpecificOutput": { "hookEventName": "UserPromptSubmit", "additionalContext": hint } })
                }
                None => json!({}),
            })
        }
    });
    IndexMap::from([(HookEvent::UserPromptSubmit, vec![HookCallbackMatcher { hooks: vec![hint], ..Default::default() }])])
}

#[cfg(test)]
#[path = "session_tools_names_test.rs"]
mod session_tools_names_test;
