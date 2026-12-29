//! Port of apps/daemon/src/agent-profile/adapters/codex/index.ts
//!
//! Agent profile: the Codex adapter.
//!
//! Where each kind lives and how it is written:
//!
//! | kind | read from | written through |
//! |---|---|---|
//! | instructions | `<CODEX_HOME>/AGENTS.md` (+ warning when a non-empty `AGENTS.override.md` shadows it) | `write_profile_file` |
//! | mcp | `config/read` user layer `mcp_servers` | `config/batchWrite` (`expectedVersion`, `reloadUserConfig`); off = `enabled = false`, on = the key deleted |
//! | skill | `skills/list` merged with a scan of `<CODEX_HOME>/skills` and `~/.agents/skills` | `write_skill` / `remove_profile_path`; off/on = `skills/config/write` |
//! | plugin | `plugin/installed` + the user layer's `[plugins."<id>"]` | `plugin/install`, `plugin/uninstall`; off/on = `config/batchWrite plugins."<id>".enabled` |
//! | marketplace | the user layer's `[marketplaces.<name>]` | `marketplace/add`, `marketplace/remove` |
//! | hook | `<CODEX_HOME>/hooks.json` + `hooks.state` + `hooks/list` | `write_profile_file_verified` for `hooks.json`, then ONE `config/batchWrite` of `hooks.state` (re-keyed, `hooks.rs`) |
//! | command | legacy `<CODEX_HOME>/prompts/*.md` | read-only; delete = `remove_profile_path` |
//!
//! `config.toml` is never written by this module directly: every change goes
//! through the app-server's config API, which keeps comments, checks the user
//! layer's version (a mismatch is our 409), validates the whole config, and
//! writes through a symlinked `config.toml` to its target (verified on
//! 0.155.1). The app-server is `codex_config_client.rs`.
//!
//! Decisions worth knowing:
//! - Skills: bundled `.system` skills (`source: bundled`) and plugin skills
//!   (`source: plugin`) are toggled BY NAME through `skills/config/write`,
//!   which Codex supports natively and which affects Codex only; they are
//!   neither editable nor deletable here. `~/.agents/skills` skills are
//!   `inherited` ("Shared · ~/.agents") and toggled by path, for Codex only.
//! - Plugins: installs materialize into `<CODEX_HOME>/plugins/cache`, but every
//!   managed account home keeps its OWN `plugins/` cache while `config.toml`
//!   is shared, so a plugin installed here is enabled for every account yet
//!   materialized only in the system home. A plugin whose cache is missing in
//!   the system home carries a `plugin-cache-missing` warning.
//! - Plugin-provided MCP servers, skills and hooks are listed read-only with a
//!   plugin badge (plugin skills are toggleable, above).
//! - Hooks: one item per handler. Orquester's own groups (`agent-hook.sh`) are
//!   locked. A new or edited hook is written trusted (`trusted_hash`) and keeps
//!   (or gets) `enabled` for every path `hooks.json` is seen from: the system
//!   path and each managed account home whose `hooks.json` resolves to the same
//!   file. New groups go before Orquester's managed group, which stays last as
//!   `agent_hooks.rs` lays it out.
//! - Commands: Codex no longer loads custom prompts, so they are listed off,
//!   with a warning, and can only be deleted (or copied to another agent).
pub mod codex_config_client;
pub mod hooks;
pub mod mcp;

use async_trait::async_trait;
use codex_config_client::{
    CODEX_PLUGIN_INSTALL_TIMEOUT_MS, CodexConfigBatchWriteParams, CodexConfigCallOptions, CodexConfigClient, CodexConfigClientExt,
    CodexConfigClientFactory, CodexConfigClientOptions, CodexConfigEdit, CodexConfigMethodOf, CodexConfigReadParams, CodexHookMetadata,
    CodexHookTrustStatus, CodexHooksListParams, CodexMarketplaceAddParams, CodexMarketplaceRemoveParams, CodexPluginDetail,
    CodexPluginInstallParams, CodexPluginInstalledParams, CodexPluginListParams, CodexPluginListResult, CodexPluginReadParams, CodexPluginSummary,
    CodexPluginUninstallParams, CodexSkillMetadata, CodexSkillScope, CodexSkillsConfigWriteParams, CodexSkillsListParams, CodexSkillsListResult,
    codex_config_methods as methods, create_codex_app_server_client, key_path, to_profile_error,
};
use hooks::{
    CodexHookEntry, CodexHookGroup, CodexHookHandler, CodexHooksDocument, HookPosition, HookStateEntry, RekeyInput, RekeyResult, RekeySet,
    codex_hook_hash, empty_hooks_document, event_snake, hook_entry_ids, hook_identity, hook_position_id, list_hook_entries, parse_hooks_document,
    rekey_hook_state, serialize_hooks_document, state_key,
};
use indexmap::{IndexMap, IndexSet};
use mcp::{
    CodexMcpEntry, draft_from_portable, mcp_enabled, mcp_entry_from_draft, mcp_secret_values, mcp_transport, mcp_view, portable_from_entry,
};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::CodexRpcError;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginFetchSource, PluginSource, PluginSourceLocation,
    PortableItem, ProfileAdapter, ProfileAdapterContext, ProfileLogger,
};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{
    CopyTreeOptions, FrontmatterYamlOptions, MarkdownDocument, MarkdownItemDraft, MarkdownWriteOptions, ProfileBackups, ProfileWriteOptions,
    RedactCliOutputOptions, SKILL_FILE, ScanCommandsOptions, SecretDigester, assert_mcp_server_name, assert_skill_name, content_hash, copy_tree,
    frontmatter_to_json, item_id, keep_both_taken_sets, parse_markdown_document, path_kind, read_skill_files, read_text_if_exists,
    redact_cli_output, remove_profile_path, resolve_write_target, scan_commands, scan_skills, unique_name, unique_name_async, write_profile_file,
    write_profile_file_verified, write_skill,
};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_AGENT_LABELS, AgentProfileAgentId, HookDraft, HookView, MarkdownDocumentDraft, MarkdownDocumentView, MarketplaceDraft,
    MarketplacePluginEntry, MarketplaceSource, MarketplaceView, McpServerDraft, McpServerView, McpTransport, PROFILE_HOOK_EVENTS,
    PROFILE_HOOK_EVENTS_WITHOUT_MATCHER, PluginInstallDraft, PluginProvidesKind, PluginView, ProfileConflictPolicy, ProfileCopyableKind,
    ProfileFileError, ProfileInstructionsInfo, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind,
    ProfileItemSource, ProfileItemSourceType, ProfileItemWarning, ProfileItemWarningAction,
};
use orq_config_3::config_pkg::{agent_profile_imports_dir, agent_profile_stash_dir};
use rt::crypto::random_uuid;
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::path::{self, join};
use rt::{Error, Promise, Result, fs, num, str16};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const AGENT: AgentProfileAgentId = AgentProfileAgentId::Codex;
const LABEL: &str = "Codex";

