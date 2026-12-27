//! Port of apps/daemon/src/session-profiles/preparers/codex.ts
//!
//! Agent Profiles, Codex's preparer (spec §6.0, §6.2): one prepared `CODEX_HOME` per (account, profile), built in the staging dir and published
//! as an immutable version (`../lifecycle.rs`).
//!
//! Layout of the prepared home (the version dir `ctx.prepared_dir`):
//!
//! ```text
//! auth.json      → SYMLINK to the account home's auth.json (System: the system CODEX_HOME's). Never copied; Codex's own token refresh writes
//!                  THROUGH it (verified, §6.2).
//! sessions       → SYMLINK to the account's sessions/ (which links to the shared one): history, usage scans and resume see every profile's
//!                  rollouts. Placed only after the state DB was seeded against an EMPTY real sessions/ (seed_codex_home).
//! config.toml    the Global config.toml minus its item keys (codex_runtime_config, §6.0) plus the recipe: [features] apps = false,
//!                remote_plugin = false (+ plugins = false without a Codex plugin item), [skills.bundled] enabled = false when built-ins are
//!                hidden, the profile's [mcp_servers], [plugins."<name>@<marketplace>"] enabled = true, and [hooks.state] trust for every hook
//!                keyed by THIS home's hooks.json (ctx.prepared_dir, the path Codex opens it from). 0600: MCP secrets.
//! AGENTS.md      the profile's instructions (absent when it has none).
//! skills/<name>/ the profile's skills, and its commands converted to skills (git/pr → git-pr).
//! hooks.json     the profile's Codex hooks, then Orquester's managed status hooks (the same groups account homes get).
//! plugins/cache/<marketplace>/<name>/<version|local>/  each profile Codex plugin, copied whole.
//! state_5.sqlite (…)  Codex's state DB, seeded by one `codex app-server` initialize.
//! .personality_migration, .sandbox_migration  copied from the system home when present (as account homes do), so Codex runs no one-time
//!                config migration in here.
//! ```
//!
//! Seeding runs in the staging dir: the state DB it creates records no path of its home (checked on codex-cli 0.159.0), so the rename to the
//! version dir keeps it valid, and nothing can launch on the home before its first `initialize` returned (it is not published yet). `auth.json`
//! is linked AFTER the seed, so preparation never runs Codex with the account's login.
//!
//! Per thread (not here): the adapter switches off every skill Codex reads from `$HOME/.agents/skills` (`skills.config`, re-sent at every
//! `thread/resume`), see `agent_host/adapters/codex/profile.rs`.
use super::{DIR_MODE, exists};
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePreparer};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_isolation::{
    CODEX_STATE_DB_FILE, SeedCodexHomeOptions, codex_runtime_config, codex_state_db_present, seed_codex_home,
};
use orq_agent_profile_1::agent_profile::convert::command_to_skill_document;
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::hooks::{
    CodexHookGroup, CodexHooksDocument, HookPosition, codex_hook_hash, event_snake, serialize_hooks_document, state_key,
};
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::mcp::mcp_entry_from_draft;
use orq_agent_profile_adapters_4::agent_profile::adapters::grok::toml_patch::parse_toml;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{
    FrontmatterYamlOptions, parse_markdown_document, serialize_markdown_document,
};
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyTreeOptions, copy_tree};
use orq_api_5::api_pkg::{McpServerDraft, SecretEntryDraft, SessionProfileAgentId, is_valid_skill_name};
use orq_config_3::config_pkg::daemon_config_dir;
use orq_root_1::agent_hooks::{CODEX_MANAGED_HOOK_EVENTS, agent_hook_script_path, codex_managed_hook_group, ensure_agent_hook_script};
use orq_root_3::session_profiles::resolve::{ResolvedHook, ResolvedMcpServer};
use orq_session_profiles_1::session_profiles::manifest::codex::CodexPreparedSection;
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::{Env, Error, str16};
use std::rc::Rc;
use toml_patch::{PartialTomlFormat, TomlTable, TomlValue};

