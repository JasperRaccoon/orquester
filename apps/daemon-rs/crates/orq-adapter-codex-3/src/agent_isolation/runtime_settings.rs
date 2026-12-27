//! Port of apps/daemon/src/agent-isolation/runtime-settings.ts
//!
//! Agent isolation: runtime settings carried over from an agent's GLOBAL config into a profile chat (spec §6.0).
//!
//! Each filter takes the agent's parsed global config and answers a deep copy with the "item" sections removed: what reaches the
//! model's context (instructions, skills, MCP servers, plugins, hooks, commands, agents, memory) or decides which of the user's
//! global items are on. Everything else (model/provider definitions, approval/sandbox/permission policy, env, auth helpers, status
//! line, notify, trust entries) is kept, and so is every key this file does not know: a key is a runtime setting until shown
//! otherwise.
//!
//! The filters never add keys; the recipe's own keys are merged over the result by the caller (the recipe wins).
//!
//! Key lists were fixed from the CLIs installed here: the Claude Agent SDK 0.3.278 `Settings` type, codex-cli 0.159.0 (the v2
//! `Config` bindings and the binary's config strings), Grok 1.0.46 (`config.toml` as it writes it, the binary's config reference)
//! and the OpenCode SDK's v2 `Config` type.
//!
//! The JSON configs (Claude, OpenCode) are `serde_json` maps; the TOML ones (Codex, Grok) stay `TomlTable`s, so their big integers
//! survive to the file that is written, and their dates are written as the instants they are read as ([`structured_clone`]).
use orq_agent_isolation_1::agent_isolation::claude_names::Doc;
use serde_json::Value;
use toml_patch::{TomlTable, TomlValue};

