//! Port of apps/daemon/src/agent-host/boxes/mcp-plan.ts
//!
//! Box MCP bridge: what happens to each MCP server a box chat's CLI is configured with.
//!
//! - **Bridged** (the default for anything that must run, or reach, HERE): a stdio server, whose command and secrets stay on the
//!   host; an HTTP server on host loopback, which the box cannot reach; an HTTP server whose headers are secrets. The box's config
//!   names `orq-agent mcp-bridge <serverId>` instead, under the SAME name, so the agent sees exactly the tools it sees on the host.
//! - **In box**: a server the owner switched to "Run in box". Its secrets reach the box in process env only (each CLI's adapter does
//!   that its own way).
//! - **Direct**: an internet HTTP server without secret headers, reached from the box as configured.
//!
//! Pure: the per-CLI readers turn each config shape into a [`McpServerSpec`] and each adapter writes the plan back in its own format.
use super::mcp_bridge_registry::{McpBridgeHttpTarget, McpBridgeHttpTransport, McpBridgeStdioTarget, McpBridgeTarget, new_mcp_bridge_server_id};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxSysInfo;
use rt::Env;
use rt::url::Url;
use serde_json::Value;

rt::string_enum! {
    /// [`McpServerSpec::transport`].
    pub enum McpServerTransport { Stdio = "stdio", Http = "http", Sse = "sse" }
}

/// One MCP server, whatever CLI config it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerSpec {
    pub name: String,
    pub transport: McpServerTransport,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<IndexMap<String, String>>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub headers: Option<IndexMap<String, String>>,
    /// Host path of the file whose token every request carries (Grok's `bearer_token_file`).
    pub bearer_token_file: Option<String>,
}
impl McpServerSpec {
    /// `{ name, transport }`: every optional field absent.
    pub fn new(name: impl Into<String>, transport: McpServerTransport) -> Self {
        Self { name: name.into(), transport, command: None, args: None, env: None, cwd: None, url: None, headers: None, bearer_token_file: None }
    }
}

/// A server that stays on this machine, and its stand-in in the box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpBridgedServer {
    pub name: String,
    pub server_id: String,
    pub target: McpBridgeTarget,
    /// What the box's config runs instead.
    pub command: String,
    pub args: Vec<String>,
}

/// What [`plan_mcp_bridges`] decides, each list in the servers' order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpBridgePlan {
    pub bridged: Vec<McpBridgedServer>,
    pub in_box: Vec<McpServerSpec>,
    pub direct: Vec<McpServerSpec>,
}

/// The scalar entries of an object as strings, those without a name left out; empty for anything else.
fn string_record(value: Option<&Value>) -> IndexMap<String, String> {
    let entries = value.and_then(Value::as_object).into_iter().flatten();
    entries
        .filter(|(key, entry)| !key.is_empty() && (entry.is_string() || entry.is_number() || entry.is_boolean()))
        .map(|(key, entry)| (key.clone(), rt::json::string(entry)))
        .collect()
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// True for a URL whose host is this machine's loopback (or the any-address).
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else { return false };
    let host = rt::re!(r"^\[|\]$", "g").replace(url.hostname(), "").to_lowercase();
    host == "localhost" || host.ends_with(".localhost") || host == "::1" || host == "0.0.0.0" || host.starts_with("127.")
}

/// What [`mcp_bridge_argv`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpBridgeArgv {
    pub command: String,
    pub args: Vec<String>,
}

/// The argv a box config runs for a bridged server: `sys.agent_path` with `mcp-bridge <serverId>`.
pub fn mcp_bridge_argv(sys: &BoxSysInfo, server_id: &str) -> McpBridgeArgv {
    McpBridgeArgv { command: sys.agent_path.clone(), args: vec!["mcp-bridge".to_owned(), server_id.to_owned()] }
}

