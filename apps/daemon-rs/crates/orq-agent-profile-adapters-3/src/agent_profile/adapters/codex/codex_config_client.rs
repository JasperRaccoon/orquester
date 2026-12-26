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
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::ClientNotificationMethod;
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{
    CodexPeer, CodexPeerHandlers, CodexPeerOptions, CodexRequestRefusal, CodexRpcError, CodexServerRequest,
};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild, SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineExceededError, DeadlineOptions, with_deadline};
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_agent_profile_infra_2::agent_profile::infra::{AgentCliEnvOptions, RedactCliOutputOptions, build_agent_cli_env, redact_cli_output};
use rt::json::{self, Map, Value};
use rt::time::{Timer, set_timeout};
use rt::{Error, Promise, Result, num, str16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

/// Close the app-server after this long with no call pending.
const CODEX_CONFIG_IDLE_MS: i64 = 30_000;
/// Default per-call deadline (the `initialize` handshake included).
const CODEX_CONFIG_CALL_TIMEOUT_MS: i64 = 10_000;
/// `plugin/install` clones and materializes a plugin: a longer deadline.
pub const CODEX_PLUGIN_INSTALL_TIMEOUT_MS: i64 = 120_000;
/// Bytes of stderr kept for an error message.
const STDERR_TAIL_BYTES: i64 = 4096;

// --- Protocol subset (v2) ---
//
// TS casts what the server answers: a field of an odd shape costs only itself here (`lenient`), never the whole answer.

/// Any JSON value.
pub type JsonValue = Value;

/// `ConfigLayerSource`, reduced to what the adapter reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigLayerSource {
    /// `user`, `project`, `system`, …
    #[serde(rename = "type", deserialize_with = "rt::serde_ext::lenient")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub profile: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfigLayer {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: CodexConfigLayerSource,
    /// `None` when the server left it out (TS reads it with `??`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub version: Option<String>,
    pub config: JsonValue,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub version: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub short_description: Option<String>,
    /// The REALPATH of the skill's `SKILL.md` (a symlinked skill directory is reported resolved).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub scope: CodexSkillScope,
    /// `None` when the server left it out (TS reads it with `??`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub enabled: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub plugin_id: Option<String>,
}

/// A file one of the `*/list` calls could not load.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexListError {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub skills: Vec<CodexSkillMetadata>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub errors: Vec<CodexListError>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexSkillsListResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub key: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub event_name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub handler_type: CodexHookHandlerType,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub command: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub matcher: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub timeout_sec: Option<f64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status_message: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub source_path: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub source: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub plugin_id: Option<String>,
    /// `None` when the server left it out (TS reads this, the hash and the trust with `??`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub enabled: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub is_managed: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub current_hash: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub data: Vec<CodexHooksListEntry>,
}

/// Where a plugin comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginSource {
    #[serde(rename = "type", deserialize_with = "rt::serde_ext::lenient")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginInterface {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub display_name: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub short_description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginSummary {
    /// `<plugin>@<marketplace>`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub version: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub local_version: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub installed: bool,
    /// `None` when the server left it out (TS reads it with `??`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub enabled: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub source: CodexPluginSource,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub interface: Option<CodexPluginInterface>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexMarketplaceInterface {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginMarketplaceEntry {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// `None` for a remote-only catalog.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub marketplaces: Vec<CodexPluginMarketplaceEntry>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub marketplace_load_errors: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginReadParams {
    pub plugin_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_marketplace_name: Option<String>,
}

/// A skill a plugin ships.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginSkill {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::lenient")]
    pub path: Option<String>,
}

/// TS `CodexPluginReadResult["plugin"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginDetail {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub marketplace_path: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub summary: CodexPluginSummary,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub skills: Vec<CodexPluginSkill>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub hooks: Vec<Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub mcp_servers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexPluginReadResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub plugin: CodexPluginDetail,
}