/// What the adapter is built with, next to its context.
#[derive(Clone)]
pub struct CodexProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    /// Default [`codex_config_client::create_codex_app_server_client`].
    pub config_client: Option<CodexConfigClientFactory>,
    /// The CLI's binary as the registry resolves it NOW, asked where TS reads `this.ctx.bin`. In TS the context's `bin` is a getter, so
    /// a CLI installed or moved after boot is picked up; the Rust context holds a value, so the daemon's factory passes the getter here.
    /// Default: the context's `bin`.
    pub bin: Option<Rc<dyn Fn() -> Option<String>>>,
}
impl CodexProfileAdapterDeps {
    /// `{ backups }`.
    pub fn new(backups: Rc<ProfileBackups>) -> Self {
        Self { backups, config_client: None, bin: None }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SkillOrigin {
    User,
    Shared,
    Bundled,
    Plugin,
}

struct SkillRef {
    origin: SkillOrigin,
    /// The name Codex knows it by (plugin skills: `plugin:skill`).
    codex_name: String,
    /// The directory, for user and shared skills found on disk.
    dir: Option<String>,
    skill_file: String,
    /// The path `skills/config/write` matches (the realpath of `SKILL.md`).
    config_path: String,
}

/// What an item id resolves to inside the adapter.
enum ItemRef {
    Mcp { name: String, entry: CodexMcpEntry, plugin: Option<String> },
    Skill(SkillRef),
    Plugin { plugin_id: String, name: String, marketplace: String, detail: Option<Box<CodexPluginDetail>> },
    Marketplace { name: String, entry: Option<Map<String, Value>> },
    Hook(CodexHookEntry),
    /// One a plugin ships.
    PluginHook(Box<CodexHookMetadata>),
    Command { name: String, file: String },
}
impl ItemRef {
    fn kind(&self) -> ProfileItemKind {
        match self {
            Self::Mcp { .. } => ProfileItemKind::Mcp,
            Self::Skill(_) => ProfileItemKind::Skill,
            Self::Plugin { .. } => ProfileItemKind::Plugin,
            Self::Marketplace { .. } => ProfileItemKind::Marketplace,
            Self::Hook(_) | Self::PluginHook(_) => ProfileItemKind::Hook,
            Self::Command { .. } => ProfileItemKind::Command,
        }
    }
}

#[derive(Clone)]
struct UserConfig {
    /// The user layer's version (`expected_version` of the next write); `None` when Codex reported no user layer.
    version: Option<String>,
    config: Map<String, Value>,
}
impl UserConfig {
    /// `[<name>]`, empty when it is no table.
    fn table(&self, name: &str) -> Map<String, Value> {
        record(self.config.get(name))
    }
}

/// The items by id; the first one with an id keeps it.
#[derive(Default)]
struct Items(IndexMap<String, (ProfileItem, ItemRef)>);
impl Items {
    fn add(&mut self, item: ProfileItem, target: ItemRef) {
        self.0.entry(item.id.clone()).or_insert((item, target));
    }
}

struct Loaded {
    user_config: Option<UserConfig>,
    config_error: Option<String>,
    hooks_doc: Option<CodexHooksDocument>,
    /// `hooks.json` as read (`None`: missing); a write refuses when the file moved since.
    hooks_text: Option<String>,
    hooks_error: Option<String>,
    hook_entries: Vec<CodexHookEntry>,
    /// `hooks/list` by key; its keys use `meta_hooks_path`.
    hooks_meta: IndexMap<String, CodexHookMetadata>,
    /// The system `hooks.json` as the app-server keys it (canonical).
    meta_hooks_path: String,
    refs: Items,
    file_errors: Vec<ProfileFileError>,
    instructions: ProfileInstructionsInfo,
}

/// Options of one [`CodexProfileAdapter::rpc`].
#[derive(Default)]
struct RpcOptions {
    timeout_ms: Option<i64>,
    literals: Vec<String>,
}

/// A valid hook draft, taken apart.
struct ValidHook {
    event: String,
    matcher: Option<String>,
    handler: CodexHookHandler,
}

/// The handler that gets fresh state after an edit of `hooks.json` (a new or edited hook), and that state.
type FreshHook = Option<(Rc<CodexHookHandler>, HookStateEntry)>;

fn user_source() -> ProfileItemSource {
    source(ProfileItemSourceType::User, "User")
}

fn source(kind: ProfileItemSourceType, label: impl Into<String>) -> ProfileItemSource {
    ProfileItemSource { r#type: kind, label: label.into(), ..Default::default() }
}

fn plugin_source(plugin_id: &str) -> ProfileItemSource {
    let label = format!("Plugin · {}", split_plugin_id(plugin_id).0);
    ProfileItemSource { plugin_id: Some(plugin_id.to_owned()), ..source(ProfileItemSourceType::Plugin, label) }
}

fn warning(code: &str, message: impl Into<String>, action: Option<ProfileItemWarningAction>) -> ProfileItemWarning {
    ProfileItemWarning { code: code.to_owned(), message: message.into(), action }
}

fn meta<const N: usize>(entries: [(&str, Option<String>); N]) -> Option<IndexMap<String, String>> {
    Some(entries.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect())
}

fn mutated(kind: ProfileItemKind, name: &str, notes: Vec<String>) -> AdapterMutationResult {
    AdapterMutationResult { item_ids: vec![item_id(kind, name)], notes }
}

/// The note of an item that landed on another name.
fn added_as(name: &str, asked: &str) -> Vec<String> {
    if name == asked { Vec::new() } else { vec![format!("Added as \"{name}\".")] }
}

fn record(value: Option<&Value>) -> Map<String, Value> {
    json::record(value).cloned().unwrap_or_default()
}

/// `String(value)` of one that may be `undefined`.
fn string_of(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".to_owned(), json::string)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

async fn real_or_self(path: &str) -> String {
    fs::realpath(path).await.unwrap_or_else(|_| path.to_owned())
}

/// The text when it can be read.
async fn readable_text(path: &str) -> Option<String> {
    read_text_if_exists(path).await.ok().flatten()
}

async fn is_there(path: &str) -> bool {
    path_kind(path).await.ok().flatten().is_some()
}

fn line_count(text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    text.split('\n').count() as i64 - i64::from(text.ends_with('\n'))
}

/// `superpowers@openai-curated` → `("superpowers", "openai-curated")`.
fn split_plugin_id(id: &str) -> (&str, &str) {
    match id.rfind('@') {
        Some(at) if at > 0 => (&id[..at], &id[at + 1..]),
        _ => (id, ""),
    }
}

fn redact_home(home: &str, literals: Vec<String>) -> RedactCliOutputOptions {
    RedactCliOutputOptions { home_dirs: Some(vec![home.to_owned()]), literals }
}

fn warn_to(logger: &Rc<dyn ProfileLogger>, home: &str, what: &str, error: &Error) {
    logger.warn(&format!("agent-profile codex: {what}: {}", redact_cli_output(error.message(), &redact_home(home, Vec::new()))));
}

/// The Codex [`ProfileAdapter`].
pub struct CodexProfileAdapter {
    ctx: ProfileAdapterContext,
    deps: CodexProfileAdapterDeps,
    /// Keyed digests of MCP secret values for revisions (never the values themselves).
    secrets: SecretDigester,
    client: RefCell<Option<Rc<dyn CodexConfigClient>>>,
    /// The `codex` binary `client` was made for.
    client_bin: RefCell<Option<String>>,
}

impl CodexProfileAdapter {
    /// `new CodexProfileAdapter(ctx, deps)`: starts no app-server yet.
    pub fn new(ctx: ProfileAdapterContext, deps: CodexProfileAdapterDeps) -> Rc<Self> {
        Rc::new(Self { ctx, deps, secrets: SecretDigester::new(), client: RefCell::default(), client_bin: RefCell::default() })
    }
}

// Paths
impl CodexProfileAdapter {
    fn codex_home(&self) -> &str {
        &self.ctx.homes.codex_home
    }
    fn config_path(&self) -> String {
        join(&[self.codex_home(), "config.toml"])
    }
    /// As Codex opens it (`$CODEX_HOME/hooks.json`): the prefix of every system state key.
    fn hooks_path(&self) -> String {
        join(&[self.codex_home(), "hooks.json"])
    }
    fn instructions_path(&self) -> String {
        join(&[self.codex_home(), "AGENTS.md"])
    }
    fn override_path(&self) -> String {
        join(&[self.codex_home(), "AGENTS.override.md"])
    }
    fn skills_root(&self) -> String {
        join(&[self.codex_home(), "skills"])
    }
    fn prompts_root(&self) -> String {
        join(&[self.codex_home(), "prompts"])
    }
    fn plugins_root(&self) -> String {
        join(&[self.codex_home(), "plugins"])
    }
    fn write_options(&self) -> ProfileWriteOptions {
        ProfileWriteOptions::new(self.deps.backups.clone(), AGENT.as_str())
    }
}

// The app-server
impl CodexProfileAdapter {
    /// `this.ctx.bin`.
    fn bin(&self) -> Option<String> {
        match &self.deps.bin {
            Some(bin) => bin(),
            None => self.ctx.bin.clone(),
        }
    }

    fn client_for(&self) -> Result<Rc<dyn CodexConfigClient>> {
        let bin = self.bin().ok_or_else(|| profile_errors::not_installed(LABEL))?;
        if self.client_bin.borrow().as_ref() != Some(&bin) {
            // Codex was reinstalled or moved (Settings → Agents): the old binary may be gone.
            let stale = self.client.take();
            if let Some(stale) = stale {
                let closing = stale.close();
                let (logger, home) = (self.ctx.logger.clone(), self.ctx.homes.home.clone());
                rt::spawn(async move {
                    if let Err(error) = closing.await {
                        warn_to(&logger, &home, "closing the previous app-server failed", &error);
                    }
                })
                .detach();
            }
        }
        self.client_bin.replace(Some(bin.clone()));
        if let Some(client) = &*self.client.borrow() {
            return Ok(client.clone());
        }
        let options = CodexConfigClientOptions { bin, codex_home: self.codex_home().to_owned(), home: self.ctx.homes.home.clone() };
        let client = match &self.deps.config_client {
            Some(create) => create(options),
            None => create_codex_app_server_client(options),
        };
        self.client.replace(Some(client.clone()));
        Ok(client)
    }

    /// One call, sent now; an answered error is mapped ([`to_profile_error`]), `literals` are redacted from it. The answer as it came: a
    /// write whose result nobody reads is done whatever shape that has.
    fn send<M: CodexConfigMethodOf>(&self, params: M::Params, options: RpcOptions) -> Promise<Result<Value>> {
        let call = CodexConfigCallOptions { timeout_ms: options.timeout_ms };
        let started = self.client_for().map(|client| client.call_raw(M::METHOD, json::to_value(&params), call));
        let redact = redact_home(&self.ctx.homes.home, options.literals);
        rt::spawn(async move {
            let answered = match started {
                Ok(reply) => reply.await,
                Err(error) => Err(error),
            };
            answered.map_err(|error| to_profile_error(M::METHOD.as_str(), error, &redact))
        })
    }

    /// [`Self::send`], with the result read.
    fn rpc_with<M: CodexConfigMethodOf>(&self, params: M::Params, options: RpcOptions) -> Promise<Result<M::Result>> {
        let answer = self.send::<M>(params, options);
        rt::spawn(async move { json::from_value(answer.await?) })
    }

    /// [`Self::rpc_with`] with the client's own deadline.
    fn rpc<M: CodexConfigMethodOf>(&self, params: M::Params) -> Promise<Result<M::Result>> {
        self.rpc_with::<M>(params, RpcOptions::default())
    }

    /// `config/read`, sent now.
    fn read_user_config(&self) -> Promise<Result<UserConfig>> {
        let params = CodexConfigReadParams { include_layers: Some(true), ..Default::default() };
        let started = self.client_for().map(|client| client.call::<methods::ConfigRead>(params, CodexConfigCallOptions::default()));
        let (config_path, redact) = (self.config_path(), redact_home(&self.ctx.homes.home, Vec::new()));
        rt::spawn(async move {
            let result = started?.await.map_err(|error| match error.downcast_ref::<CodexRpcError>() {
                // "failed to read configuration layers: <path>:<line>:<col>: …": the file does not parse.
                Some(answer) => {
                    let detail = redact_cli_output(&answer.provider_message, &redact);
                    profile_errors::unreadable(&config_path, str16::trim(&detail)).into()
                }
                None => error,
            })?;
            let user = result.layers.unwrap_or_default().into_iter().find(|layer| layer.name.type_ == "user");
            Ok(match user {
                Some(user) => UserConfig { config: record(Some(&user.config)), version: user.version },
                None => UserConfig { version: None, config: Map::new() },
            })
        })
    }

    async fn batch_write(&self, edits: Vec<CodexConfigEdit>, expected_version: Option<&str>, literals: Vec<String>) -> Result<()> {
        if edits.is_empty() {
            return Ok(());
        }
        let params = CodexConfigBatchWriteParams {
            edits,
            expected_version: expected_version.map(str::to_owned),
            reload_user_config: Some(true),
            ..Default::default()
        };
        self.send::<methods::ConfigBatchWrite>(params, RpcOptions { literals, ..Default::default() }).await?;
        Ok(())
    }

    fn warn(&self, what: &str, error: &Error) {
        warn_to(&self.ctx.logger, &self.ctx.homes.home, what, error);
    }
}

// Reading everything
impl CodexProfileAdapter {
    async fn load(&self) -> Result<Loaded> {
        let mut file_errors: Vec<ProfileFileError> = Vec::new();
        let file_error = |path: &str, message: &str| ProfileFileError { path: path.to_owned(), message: message.to_owned() };
        let cwds = || Some(vec![self.ctx.homes.home.clone()]);
        // All four at once; each is awaited below whatever the others gave.
        let calls = self.bin().is_some().then(|| {
            (
                self.read_user_config(),
                self.rpc::<methods::SkillsList>(CodexSkillsListParams { cwds: cwds(), force_reload: Some(true) }),
                self.rpc::<methods::HooksList>(CodexHooksListParams { cwds: cwds() }),
                self.rpc::<methods::PluginInstalled>(CodexPluginInstalledParams::default()),
            )
        });
        let (mut user_config, mut config_error, mut skills_list, mut hooks_list, mut plugins_installed) = (None, None, None, None, None);
        if let Some((config, skills, hooks, plugins)) = calls {
            let (config, skills, hooks, plugins) = (config.await, skills.await, hooks.await, plugins.await);
            match config {
                Ok(config) => user_config = Some(config),
                Err(error) => {
                    file_errors.push(file_error(&self.config_path(), error.message()));
                    config_error = Some(error.message().to_owned());
                }
            }
            skills_list = skills.inspect_err(|error| self.warn("skills/list failed", error)).ok();
            hooks_list = hooks.inspect_err(|error| self.warn("hooks/list failed", error)).ok();
            plugins_installed = plugins.inspect_err(|error| self.warn("plugin/installed failed", error)).ok();
        }

        // hooks.json
        let (mut hooks_doc, mut hooks_text, mut hooks_error) = (None, None, None);
        let parsed = match read_text_if_exists(&self.hooks_path()).await {
            Ok(text) => {
                let parsed = text.as_deref().map_or_else(|| Ok(empty_hooks_document()), parse_hooks_document);
                hooks_text = text;
                parsed
            }
            Err(error) => Err(error),
        };
        match parsed {
            Ok(doc) => hooks_doc = Some(doc),
            Err(error) => {
                file_errors.push(file_error(&self.hooks_path(), error.message()));
                hooks_error = Some(error.message().to_owned());
            }
        }
        let hook_entries = hooks_doc.as_ref().map(list_hook_entries).unwrap_or_default();
        let meta_hooks_path = self.canonical_hooks_path(self.codex_home()).await;
        let mut hook_paths = vec![self.hooks_path()];
        if !hook_entries.is_empty() {
            match self.hook_paths().await {
                Ok(paths) => hook_paths = paths,
                Err(error) => self.warn("listing the account homes failed", &error),
            }
        }
        let mut hooks_meta = IndexMap::new();
        for hook in hooks_list.into_iter().flat_map(|list| list.data).flat_map(|entry| entry.hooks) {
            hooks_meta.insert(hook.key.clone(), hook);
        }

        let instructions = match self.read_instructions_file().await {
            Ok(instructions) => instructions.info,
            Err(error) => {
                file_errors.push(file_error(&self.instructions_path(), error.message()));
                ProfileInstructionsInfo { path: self.instructions_path(), exists: true, ..Default::default() }
            }
        };

        let mut refs = Items::default();
        let plugin_details = self.plugin_details(plugins_installed.as_ref()).await;
        if let Some(user_config) = &user_config {
            self.mcp_items(user_config, &mut refs);
        }
        for detail in &plugin_details {
            for server in &detail.mcp_servers {
                let plugin = Some(detail.summary.id.clone());
                refs.add(self.plugin_mcp_item(&detail.summary.id, server), ItemRef::Mcp { name: server.clone(), entry: Map::new(), plugin });
            }
        }
        self.skill_items(skills_list.as_ref(), user_config.as_ref(), &mut refs, &mut file_errors).await;
        self.plugin_items(user_config.as_ref(), plugins_installed.as_ref(), &plugin_details, &mut refs).await;
        self.marketplace_items(user_config.as_ref(), plugins_installed.as_ref(), &mut refs);
        self.hook_items(&hook_entries, user_config.as_ref(), &hooks_meta, &meta_hooks_path, &hook_paths, &mut refs);
        self.command_items(&mut refs, &mut file_errors).await;

        Ok(Loaded {
            user_config,
            config_error,
            hooks_doc,
            hooks_text,
            hooks_error,
            hook_entries,
            hooks_meta,
            meta_hooks_path,
            refs,
            file_errors,
            instructions,
        })
    }

    // --- mcp ---

    fn mcp_items(&self, user_config: &UserConfig, refs: &mut Items) {
        for (name, value) in user_config.table("mcp_servers") {
            let Value::Object(value) = value else { continue };
            let enabled = mcp_enabled(&value);
            let transport = mcp_transport(&value);
            let text = |field: &str| value.get(field).and_then(Value::as_str).map(str::to_owned);
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Mcp, &name),
                kind: ProfileItemKind::Mcp,
                name: name.clone(),
                // An `http` entry has a string `url` by definition.
                description: if transport == McpTransport::Stdio { text("command") } else { text("url") },
                enabled,
                toggleable: true,
                editable: true,
                deletable: true,
                source: user_source(),
                path: Some(self.config_path()),
                revision: content_hash(json!({ "entry": self.secrets.deep_masked(&Value::Object(value.clone())), "enabled": enabled })),
                meta: meta([("transport", Some(transport.to_string()))]),
                ..Default::default()
            };
            refs.add(item, ItemRef::Mcp { name, entry: value, plugin: None });
        }
    }

    fn plugin_mcp_item(&self, plugin_id: &str, server: &str) -> ProfileItem {
        ProfileItem {
            id: item_id(ProfileItemKind::Mcp, &format!("{plugin_id}/{server}")),
            kind: ProfileItemKind::Mcp,
            name: server.to_owned(),
            enabled: true,
            source: plugin_source(plugin_id),
            revision: content_hash(json!({ "pluginId": plugin_id, "server": self.secrets.deep_masked(&server.into()) })),
            ..Default::default()
        }
    }

    // --- skills ---

    async fn skill_items(
        &self,
        skills_list: Option<&CodexSkillsListResult>,
        user_config: Option<&UserConfig>,
        refs: &mut Items,
        file_errors: &mut Vec<ProfileFileError>,
    ) {
        let data = skills_list.map(|list| list.data.as_slice()).unwrap_or_default();
        let listed: Vec<&CodexSkillMetadata> = data.iter().flat_map(|entry| &entry.skills).collect();
        let errors: IndexMap<&str, &str> =
            data.iter().flat_map(|entry| &entry.errors).map(|error| (error.path.as_str(), error.message.as_str())).collect();
        let by_path: IndexMap<&str, &CodexSkillMetadata> = listed.iter().map(|skill| (skill.path.as_str(), *skill)).collect();
        let mut consumed: IndexSet<String> = IndexSet::new();

        let roots = [(self.skills_root(), SkillOrigin::User), (self.ctx.homes.agents_skills_dir.clone(), SkillOrigin::Shared)];
        for (root, origin) in roots {
            let scanned = match scan_skills(&root).await {
                Ok(scanned) => scanned,
                Err(error) => {
                    file_errors.push(ProfileFileError { path: root, message: error.message().to_owned() });
                    continue;
                }
            };
            for skill in scanned {
                let real = real_or_self(&skill.skill_file).await;
                let meta = by_path.get(real.as_str());
                if meta.is_some() {
                    consumed.insert(real.clone());
                }
                let enabled =
                    meta.and_then(|meta| meta.enabled).or_else(|| skill_config_enabled(user_config, &real, &skill.name)).unwrap_or(true);
                let mut warnings = Vec::new();
                if let Some(error) = &skill.error {
                    warnings.push(warning("skill-unreadable", error, None));
                } else if skills_list.is_some() && meta.is_none() {
                    let error = errors.get(real.as_str()).or_else(|| errors.get(skill.skill_file.as_str()));
                    warnings.push(warning("skill-not-loaded", *error.unwrap_or(&"Codex did not load this skill."), None));
                }
                let text = if skill.error.is_none() { readable_text(&skill.skill_file).await } else { None };
                let user = origin == SkillOrigin::User;
                let id = if user { skill.name.clone() } else { format!("agents/{}", skill.name) };
                let item = ProfileItem {
                    id: item_id(ProfileItemKind::Skill, &id),
                    kind: ProfileItemKind::Skill,
                    name: skill.name.clone(),
                    description: skill.description,
                    enabled,
                    toggleable: true,
                    editable: user && skill.error.is_none(),
                    deletable: user,
                    source: if user { user_source() } else { source(ProfileItemSourceType::Inherited, "Shared · ~/.agents") },
                    path: Some(skill.dir.clone()),
                    revision: content_hash(json!({ "text": text, "error": skill.error, "enabled": enabled })),
                    warnings,
                    ..Default::default()
                };
                let codex_name = meta.map_or(skill.name, |meta| meta.name.clone());
                let target = SkillRef { origin, codex_name, dir: Some(skill.dir), skill_file: skill.skill_file, config_path: real };
                refs.add(item, ItemRef::Skill(target));
            }
        }

        for skill in listed {
            if consumed.contains(&skill.path) {
                continue;
            }
            let (origin, id, source) = if let Some(plugin_id) = &skill.plugin_id {
                (SkillOrigin::Plugin, skill.name.clone(), plugin_source(plugin_id))
            } else if matches!(skill.scope, CodexSkillScope::System | CodexSkillScope::Admin) {
                let label = if skill.scope == CodexSkillScope::System { "Bundled" } else { "Admin" };
                (SkillOrigin::Bundled, format!("{}/{}", skill.scope, skill.name), source(ProfileItemSourceType::Bundled, label))
            } else {
                // A repo skill (never with `cwds: [home]`), or a user skill outside the scanned roots.
                continue;
            };
            let enabled = skill.enabled.unwrap_or_default();
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Skill, &id),
                kind: ProfileItemKind::Skill,
                name: skill.name.clone(),
                description: non_empty(Some(skill.description.clone())),
                enabled,
                toggleable: true,
                source,
                path: Some(skill.path.clone()),
                revision: content_hash(json!({ "path": skill.path, "enabled": enabled })),
                ..Default::default()
            };
            let target = SkillRef {
                origin,
                codex_name: skill.name.clone(),
                dir: None,
                skill_file: skill.path.clone(),
                config_path: skill.path.clone(),
            };
            refs.add(item, ItemRef::Skill(target));
        }
    }

