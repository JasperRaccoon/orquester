//! Port of apps/daemon/src/agent-isolation/runtime-settings.test.ts
use crate::agent_profile::adapters::grok::toml_patch::{TomlTable, parse_toml};
use orq_adapter_codex_3::agent_isolation::runtime_settings::{
    claude_runtime_settings, codex_runtime_config, grok_runtime_config, opencode_runtime_config,
};
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::jsonc::parse_jsonc_object;
use rt::json::{Map, Value};
use serde_json::json;

fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}
fn json_of(table: &TomlTable) -> Value {
    table.to_json().unwrap().into()
}

// claudeRuntimeSettings

/// keeps runtime settings and unknown keys, drops every item key
#[test]
fn claude_keeps_runtime_settings_and_unknown_keys_drops_every_item_key() {
    let settings = json!({
        "$schema": "https://json.schemastore.org/claude-code-settings.json",
        "model": "opus",
        "env": { "FOO": "1" },
        "permissions": { "allow": ["Bash(git status)"], "deny": ["Read(.env)"], "defaultMode": "acceptEdits" },
        "apiKeyHelper": "/bin/key-helper",
        "statusLine": { "type": "command", "command": "~/status.sh" },
        "outputStyle": "Explanatory",
        "enableAllProjectMcpServers": true,
        "enabledMcpjsonServers": ["repo-server"],
        "allowedMcpServers": [{ "serverName": "ok" }],
        "deniedMcpServers": [{ "serverName": "globally-off" }, { "serverUrl": "https://evil.example/*" }],
        "claudeMdExcludes": ["**/vendor/CLAUDE.md"],
        "someFutureKey": { "nested": [1, 2] },
        "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "x" }] }] },
        "disableAllHooks": true,
        "enabledPlugins": { "a@b": true },
        "extraKnownMarketplaces": { "b": { "source": { "source": "github", "repo": "o/r" } } },
        "additionalMarketplaces": {},
        "prependPlugins": [],
        "appendPlugins": [],
        "pluginConfigs": { "a@b": { "mcpServers": {} } },
        "pluginSuggestionMarketplaces": [],
        "skillOverrides": { "pdf": "off" },
        "disableBundledSkills": true,
        "syncClaudeAiSkills": true,
        "syncClaudeAiPlugins": true,
        "disableClaudeAiConnectors": false,
        "allowAllClaudeAiMcps": true,
        "managedMcpServers": { "m": { "type": "http", "url": "https://x" } },
        "autoMemoryEnabled": true,
        "autoMemoryDirectory": "~/mem",
        "autoDreamEnabled": true,
        "claudeMd": "be nice",
        "agent": "my-agent"
    });
    let expected = json!({
        "$schema": settings["$schema"],
        "model": "opus",
        "env": { "FOO": "1" },
        "permissions": settings["permissions"],
        "apiKeyHelper": "/bin/key-helper",
        "statusLine": settings["statusLine"],
        "outputStyle": "Explanatory",
        "enableAllProjectMcpServers": true,
        "enabledMcpjsonServers": ["repo-server"],
        "allowedMcpServers": [{ "serverName": "ok" }],
        "deniedMcpServers": [{ "serverUrl": "https://evil.example/*" }],
        "claudeMdExcludes": ["**/vendor/CLAUDE.md"],
        "someFutureKey": { "nested": [1, 2] }
    });
    assert_eq!(Value::Object(claude_runtime_settings(&map(settings))), expected);
}

/// removes deniedMcpServers when only serverName entries were there
#[test]
fn claude_removes_denied_mcp_servers_when_only_names_were_there() {
    let settings = map(json!({ "deniedMcpServers": [{ "serverName": "a" }], "model": "x" }));
    assert_eq!(Value::Object(claude_runtime_settings(&settings)), json!({ "model": "x" }));
}

/// copies deeply and leaves the input untouched
#[test]
fn claude_copies_deeply_and_leaves_the_input_untouched() {
    let input = map(json!({ "env": { "A": "1" }, "hooks": {} }));
    let mut out = claude_runtime_settings(&input);
    out["env"]["A"] = "2".into();
    assert_eq!(Value::Object(input), json!({ "env": { "A": "1" }, "hooks": {} }));
}

// codexRuntimeConfig

