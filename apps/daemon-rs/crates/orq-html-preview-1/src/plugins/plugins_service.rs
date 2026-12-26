//! Port of apps/daemon/src/plugins/plugins-service.ts
//!
//! The built-in plugins behind Settings → Plugins (spec §3.3, §4.3–4.4, §5). Both are turned on once for the whole server (`enabled`). "Better TS
//! Typecheck" is one engine (tsrs or tsc-rs, native ports of TypeScript 7) installed and kept up to date under `<appdir>/daemon/plugins/ts-rust/`, and
//! redirected to from every `tsc` an Orquester session runs inside a workspace while the plugin is on. "Excalidraw Whiteboard" ships with the app: its
//! state is only `enabled`, which the clients read to offer the whiteboard tab; it has no jobs.
//!
//! - **plugins.json** is the durable state. Every change is a read-modify-write of the file in one serialized queue, so the file on disk always wins over a
//!   stale copy in memory, and memory changes only after the write landed. A file that does not read or parse is never written over: every operation
//!   fails with `PLUGINS_UNREADABLE` (the preload then runs the real tsc).
//! - **The active engine** is the one plugins.json names (`engine`) when it has a build here, else the platform's default: tsrs where it has one, else
//!   tsc-rs. Checks, installs, rollback, the skip and the last error are the active engine's; tsc-rs's live in the record's own fields (as older builds
//!   wrote them), tsrs's under `tsrs`. Switching engine installs the new one (while on) when it has nothing usable; the other keeps its versions.
//! - **Jobs** (update checks and installs, rollback, removing downloads) run one at a time on the plugin's job queue. A check already queued is not queued
//!   again. Checks run at start, hourly, on demand, and when the plugin is turned on with nothing installed yet; scheduled ones only while it is on.
//! - **The preload** (`preload.cjs`) is rewritten at start and whenever the workspaces dir moves, while the plugin is on or once one exists. It is never
//!   deleted: running sessions reference it through NODE_OPTIONS. New sessions load it while the plugin is on and the write succeeded
//!   (`set_session_node_preload`).
//!
//! An older build turned tsc-rs on per workspace (`enabledWorkspaces`). A record with that list non-empty and no `enabled` is turned on at start; the list
//! is left in the file for those builds until the plugin is turned off.
//!
//! `events` emits TS's `"changed"` with the whole [`PluginsResponse`] after every state or job change, in order.
//!
//! Boxes (Ephemeral AI VMs spec §10): the box tooling provisioner reads ts-rust's state through `ts_rust_tooling_state` and reports each box's install back
//! (`set_box_tooling_status_source`, `box_tooling_changed`) as `PluginInfo::boxes`.
//!
//! Every plugin the daemon downloads (`updates: true`) has a [`PluginUpdater`] and its own job lane: checks, installs, rollback and removing downloads run
//! one at a time per plugin, with the job state, the last error and the hourly check its own. "Knowledge Graph" (knowledge/install) is the second one: uv, a
//! pinned myKG venv and an embedding model under its runtime dir. Its settings live on its record (`settings`; `plugin_settings` /
//! `update_plugin_settings`).
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_checkpoints_1::plugins::ts_rust::box_tooling::{TsRustToolingSource, TsRustToolingState};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{HostLibc, TsRustInstallerDeps};
use orq_agent_host_checkpoints_1::plugins::ts_rust::preload::TsRustPreloadOptions;
use orq_agent_host_checkpoints_1::plugins::updater::PluginUpdater;
use orq_api_5::api_pkg::{PluginBoxToolingStatus, PluginId, PluginInfo, PluginsResponse, SetPluginEnabledRequest};
use orq_config_3::config_pkg::PluginsConfig;
use orq_knowledge_linking_1::knowledge::install::runtime::KnowledgeRuntimePlugins;
use orq_root_3::broadcaster::EventPublisher;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::{Env, LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

pub use orq_agent_host_checkpoints_1::plugins::errors::{PluginsError, PluginsErrorCode};

/// How often a scheduled update check runs while the plugin is on.
pub const PLUGIN_CHECK_INTERVAL_MS: i64 = 60 * 60_000;

/// `(file, value)`: atomic JSON write (the daemon's `write_json_file`).
pub type WritePluginsJson = Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, Result<()>>>;
/// `(path, options)`: `write_ts_rust_preload`.
pub type WritePreload = Rc<dyn Fn(String, TsRustPreloadOptions) -> LocalBoxFuture<'static, Result<()>>>;
/// Each plugin's install status per box ([`PluginsService::set_box_tooling_status_source`]).
pub type BoxToolingStatusSource = Rc<dyn Fn(PluginId) -> Vec<PluginBoxToolingStatus>>;

/// What [`PluginsService::new`] takes.
#[derive(Clone)]
pub struct PluginsServiceOptions {
    /// The appdir base; plugins.json and the plugin dirs come from the `config_pkg` helpers.
    pub base_dir: String,
    /// A getter: PUT /api/config/daemon can move it at runtime (then call `workspaces_changed`).
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub write_json: WritePluginsJson,
    /// Registry, download, smoke-test runner and clock; the real ones by default.
    pub installer: Option<TsRustInstallerDeps>,
    /// The daemon's env, which the smoke test runs with (minus `ORQUESTER_*`).
    pub env: Option<Env>,
    /// Node's names; the host's by default.
    pub platform: Option<String>,
    pub arch: Option<String>,
    /// A Linux host's C library (picks tsrs's build); detected by default.
    pub libc: Option<HostLibc>,
    pub write_preload: Option<WritePreload>,
    /// `set_session_node_preload` by default.
    pub set_session_preload: Option<Rc<dyn Fn(Option<&str>)>>,
    /// "Knowledge Graph"'s updater (uv, the myKG venv, the embedding model); by default `create_knowledge_graph_updater` over the real network for this
    /// host.
    pub knowledge_graph: Option<Rc<dyn PluginUpdater>>,
    /// `console` by default; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}
impl PluginsServiceOptions {
    /// The daemon's own: every default.
    pub fn new(base_dir: impl Into<String>, workspaces_dir: Rc<dyn Fn() -> String>, write_json: WritePluginsJson) -> Self {
        Self {
            base_dir: base_dir.into(),
            workspaces_dir,
            write_json,
            installer: None,
            env: None,
            platform: None,
            arch: None,
            libc: None,
            write_preload: None,
            set_session_preload: None,
            knowledge_graph: None,
            logger: None,
        }
    }
}

/// `Pick<PluginsService, "isEnabled" | "pluginSettings" | "updatePluginSettings"> & { events }`: what a service that keeps its settings in its plugin's
/// record needs (GPT Image, Knowledge Graph's settings). [`PluginsService`] implements it.
#[async_trait(?Send)]
pub trait PluginSettingsHost {
    /// [`PluginsService::is_enabled`].
    fn is_enabled(&self, id: PluginId) -> bool;
    /// [`PluginsService::plugin_settings`].
    fn plugin_settings(&self, id: PluginId) -> Option<Value>;
    /// [`PluginsService::update_plugin_settings`].
    async fn update_plugin_settings(&self, id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value>;
    /// `events.on("changed", listener)`, the payload left out. `off()` on the answer is `events.off`.
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// The plugins service. Its jobs, file writes and refreshes run to their end whoever awaits them; so must a call that changes state (give one that is not
/// awaited to its end to `rt::spawn`).
pub struct PluginsService {
    /// TS's `"changed"`.
    pub events: Emitter<PluginsResponse>,
    /// For the queued work that outlives a call.
    me: Weak<Self>,
    options: PluginsServiceOptions,
    /// The last plugins.json read or written; `None` until the first good read. Replaced, never mutated, so a view keeps the one it was asked for.
    config: RefCell<Option<Rc<PluginsConfig>>>,
    /// Why the last read failed; set until a read succeeds again.
    read_error: RefCell<Option<String>>,
    /// boxes: each plugin's install status per box, from the box tooling provisioner.
    box_tooling_status: RefCell<Option<BoxToolingStatusSource>>,
}

impl PluginsService {
    /// Fails only when an updater and the catalog disagree on which plugins are downloaded.
    pub fn new(options: PluginsServiceOptions) -> Result<Rc<Self>> {
        todo!()
    }

    /// Empty the staging dir, read plugins.json (turning a per-workspace record on), write the preload, and queue the start-up check. Never fails: a bad
    /// plugins.json is reported by the routes.
    pub async fn start(&self) {
        todo!()
    }

    /// Stop the timer, cancel the running jobs, and let queued file writes land.
    pub async fn stop(&self) {
        todo!()
    }

    /// The workspaces dir moved, or a workspace under it came or went: rewrite the preload when the root it has baked in is no longer the configured one.
    /// Only a root move changes anything; the plugin is on for every workspace.
    pub fn workspaces_changed(&self) -> Promise<()> {
        todo!()
    }

    /// Every queued job, state refresh and change event has run (for tests and shutdown).
    pub async fn settled(&self) {
        todo!()
    }

    /// Every built-in plugin.
    pub async fn list(&self) -> Result<PluginsResponse> {
        todo!()
    }

    /// One plugin.
    pub async fn get(&self, id: PluginId) -> Result<PluginInfo> {
        todo!()
    }

    /// Whether `id` is on, from the last good read of plugins.json (false before one, or while the file does not read). For services that gate on a plugin.
    pub fn is_enabled(&self, id: PluginId) -> bool {
        todo!()
    }

    /// The record's `settings` value as stored (unvalidated; the plugin reads it), or `None`.
    pub fn plugin_settings(&self, id: PluginId) -> Option<Value> {
        todo!()
    }

    /// Merge `patch` into the record's `settings` object (a `None` key is removed; keys the patch does not name, including ones another build wrote, are
    /// kept). Written through the file queue; broadcasts the plugins. Answers the stored settings.
    pub async fn update_plugin_settings(&self, id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value> {
        todo!()
    }

    /// Turn a plugin on or off for the whole server, and/or choose ts-rust's engine. Turning ts-rust on is refused where no engine has a build, and choosing
    /// an engine where it has none; while on, an active engine with nothing usable installed gets its install queued, and new sessions follow at once.
    /// Turning a plugin off drops an older build's per-workspace list too, so no build reads it as on.
    pub async fn update(&self, id: PluginId, change: SetPluginEnabledRequest) -> Result<PluginInfo> {
        todo!()
    }

    /// `POST /check`: queue a check now, whether or not the plugin is on.
    pub async fn check_now(&self, id: PluginId) -> Result<()> {
        todo!()
    }

    /// The active engine: swap current and previous, and skip the version rolled back from until the registry's latest moves past it. Prunes nothing.
    pub async fn rollback(&self, id: PluginId) -> Result<PluginInfo> {
        todo!()
    }

    /// Delete every downloaded version (ts-rust: of every engine). Refused while the plugin is on.
    pub async fn remove_downloads(&self, id: PluginId) -> Result<PluginInfo> {
        todo!()
    }

    // Boxes (Ephemeral AI VMs spec §10)

    /// ts-rust's state as the box tooling needs it: on or off, the engine plugins.json names, and the host's current version of each engine. `None` while
    /// plugins.json does not read.
    pub fn ts_rust_tooling_state(&self) -> Option<TsRustToolingState> {
        todo!()
    }

    /// Where `PluginInfo::boxes` comes from: the box tooling provisioner's statuses (`None`: none).
    pub fn set_box_tooling_status_source(&self, source: Option<BoxToolingStatusSource>) {
        *self.box_tooling_status.borrow_mut() = source;
    }

    /// A box's tooling status changed: publish the plugins again.
    pub fn box_tooling_changed(&self) {
        todo!()
    }
}

#[async_trait(?Send)]
impl PluginSettingsHost for PluginsService {
    fn is_enabled(&self, id: PluginId) -> bool {
        PluginsService::is_enabled(self, id)
    }
    fn plugin_settings(&self, id: PluginId) -> Option<Value> {
        PluginsService::plugin_settings(self, id)
    }
    async fn update_plugin_settings(&self, id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value> {
        PluginsService::update_plugin_settings(self, id, patch).await
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |_| listener())
    }
}
#[async_trait(?Send)]
impl KnowledgeRuntimePlugins for PluginsService {
    async fn get(&self, id: PluginId) -> Result<PluginInfo> {
        PluginsService::get(self, id).await
    }
    fn on_changed(&self, listener: Rc<dyn Fn(&PluginsResponse)>) -> Subscription {
        self.events.on(move |response| listener(response))
    }
}
impl TsRustToolingSource for PluginsService {
    fn ts_rust_tooling_state(&self) -> Option<TsRustToolingState> {
        PluginsService::ts_rust_tooling_state(self)
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |_| listener())
    }
}

/// Every plugin change → the `/events` bus as `plugins.changed` on `PLUGINS_CHANNEL`, carrying the whole `PluginsResponse`.
pub fn publish_plugin_events(service: &PluginsService, broadcaster: Rc<dyn EventPublisher>) {
    todo!()
}
