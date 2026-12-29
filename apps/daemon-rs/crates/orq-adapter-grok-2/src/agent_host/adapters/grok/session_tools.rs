//! Port of apps/daemon/src/agent-host/adapters/grok/session-tools.ts
//!
//! Grok adapter: the `orquester` session-tool server.
//!
//! - **Transport.** An ACP `McpServer` entry of type `http` on both `session/new` and `session/load`. The credential rides the
//!   entry's `headers`, a protocol frame, never argv or a file; the raw-frame redaction masks every `headers` value structurally
//!   (`acp/redact.rs`). Verified against grok 1.0.46: it reached the endpoint with exactly this header, advertised the tools as
//!   `orquester__<tool>`, and wrote the credential to no file of its home. The `GROK_CONFIG_PATH` overlay cannot carry MCP
//!   (`launch.rs`), so the protocol is the only way in.
//! - **Instructions.** `session/new`'s `_meta.rules`: "extra rules appended to the system prompt". Also sent on `session/load`, where
//!   a CLI that keeps the session's first system prompt may ignore it; the tool descriptions carry the full guidance either way. Grok
//!   stores them in the session's `system_prompt.txt` and as its history's `type: "system"` entry, and a `session/load` replays no frame
//!   carrying them.
//! - **The list** is the thread's manifest, served per request by the endpoint; Grok 1.0.46 ignores
//!   `notifications/tools/list_changed`, so a changed list reaches it through a session restart.
//! - **Denials.** Neither the overlay nor an argv `--deny MCPTool(...)` rule keeps a user server from connecting. What does
//!   (probed on 1.0.46, twice): an ACP `mcpServers` entry REPLACES the user-config server of the same name. So each denied server is
//!   shadowed by a same-named entry pointing at the host's inert endpoint (`/mcp/denied`: no tools, every call refused). The same
//!   rule is why a user server named `orquester` never shadows ours.
//! - **Approvals.** A `session/request_permission` for one of the REGISTERED tools is answered `allow_once` without a card
//!   (`session.rs`), by name, so a user's own server that shares the `orquester` name is never waved through.
use indexmap::IndexSet;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{HttpHeader, McpServer, McpServerHttp, McpServerStdio, ToolCallUpdate};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::McpBridgeArgv;
use orq_api_agent_chat_13::api_pkg::agent_chat::{GROK_USE_TOOL_NAME, SESSION_TOOLS_SERVER_NAME, parse_session_tool_name};
use rt::json::record;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a Grok session is given when session tools are on. No `Debug`: `authorization` is a credential.
#[derive(Clone, Default)]
pub struct GrokSessionToolsLaunch {
    /// Our endpoint; absent when no credential could be issued (no tools, the denials still apply).
    pub url: Option<String>,
    /// `Bearer <credential>`; with `url`.
    pub authorization: Option<String>,
    /// The "Orquester" instruction block; "" for none.
    pub instructions: String,
    /// The registered tools' bare names: only these are answered without a card.
    pub tool_names: IndexSet<String>,
    /// MCP servers to deny in this session, by their config names.
    pub deny: Option<Vec<String>>,
    /// The inert endpoint a denied name is shadowed with (`…/mcp/denied`); else [`GROK_UNREACHABLE_SHADOW_URL`].
    pub denied_url: Option<String>,
}

/// The shadow's URL when the host's endpoint is not up: nothing listens there, so the shadowed server fails to connect, and the
/// user's same-named server is still replaced (fail closed).
pub const GROK_UNREACHABLE_SHADOW_URL: &str = "http://127.0.0.1:9/mcp/denied";

/// boxes: a session whose CLI runs in a box. Ours is a stdio server there (`orq-agent mcp-bridge <serverId>`,
/// the endpoint and its credential held on the host) and the user's own servers that must run on the host are same-named stdio
/// entries of the bridge. A denied name's shadow points at the host's loopback, which the box cannot reach: it still replaces the
/// user's server and connects to nothing (fail closed).
#[derive(Clone, Default)]
pub struct GrokBoxMcpServers {
    pub session_tools_bridge: Option<McpBridgeArgv>,
    pub bridged: Vec<McpServer>,
}

fn server_name(server: &McpServer) -> &str {
    match server {
        McpServer::Http(server) => &server.name,
        McpServer::Sse(server) => &server.name,
        McpServer::Stdio(server) => &server.name,
    }
}

fn http_server(name: &str, url: &str, headers: Vec<HttpHeader>) -> McpServer {
    McpServer::Http(McpServerHttp { meta: None, headers, name: name.to_owned(), url: url.to_owned() })
}

