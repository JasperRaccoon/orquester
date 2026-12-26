//! Port of apps/daemon/src/plugins/ts-rust/updater.ts
//!
//! "Better TS Typecheck" as a [`PluginUpdater`]: one target per engine (tsrs, tsc-rs), the active one being the engine plugins.json names when it has a
//! build here, else the platform's default (tsrs where it has one, else tsc-rs). tsc-rs's versions are the record's own fields (as older builds wrote
//! them), tsrs's live under `tsrs`.
use orq_agent_host_checkpoints_1::plugins::errors::PluginsError;
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{HostLibc, PerEngine, TsRustInstallerDeps};
use orq_agent_host_checkpoints_1::plugins::updater::{PluginUpdater, own_plugin_versions};
use orq_api_5::api_pkg::TsCheckerEngine;
use orq_config_3::config_pkg::{PluginEngineVersions, PluginState};
use rt::Env;
use rt::console::Logger;
use std::rc::Rc;

/// Options of [`create_ts_rust_updater`].
#[derive(Clone)]
pub struct TsRustUpdaterOptions {
    pub base_dir: String,
    /// Node's names.
    pub platform: String,
    pub arch: String,
    pub libc: HostLibc,
    pub installer: TsRustInstallerDeps,
    /// The daemon's env, which the smoke test runs with (minus `ORQUESTER_*`).
    pub env: Env,
    /// Only `warn` is used.
    pub logger: Rc<dyn Logger>,
}

/// ts-rust's updater.
pub trait TsRustUpdater: PluginUpdater {
    /// Each engine's platform package for this host, or `None` where it has no build.
    fn platform_packages(&self) -> &PerEngine<Option<String>>;
    /// The engine used when plugins.json names none with a build here.
    fn default_engine(&self) -> TsCheckerEngine;
    /// The engine `state` names when it has a build here, else the platform's default.
    fn active_engine(&self, state: &PluginState) -> TsCheckerEngine;
    /// TS `unsupported(engine)`: the refusal for one engine without a build here ([`PluginUpdater::unsupported`] is every engine's).
    fn unsupported_engine(&self, engine: TsCheckerEngine) -> PluginsError;
}

/// The updater of "Better TS Typecheck".
pub fn create_ts_rust_updater(options: TsRustUpdaterOptions) -> Rc<dyn TsRustUpdater> {
    todo!()
}

/// An engine's versions in a ts-rust record: tsc-rs's are the record's own fields, tsrs's under `tsrs`.
pub fn engine_versions(state: &PluginState, engine: TsCheckerEngine) -> PluginEngineVersions {
    match engine {
        TsCheckerEngine::Tsrs => state.tsrs.clone().unwrap_or_default(),
        TsCheckerEngine::TscRs => own_plugin_versions(state),
    }
}
