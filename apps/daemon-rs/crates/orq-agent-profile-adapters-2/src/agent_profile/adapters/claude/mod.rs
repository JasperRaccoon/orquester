//! Port of apps/daemon/src/agent-profile/adapters/claude/index.ts
//!
//! Claude Code (2.1.280) adapter: ALL of Claude's global configuration format knowledge.
//!
//! | Kind | Where | Off |
//! |---|---|---|
//! | instructions | `<claude_dir>/CLAUDE.md` | none |
//! | mcp | `~/.claude.json` `mcpServers` (under Claude's lock, `claude_json`) | `deniedMcpServers: [{serverName}]` in settings.json; also blocks a project server of that name |
//! | skill | `<claude_dir>/skills/<name>/SKILL.md` (`synced/` is CLI-owned and not listed) | `skillOverrides.<name> = "off"`; on deletes the key |
//! | plugin | `plugins/installed_plugins.json` (user scope); `claude plugin install/uninstall --scope user` | `enabledPlugins[id] = false` |
//! | marketplace | `plugins/known_marketplaces.json` + settings `extraKnownMarketplaces`; `claude plugin marketplace add/remove` | none |
//! | hook | settings.json `hooks` (one item per handler; Orquester's `agent-hook.sh` groups locked) | stash (Claude has no per-hook off) |
//! | command | `<claude_dir>/commands/**/*.md` (one folder level) | stash |
//!
//! Plugin-shipped skills, commands and MCP servers are listed as `plugin` items: on/off follows the plugin, nothing is editable here.
//! Plugin hooks are only counted (`provides`), not listed.
//!
//! Verified against the 2.1.280 binary: a missing `enabledPlugins` entry means the manifest's `defaultEnabled`, which defaults to ON;
//! `deniedMcpServers` merges from every settings source, the user file included; `skillOverrides` ignores plugin skills. The CLI runs with
//! HOME = the daemon user's home and no `CLAUDE_CONFIG_DIR` (unless the daemon's own moved `claude_dir`); installs never pass `-y`, so a
//! marketplace-declared install command is refused by the CLI instead of being run unseen. Turning a plugin or skill off keeps a value
//! "off" replaces (a version-constraint list, a `name-only` / `user-invocable-only` override) as a stash fragment for the next "on".
pub mod claude_json;
pub mod mcp;
pub mod plugins;
pub mod settings;

use async_trait::async_trait;
use claude_json::{ClaudeJsonDoc, ClaudeJsonUpdateOptions, mcp_servers_of, update_claude_json_mcp_servers};
use indexmap::{IndexMap, IndexSet};
use mcp::{definition_from_draft, definition_from_portable, mcp_target, mcp_transport_of, mcp_view, portable_from_definition};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginSource, PluginSourceLocation, PortableItem,
    ProfileAdapter, ProfileAdapterContext,
};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{
    AgentCliRun, CopyTreeOptions, FrontmatterYamlOptions, MarkdownDocument, MarkdownItemDraft, MarkdownWriteOptions, ProfileBackups,
    ProfileStash, ProfileWriteOptions, RedactCliOutputOptions, RunAgentCliFn, ScanCommandsOptions, ScannedCommand, ScannedSkill, SecretDigester,
    StashEntry, assert_command_name, assert_mcp_server_name, assert_safe_segment, assert_skill_name, content_hash, copy_tree, frontmatter_to_json,
    item_id, keep_both_taken_sets, parse_markdown_document, path_kind, read_skill_files, read_text_if_exists, remove_profile_path,
    run_agent_cli_or_throw, scan_commands, scan_skills, serialize_markdown_document, unique_name, unique_name_async, write_command,
    write_profile_file, write_profile_file_verified, write_skill,
};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENT_LABELS, AgentProfileAgentId, HookDraft, HookView, MarkdownDocumentDraft, MarkdownDocumentView, MarketplaceDraft,
    MarketplacePluginEntry, MarketplaceSource, MarketplaceView, McpServerDraft, PROFILE_HOOK_EVENTS, PROFILE_HOOK_EVENTS_WITHOUT_MATCHER,
    PluginInstallDraft, PluginView, ProfileConflictPolicy, ProfileCopyableKind, ProfileFileError, ProfileInstructionsInfo,
    ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind, ProfileItemSource, ProfileItemSourceType,
    ProfileItemWarning, ProfileItemWarningAction,
};
use orq_config_3::config_pkg::agent_profile_imports_dir;
use plugins::{
    InstalledPlugin, KnownMarketplace, PluginProvides, ScannedPluginCounts, claude_plugin_source, marketplace_source_arg, parse_installed_plugins,
    parse_known_marketplaces, plugin_provides, read_marketplace_catalog, read_plugin_manifest, read_plugin_mcp_servers, to_marketplace_source,
};
use rt::date::Date;
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::{path, str16};
use serde_json::json;
use settings::{
    HookFragment, SettingsDoc, SettingsHook, allow_mcp, claude_hook_id, deny_mcp, insert_settings_hook, is_mcp_denied, is_plugin_enabled,
    list_settings_hooks, normalize_matcher, parse_json_object, patch_settings, remove_settings_hook, replace_settings_hook, set_plugin_enabled,
    set_skill_override, skill_override,
};
use std::rc::Rc;

const AGENT: &str = "claude";
const LABEL: &str = AGENT_PROFILE_AGENT_LABELS.claude;
/// The CLI-owned directory under `skills/` (and `plugins/`): never listed, never written.
const SYNCED_DIR: &str = "synced";
/// What `is_managed_group` looks for in a handler's command.
const MANAGED_HOOK_SCRIPT: &str = "agent-hook.sh";
const INSTALL_TIMEOUT_MS: i64 = 300_000;
const CLI_TIMEOUT_MS: i64 = 120_000;
/// The note of every change that a running session does not see.
const NEW_SESSIONS_NOTE: &str = "Applies to new Claude sessions.";

fn user_source() -> ProfileItemSource {
    ProfileItemSource { r#type: ProfileItemSourceType::User, label: "User".to_owned(), ..Default::default() }
}

fn orquester_source() -> ProfileItemSource {
    ProfileItemSource { r#type: ProfileItemSourceType::Orquester, label: "Orquester".to_owned(), ..Default::default() }
}

fn plugin_item_source(plugin: &InstalledPlugin) -> ProfileItemSource {
    ProfileItemSource {
        r#type: ProfileItemSourceType::Plugin,
        label: format!("Plugin · {}", plugin.name),
        plugin_id: Some(plugin.id.clone()),
        ..Default::default()
    }
}

fn warning(code: &str, message: impl Into<String>) -> ProfileItemWarning {
    ProfileItemWarning { code: code.to_owned(), message: message.into(), action: None }
}

fn unreadable_warning(message: &str) -> ProfileItemWarning {
    ProfileItemWarning { action: Some(ProfileItemWarningAction::OpenFile), ..warning("unreadable", message) }
}

/// What an item is besides what the panel shows of it. `plugin` marks one a plugin ships: read-only here.
enum EntryData {
    Mcp { plugin: bool, name: String, def: Map<String, Value> },
    Skill { plugin: bool, skill: ScannedSkill },
    Command { plugin: bool, command: ScannedCommand },
    StashedCommand { name: String, payload_path: String },
    Hook(SettingsHook),
    StashedHook(HookFragment),
    Plugin { plugin: InstalledPlugin, manifest: Option<Map<String, Value>>, provides: PluginProvides },
    Marketplace { name: String, known: Option<KnownMarketplace>, declared: Option<Map<String, Value>> },
}

struct Entry {
    item: ProfileItem,
    data: EntryData,
}

#[derive(Default)]
struct LoadedState {
    settings: Option<SettingsDoc>,
    settings_error: Option<String>,
    claude_json: Option<ClaudeJsonDoc>,
    claude_json_error: Option<String>,
    plugins: Vec<InstalledPlugin>,
    marketplaces: Vec<KnownMarketplace>,
    entries: IndexMap<String, Entry>,
    /// Stashed items whose id a live item took meanwhile (the same hook re-added, a new file at the command's path): not listed, but a
    /// toggle carrying their revision answers `STASH_CONFLICT` rather than a bare conflict.
    shadowed: IndexMap<String, Entry>,
    file_errors: Vec<ProfileFileError>,
}
impl LoadedState {
    /// One part of a read; a failure (EACCES, EIO, …) becomes a `file_errors` entry and `fallback`.
    fn tolerant<T>(&mut self, path: &str, fallback: T, read: rt::Result<T>) -> T {
        read.unwrap_or_else(|error| {
            self.file_error(path, error.message());
            fallback
        })
    }

    fn file_error(&mut self, path: &str, message: &str) {
        self.file_errors.push(ProfileFileError { path: path.to_owned(), message: message.to_owned() });
    }

    /// `settings.<map>[key]`, when that map is an object.
    fn setting(&self, map: &str, key: &str) -> Option<&Value> {
        json::record(self.settings.as_ref()?.get(map))?.get(key)
    }

    /// The plugins installed from a marketplace.
    fn plugins_of<'a>(&'a self, marketplace: &'a str) -> impl Iterator<Item = &'a InstalledPlugin> {
        self.plugins.iter().filter(move |plugin| plugin.marketplace == marketplace)
    }

    fn marketplace_names(&self) -> Vec<String> {
        self.marketplaces.iter().map(|marketplace| marketplace.name.clone()).collect()
    }
}

/// What the plugins ship, so the other loaders can place it, and the plugin items themselves.
#[derive(Default)]
struct PluginEntries {
    plugins: Vec<Entry>,
    skills: Vec<Entry>,
    commands: Vec<Entry>,
    mcp: Vec<Entry>,
}

/// One plugin's directory.
#[derive(Default)]
struct PluginContent {
    manifest: Option<Map<String, Value>>,
    skills: Vec<ScannedSkill>,
    commands: Vec<ScannedCommand>,
    mcp: IndexMap<String, Map<String, Value>>,
    provides: PluginProvides,
}

/// How a hook is listed.
struct HookItemOptions<'a> {
    id: &'a str,
    enabled: bool,
    managed: bool,
    stashed: bool,
    path: &'a str,
}

#[derive(Clone, Copy, PartialEq)]
enum Need {
    Edit,
    Toggle,
    Delete,
}

/// What [`ClaudeProfileAdapter::new`] takes next to the context.
#[derive(Clone)]
pub struct ClaudeProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    pub stash: Rc<ProfileStash>,
    /// Default: [`run_agent_cli_or_throw`].
    pub run_cli: Option<RunAgentCliFn>,
    /// The CLI's binary as the registry resolves it NOW, asked before each CLI call. In TS the context's `bin` is a getter, so a CLI
    /// installed or moved after boot is picked up; the Rust context holds a value, so the daemon's factory passes the getter here.
    /// Default: the context's `bin`.
    pub bin: Option<Rc<dyn Fn() -> Option<String>>>,
}
impl ClaudeProfileAdapterDeps {
    /// `{ backups, stash }`.
    pub fn new(backups: Rc<ProfileBackups>, stash: Rc<ProfileStash>) -> Self {
        Self { backups, stash, run_cli: None, bin: None }
    }
}

