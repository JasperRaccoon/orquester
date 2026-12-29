//! Port of apps/daemon/src/boxes/tooling/provisioner.ts
//!
//! `BoxToolingProvisioner`: puts every per-session tooling plugin
//! (today Better TS Typecheck) into a box, and tells new sessions in that box
//! what to load — in the box's own paths, so a host path never reaches it.
//!
//! Per box and plugin, a provision:
//!  1. asks the plugin for the box's plan (`ToolingPlugin::plan`), given the
//!     box's target (os, arch, libc) and its paths (data dir, workspaces root
//!     mapped with `host_to_box_path`);
//!  2. for each artifact: makes sure the host cache holds the archive verified
//!     against its sha512 integrity (`cache.rs`), then installs it in the box
//!     unless already there (`install.rs`: upload, extract, smoke test, rename);
//!  3. writes the plugin's files (its preload, then its state file) and only
//!     then stores the contribution for new sessions in that box.
//!
//! A failure leaves the box with what it had — files, versions and the
//! contribution new sessions get — and is reported as the box's status for
//! that plugin (`tooling_status`, and `PluginInfo::boxes` through the plugins
//! service). Provisions of one box run one at a time; one requested while
//! another waits joins it.
//!
//! A box is provisioned again when a plugin reports a change (on/off, engine,
//! a new version) or the workspaces root moves (`workspaces_changed`): every
//! connected box this process provisioned gets it now,
//! the rest when they reconnect. After a daemon restart a project box that
//! finished setup is provisioned when it connects.
use super::cache::{ToolingArchiveCache, ToolingArchiveCacheOptions};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxArch, BoxLibc, BoxOs, BoxPathMap, BoxSysInfo, PluginBoxToolingState, PluginBoxToolingStatus, host_to_box_path,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxHub, BoxRegistry, BoxToolingProvisioner, BoxWriteFileOptions, SessionToolingContribution, ToolTarget,
};
use orq_boxes_sync_1::boxes::tooling::install::{InstallArtifactOptions, install_artifact_in_box, prune_box_versions};
use orq_boxes_sync_1::boxes::tooling::types::{
    ToolArtifact, ToolingPathRules, ToolingPlan, ToolingPlugin, ToolingStep, ToolingStepError, ToolingTargetContext,
};
use orq_config_3::config_pkg::{ToolingOs, box_tool_dir, box_tool_version_dir, box_tooling_plugin_dir, tooling_join_path};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::date::Date;
use rt::events::Subscription;
use rt::promise::tick;
use rt::{Error, Promise, Result, fs, path};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The constructor argument of [`create_box_tooling_provisioner`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxToolingProvisionerDeps {
    /// The appdir base: the host archive cache is under it (`box_tooling_cache_dir`).
    pub base_dir: String,
    /// Only `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Decides which boxes are provisioned when they connect without a provision in this process. Only `get` is used.
    pub registry: Option<Rc<dyn BoxRegistry>>,
    pub plugins: Vec<Rc<dyn ToolingPlugin>>,
    /// A getter: the daemon's workspaces root can move at runtime.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `console` by default; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
    /// `(box_id)`: a box's status changed (the plugins service broadcasts `plugins.changed`).
    pub on_status_change: Option<Rc<dyn Fn(&str)>>,
}
impl BoxToolingProvisionerDeps {
    /// The required ones; every other field is `None`.
    pub fn new(base_dir: impl Into<String>, hub: Rc<dyn BoxHub>, plugins: Vec<Rc<dyn ToolingPlugin>>, workspaces_dir: Rc<dyn Fn() -> String>) -> Self {
        Self { base_dir: base_dir.into(), hub, registry: None, plugins, workspaces_dir, now: None, logger: None, on_status_change: None }
    }
}

/// One plugin's tooling in one box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxToolingStatusEntry {
    pub plugin_id: String,
    pub state: PluginBoxToolingState,
    pub message: Option<String>,
    pub updated_at: String,
}

