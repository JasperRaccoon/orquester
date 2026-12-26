//! Port of apps/daemon/src/plugins/ts-rust/updater.ts
//!
//! "Better TS Typecheck" as a [`PluginUpdater`]: one target per engine (tsrs, tsc-rs), the active one being the engine plugins.json names when it has a
//! build here, else the platform's default (tsrs where it has one, else tsc-rs). tsc-rs's versions are the record's own fields (as older builds wrote
//! them), tsrs's live under `tsrs`.
use async_trait::async_trait;
use orq_agent_host_checkpoints_1::plugins::catalog::{TS_CHECKER_ENGINE_CATALOG, ts_checker_engine_entry};
use orq_agent_host_checkpoints_1::plugins::errors::{PluginsError, PluginsErrorCode};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{
    HostLibc, InstallTsRustOptions, PerEngine, TS_CHECKER_ENGINE_SPECS, TsCheckerEngineSpec, TsRustInstallError, TsRustInstallStep,
    TsRustInstallerDeps, TsRustRelease, clear_ts_rust_staging, install_ts_rust_release, prune_ts_rust_versions, remove_ts_rust_versions,
    resolve_ts_rust_release, ts_rust_binary_path,
};
use orq_agent_host_checkpoints_1::plugins::updater::{
    PluginEngineVersionsMut, PluginInfoView, PluginRelease, PluginUpdateTarget, PluginUpdater, own_plugin_versions,
};
use orq_api_5::api_pkg::{PluginId, PluginPlatformSupport, TS_CHECKER_ENGINES, TsCheckerEngine};
use orq_config_3::config_pkg::{
    PluginEngineVersions, PluginInstalledVersion, PluginLastError, PluginState, StoredTsCheckerEngine, stored_ts_checker_engine, ts_rust_plugin_dir,
    tsrs_engine_dir,
};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::date::Date;
use rt::{Env, Error, Result, fs};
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
    let package_for = |engine: TsCheckerEngine| TS_CHECKER_ENGINE_SPECS[engine].platform_package(&options.platform, &options.arch, options.libc);
    let platform_packages = PerEngine { tsrs: package_for(TsCheckerEngine::Tsrs), tsc_rs: package_for(TsCheckerEngine::TscRs) };
    Rc::new(Updater(Rc::new(Shared {
        engine_dirs: PerEngine { tsrs: tsrs_engine_dir(&options.base_dir), tsc_rs: ts_rust_plugin_dir(&options.base_dir) },
        default_engine: if platform_packages.tsrs.is_some() { TsCheckerEngine::Tsrs } else { TsCheckerEngine::TscRs },
        platform_packages,
        options,
    })))
}

struct Shared {
    options: TsRustUpdaterOptions,
    engine_dirs: PerEngine<String>,
    platform_packages: PerEngine<Option<String>>,
    default_engine: TsCheckerEngine,
}

/// One engine of the updater.
struct EngineTarget {
    shared: Rc<Shared>,
    engine: TsCheckerEngine,
}
impl EngineTarget {
    fn spec(&self) -> &'static TsCheckerEngineSpec {
        TS_CHECKER_ENGINE_SPECS[self.engine]
    }
    fn dir(&self) -> &str {
        &self.shared.engine_dirs[self.engine]
    }
}
#[async_trait(?Send)]
impl PluginUpdateTarget for EngineTarget {
    fn name(&self) -> &str {
        self.engine.as_str()
    }
    fn available(&self) -> bool {
        self.shared.platform_packages[self.engine].is_some()
    }
    fn versions(&self, state: &PluginState) -> PluginEngineVersions {
        engine_versions(state, self.engine)
    }
    fn versions_in<'a>(&self, state: &'a mut PluginState) -> PluginEngineVersionsMut<'a> {
        engine_versions_in(state, self.engine)
    }
    async fn has_files(&self, version: &str) -> Result<bool> {
        Ok(is_file(&ts_rust_binary_path(self.spec(), self.dir(), version, Some(&self.shared.options.platform))).await)
    }
    async fn resolve(&self, signal: AbortSignal, pinned: Option<&str>) -> Result<Rc<dyn PluginRelease>> {
        let Some(platform_package) = &self.shared.platform_packages[self.engine] else {
            return Err(TsRustInstallError::new(TsRustInstallStep::Registry, format!("{} has no build here", self.engine)).into());
        };
        let fetch_json = &self.shared.options.installer.fetch_json;
        Ok(Rc::new(resolve_ts_rust_release(self.spec(), platform_package, fetch_json, signal, pinned).await?))
    }
    async fn install(&self, release: Rc<dyn PluginRelease>, signal: AbortSignal) -> Result<PluginInstalledVersion> {
        let release = release.downcast_ref::<TsRustRelease>().ok_or_else(|| Error::type_error("not a ts-rust release"))?;
        let TsRustUpdaterOptions { platform, env, installer, .. } = &self.shared.options;
        let options = InstallTsRustOptions { platform: Some(platform.clone()), env: env.clone(), signal, ..Default::default() };
        install_ts_rust_release(self.spec(), self.dir(), release, installer, options).await
    }
    async fn prune(&self, keep: &[String]) -> Result<()> {
        prune_ts_rust_versions(self.dir(), keep).await
    }
}

