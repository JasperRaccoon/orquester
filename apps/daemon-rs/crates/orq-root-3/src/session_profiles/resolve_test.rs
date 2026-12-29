use super::*;
use orq_api_5::api_pkg::AgentProfileAgentId::{Claude, Codex, Grok, Opencode};
use rt::json::{from_value, to_value};
use serde_json::json;

fn item(record: Value) -> SessionProfileItemEntry {
    let mut fields = json!({ "enabled": true, "agents": "all" });
    fields.as_object_mut().unwrap().extend(record.as_object().unwrap().clone());
    SessionProfileItemEntry::Ok { record: from_value(fields).unwrap() }
}
fn source<const N: usize>(items: [Value; N]) -> SessionProfileSource {
    SessionProfileSource {
        profile_id: "p1".into(),
        revision: "4".into(),
        name: "Dev".into(),
        dir: "/profiles/p1".into(),
        settings: Default::default(),
        managed: None,
        instructions: "Be brief.".into(),
        items: items.into_iter().map(item).collect(),
        secrets: Default::default(),
        missing_content: Default::default(),
    }
}
fn skipped(profile: &ResolvedAgentProfile) -> Vec<&str> {
    let mut ids: Vec<&str> = profile.skipped.iter().filter_map(|skip| skip.item_id.as_deref()).collect();
    ids.sort_unstable();
    ids
}

/// keeps enabled items in scope for the agent, with their source paths
#[test]
fn items_in_scope() {
    let codex_only = json!({ "id": "s3", "kind": "skill", "name": "codex-only", "agents": ["codex"] });
    let resolved = resolve_for_agent(
        &source([
            json!({ "id": "s1", "kind": "skill", "name": "review", "description": "Review" }),
            json!({ "id": "s2", "kind": "skill", "name": "off", "enabled": false }),
            codex_only.clone(),
            json!({ "id": "c1", "kind": "command", "name": "git/pr" }),
        ]),
        Claude,
    );
    assert_eq!(
        to_value(&resolved.skills),
        json!([{ "id": "s1", "name": "review", "description": "Review", "dir": "/profiles/p1/skills/s1", "skillFile": "/profiles/p1/skills/s1/SKILL.md" }])
    );
    // Commands stay commands for every agent; Codex's preparer converts them.
    assert_eq!(to_value(&resolved.commands), json!([{ "id": "c1", "name": "git/pr", "file": "/profiles/p1/commands/c1.md" }]));
    assert_eq!(resolve_for_agent(&source([json!({ "id": "c1", "kind": "command", "name": "x" })]), Codex).commands.len(), 1);
    assert_eq!(resolved.instructions, "Be brief.");
    assert_eq!(resolved.skipped, []);
    let codex = resolve_for_agent(&source([codex_only]), Codex);
    assert_eq!(codex.skills.iter().map(|skill| skill.id.as_str()).collect::<Vec<_>>(), ["s3"]);
}

/// hands MCP servers their REAL secret values, and skips one whose value is missing
#[test]
fn mcp_secret_values() {
    let mcp = |id: &str, key: &str| {
        json!({ "id": id, "kind": "mcp", "name": id, "mcp": { "transport": "stdio", "command": "srv", "envKeys": [key], "advanced": { "timeout": 5 } } })
    };
    let mut source = source([mcp("m1", "TOKEN"), mcp("m2", "GONE")]);
    source.secrets = from_value(json!({ "m1": { "env": { "TOKEN": "t0k" } } })).unwrap();
    let resolved = resolve_for_agent(&source, Codex);
    assert_eq!(
        to_value(&resolved.mcp_servers),
        json!([{ "id": "m1", "name": "m1", "transport": "stdio", "command": "srv", "env": { "TOKEN": "t0k" }, "headers": {}, "advanced": { "timeout": 5 } }])
    );
    assert_eq!(skipped(&resolved), ["m2"]);
    assert!(resolved.skipped[0].reason.contains("GONE is missing"));
}

/// takes an MCP variable or header named `missing` like any other
#[test]
fn mcp_variable_named_missing() {
    let mcp = json!({ "transport": "http", "url": "https://x", "envKeys": ["missing"], "headerKeys": ["missing"] });
    let mut source = source([json!({ "id": "m1", "kind": "mcp", "name": "m1", "mcp": mcp })]);
    source.secrets = from_value(json!({ "m1": { "env": { "missing": "s3cret" }, "headers": { "missing": "h3ader" } } })).unwrap();
    let resolved = resolve_for_agent(&source, Claude);
    assert_eq!(resolved.skipped, []);
    assert_eq!(resolved.mcp_servers[0].env["missing"], "s3cret");
    assert_eq!(resolved.mcp_servers[0].headers["missing"], "h3ader");
}

/// skips an MCP transport the agent lacks, for that agent only
#[test]
fn mcp_transport_the_agent_lacks() {
    let source = source([json!({ "id": "m1", "kind": "mcp", "name": "events", "mcp": { "transport": "sse", "url": "https://x" } })]);
    assert_eq!(resolve_for_agent(&source, Claude).mcp_servers.len(), 1);
    let codex = resolve_for_agent(&source, Codex);
    assert_eq!(codex.mcp_servers, []);
    assert!(codex.skipped[0].reason.contains("no sse MCP transport"));
}