/// What [`tooling_target_context`] reads of a box's `BoxSysInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolingTargetSys {
    pub os: BoxOs,
    pub arch: BoxArch,
    pub libc: Option<BoxLibc>,
    pub data_dir: String,
}
impl From<&BoxSysInfo> for ToolingTargetSys {
    fn from(sys: &BoxSysInfo) -> Self {
        Self { os: sys.os, arch: sys.arch, libc: sys.libc, data_dir: sys.data_dir.clone() }
    }
}

/// The argument of [`tooling_target_context`].
#[derive(Clone, Debug)]
pub struct ToolingTargetInput {
    pub box_id: String,
    pub sys: ToolingTargetSys,
    pub paths: BoxPathMap,
    pub plugin_id: String,
    /// Absolute host paths.
    pub host_workspaces_roots: Vec<String>,
}

/// The box paths a plugin renders with, in the box's path syntax: its data dir's `tooling/` layout and the host workspaces roots mapped into the box
/// (`host_to_box_path`: unchanged on POSIX boxes, under `C:\orq\` on Windows). Fails with a `ToolingStepError`.
pub fn tooling_target_context(input: ToolingTargetInput) -> Result<ToolingTargetContext> {
    let ToolingTargetSys { os, arch, libc, data_dir } = input.sys;
    let (rules, tooling_os) = match os {
        BoxOs::Win32 => (ToolingPathRules::Win32, ToolingOs::Win32),
        BoxOs::Darwin => (ToolingPathRules::Posix, ToolingOs::Darwin),
        BoxOs::Linux => (ToolingPathRules::Posix, ToolingOs::Linux),
    };
    if !rules.is_absolute(&data_dir) {
        return Err(ToolingStepError::new(ToolingStep::Resolve, format!("the box reports no absolute data dir ({data_dir})")).into());
    }
    let mut workspaces_roots = Vec::new();
    for root in &input.host_workspaces_roots {
        let box_root = host_to_box_path(&input.paths, root)?;
        if !workspaces_roots.contains(&box_root) {
            workspaces_roots.push(box_root);
        }
    }
    let plugin_dir = box_tooling_plugin_dir(tooling_os, &data_dir, &input.plugin_id);
    let versions_data_dir = data_dir.clone();
    Ok(ToolingTargetContext {
        box_id: input.box_id,
        target: ToolTarget { os, arch, libc },
        path: rules,
        plugin_dir,
        version_dir: Rc::new(move |tool, version| box_tool_version_dir(tooling_os, &data_dir, tool, version)),
        versions_dir: Rc::new(move |tool| tooling_join_path(tooling_os, &[&box_tool_dir(tooling_os, &versions_data_dir, tool), "versions"])),
        workspaces_roots,
    })
}

/// Box states after setup, in which a reconnecting project box gets its tooling again.
const SET_UP_STATES: &[&str] = &["ready", "unreachable"];

struct BoxEntry {
    /// The tail of this box's provision queue.
    queue: RefCell<Promise<()>>,
    /// A provision queued behind the running one, which later requests join.
    waiting: RefCell<Option<Promise<Result<()>>>>,
    /// Provisioned at least once by this process: re-provisioned on plugin changes.
    known: Cell<bool>,
    /// A plugin changed while the box was away: provision when it connects.
    stale: Cell<bool>,
    statuses: RefCell<IndexMap<String, BoxToolingStatusEntry>>,
    contributions: RefCell<IndexMap<String, SessionToolingContribution>>,
    /// Archives the last good plan of each plugin uses (kept in the host cache).
    artifacts: RefCell<IndexMap<String, Vec<ToolArtifact>>>,
    /// Archives the running provision needs: a box can be uploading one while another box's provision ends.
    installing: RefCell<Vec<ToolArtifact>>,
    /// `forget` ran: a provision still running for it changes nothing any more.
    forgotten: Cell<bool>,
}
impl BoxEntry {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            queue: RefCell::new(Promise::resolved(())),
            waiting: RefCell::default(),
            known: Cell::default(),
            stale: Cell::default(),
            statuses: RefCell::default(),
            contributions: RefCell::default(),
            artifacts: RefCell::default(),
            installing: RefCell::default(),
            forgotten: Cell::default(),
        })
    }
    fn contribute(&self, plugin_id: &str, contribution: Option<SessionToolingContribution>) {
        if self.forgotten.get() {
            return;
        }
        let mut contributions = self.contributions.borrow_mut();
        match contribution {
            None => _ = contributions.shift_remove(plugin_id),
            Some(contribution) => _ = contributions.insert(plugin_id.to_owned(), contribution),
        }
    }
    /// Whether the last good plan or the running provision uses this archive.
    fn uses(&self, tool: &str, version: &str) -> bool {
        let is_it = |artifact: &ToolArtifact| artifact.tool == tool && artifact.version == version;
        self.installing.borrow().iter().any(is_it) || self.artifacts.borrow().values().flatten().any(is_it)
    }
}