/// Claude's adapter. Shared as `Rc<dyn ProfileAdapter>`; it keeps no state between calls: every call reads the disk.
pub struct ClaudeProfileAdapter {
    ctx: ProfileAdapterContext,
    backups: Rc<ProfileBackups>,
    stash: Rc<ProfileStash>,
    run_cli: RunAgentCliFn,
    bin: Rc<dyn Fn() -> Option<String>>,
    secrets: SecretDigester,
}

impl ClaudeProfileAdapter {
    pub fn new(ctx: ProfileAdapterContext, deps: ClaudeProfileAdapterDeps) -> Self {
        let fixed_bin = ctx.bin.clone();
        Self {
            ctx,
            backups: deps.backups,
            stash: deps.stash,
            run_cli: deps.run_cli.unwrap_or_else(|| Rc::new(|run| Box::pin(run_agent_cli_or_throw(run)))),
            bin: deps.bin.unwrap_or_else(|| Rc::new(move || fixed_bin.clone())),
            secrets: SecretDigester::new(),
        }
    }
}

// Paths
impl ClaudeProfileAdapter {
    fn settings_path(&self) -> String {
        join(&[&self.ctx.homes.claude_dir, "settings.json"])
    }
    fn instructions_path(&self) -> String {
        join(&[&self.ctx.homes.claude_dir, "CLAUDE.md"])
    }
    fn skills_root(&self) -> String {
        join(&[&self.ctx.homes.claude_dir, "skills"])
    }
    fn commands_root(&self) -> String {
        join(&[&self.ctx.homes.claude_dir, "commands"])
    }
    fn installed_plugins_path(&self) -> String {
        join(&[&self.ctx.homes.claude_dir, "plugins", "installed_plugins.json"])
    }
    fn known_marketplaces_path(&self) -> String {
        join(&[&self.ctx.homes.claude_dir, "plugins", "known_marketplaces.json"])
    }
    fn write_options(&self) -> ProfileWriteOptions {
        ProfileWriteOptions::new(self.backups.clone(), AGENT)
    }
}

// Reading

/// A JSON file read tolerantly: missing is `None`; unreadable is `None` plus the error, also added to `file_errors`.
async fn read_parsed<T>(
    path: &str,
    parse: impl FnOnce(&str) -> rt::Result<T>,
    file_errors: &mut Vec<ProfileFileError>,
) -> (Option<T>, Option<String>) {
    match read_text_if_exists(path).await.and_then(|text| text.as_deref().map(parse).transpose()) {
        Ok(value) => (value, None),
        Err(error) => {
            file_errors.push(ProfileFileError { path: path.to_owned(), message: error.message().to_owned() });
            (None, Some(error.message().to_owned()))
        }
    }
}

/// `item` with the revision of its content and on/off state. The row's keys go out in the order TS's literals have them: these, then `locked`,
/// `warnings` and `revision`.
fn with_revision(item: ProfileItem, content: Value) -> ProfileItem {
    let keys: &[&str] = if item.source.r#type == ProfileItemSourceType::Plugin {
        &["id", "kind", "name", "description", "toggleable", "editable", "deletable", "source", "enabled", "path", "meta", "locked", "warnings"]
    } else if item.kind == ProfileItemKind::Hook {
        &["id", "kind", "name", "description", "enabled", "toggleable", "editable", "deletable", "source", "path", "stashed", "meta", "locked", "warnings"]
    } else {
        &["id", "kind", "name", "description", "enabled", "toggleable", "editable", "deletable", "stashed", "source", "path", "meta", "locked", "warnings"]
    };
    let revision = content_hash(json!({ "content": content, "enabled": item.enabled }));
    ProfileItem { revision, origin: rt::Origin::ordered(keys), ..item }
}

/// An MCP definition's transport as the row shows it: `String(def.type)` for one the editor cannot represent.
fn transport_label(def: &Map<String, Value>) -> String {
    mcp_transport_of(def).map_or_else(|| type_label(def), |transport| transport.to_string())
}
fn type_label(def: &Map<String, Value>) -> String {
    def.get("type").map_or_else(|| "undefined".to_owned(), json::string)
}

fn meta<const N: usize>(entries: [(&str, Option<String>); N]) -> Option<IndexMap<String, String>> {
    Some(entries.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect())
}

/// The text of a field of a plugin's manifest.
fn manifest_text(manifest: Option<&Map<String, Value>>, field: &str) -> Option<String> {
    manifest?.get(field)?.as_str().map(str::to_owned)
}

/// A marketplace's own source object: the known one, else the one settings.json declares.
fn raw_source(known: Option<&KnownMarketplace>, declared: Option<&Map<String, Value>>) -> Map<String, Value> {
    match known {
        Some(known) => known.source.clone(),
        None => json::record(declared.and_then(|declared| declared.get("source"))).cloned().unwrap_or_default(),
    }
}

async fn read_plugin_content(install_path: &str) -> rt::Result<Option<PluginContent>> {
    if path_kind(install_path).await?.is_none() {
        return Ok(None);
    }
    let manifest = read_plugin_manifest(install_path).await;
    let skills = scan_skills(&join(&[install_path, "skills"])).await?;
    let commands = scan_commands(&join(&[install_path, "commands"]), ScanCommandsOptions { nested: true }).await?;
    let mcp = read_plugin_mcp_servers(install_path, manifest.as_ref()).await;
    let scanned = ScannedPluginCounts { skills: skills.len() as i64, commands: commands.len() as i64, mcp_servers: mcp.len() as i64 };
    let provides = plugin_provides(install_path, scanned).await;
    Ok(Some(PluginContent { manifest, skills, commands, mcp, provides }))
}

fn hook_item(event: &str, matcher: Option<&str>, handler: &Map<String, Value>, options: HookItemOptions<'_>) -> ProfileItem {
    let text = |field: &str| handler.get(field).and_then(Value::as_str);
    let kind = text("type").unwrap_or("command");
    let HookItemOptions { id, enabled, managed: locked, stashed, path } = options;
    let item = ProfileItem {
        id: id.to_owned(),
        kind: ProfileItemKind::Hook,
        name: text("command").map_or_else(|| format!("{kind} hook"), str::to_owned),
        description: Some(matcher.map_or_else(|| event.to_owned(), |matcher| format!("{event} · {matcher}"))),
        enabled,
        toggleable: !locked,
        // Only command handlers fit the editor; stashed ones are edited after turning them back on.
        editable: !locked && !stashed && kind == "command",
        deletable: !locked,
        locked,
        source: if locked { orquester_source() } else { user_source() },
        path: Some(path.to_owned()),
        stashed: stashed.then_some(true),
        meta: meta([("event", Some(event.to_owned())), ("type", Some(kind.to_owned())), ("matcher", matcher.map(str::to_owned))]),
        ..Default::default()
    };
    with_revision(item, json!({ "event": event, "matcher": matcher, "handler": handler }))
}

fn find<'a>(state: &'a LoadedState, id: &str) -> rt::Result<&'a Entry> {
    state.entries.get(id).ok_or_else(|| profile_errors::not_found(id).into())
}

async fn read_document(file: &str) -> rt::Result<MarkdownDocument> {
    let text = read_text_if_exists(file).await?.ok_or_else(|| profile_errors::not_found(file))?;
    parse_markdown_document(&text, FrontmatterYamlOptions::default()).map_err(|error| profile_errors::unreadable(file, error.message()).into())
}

async fn read_document_view(file: &str) -> rt::Result<MarkdownDocumentView> {
    let MarkdownDocument { frontmatter, body, .. } = read_document(file).await?;
    Ok(MarkdownDocumentView { frontmatter: frontmatter_to_json(&frontmatter), body })
}

