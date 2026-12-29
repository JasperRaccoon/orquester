//! Port of apps/daemon/src/plugins/plugins-service.ts
//!
//! The built-in plugins behind Settings → Plugins. Both are turned on once for the whole server (`enabled`). "Better TS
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
//! Boxes: the box tooling provisioner reads ts-rust's state through `ts_rust_tooling_state` and reports each box's install back
//! (`set_box_tooling_status_source`, `box_tooling_changed`) as `PluginInfo::boxes`.
//!
//! Every plugin the daemon downloads (`updates: true`) has a [`PluginUpdater`] and its own job lane: checks, installs, rollback and removing downloads run
//! one at a time per plugin, with the job state, the last error and the hourly check its own. "Knowledge Graph" (knowledge/install) is the second one: uv, a
//! pinned myKG venv and an embedding model under its runtime dir. Its settings live on its record (`settings`; `plugin_settings` /
//! `update_plugin_settings`).
use super::session_env::set_session_node_preload;
use super::ts_rust::updater::{TsRustUpdater, TsRustUpdaterOptions, create_ts_rust_updater, engine_versions};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_checkpoints_1::plugins::catalog::{BUILT_IN_PLUGINS, plugin_catalog_entry};
use orq_agent_host_checkpoints_1::plugins::ts_rust::box_tooling::{TsRustToolingSource, TsRustToolingState};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{
    HostLibc, PerEngine, TsRustInstallerDeps, default_ts_rust_installer_deps, detect_host_libc,
};
use orq_agent_host_checkpoints_1::plugins::ts_rust::preload::{TsRustPreloadOptions, write_ts_rust_preload};
use orq_agent_host_checkpoints_1::plugins::updater::{PluginUpdateTarget, PluginUpdater};
use orq_api_5::api_pkg::{
    PLUGINS_CHANGED_EVENT, PLUGINS_CHANNEL, PluginBoxToolingStatus, PluginId, PluginInfo, PluginInstalledVersionInfo, PluginJobState,
    PluginLastErrorInfo, PluginPlatformSupport, PluginsResponse, SetPluginEnabledRequest, TS_CHECKER_ENGINES, TsCheckerEngine,
};
use orq_config_3::config_pkg::{
    PluginInstalledVersion, PluginState, PluginsConfig, create_default_plugins_config, parse_plugins_config, plugin_state_of, plugins_config_path,
    stored_ts_checker_engine, ts_rust_preload_path,
};
use orq_knowledge_linking_1::knowledge::install::runtime::KnowledgeRuntimePlugins;
use orq_knowledge_linking_1::knowledge::install::updater::{KnowledgeGraphUpdaterOptions, create_knowledge_graph_updater};
use orq_root_3::broadcaster::EventPublisher;
use rt::abort::{AbortController, AbortSignal};
use rt::console::{Logger, console};
use rt::events::{Emitter, Subscription};
use rt::promise::Deferred;
use rt::time::{Timer, set_interval};
use rt::{Env, Error, LocalBoxFuture, Promise, Result, fs, json, path};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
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

/// A check on a lane's job queue.
struct QueuedCheck {
    /// A manual check runs even while the plugin is off.
    force: Cell<bool>,
    /// Queued by the hourly timer only (not by start, turning on or a manual check).
    scheduled: Cell<bool>,
}

/// One downloaded plugin's job lane: its updater, job state and serialized job queue.
struct Lane {
    updater: Rc<dyn PluginUpdater>,
    job: Cell<PluginJobState>,
    job_queue: RefCell<Promise<()>>,
    queued_check: RefCell<Option<Rc<QueuedCheck>>>,
    job_abort: RefCell<Option<AbortController>>,
}

/// The job state of every lane at one moment (the views carry it beside the config).
type JobStates = IndexMap<PluginId, PluginJobState>;

/// How a check ended, for [`PluginsService::record_check`].
enum CheckOutcome<'a> {
    Clean,
    /// Leave the last error as it is.
    KeepError,
    /// The error, and the release that failed when one was known.
    Failed(&'a Error, Option<&'a str>),
}

/// The plugins service. Its jobs, file writes and refreshes run to their end whoever awaits them; so must a call that changes state (give one that is not
/// awaited to its end to `rt::spawn`).
pub struct PluginsService {
    /// TS's `"changed"`.
    pub events: Emitter<PluginsResponse>,
    /// For the queued work that outlives a call.
    me: Weak<Self>,
    options: PluginsServiceOptions,
    config_file: String,
    preload_path: String,
    /// ts-rust's engines, platform packages and version targets.
    ts_rust: Rc<dyn TsRustUpdater>,
    /// Each downloaded plugin's lane, in catalog order.
    lanes: IndexMap<PluginId, Rc<Lane>>,
    write_preload: WritePreload,
    set_session_preload: Rc<dyn Fn(Option<&str>)>,
    logger: Rc<dyn Logger>,
    /// The last plugins.json read or written; `None` until the first good read. Replaced, never mutated, so a view keeps the one it was asked for.
    config: RefCell<Option<Rc<PluginsConfig>>>,
    /// Why the last read failed; set until a read succeeds again.
    read_error: RefCell<Option<String>>,
    file_queue: RefCell<Promise<()>>,
    runtime_queue: RefCell<Promise<()>>,
    /// The real and configured workspaces roots the preload on disk was written with by this process; `None` if not (yet).
    preload_root: RefCell<Option<String>>,
    /// Whether the plugin was on at the last runtime refresh; `None` before the first.
    enabled_at_refresh: Cell<Option<bool>>,
    timer: RefCell<Option<Timer>>,
    emit_queue: RefCell<Promise<()>>,
    /// boxes: each plugin's install status per box, from the box tooling provisioner.
    box_tooling_status: RefCell<Option<BoxToolingStatusSource>>,
    /// Background refreshes in flight (`workspaces_changed`, the timer), for `settled()`.
    inflight: RefCell<IndexMap<u64, Promise<()>>>,
    next_inflight: Cell<u64>,
    stopped: Cell<bool>,
}