/// `doc` without the top-level `drop` keys.
fn without(doc: &Doc, drop: &[&str]) -> Doc {
    doc.iter().filter(|(key, _)| !drop.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// [`without`] for a TOML document, its values [`structured_clone`]s.
fn without_toml(doc: &TomlTable, drop: &[&str]) -> TomlTable {
    doc.iter().filter(|(key, _)| !drop.contains(&key.as_str())).map(|(key, value)| (key.clone(), structured_clone(value))).collect()
}

/// `structuredClone(value)`: a deep copy in which a TOML date is a plain `Date`. A local date, a local time and an offset are lost with
/// their class, so `1979-05-27` is written back as `1979-05-27T00:00:00.000Z`.
pub(super) fn structured_clone(value: &TomlValue) -> TomlValue {
    match value {
        TomlValue::Date(date) => date.to_plain().into(),
        TomlValue::Array(items) => TomlValue::Array(items.iter().map(structured_clone).collect()),
        TomlValue::Table(table) => table.iter().map(|(key, value)| (key.clone(), structured_clone(value))).collect::<TomlTable>().into(),
        other => other.clone(),
    }
}

// --- Claude: user `settings.json` → SDK `settings` (flag tier) ---

/// Top-level `settings.json` keys a profile chat does NOT inherit, and why. Kept on purpose (runtime/policy, not items):
/// `permissions`, `env`, `model` and friends, `apiKeyHelper` and the other auth helpers, `statusLine`, `outputStyle`, `language`,
/// `enableAllProjectMcpServers` / `enabledMcpjsonServers` / `disabledMcpjsonServers` (approval of the PROJECT's `.mcp.json`, which a
/// profile chat loads as Global does), `allowedMcpServers` (an allow-list policy), `claudeMdExcludes` (only filters CLAUDE.md files),
/// the managed-policy marketplace/plugin restrictions (`strictKnownMarketplaces`, `blockedMarketplaces`, …) and the hook URL/env
/// policies (`allowedHttpHookUrls`, `httpHookAllowedEnvVars`).
const CLAUDE_DROPPED: [&str; 21] = [
    "hooks",                        // user hooks are items; the profile brings its own
    "disableAllHooks",              // a global kill switch would silence the profile's own hooks
    "enabledPlugins",               // turns the user's installed plugins on or off
    "extraKnownMarketplaces",       // plugin marketplaces (and their auto-installed plugins)
    "additionalMarketplaces",       // alias of extraKnownMarketplaces
    "prependPlugins",               // hook ordering of managed plugins
    "appendPlugins",                // hook ordering of managed plugins
    "pluginConfigs",                // per-plugin MCP user config of the user's plugins
    "pluginSuggestionMarketplaces", // plugin install suggestions
    "skillOverrides",               // per-skill listing state of the user's skills
    "disableBundledSkills",         // built-in skills are a profile setting
    "syncClaudeAiSkills",           // claude.ai-synced skills (the recipe turns them off)
    "syncClaudeAiPlugins",          // claude.ai-synced plugins (the recipe turns them off)
    "disableClaudeAiConnectors",    // claude.ai connectors (the recipe turns them off)
    "allowAllClaudeAiMcps",         // loads claude.ai connectors alongside managed servers
    "managedMcpServers",            // adds MCP servers
    "autoMemoryEnabled",            // memory (the recipe turns it off)
    "autoMemoryDirectory",          // memory
    "autoDreamEnabled",             // memory consolidation
    "claudeMd",                     // instructions
    "agent",                        // a main-thread agent is an item (custom agents are not loaded)
];

/// The account's user `settings.json` as the SDK `settings` object for a profile chat: its item keys removed, and from
/// `deniedMcpServers` the `{serverName}` entries (that is how the Agent config editor switches a global server off: it must not
/// block a profile server of the same name); `serverCommand`/`serverUrl` deny rules are policy and stay.
pub fn claude_runtime_settings(settings: &Doc) -> Doc {
    let mut out = without(settings, &CLAUDE_DROPPED);
    if let Some(denied) = out.get_mut("deniedMcpServers").and_then(Value::as_array_mut) {
        denied.retain(|entry| entry.get("serverName").is_none());
        if denied.is_empty() {
            out.shift_remove("deniedMcpServers");
        }
    }
    out
}

// --- Codex: `config.toml` ---

/// Top-level `config.toml` keys a profile `CODEX_HOME` does not inherit. Kept: `projects.*` (trust entries: a project's
/// `.codex/config.toml` loads as in Global), `model*`, `model_provider(s)`, `approval_policy`, `sandbox_*`, `profiles` (filtered the
/// same way), `notify`, `features` (the recipe overrides some), `tools`, `tui`, `history`, `shell_environment_policy`,
/// `project_doc_*`, `otel`, …
const CODEX_DROPPED: [&str; 11] = [
    "mcp_servers",                    // MCP servers
    "plugins",                        // enabled plugins
    "marketplaces",                   // plugin marketplaces
    "skills", // `[[skills.config]]` toggles of the user's skills and `[skills.bundled]` (the recipe sets its own)
    "hooks",  // inline hooks and `hooks.state` trust entries keyed by the global hooks.json path
    "apps",   // ChatGPT apps/connectors (the recipe turns the feature off)
    "instructions",                   // instructions
    "developer_instructions",         // instructions
    "model_instructions_file",        // instructions
    "experimental_instructions_file", // instructions
    "sqlite_home",                    // would point the profile home at the account's state DBs (spec §6.2: never)
];

fn codex_layer(config: &TomlTable) -> TomlTable {
    let mut out = without_toml(config, &CODEX_DROPPED);
    // `[agents]` holds runtime limits (`max_threads`, …) as values and custom agent roles as sub-tables (`[agents.<role>]`): the
    // roles are items.
    if let Some(agents) = out.get_mut("agents").and_then(TomlValue::as_table_mut) {
        agents.retain(|_, value| !value.is_table());
    }
    out
}

/// The global Codex `config.toml` (parsed) minus its item keys and `[agents.<role>]` tables, and the same inside every
/// `[profiles.<name>]`.
pub fn codex_runtime_config(config: &TomlTable) -> TomlTable {
    let mut out = codex_layer(config);
    if let Some(profiles) = out.get_mut("profiles").and_then(TomlValue::as_table_mut) {
        for (_, profile) in profiles.iter_mut() {
            if let TomlValue::Table(table) = profile {
                *table = codex_layer(table);
            }
        }
    }
    out
}

// --- Grok: `config.toml` ---

/// Top-level Grok `config.toml` keys a profile `GROK_HOME` does not inherit. Kept: `cli` (the recipe overrides
/// `auto_update`/`use_leader`), `ui`, models, permissions, and `marketplace` (its `sources` and the
/// `official_marketplace_auto_installed` flag stop Grok re-installing the official marketplace into the profile home; what it
/// discovers is disabled by name through `[plugins] disabled`).
const GROK_DROPPED: [&str; 6] = [
    "mcp_servers",          // MCP servers
    "disabled_mcp_servers", // on/off state of the user's inherited MCP servers
    "plugins",              // plugin on/off lists (the recipe writes `[plugins] disabled`)
    "skills",               // skill paths/toggles (the recipe writes `[skills] ignore`)
    "hooks",                // hooks
    "compat",               // Claude/Cursor compatibility cells (the recipe writes every one)
];

/// The global Grok `config.toml` (parsed) minus its item keys.
pub fn grok_runtime_config(config: &TomlTable) -> TomlTable {
    without_toml(config, &GROK_DROPPED)
}

// --- OpenCode: `opencode.json(c)` ---

/// Top-level OpenCode config keys a profile server does not inherit. Kept: `$schema`, `provider`, `model`, `small_model`,
/// `enabled_providers` / `disabled_providers`, `permission`, `tools`, `share`, `autoupdate`, `lsp`, `formatter`, `keybinds`,
/// `theme`, `tui`, `experimental`, `enterprise`, …
const OPENCODE_DROPPED: [&str; 10] = [
    "mcp",           // MCP servers
    "plugin",        // plugins
    "instructions",  // instruction files
    "command",       // commands
    "agent",         // agents
    "mode",          // deprecated alias of `agent`
    "default_agent", // names an agent, which may be one of the user's (OpenCode refuses a missing default agent)
    "skills",        // skill paths/URLs (the recipe sets `skills.paths` to the project's folders)
    "references",    // reference sources added to the agent's context
    "reference",     // alias of `references`
];

/// The global `opencode.json(c)` (parsed) minus its item keys.
pub fn opencode_runtime_config(config: &Doc) -> Doc {
    without(config, &OPENCODE_DROPPED)
}

// runtime-settings.test.ts itself is ported in orq-agent-profile-adapters-4.
#[cfg(test)]
#[path = "toml_dates_test.rs"]
mod toml_dates_test;