impl ClaudeProfileAdapter {
    async fn load(&self) -> rt::Result<LoadedState> {
        let mut file_errors = Vec::new();
        let (settings, settings_error) = read_parsed(&self.settings_path(), parse_json_object, &mut file_errors).await;
        let parse_live = |text: &str| {
            let doc = parse_json_object(text)?;
            mcp_servers_of(&doc)?;
            Ok(doc)
        };
        let (claude_json, claude_json_error) = read_parsed(&self.ctx.homes.claude_json, parse_live, &mut file_errors).await;
        let (plugins, _) = read_parsed(&self.installed_plugins_path(), parse_installed_plugins, &mut file_errors).await;
        let (marketplaces, _) = read_parsed(&self.known_marketplaces_path(), parse_known_marketplaces, &mut file_errors).await;
        let mut state = LoadedState {
            settings,
            settings_error,
            claude_json,
            claude_json_error,
            plugins: plugins.unwrap_or_default(),
            marketplaces: marketplaces.unwrap_or_default(),
            file_errors,
            ..Default::default()
        };
        let shipped = self.load_plugins(&mut state).await;
        self.load_mcp(&mut state, shipped.mcp)?;
        self.load_skills(&mut state, shipped.skills).await;
        for entry in shipped.plugins {
            self.add(&mut state, entry);
        }
        self.load_marketplaces(&mut state);
        let stashed = state.tolerant(&join(&[&self.stash.dir, AGENT]), Vec::new(), self.stash.list(AGENT).await);
        self.load_hooks(&mut state, &stashed);
        self.load_commands(&mut state, shipped.commands, &stashed).await;
        Ok(state)
    }

    fn add(&self, state: &mut LoadedState, entry: Entry) {
        let id = entry.item.id.clone();
        if state.entries.contains_key(&id) {
            self.ctx.logger.warn(&format!("agent-profile claude: skipping a second item with id {id}"));
            return;
        }
        state.entries.insert(id, entry);
    }

    fn load_mcp(&self, state: &mut LoadedState, plugin_mcp: Vec<Entry>) -> rt::Result<()> {
        let servers = state.claude_json.as_ref().map_or_else(|| Ok(Map::new()), mcp_servers_of)?;
        for (name, def) in servers {
            let Value::Object(def) = def else { continue };
            let transport = mcp_transport_of(&def);
            let mut warnings = Vec::new();
            if transport.is_none() {
                warnings.push(warning("unsupported-transport", format!("Transport \"{}\" cannot be edited here.", type_label(&def))));
            }
            let off_note = format!(
                "Turning it off adds it to deniedMcpServers in settings.json, which also blocks a project MCP server named \"{name}\"."
            );
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Mcp, &name),
                kind: ProfileItemKind::Mcp,
                name: name.clone(),
                enabled: !is_mcp_denied(state.settings.as_ref(), &name),
                toggleable: true,
                editable: transport.is_some(),
                deletable: true,
                source: user_source(),
                path: Some(self.ctx.homes.claude_json.clone()),
                warnings,
                meta: meta([("transport", Some(transport_label(&def))), ("target", mcp_target(&def)), ("offNote", Some(off_note))]),
                ..Default::default()
            };
            let item = with_revision(item, self.secrets.masked(&def).into());
            self.add(state, Entry { item, data: EntryData::Mcp { plugin: false, name, def } });
        }
        for entry in plugin_mcp {
            self.add(state, entry);
        }
        Ok(())
    }

    async fn load_skills(&self, state: &mut LoadedState, plugin_skills: Vec<Entry>) {
        let root = self.skills_root();
        for skill in state.tolerant(&root, Vec::new(), scan_skills(&root).await) {
            if skill.name == SYNCED_DIR {
                continue;
            }
            let override_ = skill_override(state.settings.as_ref(), &skill.name).map(str::to_owned);
            let mut warnings = Vec::new();
            let mut text = None;
            if let Some(error) = &skill.error {
                warnings.push(unreadable_warning(error));
                state.file_error(&skill.skill_file, error);
            } else {
                text = read_text_if_exists(&skill.skill_file).await.ok().flatten();
            }
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Skill, &skill.name),
                kind: ProfileItemKind::Skill,
                name: skill.name.clone(),
                description: skill.description.clone(),
                enabled: override_.as_deref() != Some("off"),
                toggleable: true,
                editable: skill.error.is_none(),
                deletable: true,
                source: user_source(),
                path: Some(skill.dir.clone()),
                warnings,
                meta: meta([
                    ("symlink", skill.is_symlink.then(|| "true".to_owned())),
                    ("override", override_.filter(|value| value != "off" && value != "on")),
                ]),
                ..Default::default()
            };
            let item = with_revision(item, json!({ "text": text, "error": skill.error }));
            self.add(state, Entry { item, data: EntryData::Skill { plugin: false, skill } });
        }
        for entry in plugin_skills {
            self.add(state, entry);
        }
    }

    /// Plugin items plus what each ships (skills, commands, MCP servers), so the other loaders can place them.
    async fn load_plugins(&self, state: &mut LoadedState) -> PluginEntries {
        let mut out = PluginEntries::default();
        for plugin in state.plugins.clone() {
            let read = state.tolerant(&plugin.install_path, None, read_plugin_content(&plugin.install_path).await);
            let present = read.is_some();
            let PluginContent { manifest, skills, commands, mcp, provides } = read.unwrap_or_default();
            let enabled =
                is_plugin_enabled(state.settings.as_ref(), &plugin.id, manifest.as_ref().and_then(|manifest| manifest.get("defaultEnabled")));
            let read_only = |kind: ProfileItemKind, name: String, path: &str| ProfileItem {
                id: item_id(kind, &name),
                kind,
                name,
                enabled,
                source: plugin_item_source(&plugin),
                path: Some(path.to_owned()),
                ..Default::default()
            };
            for skill in skills {
                let item = read_only(ProfileItemKind::Skill, format!("{}:{}", plugin.name, skill.name), &skill.dir);
                let item = with_revision(
                    ProfileItem { description: skill.description.clone(), ..item },
                    json!({ "plugin": plugin.id, "frontmatter": frontmatter_to_json(&skill.frontmatter) }),
                );
                out.skills.push(Entry { item, data: EntryData::Skill { plugin: true, skill } });
            }
            for command in commands {
                let item = read_only(ProfileItemKind::Command, format!("{}:{}", plugin.name, command.name), &command.file);
                let item = with_revision(
                    ProfileItem { description: command.description.clone(), ..item },
                    json!({ "plugin": plugin.id, "frontmatter": frontmatter_to_json(&command.frontmatter) }),
                );
                out.commands.push(Entry { item, data: EntryData::Command { plugin: true, command } });
            }
            for (name, def) in mcp {
                let item = read_only(ProfileItemKind::Mcp, format!("plugin:{}:{name}", plugin.name), &plugin.install_path);
                let item = with_revision(
                    ProfileItem { meta: meta([("transport", Some(transport_label(&def))), ("target", mcp_target(&def))]), ..item },
                    json!({ "plugin": plugin.id, "def": self.secrets.masked(&def) }),
                );
                out.mcp.push(Entry { item, data: EntryData::Mcp { plugin: true, name, def } });
            }
            let missing = || warning("plugin-cache-missing", format!("Plugin cache missing at {}; reinstall it.", plugin.install_path));
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Plugin, &plugin.id),
                kind: ProfileItemKind::Plugin,
                name: plugin.id.clone(),
                description: manifest_text(manifest.as_ref(), "description"),
                enabled,
                toggleable: true,
                editable: false,
                deletable: true,
                source: user_source(),
                path: Some(plugin.install_path.clone()),
                warnings: if present { Vec::new() } else { vec![missing()] },
                meta: meta([
                    ("version", manifest_text(manifest.as_ref(), "version").or_else(|| plugin.version.clone())),
                    ("marketplace", Some(plugin.marketplace.clone()).filter(|marketplace| !marketplace.is_empty())),
                ]),
                ..Default::default()
            };
            let item = with_revision(item, json!({ "installPath": plugin.install_path, "version": plugin.version }));
            out.plugins.push(Entry { item, data: EntryData::Plugin { plugin, manifest, provides } });
        }
        out
    }

    fn load_marketplaces(&self, state: &mut LoadedState) {
        let declared = json::record(state.settings.as_ref().and_then(|settings| settings.get("extraKnownMarketplaces"))).cloned().unwrap_or_default();
        let names: IndexSet<String> = state.marketplace_names().into_iter().chain(declared.keys().cloned()).collect();
        let mut names: Vec<String> = names.into_iter().collect();
        rt::sort::sort(&mut names);
        for name in names {
            let known = state.marketplaces.iter().find(|marketplace| marketplace.name == name).cloned();
            let declared = json::record(declared.get(&name)).cloned();
            let raw_source = raw_source(known.as_ref(), declared.as_ref());
            let plugins = state.plugins_of(&name).count();
            let install_location = known.as_ref().and_then(|known| known.install_location.clone());
            let not_cloned = "Declared in settings.json but not fetched yet; Claude fetches it at its next start.";
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Marketplace, &name),
                kind: ProfileItemKind::Marketplace,
                name: name.clone(),
                enabled: true,
                toggleable: false,
                editable: false,
                deletable: true,
                source: user_source(),
                path: install_location.clone(),
                warnings: if known.is_none() { vec![warning("not-cloned", not_cloned)] } else { Vec::new() },
                meta: meta([
                    ("source", Some(marketplace_source_arg(&to_marketplace_source(&raw_source)))),
                    ("installedPlugins", Some(plugins.to_string())),
                ]),
                ..Default::default()
            };
            let item = with_revision(item, json!({ "source": raw_source, "installLocation": install_location, "declared": declared.is_some() }));
            self.add(state, Entry { item, data: EntryData::Marketplace { name, known, declared } });
        }
    }

    fn load_hooks(&self, state: &mut LoadedState, stashed: &[StashEntry]) {
        let settings_path = self.settings_path();
        for hook in list_settings_hooks(state.settings.as_ref()) {
            if let Some(existing) = state.entries.get_mut(&hook.id) {
                existing.item.warnings.push(warning("duplicate", "The same hook is listed more than once in settings.json."));
                continue;
            }
            let options = HookItemOptions { id: &hook.id, enabled: true, managed: hook.managed, stashed: false, path: &settings_path };
            let item = hook_item(&hook.event, hook.matcher.as_deref(), &hook.handler, options);
            self.add(state, Entry { item, data: EntryData::Hook(hook) });
        }
        for entry in stashed.iter().filter(|entry| entry.kind == ProfileItemKind::Hook) {
            let Some(fragment) = parse_hook_fragment(entry.original.data()) else {
                self.ctx.logger.warn(&format!("agent-profile claude: stashed hook {} has no usable fragment", entry.dir));
                continue;
            };
            let options = HookItemOptions { id: &entry.id, enabled: false, managed: false, stashed: true, path: &entry.dir };
            let item = hook_item(&fragment.event, fragment.matcher.as_deref(), &fragment.handler, options);
            let stashed_entry = Entry { item, data: EntryData::StashedHook(fragment) };
            self.add_stashed(state, stashed_entry, "A turned-off copy of this hook is also stashed.");
        }
    }

    /// Lists a stashed item, or, when a live one took its id, warns on that one and keeps the stashed one as shadowed.
    fn add_stashed(&self, state: &mut LoadedState, entry: Entry, message: &str) {
        if let Some(live) = state.entries.get_mut(&entry.item.id) {
            live.item.warnings.push(warning("stashed-copy", message));
            state.shadowed.insert(entry.item.id.clone(), entry);
            return;
        }
        self.add(state, entry);
    }

    async fn load_commands(&self, state: &mut LoadedState, plugin_commands: Vec<Entry>, stashed: &[StashEntry]) {
        let root = self.commands_root();
        for command in state.tolerant(&root, Vec::new(), scan_commands(&root, ScanCommandsOptions { nested: true }).await) {
            let mut warnings = Vec::new();
            let mut text = None;
            if let Some(error) = &command.error {
                warnings.push(unreadable_warning(error));
                state.file_error(&command.file, error);
            } else {
                text = read_text_if_exists(&command.file).await.ok().flatten();
            }
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Command, &command.name),
                kind: ProfileItemKind::Command,
                name: command.name.clone(),
                description: command.description.clone(),
                enabled: true,
                toggleable: true,
                editable: command.error.is_none(),
                deletable: true,
                source: user_source(),
                path: Some(command.file.clone()),
                warnings,
                ..Default::default()
            };
            let item = with_revision(item, json!({ "text": text, "error": command.error }));
            self.add(state, Entry { item, data: EntryData::Command { plugin: false, command } });
        }
        for entry in stashed.iter().filter(|entry| entry.kind == ProfileItemKind::Command) {
            let Some(payload_path) = entry.payload_path.clone() else { continue };
            let text = read_text_if_exists(&payload_path).await.ok().flatten();
            let document = text.as_deref().and_then(|text| parse_markdown_document(text, FrontmatterYamlOptions::default()).ok());
            let description = document.as_ref().and_then(|document| Some(str16::trim(document.frontmatter.get("description")?.as_str()?)));
            let item = ProfileItem {
                id: entry.id.clone(),
                kind: ProfileItemKind::Command,
                name: entry.name.clone(),
                description: json::non_empty(description).map(str::to_owned),
                enabled: false,
                toggleable: true,
                editable: false,
                deletable: true,
                stashed: Some(true),
                source: user_source(),
                path: Some(payload_path.clone()),
                ..Default::default()
            };
            let item = with_revision(item, json!({ "text": text, "error": null }));
            let stashed_entry = Entry { item, data: EntryData::StashedCommand { name: entry.name.clone(), payload_path } };
            self.add_stashed(state, stashed_entry, "A turned-off copy with the same name is stashed; delete this one to get it back.");
        }
        for entry in plugin_commands {
            self.add(state, entry);
        }
    }

    /// The state for a mutation of `id`: found, not locked, capable of `need`, and still at `revision`.
    async fn target(&self, id: &str, revision: &str, need: Need) -> rt::Result<LoadedState> {
        let state = self.load().await?;
        let item = &find(&state, id)?.item;
        if item.locked {
            return Err(profile_errors::locked(&item.name).into());
        }
        if need == Need::Edit && !item.editable {
            return Err(profile_errors::not_editable(&item.name).into());
        }
        if need == Need::Toggle && !item.toggleable {
            return Err(profile_errors::not_toggleable(&item.name).into());
        }
        if need == Need::Delete && !item.deletable {
            return Err(profile_errors::not_deletable(&item.name).into());
        }
        if item.revision != revision {
            if need == Need::Toggle && state.shadowed.get(id).is_some_and(|shadow| shadow.item.revision == revision) {
                return Err(profile_errors::stash_conflict(item.path.as_deref().unwrap_or(id)).into());
            }
            return Err(profile_errors::conflict().into());
        }
        Ok(state)
    }

    fn require_settings(&self, state: &LoadedState) -> rt::Result<()> {
        match &state.settings_error {
            Some(error) => Err(profile_errors::unreadable(&self.settings_path(), error).into()),
            None => Ok(()),
        }
    }

    fn require_claude_json(&self, state: &LoadedState) -> rt::Result<()> {
        match &state.claude_json_error {
            Some(error) => Err(profile_errors::unreadable(&self.ctx.homes.claude_json, error).into()),
            None => Ok(()),
        }
    }

    async fn patch_settings<T>(&self, mutate: impl FnOnce(&mut SettingsDoc) -> rt::Result<T>) -> rt::Result<T> {
        patch_settings(&self.settings_path(), mutate, &self.write_options()).await
    }

    /// [`Self::patch_settings`] with a change that cannot fail.
    async fn edit_settings<T>(&self, change: impl FnOnce(&mut SettingsDoc) -> T) -> rt::Result<T> {
        self.patch_settings(|doc| Ok(change(doc))).await
    }

    async fn update_mcp_servers<T>(&self, mutate: impl FnOnce(&mut Map<String, Value>) -> rt::Result<T>) -> rt::Result<T> {
        update_claude_json_mcp_servers(&self.ctx.homes.claude_json, mutate, ClaudeJsonUpdateOptions::new(self.backups.clone(), AGENT)).await
    }

    /// The server's definition on the lock's fresh copy, which must still be what the owner saw.
    fn unchanged_server(&self, servers: &Map<String, Value>, name: &str, enabled: bool, revision: &str) -> rt::Result<Map<String, Value>> {
        let current = json::record(servers.get(name));
        let is_same =
            |current: &&Map<String, Value>| content_hash(json!({ "content": self.secrets.masked(current), "enabled": enabled })) == revision;
        current.filter(is_same).cloned().ok_or_else(|| profile_errors::conflict().into())
    }
}

