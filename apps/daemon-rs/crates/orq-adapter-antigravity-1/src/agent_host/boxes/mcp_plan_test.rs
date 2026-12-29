//! Port of apps/daemon/src/agent-host/boxes/mcp-plan.test.ts
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{
    CodexBridgedMcpServer, CodexSessionToolsLaunch, codex_box_mcp_overrides, codex_session_tools_config,
};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{McpServer, McpServerStdio};
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::{GrokBoxMcpServers, GrokSessionToolsLaunch, grok_session_mcp_servers};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::McpBridgeTarget;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{
    McpBridgeArgv, McpServerSpec, McpServerTransport, PlanMcpBridgesInput, claude_mcp_spec, is_loopback_url, open_code_mcp_spec,
    plan_mcp_bridges, toml_mcp_spec,
};
use orq_api_1::api_pkg::box_protocol::BoxSysInfo;
use rt::json;
use serde_json::json;

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}
fn record(entries: &[(&str, &str)]) -> IndexMap<String, String> {
    entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}
fn stdio(command: &str, args: &[&str], env: &[(&str, &str)]) -> McpServerSpec {
    McpServerSpec {
        command: Some(command.to_owned()),
        args: Some(list(args)),
        env: Some(record(env)),
        ..McpServerSpec::new("gh", McpServerTransport::Stdio)
    }
}
fn bridge(id: &str) -> McpBridgeArgv {
    McpBridgeArgv { command: "/opt/orq-agent".to_owned(), args: list(&["mcp-bridge", id]) }
}

/// each CLI's config shape reads into one spec; disabled and in-process entries are not servers
#[test]
fn each_config_shape_reads_into_one_spec() {
    assert_eq!(
        claude_mcp_spec("gh", &json!({ "command": "gh-mcp", "args": ["--stdio"], "env": { "T": "x" } })),
        Some(stdio("gh-mcp", &["--stdio"], &[("T", "x")]))
    );
    assert_eq!(
        claude_mcp_spec("web", &json!({ "type": "http", "url": "https://x/mcp", "headers": { "A": "b" } })),
        Some(McpServerSpec {
            url: Some("https://x/mcp".to_owned()),
            headers: Some(record(&[("A", "b")])),
            ..McpServerSpec::new("web", McpServerTransport::Http)
        })
    );
    assert_eq!(claude_mcp_spec("orq", &json!({ "type": "sdk", "name": "orq" })), None);
    // Codex: `env_vars` and `bearer_token_env_var` name the CLI's own variables.
    assert_eq!(
        toml_mcp_spec("gh", &json!({ "command": "gh-mcp", "env_vars": ["GH_TOKEN"] }), &record(&[("GH_TOKEN", "ghp")])),
        Some(stdio("gh-mcp", &[], &[("GH_TOKEN", "ghp")]))
    );
    let api = toml_mcp_spec("api", &json!({ "url": "http://localhost:9/mcp", "bearer_token_env_var": "API" }), &record(&[("API", "k")]));
    assert_eq!(api.and_then(|api| api.headers), Some(record(&[("Authorization", "Bearer k")])));
    assert_eq!(toml_mcp_spec("off", &json!({ "command": "x", "enabled": false }), &IndexMap::new()), None);
    assert_eq!(
        open_code_mcp_spec("gh", &json!({ "type": "local", "command": ["gh-mcp", "--stdio"], "environment": { "T": "x" } })),
        Some(stdio("gh-mcp", &["--stdio"], &[("T", "x")]))
    );
    assert_eq!(open_code_mcp_spec("off", &json!({ "type": "local", "command": ["x"], "disabled": true })), None);
}

