//! Port of apps/daemon/src/agent-host/adapters/opencode/session-tools.ts
//!
//! OpenCode adapter: the session-tool server on a SHARED `opencode serve` (design 2026-10-14 §1.2-§1.4).
//!
//! A project's threads share one server (§3.2), and an MCP registration is the server's (per directory), not a session's. So each thread
//! registers a server of its OWN, named `orquester-<16 hex of sha256(threadId)>`, through `POST /mcp` with its credential in the
//! registration's `headers`, and each thread's session permission ruleset ends with
//!
//! ```text
//! { permission: "orquester-????????????????_*", action: "deny"  }  // every thread's tools…
//! { permission: "orquester-<own key>_*",        action: "allow" }  // …but this thread's own
//! ```
//!
//! (`OPENCODE_SESSION_TOOLS_DENY`: OpenCode's `?` matches any one character, so the deny names only the per-thread spelling, 16
//! characters then `_`, and leaves a user's own `orquester…` server alone, see `docs/orquester-mcp.md`. The deny is sent whenever the
//! host has session tools, the allow only with a grant of the thread's own.)
//!
//! Why that isolates threads, from OpenCode 1.18.34's own bundle: an MCP tool's id is `<server>_<tool>`, each sanitised to
//! `[a-zA-Z0-9_-]`; before every step the session drops every tool whose LAST matching rule of `merge(agent.permission,
//! session.permission)` is a `"*"`-pattern deny (`Permission.disabled`), so thread A's model is never offered thread B's tools at all;
//! and a subagent's child session inherits only its parent's DENY rules, so it is offered none (subagents get no session tools on
//! OpenCode). The 16-hex key is fixed-width, so one thread's allow pattern can never match another's server. The allow rule is also the
//! pre-approval of §1.3: OpenCode never asks for these tools.
//!
//! The registration lives in the server's memory only (`MCP.add` writes no config). It is made on every session start (a recycled or
//! restarted server starts empty) and re-registering the same name replaces the old credential. A session that ends revokes its
//! credential and disconnects its server, best-effort but awaited, so the thread's next start registers after it.
//!
//! The list is the thread's manifest (unified MCP §9.4), served per request by the endpoint. OpenCode 1.18.34 re-lists on
//! `notifications/tools/list_changed`, but the loopback endpoint is stateless and pushes nothing: a changed list reaches it through a
//! session restart.
//!
//! Denials (§12.1): each MCP server the manifest denies is DISCONNECTED on the session's instance (`POST /mcp/{name}/disconnect`: every
//! session there is an Orquester chat with the same config, so the same denials) and gets a LAST rule `{permission: "<name>_*", action:
//! "deny"}` (the name sanitised as OpenCode builds tool ids), so OpenCode drops every tool of it before each step. A tool id is
//! `<server>_<tool>` and OpenCode's globs have only `*` and `?`, so `remote_*` would also hide another configured server `remote_api`:
//! where such a server exists (`GET /mcp`), the rule is left out and the disconnect alone denies `remote`, exactly. Only when that
//! disconnect failed too is the over-wide rule kept (fail closed) and the overlap logged.
//!
//! Instructions ride the per-turn `system` addendum (`session.rs`), which OpenCode keeps on the message's `system` field, never in its
//! parts.
use super::http::{OpenCodeClient, OpenCodeRequestOptions};
use super::routes::open_code_routes;
use super::ruleset::{OpenCodePermissionAction, OpenCodePermissionRule, OpenCodePermissionRuleset};
use indexmap::IndexSet;
use orq_agent_host_session_tools_2::agent_host::session_tools::mention_hint::session_mention_hint;
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_session_tools_1::session_tools::contract::SESSION_TOOL_CALL_TIMEOUT_MS;
use rt::{Result, crypto};
use serde_json::{Value, json};
use std::rc::Rc;

/// [`OpenCodeSessionToolsLaunch::bridge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeSessionToolsBridge {
    pub command: Vec<String>,
}