/// Runs `task` after everything queued, whether that failed or not. The queue moves on once whoever waits for `task` has been told.
fn enqueue_on<T: Clone + 'static>(queue: &RefCell<Promise<()>>, task: impl Future<Output = T> + 'static) -> Promise<T> {
    let settled = Deferred::new();
    let previous = queue.replace(settled.promise());
    let run = rt::spawn(async move {
        previous.await;
        task.await
    });
    let ran = run.clone();
    rt::spawn(async move {
        ran.await;
        settled.resolve(());
    })
    .detach();
    run
}

impl PluginsService {
    /// Fails only when an updater and the catalog disagree on which plugins are downloaded.
    pub fn new(options: PluginsServiceOptions) -> Result<Rc<Self>> {
        let platform = options.platform.clone().unwrap_or_else(|| rt::process::platform().to_owned());
        let arch = options.arch.clone().unwrap_or_else(|| rt::process::arch().to_owned());
        let libc = if platform == "linux" { options.libc.unwrap_or_else(detect_host_libc) } else { HostLibc::Glibc };
        let env = options.env.clone().unwrap_or_else(rt::env::all);
        let logger = options.logger.clone().unwrap_or_else(console);
        let ts_rust = create_ts_rust_updater(TsRustUpdaterOptions {
            base_dir: options.base_dir.clone(),
            platform: platform.clone(),
            arch: arch.clone(),
            libc,
            installer: options.installer.clone().unwrap_or_else(default_ts_rust_installer_deps),
            env: env.clone(),
            logger: logger.clone(),
        });
        let knowledge_graph = options.knowledge_graph.clone().unwrap_or_else(|| {
            create_knowledge_graph_updater(KnowledgeGraphUpdaterOptions::new(options.base_dir.clone(), platform, arch, libc, env))
        });
        let mut lanes = IndexMap::new();
        for updater in [ts_rust.clone() as Rc<dyn PluginUpdater>, knowledge_graph] {
            let lane = Lane {
                job: Cell::new(PluginJobState::Idle),
                job_queue: RefCell::new(Promise::resolved(())),
                queued_check: RefCell::default(),
                job_abort: RefCell::default(),
                updater,
            };
            lanes.insert(lane.updater.id(), Rc::new(lane));
        }
        for entry in BUILT_IN_PLUGINS {
            if entry.updates != lanes.contains_key(&entry.id) {
                let problem = if entry.updates { "has no updater" } else { "ships with the app" };
                return Err(Error::new(format!("Built-in plugin \"{}\" {problem}.", entry.id)));
            }
        }
        let default_write_preload: WritePreload = Rc::new(|path, options| Box::pin(async move { write_ts_rust_preload(&path, &options).await }));
        Ok(Rc::new_cyclic(|me| Self {
            events: Emitter::new(),
            me: me.clone(),
            config_file: plugins_config_path(&options.base_dir),
            preload_path: ts_rust_preload_path(&options.base_dir),
            ts_rust,
            lanes,
            write_preload: options.write_preload.clone().unwrap_or(default_write_preload),
            set_session_preload: options.set_session_preload.clone().unwrap_or_else(|| Rc::new(set_session_node_preload)),
            logger,
            options,
            config: RefCell::default(),
            read_error: RefCell::default(),
            file_queue: RefCell::new(Promise::resolved(())),
            runtime_queue: RefCell::new(Promise::resolved(())),
            preload_root: RefCell::default(),
            enabled_at_refresh: Cell::default(),
            timer: RefCell::default(),
            emit_queue: RefCell::new(Promise::resolved(())),
            box_tooling_status: RefCell::default(),
            inflight: RefCell::default(),
            next_inflight: Cell::default(),
            stopped: Cell::default(),
        }))
    }

    /// `this`, for work that outlives the call. The service lives while one of its methods runs.
    fn this(&self) -> Rc<Self> {
        self.me.upgrade().expect("a PluginsService is always in an Rc")
    }

    /// Empty the staging dir, read plugins.json (turning a per-workspace record on), write the preload, and queue the start-up check. Never fails: a bad
    /// plugins.json is reported by the routes.
    pub async fn start(&self) {
        for lane in self.lanes.values() {
            if let Err(error) = lane.updater.clear_staging().await {
                self.logger.warn(&format!("Failed to empty the {} staging dir {error:?}", lane.updater.id()));
            }
        }
        if let Err(error) = self.reload().await {
            self.logger.error(&format!("Failed to read plugins.json {error:?}"));
        }
        self.migrate_workspace_record().await;
        self.refresh_runtime().await;
        for lane in self.lanes.values() {
            self.request_check(lane, false, false);
        }
    }