/// Bump when the prepared home changes for the same inputs.
const CODEX_PREPARER_VERSION: &str = "1";

const FILE_MODE: i64 = 0o600;
/// Codex's one-time migration markers; account homes copy them from the system home too.
const MIGRATION_MARKERS: [&str; 2] = [".personality_migration", ".sandbox_migration"];

/// A plugin's marketplace, name or version as one path segment.
fn is_segment(segment: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._+-]*$").test(segment) && segment != ".."
}

/// The Global `config.toml` every prepared home carries over from (§6.0); `inputs()` names it.
fn codex_global_config_path(homes: &AgentHomes) -> String {
    join(&[&homes.codex_home, "config.toml"])
}

/// The roots Codex reads user skills (and plugin marketplaces) from outside `CODEX_HOME`.
fn codex_user_skill_roots(home: &str) -> Vec<String> {
    vec![join(&[home, ".agents", "skills"]), join(&[home, ".agents", "plugins"])]
}

/// Writes a file only its owner reads.
async fn write_private(path: &str, text: &str) -> rt::Result<()> {
    fs::write_file_with(path, text, WriteFileOptions::new().mode(FILE_MODE)).await
}

async fn prepare_codex_home(ctx: &SessionProfilePrepareContext) -> rt::Result<CodexPreparedSection> {
    let resolved = &ctx.resolved;
    let home = &ctx.staging_dir;
    let Some(account_home) = &ctx.account_home else {
        return Err(Error::new("Codex profile homes are per account, but no account home was given."));
    };
    let Some(codex_bin) = json::non_empty(ctx.cli_bin.as_deref()) else {
        return Err(Error::new("Codex is not installed (no codex binary was found), so its profile home cannot be seeded."));
    };

    let skills = write_skills(ctx).await?;
    let plugins = copy_plugins(ctx).await?;
    let hook_state = write_hooks(ctx).await?;
    let mcp_servers = build_mcp_servers(ctx);
    let mcp_server_names = mcp_servers.keys().cloned().collect();
    let config = build_config(ctx, mcp_servers, &plugins, hook_state).await?;
    let format = PartialTomlFormat { inline_table_start: Some(2), ..Default::default() };
    write_private(&join(&[home, "config.toml"]), &toml_patch::stringify_with(&config, format)?).await?;
    if !str16::trim(&resolved.instructions).is_empty() {
        write_private(&join(&[home, "AGENTS.md"]), &resolved.instructions).await?;
    }
    for marker in MIGRATION_MARKERS {
        let _ = fs::copy_file(&join(&[&ctx.system_homes.codex_home, marker]), &join(&[home, marker]), 0).await;
    }

    // Seed the state DB against an empty real `sessions/`, then link it (spec §6.2 "Index seeding").
    seed_codex_home(SeedCodexHomeOptions {
        codex_home: home.clone(),
        sessions_target: sessions_target(ctx, account_home).await?,
        codex_bin: codex_bin.to_owned(),
        env: seed_env(ctx),
        ..Default::default()
    })
    .await?;
    // Only now the login: preparation never ran Codex with it.
    fs::symlink(&join(&[account_home, "auth.json"]), &join(&[home, "auth.json"])).await?;

    for skipped in &resolved.skipped {
        let item = skipped.name.as_deref().or(skipped.item_id.as_deref()).unwrap_or("an item");
        ctx.logger.info(&format!("Agent Profiles: profile {} leaves {item} out for Codex: {}", resolved.profile_id, skipped.reason));
    }
    Ok(CodexPreparedSection {
        state_db_file: Some(CODEX_STATE_DB_FILE.to_owned()),
        hide_builtin_skills: Some(resolved.settings.hide_builtin_skills),
        skills: Some(skills),
        mcp_servers: Some(mcp_server_names),
        plugins: Some(plugins),
        hooks: Some(resolved.hooks.len() as i64),
        user_skill_roots: Some(codex_user_skill_roots(&ctx.system_homes.home)),
        extra: Map::new(),
    })
}