fn mutated(kind: ProfileItemKind, name: &str) -> AdapterMutationResult {
    AdapterMutationResult { item_ids: vec![item_id(kind, name)], notes: Vec::new() }
}

// Create
impl ClaudeProfileAdapter {
    async fn create_mcp(
        &self,
        name: &str,
        build: impl FnOnce(Option<&Map<String, Value>>) -> rt::Result<Map<String, Value>>,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<AdapterMutationResult> {
        assert_mcp_server_name(name)?;
        let state = self.load().await?;
        self.require_claude_json(&state)?;
        let created = self
            .update_mcp_servers(|servers| {
                let mut target = name.to_owned();
                let mut existing = None;
                if servers.contains_key(name) {
                    match on_conflict {
                        ProfileConflictPolicy::Fail => return Err(profile_errors::exists(name).into()),
                        ProfileConflictPolicy::KeepBoth => target = keep_both_mcp_name(servers, name, &IndexSet::new()),
                        ProfileConflictPolicy::Replace => existing = json::record(servers.get(name)),
                    }
                }
                let def = build(existing)?;
                servers.insert(target.clone(), def.into());
                Ok(target)
            })
            .await?;
        let mut result = mutated(ProfileItemKind::Mcp, &created);
        if is_mcp_denied(state.settings.as_ref(), &created) {
            result.notes.push(format!("\"{created}\" is listed in deniedMcpServers, so it stays off until you turn it on."));
        }
        Ok(result)
    }

    /// The write options of a create: the draft's frontmatter alone.
    fn create_options(&self) -> MarkdownWriteOptions {
        MarkdownWriteOptions::from(&self.write_options()).with_merge_existing(false)
    }

    async fn create_skill(&self, document: MarkdownDocumentDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        let target = self.claim_skill_name(&document.name, on_conflict, &IndexSet::new()).await?;
        write_skill(&self.skills_root(), MarkdownDocumentDraft { name: target.clone(), ..document }, &self.create_options()).await?;
        Ok(mutated(ProfileItemKind::Skill, &target))
    }

    async fn is_skill_name_taken(&self, candidate: &str, also_taken: &IndexSet<String>) -> rt::Result<bool> {
        Ok(candidate == SYNCED_DIR || also_taken.contains(candidate) || path_kind(&join(&[&self.skills_root(), candidate])).await?.is_some())
    }

    /// The directory name a new skill lands in, per `on_conflict`; "replace" removes the old directory (backed up).
    async fn claim_skill_name(&self, name: &str, on_conflict: ProfileConflictPolicy, also_taken: &IndexSet<String>) -> rt::Result<String> {
        assert_skill_name(name)?;
        assert_safe_segment(name)?;
        if name == SYNCED_DIR {
            return Err(profile_errors::invalid_name(format!("\"{SYNCED_DIR}\" is Claude's own directory under skills/.")).into());
        }
        if self.is_skill_name_taken(name, also_taken).await? {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(name).into()),
                ProfileConflictPolicy::KeepBoth => {
                    return unique_name_async(name, async |candidate: &str| self.is_skill_name_taken(candidate, also_taken).await).await;
                }
                ProfileConflictPolicy::Replace => {
                    remove_profile_path(&join(&[&self.skills_root(), name]), &self.write_options()).await?;
                }
            }
        }
        Ok(name.to_owned())
    }

    fn command_file(&self, name: &str) -> rt::Result<String> {
        assert_command_name(name)?;
        let mut file = self.commands_root();
        for segment in name.split('/') {
            assert_safe_segment(segment)?;
            file = join(&[&file, segment]);
        }
        Ok(format!("{file}.md"))
    }

    async fn is_command_name_taken(&self, candidate: &str, also_taken: &IndexSet<String>) -> rt::Result<bool> {
        Ok(also_taken.contains(candidate)
            || path_kind(&self.command_file(candidate)?).await?.is_some()
            || self.is_command_stashed(candidate).await?)
    }

    async fn is_command_stashed(&self, name: &str) -> rt::Result<bool> {
        Ok(self.stash.get(AGENT, ProfileItemKind::Command, &item_id(ProfileItemKind::Command, name)).await?.is_some())
    }

    /// The command name a new command takes, per `on_conflict`; "replace" removes the file and any stashed copy.
    async fn claim_command_name(&self, name: &str, on_conflict: ProfileConflictPolicy, also_taken: &IndexSet<String>) -> rt::Result<String> {
        let file = self.command_file(name)?;
        if self.is_command_name_taken(name, also_taken).await? {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(name).into()),
                ProfileConflictPolicy::KeepBoth => {
                    return unique_name_async(name, async |candidate: &str| self.is_command_name_taken(candidate, also_taken).await).await;
                }
                ProfileConflictPolicy::Replace => {
                    remove_profile_path(&file, &self.write_options()).await?;
                    self.stash.remove(AGENT, ProfileItemKind::Command, &item_id(ProfileItemKind::Command, name)).await?;
                }
            }
        }
        Ok(name.to_owned())
    }

    async fn create_command(&self, document: impl Into<MarkdownItemDraft>, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        let document = document.into();
        let target = self.claim_command_name(&document.name, on_conflict, &IndexSet::new()).await?;
        write_command(&self.commands_root(), MarkdownItemDraft { name: target.clone(), ..document }, &self.create_options()).await?;
        Ok(mutated(ProfileItemKind::Command, &target))
    }

    async fn create_hook(&self, draft: &HookDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        let fragment = hook_fragment_from_draft(draft, &Map::new(), None)?;
        let id = claude_hook_id(&fragment.event, fragment.matcher.as_deref(), &fragment.handler);
        let state = self.load().await?;
        self.require_settings(&state)?;
        let result = AdapterMutationResult { item_ids: vec![id.clone()], notes: Vec::new() };
        if state.entries.contains_key(&id) {
            if on_conflict == ProfileConflictPolicy::Replace {
                return Ok(result);
            }
            return Err(profile_errors::exists(&draft.command).into());
        }
        self.edit_settings(|doc| insert_settings_hook(doc, &fragment)).await?;
        Ok(result)
    }

    async fn cli(&self, args: &[&str], label: &str, timeout_ms: i64) -> rt::Result<()> {
        let bin = (self.bin)().ok_or_else(|| profile_errors::not_installed(LABEL))?;
        let home = &self.ctx.homes.home;
        // The CLI must change the files this adapter reads: `<home>/.claude` by default (no CLAUDE_CONFIG_DIR, so no account home leaks
        // in), or the directory the daemon's own CLAUDE_CONFIG_DIR moved it to.
        let claude_dir = &self.ctx.homes.claude_dir;
        let mut env = IndexMap::from([("HOME".to_owned(), home.clone())]);
        if path::resolve(&[claude_dir]) != path::resolve(&[home, ".claude"]) {
            env.insert("CLAUDE_CONFIG_DIR".to_owned(), claude_dir.clone());
        }
        (self.run_cli)(AgentCliRun {
            bin,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout_ms,
            cwd: Some(home.clone()),
            env: Some(env),
            label: Some(label.to_owned()),
            redact: Some(RedactCliOutputOptions { home_dirs: Some(vec![home.clone()]), ..Default::default() }),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    async fn install_plugin(&self, draft: &PluginInstallDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        let PluginInstallDraft::Marketplace { plugin, marketplace } = draft else {
            return Err(profile_errors::invalid("Claude installs plugins from a marketplace: pick a marketplace and a plugin.").into());
        };
        assert_cli_name(plugin, "plugin")?;
        assert_cli_name(marketplace, "marketplace")?;
        let plugin_id = format!("{plugin}@{marketplace}");
        let id = item_id(ProfileItemKind::Plugin, &plugin_id);
        let state = self.load().await?;
        if state.entries.contains_key(&id) && on_conflict != ProfileConflictPolicy::Replace {
            return Err(profile_errors::exists(&plugin_id).into());
        }
        self.cli(&["plugin", "install", &plugin_id, "--scope", "user"], "claude plugin install", INSTALL_TIMEOUT_MS).await?;
        Ok(AdapterMutationResult { item_ids: vec![id], notes: vec![NEW_SESSIONS_NOTE.to_owned()] })
    }

    async fn add_marketplace(&self, draft: &MarketplaceDraft) -> rt::Result<AdapterMutationResult> {
        validate_marketplace_source(&draft.source)?;
        let arg = marketplace_source_arg(&draft.source);
        let before = self.load().await?.marketplace_names();
        self.cli(&["plugin", "marketplace", "add", &arg, "--scope", "user"], "claude plugin marketplace add", INSTALL_TIMEOUT_MS).await?;
        let mut added = self.load().await?.marketplace_names();
        added.retain(|name| !before.contains(name));
        let mut notes = Vec::new();
        if json::non_empty(draft.name.as_deref()).is_some_and(|name| !added.iter().any(|added| added == name)) {
            notes.push(if added.is_empty() {
                "Claude names a marketplace from its own manifest; the name you gave was not used.".to_owned()
            } else {
                format!("Claude names a marketplace from its own manifest: it was added as \"{}\".", added.join("\", \""))
            });
        }
        Ok(AdapterMutationResult { item_ids: added.iter().map(|name| item_id(ProfileItemKind::Marketplace, name)).collect(), notes })
    }
}

// Update
impl ClaudeProfileAdapter {
    async fn update_mcp(&self, state: &LoadedState, name: &str, revision: &str, draft: &McpServerDraft) -> rt::Result<AdapterMutationResult> {
        self.require_claude_json(state)?;
        let next_name = draft.name.as_str();
        // Claude itself accepts names this rule refuses (`1password`): an edit that keeps the name must not be blocked by it; a rename is
        // validated.
        if next_name != name {
            assert_mcp_server_name(next_name)?;
            // An off switch is keyed by name: without a readable settings.json a rename could lose one.
            self.require_settings(state)?;
        }
        let enabled = !is_mcp_denied(state.settings.as_ref(), name);
        self.update_mcp_servers(|servers| {
            let current = self.unchanged_server(servers, name, enabled, revision)?;
            if next_name != name && servers.contains_key(next_name) {
                return Err(profile_errors::exists(next_name).into());
            }
            let def = definition_from_draft(draft, Some(&current))?;
            if next_name == name {
                servers.insert(name.to_owned(), def.into());
                return Ok(());
            }
            // Rename in place: the server keeps its position among the others.
            let rename = |(key, value)| if key == name { (next_name.to_owned(), Value::Object(def.clone())) } else { (key, value) };
            *servers = std::mem::take(servers).into_iter().map(rename).collect();
            Ok(())
        })
        .await?;
        let mut result = mutated(ProfileItemKind::Mcp, next_name);
        if next_name != name && !enabled {
            self.patch_settings(|doc| {
                allow_mcp(doc, name);
                deny_mcp(doc, next_name);
                Ok(())
            })
            .await?;
            result.notes.push(format!("Its deniedMcpServers entry now names \"{next_name}\"."));
        }
        Ok(result)
    }

    async fn update_skill(&self, state: &LoadedState, skill: &ScannedSkill, document: MarkdownDocumentDraft) -> rt::Result<AdapterMutationResult> {
        let name = document.name.clone();
        if name != skill.name {
            assert_skill_name(&name)?;
            assert_safe_segment(&name)?;
            let next = join(&[&self.skills_root(), &name]);
            if name == SYNCED_DIR || path_kind(&next).await?.is_some() {
                return Err(profile_errors::exists(&name).into());
            }
            // As for an MCP server: the override is keyed by name.
            self.require_settings(state)?;
            let override_ = skill_override(state.settings.as_ref(), &skill.name);
            // A rename loses nothing (a symlinked skill renames its link), so no backup is taken.
            fs::rename(&skill.dir, &next).await?;
            if let Some(override_) = override_ {
                self.patch_settings(|doc| {
                    let mut overrides = json::record(doc.get("skillOverrides")).cloned().unwrap_or_default();
                    overrides.shift_remove(&skill.name);
                    overrides.insert(name.clone(), override_.into());
                    json::order_keys(&mut overrides);
                    doc.insert("skillOverrides".to_owned(), overrides.into());
                    Ok(())
                })
                .await?;
            }
            // The override an "off" replaced follows the skill to its new name.
            let old_id = item_id(ProfileItemKind::Skill, &skill.name);
            let remembered = self.recall_value(ProfileItemKind::Skill, &old_id).await?;
            self.stash.remove(AGENT, ProfileItemKind::Skill, &old_id).await?;
            self.remember_value(ProfileItemKind::Skill, &item_id(ProfileItemKind::Skill, &name), &name, remembered).await?;
        }
        write_skill(&self.skills_root(), document, &(&self.write_options()).into()).await?;
        Ok(mutated(ProfileItemKind::Skill, &name))
    }

    async fn update_command(&self, command: &ScannedCommand, document: MarkdownDocumentDraft) -> rt::Result<AdapterMutationResult> {
        let name = document.name.clone();
        if name != command.name {
            let next = self.command_file(&name)?;
            if path_kind(&next).await?.is_some() || self.is_command_stashed(&name).await? {
                return Err(profile_errors::exists(&name).into());
            }
            fs::mkdir(&join(&[&next, ".."]), MkdirOptions::RECURSIVE).await?;
            fs::rename(&command.file, &next).await?;
        }
        write_command(&self.commands_root(), document, &(&self.write_options()).into()).await?;
        Ok(mutated(ProfileItemKind::Command, &name))
    }

    async fn update_hook(&self, state: &LoadedState, hook: &SettingsHook, draft: &HookDraft) -> rt::Result<AdapterMutationResult> {
        self.require_settings(state)?;
        let fragment = hook_fragment_from_draft(draft, &hook.handler, Some(&hook.event))?;
        let next_id = claude_hook_id(&fragment.event, fragment.matcher.as_deref(), &fragment.handler);
        let result = AdapterMutationResult { item_ids: vec![next_id.clone()], notes: Vec::new() };
        if next_id == hook.id {
            return Ok(result);
        }
        if state.entries.contains_key(&next_id) {
            return Err(profile_errors::exists(&draft.command).into());
        }
        self.patch_settings(|doc| {
            let stays = fragment.event == hook.event && fragment.matcher == hook.matcher;
            let found = if stays { replace_settings_hook(doc, &hook.id, fragment.handler.clone()) } else { remove_settings_hook(doc, &hook.id) };
            if !found {
                return Err(profile_errors::conflict().into());
            }
            if !stays {
                insert_settings_hook(doc, &fragment);
            }
            Ok(())
        })
        .await?;
        Ok(result)
    }
}

// On / off
impl ClaudeProfileAdapter {
    /// Keeps (as a stash fragment) the settings value an "off" is about to replace, for the next "on"; `None` just forgets any older one,
    /// so a value set by hand in between is never overridden by a stale memory.
    async fn remember_value(&self, kind: ProfileItemKind, id: &str, name: &str, value: Option<Value>) -> rt::Result<()> {
        self.stash.remove(AGENT, kind, id).await?;
        if let Some(value) = value {
            self.stash.stash_fragment(AGENT, kind, id, name, json!({ "value": value }), None).await?;
        }
        Ok(())
    }

    async fn recall_value(&self, kind: ProfileItemKind, id: &str) -> rt::Result<Option<Value>> {
        let entry = self.stash.get(AGENT, kind, id).await?;
        Ok(json::record(entry.as_ref().and_then(|entry| entry.original.data())).and_then(|data| data.get("value")).cloned())
    }

    async fn stash_hook(&self, hook: &SettingsHook) -> rt::Result<()> {
        let kind = ProfileItemKind::Hook;
        let fragment = HookFragment { event: hook.event.clone(), matcher: hook.matcher.clone(), handler: hook.handler.clone() };
        let name = hook.handler.get("command").and_then(Value::as_str).unwrap_or(&hook.event);
        // A stashed copy whose fragment hashes to this id is this very hook, re-added meanwhile: dropping it loses nothing, and keeping it
        // would refuse this "off" over a copy the list does not show.
        let stashed = self.stash.get(AGENT, kind, &hook.id).await?;
        let twin = parse_hook_fragment(stashed.as_ref().and_then(|stashed| stashed.original.data()));
        if twin.is_some_and(|twin| claude_hook_id(&twin.event, twin.matcher.as_deref(), &twin.handler) == hook.id) {
            self.stash.remove(AGENT, kind, &hook.id).await?;
        }
        self.stash.stash_fragment(AGENT, kind, &hook.id, name, json::to_value(&fragment), None).await?;
        let removed = self.edit_settings(|doc| remove_settings_hook(doc, &hook.id)).await;
        if let Err(error) = removed.and_then(|removed| if removed { Ok(()) } else { Err(profile_errors::conflict().into()) }) {
            self.stash.remove(AGENT, kind, &hook.id).await?;
            return Err(error);
        }
        Ok(())
    }

    async fn restore_hook(&self, id: &str, fragment: &HookFragment) -> rt::Result<()> {
        // get → write → remove: a failed write leaves the stash entry in place.
        self.patch_settings(|doc| {
            if list_settings_hooks(Some(doc)).iter().any(|hook| hook.id == id) {
                return Err(profile_errors::stash_conflict(&format!("{} (hooks.{})", self.settings_path(), fragment.event)).into());
            }
            insert_settings_hook(doc, fragment);
            Ok(())
        })
        .await?;
        self.stash.remove(AGENT, ProfileItemKind::Hook, id).await?;
        Ok(())
    }

    async fn set_skill_enabled(&self, state: &LoadedState, id: &str, name: &str, enabled: bool) -> rt::Result<()> {
        self.require_settings(state)?;
        if !enabled {
            // `name-only` / `user-invocable-only` are on-ish values "off" replaces: keep one for the next on.
            let current = skill_override(state.settings.as_ref(), name).filter(|current| *current != "on");
            self.remember_value(ProfileItemKind::Skill, id, name, current.map(Value::from)).await?;
            return self.edit_settings(|doc| set_skill_override(doc, name, false, None)).await;
        }
        let restore = self.recall_value(ProfileItemKind::Skill, id).await?;
        self.edit_settings(|doc| set_skill_override(doc, name, true, restore.as_ref().and_then(Value::as_str))).await?;
        self.stash.remove(AGENT, ProfileItemKind::Skill, id).await?;
        Ok(())
    }

    async fn set_plugin_enabled(&self, state: &LoadedState, id: &str, plugin_id: &str, enabled: bool) -> rt::Result<()> {
        self.require_settings(state)?;
        if !enabled {
            // A version-constraint list is Claude's "on, pinned": "off" replaces it, so keep it for the next on.
            let current = state.setting("enabledPlugins", plugin_id).filter(|current| current.is_array()).cloned();
            self.remember_value(ProfileItemKind::Plugin, id, plugin_id, current).await?;
            return self.edit_settings(|doc| set_plugin_enabled(doc, plugin_id, false)).await;
        }
        let restore = self.recall_value(ProfileItemKind::Plugin, id).await?.filter(Value::is_array);
        self.edit_settings(|doc| set_plugin_enabled(doc, plugin_id, restore.unwrap_or(Value::Bool(true)))).await?;
        self.stash.remove(AGENT, ProfileItemKind::Plugin, id).await?;
        Ok(())
    }
}

/// A copied skill's frontmatter `name` must match its directory (a keep-both copy was renamed).
async fn align_skill_name(dir: &str, name: &str, options: &ProfileWriteOptions) -> rt::Result<()> {
    let yaml = FrontmatterYamlOptions::default();
    let file = join(&[dir, "SKILL.md"]);
    let text = read_text_if_exists(&file).await?.ok_or_else(|| profile_errors::invalid_item("The skill has no SKILL.md."))?;
    let MarkdownDocument { mut frontmatter, body, .. } = parse_markdown_document(&text, yaml)
        .map_err(|error| profile_errors::invalid_item(format!("SKILL.md does not parse: {}", error.message())))?;
    match frontmatter.get_mut("name") {
        Some(current) if current.as_str() == Some(name) => return Ok(()),
        Some(current) => *current = name.into(),
        None => {
            frontmatter.shift_insert(0, "name".to_owned(), name.into());
        }
    }
    let text = serialize_markdown_document(&frontmatter, &body, yaml)?;
    write_profile_file_verified(&file, text, &options.verified(move |text| parse_markdown_document(text, yaml).map(drop))).await?;
    Ok(())
}

#[async_trait(?Send)]
impl ProfileAdapter for ClaudeProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AgentProfileAgentId::Claude
    }

    async fn snapshot(&self) -> rt::Result<AdapterSnapshot> {
        let mut state = self.load().await?;
        let path = self.instructions_path();
        let missing = ProfileInstructionsInfo { path: path.clone(), ..Default::default() };
        let read = self.read_instructions().await.map(|read| read.info);
        let instructions = state.tolerant(&path, missing, read);
        Ok(AdapterSnapshot {
            instructions,
            items: state.entries.into_values().map(|entry| entry.item).collect(),
            file_errors: state.file_errors,
        })
    }

    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail> {
        let state = self.load().await?;
        let entry = find(&state, id)?;
        let item = entry.item.clone();
        let hook_view = |event: &str, matcher: &Option<String>, handler: &Map<String, Value>| HookView {
            event: event.to_owned(),
            matcher: matcher.clone(),
            command: handler.get("command").and_then(Value::as_str).unwrap_or_default().to_owned(),
            timeout_sec: handler.get("timeout").and_then(json::num),
        };
        Ok(match &entry.data {
            EntryData::Mcp { def, .. } => ProfileItemDetail::Mcp { mcp: mcp_view(&item.name, def), item },
            EntryData::Skill { skill, .. } => {
                let document = read_document_view(&skill.skill_file).await?;
                ProfileItemDetail::Skill { item, document, files: Some(read_skill_files(&skill.dir).await?) }
            }
            EntryData::StashedCommand { payload_path: file, .. } | EntryData::Command { command: ScannedCommand { file, .. }, .. } => {
                ProfileItemDetail::Command { item, document: read_document_view(file).await?, files: None }
            }
            EntryData::Hook(SettingsHook { event, matcher, handler, .. }) | EntryData::StashedHook(HookFragment { event, matcher, handler }) => {
                ProfileItemDetail::Hook { item, hook: hook_view(event, matcher, handler) }
            }
            EntryData::Plugin { plugin, manifest, provides } => ProfileItemDetail::Plugin {
                item,
                plugin: PluginView {
                    id: plugin.id.clone(),
                    name: plugin.name.clone(),
                    marketplace: Some(plugin.marketplace.clone()).filter(|marketplace| !marketplace.is_empty()),
                    version: manifest_text(manifest.as_ref(), "version").or_else(|| plugin.version.clone()),
                    description: manifest_text(manifest.as_ref(), "description"),
                    provides: Some(provides.clone()),
                },
            },
            EntryData::Marketplace { name, known, declared } => ProfileItemDetail::Marketplace {
                item,
                marketplace: MarketplaceView {
                    name: name.clone(),
                    source: to_marketplace_source(&raw_source(known.as_ref(), declared.as_ref())),
                    plugin_count: Some(state.plugins_of(name).count() as i64),
                },
            },
        })
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        match draft {
            ProfileItemDraft::Mcp { mcp } => self.create_mcp(&mcp.name, |existing| definition_from_draft(&mcp, existing), on_conflict).await,
            ProfileItemDraft::Skill { document } => self.create_skill(document, on_conflict).await,
            ProfileItemDraft::Command { document } => self.create_command(document, on_conflict).await,
            ProfileItemDraft::Hook { hook } => self.create_hook(&hook, on_conflict).await,
            ProfileItemDraft::Plugin { plugin } => self.install_plugin(&plugin, on_conflict).await,
            ProfileItemDraft::Marketplace { marketplace } => self.add_marketplace(&marketplace).await,
        }
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult> {
        let state = self.target(id, revision, Need::Edit).await?;
        let entry = find(&state, id)?;
        if draft.kind() != entry.item.kind {
            return Err(profile_errors::invalid(format!("The draft must be a {} draft.", entry.item.kind)).into());
        }
        match (&entry.data, draft) {
            (EntryData::Mcp { plugin: false, name, .. }, ProfileItemDraft::Mcp { mcp }) => self.update_mcp(&state, name, revision, &mcp).await,
            (EntryData::Skill { plugin: false, skill }, ProfileItemDraft::Skill { document }) => self.update_skill(&state, skill, document).await,
            (EntryData::Command { plugin: false, command }, ProfileItemDraft::Command { document }) => self.update_command(command, document).await,
            (EntryData::Hook(hook), ProfileItemDraft::Hook { hook: draft }) => self.update_hook(&state, hook, &draft).await,
            _ => Err(profile_errors::not_editable(&entry.item.name).into()),
        }
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        let state = self.target(id, revision, Need::Toggle).await?;
        let entry = find(&state, id)?;
        let mut done = AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() };
        if entry.item.enabled == enabled {
            return Ok(done);
        }
        match &entry.data {
            EntryData::Mcp { name, .. } => {
                self.require_settings(&state)?;
                self.edit_settings(|doc| if enabled { allow_mcp(doc, name) } else { deny_mcp(doc, name) }).await?;
                if !enabled {
                    done.notes.push(format!("deniedMcpServers now lists \"{name}\"; that also blocks a project MCP server with this name."));
                }
            }
            EntryData::Skill { skill, .. } => self.set_skill_enabled(&state, id, &skill.name, enabled).await?,
            EntryData::Plugin { plugin, .. } => {
                self.set_plugin_enabled(&state, id, &plugin.id, enabled).await?;
                done.notes.push(NEW_SESSIONS_NOTE.to_owned());
            }
            EntryData::Hook(hook) => {
                self.require_settings(&state)?;
                self.stash_hook(hook).await?;
            }
            EntryData::StashedHook(fragment) => {
                self.require_settings(&state)?;
                self.restore_hook(id, fragment).await?;
            }
            EntryData::Command { plugin: false, command } => {
                let description = entry.item.description.iter().map(|description| ("description".to_owned(), description.as_str().into()));
                let meta = Some(description.collect());
                self.stash.stash_path(AGENT, ProfileItemKind::Command, id, &command.name, &command.file, meta).await?;
            }
            EntryData::Command { plugin: true, .. } => {}
            EntryData::StashedCommand { .. } => {
                self.stash.restore_path(AGENT, ProfileItemKind::Command, id).await?;
            }
            EntryData::Marketplace { .. } => return Err(profile_errors::not_toggleable(&entry.item.name).into()),
        }
        Ok(done)
    }

    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        let state = self.target(id, revision, Need::Delete).await?;
        let entry = find(&state, id)?;
        let mut done = AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() };
        match &entry.data {
            EntryData::Mcp { name, .. } => {
                self.require_claude_json(&state)?;
                let enabled = entry.item.enabled;
                self.update_mcp_servers(|servers| {
                    self.unchanged_server(servers, name, enabled, revision)?;
                    servers.shift_remove(name);
                    Ok(())
                })
                .await?;
                if !enabled && state.settings_error.is_none() {
                    self.edit_settings(|doc| allow_mcp(doc, name)).await?;
                    done.notes.push("Its deniedMcpServers entry was removed too.".to_owned());
                }
            }
            EntryData::Skill { skill, .. } => {
                remove_profile_path(&skill.dir, &self.write_options()).await?;
                self.stash.remove(AGENT, ProfileItemKind::Skill, id).await?;
                if skill_override(state.settings.as_ref(), &skill.name).is_some() && state.settings_error.is_none() {
                    self.edit_settings(|doc| set_skill_override(doc, &skill.name, true, None)).await?;
                }
            }
            EntryData::StashedCommand { .. } => {
                self.stash.remove(AGENT, ProfileItemKind::Command, id).await?;
            }
            EntryData::Command { plugin: false, command } => {
                remove_profile_path(&command.file, &self.write_options()).await?;
            }
            EntryData::Command { plugin: true, .. } => {}
            EntryData::StashedHook(_) => {
                self.stash.remove(AGENT, ProfileItemKind::Hook, id).await?;
            }
            EntryData::Hook(_) => {
                self.require_settings(&state)?;
                if !self.edit_settings(|doc| remove_settings_hook(doc, id)).await? {
                    return Err(profile_errors::conflict().into());
                }
            }
            EntryData::Plugin { plugin, .. } => {
                assert_cli_name(&plugin.name, "plugin")?;
                assert_cli_name(&plugin.marketplace, "marketplace")?;
                self.cli(&["plugin", "uninstall", &plugin.id, "--scope", "user"], "claude plugin uninstall", CLI_TIMEOUT_MS).await?;
                self.stash.remove(AGENT, ProfileItemKind::Plugin, id).await?;
                done.notes.push(NEW_SESSIONS_NOTE.to_owned());
            }
            EntryData::Marketplace { name, .. } => {
                assert_cli_name(name, "marketplace")?;
                let plugins: Vec<&str> = state.plugins_of(name).map(|plugin| plugin.name.as_str()).collect();
                // No --scope: the declaration is removed from every scope Claude reads from the home.
                self.cli(&["plugin", "marketplace", "remove", name], "claude plugin marketplace remove", CLI_TIMEOUT_MS).await?;
                if !plugins.is_empty() {
                    done.notes.push(format!("Removing a marketplace also uninstalls its plugins: {}.", plugins.join(", ")));
                }
            }
        }
        Ok(done)
    }

    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse> {
        let path = self.instructions_path();
        let Some(text) = read_text_if_exists(&path).await? else {
            return Ok(ProfileInstructionsResponse { text: String::new(), info: ProfileInstructionsInfo { path, ..Default::default() } });
        };
        // A failed stat: gone since the read; the text is still what was read.
        let mtime = fs::stat(&path).await.ok().and_then(|stat| Date::from_ms(stat.mtime.date()).to_iso_string().ok());
        let info = ProfileInstructionsInfo {
            path,
            exists: true,
            bytes: text.len() as i64,
            lines: count_lines(&text),
            mtime,
            revision: content_hash(&text),
            // TS sets `mtime` last.
            origin: rt::Origin::new().then("mtime"),
            ..Default::default()
        };
        Ok(ProfileInstructionsResponse { text, info })
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        let path = self.instructions_path();
        let current = read_text_if_exists(&path).await?.map(|current| content_hash(&current)).unwrap_or_default();
        if current != revision {
            return Err(profile_errors::conflict().into());
        }
        write_profile_file(&path, text, &self.write_options().with_default_mode(0o644)).await?;
        Ok(AdapterMutationResult::default())
    }

    fn list_marketplace_plugins<'a>(&'a self, marketplace: &'a str) -> Option<AdapterFuture<'a, Vec<MarketplacePluginEntry>>> {
        Some(Box::pin(async move {
            let state = self.load().await?;
            let Some(location) = known_marketplace(&state, marketplace)?.install_location.as_deref() else { return Ok(Vec::new()) };
            let catalog = read_marketplace_catalog(location).await.map_err(|error| unreadable_catalog(location, &error))?;
            let is_installed = |name: &str| {
                let id = format!("{name}@{marketplace}");
                state.plugins.iter().any(|plugin| plugin.id == id)
            };
            Ok(catalog
                .into_iter()
                .map(|entry| MarketplacePluginEntry {
                    installed: is_installed(&entry.name),
                    name: entry.name,
                    description: entry.description,
                    version: entry.version,
                })
                .collect())
        }))
    }

    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        Some(Box::pin(async move {
            let state = self.load().await?;
            let Some(location) = known_marketplace(&state, marketplace)?.install_location.as_deref() else {
                let source = PluginSource::Remote { description: "a marketplace with no local checkout".to_owned(), fetch: None };
                return Ok(PluginSourceLocation { marketplace_dir: None, version: None, source });
            };
            let found = claude_plugin_source(location, plugin, None).await.map_err(|error| unreadable_catalog(location, &error))?;
            Ok(PluginSourceLocation { marketplace_dir: Some(location.to_owned()), version: found.version, source: found.source })
        }))
    }

    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        Some(Box::pin(async move {
            let mut taken = keep_both_taken_sets(also_taken);
            let mut servers = None;
            let mut out = Vec::new();
            for KeepBothRequest { kind, name } in requests {
                let written = match kind {
                    ProfileCopyableKind::Mcp => {
                        assert_mcp_server_name(name)?;
                        if servers.is_none() {
                            let state = self.load().await?;
                            servers = Some(state.claude_json.as_ref().map_or_else(|| Ok(Map::new()), mcp_servers_of)?);
                        }
                        keep_both_mcp_name(servers.get_or_insert_default(), name, &taken.mcp)
                    }
                    // `keep-both` claims a name without touching anything (only `replace` removes).
                    ProfileCopyableKind::Skill => self.claim_skill_name(name, ProfileConflictPolicy::KeepBoth, &taken.skill).await?,
                    ProfileCopyableKind::Command => self.claim_command_name(name, ProfileConflictPolicy::KeepBoth, &taken.command).await?,
                };
                taken.get_mut(*kind).insert(written.clone());
                out.push(written);
            }
            Ok(out)
        }))
    }

    async fn export_item(&self, id: &str) -> rt::Result<PortableItem> {
        let state = self.load().await?;
        let entry = find(&state, id)?;
        match &entry.data {
            EntryData::Mcp { name, def, .. } => Ok(PortableItem::Mcp { server: portable_from_definition(name, def) }),
            EntryData::Skill { skill, .. } => {
                if let Some(error) = &skill.error {
                    return Err(profile_errors::unreadable(&skill.skill_file, error).into());
                }
                let root = agent_profile_imports_dir(&self.ctx.appdir);
                fs::mkdir(&root, MkdirOptions::RECURSIVE.mode(0o700)).await?;
                let tmp = fs::mkdtemp(&join(&[&root, "export-claude-"])).await?;
                let dir = join(&[&tmp, &skill.name]);
                copy_tree(&skill.dir, &dir, CopyTreeOptions { refuse_symlinks: false }).await?;
                Ok(PortableItem::Skill { name: skill.name.clone(), dir })
            }
            EntryData::StashedCommand { name, payload_path: file } | EntryData::Command { command: ScannedCommand { name, file, .. }, .. } => {
                let MarkdownDocument { frontmatter, body, .. } = read_document(file).await?;
                Ok(PortableItem::Command { name: name.clone(), frontmatter, body })
            }
            _ => Err(profile_errors::invalid(format!("A {} cannot be copied to another agent.", entry.item.kind)).into()),
        }
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        match item {
            PortableItem::Mcp { server } => self.create_mcp(&server.name, |_| definition_from_portable(&server), on_conflict).await,
            PortableItem::Skill { name, dir: source } => {
                let target = self.claim_skill_name(&name, on_conflict, &IndexSet::new()).await?;
                let dir = join(&[&self.skills_root(), &target]);
                copy_tree(&source, &dir, CopyTreeOptions { refuse_symlinks: true }).await?;
                align_skill_name(&dir, &target, &self.write_options()).await?;
                Ok(mutated(ProfileItemKind::Skill, &target))
            }
            PortableItem::Command { name, frontmatter, body } => self.create_command(MarkdownItemDraft { name, frontmatter, body }, on_conflict).await,
        }
    }

    fn watch_paths(&self) -> Vec<String> {
        vec![
            self.ctx.homes.claude_json.clone(),
            self.settings_path(),
            self.instructions_path(),
            self.skills_root(),
            self.commands_root(),
            self.installed_plugins_path(),
            self.known_marketplaces_path(),
            join(&[&self.stash.dir, AGENT]),
        ]
    }
}

