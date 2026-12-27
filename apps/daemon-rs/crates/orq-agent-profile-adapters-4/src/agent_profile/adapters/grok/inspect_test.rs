//! Port of apps/daemon/src/agent-profile/adapters/grok/inspect.test.ts
use super::{InspectMcpServer, InspectPlugin, InspectPluginProvides, parse_grok_inspect};
use rt::testing::fixture;
use serde_json::json;

/// the recorded grok 1.0.34 inspect report parses into servers, skills and plugins
#[test]
fn the_recorded_inspect_report_parses_into_servers_skills_and_plugins() {
    let report = parse_grok_inspect(&fixture("grok/12-cli-text/grok-inspect.json")).expect("a report");
    let servers: Vec<(&str, &str)> = report.mcp_servers.iter().map(|server| (server.name.as_str(), server.source_type.as_str())).collect();
    assert_eq!(servers, [("serena", "configToml"), ("jira-cloud", "claudeJson"), ("agent-browser", "claudeJson")]);
    assert_eq!(report.skills[0].name, "chdb-datastore");
    assert_eq!(report.skills[0].source_type, "user");
    let hookify = InspectPlugin {
        name: "hookify".to_owned(),
        scope: Some("user".to_owned()),
        path: Some("~/.claude/plugins/marketplaces/claude-plugins-official/plugins/hookify".to_owned()),
        provides: Some(InspectPluginProvides { skills: Some(1), agents: Some(1), hooks: true, mcp_servers: Some(0) }),
    };
    assert_eq!(report.plugins[0], hookify);
}

/// plugin sources keep their plugin name; anything that is not a report is null
#[test]
fn plugin_sources_keep_their_plugin_name_and_anything_else_is_none() {
    let text = json!({
        "mcpServers": [{ "name": "p", "source": { "type": "plugin", "plugin_name": "demo", "path": "/x" } }, { "nope": true }],
        "skills": [{ "name": "s", "source": { "type": "plugin", "plugin_name": "demo", "path": "/x/skills/s/SKILL.md" } }]
    });
    let report = parse_grok_inspect(&text.to_string()).expect("a report");
    let server = InspectMcpServer {
        name: "p".to_owned(),
        transport: None,
        source_type: "plugin".to_owned(),
        source_path: Some("/x".to_owned()),
        plugin_name: Some("demo".to_owned()),
    };
    assert_eq!(report.mcp_servers, [server]);
    assert_eq!(report.plugins, []);
    assert_eq!(parse_grok_inspect("not json"), None);
    assert_eq!(parse_grok_inspect("{}"), None);
}