/// `plugin/install`'s params: [`CodexPluginReadParams`]'s shape.
pub type CodexPluginInstallParams = CodexPluginReadParams;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexPluginInstallResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub installed_root: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub marketplace_name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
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

/// The last [`STDERR_TAIL_BYTES`] of the child's stderr, by whole chunks (the newest one always stays).
#[derive(Default)]
struct StderrTail {
    chunks: VecDeque<String>,
    /// Can fall below zero, as in TS: bytes that are no UTF-8 are counted out longer than they came in.
    bytes: i64,
}
impl StderrTail {
    fn push(&mut self, chunk: &[u8]) {
        self.chunks.push_back(String::from_utf8_lossy(chunk).into_owned());
        self.bytes += chunk.len() as i64;
        while self.bytes > STDERR_TAIL_BYTES && self.chunks.len() > 1 {
            let Some(dropped) = self.chunks.pop_front() else { return };
            self.bytes -= dropped.len() as i64;
        }
    }
    fn text(&self) -> String {
        self.chunks.iter().map(String::as_str).collect()
    }
}

/// The app-server child calls go to.
struct Running {
    child: Rc<ProviderChild>,
    peer: Rc<CodexPeer>,
    /// The handshake.
    ready: Promise<Result<()>>,
    stderr: Rc<RefCell<StderrTail>>,
}

/// The config API raises no server→client requests; any that arrive are refused. Notifications and the rest are ignored.
struct ConfigPeerHandlers;
#[async_trait(?Send)]
impl CodexPeerHandlers for ConfigPeerHandlers {
    async fn on_request(&self, request: CodexServerRequest) -> Result<Value> {
        Err(CodexRequestRefusal::method_not_found(request.method.as_str()).into())
    }
    fn on_notification(&self, _method: &str, _params: Option<&Value>) -> Result<()> {
        Ok(())
    }
    fn on_unknown_frame(&self, _frame: &Value, _reason: &str) {}
    fn on_malformed_line(&self, _line: &str, _error: &Error) {}
}

/// The real client: one `codex app-server` child at a time, started by the first call.
pub struct CodexAppServerClient {
    /// The calls, the child's exit and the idle timer outlive a borrow of `self`.
    me: Weak<Self>,
    options: CodexAppServerClientOptions,
    idle_ms: i64,
    call_timeout_ms: i64,
    running: RefCell<Option<Rc<Running>>>,
    /// Kills in flight (idle close, a missed deadline, `close`), until each child is gone.
    stopping: RefCell<Vec<Promise<ChildExitReason>>>,
    pending: Cell<usize>,
    idle_handle: RefCell<Option<Timer>>,
}