// Helpers

fn known_marketplace<'a>(state: &'a LoadedState, name: &str) -> rt::Result<&'a KnownMarketplace> {
    let known = state.marketplaces.iter().find(|marketplace| marketplace.name == name);
    known.ok_or_else(|| profile_errors::not_found(&item_id(ProfileItemKind::Marketplace, name)).into())
}

fn unreadable_catalog(install_location: &str, error: &rt::Error) -> rt::Error {
    profile_errors::unreadable(&join(&[install_location, ".claude-plugin", "marketplace.json"]), error.message()).into()
}

/// `name`, or the first free `name-<n>` among `servers` (`create_mcp`'s keep-both).
fn keep_both_mcp_name(servers: &Map<String, Value>, name: &str, also_taken: &IndexSet<String>) -> String {
    let taken = |candidate: &str| servers.contains_key(candidate) || also_taken.contains(candidate);
    if taken(name) { unique_name(name, taken) } else { name.to_owned() }
}

fn count_lines(text: &str) -> i64 {
    let newlines = text.matches('\n').count() as i64;
    if text.is_empty() || text.ends_with('\n') { newlines } else { newlines + 1 }
}

/// Plugin and marketplace names as argv tokens: never an option, never a path.
fn assert_cli_name(value: &str, what: &str) -> rt::Result<()> {
    if rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").test(value) {
        return Ok(());
    }
    Err(profile_errors::invalid_name(format!("\"{value}\" is not a valid {what} name.")).into())
}

