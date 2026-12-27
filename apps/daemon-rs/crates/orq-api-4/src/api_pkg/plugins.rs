//! Port of packages/api/src/plugins.ts
//!
//! Built-in plugins listed in Settings → Plugins.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// "Better TS Typecheck".
pub const TS_RUST_PLUGIN_ID: &str = "ts-rust";
/// The Excalidraw whiteboard.
pub const EXCALIDRAW_PLUGIN_ID: &str = "excalidraw";
/// "Secret files" (contracts in `secret_files`).
pub const SECRET_FILES_PLUGIN_ID: &str = "secret-files";
/// "Ephemeral AI VMs" (contracts in `boxes`).
pub const EPHEMERAL_VMS_PLUGIN_ID: &str = "ephemeral-vms";
/// "Knowledge Graph" (contracts in `knowledge`).
pub const KNOWLEDGE_GRAPH_PLUGIN_ID: &str = "knowledge-graph";

rt::string_enum! {
    /// A built-in plugin's id: one of the `…_PLUGIN_ID` constants.
    pub enum PluginId {
        TsRust = "ts-rust",
        Excalidraw = "excalidraw",
        SecretFiles = "secret-files",
        EphemeralVms = "ephemeral-vms",
        KnowledgeGraph = "knowledge-graph",
        /// `DEVICES_PLUGIN_ID` (contracts in `devices`).
        Devices = "devices",
        /// `GPT_IMAGE_PLUGIN_ID` (contracts in `gpt_image`).
        GptImage = "gpt-image",
    }
}
/// Every [`PluginId`], in display order.
pub const PLUGIN_IDS: &[PluginId] = PluginId::ALL;

/// Whether an unknown value is a [`PluginId`] ([`PluginId::from_name`] gives it).
pub fn is_plugin_id(value: &Value) -> bool {
    value.as_str().and_then(PluginId::from_name).is_some()
}

rt::string_enum! {
    /// Whether the daemon's OS/CPU has a build of the plugin's tool.
    pub enum PluginPlatformSupport { Supported = "supported", Unsupported = "unsupported" }
}

rt::string_enum! {
    /// The plugin's background job, if one is running.
    pub enum PluginJobState { Idle = "idle", Checking = "checking", Installing = "installing" }
}

/// Where a plugin's tool comes from.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSource {
    pub label: String,
    pub url: String,
}

rt::string_enum! {
    /// Which native TypeScript 7 port "Better TS Typecheck" runs in place of `tsc`: tsrs (oxc-project/tsrs) or tsc-rs
    /// (pingdotgg/ts-rust). One is active at a time.
    pub enum TsCheckerEngine { Tsrs = "tsrs", TscRs = "tsc-rs" }
}
/// Every [`TsCheckerEngine`].
pub const TS_CHECKER_ENGINES: &[TsCheckerEngine] = TsCheckerEngine::ALL;

/// Whether an unknown value is a [`TsCheckerEngine`] ([`TsCheckerEngine::from_name`] gives it).
pub fn is_ts_checker_engine(value: &Value) -> bool {
    value.as_str().and_then(TsCheckerEngine::from_name).is_some()
}

/// One engine the plugin can run, and whether the daemon's OS/CPU has a build of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginEngineInfo {
    pub id: TsCheckerEngine,
    pub label: String,
    pub description: String,
    pub source: PluginSource,
    pub platform: PluginPlatformSupport,
}

/// An installed version of a plugin's tool.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginInstalledVersionInfo {
    pub version: String,
    pub integrity: String,
    pub installed_at: String,
}

/// The last failed check or install.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginLastErrorInfo {
    pub at: String,
    pub step: String,
    pub message: String,
}

rt::string_enum! {
    /// Where a plugin is turned on. Every built-in plugin is `global`: on or off once for the whole server (`enabled`).
    /// `workspace` is what older daemons sent for tsc-rs, when it was turned on per workspace.
    pub enum PluginScope { Workspace = "workspace", Global = "global" }
}