    /// Stop the timer, cancel the running jobs, and let queued file writes land.
    pub async fn stop(&self) {
        self.stopped.set(true);
        self.disarm();
        for lane in self.lanes.values() {
            let abort = lane.job_abort.borrow().clone();
            if let Some(abort) = abort {
                abort.abort();
            }
        }
        let mut queues = self.job_queues();
        queues.extend([self.file_queue.borrow().clone(), self.runtime_queue.borrow().clone()]);
        rt::promise::all_settled(queues).await;
    }

    fn job_queues(&self) -> Vec<Promise<()>> {
        self.lanes.values().map(|lane| lane.job_queue.borrow().clone()).collect()
    }

    /// The workspaces dir moved, or a workspace under it came or went: rewrite the preload when the root it has baked in is no longer the configured one.
    /// Only a root move changes anything; the plugin is on for every workspace.
    pub fn workspaces_changed(&self) -> Promise<()> {
        let this = self.this();
        self.track(async move {
            if this.refresh_runtime().await {
                this.emit_changed();
            }
        })
    }

    /// Every queued job, state refresh and change event has run (for tests and shutdown).
    pub async fn settled(&self) {
        let all = || {
            let mut queues = self.job_queues();
            queues.extend([self.file_queue.borrow().clone(), self.runtime_queue.borrow().clone(), self.emit_queue.borrow().clone()]);
            queues.extend(self.inflight.borrow().values().cloned());
            queues
        };
        loop {
            let queues = all();
            rt::promise::all_settled(queues.clone()).await;
            let after = all();
            if after.len() == queues.len() && after.iter().zip(&queues).all(|(after, before)| after.ptr_eq(before)) {
                return;
            }
        }
    }

    /// Run `task` as a tracked background step that `settled()` waits for.
    fn track(&self, task: impl Future<Output = ()> + 'static) -> Promise<()> {
        let id = self.next_inflight.replace(self.next_inflight.get() + 1);
        let this = self.this();
        let run = rt::spawn(async move {
            task.await;
            this.inflight.borrow_mut().shift_remove(&id);
        });
        if !run.is_settled() {
            self.inflight.borrow_mut().insert(id, run.clone());
        }
        run
    }

    /// Every built-in plugin.
    pub async fn list(&self) -> Result<PluginsResponse> {
        self.ensure_readable().await?;
        let config = self.config.borrow().clone();
        Ok(self.response(config.as_deref(), &self.job_states()))
    }

    /// One plugin.
    pub async fn get(&self, id: PluginId) -> Result<PluginInfo> {
        self.ensure_readable().await?;
        let config = self.config.borrow().clone();
        Ok(self.info(id, config.as_deref(), &self.job_states()))
    }

    /// Whether plugins.json read last time: its state is known.
    fn readable(&self) -> bool {
        self.config.borrow().is_some() && self.read_error.borrow().is_none()
    }

    /// Whether `id` is on, from the last good read of plugins.json (false before one, or while the file does not read). For services that gate on a plugin.
    pub fn is_enabled(&self, id: PluginId) -> bool {
        self.readable() && self.state(id).enabled == Some(true)
    }

    /// The record's `settings` value as stored (unvalidated; the plugin reads it), or `None`.
    pub fn plugin_settings(&self, id: PluginId) -> Option<Value> {
        if !self.readable() {
            return None;
        }
        self.state(id).settings
    }