/// The provisioner (see the module doc), also as `Rc<dyn BoxToolingProvisioner>`.
pub struct BoxToolingProvisionerHandle {
    this: Weak<Self>,
    deps: BoxToolingProvisionerDeps,
    cache: Rc<ToolingArchiveCache>,
    now: Rc<dyn Fn() -> Date>,
    logger: Rc<dyn Logger>,
    boxes: RefCell<IndexMap<String, Rc<BoxEntry>>>,
    lifetime: AbortController,
    inflight: RefCell<IndexMap<u64, Promise<()>>>,
    next_request: Cell<u64>,
    stopped: Cell<bool>,
    unsubscribes: RefCell<Vec<Subscription>>,
}
impl BoxToolingProvisionerHandle {
    /// Every plugin's status in the box (empty before its first provision in this process).
    pub fn tooling_status(&self, box_id: &str) -> Vec<BoxToolingStatusEntry> {
        self.boxes.borrow().get(box_id).map(|entry| entry.statuses.borrow().values().cloned().collect()).unwrap_or_default()
    }
    /// One plugin's status in every box, for `PluginInfo::boxes`.
    pub fn plugin_statuses(&self, plugin_id: &str) -> Vec<PluginBoxToolingStatus> {
        let boxes = self.boxes.borrow();
        let status_of = |(box_id, entry): (&String, &Rc<BoxEntry>)| {
            let BoxToolingStatusEntry { state, message, updated_at, .. } = entry.statuses.borrow().get(plugin_id)?.clone();
            Some(PluginBoxToolingStatus { box_id: box_id.clone(), state, message, updated_at })
        };
        boxes.iter().filter_map(status_of).collect()
    }
    /// Provision in the background (logged, never fails); joins a provision already waiting. Starts when called.
    pub fn request_provision(&self, box_id: &str) -> Promise<()> {
        let id = self.next_request.replace(self.next_request.get() + 1);
        let (this, box_id, provisioned) = (self.this.clone(), box_id.to_owned(), self.queue_provision(box_id, &self.lifetime.signal()));
        let run = rt::spawn(async move {
            let provisioned = provisioned.await;
            tick().await;
            let Some(this) = this.upgrade() else { return };
            if let Err(error) = provisioned
                && !this.stopped.get()
            {
                this.logger.warn(&format!("Box tooling provision of {box_id} failed {}", error.message()));
            }
            this.inflight.borrow_mut().shift_remove(&id);
        });
        self.inflight.borrow_mut().insert(id, run.clone());
        run
    }
    /// The daemon's workspaces root moved: boxes get preloads that bake in the new one.
    pub fn workspaces_changed(&self) {
        self.on_plugin_change();
    }
    /// The box is gone: drop its status and contributions.
    pub fn forget(&self, box_id: &str) {
        let entry = self.boxes.borrow_mut().shift_remove(box_id);
        let Some(entry) = entry else { return };
        entry.forgotten.set(true);
        self.status_changed(box_id);
    }
    /// Stop reacting to changes and cancel running provisions.
    pub async fn stop(&self) {
        self.stopped.set(true);
        for unsubscribe in self.unsubscribes.borrow().iter() {
            unsubscribe.off();
        }
        self.lifetime.abort();
        for pending in self.pending() {
            pending.await;
        }
    }
    /// Every requested provision has finished (for tests and shutdown).
    pub async fn settled(&self) {
        loop {
            let pending = self.pending();
            for promise in &pending {
                promise.clone().await;
            }
            let after = self.pending();
            if after.len() == pending.len() && after.iter().zip(&pending).all(|(after, before)| after.ptr_eq(before)) {
                return;
            }
        }
    }