/// What an OpenCode session is given when session tools are on. No `Debug`: the credential must not reach a log.
#[derive(Clone)]
pub struct OpenCodeSessionToolsLaunch {
    /// `orquester-<16 hex>`.
    pub server_name: String,
    pub url: String,
    /// `Bearer <credential>`.
    pub authorization: String,
    /// The "Orquester" instruction block; `""` for none.
    pub instructions: String,
    /// MCP servers to deny in this thread's session (§12.1), by their config names.
    pub deny: Option<Vec<String>>,
    /// The tools advertised at launch (OpenCode takes a new list only on restart).
    pub names: Option<IndexSet<String>>,
    /// What [`Self::revoke`] runs.
    pub revoke: Rc<dyn Fn()>,
    /// boxes (spec 2026-10-19 §8.4): the server runs in a box, so ours registers as a LOCAL server there, `orq-agent mcp-bridge
    /// <serverId>`, whose host side holds `url` and `authorization`, and no credential reaches the box.
    pub bridge: Option<OpenCodeSessionToolsBridge>,
}

impl OpenCodeSessionToolsLaunch {
    /// Revoke the credential.
    pub fn revoke(&self) {
        (self.revoke)();
    }
}

/// A server name as OpenCode spells it inside tool ids (`[a-zA-Z0-9_-]`, anything else `_`).
pub fn open_code_server_rule_name(server: &str) -> String {
    let kept = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    // One `_` per UTF-16 unit.
    server.chars().flat_map(|c| std::iter::repeat_n(if kept(c) { c } else { '_' }, c.len_utf16())).collect()
}

/// The thread's own server name on a shared OpenCode server.
pub fn open_code_session_tools_server_name(thread_id: &str) -> String {
    format!("orquester-{:.16}", crypto::sha256_hex(thread_id))
}

/// The deny that hides every thread's session tools: exactly the per-thread naming, `orquester-` + 16 characters + `_` + the tool
/// (OpenCode's wildcard maps `?` to ONE character of any kind; it has no character classes). A user's own server whose name merely starts
/// with `orquester-` keeps every tool whose id does not put a `_` exactly there, which some may; so `docs/orquester-mcp.md` suggests
/// `orquester_remote` for the external `/mcp`, a name the literal `orquester-` prefix can never match.
const OPENCODE_SESSION_TOOLS_DENY: &str = "orquester-????????????????_*";

/// What [`with_session_tool_rules`] keeps a thread to.
#[derive(Clone, Copy, Debug, Default)]
pub struct SessionToolIsolation<'a> {
    /// The host has session tools.
    pub isolate: bool,
    /// The `server_name` of the thread's own [`OpenCodeSessionToolsLaunch`].
    pub own: Option<&'a str>,
    /// Server names (config spelling) whose `<name>_*` rule is exact here ([`resolve_open_code_denials`]).
    pub deny: &'a [String],
}

/// `ruleset` with the isolation rules appended (last, so they win): the deny whenever the host HAS session tools (a thread whose own
/// grant failed must still be kept off its co-tenants' servers) and the allow of the thread's own server when it has one. Without
/// session tools at all (`isolate` false and no server) and no denial, the ruleset is returned untouched.
pub fn with_session_tool_rules(ruleset: OpenCodePermissionRuleset, isolation: SessionToolIsolation<'_>) -> OpenCodePermissionRuleset {
    use OpenCodePermissionAction::{Allow, Deny};
    let SessionToolIsolation { isolate, own, deny } = isolation;
    let denied: IndexSet<String> = deny.iter().map(|name| open_code_server_rule_name(name)).filter(|name| !name.is_empty()).collect();
    let mut rules = ruleset;
    if isolate || own.is_some() {
        rules.push(OpenCodePermissionRule::new(OPENCODE_SESSION_TOOLS_DENY, "*", Deny));
    }
    rules.extend(own.map(|own| OpenCodePermissionRule::new(format!("{own}_*"), "*", Allow)));
    // §12.1, last so nothing above re-allows them: every tool of a denied server.
    rules.extend(denied.iter().map(|name| OpenCodePermissionRule::new(format!("{name}_*"), "*", Deny)));
    rules
}

/// Of `deny`, the names whose `<name>_*` rule would also hide ANOTHER configured server's tools.
fn overlapping_denials<'a>(deny: &IndexSet<&'a str>, configured: &[String]) -> IndexSet<&'a str> {
    let overlaps = |name: &str| {
        let prefix = format!("{}_", open_code_server_rule_name(name));
        configured.iter().any(|other| other != name && open_code_server_rule_name(other).starts_with(&prefix))
    };
    deny.iter().copied().filter(|name| overlaps(name)).collect()
}