/// applies plugins and hooks to their one agent and skips an invalid single-agent scope
#[test]
fn single_agent_items() {
    let hook = |id: &str, name: &str, agents: Value, event: &str| {
        json!({ "id": id, "kind": "hook", "name": name, "agents": agents, "hook": { "event": event, "command": "n" } })
    };
    let source = source([
        hook("h1", "Stop", json!(["claude"]), "Stop"),
        hook("h2", "bad", json!("all"), "Stop"),
        hook("h3", "two", json!(["claude", "grok"]), "Stop"),
        hook("h4", "event", json!(["codex"]), "Notification"),
        json!({ "id": "p1", "kind": "plugin", "name": "sp", "agents": ["claude"], "plugin": { "marketplace": "m" } }),
        json!({ "id": "p2", "kind": "plugin", "name": "both", "agents": ["claude", "codex"], "plugin": {} }),
    ]);
    let claude = resolve_for_agent(&source, Claude);
    assert_eq!(to_value(&claude.hooks), json!([{ "id": "h1", "name": "Stop", "event": "Stop", "command": "n" }]));
    assert_eq!(to_value(&claude.plugins), json!([{ "id": "p1", "name": "sp", "marketplace": "m", "cacheDir": "/profiles/p1/plugins/p1" }]));
    assert_eq!(skipped(&claude), ["h2", "h3", "p2"]);
    let codex = resolve_for_agent(&source, Codex);
    assert_eq!(codex.hooks, []);
    assert_eq!(skipped(&codex), ["h2", "h4", "p2"]);
    assert_eq!(resolve_for_agent(&source, Opencode).plugins, []);
}

/// skips items whose content is missing and items that do not read
#[test]
fn missing_content_and_unreadable_items() {
    let mut source = source([
        json!({ "id": "s1", "kind": "skill", "name": "gone" }),
        json!({ "id": "p1", "kind": "plugin", "name": "empty", "agents": ["grok"], "plugin": {} }),
    ]);
    source.items.push(SessionProfileItemEntry::Unreadable { raw: json!({ "id": "x" }), error: "kind: Invalid".into(), id: Some("x".into()) });
    source.missing_content = ["s1", "p1"].map(String::from).into();
    let resolved = resolve_for_agent(&source, Grok);
    assert_eq!((resolved.skills.len(), resolved.plugins.len()), (0, 0));
    assert_eq!(resolved.skipped.iter().map(|skip| skip.item_id.as_deref()).collect::<Vec<_>>(), [Some("s1"), Some("p1"), Some("x")]);
}

/// ignores an agent id this build does not know
#[test]
fn an_unknown_agent_id() {
    let source = source([json!({ "id": "s1", "kind": "skill", "name": "a", "agents": ["claude", "future-agent"] })]);
    assert_eq!(resolve_for_agent(&source, Claude).skills.len(), 1);
    assert_eq!(resolve_for_agent(&source, Grok).skills.len(), 0);
}

/// honours claudeBuiltinTools: false only on a managed profile
#[test]
fn builtin_tools_of_a_managed_profile() {
    let mut source = source([]);
    source.settings = from_value(json!({ "claudeBuiltinTools": false })).unwrap();
    assert_eq!(resolve_for_agent(&source, Claude).settings.claude_builtin_tools, None, "a user profile keeps its built-in tools");
    source.managed = Some("knowledge-indexer".into());
    assert_eq!(resolve_for_agent(&source, Claude).settings.claude_builtin_tools, Some(false));
}

/// resolves the settings with their defaults, per agent
#[test]
fn settings_defaults() {
    let all = json!({ "claude": true, "codex": true, "grok": true, "opencode": true });
    let settings = |record: Value| to_value(&resolve_session_profile_settings(Some(&from_value(record).unwrap())));
    assert_eq!(to_value(&resolve_session_profile_settings(None)), json!({ "hideBuiltinSkills": all, "claudeWorkflowTool": true }));
    let mut source = source([]);
    source.settings = from_value(json!({ "hideBuiltinSkills": { "codex": false }, "claudeWorkflowTool": false })).unwrap();
    assert_eq!(to_value(&resolve_for_agent(&source, Codex).settings), json!({ "hideBuiltinSkills": false, "claudeWorkflowTool": false }));
    assert!(resolve_for_agent(&source, Grok).settings.hide_builtin_skills);
    // Values a newer build wrote (kept in the file) read as the defaults here.
    assert_eq!(
        settings(json!({ "hideBuiltinSkills": { "claude": "auto", "codex": false }, "claudeWorkflowTool": "ask" })),
        json!({ "hideBuiltinSkills": { "claude": true, "codex": false, "grok": true, "opencode": true }, "claudeWorkflowTool": true })
    );
    assert_eq!(settings(json!({ "hideBuiltinSkills": "all" }))["hideBuiltinSkills"], all);
}