impl CodexAppServerClient {
    /// `new CodexAppServerClient(options)`: spawns nothing yet.
    pub fn new(options: CodexAppServerClientOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            idle_ms: options.idle_ms.unwrap_or(CODEX_CONFIG_IDLE_MS),
            call_timeout_ms: options.call_timeout_ms.unwrap_or(CODEX_CONFIG_CALL_TIMEOUT_MS),
            options,
            running: RefCell::default(),
            stopping: RefCell::default(),
            pending: Cell::default(),
            idle_handle: RefCell::default(),
        })
    }

    /// Sends the request once the handshake is done, both within the deadline; missing it stops the child.
    fn run(self: &Rc<Self>, current: Rc<Running>, method: CodexConfigMethod, params: Value, timeout_ms: i64) -> Promise<Result<Value>> {
        let (me, late) = (self.clone(), current.clone());
        let options = DeadlineOptions::new(format!("codex app-server {method}"), timeout_ms)
            .on_timeout(move || me.stop(&late, &format!("{method} timed out")));
        let work = async move {
            current.ready.clone().await?;
            current.peer.request_raw(method.as_str(), Some(params)).await
        };
        with_deadline(work, options)
    }

    fn is_current(&self, running: &Rc<Running>) -> bool {
        self.running.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, running))
    }

    fn ensure_running(self: &Rc<Self>) -> Result<Rc<Running>> {
        if let Some(running) = &*self.running.borrow() {
            return Ok(running.clone());
        }
        let options = &self.options;
        let mut extra = options.extra_env.clone().unwrap_or_default();
        extra.insert("CODEX_HOME".to_owned(), options.codex_home.clone());
        let mut process_env = rt::env::all();
        process_env.insert("HOME".to_owned(), options.home.clone());
        let env = build_agent_cli_env(AgentCliEnvOptions { bin: Some(&options.bin), extra: Some(&extra) }, Some(&process_env))?;
        let child = spawn_provider_child(SpawnProviderChildOptions {
            command: options.bin.clone(),
            args: options.args.clone().unwrap_or_else(|| vec!["app-server".to_owned()]),
            env,
            cwd: options.home.clone(),
            kill_grace_ms: options.kill_grace_ms,
        })?;
        let stderr = Rc::new(RefCell::new(StderrTail::default()));
        let tail = stderr.clone();
        child.stderr.on_data(move |chunk| tail.borrow_mut().push(chunk));
        let peer = CodexPeer::new(CodexPeerOptions {
            stdin: child.stdin.clone(),
            stdout: child.stdout.clone(),
            handlers: Rc::new(ConfigPeerHandlers),
            on_frame: None,
        });
        let shaking = peer.clone();
        let ready = rt::spawn(async move {
            let params = json!({
                "clientInfo": { "name": "orquester", "title": "Orquester", "version": "1" },
                "capabilities": { "experimentalApi": false, "requestAttestation": false },
            });
            shaking.request_raw("initialize", Some(params)).await?;
            // `initialized` takes no params; the server rejects an explicit null.
            shaking.notify(ClientNotificationMethod::Initialized, None);
            Ok(())
        });
        let running = Rc::new(Running { child, peer, ready, stderr });
        let (me, ended) = (self.clone(), running.clone());
        rt::spawn(async move {
            let detail = match ended.child.exited.clone().await {
                ChildExitReason::SpawnError { error } => error.message().to_owned(),
                ChildExitReason::Signal { signal } => format!("killed by {signal}"),
                ChildExitReason::Exit { code } => format!("exited with code {code}"),
            };
            ended.peer.close(&detail);
            if me.is_current(&ended) {
                me.running.replace(None);
                me.cancel_idle();
            }
        })
        .detach();
        self.running.replace(Some(running.clone()));
        Ok(running)
    }

    fn stop(self: &Rc<Self>, running: &Rc<Running>, reason: &str) {
        running.peer.close(reason);
        if self.is_current(running) {
            self.running.replace(None);
        }
        let gone = running.child.kill();
        self.stopping.borrow_mut().push(gone.clone());
        let me = self.clone();
        rt::spawn(async move {
            gone.clone().await;
            me.stopping.borrow_mut().retain(|other| !other.ptr_eq(&gone));
        })
        .detach();
    }

    fn arm_idle(self: &Rc<Self>) {
        self.cancel_idle();
        let me = self.clone();
        let timer = set_timeout(self.idle_ms, move || {
            me.idle_handle.replace(None);
            let running = me.running.borrow().clone();
            if let Some(running) = running.filter(|_| me.pending.get() == 0) {
                me.stop(&running, "idle");
            }
        });
        self.idle_handle.replace(Some(timer));
    }

    fn cancel_idle(&self) {
        if let Some(timer) = self.idle_handle.take() {
            timer.clear();
        }
    }

    /// A server answer passes through; anything else becomes a redacted `AGENT_CLI_FAILED`.
    fn describe_failure(&self, method: CodexConfigMethod, error: Error, stderr: &str) -> Error {
        if error.is::<CodexRpcError>() || error.is::<AgentProfileError>() {
            return error;
        }
        let lines: Vec<&str> = str16::trim(stderr).split('\n').collect();
        let tail = lines[lines.len().saturating_sub(5)..].join("\n");
        let base = match error.downcast_ref::<DeadlineExceededError>() {
            Some(late) => format!("timed out after {} s", num::to_string(num::round(late.timeout_ms as f64 / 100.0) / 10.0)),
            None => error.message().to_owned(),
        };
        let text = if tail.is_empty() { base } else { format!("{base}: {tail}") };
        let detail = redact_cli_output(&text, &RedactCliOutputOptions { home_dirs: Some(vec![self.options.home.clone()]), ..Default::default() });
        profile_errors::cli_failed(&format!("codex app-server {method}"), &str16::slice(str16::trim(&detail), 0, 2000)).into()
    }
}