    /// Merge `patch` into the record's `settings` object (a `None` key is removed; keys the patch does not name, including ones another build wrote, are
    /// kept). Written through the file queue; broadcasts the plugins. Answers the stored settings.
    pub async fn update_plugin_settings(&self, id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value> {
        self.ensure_readable().await?;
        let settings = self.mutate(async move |config: &mut PluginsConfig| {
            let mut state = plugin_state_of(config, id.as_str())?;
            let mut next = match state.settings.take() {
                Some(Value::Object(current)) => current,
                _ => Map::new(),
            };
            for (key, value) in patch {
                match value {
                    None => next.shift_remove(&key),
                    Some(value) => next.insert(key, value),
                };
            }
            let next = Value::Object(next);
            state.settings = Some(next.clone());
            put_state(config, id, &state);
            Ok(next)
        });
        let settings = settings.await?;
        self.emit_changed();
        Ok(settings)
    }

    /// Turn a plugin on or off for the whole server, and/or choose ts-rust's engine. Turning ts-rust on is refused where no engine has a build, and choosing
    /// an engine where it has none; while on, an active engine with nothing usable installed gets its install queued, and new sessions follow at once.
    /// Turning a plugin off drops an older build's per-workspace list too, so no build reads it as on.
    pub async fn update(&self, id: PluginId, change: SetPluginEnabledRequest) -> Result<PluginInfo> {
        let lane = self.lanes.get(&id);
        let SetPluginEnabledRequest { enabled, engine } = change;
        if let Some(engine) = engine {
            if id != PluginId::TsRust {
                return Err(PluginsError::new(400, PluginsErrorCode::InvalidRequest, "This plugin has no engine to choose.").into());
            }
            if self.ts_rust.platform_packages()[engine].is_none() {
                return Err(self.ts_rust.unsupported_engine(engine).into());
            }
        }
        if enabled == Some(true)
            && let Some(lane) = lane
            && !lane.updater.supported()
        {
            return Err(lane.updater.unsupported().into());
        }
        self.ensure_readable().await?;
        let on = self.mutate(async move |config: &mut PluginsConfig| {
            let mut state = plugin_state_of(config, id.as_str())?;
            if let Some(engine) = engine {
                state.engine = Some(engine.as_str().into());
            }
            match enabled {
                Some(true) => state.enabled = Some(true),
                Some(false) => {
                    state.enabled = None;
                    state.enabled_workspaces = None;
                }
                None => {}
            }
            put_state(config, id, &state);
            Ok(state.enabled == Some(true))
        });
        let on = on.await?;
        self.emit_changed();
        if let Some(lane) = lane {
            self.refresh_runtime().await;
            if on {
                self.request_install_if_missing(lane).await?;
            }
        }
        self.get(id).await
    }

    /// `POST /check`: queue a check now, whether or not the plugin is on.
    pub async fn check_now(&self, id: PluginId) -> Result<()> {
        let lane = self.assert_updatable(id)?;
        if !lane.updater.supported() {
            return Err(lane.updater.unsupported().into());
        }
        self.ensure_readable().await?;
        self.request_check(&lane, true, false);
        Ok(())
    }

    /// The active engine: swap current and previous, and skip the version rolled back from until the registry's latest moves past it. Prunes nothing.
    pub async fn rollback(&self, id: PluginId) -> Result<PluginInfo> {
        let lane = self.assert_updatable(id)?;
        self.ensure_readable().await?;
        Self::assert_idle(&lane)?;
        let (this, own) = (self.this(), lane.clone());
        let run: Promise<Result<()>> = enqueue_on(&lane.job_queue, async move {
            let none = || PluginsError::new(409, PluginsErrorCode::NoPreviousVersion, "There is no previous version to roll back to.");
            let target = own.updater.target(&this.state(id));
            let Some(previous) = target.versions(&this.state(id)).previous else { return Err(none().into()) };
            if !target.has_installed(&previous.version).await? {
                let message = format!("The files of version {} are missing.", previous.version);
                return Err(PluginsError::new(409, PluginsErrorCode::NoPreviousVersion, message).into());
            }
            let swapped = this.mutate(async move |config: &mut PluginsConfig| {
                let mut record = plugin_state_of(config, id.as_str())?;
                let state = target.versions_in(&mut record);
                if state.previous.as_ref().is_none_or(|now| now.version != previous.version) {
                    return Err(none().into());
                }
                let Some(from) = state.current.take() else { return Err(none().into()) };
                *state.skipped_version = Some(from.version.clone());
                *state.current = state.previous.replace(from);
                put_state(config, id, &record);
                Ok(())
            });
            swapped.await?;
            this.emit_changed();
            Ok(())
        });
        run.await?;
        self.get(id).await
    }

    /// Delete every downloaded version (ts-rust: of every engine). Refused while the plugin is on.
    pub async fn remove_downloads(&self, id: PluginId) -> Result<PluginInfo> {
        let lane = self.assert_updatable(id)?;
        self.ensure_readable().await?;
        Self::assert_idle(&lane)?;
        let (this, own) = (self.this(), lane.clone());
        let run: Promise<Result<()>> = enqueue_on(&lane.job_queue, async move {
            let updater = own.updater.clone();
            // Checked on the fresh record: turning the plugin on may be queued ahead of this write.
            let cleared = this.mutate(async move |config: &mut PluginsConfig| {
                let mut state = plugin_state_of(config, id.as_str())?;
                if state.enabled == Some(true) {
                    let message = "Turn the plugin off before removing its downloads.";
                    return Err(PluginsError::new(409, PluginsErrorCode::PluginEnabled, message).into());
                }
                updater.clear_records(&mut state);
                put_state(config, id, &state);
                Ok(())
            });
            cleared.await?;
            this.emit_changed();
            own.updater.remove_files().await
        });
        run.await?;
        self.get(id).await
    }

    // Boxes

    /// ts-rust's state as the box tooling needs it: on or off, the engine plugins.json names, and the host's current version of each engine. `None` while
    /// plugins.json does not read.
    pub fn ts_rust_tooling_state(&self) -> Option<TsRustToolingState> {
        if !self.readable() {
            return None;
        }
        let state = self.state(PluginId::TsRust);
        let current = |engine| engine_versions(&state, engine).current.map(|current| current.version);
        Some(TsRustToolingState {
            enabled: state.enabled == Some(true),
            engine: stored_ts_checker_engine(&state).and_then(|stored| TsCheckerEngine::from_name(stored.as_str())),
            current: PerEngine { tsrs: current(TsCheckerEngine::Tsrs), tsc_rs: current(TsCheckerEngine::TscRs) },
        })
    }

    /// Where `PluginInfo::boxes` comes from: the box tooling provisioner's statuses (`None`: none).
    pub fn set_box_tooling_status_source(&self, source: Option<BoxToolingStatusSource>) {
        self.box_tooling_status.replace(source);
    }

    /// A box's tooling status changed: publish the plugins again.
    pub fn box_tooling_changed(&self) {
        self.emit_changed();
    }

    // Update checks and installs

    fn request_check(&self, lane: &Rc<Lane>, force: bool, scheduled: bool) {
        if self.stopped.get() || !lane.updater.supported() {
            return;
        }
        if let Some(queued) = &*lane.queued_check.borrow() {
            queued.force.set(queued.force.get() || force);
            queued.scheduled.set(queued.scheduled.get() && scheduled);
            return;
        }
        let queued = Rc::new(QueuedCheck { force: Cell::new(force), scheduled: Cell::new(scheduled) });
        lane.queued_check.replace(Some(queued.clone()));
        let (this, own) = (self.this(), lane.clone());
        enqueue_on(&lane.job_queue, async move {
            if let Err(error) = this.run_check(&own, &queued).await {
                this.logger.error(&format!("{} {error:?}", own.updater.check_failed_message()));
            }
        })
        .detach();
    }

    /// Queue a check when the plugin's active target has nothing usable installed: no current version, or its files are gone. The check itself runs only
    /// while the plugin is on.
    async fn request_install_if_missing(&self, lane: &Rc<Lane>) -> Result<()> {
        if !self.readable() {
            return Ok(());
        }
        let state = self.state(lane.updater.id());
        let target = lane.updater.target(&state);
        let in_place = match target.versions(&state).current {
            Some(current) => target.has_files(&current.version).await?,
            None => false,
        };
        if !in_place {
            self.request_check(lane, false, false);
        }
        Ok(())
    }

    /// A check and install of the target active when it starts; its outcome is recorded for that target.
    async fn run_check(&self, lane: &Lane, queued: &Rc<QueuedCheck>) -> Result<()> {
        let id = lane.updater.id();
        lane.queued_check.borrow_mut().take_if(|now| Rc::ptr_eq(now, queued));
        if self.stopped.get() || !self.readable() {
            return Ok(());
        }
        if !queued.force.get() && self.state(id).enabled != Some(true) {
            return Ok(());
        }
        let target = lane.updater.target(&self.state(id));
        if !target.available() {
            return Ok(());
        }

        let abort = AbortController::new();
        let signal = abort.signal();
        lane.job_abort.replace(Some(abort));
        self.set_job(lane, PluginJobState::Checking);
        let result = self.check_and_install(lane, queued, &target, signal).await;
        lane.job_abort.replace(None);
        self.set_job(lane, PluginJobState::Idle);
        result
    }

    async fn check_and_install(&self, lane: &Lane, queued: &QueuedCheck, target: &Rc<dyn PluginUpdateTarget>, signal: AbortSignal) -> Result<()> {
        let id = lane.updater.id();
        let mut release_version = None;
        let installed = match self.install_latest(lane, queued, target, signal, &mut release_version).await {
            Ok(Some(installed)) => installed,
            Ok(None) => return Ok(()),
            Err(error) => {
                self.record_check(lane, target, CheckOutcome::Failed(&error, release_version.as_deref())).await;
                return Ok(());
            }
        };
        let at = lane.updater.now().to_iso_string()?;
        let own = target.clone();
        let written = self.mutate(async move |config: &mut PluginsConfig| {
            let mut state = plugin_state_of(config, id.as_str())?;
            let next = own.versions_in(&mut state);
            if next.current.as_ref().is_none_or(|current| current.version != installed.version) {
                // A current version whose files are gone is no rollback target: the old previous stays.
                if let Some(current) = next.current.clone()
                    && own.has_installed(&current.version).await?
                {
                    *next.previous = Some(current);
                }
                // Only a version other than the skipped one gets here.
                *next.skipped_version = None;
            }
            // A repair of the current version keeps previous and the skip as they were.
            *next.current = Some(installed);
            *next.last_error = None;
            *next.last_check_at = Some(at);
            let keep: Vec<String> =
                [&*next.current, &*next.previous].into_iter().flatten().map(|version| version.version.clone()).filter(|v| !v.is_empty()).collect();
            put_state(config, id, &state);
            Ok(keep)
        });
        let keep = written.await?;
        if let Err(error) = target.prune(&keep).await {
            self.logger.warn(&format!("Failed to prune old {} versions {error:?}", target.name()));
        }
        Ok(())
    }

    /// The release `target` should be at, installed; `None` when there is nothing to install (the check is recorded then). `release_version` is set once
    /// an install of it begins.
    async fn install_latest(
        &self,
        lane: &Lane,
        queued: &QueuedCheck,
        target: &Rc<dyn PluginUpdateTarget>,
        signal: AbortSignal,
        release_version: &mut Option<String>,
    ) -> Result<Option<PluginInstalledVersion>> {
        let state = target.versions(&self.state(lane.updater.id()));
        // A current version whose files are gone (deleted from outside) is repaired: ts-rust's every tsc would otherwise print "<engine> failed to start"
        // until the downloads were removed.
        let current_missing = match &state.current {
            Some(current) => !target.has_files(&current.version).await?,
            None => false,
        };
        // Nothing installed yet: the target's first-install version when it names one.
        let pinned = if state.current.is_none() { target.first_install() } else { None };
        let resolved = target.resolve(signal.clone(), pinned).await;
        // The pinned release resolves without the network. As in JS, what was awaited is still seen a turn later: turning the plugin on answers `checking`.
        rt::promise::tick().await;
        let mut release = resolved?;
        let current = state.current.as_ref();
        let skipped = state.skipped_version.as_deref() == Some(release.version());
        if skipped && current_missing && let Some(current) = current {
            // Latest is the version rolled back from: reinstall the one rolled back to instead.
            release = target.resolve(signal.clone(), Some(&current.version)).await?;
        } else if !current_missing && (skipped || current.is_some_and(|current| current.version == release.version())) {
            self.record_check(lane, target, CheckOutcome::Clean).await;
            return Ok(None);
        } else if lane.updater.skip_failed_on_schedule()
            && !queued.force.get()
            && let Some(current) = current
            && state.last_error.as_ref().and_then(|error| error.extra.get("version")).and_then(Value::as_str) == Some(release.version())
            // A current version that still runs but wants a repair (Knowledge Graph: installed with an older model) is no missing install: once its repair
            // failed, the hourly check leaves it to the next start, turning on, or a manual check.
            && (!current_missing || (queued.scheduled.get() && target.has_installed(&current.version).await?))
        {
            // This release failed to install last time and a working version is in place: only a manual check tries it again.
            self.record_check(lane, target, CheckOutcome::KeepError).await;
            return Ok(None);
        }
        *release_version = Some(release.version().to_owned());
        self.set_job(lane, PluginJobState::Installing);
        target.install(release, signal).await.map(Some)
    }

    /// Note a finished check of `target`: its time, and its error or none. Nothing is written after `stop()`.
    async fn record_check(&self, lane: &Lane, target: &Rc<dyn PluginUpdateTarget>, outcome: CheckOutcome<'_>) {
        if self.stopped.get() {
            return;
        }
        let id = lane.updater.id();
        let at = lane.updater.now().to_iso_string().unwrap_or_default();
        // The outer `None` leaves the last error as it is.
        let last_error = match outcome {
            CheckOutcome::KeepError => None,
            CheckOutcome::Clean => Some(None),
            CheckOutcome::Failed(error, version) => {
                self.logger.warn(&format!("{} update check failed {error:?}", target.name()));
                Some(Some(lane.updater.error_record(error, &at, version)))
            }
        };
        let own = target.clone();
        let written = self.mutate(async move |config: &mut PluginsConfig| {
            let mut record = plugin_state_of(config, id.as_str())?;
            let state = own.versions_in(&mut record);
            *state.last_check_at = Some(at);
            if let Some(last_error) = last_error {
                *state.last_error = last_error;
            }
            put_state(config, id, &record);
            Ok(())
        });
        if let Err(error) = written.await {
            self.logger.error(&format!("Failed to record the {} check {error:?}", target.name()));
        }
    }

    /// The version routes are for plugins the daemon downloads; a bundled one has no versions.
    fn assert_updatable(&self, id: PluginId) -> Result<Rc<Lane>> {
        let lane = if plugin_catalog_entry(id).updates { self.lanes.get(&id) } else { None };
        let message = "This plugin ships with Orquester and has no downloads or updates.";
        lane.cloned().ok_or_else(|| PluginsError::new(409, PluginsErrorCode::PluginBundled, message).into())
    }

    fn assert_idle(lane: &Lane) -> Result<()> {
        if lane.job.get() != PluginJobState::Idle || lane.queued_check.borrow().is_some() {
            let message = "An update check or install is running; try again when it has finished.";
            return Err(PluginsError::new(409, PluginsErrorCode::PluginBusy, message).into());
        }
        Ok(())
    }

    fn set_job(&self, lane: &Lane, job: PluginJobState) {
        if lane.job.replace(job) != job {
            self.emit_changed();
        }
    }

    fn job_states(&self) -> JobStates {
        self.lanes.iter().map(|(id, lane)| (*id, lane.job.get())).collect()
    }

    // Preload, session env and the hourly timer

    /// Bring the runtime in line with the state: the preload written for the current workspaces root, new sessions told whether to load it, and the hourly
    /// timer armed while a downloaded plugin is on. Serialized. Answers whether ts-rust's on/off changed since the last refresh.
    fn refresh_runtime(&self) -> Promise<bool> {
        let this = self.this();
        enqueue_on(&self.runtime_queue, async move {
            let changed = this.refresh_ts_rust_preload().await;
            this.sync_timer();
            changed
        })
    }

    /// ts-rust's part of [`refresh_runtime`](Self::refresh_runtime): the preload and the session env.
    async fn refresh_ts_rust_preload(&self) -> bool {
        if !self.ts_rust.supported() || self.stopped.get() {
            (self.set_session_preload)(None);
            return false;
        }
        let enabled = self.config.borrow().is_some() && self.state(PluginId::TsRust).enabled == Some(true);
        let changed = self.enabled_at_refresh.replace(Some(enabled)) != Some(enabled);
        let workspaces_dir = (self.options.workspaces_dir)();
        // Both spellings of a symlinked root: a `tsc` path can go through either, so a move to another symlink of the same directory rewrites the preload
        // too.
        let configured = path::resolve(&[&workspaces_dir]);
        let root = fs::realpath(&workspaces_dir).await.unwrap_or_else(|_| configured.clone());
        let roots = format!("{root}\0{configured}");
        let written = |roots: &String| self.preload_root.borrow().as_ref() == Some(roots);
        if !written(&roots) && (enabled || is_file(&self.preload_path).await) {
            let supported = |engine: &&TsCheckerEngine| self.ts_rust.platform_packages()[**engine].is_some();
            let options = TsRustPreloadOptions {
                state_path: self.config_file.clone(),
                configured_workspaces_root: (configured != root).then_some(configured),
                workspaces_root: root,
                supported_engines: Some(TS_CHECKER_ENGINES.iter().filter(supported).copied().collect()),
                default_engine: Some(self.ts_rust.default_engine()),
            };
            match (self.write_preload)(self.preload_path.clone(), options).await {
                Ok(()) => {
                    self.preload_root.replace(Some(roots.clone()));
                }
                Err(error) => {
                    self.preload_root.replace(None);
                    self.logger.error(&format!("Failed to write the TypeScript engine preload {error:?}"));
                }
            }
        }
        (self.set_session_preload)((enabled && written(&roots)).then_some(&*self.preload_path));
        changed
    }

    /// The hourly timer runs while any downloaded plugin with a build here is on.
    fn sync_timer(&self) {
        let on = |lane: &Rc<Lane>| lane.updater.supported() && self.state(lane.updater.id()).enabled == Some(true);
        if !self.stopped.get() && self.config.borrow().is_some() && self.lanes.values().any(on) {
            self.arm();
        } else {
            self.disarm();
        }
    }

    fn arm(&self) {
        if self.timer.borrow().is_some() || self.stopped.get() {
            return;
        }
        let service = self.me.clone();
        let timer = set_interval(PLUGIN_CHECK_INTERVAL_MS, move || {
            let Some(service) = service.upgrade() else { return };
            let this = service.clone();
            let run = service.track(async move {
                if this.refresh_runtime().await {
                    this.emit_changed();
                }
                // Each tick retries a preload write that failed. A check repairs missing files too, and runs only while its plugin is on.
                for lane in this.lanes.values() {
                    this.request_check(lane, false, true);
                }
            });
            run.detach();
        });
        self.timer.replace(Some(timer.unref()));
    }

    fn disarm(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }

    // plugins.json

    /// Re-read a plugins.json that did not read before. Once it reads again (repaired by hand), the runtime catches up: preload, session preload, timer, a
    /// broadcast, and the install a broken file held back.
    async fn ensure_readable(&self) -> Result<()> {
        if self.readable() {
            return Ok(());
        }
        self.reload().await?;
        self.migrate_workspace_record().await;
        self.refresh_runtime().await;
        self.emit_changed();
        for lane in self.lanes.values() {
            self.request_install_if_missing(lane).await?;
        }
        Ok(())
    }

    /// An older build's per-workspace tsc-rs record: on in some workspace (`enabledWorkspaces` non-empty) and no `enabled` of its own. It is turned on for
    /// the whole server; the list stays for those builds. Never fails: a failed write leaves the record as it was, to be turned on at the next start.
    async fn migrate_workspace_record(&self) {
        if !self.readable() {
            return;
        }
        fn legacy(state: &PluginState) -> bool {
            state.enabled.is_none() && state.enabled_workspaces.as_ref().is_some_and(|workspaces| !workspaces.is_empty())
        }
        if !legacy(&self.state(PluginId::TsRust)) {
            return;
        }
        let migrated = self.mutate(async |config: &mut PluginsConfig| {
            let mut state = plugin_state_of(config, PluginId::TsRust.as_str())?;
            if legacy(&state) {
                state.enabled = Some(true);
            }
            put_state(config, PluginId::TsRust, &state);
            Ok(())
        });
        if let Err(error) = migrated.await {
            self.logger.error(&format!("Failed to turn on the per-workspace tsc-rs record {error:?}"));
        }
    }

    /// Re-read plugins.json in the file queue; fails with `PLUGINS_UNREADABLE` when it does not read.
    fn reload(&self) -> Promise<Result<()>> {
        let this = self.this();
        enqueue_on(&self.file_queue, async move {
            let config = this.read_strict().await?;
            this.config.replace(Some(Rc::new(config)));
            Ok(())
        })
    }

    /// Read-modify-write plugins.json in the file queue: `mutate` runs against a fresh read, the file is written only when something changed, and memory
    /// takes the new state only once that write landed. An error from `mutate` writes nothing.
    fn mutate<T: Clone + 'static>(&self, mutate: impl AsyncFnOnce(&mut PluginsConfig) -> Result<T> + 'static) -> Promise<Result<T>> {
        let this = self.this();
        enqueue_on(&self.file_queue, async move {
            let mut config = this.read_strict().await?;
            let before = json::stringify(&config);
            let result = mutate(&mut config).await?;
            if json::stringify(&config) != before {
                (this.options.write_json)(this.config_file.clone(), json::to_value(&config)).await?;
            }
            this.config.replace(Some(Rc::new(config)));
            Ok(result)
        })
    }