/// One plugin as Settings lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub id: PluginId,
    pub name: String,
    pub description: String,
    pub source: PluginSource,
    pub provider: String,
    pub scope: PluginScope,
    /// Whether the daemon downloads the plugin and keeps it up to date. When false the plugin ships with the app: `current`,
    /// `previous`, `skipped_version`, `last_check_at` and `last_error` stay null, `job` stays idle, and the version routes refuse
    /// it.
    pub updates: bool,
    /// For a plugin with engines: supported when any engine has a build here.
    pub platform: PluginPlatformSupport,
    /// On for the whole server.
    pub enabled: bool,
    /// Always empty. Kept only so clients from before plugins were global still parse the record (they require the array).
    #[serde(default)]
    pub enabled_workspaces: Vec<String>,
    pub current: Option<PluginInstalledVersionInfo>,
    pub previous: Option<PluginInstalledVersionInfo>,
    pub skipped_version: Option<String>,
    pub last_check_at: Option<String>,
    pub last_error: Option<PluginLastErrorInfo>,
    pub job: PluginJobState,
    /// ts-rust only: the engine in use. `current`, `previous`, `skipped_version`, `last_check_at`, `last_error` and `source` are this
    /// engine's. Absent from daemons from before the engine choice (they ran tsc-rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<TsCheckerEngine>,
    /// ts-rust only: the engines to choose from, in display order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engines: Option<Vec<PluginEngineInfo>>,
    /// boxes: plugins with per-session tooling only: how its install stands in each box it was provisioned to since the daemon
    /// started (Ephemeral AI VMs spec §10; the Status section shows a line for a box whose install failed). Absent when no box has
    /// one, and from daemons without boxes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boxes: Option<Vec<PluginBoxToolingStatus>>,
}

rt::string_enum! {
    /// boxes: a plugin's tooling in one box.
    pub enum PluginBoxToolingState {
        /// Being installed or updated in the box now.
        Installing = "installing",
        /// Installed and smoke-tested; new sessions in the box use it.
        Ready = "ready",
        /// The plugin is off; the box was told, and its sessions run the real tools.
        Off = "off",
        /// The plugin has no build for the box's OS/CPU.
        Unsupported = "unsupported",
        /// The last install failed (`message` names the step); the box keeps what it had.
        Failed = "failed",
    }
}

/// boxes: how a plugin's tooling stands in one box.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginBoxToolingStatus {
    pub box_id: String,
    pub state: PluginBoxToolingState,
    /// One line: what is installed ("tsrs 0.16.0"), or what failed and at which step.
    pub message: Option<String>,
    pub updated_at: String,
}

/// GET [`plugin_routes::LIST`], and the [`PLUGINS_CHANGED_EVENT`] payload.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginsResponse {
    pub plugins: Vec<PluginInfo>,
}

/// Body for PUT `/api/plugins/:id`: at least one field. `engine` is for ts-rust only, and must have a build on the daemon's
/// platform.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetPluginEnabledRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<TsCheckerEngine>,
}

/// TS `pluginRoutes`.
pub mod plugin_routes {
    pub const LIST: &str = "/api/plugins";
    /// One plugin (the id percent-encoded).
    pub fn plugin(id: &str) -> String {
        format!("/api/plugins/{}", rt::uri::encode_uri_component(id))
    }
    pub fn check(id: &str) -> String {
        format!("{}/check", plugin(id))
    }
    pub fn rollback(id: &str) -> String {
        format!("{}/rollback", plugin(id))
    }
    pub fn downloads(id: &str) -> String {
        format!("{}/downloads", plugin(id))
    }
}

/// The `/events` channel plugin state changes go out on. The payload is a [`PluginsResponse`].
pub const PLUGINS_CHANNEL: &str = "plugins";
pub const PLUGINS_CHANGED_EVENT: &str = "plugins.changed";
