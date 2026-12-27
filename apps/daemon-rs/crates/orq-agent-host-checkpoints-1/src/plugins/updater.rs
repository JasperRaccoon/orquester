//! Port of apps/daemon/src/plugins/updater.ts
//!
//! What `PluginsService` needs from a plugin it downloads and keeps up to date (`updates: true` in the catalog). The service owns
//! plugins.json, the job queue, the hourly timer, rollback and the last error; an updater says where the plugin's versions live in its
//! record, what "latest" is, and how one release is installed, checked for and removed.
//!
//! "Better TS Typecheck" (`ts_rust/updater.rs`) has one target per engine; "Knowledge Graph" (`knowledge/install/updater.rs`) has one.
use super::errors::PluginsError;
use super::ts_rust::installer::TsRustRelease;
use async_trait::async_trait;
use orq_api_5::api_pkg::{PluginEngineInfo, PluginId, PluginSource, TsCheckerEngine};
use orq_config_3::config_pkg::{PluginEngineVersions, PluginInstalledVersion, PluginLastError, PluginState};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{Error, Result};
use std::any::Any;
use std::rc::Rc;

/// A release a target resolved: what its `install` downloads. TS's type parameter of [`PluginUpdateTarget`]: a target's `install` gets back
/// what its own `resolve` answered, and reads it with [`downcast_ref`](trait.PluginRelease.html#method.downcast_ref).
pub trait PluginRelease: Any {
    fn version(&self) -> &str;
}
impl dyn PluginRelease {
    /// The target's own release type.
    pub fn downcast_ref<T: PluginRelease>(&self) -> Option<&T> {
        (self as &dyn Any).downcast_ref()
    }
}
impl PluginRelease for TsRustRelease {
    fn version(&self) -> &str {
        &self.version
    }
}

/// A target's versions inside a plugin's record, to write: the record's own fields, or a sub-record's.
pub struct PluginEngineVersionsMut<'a> {
    pub current: &'a mut Option<PluginInstalledVersion>,
    pub previous: &'a mut Option<PluginInstalledVersion>,
    pub skipped_version: &'a mut Option<String>,
    pub last_check_at: &'a mut Option<String>,
    pub last_error: &'a mut Option<PluginLastError>,
}
impl<'a> From<&'a mut PluginState> for PluginEngineVersionsMut<'a> {
    fn from(state: &'a mut PluginState) -> Self {
        Self {
            current: &mut state.current,
            previous: &mut state.previous,
            skipped_version: &mut state.skipped_version,
            last_check_at: &mut state.last_check_at,
            last_error: &mut state.last_error,
        }
    }
}
impl<'a> From<&'a mut PluginEngineVersions> for PluginEngineVersionsMut<'a> {
    fn from(versions: &'a mut PluginEngineVersions) -> Self {
        Self {
            current: &mut versions.current,
            previous: &mut versions.previous,
            skipped_version: &mut versions.skipped_version,
            last_check_at: &mut versions.last_check_at,
            last_error: &mut versions.last_error,
        }
    }
}
/// The record's own version fields, to read (TS reads the record itself). `extra` stays empty.
pub fn own_plugin_versions(state: &PluginState) -> PluginEngineVersions {
    PluginEngineVersions {
        current: state.current.clone(),
        previous: state.previous.clone(),
        skipped_version: state.skipped_version.clone(),
        last_check_at: state.last_check_at.clone(),
        last_error: state.last_error.clone(),
        ..Default::default()
    }
}

/// The set of versions one check works on (ts-rust: one engine). A check keeps the target it started with, so its outcome is recorded where
/// it began.
#[async_trait(?Send)]
pub trait PluginUpdateTarget {
    /// In log lines: "tsrs", "myKG".
    fn name(&self) -> &str;
    /// Whether this host has a build of the target; a check stops before anything when not.
    fn available(&self) -> bool;
    /// The target's versions in the plugin's record (read only).
    fn versions(&self, state: &PluginState) -> PluginEngineVersions;
    /// The same, to write: created in `state` when missing.
    fn versions_in<'a>(&self, state: &'a mut PluginState) -> PluginEngineVersionsMut<'a>;
    /// Whether `version`'s files are in place and usable; false makes a check repair it.
    async fn has_files(&self, version: &str) -> Result<bool>;
    /// Whether `version` is installed and runs, though `has_files` may want it repaired (Knowledge Graph: installed with an older prompt
    /// overlay): what rollback and "keep it as previous" ask. `has_files` by default.
    async fn has_installed(&self, version: &str) -> Result<bool> {
        self.has_files(version).await
    }
    /// The version a first install (no current version in the record) installs, resolved as `pinned`; later checks resolve the latest. The
    /// latest from the start when `None`.
    fn first_install(&self) -> Option<&str> {
        None
    }
    /// The latest release, or `pinned` exactly.
    async fn resolve(&self, signal: AbortSignal, pinned: Option<&str>) -> Result<Rc<dyn PluginRelease>>;
    /// Install `release` (staged, verified, smoke-tested, renamed into place): one this target resolved.
    async fn install(&self, release: Rc<dyn PluginRelease>, signal: AbortSignal) -> Result<PluginInstalledVersion>;
    /// Delete every installed version not named in `keep`.
    async fn prune(&self, keep: &[String]) -> Result<()>;
}

/// Fields of `PluginInfo` an updater sets itself (ts-rust: the engine's source, `engine`, `engines`); `None` keeps the service's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginInfoView {
    pub source: Option<PluginSource>,
    pub engine: Option<TsCheckerEngine>,
    pub engines: Option<Vec<PluginEngineInfo>>,
}

/// One downloaded plugin.
#[async_trait(?Send)]
pub trait PluginUpdater {
    fn id(&self) -> PluginId;
    /// "TypeScript engine update check failed": logged when a check fails past its own recording.
    fn check_failed_message(&self) -> &str;
    /// When true, a scheduled check does not retry a release whose install failed last time (`last_error.version`) while a working version is
    /// installed; a manual check does. The same holds for the hourly check of a current version that runs (`has_installed`) but failed its
    /// repair (`has_files` false): start, turning on and a manual check retry it. For a plugin whose install is a large download.
    fn skip_failed_on_schedule(&self) -> bool {
        false
    }
    /// Whether this host has a build at all (turning on and checks are refused when not).
    fn supported(&self) -> bool;
    /// The refusal for `supported() == false`.
    fn unsupported(&self) -> PluginsError;
    /// The target the record points at now.
    fn target(&self, state: &PluginState) -> Rc<dyn PluginUpdateTarget>;
    /// Empty the staging dirs (whatever is in them was left by a daemon that stopped mid-install).
    async fn clear_staging(&self) -> Result<()>;
    /// "Remove downloads": forget every installed version in the record (keep everything else).
    fn clear_records(&self, state: &mut PluginState);
    /// "Remove downloads": delete the installed files.
    async fn remove_files(&self) -> Result<()>;
    /// The `last_error` to record for a failed check of `version` (`None` when it failed before one was known).
    fn error_record(&self, error: &Error, at: &str, version: Option<&str>) -> PluginLastError;
    /// Fields of `PluginInfo` the updater sets itself.
    fn view(&self, state: &PluginState) -> PluginInfoView;
    fn now(&self) -> Date;
}
