//! Port of apps/daemon/src/boxes/tooling/provisioner.ts
//!
//! `BoxToolingProvisioner` (spec §10): puts every per-session tooling plugin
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
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxArch, BoxLibc, BoxOs, BoxPathMap, BoxSysInfo, PluginBoxToolingState, PluginBoxToolingStatus};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry, BoxToolingProvisioner, SessionToolingContribution};
use orq_boxes_sync_1::boxes::tooling::types::{ToolingPlugin, ToolingTargetContext};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::date::Date;
use rt::{Promise, Result};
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
    todo!()
}

/// The provisioner (see the module doc), also as `Rc<dyn BoxToolingProvisioner>`.
pub struct BoxToolingProvisionerHandle {
    this: Weak<Self>,
    deps: BoxToolingProvisionerDeps,
}
impl BoxToolingProvisionerHandle {
    /// Every plugin's status in the box (empty before its first provision in this process).
    pub fn tooling_status(&self, box_id: &str) -> Vec<BoxToolingStatusEntry> {
        todo!()
    }
    /// One plugin's status in every box, for `PluginInfo::boxes`.
    pub fn plugin_statuses(&self, plugin_id: &str) -> Vec<PluginBoxToolingStatus> {
        todo!()
    }
    /// Provision in the background (logged, never fails); joins a provision already waiting. Starts when called.
    pub fn request_provision(&self, box_id: &str) -> Promise<()> {
        todo!()
    }
    /// The daemon's workspaces root moved: boxes get preloads that bake in the new one.
    pub fn workspaces_changed(&self) {
        todo!()
    }
    /// The box is gone: drop its status and contributions.
    pub fn forget(&self, box_id: &str) {
        todo!()
    }
    /// Stop reacting to changes and cancel running provisions.
    pub async fn stop(&self) {
        todo!()
    }
    /// Every requested provision has finished (for tests and shutdown).
    pub async fn settled(&self) {
        todo!()
    }
}
#[async_trait(?Send)]
impl BoxToolingProvisioner for BoxToolingProvisionerHandle {
    /// Joins a provision already waiting; what it started carries on when the caller drops it.
    async fn provision(&self, box_id: &str, signal: AbortSignal) -> Result<()> {
        todo!()
    }
    fn contribution(&self, box_id: &str) -> SessionToolingContribution {
        todo!()
    }
}

/// Listens to the plugins and the hub from now on.
pub fn create_box_tooling_provisioner(deps: BoxToolingProvisionerDeps) -> Rc<BoxToolingProvisionerHandle> {
    todo!()
}