/// Deny `deny` on the session's instance (§12.1): disconnect each (best effort, bounded) and answer which names take the `<name>_*`
/// rule: every one, except an overlapping name whose disconnect worked (the rule would hide another server's tools; the disconnect
/// alone is exact). Never fails. `warn` is the host's logger: `(message, detail)`.
pub async fn resolve_open_code_denials(client: &OpenCodeClient, deny: &[String], warn: Option<&dyn Fn(&str, Option<&Value>)>) -> Vec<String> {
    let names: IndexSet<&str> = deny.iter().map(String::as_str).filter(|name| !name.is_empty()).collect();
    if names.is_empty() {
        return vec![];
    }
    let bounded = || OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.probe_ms);
    let configured: Vec<String> = match client.get::<Value>(open_code_routes::MCP, bounded()).await {
        Ok(Value::Object(status)) => status.keys().cloned().collect(),
        _ => vec![],
    };
    let overlapping = overlapping_denials(&names, &configured);
    let mut ruled = vec![];
    for name in names {
        let disconnected = client.post::<Value>(&open_code_routes::mcp_disconnect(name), bounded()).await.is_ok();
        let overlaps = overlapping.contains(name);
        if !overlaps || !disconnected {
            ruled.push(name.to_owned());
        }
        if let (true, false, Some(warn)) = (overlaps, disconnected, warn) {
            let message = "opencode: a denied MCP server could not be disconnected; its deny rule also hides a server whose name extends it";
            warn(message, Some(&json!({ "name": name })));
        }
    }
    ruled
}

/// `POST /mcp`: register (or re-register) the thread's server on its directory's instance.
pub async fn register_open_code_session_tools(client: &OpenCodeClient, launch: &OpenCodeSessionToolsLaunch) -> Result<()> {
    let config = match &launch.bridge {
        // boxes: a local server in the box; the bridge's host side carries the credential.
        Some(bridge) => json!({ "type": "local", "command": bridge.command, "enabled": true, "timeout": SESSION_TOOL_CALL_TIMEOUT_MS }),
        None => json!({
            "type": "remote",
            "url": launch.url,
            "headers": { "Authorization": launch.authorization },
            // Never probe the loopback endpoint for OAuth: the bearer is the auth.
            "oauth": false,
            "enabled": true,
            // Per-request timeout, tool calls included (OpenCode 1.18.34: the server's own `timeout`, else `experimental.mcp_timeout`,
            // else the MCP SDK's 60 s). A session tool that waits for the user (`request_secret`) ends its own wait first.
            "timeout": SESSION_TOOL_CALL_TIMEOUT_MS,
        }),
    };
    let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.session_open_ms);
    client.post::<Value>(open_code_routes::MCP, options.body(&json!({ "name": launch.server_name, "config": config }))).await?;
    Ok(())
}

/// `POST /mcp/{name}/disconnect`: best-effort, bounded, never fails. Awaited by the session's stop: a relaunch of the thread
/// re-registers the SAME name, and only the ordering (stop, then start) keeps a late disconnect from disabling the fresh registration.
pub async fn disconnect_open_code_session_tools(client: &OpenCodeClient, server_name: &str) {
    // The credential is already revoked; a server that cannot be told only keeps a dead connection until it is recycled.
    let options = OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.probe_ms);
    let _ = client.post::<Value>(&open_code_routes::mcp_disconnect(server_name), options).await;
}

/// The per-turn `system` addendum with the instruction block appended, then, for a turn whose `text` refers to another chat while
/// `search_sessions` is advertised, Orquester's hint (`session_tools/mention_hint.rs`): beside the user's parts, never in them.
pub fn with_session_tool_instructions(system: &str, launch: Option<&OpenCodeSessionToolsLaunch>, text: &str) -> String {
    let mut addendum = system.to_owned();
    let Some(launch) = launch else { return addendum };
    if !launch.instructions.is_empty() {
        addendum = format!("{addendum}\n\n{}", launch.instructions);
    }
    let advertised = launch.names.as_ref().is_some_and(|names| names.contains("search_sessions"));
    match advertised.then(|| session_mention_hint(text)).flatten() {
        Some(hint) => format!("{addendum}\n\n{hint}"),
        None => addendum,
    }
}

#[cfg(test)]
#[path = "session_tools_test.rs"]
mod session_tools_test;