/// The second argument of [`plan_mcp_bridges`].
#[derive(Clone, Copy, Debug)]
pub struct PlanMcpBridgesInput<'a> {
    /// The names of the servers the owner switched to "Run in box".
    pub run_in_box: &'a IndexSet<String>,
    /// Only `agent_path` is read.
    pub sys: &'a BoxSysInfo,
}

/// What must stay on this machine of `server`; `None` when the box reaches it by itself, or its config cannot express it.
fn bridge_target(server: &McpServerSpec) -> Option<McpBridgeTarget> {
    let transport = match server.transport {
        McpServerTransport::Stdio => {
            return Some(McpBridgeTarget::Stdio(McpBridgeStdioTarget {
                command: server.command.clone().filter(|command| !command.is_empty())?,
                args: server.args.clone().unwrap_or_default(),
                cwd: server.cwd.clone().filter(|cwd| !cwd.is_empty()),
                env: server.env.clone().unwrap_or_default(),
            }));
        }
        McpServerTransport::Http => McpBridgeHttpTransport::Http,
        McpServerTransport::Sse => McpBridgeHttpTransport::Sse,
    };
    let url = server.url.clone().filter(|url| rt::re!(r"^https?:\/\/", "i").test(url))?;
    let headers = server.headers.clone().unwrap_or_default();
    let bearer_token_file = server.bearer_token_file.clone();
    (is_loopback_url(&url) || !headers.is_empty() || bearer_token_file.is_some())
        .then_some(McpBridgeTarget::Http(McpBridgeHttpTarget { transport, url, headers, bearer_token_file }))
}

/// Plan every server. A server the box's config cannot express (a stdio server without a command) is left as it is.
pub fn plan_mcp_bridges(servers: &[McpServerSpec], input: PlanMcpBridgesInput<'_>) -> McpBridgePlan {
    let mut plan = McpBridgePlan::default();
    for server in servers {
        if input.run_in_box.contains(&server.name) {
            plan.in_box.push(server.clone());
            continue;
        }
        let Some(target) = bridge_target(server) else {
            plan.direct.push(server.clone());
            continue;
        };
        let server_id = new_mcp_bridge_server_id();
        let McpBridgeArgv { command, args } = mcp_bridge_argv(input.sys, &server_id);
        plan.bridged.push(McpBridgedServer { name: server.name.clone(), server_id, target, command, args });
    }
    plan
}

// Readers: each CLI's config shape → McpServerSpec

/// A Claude `mcpServers` entry (`.claude.json`, `.mcp.json`, `--mcp-config`).
pub fn claude_mcp_spec(name: &str, def: &Value) -> Option<McpServerSpec> {
    let def = def.as_object()?;
    let string = |key: &str| def.get(key).and_then(Value::as_str);
    let kind = string("type");
    if matches!(kind, Some("sdk" | "claudeai-proxy" | "ws")) {
        return None;
    }
    if matches!(kind, Some("http" | "sse")) || (kind.is_none() && string("url").is_some()) {
        let transport = if kind == Some("sse") { McpServerTransport::Sse } else { McpServerTransport::Http };
        return Some(McpServerSpec {
            url: Some(string("url")?.to_owned()),
            headers: Some(string_record(def.get("headers"))),
            ..McpServerSpec::new(name, transport)
        });
    }
    Some(McpServerSpec {
        command: Some(string("command")?.to_owned()),
        args: Some(string_list(def.get("args"))),
        env: Some(string_record(def.get("env"))),
        cwd: string("cwd").map(str::to_owned),
        ..McpServerSpec::new(name, McpServerTransport::Stdio)
    })
}

