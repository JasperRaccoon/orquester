//! Port of apps/daemon/src/agent-profile/adapters/codex/codex-config-client.ts
//!
//! Agent profile: a short-lived `codex app-server` for Codex's own config API (spec §4.1, §4.6 Codex).
//!
//! The chat adapter's transport is reused as it is: `spawn_provider_child` (own process group, SIGTERM then SIGKILL), `CodexPeer`
//! and `with_deadline`, with the same `initialize` / `initialized` handshake. What is different here is the lifecycle:
//!
//! - spawned on demand by the first call, with `CODEX_HOME` = the daemon user's own Codex home and `HOME` = the daemon user's home,
//!   in an env built by `build_agent_cli_env` (never a spread of the daemon's env);
//! - reused while calls are pending, and closed after `CODEX_CONFIG_IDLE_MS` without one;
//! - every call under a deadline (`CODEX_CONFIG_CALL_TIMEOUT_MS`; plugin installs pass a longer one); a call that misses it kills the
//!   child, so the next call starts a fresh one rather than queueing behind a wedged server.
//!
//! Errors: an error the server ANSWERS is the protocol's `CodexRpcError` (the adapter maps it, [`to_profile_error`]); a spawn failure,
//! a dead child or a deadline is a 502 `AGENT_CLI_FAILED` with the redacted stderr tail. Nothing the server writes is logged verbatim.
//!
//! The request and result types are the subset of the app-server's v2 protocol this module calls, checked against the installed
//! 0.155.1 binary. TS only casts the results, so they are read tolerantly: a missing field is its default.
use indexmap::IndexMap;
use orq_agent_profile_infra_2::agent_profile::infra::RedactCliOutputOptions;
use rt::json::{self, Map, Value};
use rt::{Error, Promise, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::rc::{Rc, Weak};

/// Close the app-server after this long with no call pending.
const CODEX_CONFIG_IDLE_MS: i64 = 30_000;
/// Default per-call deadline (the `initialize` handshake included).
const CODEX_CONFIG_CALL_TIMEOUT_MS: i64 = 10_000;
/// `plugin/install` clones and materializes a plugin: a longer deadline.
pub const CODEX_PLUGIN_INSTALL_TIMEOUT_MS: i64 = 120_000;
/// Bytes of stderr kept for an error message.
const STDERR_TAIL_BYTES: usize = 4096;

// --- Protocol subset (v2) ---

/// Any JSON value.
pub type JsonValue = Value;

/// `ConfigLayerSource`, reduced to what the adapter reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigLayerSource {
    /// `user`, `project`, `system`, …
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigLayer {
    pub name: CodexConfigLayerSource,
    pub version: String,
    pub config: JsonValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigReadParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_layers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigReadResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub config: Map<String, Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub origins: Map<String, Value>,
    pub layers: Option<Vec<CodexConfigLayer>>,
}

rt::string_enum! {
    pub enum CodexMergeStrategy { Replace = "replace", Upsert = "upsert" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexConfigEdit {
    /// Dot-separated; a segment with other characters is double-quoted (`hooks.state."/x/hooks.json:stop:0:0"`). See [`key_path`].
    pub key_path: String,
    /// `null` deletes the key.
    pub value: JsonValue,
    pub merge_strategy: CodexMergeStrategy,
}
impl CodexConfigEdit {
    /// Set the key to `value` with the `replace` strategy.
    pub fn replace(key_path: impl Into<String>, value: impl Into<JsonValue>) -> Self {
        Self { key_path: key_path.into(), value: value.into(), merge_strategy: CodexMergeStrategy::Replace }
    }
    /// Delete the key.
    pub fn delete(key_path: impl Into<String>) -> Self {
        Self::replace(key_path, Value::Null)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigBatchWriteParams {
    pub edits: Vec<CodexConfigEdit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// The user layer's `version` from `config/read`; a mismatch answers `configVersionConflict`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reload_user_config: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigWriteResult {
    /// `ok` or `okOverridden`.
    pub status: String,
    pub version: String,
    pub file_path: String,
    pub overridden_metadata: Value,
}

rt::string_enum! {
    /// `~/.agents/skills` skills are `user` too; `.system` skills are `system`.
    pub enum CodexSkillScope { User = "user", Repo = "repo", System = "system", Admin = "admin", ..Other }
}
impl Default for CodexSkillScope {
    fn default() -> Self {
        Self::User
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexSkillMetadata {
    pub name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    /// The REALPATH of the skill's `SKILL.md` (a symlinked skill directory is reported resolved).
    pub path: String,
    pub scope: CodexSkillScope,
    /// `None` when the server left it out (TS reads it with `??`).
    pub enabled: Option<bool>,
    pub plugin_id: Option<String>,
}

/// A file one of the `*/list` calls could not load.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexListError {
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexSkillsListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_reload: Option<bool>,
}

/// One cwd's answer in [`CodexSkillsListResult`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexSkillsListEntry {
    pub cwd: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub skills: Vec<CodexSkillMetadata>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub errors: Vec<CodexListError>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexSkillsListResult {
    pub data: Vec<CodexSkillsListEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexSkillsConfigWriteParams {
    /// Canonicalized to the realpath by Codex; enabling removes the `[[skills.config]]` entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexSkillsConfigWriteResult {
    pub effective_enabled: bool,
}

rt::string_enum! {
    pub enum CodexHookHandlerType { Command = "command", McpTool = "mcpTool", Prompt = "prompt", Agent = "agent", ..Other }
}
impl Default for CodexHookHandlerType {
    fn default() -> Self {
        Self::Command
    }
}

rt::string_enum! {
    pub enum CodexHookTrustStatus { Managed = "managed", Untrusted = "untrusted", Trusted = "trusted", Modified = "modified", ..Other }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexHookMetadata {
    /// `<hooks.json path as Codex opened it>:<event_snake>:<group>:<handler>`.
    pub key: String,
    pub event_name: String,
    pub handler_type: CodexHookHandlerType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub matcher: Option<String>,
    pub timeout_sec: f64,
    pub status_message: Option<String>,
    pub source_path: String,
    pub source: String,
    pub plugin_id: Option<String>,
    /// `None` when the server left it out (TS reads this, the hash and the trust with `??`).
    pub enabled: Option<bool>,
    pub is_managed: bool,
    pub current_hash: Option<String>,
    pub trust_status: Option<CodexHookTrustStatus>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexHooksListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
}

/// One cwd's answer in [`CodexHooksListResult`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexHooksListEntry {
    pub cwd: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub hooks: Vec<CodexHookMetadata>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub warnings: Vec<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub errors: Vec<CodexListError>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexHooksListResult {
    pub data: Vec<CodexHooksListEntry>,
}

/// Where a plugin comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginSource {
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginInterface {
    pub display_name: Option<String>,
    pub short_description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginSummary {
    /// `<plugin>@<marketplace>`.
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub local_version: Option<String>,
    pub installed: bool,
    /// `None` when the server left it out (TS reads it with `??`).
    pub enabled: Option<bool>,
    pub source: CodexPluginSource,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub interface: Option<CodexPluginInterface>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexMarketplaceInterface {
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginMarketplaceEntry {
    pub name: String,
    /// `None` for a remote-only catalog.
    pub path: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub interface: Option<CodexMarketplaceInterface>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub plugins: Vec<CodexPluginSummary>,
}

/// `plugin/list`'s params (`plugin/installed` has no `force_refetch`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_refetch: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginInstalledParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginListResult {
    pub marketplaces: Vec<CodexPluginMarketplaceEntry>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub marketplace_load_errors: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginReadParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_marketplace_name: Option<String>,
    pub plugin_name: String,
}

/// A skill a plugin ships.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginSkill {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// TS `CodexPluginReadResult["plugin"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginDetail {
    pub marketplace_name: String,
    pub marketplace_path: Option<String>,
    pub summary: CodexPluginSummary,
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub skills: Vec<CodexPluginSkill>,
    pub hooks: Vec<Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub mcp_servers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexPluginReadResult {
    pub plugin: CodexPluginDetail,
}

/// `plugin/install`'s params: [`CodexPluginReadParams`]'s shape.
pub type CodexPluginInstallParams = CodexPluginReadParams;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginInstallResult {
    pub auth_policy: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub apps_needing_auth: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginUninstallParams {
    pub plugin_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexMarketplaceAddParams {
    /// `owner/repo`, a git URL, or a local marketplace path.
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sparse_paths: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexMarketplaceAddResult {
    pub marketplace_name: String,
    pub installed_root: String,
    pub already_added: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexMarketplaceRemoveParams {
    pub marketplace_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexMarketplaceRemoveResult {
    pub marketplace_name: String,
    pub installed_root: Option<String>,
}

/// One method of the config API, with its params and result (an entry of TS `CodexConfigMethods`).
pub trait CodexConfigMethodOf {
    const METHOD: CodexConfigMethod;
    type Params: Serialize;
    type Result: DeserializeOwned + Clone + 'static;
}

macro_rules! config_methods {
    ($($variant:ident = $method:literal: $params:ty => $result:ty;)+) => {
        rt::string_enum! {
            /// Every method this module calls.
            pub enum CodexConfigMethod { $($variant = $method),+ }
        }
        /// TS `CodexConfigMethods`: one marker per method, for `client.call::<codex_config_methods::ConfigRead>(…)`.
        pub mod codex_config_methods {
            use super::*;
            $(
                #[doc = concat!("`", $method, "`")]
                #[derive(Clone, Copy, Debug)]
                pub struct $variant;
                impl CodexConfigMethodOf for $variant {
                    const METHOD: CodexConfigMethod = CodexConfigMethod::$variant;
                    type Params = $params;
                    type Result = $result;
                }
            )+
        }
    };
}
config_methods! {
    ConfigRead = "config/read": CodexConfigReadParams => CodexConfigReadResult;
    ConfigBatchWrite = "config/batchWrite": CodexConfigBatchWriteParams => CodexConfigWriteResult;
    SkillsList = "skills/list": CodexSkillsListParams => CodexSkillsListResult;
    SkillsConfigWrite = "skills/config/write": CodexSkillsConfigWriteParams => CodexSkillsConfigWriteResult;
    HooksList = "hooks/list": CodexHooksListParams => CodexHooksListResult;
    PluginList = "plugin/list": CodexPluginListParams => CodexPluginListResult;
    PluginInstalled = "plugin/installed": CodexPluginInstalledParams => CodexPluginListResult;
    PluginRead = "plugin/read": CodexPluginReadParams => CodexPluginReadResult;
    PluginInstall = "plugin/install": CodexPluginInstallParams => CodexPluginInstallResult;
    PluginUninstall = "plugin/uninstall": CodexPluginUninstallParams => Value;
    MarketplaceAdd = "marketplace/add": CodexMarketplaceAddParams => CodexMarketplaceAddResult;
    MarketplaceRemove = "marketplace/remove": CodexMarketplaceRemoveParams => CodexMarketplaceRemoveResult;
}

// --- Client ---

/// One call's options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodexConfigCallOptions {
    /// The call's deadline; default the client's own.
    pub timeout_ms: Option<i64>,
}

/// The app-server as the adapter sees it. Both methods start at once, as a TS call does; the typed `call` is [`CodexConfigClientExt`]'s.
pub trait CodexConfigClient {
    /// `call(method, params, options)` without the types: what a wrapper or a fake implements.
    fn call_raw(&self, method: CodexConfigMethod, params: Value, options: CodexConfigCallOptions) -> Promise<Result<Value>>;

    /// Stops the app-server (if running) and resolves once every child this client stopped is gone. The client can be used again
    /// afterwards.
    fn close(&self) -> Promise<Result<()>>;
}

/// The typed call, on any client: `client.call::<codex_config_methods::ConfigRead>(params, Default::default())`.
pub trait CodexConfigClientExt: CodexConfigClient {
    /// Sends the request now and resolves with its result.
    fn call<M: CodexConfigMethodOf>(&self, params: M::Params, options: CodexConfigCallOptions) -> Promise<Result<M::Result>> {
        let reply = self.call_raw(M::METHOD, json::to_value(&params), options);
        rt::spawn(async move { json::from_value(reply.await?) })
    }
}
impl<C: CodexConfigClient + ?Sized> CodexConfigClientExt for C {}

/// What a [`CodexConfigClientFactory`] is given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexConfigClientOptions {
    /// The `codex` binary as the registry resolved it.
    pub bin: String,
    /// `CODEX_HOME` for the child: the daemon user's own Codex home.
    pub codex_home: String,
    /// `HOME` for the child (and its cwd): the daemon user's home.
    pub home: String,
}

/// The adapter's seam for the client.
pub type CodexConfigClientFactory = Rc<dyn Fn(CodexConfigClientOptions) -> Rc<dyn CodexConfigClient>>;

/// [`CodexAppServerClient`]'s options: [`CodexConfigClientOptions`] and the knobs tests turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexAppServerClientOptions {
    pub bin: String,
    pub codex_home: String,
    pub home: String,
    /// Arguments to `bin`; `["app-server"]` unless a test runs a fake.
    pub args: Option<Vec<String>>,
    pub idle_ms: Option<i64>,
    pub call_timeout_ms: Option<i64>,
    pub kill_grace_ms: Option<i64>,
    /// Added to the child's env (a test's fake reads its knobs from it).
    pub extra_env: Option<IndexMap<String, String>>,
}
impl From<CodexConfigClientOptions> for CodexAppServerClientOptions {
    fn from(options: CodexConfigClientOptions) -> Self {
        Self { bin: options.bin, codex_home: options.codex_home, home: options.home, ..Default::default() }
    }
}

/// The real client: one `codex app-server` child at a time, started by the first call.
pub struct CodexAppServerClient {
    /// The calls, the child's exit and the idle timer outlive a borrow of `self`.
    me: Weak<Self>,
    options: CodexAppServerClientOptions,
    idle_ms: i64,
    call_timeout_ms: i64,
}

impl CodexAppServerClient {
    /// `new CodexAppServerClient(options)`: spawns nothing yet.
    pub fn new(options: CodexAppServerClientOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            idle_ms: options.idle_ms.unwrap_or(CODEX_CONFIG_IDLE_MS),
            call_timeout_ms: options.call_timeout_ms.unwrap_or(CODEX_CONFIG_CALL_TIMEOUT_MS),
            options,
        })
    }
}

impl CodexConfigClient for CodexAppServerClient {
    fn call_raw(&self, method: CodexConfigMethod, params: Value, options: CodexConfigCallOptions) -> Promise<Result<Value>> {
        todo!()
    }

    fn close(&self) -> Promise<Result<()>> {
        todo!()
    }
}

/// The factory the adapter uses by default.
pub fn create_codex_app_server_client(options: CodexConfigClientOptions) -> Rc<dyn CodexConfigClient> {
    CodexAppServerClient::new(options.into())
}

/// Maps an error the app-server answered to the profile's error vocabulary: `configVersionConflict` → 409 `PROFILE_CONFLICT`,
/// `configValidationError` → 400 `INVALID_ITEM` (Codex validates the whole config before writing), any other answer → 502
/// `AGENT_CLI_FAILED`; an error that is no `CodexRpcError` comes back as it is. The message is redacted (`literals`: secret values the
/// caller just sent).
pub fn to_profile_error(method: &str, error: Error, redact: &RedactCliOutputOptions) -> Error {
    todo!()
}

/// `key_path(&["mcp_servers", "jira"])` → `mcp_servers.jira`; `key_path(&["plugins", "a@b", "enabled"])` → `plugins."a@b".enabled`.
pub fn key_path(segments: &[&str]) -> String {
    todo!()
}
