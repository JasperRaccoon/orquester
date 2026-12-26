//! Port of apps/daemon/src/session-profiles/preparers/grok.ts
//!
//! Agent Profiles, Grok's preparer (spec §6.3). A Grok profile chat runs with `GROK_HOME` = the prepared (version) directory and
//! `GROK_AUTH_PATH` = its account's `auth.json` (the launch contribution, `contributions/grok.rs`), so the directory is a complete Grok home
//! holding only the profile's kit (`manifest/grok.rs` has the section):
//!
//! ```text
//! AGENTS.md                      the profile's instructions (Grok's user-level instruction file)
//! skills/<name>/                 the profile's skills
//! commands/<name>.md             the profile's commands (git/pr → commands/git/pr.md)
//! hooks/orquester.json           Orquester's own status hooks, as AgentHooks installs them in a Global home
//! profile/config.base.toml       the Global config.toml's runtime settings (grok_runtime_config, §6.0) + the profile's [mcp_servers].
//!                                SECRETS: 0600. The adapter renders config.toml from it at every spawn with the recipe and the per-spawn
//!                                exclusion lists (agent_host/adapters/grok/profile_launch.rs).
//! profile/plugins/<itemId>/<name>/   a COPY of each enabled Grok plugin (--plugin-dir)
//! profile/hooks-plugin/<name>/   the profile's hooks as a generated plugin (--plugin-dir; Grok has no other per-process hook source that fires)
//! config.toml                    a first render (exclusion lists as of now, no plugin deny list yet) so the home is never without the recipe;
//!                                Grok rewrites it, the adapter regenerates it before every spawn
//! sessions -> <~/.grok>/sessions, trusted_folders.toml -> <~/.grok>/trusted_folders.toml
//!                                shared with Global and every account, so history, resume and folder trust match (linked only when the Global
//!                                one exists)
//! ```
//!
//! No `auth.json` here: the credential stays in the account home (`GROK_AUTH_PATH`). Copied plugins live under `profile/`, not `plugins/`, so
//! Grok's own user-plugin scan never sees them twice.
//!
//! Shared by every account (`per_account: false`: the account only changes `GROK_AUTH_PATH`); reads the Global `config.toml` (`inputs`).
use super::{DIR_MODE, exists, grouped_hooks, write_new};
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePreparer};
use async_trait::async_trait;
use orq_adapter_codex_3::agent_isolation::{
    GrokProfileConfigInput, GrokSkillIgnoreListOptions, grok_runtime_config, grok_skill_ignore_list, render_grok_profile_config_toml,
};
use orq_agent_isolation_1::agent_isolation::claude_names::read_json_object;
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyEntryOptions, SymlinkPolicy, copy_entry};
use orq_api_5::api_pkg::{McpTransport, SessionProfileAgentId};
use orq_api_agent_chat_13::api_pkg::agent_chat::SESSION_TOOLS_SERVER_NAME;
use orq_config_3::config_pkg::daemon_config_dir;
use orq_root_1::agent_hooks::prepare_grok_managed_hooks;
use orq_root_3::session_profiles::resolve::ResolvedMcpServer;
use orq_session_profiles_1::session_profiles::manifest::grok::{GrokPreparedPlugin, GrokPreparedPluginRef, GrokPreparedSection};
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Map, Value};
use rt::path::{dirname, join};
use rt::{Error, str16};
use serde_json::json;
use toml_patch::{PartialTomlFormat, TomlTable};

/// Bump when the prepared output changes for the same inputs.
const GROK_PREPARER_VERSION: &str = "1";

const GROK_CONFIG_BASE_FILE: &str = "profile/config.base.toml";
const PLUGINS_DIR: &str = "profile/plugins";
const HOOKS_PLUGIN_DIR: &str = "profile/hooks-plugin";
const HOOKS_PLUGIN_NAME: &str = "orquester-profile-hooks";

const GROK_MCP_ADVANCED_KEYS: [&str; 3] = ["startup_timeout_sec", "tool_timeout_sec", "bearer_token_env_var"];

fn is_plugin_name(name: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").test(name)
}