/// A Codex / Grok `mcp_servers.<name>` table (`config.toml`, Codex's `config/read`). `env_vars` / `bearer_token_env_var` name
/// variables of the CLI's own environment, read from `process_env` (TS default: an empty one).
pub fn toml_mcp_spec(name: &str, entry: &Value, process_env: &IndexMap<String, String>) -> Option<McpServerSpec> {
    let entry = entry.as_object().filter(|entry| entry.get("enabled") != Some(&Value::Bool(false)))?;
    let string = |key: &str| entry.get(key).and_then(Value::as_str);
    if let Some(url) = string("url") {
        let mut headers = string_record(entry.get("http_headers"));
        headers.extend(string_record(entry.get("headers")));
        for (header, variable) in string_record(entry.get("env_http_headers")) {
            if let Some(value) = process_env.get(&variable) {
                headers.insert(header, value.clone());
            }
        }
        if let Some(token) = string("bearer_token_env_var").and_then(|variable| process_env.get(variable)) {
            headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
        }
        let transport = if string("transport") == Some("sse") { McpServerTransport::Sse } else { McpServerTransport::Http };
        return Some(McpServerSpec { url: Some(url.to_owned()), headers: Some(headers), ..McpServerSpec::new(name, transport) });
    }
    let command = string("command")?.to_owned();
    let mut env = string_record(entry.get("env"));
    for variable in string_list(entry.get("env_vars")) {
        if let Some(value) = process_env.get(&variable) {
            env.entry(variable).or_insert_with(|| value.clone());
        }
    }
    Some(McpServerSpec {
        command: Some(command),
        args: Some(string_list(entry.get("args"))),
        env: Some(env),
        cwd: string("cwd").map(str::to_owned),
        ..McpServerSpec::new(name, McpServerTransport::Stdio)
    })
}

/// `${VAR}` and `${VAR:-default}`, as the Claude and Grok CLIs expand them in an MCP definition: a bridged server's definition never reaches
/// the CLI. A variable that is not set and has no default stays as written.
pub fn expand_env_references(text: &str, env: &Env) -> String {
    rt::re!(r"\$\{([^}]+)\}", "g").replace_with(text, |found| {
        let reference = found.str(1);
        let (name, default) = reference.split_once(":-").map_or((reference, None), |(name, default)| (name, Some(default)));
        env.get(name).map(String::as_str).or(default).unwrap_or(found.text()).to_owned()
    })
}

/// `spec` with the variable references of its command, args, env, URL and headers expanded from `env`.
pub fn expand_mcp_spec(spec: McpServerSpec, env: &Env) -> McpServerSpec {
    let expand = |text: String| expand_env_references(&text, env);
    let values = |record: IndexMap<String, String>| record.into_iter().map(|(key, value)| (key, expand(value))).collect();
    McpServerSpec {
        command: spec.command.map(expand),
        args: spec.args.map(|args| args.into_iter().map(expand).collect()),
        env: spec.env.map(values),
        url: spec.url.map(expand),
        headers: spec.headers.map(values),
        ..spec
    }
}

/// An OpenCode `mcp.<name>` entry (`type: "local" | "remote"`), switched off by `enabled: false` or, without `enabled`, `disabled: true`.
pub fn open_code_mcp_spec(name: &str, entry: &Value) -> Option<McpServerSpec> {
    let entry = entry.as_object()?;
    let flag = |key: &str| entry.get(key).and_then(Value::as_bool);
    if !flag("enabled").unwrap_or(flag("disabled") != Some(true)) {
        return None;
    }
    let string = |key: &str| entry.get(key).and_then(Value::as_str);
    let kind = string("type");
    if kind == Some("remote") {
        return Some(McpServerSpec {
            url: Some(string("url")?.to_owned()),
            headers: Some(string_record(entry.get("headers"))),
            ..McpServerSpec::new(name, McpServerTransport::Http)
        });
    }
    let command = string_list(entry.get("command"));
    if kind != Some("local") {
        return None;
    }
    let (program, args) = command.split_first()?;
    Some(McpServerSpec {
        command: Some(program.clone()),
        args: Some(args.to_vec()),
        env: Some(string_record(entry.get("environment"))),
        ..McpServerSpec::new(name, McpServerTransport::Stdio)
    })
}