    // --- plugins and marketplaces ---

    /// `plugin/read` of every installed plugin whose marketplace is local (a remote one would mean a network call).
    async fn plugin_details(&self, list: Option<&CodexPluginListResult>) -> Vec<CodexPluginDetail> {
        let mut reads = Vec::new();
        for (summary, path) in installed_summaries(list).into_values() {
            if path.is_none() {
                continue;
            }
            let params = CodexPluginReadParams { plugin_name: summary.name.clone(), marketplace_path: path.cloned(), ..Default::default() };
            let reply = self.rpc::<methods::PluginRead>(params);
            let (logger, home, id) = (self.ctx.logger.clone(), self.ctx.homes.home.clone(), summary.id.clone());
            reads.push(rt::spawn(async move {
                match reply.await {
                    Ok(read) => Some(read.plugin),
                    Err(error) => {
                        warn_to(&logger, &home, &format!("plugin/read {id} failed"), &error);
                        None
                    }
                }
            }));
        }
        let mut details = Vec::new();
        for read in reads {
            details.extend(read.await);
        }
        details
    }

    async fn plugin_items(
        &self,
        user_config: Option<&UserConfig>,
        list: Option<&CodexPluginListResult>,
        details: &[CodexPluginDetail],
        refs: &mut Items,
    ) {
        let configured = user_config.map(|config| config.table("plugins")).unwrap_or_default();
        let installed = installed_summaries(list);
        let detail_by_id: IndexMap<&str, &CodexPluginDetail> = details.iter().map(|detail| (detail.summary.id.as_str(), detail)).collect();
        let ids: IndexSet<&str> = configured.keys().map(String::as_str).chain(installed.keys().copied()).collect();
        let mut ids: Vec<&str> = ids.into_iter().collect();
        rt::sort::sort(&mut ids);
        for id in ids {
            let (name, marketplace) = split_plugin_id(id);
            let summary = installed.get(id).map(|(summary, _)| *summary);
            let detail = detail_by_id.get(id).copied();
            let config_enabled = json::record(configured.get(id)).and_then(|plugin| plugin.get("enabled")?.as_bool());
            let enabled = config_enabled.or_else(|| summary.and_then(|summary| summary.enabled)).unwrap_or(true);
            let cache_dir = join(&[&self.plugins_root(), "cache", marketplace, name]);
            let mut warnings = Vec::new();
            if !is_there(&cache_dir).await {
                let message = format!("Not installed in {}/plugins: Codex skips it until it is installed again.", self.codex_home());
                warnings.push(warning("plugin-cache-missing", message, None));
            }
            let version = summary.and_then(|summary| summary.local_version.clone().or_else(|| summary.version.clone()));
            let short_description = summary.and_then(|summary| summary.interface.as_ref()?.short_description.clone());
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Plugin, id),
                kind: ProfileItemKind::Plugin,
                name: name.to_owned(),
                description: non_empty(short_description.or_else(|| detail.and_then(|detail| detail.description.clone()))),
                enabled,
                toggleable: true,
                deletable: true,
                source: user_source(),
                path: Some(cache_dir),
                revision: content_hash(json!({ "id": id, "version": version, "enabled": enabled, "installed": summary.is_some() })),
                warnings,
                meta: meta([("marketplace", Some(marketplace.to_owned())), ("version", non_empty(version))]),
                ..Default::default()
            };
            let target = ItemRef::Plugin {
                plugin_id: id.to_owned(),
                name: name.to_owned(),
                marketplace: marketplace.to_owned(),
                detail: detail.map(|detail| Box::new(detail.clone())),
            };
            refs.add(item, target);
        }
    }

    fn marketplace_items(&self, user_config: Option<&UserConfig>, list: Option<&CodexPluginListResult>, refs: &mut Items) {
        let configured = user_config.map(|config| config.table("marketplaces")).unwrap_or_default();
        for (name, value) in &configured {
            let entry = record(Some(value));
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Marketplace, name),
                kind: ProfileItemKind::Marketplace,
                name: name.clone(),
                description: entry.get("source").and_then(Value::as_str).map(str::to_owned),
                enabled: true,
                deletable: true,
                source: user_source(),
                path: Some(self.config_path()),
                revision: content_hash(json!({ "entry": entry })),
                meta: meta([("source", Some(describe_marketplace_source(marketplace_source(&entry))))]),
                ..Default::default()
            };
            refs.add(item, ItemRef::Marketplace { name: name.clone(), entry: Some(entry) });
        }
        // Marketplaces Codex ships (the curated one) that an installed plugin comes from.
        for marketplace in list.into_iter().flat_map(|list| &list.marketplaces) {
            if configured.contains_key(&marketplace.name) {
                continue;
            }
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Marketplace, &marketplace.name),
                kind: ProfileItemKind::Marketplace,
                name: marketplace.name.clone(),
                description: non_empty(marketplace.interface.as_ref().and_then(|interface| interface.display_name.clone())),
                enabled: true,
                source: source(ProfileItemSourceType::Bundled, "Built in"),
                path: marketplace.path.clone(),
                revision: content_hash(json!({ "name": marketplace.name, "path": marketplace.path })),
                ..Default::default()
            };
            refs.add(item, ItemRef::Marketplace { name: marketplace.name.clone(), entry: None });
        }
    }

    // --- hooks ---

    fn hook_items(
        &self,
        entries: &[CodexHookEntry],
        user_config: Option<&UserConfig>,
        hooks_meta: &IndexMap<String, CodexHookMetadata>,
        meta_hooks_path: &str,
        paths: &[String],
        refs: &mut Items,
    ) {
        let state = hook_state(user_config);
        let trusted_at = |path: &str, position: &HookPosition| state.get(&state_key(path, position))?.get("trusted_hash")?.as_str();
        let hooks_path = self.hooks_path();
        for (entry, id) in entries.iter().zip(hook_entry_ids(entries)) {
            let position = entry.position();
            let listed = hooks_meta.get(&state_key(meta_hooks_path, &position));
            let own = state.get(&state_key(&hooks_path, &position));
            let own_enabled = own.and_then(|own| own.get("enabled")) != Some(&Value::Bool(false));
            let enabled = listed.and_then(|listed| listed.enabled).unwrap_or(own_enabled);
            let kind = entry.handler.get("type");
            let command = entry.handler.get("command").and_then(Value::as_str);
            let is_command = kind.and_then(Value::as_str) == Some("command") && command.is_some();
            let trust = Some(ProfileItemWarningAction::Trust);
            let mut warnings = Vec::new();
            if !is_command {
                warnings.push(warning("hook-unsupported", format!("Codex does not run \"{}\" hooks.", string_of(kind)), None));
            } else if !entry.managed && (listed.is_some() || user_config.is_some()) {
                // Without hooks/list or the config (Codex missing, config unreadable) trust is unknown: no warning.
                let hash = codex_hook_hash(&entry.event_snake, &entry.handler, entry.matcher.as_deref());
                let status = listed.and_then(|listed| listed.trust_status.clone()).unwrap_or_else(|| match trusted_at(&hooks_path, &position) {
                    None => CodexHookTrustStatus::Untrusted,
                    trusted if trusted == hash.as_deref() => CodexHookTrustStatus::Trusted,
                    Some(_) => CodexHookTrustStatus::Modified,
                });
                if status == CodexHookTrustStatus::Untrusted {
                    warnings.push(warning("hook-untrusted", "Not trusted by Codex: it does not run until trusted.", trust));
                } else if status == CodexHookTrustStatus::Modified {
                    let message = "Changed since Codex trusted it: it does not run until trusted again.";
                    warnings.push(warning("hook-modified", message, trust));
                } else if user_config.is_some() {
                    // Trusted here, but each home Codex loads it from keeps its own trust: an account added after the hook was trusted (or
                    // a hand edit) leaves it silently skipped there.
                    let expected = listed.and_then(|listed| listed.current_hash.clone()).or(hash);
                    let missing = paths.iter().filter(|path| trusted_at(path, &position) != expected.as_deref()).count();
                    if missing > 0 {
                        let message = format!(
                            "Not trusted in {missing} of the {} Codex homes that load it: it does not run there until trusted.",
                            paths.len()
                        );
                        warnings.push(warning("hook-untrusted-elsewhere", message, trust));
                    }
                }
            }
            let timeout = entry.handler.get("timeout").filter(|timeout| timeout.is_number());
            let item = ProfileItem {
                id,
                kind: ProfileItemKind::Hook,
                name: command.map_or_else(|| string_of(kind), str::to_owned),
                description: json::non_empty(entry.matcher.as_deref()).map(|matcher| format!("Matcher: {matcher}")),
                enabled,
                toggleable: !entry.managed && is_command,
                editable: !entry.managed && is_command,
                deletable: !entry.managed,
                locked: entry.managed,
                source: if entry.managed { source(ProfileItemSourceType::Orquester, "Orquester") } else { user_source() },
                path: Some(hooks_path.clone()),
                revision: content_hash(json!({ "event": entry.event, "identity": hook_identity(entry), "enabled": enabled })),
                warnings,
                meta: meta([
                    ("event", Some(entry.event.clone())),
                    ("matcher", entry.matcher.clone()),
                    ("timeout", timeout.map(|timeout| format!("{}s", json::string(timeout)))),
                ]),
                ..Default::default()
            };
            refs.add(item, ItemRef::Hook(entry.clone()));
        }
        // Hooks a plugin ships: listed read-only under the plugin's badge.
        for listed in hooks_meta.values() {
            let Some(plugin_id) = listed.plugin_id.as_ref().filter(|_| listed.source == "plugin") else { continue };
            let event = format!("{}{}", str16::char_at(&listed.event_name, 0).to_uppercase(), str16::slice_from(&listed.event_name, 1));
            let enabled = listed.enabled.unwrap_or_default();
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Hook, &format!("{event}:plugin-{}", content_hash(&listed.key))),
                kind: ProfileItemKind::Hook,
                name: listed.command.clone().unwrap_or_else(|| listed.handler_type.to_string()),
                enabled,
                source: plugin_source(plugin_id),
                path: Some(listed.source_path.clone()),
                revision: content_hash(json!({ "key": listed.key, "hash": listed.current_hash, "enabled": enabled })),
                meta: meta([("event", Some(event)), ("matcher", listed.matcher.clone())]),
                ..Default::default()
            };
            refs.add(item, ItemRef::PluginHook(Box::new(listed.clone())));
        }
    }

    // --- commands (legacy prompts) ---

    async fn command_items(&self, refs: &mut Items, file_errors: &mut Vec<ProfileFileError>) {
        let commands = match scan_commands(&self.prompts_root(), ScanCommandsOptions { nested: false }).await {
            Ok(commands) => commands,
            Err(error) => {
                file_errors.push(ProfileFileError { path: self.prompts_root(), message: error.message().to_owned() });
                return;
            }
        };
        for command in commands {
            let text = if command.error.is_none() { readable_text(&command.file).await } else { None };
            let deprecated = "Codex no longer loads custom prompts; convert it to a skill.";
            let mut warnings = vec![warning("codex-prompts-deprecated", deprecated, None)];
            if let Some(error) = &command.error {
                warnings.push(warning("command-unreadable", error, None));
            }
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Command, &command.name),
                kind: ProfileItemKind::Command,
                name: command.name.clone(),
                description: command.description,
                enabled: false,
                deletable: true,
                source: source(ProfileItemSourceType::User, "Legacy prompt"),
                path: Some(command.file.clone()),
                revision: content_hash(json!({ "text": text, "error": command.error })),
                warnings,
                ..Default::default()
            };
            refs.add(item, ItemRef::Command { name: command.name, file: command.file });
        }
    }
}