/// A profile MCP server as Grok's `[mcp_servers.<name>]` table (the Agent config editor's shape).
fn grok_mcp_table(server: &ResolvedMcpServer) -> TomlTable {
    let mut table = TomlTable::new();
    if server.transport == McpTransport::Stdio {
        table.insert("command", server.command.clone().unwrap_or_default());
        if let Some(args) = server.args.as_ref().filter(|args| !args.is_empty()) {
            table.insert("args", args.clone());
        }
        if let Some(cwd) = json::non_empty(server.cwd.as_deref()) {
            table.insert("cwd", cwd);
        }
    } else {
        table.insert("url", server.url.clone().unwrap_or_default());
        if server.transport == McpTransport::Sse {
            table.insert("type", "sse");
        }
        if !server.headers.is_empty() {
            table.insert("headers", server.headers.iter().collect::<TomlTable>());
        }
    }
    if !server.env.is_empty() {
        table.insert("env", server.env.iter().collect::<TomlTable>());
    }
    for key in GROK_MCP_ADVANCED_KEYS {
        let Some(value) = server.advanced.get(key) else { continue };
        if json::num(value).is_some_and(|n| n.is_finite() && n > 0.0) || json::non_empty(value.as_str()).is_some() {
            table.insert(key, value);
        }
    }
    table
}

/// The Global `config.toml`, parsed; empty when there is none. Fails when it does not parse.
async fn read_global_config(path: &str) -> rt::Result<TomlTable> {
    let text = match fs::read_file_to_string(path).await {
        Ok(text) => text,
        Err(error) if error.code() == Some("ENOENT") => return Ok(TomlTable::new()),
        Err(error) => return Err(error),
    };
    toml_patch::parse(&text).map_err(|error| Error::new(format!("The Global Grok config ({path}) does not parse: {}", error.message())))
}

/// The name Grok gives the plugin at `root`: its manifest's `name`, else `fallback`.
async fn grok_plugin_name(root: &str, fallback: &str) -> String {
    for file in [".grok-plugin/plugin.json", ".claude-plugin/plugin.json", "plugin.json"] {
        let manifest = read_json_object(&join(&[root, file]), None).await;
        if let Some(name) = manifest.as_ref().and_then(|manifest| manifest.get("name")?.as_str()).filter(|name| is_plugin_name(name)) {
            return name.to_owned();
        }
    }
    fallback.to_owned()
}