    /// No file is an empty state; a file that does not read or parse is an error, never a default.
    async fn read_strict(&self) -> Result<PluginsConfig> {
        let raw = match fs::read_file_to_string(&self.config_file).await {
            Ok(raw) => raw,
            Err(error) if error.code() == Some("ENOENT") => {
                self.read_error.replace(None);
                return Ok(create_default_plugins_config());
            }
            Err(error) => return Err(self.unreadable(format!("plugins.json could not be read ({})", error.code().unwrap_or("error")))),
        };
        let Ok(config) = json::parse(&raw).and_then(|value| parse_plugins_config(&value)) else {
            return Err(self.unreadable("plugins.json is not valid plugin state".to_owned()));
        };
        // Records of plugins this build does not know are kept as they are; a malformed record of a built-in plugin makes the file unreadable for this
        // daemon, so it is never written over.
        for entry in BUILT_IN_PLUGINS {
            if plugin_state_of(&config, entry.id.as_str()).is_err() {
                return Err(self.unreadable(format!("plugins.json has a malformed \"{}\" record", entry.id)));
            }
        }
        self.read_error.replace(None);
        Ok(config)
    }

    fn unreadable(&self, reason: String) -> Error {
        let error = PluginsError::new(500, PluginsErrorCode::PluginsUnreadable, format!("{reason}; refusing to overwrite it."));
        self.read_error.replace(Some(reason));
        error.into()
    }