impl CodexConfigClient for CodexAppServerClient {
    fn call_raw(&self, method: CodexConfigMethod, params: Value, options: CodexConfigCallOptions) -> Promise<Result<Value>> {
        // `self` is only ever built inside its `Rc`.
        let Some(me) = self.me.upgrade() else { return Promise::resolved(Err(Error::new("The Codex app-server client is gone."))) };
        rt::spawn(async move {
            me.cancel_idle();
            me.pending.set(me.pending.get() + 1);
            let timeout_ms = options.timeout_ms.unwrap_or(me.call_timeout_ms);
            let mut running = None;
            let answered = match me.ensure_running() {
                Err(error) => Err(error),
                Ok(current) => {
                    running = Some(current.clone());
                    me.run(current, method, params, timeout_ms).await
                }
            };
            let answered = answered.map_err(|error| {
                let stderr = running.as_ref().map(|running| running.stderr.borrow().text()).unwrap_or_default();
                me.describe_failure(method, error, &stderr)
            });
            me.pending.set(me.pending.get() - 1);
            if me.pending.get() == 0 && me.running.borrow().is_some() {
                me.arm_idle();
            }
            answered
        })
    }

    fn close(&self) -> Promise<Result<()>> {
        let Some(me) = self.me.upgrade() else { return Promise::resolved(Ok(())) };
        rt::spawn(async move {
            me.cancel_idle();
            let running = me.running.borrow().clone();
            if let Some(running) = running {
                me.stop(&running, "closed");
            }
            let stopping = me.stopping.borrow().clone();
            for gone in stopping {
                gone.await;
            }
            Ok(())
        })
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
    let Some(answer) = error.downcast_ref::<CodexRpcError>() else { return error };
    let code = config_write_error_code(answer);
    let message = redact_cli_output(&answer.provider_message, redact);
    let message = str16::trim(&message);
    match code {
        Some("configVersionConflict") => profile_errors::conflict(),
        Some("configValidationError") => profile_errors::invalid_item(format!("Codex refused the change: {message}")),
        _ => profile_errors::cli_failed(&format!("codex app-server {method}"), &str16::slice(message, 0, 2000)),
    }
    .into()
}

/// `error.data.config_write_error_code` of a `config/*` write refusal, when there is one.
fn config_write_error_code(error: &CodexRpcError) -> Option<&str> {
    json::get_str(error.data.as_ref()?, &["config_write_error_code"])
}

/// A config key path segment: bare when it can be, else a TOML basic string.
fn key_segment(segment: &str) -> String {
    if rt::re!(r"^[A-Za-z0-9_-]+$").test(segment) {
        return segment.to_owned();
    }
    format!("\"{}\"", segment.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `key_path(&["mcp_servers", "jira"])` → `mcp_servers.jira`; `key_path(&["plugins", "a@b", "enabled"])` → `plugins."a@b".enabled`.
pub fn key_path(segments: &[&str]) -> String {
    segments.iter().map(|segment| key_segment(segment)).collect::<Vec<_>>().join(".")
}

#[cfg(test)]
#[path = "codex_config_client_test.rs"]
mod codex_config_client_test;