/// The `mcpServers` list for `session/new` / `session/load`: ours, the denials' shadows, then the box's bridged ones.
pub fn grok_session_mcp_servers(launch: Option<&GrokSessionToolsLaunch>, r#box: Option<&GrokBoxMcpServers>) -> Vec<McpServer> {
    let bridged = r#box.map(|r#box| r#box.bridged.as_slice()).unwrap_or_default();
    let Some(launch) = launch else { return bridged.to_vec() };
    let denied_url = launch.denied_url.as_deref().unwrap_or(GROK_UNREACHABLE_SHADOW_URL);
    let own = launch.url.as_deref().zip(launch.authorization.as_deref()).map(|(url, authorization)| {
        match r#box.and_then(|r#box| r#box.session_tools_bridge.as_ref()) {
            Some(bridge) => McpServer::Stdio(McpServerStdio {
                meta: None,
                args: bridge.args.clone(),
                command: bridge.command.clone(),
                env: Vec::new(),
                name: SESSION_TOOLS_SERVER_NAME.to_owned(),
            }),
            None => {
                let header = HttpHeader { meta: None, name: "Authorization".to_owned(), value: authorization.to_owned() };
                http_server(SESSION_TOOLS_SERVER_NAME, url, vec![header])
            }
        }
    });
    // Without our own entry, a user's `orquester` would load: shadow it too.
    let mut names: IndexSet<&str> = launch.deny.iter().flatten().map(String::as_str).collect();
    if own.is_none() {
        names.insert(SESSION_TOOLS_SERVER_NAME);
    } else {
        names.shift_remove(SESSION_TOOLS_SERVER_NAME);
    }
    let shadows = names.into_iter().filter(|name| !name.is_empty()).map(|name| http_server(name, denied_url, Vec::new()));
    let mut servers: Vec<McpServer> = own.into_iter().chain(shadows).collect();
    // boxes: a bridged server never displaces ours or a denial's shadow.
    let ours = servers.len();
    let free = |server: &&McpServer| !servers[..ours].iter().any(|taken| server_name(taken) == server_name(server));
    let added: Vec<McpServer> = bridged.iter().filter(free).cloned().collect();
    servers.extend(added);
    servers
}

/// `session/new`'s `_meta`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokSessionMeta {
    pub rules: String,
}

/// `session/new`'s (and `session/load`'s) `_meta` for the instruction block, or `None`.
pub fn grok_session_meta(launch: Option<&GrokSessionToolsLaunch>) -> Option<GrokSessionMeta> {
    let instructions = &launch?.instructions;
    (!instructions.is_empty()).then(|| GrokSessionMeta { rules: instructions.clone() })
}

/// The fields of a `ToolCallUpdate` a session tool is recognised by.
#[derive(Clone, Copy, Debug, Default)]
pub struct GrokToolCallView<'a> {
    pub title: Option<&'a str>,
    /// The call's `_meta`.
    pub meta: Option<&'a Value>,
    pub raw_input: Option<&'a Value>,
}

impl<'a> From<&'a ToolCallUpdate> for GrokToolCallView<'a> {
    fn from(call: &'a ToolCallUpdate) -> Self {
        Self { title: call.title.as_ref().and_then(Option::as_deref), meta: call.meta.as_ref(), raw_input: call.raw_input.as_ref() }
    }
}

/// The bare session-tool name a tool call names, or `None`. Grok names an MCP tool `server__tool`; the name is read off
/// `_meta["x.ai/tool"]` and, failing that, the title, each only as an exact spelling, never a substring. The model reaches MCP tools
/// through Grok's `use_tool` meta-tool (fixture 32), so a `use_tool` call's `rawInput.tool_name` is read too, only when the call is
/// `use_tool` by its vendor block, its title, or (`uses_tool`) an earlier frame's vendor block: a native tool whose arguments happen
/// to hold a `tool_name` names nothing. A file-backed `use_tool` may carry no `tool_name`; it is then no session tool's, and asks
/// (fail closed).
pub fn grok_session_tool_name(tool_call: Option<GrokToolCallView<'_>>, uses_tool: bool) -> Option<String> {
    let call = tool_call?;
    let vendor = call.meta.and_then(|meta| record(meta.get("x.ai/tool")));
    let vendor_text = |key: &str| vendor?.get(key)?.as_str();
    let (name, namespace) = (vendor_text("name"), vendor_text("namespace"));
    let qualified = namespace.zip(name).map(|(namespace, name)| format!("{namespace}__{name}"));
    let uses_tool = uses_tool || name == Some(GROK_USE_TOOL_NAME) || call.title == Some(GROK_USE_TOOL_NAME);
    let tool_name = call.raw_input.filter(|_| uses_tool).and_then(|raw_input| raw_input.get("tool_name")?.as_str());
    [name, call.title, qualified.as_deref(), tool_name].into_iter().flatten().find_map(parse_session_tool_name).map(str::to_owned)
}

/// True when a tool call is a session tool's (any name, for the timeline's classification).
pub fn is_grok_session_tool_call(tool_call: Option<GrokToolCallView<'_>>, uses_tool: bool) -> bool {
    grok_session_tool_name(tool_call, uses_tool).is_some()
}