// config.toml

async fn read_global_config(ctx: &SessionProfilePrepareContext) -> rt::Result<TomlTable> {
    let text = match fs::read_file_to_string(&codex_global_config_path(&ctx.system_homes)).await {
        Ok(text) => text,
        Err(error) if error.code() == Some("ENOENT") => return Ok(TomlTable::new()),
        Err(error) => {
            return Err(Error::new(format!("The Global Codex config.toml could not be read ({}).", error.code().unwrap_or("error"))));
        }
    };
    parse_toml(&text).map_err(|error| Error::new(format!("The Global Codex config.toml does not parse: {}", error.message())))
}

fn table(entries: impl IntoIterator<Item = (&'static str, TomlValue)>) -> TomlTable {
    entries.into_iter().collect()
}

/// The runtime settings of Global (§6.0) with the recipe's keys over them: the recipe wins.
async fn build_config(
    ctx: &SessionProfilePrepareContext,
    mcp_servers: TomlTable,
    plugins: &[String],
    hook_state: TomlTable,
) -> rt::Result<TomlTable> {
    let mut config = codex_runtime_config(&read_global_config(ctx).await?);
    let mut features = config.get("features").and_then(TomlValue::as_table).cloned().unwrap_or_default();
    // Without these the account's remote plugins (skills and a 106-tool MCP server) and its ChatGPT apps download into the profile home
    // (spec §6.2).
    features.insert("apps", false);
    features.insert("remote_plugin", false);
    if plugins.is_empty() {
        features.insert("plugins", false);
    } else {
        features.remove("plugins");
    }
    config.insert("features", features);
    if ctx.resolved.settings.hide_builtin_skills {
        config.insert("skills", table([("bundled", table([("enabled", false.into())]).into())]));
    }
    if !mcp_servers.is_empty() {
        config.insert("mcp_servers", mcp_servers);
    }
    if !plugins.is_empty() {
        config.insert("plugins", plugins.iter().map(|id| (id, table([("enabled", true.into())]))).collect::<TomlTable>());
    }
    if !hook_state.is_empty() {
        config.insert("hooks", table([("state", hook_state.into())]));
    }
    Ok(config)
}

/// `[mcp_servers.<name>]` per profile server, through Agent config's Codex mapper. A server it refuses is left out (logged).
fn build_mcp_servers(ctx: &SessionProfilePrepareContext) -> TomlTable {
    let mut out = TomlTable::new();
    for server in &ctx.resolved.mcp_servers {
        let Some(entry) = mcp_entry(server, true).or_else(|| mcp_entry(server, false)) else {
            ctx.logger.warn(&format!(
                "Agent Profiles: profile {} leaves MCP server \"{}\" out for Codex: Codex cannot express it.",
                ctx.resolved.profile_id, server.name
            ));
            continue;
        };
        out.insert(&server.name, entry);
    }
    out
}

fn mcp_entry(server: &ResolvedMcpServer, with_advanced: bool) -> Option<Map<String, Value>> {
    let entries = |values: &IndexMap<String, String>| {
        values.iter().map(|(key, value)| SecretEntryDraft::Value { key: key.clone(), value: value.clone() }).collect()
    };
    let draft = McpServerDraft {
        name: server.name.clone(),
        transport: server.transport,
        command: server.command.clone(),
        args: server.args.clone(),
        cwd: server.cwd.clone(),
        url: server.url.clone(),
        env: Some(entries(&server.env)),
        headers: Some(entries(&server.headers)),
        advanced: with_advanced.then(|| server.advanced.clone()),
        ..Default::default()
    };
    // Never quote the error: a draft carries secret values.
    mcp_entry_from_draft(&draft, None).ok()
}

// skills/ (skills + commands as skills)

async fn write_skills(ctx: &SessionProfilePrepareContext) -> rt::Result<Vec<String>> {
    let resolved = &ctx.resolved;
    let root = join(&[&ctx.staging_dir, "skills"]);
    fs::mkdir(&root, MkdirOptions::new().mode(DIR_MODE)).await?;
    let mut names = IndexSet::new();
    for skill in &resolved.skills {
        if !is_valid_skill_name(&skill.name) || names.contains(&skill.name) {
            ctx.logger.warn(&format!(
                "Agent Profiles: profile {} skips skill \"{}\" for Codex: invalid or duplicate name.",
                resolved.profile_id, skill.name
            ));
            continue;
        }
        copy_tree(&skill.dir, &join(&[&root, &skill.name]), CopyTreeOptions { refuse_symlinks: false }).await?;
        names.insert(skill.name.clone());
    }
    for command in &resolved.commands {
        let document = parse_markdown_document(&fs::read_file_to_string(&command.file).await?, FrontmatterYamlOptions::default())?;
        let skill = command_to_skill_document(&command.name, &document.frontmatter);
        if !is_valid_skill_name(&skill.skill_name) || names.contains(&skill.skill_name) {
            ctx.logger.warn(&format!(
                "Agent Profiles: profile {} skips command \"{}\" for Codex: its skill name \"{}\" is invalid or taken.",
                resolved.profile_id, command.name, skill.skill_name
            ));
            continue;
        }
        let dir = join(&[&root, &skill.skill_name]);
        fs::mkdir(&dir, MkdirOptions::new().mode(DIR_MODE)).await?;
        let text = serialize_markdown_document(&skill.frontmatter, &document.body, FrontmatterYamlOptions::default())?;
        write_private(&join(&[&dir, "SKILL.md"]), &text).await?;
        names.insert(skill.skill_name);
    }
    Ok(names.into_iter().collect())
}

// plugins/cache

/// The ids (`<name>@<marketplace>`) of the plugins copied.
async fn copy_plugins(ctx: &SessionProfilePrepareContext) -> rt::Result<Vec<String>> {
    let mut ids = Vec::new();
    for plugin in &ctx.resolved.plugins {
        let marketplace = plugin.marketplace.as_deref().unwrap_or_default();
        let version = plugin.version.as_deref().unwrap_or("local");
        if ![marketplace, &plugin.name, version].into_iter().all(is_segment) {
            ctx.logger.warn(&format!(
                "Agent Profiles: profile {} leaves plugin \"{}\" out for Codex: it needs a marketplace and plain name/version to be enabled.",
                ctx.resolved.profile_id, plugin.name
            ));
            continue;
        }
        let id = format!("{}@{marketplace}", plugin.name);
        if ids.contains(&id) {
            continue;
        }
        let dir = join(&[&ctx.staging_dir, "plugins", "cache", marketplace, &plugin.name]);
        fs::mkdir(&dir, MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
        copy_tree(&plugin.cache_dir, &join(&[&dir, version]), CopyTreeOptions { refuse_symlinks: false }).await?;
        ids.push(id);
    }
    Ok(ids)
}

// hooks.json + hooks.state trust

/// `hooks.json`: per event the profile's hooks (one group each, in order), then Orquester's managed group, as account homes have them. Every
/// handler gets its `[hooks.state."<key>"]` trust entry, keyed by `<ctx.prepared_dir>/hooks.json` (the path Codex opens it from once
/// published); answers those.
async fn write_hooks(ctx: &SessionProfilePrepareContext) -> rt::Result<TomlTable> {
    let daemon_dir = daemon_config_dir(&ctx.appdir);
    ensure_agent_hook_script(&daemon_dir).await?;
    let script_path = agent_hook_script_path(&daemon_dir);
    let mut events: IndexMap<String, Vec<CodexHookGroup>> = IndexMap::new();
    for hook in &ctx.resolved.hooks {
        events.entry(hook.event.clone()).or_default().push(profile_hook_group(hook));
    }
    for event in CODEX_MANAGED_HOOK_EVENTS {
        let group = codex_managed_hook_group(&script_path, event);
        let hooks = group.hooks.iter().filter_map(|handler| json::to_value(handler).as_object().cloned().map(Rc::new));
        events.entry(event.name.to_owned()).or_default().push(CodexHookGroup::new(group.matcher.as_deref(), hooks.collect()));
    }
    let hooks_path = join(&[&ctx.prepared_dir, "hooks.json"]);
    let mut state = TomlTable::new();
    for (event, groups) in &events {
        let snake = event_snake(event);
        for (group_index, group) in groups.iter().enumerate() {
            for (handler_index, handler) in group.hooks.iter().flatten().enumerate() {
                let Some(hash) = codex_hook_hash(&snake, handler, group.matcher()) else { continue };
                let position = HookPosition { event_snake: snake.clone(), group_index, handler_index };
                state.insert(state_key(&hooks_path, &position), table([("enabled", true.into()), ("trusted_hash", hash.into())]));
            }
        }
    }
    let document = CodexHooksDocument { hooks: events, fields: Map::new() };
    write_private(&join(&[&ctx.staging_dir, "hooks.json"]), &serialize_hooks_document(&document)).await?;
    Ok(state)
}

fn profile_hook_group(hook: &ResolvedHook) -> CodexHookGroup {
    let mut handler = Map::new();
    handler.insert("type".into(), "command".into());
    handler.insert("command".into(), hook.command.clone().into());
    if let Some(timeout) = hook.timeout_sec {
        handler.insert("timeout".into(), json::number(timeout));
    }
    CodexHookGroup::new(hook.matcher.as_deref(), vec![Rc::new(handler)])
}

// Seeding

/// What `<home>/sessions` links to: the account home's `sessions/` (itself a link to the shared one); when the account home has none yet (an
/// account never launched), the system home's, the dir every account home links to (`agent_accounts.rs`).
async fn sessions_target(ctx: &SessionProfilePrepareContext, account_home: &str) -> rt::Result<String> {
    for home in [account_home, &ctx.system_homes.codex_home] {
        let sessions = join(&[home, "sessions"]);
        if exists(&sessions).await {
            return Ok(sessions);
        }
    }
    Err(Error::new("The Codex history folder (sessions/) does not exist yet; start one Codex chat first."))
}

/// The seeding child's env: enough to run the CLI, nothing of the account (no keys, no login).
fn seed_env(ctx: &SessionProfilePrepareContext) -> Env {
    let path = rt::env::get("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_owned());
    let mut env = Env::from([("PATH".to_owned(), path), ("HOME".to_owned(), ctx.system_homes.home.clone())]);
    for name in ["LANG", "LC_ALL", "TMPDIR"] {
        if let Some(value) = rt::env::truthy(name) {
            env.insert(name.to_owned(), value);
        }
    }
    env
}

/// TS `codexPreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CodexPreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for CodexPreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Codex
    }
    fn per_account(&self) -> bool {
        true
    }
    fn version(&self) -> String {
        CODEX_PREPARER_VERSION.to_owned()
    }
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        vec![codex_global_config_path(&ctx.system_homes)]
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        prepare_codex_home(ctx).await.map(PreparedSections::Codex)
    }
    /// The finished staging dir is a seeded, linked home.
    async fn validate(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<()> {
        let home = &ctx.staging_dir;
        if !codex_state_db_present(home).await {
            return Err(Error::new(format!("The Codex profile home was not seeded ({CODEX_STATE_DB_FILE} is missing).")));
        }
        for name in ["sessions", "auth.json"] {
            if !fs::lstat(&join(&[home, name])).await.is_ok_and(|stat| stat.is_symbolic_link()) {
                return Err(Error::new(format!("The Codex profile home's {name} is not a link to the account's.")));
            }
        }
        Ok(())
    }
    /// A home whose state DB is missing.
    async fn unusable_reason(&self, prepared_dir: &str) -> rt::Result<Option<String>> {
        let present = codex_state_db_present(prepared_dir).await;
        Ok((!present).then(|| format!("its Codex state DB ({CODEX_STATE_DB_FILE}) is missing")))
    }
}

#[cfg(test)]
#[path = "codex_test.rs"]
mod codex_test;