fn skill_config_enabled(user_config: Option<&UserConfig>, path: &str, name: &str) -> Option<bool> {
    let skills = user_config?.table("skills");
    let mut enabled = None;
    for entry in skills.get("config")?.as_array()? {
        let Some(on) = json::get_bool(entry, &["enabled"]) else { continue };
        if json::get_str(entry, &["path"]) == Some(path) || json::get_str(entry, &["name"]) == Some(name) {
            enabled = Some(on);
        }
    }
    enabled
}

/// The installed plugins by id, each with its marketplace's path.
fn installed_summaries(list: Option<&CodexPluginListResult>) -> IndexMap<&str, (&CodexPluginSummary, Option<&String>)> {
    let mut out = IndexMap::new();
    for marketplace in list.into_iter().flat_map(|list| &list.marketplaces) {
        for plugin in marketplace.plugins.iter().filter(|plugin| plugin.installed) {
            out.insert(plugin.id.as_str(), (plugin, marketplace.path.as_ref()));
        }
    }
    out
}

/// Every `[hooks.state."<key>"]` table.
fn hook_state(user_config: Option<&UserConfig>) -> IndexMap<String, HookStateEntry> {
    let hooks = user_config.map(|config| config.table("hooks")).unwrap_or_default();
    let entries = record(hooks.get("state")).into_iter();
    entries.filter_map(|(key, value)| if let Value::Object(entry) = value { Some((key, entry)) } else { None }).collect()
}

// Item lookup
impl CodexProfileAdapter {
    /// The item and what it is, taken out of the freshly loaded state.
    async fn locate(&self, id: &str, revision: Option<&str>) -> Result<(Loaded, ProfileItem, ItemRef)> {
        let mut loaded = self.load().await?;
        let (item, target) = loaded.refs.0.shift_remove(id).ok_or_else(|| profile_errors::not_found(id))?;
        if item.locked {
            return Err(profile_errors::locked(&item.name).into());
        }
        if revision.is_some_and(|revision| item.revision != revision) {
            return Err(profile_errors::conflict().into());
        }
        Ok((loaded, item, target))
    }