    // Views

    fn state(&self, id: PluginId) -> PluginState {
        let config = self.config.borrow().clone();
        state_in(config.as_deref(), id)
    }

    /// `config` and the jobs as they were when the view was asked for.
    fn response(&self, config: Option<&PluginsConfig>, jobs: &JobStates) -> PluginsResponse {
        PluginsResponse { plugins: BUILT_IN_PLUGINS.iter().map(|entry| self.info(entry.id, config, jobs)).collect() }
    }

    fn info(&self, id: PluginId, config: Option<&PluginsConfig>, jobs: &JobStates) -> PluginInfo {
        let entry = plugin_catalog_entry(id);
        let state = state_in(config, id);
        let box_statuses = self.box_tooling_status.borrow().clone();
        let boxes = box_statuses.map(|statuses| statuses(id)).filter(|statuses| !statuses.is_empty());
        let mut info = PluginInfo {
            id: entry.id,
            name: entry.name.to_owned(),
            description: entry.description.to_owned(),
            source: entry.source.into(),
            provider: entry.provider.to_owned(),
            scope: entry.scope,
            updates: entry.updates,
            platform: PluginPlatformSupport::Supported,
            enabled: state.enabled == Some(true),
            enabled_workspaces: Vec::new(),
            current: None,
            previous: None,
            skipped_version: None,
            last_check_at: None,
            last_error: None,
            job: PluginJobState::Idle,
            engine: None,
            engines: None,
            boxes,
        };
        let Some(lane) = self.lanes.get(&id).filter(|_| entry.updates) else { return info };
        let versions = lane.updater.target(&state).versions(&state);
        let view = lane.updater.view(&state);
        if let Some(source) = view.source {
            info.source = source;
        }
        if !lane.updater.supported() {
            info.platform = PluginPlatformSupport::Unsupported;
        }
        info.current = versions.current.map(installed_info);
        info.previous = versions.previous.map(installed_info);
        info.skipped_version = versions.skipped_version;
        info.last_check_at = versions.last_check_at;
        info.last_error = versions.last_error.map(|error| PluginLastErrorInfo { at: error.at, step: error.step, message: error.message });
        info.job = jobs.get(&id).copied().unwrap_or(PluginJobState::Idle);
        info.engine = view.engine;
        info.engines = view.engines;
        info
    }