struct Updater(Rc<Shared>);
impl TsRustUpdater for Updater {
    fn platform_packages(&self) -> &PerEngine<Option<String>> {
        &self.0.platform_packages
    }
    fn default_engine(&self) -> TsCheckerEngine {
        self.0.default_engine
    }
    fn active_engine(&self, state: &PluginState) -> TsCheckerEngine {
        let stored = stored_ts_checker_engine(state).map(|stored| match stored {
            StoredTsCheckerEngine::Tsrs => TsCheckerEngine::Tsrs,
            StoredTsCheckerEngine::TscRs => TsCheckerEngine::TscRs,
        });
        stored.filter(|stored| self.0.platform_packages[*stored].is_some()).unwrap_or(self.0.default_engine)
    }
    fn unsupported_engine(&self, engine: TsCheckerEngine) -> PluginsError {
        let TsRustUpdaterOptions { platform, arch, .. } = &self.0.options;
        PluginsError::new(409, PluginsErrorCode::PluginUnsupported, format!("{engine} has no build for {platform}/{arch}."))
    }
}
#[async_trait(?Send)]
impl PluginUpdater for Updater {
    fn id(&self) -> PluginId {
        PluginId::TsRust
    }
    fn check_failed_message(&self) -> &str {
        "TypeScript engine update check failed"
    }
    fn supported(&self) -> bool {
        TS_CHECKER_ENGINES.iter().any(|engine| self.0.platform_packages[*engine].is_some())
    }
    fn unsupported(&self) -> PluginsError {
        let TsRustUpdaterOptions { platform, arch, .. } = &self.0.options;
        PluginsError::new(409, PluginsErrorCode::PluginUnsupported, format!("Neither tsrs nor tsc-rs has a build for {platform}/{arch}."))
    }
    fn target(&self, state: &PluginState) -> Rc<dyn PluginUpdateTarget> {
        Rc::new(EngineTarget { shared: self.0.clone(), engine: self.active_engine(state) })
    }
    async fn clear_staging(&self) -> Result<()> {
        for engine in TS_CHECKER_ENGINES {
            if let Err(error) = clear_ts_rust_staging(&self.0.engine_dirs[*engine]).await {
                self.0.options.logger.warn(&format!("Failed to empty the {engine} staging dir {error:?}"));
            }
        }
        Ok(())
    }
    fn clear_records(&self, state: &mut PluginState) {
        let clear = |versions: PluginEngineVersionsMut<'_>| {
            *versions.current = None;
            *versions.previous = None;
            *versions.skipped_version = None;
        };
        clear(state.into());
        if let Some(tsrs) = &mut state.tsrs {
            clear(tsrs.into());
        }
    }
    async fn remove_files(&self) -> Result<()> {
        // preload.cjs stays: sessions started while the plugin was on still require it.
        for engine in TS_CHECKER_ENGINES {
            remove_ts_rust_versions(&self.0.engine_dirs[*engine]).await?;
        }
        Ok(())
    }
    fn error_record(&self, error: &Error, at: &str, _version: Option<&str>) -> PluginLastError {
        let step = error.downcast_ref::<TsRustInstallError>().map_or("check", |error| error.step.as_str());
        PluginLastError { at: at.to_owned(), step: step.to_owned(), message: error.message().to_owned(), ..Default::default() }
    }
    fn view(&self, state: &PluginState) -> PluginInfoView {
        let engine = self.active_engine(state);
        let platform = |id| {
            if self.0.platform_packages[id].is_none() { PluginPlatformSupport::Unsupported } else { PluginPlatformSupport::Supported }
        };
        PluginInfoView {
            source: Some(ts_checker_engine_entry(engine).source.into()),
            engine: Some(engine),
            engines: Some(TS_CHECKER_ENGINE_CATALOG.iter().map(|option| option.info(platform(option.id))).collect()),
        }
    }
    fn now(&self) -> Date {
        (self.0.options.installer.now)()
    }
}

/// An engine's versions in a ts-rust record: tsc-rs's are the record's own fields, tsrs's under `tsrs`.
pub fn engine_versions(state: &PluginState, engine: TsCheckerEngine) -> PluginEngineVersions {
    match engine {
        TsCheckerEngine::Tsrs => state.tsrs.clone().unwrap_or_default(),
        TsCheckerEngine::TscRs => own_plugin_versions(state),
    }
}

/// [`engine_versions`] to write to: tsrs's sub-record is created when the record has none yet.
fn engine_versions_in(state: &mut PluginState, engine: TsCheckerEngine) -> PluginEngineVersionsMut<'_> {
    match engine {
        TsCheckerEngine::Tsrs => state.tsrs.get_or_insert_default().into(),
        TsCheckerEngine::TscRs => state.into(),
    }
}

async fn is_file(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|info| info.is_file())
}