    fn pending(&self) -> Vec<Promise<()>> {
        let mut pending: Vec<Promise<()>> = self.inflight.borrow().values().cloned().collect();
        pending.extend(self.boxes.borrow().values().map(|entry| entry.queue.borrow().clone()));
        pending
    }

    fn entry_of(&self, box_id: &str) -> Rc<BoxEntry> {
        self.boxes.borrow_mut().entry(box_id.to_owned()).or_insert_with(BoxEntry::new).clone()
    }

    fn status_changed(&self, box_id: &str) {
        if let Some(on_status_change) = &self.deps.on_status_change {
            on_status_change(box_id);
        }
    }

    fn set_status(&self, box_id: &str, entry: &BoxEntry, plugin_id: &str, state: PluginBoxToolingState, message: Option<String>) {
        if entry.forgotten.get() {
            return;
        }
        let updated_at = (self.now)().to_iso_string().unwrap_or_default();
        let status = BoxToolingStatusEntry { plugin_id: plugin_id.to_owned(), state, message, updated_at };
        entry.statuses.borrow_mut().insert(plugin_id.to_owned(), status);
        self.status_changed(box_id);
    }

    /// Box paths for `plugin` in `connection`'s box: the workspaces root as it is now, real and configured.
    async fn context_for(&self, connection: &dyn BoxConnection, plugin: &dyn ToolingPlugin) -> Result<ToolingTargetContext> {
        let configured = path::resolve(&[&(self.deps.workspaces_dir)()]);
        let real = fs::realpath(&configured).await.unwrap_or_else(|_| configured.clone());
        tooling_target_context(ToolingTargetInput {
            box_id: connection.box_id().to_owned(),
            sys: ToolingTargetSys::from(&*connection.sys()),
            paths: connection.paths(),
            plugin_id: plugin.id().to_owned(),
            host_workspaces_roots: vec![real, configured],
        })
    }

    /// One plugin in one box. Resolves the failure message, or `None` when it succeeded.
    async fn provision_plugin(
        &self,
        box_id: &str,
        entry: &BoxEntry,
        connection: &dyn BoxConnection,
        plugin: &dyn ToolingPlugin,
        signal: &AbortSignal,
    ) -> Option<String> {
        let id = plugin.id();
        self.set_status(box_id, entry, id, PluginBoxToolingState::Installing, None);
        let step = Cell::new(ToolingStep::Resolve);
        let applied = self.apply_plan(box_id, entry, connection, plugin, signal, &step).await;
        entry.installing.take();
        let error = applied.err()?;
        let failed = error.downcast_ref::<ToolingStepError>().cloned();
        let failed = failed.unwrap_or_else(|| ToolingStepError::new(step.get(), error.message()));
        let message = format!("{}: {}", failed.step, failed.message);
        self.logger.warn(&format!("Box {box_id}: {id} tooling failed ({message})"));
        // Retried when the box connects again, and on the plugin's next change.
        entry.stale.set(true);
        self.set_status(box_id, entry, id, PluginBoxToolingState::Failed, Some(message.clone()));
        Some(message)
    }