    /// Queue a `"changed"` event carrying the state and job as they are now. Events go out in the order they were raised, never inside the call that raised
    /// them.
    fn emit_changed(&self) {
        if !self.readable() {
            return;
        }
        let (this, config, jobs) = (self.this(), self.config.borrow().clone(), self.job_states());
        enqueue_on(&self.emit_queue, async move {
            rt::promise::tick().await;
            this.events.emit(&this.response(config.as_deref(), &jobs));
        })
        .detach();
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
    service.events.on(move |response| broadcaster.publish(PLUGINS_CHANNEL, PLUGINS_CHANGED_EVENT, json::to_value(response)));
}

/// The plugin's validated record in `config`, empty when it has none. A config is only kept once each built-in plugin's record validates.
fn state_in(config: Option<&PluginsConfig>, id: PluginId) -> PluginState {
    config.and_then(|config| plugin_state_of(config, id.as_str()).ok()).unwrap_or_default()
}

/// Store the plugin's record in `config`, whether or not the file had one.
fn put_state(config: &mut PluginsConfig, id: PluginId, state: &PluginState) {
    let before = json::to_value(&state_in(Some(&*config), id));
    config.plugins.insert(id.as_str().to_owned(), added_last(&before, json::to_value(state)));
}

/// `after` with the keys `before` did not have behind the others, as setting them on the record read from the file puts them; `enabled`
/// is set after `engine`.
fn added_last(before: &Value, after: Value) -> Value {
    let Value::Object(after) = after else { return after };
    let empty = Map::new();
    let before = before.as_object().unwrap_or(&empty);
    let (kept, mut added): (Vec<_>, Vec<_>) = after.into_iter().partition(|(key, _)| before.contains_key(key));
    added.sort_by_key(|(key, _)| key == "enabled");
    let nested = |(key, value): (String, Value)| {
        let value = if key == "tsrs" { added_last(before.get("tsrs").unwrap_or(&Value::Null), value) } else { value };
        (key, value)
    };
    Value::Object(kept.into_iter().chain(added).map(nested).collect())
}

fn installed_info(version: PluginInstalledVersion) -> PluginInstalledVersionInfo {
    PluginInstalledVersionInfo { version: version.version, integrity: version.integrity, installed_at: version.installed_at }
}

async fn is_file(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|info| info.is_file())
}

#[cfg(test)]
#[path = "plugins_service_test.rs"]
mod plugins_service_test;