    fn require_config(&self, loaded: &Loaded) -> Result<UserConfig> {
        if self.bin().is_none() {
            return Err(profile_errors::not_installed(LABEL).into());
        }
        loaded.user_config.clone().ok_or_else(|| {
            profile_errors::unreadable(&self.config_path(), loaded.config_error.as_deref().unwrap_or("Codex could not read it")).into()
        })
    }

    fn require_hooks<'a>(&self, loaded: &'a Loaded) -> Result<&'a CodexHooksDocument> {
        loaded.hooks_doc.as_ref().ok_or_else(|| {
            profile_errors::unreadable(&self.hooks_path(), loaded.hooks_error.as_deref().unwrap_or("it does not parse")).into()
        })
    }

    async fn detail(&self, id: &str) -> Result<ProfileItemDetail> {
        let mut loaded = self.load().await?;
        let (item, target) = loaded.refs.0.shift_remove(id).ok_or_else(|| profile_errors::not_found(id))?;
        Ok(match target {
            ItemRef::Mcp { name, entry, plugin } => {
                let mcp = if plugin.is_some() {
                    McpServerView { name, transport: McpTransport::Stdio, ..Default::default() }
                } else {
                    mcp_view(&name, &entry)
                };
                ProfileItemDetail::Mcp { item, mcp }
            }
            ItemRef::Skill(skill) => {
                let document = match read_text_if_exists(&skill.skill_file).await? {
                    Some(text) => document_view(parse_document_or_unreadable(&skill.skill_file, &text)?),
                    None => MarkdownDocumentView::default(),
                };
                let files = match &skill.dir {
                    Some(dir) => Some(read_skill_files(dir).await?),
                    None => None,
                };
                ProfileItemDetail::Skill { item, document, files }
            }
            ItemRef::Command { file, .. } => {
                let text = read_text_if_exists(&file).await?.unwrap_or_default();
                ProfileItemDetail::Command { item, document: document_view(parse_document_or_unreadable(&file, &text)?), files: None }
            }
            ItemRef::PluginHook(listed) => {
                let hook = HookView {
                    event: item.meta.as_ref().and_then(|meta| meta.get("event")).cloned().unwrap_or(listed.event_name),
                    matcher: listed.matcher,
                    command: listed.command.unwrap_or_default(),
                    timeout_sec: listed.timeout_sec,
                };
                ProfileItemDetail::Hook { item, hook }
            }
            ItemRef::Hook(entry) => {
                let hook = HookView {
                    command: entry.handler.get("command").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    timeout_sec: entry.handler.get("timeout").and_then(json::num),
                    event: entry.event,
                    matcher: entry.matcher,
                };
                ProfileItemDetail::Hook { item, hook }
            }
            ItemRef::Plugin { plugin_id, name, marketplace, detail } => {
                let provides = detail.map(|detail| {
                    IndexMap::from([
                        (PluginProvidesKind::Skills, detail.skills.len() as i64),
                        (PluginProvidesKind::Hooks, detail.hooks.len() as i64),
                        (PluginProvidesKind::McpServers, detail.mcp_servers.len() as i64),
                    ])
                });
                let plugin = PluginView {
                    id: plugin_id,
                    name,
                    marketplace: Some(marketplace),
                    version: item.meta.as_ref().and_then(|meta| meta.get("version")).cloned(),
                    description: item.description.clone(),
                    provides,
                };
                ProfileItemDetail::Plugin { item, plugin }
            }
            ItemRef::Marketplace { name, entry } => {
                let source = match &entry {
                    Some(entry) => marketplace_source(entry),
                    None => MarketplaceSource::Path { path: item.path.clone().unwrap_or_default() },
                };
                ProfileItemDetail::Marketplace { item, marketplace: MarketplaceView { name, source, plugin_count: None } }
            }
        })
    }
}

// Create
impl CodexProfileAdapter {
    async fn create_mcp(&self, draft: McpServerDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let loaded = self.load().await?;
        let config = self.require_config(&loaded)?;
        let servers = config.table("mcp_servers");
        let mut name = draft.name.clone();
        let mut existing = None;
        if servers.contains_key(&name) {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(&name).into()),
                ProfileConflictPolicy::KeepBoth => name = codex_mcp_keep_both_name(&servers, &name, &IndexSet::new()),
                ProfileConflictPolicy::Replace => existing = Some(record(servers.get(&name))),
            }
        }
        let notes = added_as(&name, &draft.name);
        let entry = mcp_entry_from_draft(&McpServerDraft { name: name.clone(), ..draft }, existing.as_ref())?;
        let literals = mcp_secret_values(Some(&entry));
        self.batch_write(vec![CodexConfigEdit::replace(key_path(&["mcp_servers", &name]), entry)], config.version.as_deref(), literals).await?;
        Ok(mutated(ProfileItemKind::Mcp, &name, notes))
    }

    /// The directory name a new skill lands in, per `on_conflict`; "replace" removes the old directory (backed up).
    async fn claim_skill_name(&self, name: &str, on_conflict: ProfileConflictPolicy) -> Result<String> {
        assert_skill_name(name)?;
        if self.skill_name_taken(name).await? {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(name).into()),
                ProfileConflictPolicy::KeepBoth => {
                    return unique_name_async(name, async |candidate: &str| self.skill_name_taken(candidate).await).await;
                }
                ProfileConflictPolicy::Replace => {
                    remove_profile_path(&join(&[&self.skills_root(), name]), &self.write_options()).await?;
                }
            }
        }
        Ok(name.to_owned())
    }

    async fn create_skill(&self, document: MarkdownDocumentDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let name = self.claim_skill_name(&document.name, on_conflict).await?;
        let notes = added_as(&name, &document.name);
        let options = MarkdownWriteOptions::from(&self.write_options()).with_merge_existing(false);
        write_skill(&self.skills_root(), MarkdownDocumentDraft { name: name.clone(), ..document }, &options).await?;
        Ok(mutated(ProfileItemKind::Skill, &name, notes))
    }

    async fn install_plugin(&self, draft: PluginInstallDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let PluginInstallDraft::Marketplace { plugin, marketplace: wanted } = draft else {
            let message = "Codex installs a plugin from a marketplace: give the plugin and the marketplace.";
            return Err(profile_errors::invalid_item(message).into());
        };
        let plugin_id = format!("{plugin}@{wanted}");
        let loaded = self.load().await?;
        if loaded.refs.0.get(&item_id(ProfileItemKind::Plugin, &plugin_id)).is_some_and(|(item, _)| item.warnings.is_empty()) {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(&plugin_id).into()),
                ProfileConflictPolicy::KeepBoth => return Err(profile_errors::invalid_item("A plugin can only be installed once.").into()),
                ProfileConflictPolicy::Replace => {}
            }
        }
        let listed = self.rpc::<methods::PluginList>(CodexPluginListParams::default()).await?;
        let marketplace = listed.marketplaces.into_iter().find(|entry| entry.name == wanted);
        let marketplace = marketplace.ok_or_else(|| profile_errors::invalid_item(format!("Codex has no marketplace \"{wanted}\".")))?;
        let params = CodexPluginInstallParams {
            plugin_name: plugin,
            remote_marketplace_name: marketplace.path.is_none().then_some(marketplace.name),
            marketplace_path: marketplace.path,
        };
        self.send::<methods::PluginInstall>(params, install_timeout()).await?;
        Ok(mutated(ProfileItemKind::Plugin, &plugin_id, Vec::new()))
    }

    async fn add_marketplace(&self, draft: MarketplaceDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let params = match draft.source {
            MarketplaceSource::Github { repo, ref_ } if rt::re!(r"^[\w.-]+\/[\w.-]+$").test(&repo) => {
                CodexMarketplaceAddParams { source: repo, ref_name: non_empty(ref_), sparse_paths: None }
            }
            MarketplaceSource::Git { url, ref_ } if !str16::trim(&url).is_empty() => {
                CodexMarketplaceAddParams { source: str16::trim(&url).to_owned(), ref_name: non_empty(ref_), sparse_paths: None }
            }
            MarketplaceSource::Path { path } if path.starts_with('/') => CodexMarketplaceAddParams { source: path, ..Default::default() },
            _ => {
                let message = "A marketplace needs a GitHub owner/repo, a git URL or an absolute local path.";
                return Err(profile_errors::invalid_item(message).into());
            }
        };
        let result = self.rpc_with::<methods::MarketplaceAdd>(params, install_timeout()).await?;
        let name = result.marketplace_name;
        let mut notes = Vec::new();
        if result.already_added {
            if on_conflict == ProfileConflictPolicy::Fail {
                return Err(profile_errors::exists(&name).into());
            }
            notes.push(format!("\"{name}\" was already added."));
        }
        if draft.name.is_some_and(|asked| asked != name) {
            notes.push(format!("Codex names this marketplace \"{name}\" from its manifest."));
        }
        Ok(mutated(ProfileItemKind::Marketplace, &name, notes))
    }

    /// A skill directory of that name exists.
    async fn skill_name_taken(&self, candidate: &str) -> Result<bool> {
        Ok(path_kind(&join(&[&self.skills_root(), candidate])).await?.is_some())
    }
}

/// Plugins and marketplaces are cloned: the longer deadline.
fn install_timeout() -> RpcOptions {
    RpcOptions { timeout_ms: Some(CODEX_PLUGIN_INSTALL_TIMEOUT_MS), ..Default::default() }
}

// Hooks: the one place `hooks.json` and `hooks.state` change together
impl CodexProfileAdapter {
    /// `hooks.json` as Codex keys it when it is GIVEN `CODEX_HOME` (this adapter's app-server, every managed-account session): Codex
    /// canonicalizes that directory first. Without `CODEX_HOME` (a session on the daemon user's own home) it keys `~/.codex/hooks.json`
    /// as it is: [`Self::hooks_path`].
    async fn canonical_hooks_path(&self, home: &str) -> String {
        join(&[&real_or_self(home).await, "hooks.json"])
    }

    /// Every path `hooks.json` is seen from, spelled as Codex spells it in state keys: the system one, then each account home linked to
    /// the same file, each also by its canonical spelling when a symlink makes it differ.
    async fn hook_paths(&self) -> Result<Vec<String>> {
        let mut paths = IndexSet::new();
        paths.insert(self.hooks_path());
        paths.insert(self.canonical_hooks_path(self.codex_home()).await);
        let target = resolve_write_target(&self.hooks_path()).await?;
        for home in (self.ctx.account_homes)().await? {
            let path = join(&[&home, "hooks.json"]);
            if !is_there(&path).await || resolve_write_target(&path).await.ok().as_ref() != Some(&target) {
                continue;
            }
            paths.insert(path);
            paths.insert(self.canonical_hooks_path(&home).await);
        }
        Ok(paths.into_iter().collect())
    }