fn validate_marketplace_source(source: &MarketplaceSource) -> rt::Result<()> {
    if let MarketplaceSource::Github { ref_: Some(ref_), .. } | MarketplaceSource::Git { ref_: Some(ref_), .. } = source
        && !rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._/-]*$").test(ref_)
    {
        return Err(profile_errors::invalid(format!("\"{ref_}\" is not a valid git ref.")).into());
    }
    let refusal = match source {
        MarketplaceSource::Github { repo, .. } if !rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]*\/[A-Za-z0-9._-]+$").test(repo) => {
            "A GitHub marketplace is named owner/repo."
        }
        MarketplaceSource::Git { url, .. }
            if rt::re!(r"\s").test(url)
                || url.contains('#')
                || !rt::re!(r"^(https?:\/\/|ssh:\/\/|git@[A-Za-z0-9.-]+:)").test(url) =>
        {
            "A git marketplace needs an https://, ssh:// or git@host: URL."
        }
        MarketplaceSource::Path { path } if !path.starts_with('/') || path.contains(['\0', '\n', '\r']) => {
            "A local marketplace needs an absolute path."
        }
        _ => return Ok(()),
    };
    Err(profile_errors::invalid(refusal).into())
}

/// A stash fragment as written by `stash_hook`; `None` when it is not one.
fn parse_hook_fragment(data: Option<&Value>) -> Option<HookFragment> {
    let data = json::record(data)?;
    let event = data.get("event")?.as_str()?.to_owned();
    let handler = data.get("handler")?.as_object()?.clone();
    let matcher = data.get("matcher");
    if matcher.is_some_and(|matcher| !matcher.is_null() && !matcher.is_string()) {
        return None;
    }
    Some(HookFragment { event, matcher: normalize_matcher(matcher), handler })
}

