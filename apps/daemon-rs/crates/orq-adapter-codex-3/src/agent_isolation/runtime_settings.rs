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
//! The JSON configs (Claude, OpenCode) are `serde_json` maps; the TOML ones (Codex, Grok) stay `TomlTable`s, so their dates and big
//! integers survive to the file that is written.
use orq_agent_isolation_1::agent_isolation::claude_names::Doc;
use toml_patch::TomlTable;

/// `doc` without the top-level `drop` keys.
fn without(doc: &Doc, drop: &[&str]) -> Doc {
    doc.iter().filter(|(key, _)| !drop.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// [`without`] for a TOML document.
fn without_toml(doc: &TomlTable, drop: &[&str]) -> TomlTable {
    doc.iter().filter(|(key, _)| !drop.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// The account's user `settings.json` as the SDK `settings` object for a profile chat: its item keys removed, and from
/// `deniedMcpServers` the `{serverName}` entries (that is how the Agent config editor switches a global server off: it must not
/// block a profile server of the same name); `serverCommand`/`serverUrl` deny rules are policy and stay.
pub fn claude_runtime_settings(settings: &Doc) -> Doc {
    let _ = settings;
    todo!()
}

/// The global Codex `config.toml` (parsed) minus its item keys and `[agents.<role>]` tables, and the same inside every
/// `[profiles.<name>]`.
pub fn codex_runtime_config(config: &TomlTable) -> TomlTable {
    let _ = config;
    todo!()
}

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