    /// Applies `edit` to the parsed `hooks.json`, writes it, then re-keys `hooks.state` for every path in one `config/batchWrite` checked
    /// against the version read. `edit` answers the handler that should get fresh state (a new or edited hook) and that state. A failed
    /// state write puts the previous `hooks.json` back.
    async fn mutate_hooks(&self, loaded: &Loaded, edit: impl FnOnce(&mut CodexHooksDocument) -> FreshHook) -> Result<Vec<CodexHookEntry>> {
        let config = self.require_config(loaded)?;
        let mut doc = self.require_hooks(loaded)?.clone();
        let fresh = edit(&mut doc);
        let after = list_hook_entries(&doc);
        let mut moved = IndexMap::new();
        for entry in &after {
            if let Some(old) = loaded.hook_entries.iter().find(|old| Rc::ptr_eq(&old.handler, &entry.handler)) {
                moved.insert(hook_position_id(&old.position()), entry.position());
            }
        }
        let set = fresh.and_then(|(handler, state)| {
            let entry = after.iter().find(|entry| Rc::ptr_eq(&entry.handler, &handler))?;
            Some(RekeySet { position: entry.position(), entry: state })
        });
        let state = hook_state(Some(&config));
        let paths = self.hook_paths().await?;
        let RekeyResult { write, remove } =
            rekey_hook_state(RekeyInput { after: &after, moved: &moved, state: &state, paths: &paths, set: set.as_slice() });
        if read_text_if_exists(&self.hooks_path()).await? != loaded.hooks_text {
            // Something else (Orquester's own hook installer at a session launch, a hand edit) rewrote it since it was read: writing ours
            // would drop that change.
            return Err(profile_errors::conflict().into());
        }
        let options = self.write_options().with_default_mode(0o644).verified(|text| parse_hooks_document(text).map(drop));
        let written = write_profile_file_verified(&self.hooks_path(), serialize_hooks_document(&doc), &options).await?;
        let mut remove: Vec<String> = remove.into_iter().collect();
        rt::sort::sort(&mut remove);
        let mut write: Vec<(String, HookStateEntry)> = write.into_iter().collect();
        rt::sort::sort_by(&mut write, |(a, _), (b, _)| rt::intl::locale_compare(a, b));
        let state_path = |key: &str| key_path(&["hooks", "state", key]);
        let removed = remove.iter().map(|key| CodexConfigEdit::delete(state_path(key)));
        let edits = removed.chain(write.into_iter().map(|(key, entry)| CodexConfigEdit::replace(state_path(&key), entry))).collect();
        if let Err(error) = self.batch_write(edits, config.version.as_deref(), Vec::new()).await {
            let restored = match &written.backup {
                Some(backup) => self.deps.backups.restore(backup, &written.path).await,
                None => remove_profile_path(&written.path, &self.write_options()).await.map(drop),
            };
            if let Err(restore_error) = restored {
                self.warn("putting hooks.json back failed", &restore_error);
            }
            return Err(error);
        }
        Ok(after)
    }

    async fn create_hook(&self, draft: HookDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let ValidHook { event, matcher, handler } = valid_hook_draft(&draft)?;
        let loaded = self.load().await?;
        let same = |entry: &CodexHookEntry| {
            entry.event == event
                && entry.matcher.as_deref().unwrap_or_default() == matcher.as_deref().unwrap_or_default()
                && json::stringify(&*entry.handler) == json::stringify(&handler)
        };
        let duplicate = loaded.hook_entries.iter().position(same);
        if let Some(index) = duplicate.filter(|_| on_conflict != ProfileConflictPolicy::KeepBoth) {
            if on_conflict == ProfileConflictPolicy::Fail {
                return Err(profile_errors::exists(&string_of(handler.get("command"))).into());
            }
            let ids = hook_entry_ids(&loaded.hook_entries).into_iter().nth(index);
            return Ok(AdapterMutationResult { item_ids: ids.into_iter().collect(), notes: vec!["That hook already exists.".to_owned()] });
        }
        let state = trusted_state(true, codex_hook_hash(&event_snake(&event), &handler, matcher.as_deref()));
        let handler = Rc::new(handler);
        let added = handler.clone();
        let entries = self
            .mutate_hooks(&loaded, |doc| {
                insert_group(doc, &event, matcher.as_deref(), added.clone());
                Some((added, state))
            })
            .await?;
        Ok(AdapterMutationResult { item_ids: new_hook_id(&entries, &handler), notes: Vec::new() })
    }

    async fn update_hook(&self, loaded: &Loaded, item: &ProfileItem, entry: &CodexHookEntry, draft: &HookDraft) -> Result<AdapterMutationResult> {
        let hook = valid_hook_draft(draft)?;
        // Fields the editor does not show survive the edit.
        let mut handler = (*entry.handler).clone();
        for field in ["command", "timeout"] {
            match hook.handler.get(field) {
                Some(value) => {
                    handler.insert(field.to_owned(), value.clone());
                }
                None => {
                    json::delete(&mut handler, field);
                }
            }
        }
        let same_place =
            hook.event == entry.event && hook.matcher.as_deref().unwrap_or_default() == entry.matcher.as_deref().unwrap_or_default();
        // An edit in place keeps the group's own matcher, and Codex hashes an empty one unlike a missing one.
        let matcher = if same_place { &entry.matcher } else { &hook.matcher };
        let state = trusted_state(item.enabled, codex_hook_hash(&event_snake(&hook.event), &handler, matcher.as_deref()));
        let handler = Rc::new(handler);
        let edited = handler.clone();
        let entries = self
            .mutate_hooks(loaded, |doc| {
                if same_place {
                    let group = doc.hooks.get_mut(&entry.event).and_then(|groups| groups.get_mut(entry.group_index));
                    if let Some(place) = group.and_then(|group| group.hooks.as_mut()?.get_mut(entry.handler_index)) {
                        *place = edited.clone();
                    }
                } else {
                    remove_handler(doc, entry);
                    insert_group(doc, &hook.event, hook.matcher.as_deref(), edited.clone());
                }
                Some((edited, state))
            })
            .await?;
        Ok(AdapterMutationResult { item_ids: new_hook_id(&entries, &handler), notes: Vec::new() })
    }

    /// Writes one field of every path's state entry for `entry` (no re-keying: nothing moves).
    async fn write_hook_state_field(&self, loaded: &Loaded, entry: &CodexHookEntry, field: &str, value: Value) -> Result<()> {
        let config = self.require_config(loaded)?;
        self.require_hooks(loaded)?;
        let position = entry.position();
        let paths = self.hook_paths().await?;
        let edit = |path: &String| CodexConfigEdit::replace(key_path(&["hooks", "state", &state_key(path, &position), field]), value.clone());
        self.batch_write(paths.iter().map(edit).collect(), config.version.as_deref(), Vec::new()).await
    }

    async fn trust_hook(&self, id: &str, revision: &str) -> Result<AdapterMutationResult> {
        let (loaded, item, target) = self.locate(id, Some(revision)).await?;
        let ItemRef::Hook(entry) = target else {
            return Err(profile_errors::invalid("Only your own Codex hooks can be trusted here.").into());
        };
        if !item.editable {
            return Err(profile_errors::invalid("Only your own Codex hooks can be trusted here.").into());
        }
        let listed = loaded.hooks_meta.get(&state_key(&loaded.meta_hooks_path, &entry.position())).and_then(|listed| listed.current_hash.clone());
        let hash = listed
            .or_else(|| codex_hook_hash(&entry.event_snake, &entry.handler, entry.matcher.as_deref()))
            .ok_or_else(|| profile_errors::invalid("Codex does not run this kind of hook."))?;
        self.write_hook_state_field(&loaded, &entry, "trusted_hash", hash.into()).await?;
        Ok(AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() })
    }
}

fn valid_hook_draft(draft: &HookDraft) -> Result<ValidHook> {
    if !PROFILE_HOOK_EVENTS.codex.contains(&draft.event.as_str()) {
        return Err(profile_errors::invalid_item(format!("Codex has no hook event {}.", json::quote(&draft.event))).into());
    }
    let command = str16::trim(&draft.command);
    if command.is_empty() || command.contains('\0') {
        return Err(profile_errors::invalid_item("A hook needs a command.").into());
    }
    if command.contains("agent-hook.sh") {
        return Err(profile_errors::invalid_item("agent-hook.sh is Orquester's own hook and is managed by Orquester.").into());
    }
    if draft.timeout_sec.is_some_and(|timeout| !num::is_integer(timeout) || timeout <= 0.0 || timeout > 86_400.0) {
        return Err(profile_errors::invalid_item("The timeout must be a whole number of seconds between 1 and 86400.").into());
    }
    let matcher = json::non_empty(draft.matcher.as_deref()).filter(|_| !PROFILE_HOOK_EVENTS_WITHOUT_MATCHER.contains(&draft.event.as_str()));
    let mut handler = CodexHookHandler::new();
    handler.insert("type".to_owned(), "command".into());
    handler.insert("command".to_owned(), command.into());
    if let Some(timeout) = draft.timeout_sec {
        handler.insert("timeout".to_owned(), json::number(timeout));
    }
    Ok(ValidHook { event: draft.event.clone(), matcher: matcher.map(str::to_owned), handler })
}

/// A `hooks.state` entry: `enabled`, and the handler's hash when Codex has one for it.
fn trusted_state(enabled: bool, trusted: Option<String>) -> HookStateEntry {
    let mut state = HookStateEntry::new();
    state.insert("enabled".to_owned(), enabled.into());
    if let Some(trusted) = trusted {
        state.insert("trusted_hash".to_owned(), trusted.into());
    }
    state
}

/// Appends a one-handler group to `event`, before Orquester's managed group when there is one.
fn insert_group(doc: &mut CodexHooksDocument, event: &str, matcher: Option<&str>, handler: Rc<CodexHookHandler>) {
    let managed_at = list_hook_entries(doc).into_iter().find(|entry| entry.event == event && entry.managed).map(|entry| entry.group_index);
    let groups = doc.hooks.entry(event.to_owned()).or_default();
    groups.insert(managed_at.unwrap_or(groups.len()), CodexHookGroup::new(matcher, vec![handler]));
}

/// Removes one handler (and its group when it was the last, and the event when it was the last group).
fn remove_handler(doc: &mut CodexHooksDocument, entry: &CodexHookEntry) {
    let Some(groups) = doc.hooks.get_mut(&entry.event) else { return };
    let Some(handlers) = groups.get_mut(entry.group_index).and_then(|group| group.hooks.as_mut()) else { return };
    let Some(index) = handlers.iter().position(|handler| Rc::ptr_eq(handler, &entry.handler)) else { return };
    handlers.remove(index);
    if handlers.is_empty() {
        groups.remove(entry.group_index);
    }
    if groups.is_empty() {
        doc.hooks.shift_remove(&entry.event);
    }
}

fn new_hook_id(entries: &[CodexHookEntry], handler: &Rc<CodexHookHandler>) -> Vec<String> {
    let ids = hook_entry_ids(entries).into_iter().zip(entries);
    ids.filter(|(_, entry)| Rc::ptr_eq(&entry.handler, handler)).map(|(id, _)| id).take(1).collect()
}