    /// `step` is the one under way: it names an error that is no [`ToolingStepError`].
    async fn apply_plan(
        &self,
        box_id: &str,
        entry: &BoxEntry,
        connection: &dyn BoxConnection,
        plugin: &dyn ToolingPlugin,
        signal: &AbortSignal,
        step: &Cell<ToolingStep>,
    ) -> Result<()> {
        let id = plugin.id();
        let context = self.context_for(connection, plugin).await?;
        let plan = plugin.plan(&context, signal.clone()).await?;
        let (files, install) = match plan {
            ToolingPlan::Unsupported { message } => {
                entry.artifacts.borrow_mut().shift_remove(id);
                entry.contribute(id, None);
                self.set_status(box_id, entry, id, PluginBoxToolingState::Unsupported, Some(message));
                return Ok(());
            }
            ToolingPlan::Off { files } => (files, None),
            ToolingPlan::Install { artifacts, files, contribution, summary } => {
                entry.installing.replace(artifacts.clone());
                for artifact in &artifacts {
                    step.set(ToolingStep::Download);
                    let archive_path = self.cache.ensure(artifact, &context.target, signal).await?;
                    step.set(ToolingStep::Install);
                    let options = InstallArtifactOptions { archive_path, signal: signal.clone(), now: self.now.clone() };
                    install_artifact_in_box(connection, &context, artifact, options).await?;
                }
                (files, Some((artifacts, contribution, summary)))
            }
        };
        step.set(ToolingStep::Files);
        for file in files {
            let options = BoxWriteFileOptions { mode: Some(file.mode.unwrap_or(0o644)), mkdirs: Some(true) };
            connection.write_file(&file.path, file.content.into(), options).await?;
        }
        let Some((artifacts, contribution, summary)) = install else {
            entry.contribute(id, None);
            self.set_status(box_id, entry, id, PluginBoxToolingState::Off, None);
            return Ok(());
        };
        entry.artifacts.borrow_mut().insert(id.to_owned(), artifacts.clone());
        entry.contribute(id, Some(contribution));
        self.set_status(box_id, entry, id, PluginBoxToolingState::Ready, Some(summary));
        for artifact in &artifacts {
            prune_box_versions(connection, &context, &artifact.tool, &artifact.version).await;
        }
        Ok(())
    }

    /// Drop cached archives of the tools just installed that no box's last good plan or running provision uses.
    async fn prune_cache(&self, tools: IndexSet<String>) {
        for tool in tools {
            let in_use = |version: &str| self.boxes.borrow().values().any(|entry| entry.uses(&tool, version));
            if let Err(error) = self.cache.prune(&tool, in_use).await {
                self.logger.warn(&format!("Failed to prune cached {tool} archives {error:?}"));
            }
        }
    }

    async fn run_provision(&self, box_id: &str, entry: &BoxEntry, signal: &AbortSignal) -> Result<()> {
        let Some(connection) = self.deps.hub.get(box_id).filter(|connection| connection.connected()) else {
            entry.stale.set(true);
            return Err(Error::new(format!("Box {box_id} is not connected")).with_code("BOX_NOT_CONNECTED"));
        };
        entry.known.set(true);
        entry.stale.set(false);
        let mut failures = Vec::new();
        for plugin in &self.deps.plugins {
            if signal.aborted() {
                break;
            }
            if let Some(failure) = self.provision_plugin(box_id, entry, &*connection, &**plugin, signal).await {
                failures.push(format!("{}: {failure}", plugin.id()));
            }
        }
        let tools = entry.artifacts.borrow().values().flatten().map(|artifact| artifact.tool.clone()).collect();
        self.prune_cache(tools).await;
        if signal.aborted() {
            return Err(Error::new("cancelled"));
        }
        if !failures.is_empty() {
            return Err(Error::new(format!("Plugin tooling failed in box {box_id}: {}", failures.join("; "))));
        }
        Ok(())
    }