/// The fragment a hook draft writes. `base` is the handler being edited (its unknown fields, like `async` or `statusMessage`, survive);
/// `current_event` lets an existing hook keep an event outside the editor's list.
fn hook_fragment_from_draft(draft: &HookDraft, base: &Map<String, Value>, current_event: Option<&str>) -> rt::Result<HookFragment> {
    let events = PROFILE_HOOK_EVENTS.claude;
    let event = draft.event.as_str();
    if !events.contains(&event) && current_event != Some(event) {
        return Err(profile_errors::invalid_item(format!("Claude has no \"{event}\" hook event. Use one of: {}.", events.join(", "))).into());
    }
    if str16::trim(&draft.command).is_empty() {
        return Err(profile_errors::invalid_item("A hook needs a command.").into());
    }
    // `is_managed_group` marks a whole group Orquester's once one handler names agent-hook.sh: the user group it joined would turn locked,
    // and the daemon's next hook install replaces every managed group, dropping it.
    if draft.command.contains(MANAGED_HOOK_SCRIPT) {
        let message = format!("{MANAGED_HOOK_SCRIPT} is Orquester's own status hook; it is installed by the daemon, not here.");
        return Err(profile_errors::invalid_item(message).into());
    }
    if draft.timeout_sec.is_some_and(|timeout| !timeout.is_finite() || timeout <= 0.0) {
        return Err(profile_errors::invalid_item("The timeout must be a positive number of seconds.").into());
    }
    // Claude's own key order: type, command, timeout, then what else the handler had.
    let mut handler = Map::new();
    handler.insert("type".to_owned(), "command".into());
    handler.insert("command".to_owned(), draft.command.as_str().into());
    if let Some(timeout) = draft.timeout_sec {
        handler.insert("timeout".to_owned(), json::number(timeout));
    }
    for (key, value) in base.iter().filter(|(key, _)| !matches!(key.as_str(), "type" | "command" | "timeout")) {
        handler.insert(key.clone(), value.clone());
    }
    json::order_keys(&mut handler);
    let takes_matcher = !PROFILE_HOOK_EVENTS_WITHOUT_MATCHER.contains(&event);
    let matcher = draft.matcher.clone().filter(|matcher| takes_matcher && !matcher.is_empty());
    Ok(HookFragment { event: draft.event.clone(), matcher, handler })
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