/// the plan: stdio, loopback and secret-header servers are bridged; internet ones go direct; Run in box stays
#[test]
fn plan_bridges_what_must_stay_here() {
    assert!(is_loopback_url("http://127.0.0.1:3000/mcp"));
    assert!(is_loopback_url("http://[::1]:3000/mcp"));
    assert!(is_loopback_url("http://app.localhost/mcp"));
    assert!(!is_loopback_url("https://mcp.example.com/mcp"));
    let run = |name: &str, command: &str| McpServerSpec { command: Some(command.to_owned()), ..McpServerSpec::new(name, McpServerTransport::Stdio) };
    let web = |name: &str, transport: McpServerTransport, url: &str, headers: &[(&str, &str)]| McpServerSpec {
        url: Some(url.to_owned()),
        headers: Some(record(headers)),
        ..McpServerSpec::new(name, transport)
    };
    let servers = [
        run("stdio", "s"),
        web("loop", McpServerTransport::Http, "http://localhost:7/mcp", &[]),
        web("secret", McpServerTransport::Sse, "https://mcp.example.com/sse", &[("Authorization", "Bearer t")]),
        web("public", McpServerTransport::Http, "https://mcp.example.com/mcp", &[]),
        run("linter", "lint-mcp"),
    ];
    let sys = BoxSysInfo { agent_path: "/opt/orq-agent".to_owned(), ..Default::default() };
    let plan = plan_mcp_bridges(&servers, PlanMcpBridgesInput { run_in_box: &IndexSet::from(["linter".to_owned()]), sys: &sys });
    let transport = |target: &McpBridgeTarget| json::get_str(&json::to_value(target), &["transport"]).unwrap_or_default().to_owned();
    let bridged: Vec<_> = plan.bridged.iter().map(|server| (server.name.clone(), transport(&server.target))).collect();
    let expected = [("stdio", "stdio"), ("loop", "http"), ("secret", "sse")];
    assert_eq!(bridged, expected.map(|(name, transport)| (name.to_owned(), transport.to_owned())));
    let names = |servers: &[McpServerSpec]| servers.iter().map(|server| server.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&plan.direct), ["public"]);
    assert_eq!(names(&plan.in_box), ["linter"]);
}

/// Codex box overrides: a stdio server keeps its name, its env blanked; an HTTP one is switched off and bridged beside
#[test]
fn codex_box_overrides() {
    let bridged = |name: &str, id: &str, transport: McpServerTransport, env_keys: &[&str]| CodexBridgedMcpServer {
        name: name.to_owned(),
        command: "/opt/orq-agent".to_owned(),
        args: list(&["mcp-bridge", id]),
        transport,
        env_keys: list(env_keys),
    };
    let servers = [bridged("gh", "id1", McpServerTransport::Stdio, &["GH_TOKEN"]), bridged("local", "id2", McpServerTransport::Http, &[])];
    let overrides = codex_box_mcp_overrides(&servers, &[]);
    let launch = CodexSessionToolsLaunch { url: "http://127.0.0.1:41000/mcp".to_owned(), bridge: Some(bridge("id0")), ..Default::default() };
    let config = codex_session_tools_config(&launch, Some(&overrides));
    // Ours rides the bridge: no URL and no bearer variable reach the box.
    let own = &config["mcp_servers.orquester"];
    assert_eq!(own["command"], "/opt/orq-agent");
    assert_eq!(own["args"], json!(["mcp-bridge", "id0"]));
    assert_eq!(own["default_tools_approval_mode"], "approve");
    assert_eq!(own.get("url"), None);
    assert_eq!(own.get("bearer_token_env_var"), None);
    assert_eq!(
        config["mcp_servers.gh"],
        json!({ "command": "/opt/orq-agent", "args": ["mcp-bridge", "id1"], "env": { "GH_TOKEN": "" }, "env_vars": [] })
    );
    assert_eq!(config["mcp_servers.local.enabled"], false);
    assert_eq!(config["mcp_servers.local_host"], json!({ "command": "/opt/orq-agent", "args": ["mcp-bridge", "id2"] }));
}

/// Grok in a box: ours and the user's host-run servers are stdio entries of the bridge; a denial's shadow still wins its name
#[test]
fn grok_box_servers() {
    let bridged = |name: &str, id: &str| {
        let McpBridgeArgv { command, args } = bridge(id);
        McpServer::Stdio(McpServerStdio { name: name.to_owned(), command, args, env: Vec::new(), meta: None })
    };
    let launch = GrokSessionToolsLaunch {
        url: Some("http://127.0.0.1:41000/mcp".to_owned()),
        authorization: Some("Bearer cred".to_owned()),
        deny: Some(list(&["blocked"])),
        denied_url: Some("http://127.0.0.1:41000/mcp/denied".to_owned()),
        ..Default::default()
    };
    let in_box = GrokBoxMcpServers { session_tools_bridge: Some(bridge("id0")), bridged: vec![bridged("gh", "id1"), bridged("blocked", "id2")] };
    let servers = grok_session_mcp_servers(Some(&launch), Some(&in_box));
    assert_eq!(
        json::to_value(&servers),
        json!([
            { "name": "orquester", "command": "/opt/orq-agent", "args": ["mcp-bridge", "id0"], "env": [] },
            { "type": "http", "name": "blocked", "url": "http://127.0.0.1:41000/mcp/denied", "headers": [] },
            { "name": "gh", "command": "/opt/orq-agent", "args": ["mcp-bridge", "id1"], "env": [] },
        ])
    );
    assert!(!json::stringify(&servers).contains("Bearer cred"));
}