/// keeps trust entries, models, policy, profiles and unknown keys; drops item sections
#[test]
fn codex_keeps_trust_models_policy_profiles_and_unknown_keys() {
    let text = r#"
model = "gpt-5.5"
model_provider = "openai"
model_reasoning_effort = "high"
approval_policy = "on-request"
sandbox_mode = "workspace-write"
notify = ["notify-send", "codex"]
developer_instructions = "always be terse"
model_instructions_file = "~/instr.md"
sqlite_home = "/somewhere"
future_key = 42

[features]
apps = true
plugins = true

[projects."/srv/repo"]
trust_level = "trusted"

[model_providers.local]
name = "Local"
base_url = "http://localhost:1234/v1"

[mcp_servers.jira]
command = "jira-mcp"

[plugins."github@openai-curated"]
enabled = true

[marketplaces.mine]
source_type = "local"
source = "/x"

[[skills.config]]
path = "/home/u/.agents/skills/pdf/SKILL.md"
enabled = false

[skills.bundled]
enabled = true

[hooks.state."/home/u/.codex/hooks.json:stop:0:0"]
trusted_hash = "sha256:abc"

[apps.slack]
enabled = false

[agents]
max_threads = 6

[agents.reviewer]
description = "reviews"
config_file = "agents/reviewer.toml"

[profiles.fast]
model = "gpt-5.5-mini"
developer_instructions = "x"

[profiles.fast.mcp_servers.extra]
command = "extra"

[tui]
theme = "dark"
"#;
    let expected = json!({
        "model": "gpt-5.5",
        "model_provider": "openai",
        "model_reasoning_effort": "high",
        "approval_policy": "on-request",
        "sandbox_mode": "workspace-write",
        "notify": ["notify-send", "codex"],
        "future_key": 42,
        "features": { "apps": true, "plugins": true },
        "projects": { "/srv/repo": { "trust_level": "trusted" } },
        "model_providers": { "local": { "name": "Local", "base_url": "http://localhost:1234/v1" } },
        "agents": { "max_threads": 6 },
        "profiles": { "fast": { "model": "gpt-5.5-mini" } },
        "tui": { "theme": "dark" }
    });
    assert_eq!(json_of(&codex_runtime_config(&parse_toml(text).unwrap())), expected);
}

// grokRuntimeConfig

/// drops MCP servers, plugins, skills, hooks and compat; keeps the rest
#[test]
fn grok_drops_mcp_servers_plugins_skills_hooks_and_compat() {
    let text = r#"
disabled_mcp_servers = ["from-claude"]

[cli]
auto_update = true
installer = "npm"

[ui]
yolo = false
permission_mode = "default"

[marketplace]
official_marketplace_auto_installed = true

[[marketplace.sources]]
name = "official"

[plugins]
enabled = ["hookify"]

[skills]
disabled = ["pdf"]

[compat.claude]
hooks = false

[mcp_servers.jira]
command = "jira"

[hooks]
x = 1
"#;
    let expected = json!({
        "cli": { "auto_update": true, "installer": "npm" },
        "ui": { "yolo": false, "permission_mode": "default" },
        "marketplace": { "official_marketplace_auto_installed": true, "sources": [{ "name": "official" }] }
    });
    assert_eq!(json_of(&grok_runtime_config(&parse_toml(text).unwrap())), expected);
}

// opencodeRuntimeConfig

/// drops mcp, plugin, instructions, command, agent and skill paths; keeps provider, model, permission
#[test]
fn opencode_drops_items_keeps_provider_model_permission() {
    let text = r#"{
      // comment
      "$schema": "https://opencode.ai/config.json",
      "provider": { "anthropic": { "options": { "baseURL": "https://x" } } },
      "model": "anthropic/claude",
      "small_model": "anthropic/haiku",
      "permission": { "bash": "ask", "skill": { "*": "allow" } },
      "autoupdate": false,
      "experimental": { "mcp_timeout": 5 },
      "mcp": { "jira": { "type": "local", "command": ["jira"] } },
      "plugin": ["opencode-foo"],
      "instructions": ["~/rules.md"],
      "command": { "review": { "template": "x" } },
      "agent": { "build": { "model": "x" } },
      "mode": { "plan": {} },
      "default_agent": "mine",
      "skills": { "paths": ["~/skills"] },
      "references": { "docs": "https://x" },
      "brand_new": true,
    }"#;
    let expected = json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": { "anthropic": { "options": { "baseURL": "https://x" } } },
        "model": "anthropic/claude",
        "small_model": "anthropic/haiku",
        "permission": { "bash": "ask", "skill": { "*": "allow" } },
        "autoupdate": false,
        "experimental": { "mcp_timeout": 5 },
        "brand_new": true
    });
    assert_eq!(Value::Object(opencode_runtime_config(&parse_jsonc_object(text).unwrap())), expected);
}