// Update, enable, remove
impl CodexProfileAdapter {
    async fn update_mcp(&self, loaded: &Loaded, name: &str, current: &CodexMcpEntry, draft: &McpServerDraft) -> Result<AdapterMutationResult> {
        let config = self.require_config(loaded)?;
        let next = draft.name.as_str();
        if next != name && config.table("mcp_servers").contains_key(next) {
            return Err(profile_errors::exists(next).into());
        }
        let entry = mcp_entry_from_draft(draft, Some(current))?;
        let literals = [mcp_secret_values(Some(&entry)), mcp_secret_values(Some(current))].concat();
        let mut edits = Vec::new();
        if next != name {
            edits.push(CodexConfigEdit::delete(key_path(&["mcp_servers", name])));
        }
        edits.push(CodexConfigEdit::replace(key_path(&["mcp_servers", next]), entry));
        self.batch_write(edits, config.version.as_deref(), literals).await?;
        Ok(mutated(ProfileItemKind::Mcp, next, Vec::new()))
    }

    async fn update_skill(
        &self,
        loaded: &Loaded,
        item: &ProfileItem,
        skill: &SkillRef,
        document: MarkdownDocumentDraft,
    ) -> Result<AdapterMutationResult> {
        let Some(dir) = skill.dir.as_ref().filter(|_| skill.origin == SkillOrigin::User) else {
            return Err(profile_errors::not_editable(&item.name).into());
        };
        let options = MarkdownWriteOptions::from(&self.write_options());
        if document.name == item.name {
            write_skill(&self.skills_root(), document, &options).await?;
            return Ok(AdapterMutationResult { item_ids: vec![item.id.clone()], notes: Vec::new() });
        }
        assert_skill_name(&document.name)?;
        let name = document.name.clone();
        let dest = join(&[&self.skills_root(), &name]);
        if path_kind(&dest).await?.is_some() {
            return Err(profile_errors::exists(&name).into());
        }
        let copied = copy_tree(dir, &dest, CopyTreeOptions { refuse_symlinks: false }).await?;
        write_skill(&self.skills_root(), document, &options).await?;
        if !item.enabled {
            // The off switch is keyed by path: carry it over, and drop the old entry.
            self.write_skill_switch(Some(join(&[&dest, SKILL_FILE])), None, false).await?;
            self.clear_skill_switch(loaded, skill).await;
        }
        remove_profile_path(dir, &self.write_options()).await?;
        let mut notes = Vec::new();
        if !copied.skipped.is_empty() {
            notes.push(format!("Left out while renaming (symlinks): {}.", copied.skipped.join(", ")));
        }
        Ok(mutated(ProfileItemKind::Skill, &name, notes))
    }

    async fn write_skill_switch(&self, path: Option<String>, name: Option<String>, enabled: bool) -> Result<()> {
        self.send::<methods::SkillsConfigWrite>(CodexSkillsConfigWriteParams { path, name, enabled }, RpcOptions::default()).await.map(drop)
    }

    /// Drops a skill's `[[skills.config]]` off entry (enabling does that) before the skill goes away: Codex canonicalizes the path, so it
    /// must still exist. Another listed skill behind the same realpath shares the entry and keeps it (`loaded` is [`Self::locate`]'s,
    /// without `skill` itself). Best effort: a leftover entry for a missing path is harmless.
    async fn clear_skill_switch(&self, loaded: &Loaded, skill: &SkillRef) {
        let mut others = loaded.refs.0.values();
        if others.any(|(_, other)| matches!(other, ItemRef::Skill(other) if other.config_path == skill.config_path)) {
            return;
        }
        if let Err(error) = self.write_skill_switch(Some(skill.config_path.clone()), None, true).await {
            self.warn("clearing a skill's off switch failed", &error);
        }
    }

    /// The marketplace `plugin/list` names so.
    async fn listed_marketplace(&self, marketplace: &str) -> Result<codex_config_client::CodexPluginMarketplaceEntry> {
        let listed = self.rpc::<methods::PluginList>(CodexPluginListParams::default()).await?;
        let entry = listed.marketplaces.into_iter().find(|candidate| candidate.name == marketplace);
        entry.ok_or_else(|| profile_errors::not_found(&item_id(ProfileItemKind::Marketplace, marketplace)).into())
    }

    async fn marketplace_plugins(&self, marketplace: &str) -> Result<Vec<MarketplacePluginEntry>> {
        let entry = self.listed_marketplace(marketplace).await?;
        let plugin_entry = |plugin: CodexPluginSummary| MarketplacePluginEntry {
            name: plugin.name,
            description: non_empty(plugin.interface.and_then(|interface| interface.short_description)),
            version: non_empty(plugin.version.or(plugin.local_version)),
            installed: plugin.installed,
        };
        Ok(entry.plugins.into_iter().map(plugin_entry).collect())
    }

    async fn plugin_location(&self, marketplace: &str, plugin: &str) -> Result<PluginSourceLocation> {
        let entry = self.listed_marketplace(marketplace).await?;
        let summary = entry.plugins.iter().find(|candidate| candidate.name == plugin);
        let summary = summary.ok_or_else(|| profile_errors::invalid(format!("The marketplace \"{marketplace}\" has no plugin \"{plugin}\".")))?;
        Ok(codex_plugin_location(entry.path.as_deref(), summary))
    }

    async fn name_keep_both(&self, requests: &[KeepBothRequest], also_taken: Option<&KeepBothTaken>) -> Result<Vec<String>> {
        let mut claimed = keep_both_taken_sets(also_taken);
        let mut servers = None;
        let mut out = Vec::new();
        for KeepBothRequest { kind, name } in requests {
            let written = match kind {
                ProfileCopyableKind::Mcp => {
                    assert_mcp_server_name(name)?;
                    let servers = match &servers {
                        Some(servers) => servers,
                        None => servers.insert(self.require_config(&self.load().await?)?.table("mcp_servers")),
                    };
                    codex_mcp_keep_both_name(servers, name, &claimed.mcp)
                }
                ProfileCopyableKind::Skill => {
                    assert_skill_name(name)?;
                    let taken = async |candidate: &str| Ok(claimed.skill.contains(candidate) || self.skill_name_taken(candidate).await?);
                    if taken(name).await? { unique_name_async(name, taken).await? } else { name.clone() }
                }
                // Codex has no commands: an import or copy makes one a skill before it gets here.
                ProfileCopyableKind::Command => return Err(profile_errors::kind_not_supported(AGENT_PROFILE_AGENT_LABELS.codex, "command").into()),
            };
            claimed.get_mut(*kind).insert(written.clone());
            out.push(written);
        }
        Ok(out)
    }

    async fn import_skill(&self, asked: &str, dir: &str, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let name = self.claim_skill_name(asked, on_conflict).await?;
        let dest = join(&[&self.skills_root(), &name]);
        let copied = copy_tree(dir, &dest, CopyTreeOptions { refuse_symlinks: true }).await?;
        let mut notes = added_as(&name, asked);
        if !copied.skipped.is_empty() {
            notes.push(format!("Skipped: {}.", copied.skipped.join(", ")));
        }
        if name != asked {
            // The frontmatter name must match the directory.
            let file = join(&[&dest, SKILL_FILE]);
            if let Some(text) = read_text_if_exists(&file).await? {
                let MarkdownDocument { frontmatter, body, .. } = parse_document_or_unreadable(&file, &text)?;
                let draft = MarkdownItemDraft { name: name.clone(), frontmatter, body };
                write_skill(&self.skills_root(), draft, &MarkdownWriteOptions::from(&self.write_options())).await?;
            }
        }
        Ok(mutated(ProfileItemKind::Skill, &name, notes))
    }

    async fn read_instructions_file(&self) -> Result<ProfileInstructionsResponse> {
        let path = self.instructions_path();
        let text = read_text_if_exists(&path).await?;
        let mut warnings = Vec::new();
        if readable_text(&self.override_path()).await.is_some_and(|shadow| !str16::trim(&shadow).is_empty()) {
            let message = "AGENTS.override.md is not empty: Codex reads it instead of AGENTS.md.";
            warnings.push(warning("agents-override", message, Some(ProfileItemWarningAction::OpenFile)));
        }
        let Some(text) = text else {
            let info = ProfileInstructionsInfo { path, warnings, ..Default::default() };
            return Ok(ProfileInstructionsResponse { text: String::new(), info });
        };
        let stat = fs::stat(&path).await?;
        let info = ProfileInstructionsInfo {
            path,
            exists: true,
            bytes: text.len() as i64,
            lines: line_count(&text),
            mtime: Some(Date::from_ms(stat.mtime.date()).to_iso_string()?),
            revision: content_hash(&text),
            warnings,
            ..Default::default()
        };
        Ok(ProfileInstructionsResponse { text, info })
    }
}