    fn queue_provision(&self, box_id: &str, signal: &AbortSignal) -> Promise<Result<()>> {
        if self.stopped.get() {
            return Promise::resolved(Err(Error::new("The box tooling provisioner is stopped")));
        }
        let entry = self.entry_of(box_id);
        if let Some(waiting) = entry.waiting.borrow().clone() {
            return waiting;
        }
        let combined = AbortSignal::any(&[signal.clone(), self.lifetime.signal()]);
        let (this, box_id, running, before) = (self.this.clone(), box_id.to_owned(), entry.clone(), entry.queue.borrow().clone());
        let run = rt::spawn(async move {
            before.await;
            tick().await;
            running.waiting.replace(None);
            let this = this.upgrade().ok_or_else(|| Error::new("The box tooling provisioner is stopped"))?;
            this.run_provision(&box_id, &running, &combined).await
        });
        entry.waiting.replace(Some(run.clone()));
        let done = run.clone();
        entry.queue.replace(rt::spawn(async move {
            _ = done.await;
        }));
        run
    }

    fn on_plugin_change(&self) {
        if self.stopped.get() {
            return;
        }
        let boxes = self.boxes.borrow().clone();
        for (box_id, entry) in boxes {
            if !entry.known.get() {
                continue;
            }
            if self.deps.hub.get(&box_id).is_some_and(|connection| connection.connected()) {
                self.request_provision(&box_id).detach();
            } else {
                entry.stale.set(true);
            }
        }
    }

    fn on_connection_change(&self, box_id: &str, connected: bool) {
        if !connected || self.stopped.get() {
            return;
        }
        let known = self.boxes.borrow().get(box_id).filter(|entry| entry.known.get()).cloned();
        if let Some(entry) = known {
            if entry.stale.get() {
                self.request_provision(box_id).detach();
            }
            return;
        }
        let record = self.deps.registry.as_ref().and_then(|registry| registry.get(box_id));
        if record.is_some_and(|record| record.purpose == "project" && SET_UP_STATES.contains(&record.state.as_str())) {
            self.request_provision(box_id).detach();
        }
    }
}
#[async_trait(?Send)]
impl BoxToolingProvisioner for BoxToolingProvisionerHandle {
    /// Joins a provision already waiting; what it started carries on when the caller drops it.
    async fn provision(&self, box_id: &str, signal: AbortSignal) -> Result<()> {
        self.queue_provision(box_id, &signal).await
    }
    fn contribution(&self, box_id: &str) -> SessionToolingContribution {
        let entry = self.boxes.borrow().get(box_id).cloned();
        let mut merged = SessionToolingContribution::default();
        for contribution in entry.iter().flat_map(|entry| entry.contributions.borrow().values().cloned().collect::<Vec<_>>()) {
            merged.path_prepend.extend(contribution.path_prepend);
            merged.env.extend(contribution.env);
            merged.node_require.extend(contribution.node_require);
        }
        merged
    }
}

/// Listens to the plugins and the hub from now on.
pub fn create_box_tooling_provisioner(deps: BoxToolingProvisionerDeps) -> Rc<BoxToolingProvisionerHandle> {
    let provisioner = Rc::new_cyclic(|this| BoxToolingProvisionerHandle {
        this: this.clone(),
        cache: ToolingArchiveCache::new(ToolingArchiveCacheOptions { base_dir: deps.base_dir.clone() }),
        now: deps.now.clone().unwrap_or_else(|| Rc::new(Date::now)),
        logger: deps.logger.clone().unwrap_or_else(rt::console::console),
        boxes: RefCell::default(),
        lifetime: AbortController::new(),
        inflight: RefCell::default(),
        next_request: Cell::default(),
        stopped: Cell::default(),
        unsubscribes: RefCell::default(),
        deps,
    });
    let mut unsubscribes: Vec<Subscription> = Vec::new();
    for plugin in &provisioner.deps.plugins {
        let this = provisioner.this.clone();
        unsubscribes.push(plugin.on_change(Rc::new(move || {
            if let Some(this) = this.upgrade() {
                this.on_plugin_change();
            }
        })));
    }
    let this = provisioner.this.clone();
    unsubscribes.push(provisioner.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
        if let Some(this) = this.upgrade() {
            this.on_connection_change(box_id, connected);
        }
    })));
    provisioner.unsubscribes.replace(unsubscribes);
    provisioner
}

#[cfg(test)]
#[path = "provisioner_test.rs"]
mod provisioner_test;