async fn prepare_grok(ctx: &SessionProfilePrepareContext) -> rt::Result<GrokPreparedSection> {
    let resolved = &ctx.resolved;
    let staging = &ctx.staging_dir;
    let global_home = &ctx.system_homes.grok_home;
    let profile_id = &resolved.profile_id;
    let private_dirs = || MkdirOptions::RECURSIVE.mode(DIR_MODE);
    let whole = CopyEntryOptions { follow_root: true, ..CopyEntryOptions::new(SymlinkPolicy::Preserve) };

    // Instructions, skills, commands: Grok's own user-level places inside the home.
    let instructions = str16::trim(&resolved.instructions);
    if !instructions.is_empty() {
        write_new(&join(&[staging, "AGENTS.md"]), &format!("{instructions}\n"), 0o600).await?;
    }
    for skill in &resolved.skills {
        fs::mkdir(&join(&[staging, "skills"]), private_dirs()).await?;
        copy_entry(&skill.dir, &join(&[staging, "skills", &skill.name]), whole).await?;
    }
    for command in &resolved.commands {
        let dest = format!("{}.md", join(&[staging, "commands", &command.name]));
        fs::mkdir(&dirname(&dest), private_dirs()).await?;
        fs::copy_file(&command.file, &dest, 0).await?;
        fs::chmod(&dest, 0o600).await?;
    }

    // Orquester's own status hooks, as a Global home has them (no launch installs into this one).
    let managed = prepare_grok_managed_hooks(&daemon_config_dir(&ctx.appdir)).await?;
    write_new(&join(&[staging, "hooks", "orquester.json"]), &managed, 0o644).await?;

    // The profile's Grok plugins, copied whole: a version dir must not change under a running chat.
    let mut plugins: Vec<GrokPreparedPlugin> = Vec::new();
    for plugin in &resolved.plugins {
        let fallback = if is_plugin_name(&plugin.name) { &plugin.name } else { &plugin.id };
        let name = grok_plugin_name(&plugin.cache_dir, fallback).await;
        let path = format!("{PLUGINS_DIR}/{}/{name}", plugin.id);
        fs::mkdir(&join(&[staging, PLUGINS_DIR, &plugin.id]), private_dirs()).await?;
        copy_entry(&plugin.cache_dir, &join(&[staging, &path]), whole).await?;
        plugins.push(GrokPreparedPlugin { item_id: plugin.id.clone(), name, path, extra: Map::new() });
    }

    let mut hooks_plugin = None;
    if !resolved.hooks.is_empty() {
        let mut name = HOOKS_PLUGIN_NAME.to_owned();
        let mut n = 2;
        while plugins.iter().any(|plugin| plugin.name == name) {
            name = format!("{HOOKS_PLUGIN_NAME}-{n}");
            n += 1;
        }
        let path = format!("{HOOKS_PLUGIN_DIR}/{name}");
        let manifest = json!({
            "name": name,
            "version": resolved.revision,
            "description": format!("Hooks of the Agent Profile \"{}\" (generated by Orquester).", resolved.name),
        });
        let hooks = json!({ "hooks": grouped_hooks(&resolved.hooks) });
        write_new(&join(&[staging, &path, "plugin.json"]), &format!("{}\n", json::stringify_pretty(&manifest, 2)), 0o600).await?;
        write_new(&join(&[staging, &path, "hooks", "hooks.json"]), &format!("{}\n", json::stringify_pretty(&hooks, 2)), 0o600).await?;
        hooks_plugin = Some(GrokPreparedPluginRef { name, path, extra: Map::new() });
    }

    // MCP servers: in the config (Grok boots `[mcp_servers]` at `session/new`).
    let mut mcp_servers = TomlTable::new();
    for server in &resolved.mcp_servers {
        if server.name == SESSION_TOOLS_SERVER_NAME {
            let name = &server.name;
            ctx.logger.warn(&format!("Grok profile {profile_id}: the MCP server name \"{name}\" is Orquester's own; it was left out."));
            continue;
        }
        mcp_servers.insert(&server.name, grok_mcp_table(server));
    }
    let mcp_server_names = mcp_servers.keys().cloned().collect();

    // The base config (runtime settings carried over + the profile's servers), then a first render.
    let carried_over = grok_runtime_config(&read_global_config(&join(&[global_home, "config.toml"])).await?);
    let mut base = carried_over.clone();
    if !mcp_servers.is_empty() {
        base.insert("mcp_servers", mcp_servers.clone());
    }
    let format = PartialTomlFormat { inline_table_start: Some(2), ..Default::default() };
    write_new(&join(&[staging, GROK_CONFIG_BASE_FILE]), &toml_patch::stringify_with(&base, format)?, 0o600).await?;
    let hide_bundled_skills = resolved.settings.hide_builtin_skills;
    let skills_ignore = grok_skill_ignore_list(&GrokSkillIgnoreListOptions {
        home: ctx.system_homes.home.clone(),
        grok_home: ctx.prepared_dir.clone(),
        hide_bundled: hide_bundled_skills,
    })
    .await;
    let config = GrokProfileConfigInput { carried_over, mcp_servers, skills_ignore, plugins_disabled: Vec::new() };
    write_new(&join(&[staging, "config.toml"]), &render_grok_profile_config_toml(&config)?, 0o600).await?;

    // History and folder trust are shared with Global (absolute links: they point outside the dir).
    for name in ["sessions", "trusted_folders.toml"] {
        let target = join(&[global_home, name]);
        if exists(&target).await {
            fs::symlink(&target, &join(&[staging, name])).await?;
        } else {
            ctx.logger.info(&format!("Grok profile {profile_id}: {target} does not exist yet; {name} is not shared."));
        }
    }

    Ok(GrokPreparedSection {
        config_base: Some(GROK_CONFIG_BASE_FILE.to_owned()),
        hide_bundled_skills,
        plugins,
        hooks_plugin,
        mcp_server_names,
        extra: Map::new(),
    })
}

/// TS `grokPreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct GrokPreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for GrokPreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Grok
    }
    fn per_account(&self) -> bool {
        false
    }
    fn version(&self) -> String {
        GROK_PREPARER_VERSION.to_owned()
    }
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        vec![join(&[&ctx.system_homes.grok_home, "config.toml"])]
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        prepare_grok(ctx).await.map(PreparedSections::Grok)
    }
}