#[async_trait(?Send)]
impl ProfileAdapter for CodexProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AGENT
    }

    async fn snapshot(&self) -> Result<AdapterSnapshot> {
        let Loaded { instructions, refs, file_errors, .. } = self.load().await?;
        Ok(AdapterSnapshot { instructions, items: refs.0.into_values().map(|(item, _)| item).collect(), file_errors })
    }

    async fn read_item(&self, id: &str) -> Result<ProfileItemDetail> {
        self.detail(id).await
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        match draft {
            ProfileItemDraft::Mcp { mcp } => self.create_mcp(mcp, on_conflict).await,
            ProfileItemDraft::Skill { document } => self.create_skill(document, on_conflict).await,
            ProfileItemDraft::Hook { hook } => self.create_hook(hook, on_conflict).await,
            ProfileItemDraft::Plugin { plugin } => self.install_plugin(plugin, on_conflict).await,
            ProfileItemDraft::Marketplace { marketplace } => self.add_marketplace(marketplace, on_conflict).await,
            ProfileItemDraft::Command { .. } => {
                Err(profile_errors::invalid_item("Codex no longer loads custom prompts; add a skill instead.").into())
            }
        }
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> Result<AdapterMutationResult> {
        let (loaded, item, target) = self.locate(id, Some(revision)).await?;
        if !item.editable {
            return Err(profile_errors::not_editable(&item.name).into());
        }
        if draft.kind() != target.kind() {
            return Err(profile_errors::invalid(format!("\"{}\" is not a {}.", item.name, draft.kind())).into());
        }
        match (&target, draft) {
            (ItemRef::Mcp { name, entry, .. }, ProfileItemDraft::Mcp { mcp }) => self.update_mcp(&loaded, name, entry, &mcp).await,
            (ItemRef::Skill(skill), ProfileItemDraft::Skill { document }) => self.update_skill(&loaded, &item, skill, document).await,
            (ItemRef::Hook(entry), ProfileItemDraft::Hook { hook }) => self.update_hook(&loaded, &item, entry, &hook).await,
            _ => Err(profile_errors::not_editable(&item.name).into()),
        }
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> Result<AdapterMutationResult> {
        let (loaded, item, target) = self.locate(id, Some(revision)).await?;
        if !item.toggleable {
            return Err(profile_errors::not_toggleable(&item.name).into());
        }
        match &target {
            ItemRef::Mcp { name, .. } => {
                let config = self.require_config(&loaded)?;
                let value = if enabled { Value::Null } else { Value::Bool(false) };
                let edit = CodexConfigEdit::replace(key_path(&["mcp_servers", name, "enabled"]), value);
                self.batch_write(vec![edit], config.version.as_deref(), Vec::new()).await?;
            }
            ItemRef::Skill(skill) => {
                let by_path = matches!(skill.origin, SkillOrigin::User | SkillOrigin::Shared);
                let (path, name) = if by_path { (Some(skill.config_path.clone()), None) } else { (None, Some(skill.codex_name.clone())) };
                self.write_skill_switch(path, name, enabled).await?;
            }
            ItemRef::Plugin { plugin_id, .. } => {
                let config = self.require_config(&loaded)?;
                let edit = CodexConfigEdit::replace(key_path(&["plugins", plugin_id, "enabled"]), enabled);
                self.batch_write(vec![edit], config.version.as_deref(), Vec::new()).await?;
            }
            ItemRef::Hook(entry) => self.write_hook_state_field(&loaded, entry, "enabled", enabled.into()).await?,
            ItemRef::PluginHook(_) | ItemRef::Marketplace { .. } | ItemRef::Command { .. } => {
                return Err(profile_errors::not_toggleable(&item.name).into());
            }
        }
        Ok(AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() })
    }

    async fn remove(&self, id: &str, revision: &str) -> Result<AdapterMutationResult> {
        let (loaded, item, target) = self.locate(id, Some(revision)).await?;
        if !item.deletable {
            return Err(profile_errors::not_deletable(&item.name).into());
        }
        match &target {
            ItemRef::Mcp { name, .. } => {
                let config = self.require_config(&loaded)?;
                let edit = CodexConfigEdit::delete(key_path(&["mcp_servers", name]));
                self.batch_write(vec![edit], config.version.as_deref(), Vec::new()).await?;
            }
            ItemRef::Skill(skill) => {
                let Some(dir) = &skill.dir else { return Err(profile_errors::not_deletable(&item.name).into()) };
                if !item.enabled {
                    self.clear_skill_switch(&loaded, skill).await;
                }
                remove_profile_path(dir, &self.write_options()).await?;
            }
            ItemRef::Command { file, .. } => {
                remove_profile_path(file, &self.write_options()).await?;
            }
            ItemRef::Plugin { plugin_id, .. } => {
                let params = CodexPluginUninstallParams { plugin_id: plugin_id.clone() };
                self.send::<methods::PluginUninstall>(params, install_timeout()).await?;
            }
            ItemRef::Marketplace { name, .. } => {
                self.send::<methods::MarketplaceRemove>(CodexMarketplaceRemoveParams { marketplace_name: name.clone() }, RpcOptions::default()).await?;
            }
            ItemRef::Hook(entry) => {
                let edit = |doc: &mut CodexHooksDocument| {
                    remove_handler(doc, entry);
                    None
                };
                self.mutate_hooks(&loaded, edit).await?;
            }
            ItemRef::PluginHook(_) => return Err(profile_errors::not_deletable(&item.name).into()),
        }
        Ok(AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() })
    }

    fn trust<'a>(&'a self, id: &'a str, revision: &'a str) -> Option<AdapterFuture<'a, AdapterMutationResult>> {
        Some(Box::pin(self.trust_hook(id, revision)))
    }

    async fn read_instructions(&self) -> Result<ProfileInstructionsResponse> {
        self.read_instructions_file().await
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> Result<AdapterMutationResult> {
        let path = self.instructions_path();
        let current = read_text_if_exists(&path).await?.map(|current| content_hash(&current)).unwrap_or_default();
        if revision != current {
            return Err(profile_errors::conflict().into());
        }
        write_profile_file(&path, text, &self.write_options().with_default_mode(0o644)).await?;
        Ok(AdapterMutationResult::default())
    }

    fn list_marketplace_plugins<'a>(&'a self, marketplace: &'a str) -> Option<AdapterFuture<'a, Vec<MarketplacePluginEntry>>> {
        Some(Box::pin(self.marketplace_plugins(marketplace)))
    }

    /// `plugin/list`: a local plugin's directory (its `source.path`) inside the marketplace's checkout, else what Codex fetches.
    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        Some(Box::pin(self.plugin_location(marketplace, plugin)))
    }

    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        Some(Box::pin(self.name_keep_both(requests, also_taken)))
    }

    async fn export_item(&self, id: &str) -> Result<PortableItem> {
        let (_, item, target) = self.locate(id, None).await?;
        match target {
            ItemRef::Mcp { plugin: Some(_), .. } => Err(profile_errors::invalid(format!("\"{}\" belongs to a plugin.", item.name)).into()),
            ItemRef::Mcp { name, entry, .. } => Ok(PortableItem::Mcp { server: portable_from_entry(&name, &entry) }),
            ItemRef::Skill(skill) => {
                let suffix = format!("{}{SKILL_FILE}", path::SEP);
                let origin = skill.dir.as_deref().or_else(|| skill.skill_file.strip_suffix(&suffix));
                let origin = origin.ok_or_else(|| profile_errors::invalid(format!("\"{}\" cannot be copied.", item.name)))?;
                let export = format!("codex-export-{}", random_uuid());
                let dir = join(&[&agent_profile_imports_dir(&self.ctx.appdir), &export, &item.name.replace(':', "-")]);
                copy_tree(origin, &dir, CopyTreeOptions { refuse_symlinks: false }).await?;
                Ok(PortableItem::Skill { name: item.name, dir })
            }
            ItemRef::Command { name, file } => {
                let text = read_text_if_exists(&file).await?.unwrap_or_default();
                let MarkdownDocument { frontmatter, body, .. } = parse_document_or_unreadable(&file, &text)?;
                Ok(PortableItem::Command { name, frontmatter, body })
            }
            other => Err(profile_errors::invalid(format!("A Codex {} cannot be copied to another agent.", other.kind())).into()),
        }
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        match item {
            PortableItem::Mcp { server } => self.create_mcp(draft_from_portable(&server), on_conflict).await,
            PortableItem::Skill { name, dir } => self.import_skill(&name, &dir, on_conflict).await,
            PortableItem::Command { .. } => Err(profile_errors::invalid_item("Codex has no commands: copy it as a skill.").into()),
        }
    }

    fn watch_paths(&self) -> Vec<String> {
        vec![
            self.config_path(),
            self.hooks_path(),
            self.instructions_path(),
            self.override_path(),
            self.skills_root(),
            self.prompts_root(),
            self.plugins_root(),
            self.ctx.homes.agents_skills_dir.clone(),
            join(&[&agent_profile_stash_dir(&self.ctx.appdir), AGENT.as_str()]),
        ]
    }

    async fn close(&self) -> Result<()> {
        let client = self.client.take();
        match client {
            Some(client) => client.close().await,
            None => Ok(()),
        }
    }
}

// Helpers

fn parse_document_or_unreadable(path: &str, text: &str) -> Result<MarkdownDocument> {
    parse_markdown_document(text, FrontmatterYamlOptions::default()).map_err(|error| profile_errors::unreadable(path, error.message()).into())
}

fn document_view(document: MarkdownDocument) -> MarkdownDocumentView {
    MarkdownDocumentView { frontmatter: frontmatter_to_json(&document.frontmatter), body: document.body }
}

/// A `[marketplaces.<name>]` table as the wire's source union.
fn marketplace_source(entry: &Map<String, Value>) -> MarketplaceSource {
    let text = |field: &str| entry.get(field).and_then(Value::as_str);
    let source = text("source").unwrap_or_default();
    if text("source_type") == Some("local") {
        return MarketplaceSource::Path { path: source.to_owned() };
    }
    let ref_ = json::non_empty(text("ref")).map(str::to_owned);
    match rt::re!(r"^(?:https:\/\/github\.com\/)?([\w.-]+\/[\w.-]+?)(?:\.git)?\/?$").exec(source) {
        Some(github) => MarketplaceSource::Github { repo: github.str(1).to_owned(), ref_ },
        None => MarketplaceSource::Git { url: source.to_owned(), ref_ },
    }
}

fn describe_marketplace_source(source: MarketplaceSource) -> String {
    match source {
        MarketplaceSource::Github { repo, .. } => repo,
        MarketplaceSource::Git { url, .. } => url,
        MarketplaceSource::Path { path } => path,
    }
}

/// Where a Codex marketplace plugin lives before it is installed. `plugin/list` names a marketplace by its MANIFEST
/// (`<root>/.agents/plugins/marketplace.json`, Codex 0.155; or a Claude-layout `<root>/.claude-plugin/marketplace.json`): the checkout
/// whose commit a card pins is `<root>`, and a relative `source.path` is relative to it (an absolute one, as Codex reports a local
/// source, is taken as it is). Whether the directory really lies inside the checkout is decided on realpaths by the service
/// (`plugin_preview`): one outside is shown, its commit unpinned. A source with no path is one Codex fetches at install. Reads only
/// `version`, `local_version` and `source` of the summary.
pub fn codex_plugin_location(manifest_path: Option<&str>, summary: &CodexPluginSummary) -> PluginSourceLocation {
    let root = manifest_path.map(codex_marketplace_root);
    let version = non_empty(summary.version.clone().or_else(|| summary.local_version.clone()));
    let source_path = json::non_empty(summary.source.path.as_deref());
    let dir = source_path.and_then(|source_path| match &root {
        _ if path::is_absolute(source_path) => Some(path::resolve(&[source_path])),
        Some(root) => Some(path::resolve(&[root, source_path])),
        None => None,
    });
    let source = match dir {
        Some(dir) => PluginSource::Local { dir },
        None => {
            let url = summary.source.url.as_deref();
            let shown = [Some(summary.source.type_.as_str()), url.or(source_path)];
            let description = shown.into_iter().filter_map(json::non_empty).collect::<Vec<_>>().join(" ");
            PluginSource::Remote { description, fetch: json::non_empty(url).map(|url| PluginFetchSource { url: url.to_owned(), ..Default::default() }) }
        }
    };
    PluginSourceLocation { marketplace_dir: root, version, source }
}

/// The checkout a marketplace manifest belongs to: `<root>/.agents/plugins/marketplace.json` → `<root>`;
/// `<root>/.claude-plugin/marketplace.json` → `<root>`; another `.json` file → its directory; a directory → itself.
pub fn codex_marketplace_root(manifest_path: &str) -> String {
    let path = path::resolve(&[manifest_path]);
    let sep = path::SEP;
    for suffix in [format!("{sep}.agents{sep}plugins{sep}marketplace.json"), format!("{sep}.claude-plugin{sep}marketplace.json")] {
        if let Some(root) = path.strip_suffix(&suffix) {
            return if root.is_empty() { sep.to_string() } else { root.to_owned() };
        }
    }
    if path.ends_with(".json") { path::dirname(&path) } else { path }
}

/// `name`, or the first free `name-<n>` among `[mcp_servers]` (`create_mcp`'s keep-both).
fn codex_mcp_keep_both_name(servers: &Map<String, Value>, name: &str, also_taken: &IndexSet<String>) -> String {
    let taken = |candidate: &str| servers.contains_key(candidate) || also_taken.contains(candidate);
    if taken(name) { unique_name(name, taken) } else { name.to_owned() }
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
#[path = "mod_test.rs"]
mod mod_test;
