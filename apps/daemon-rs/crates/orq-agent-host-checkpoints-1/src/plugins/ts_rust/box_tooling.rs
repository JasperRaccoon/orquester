//! Port of apps/daemon/src/plugins/ts-rust/box-tooling.ts
//!
//! Better TS Typecheck in boxes (Ephemeral AI VMs spec §10): the plugin's [`ToolingPlugin`] for the box tooling provisioner
//! (`boxes/tooling/`).
//!
//! - **Engine per target.** The engine plugins.json names when it has a build for the box, else the box's default: tsrs where it has one
//!   (Linux glibc and musl on x64 and arm64, Apple Silicon macOS), else tsc-rs (Windows, Intel macOS). tsc-rs's Linux build is statically
//!   linked, so one package serves glibc and musl. A Windows box gets tsc-rs even when the host runs tsrs.
//! - **Version.** The host's current version of that engine, so a box follows the host's updates and rollbacks; the registry's latest when the
//!   host has none of that engine (a tsrs host's Windows box).
//! - **Release.** Resolved from the npm registry for the box's platform package exactly as the host installer does
//!   (`resolve_ts_rust_release`: https tarball, sha512 integrity required).
//! - **Files.** The box preload (`render_ts_rust_box_preload`, box paths and the box's workspaces root) and a state file
//!   `{ enabled, engine, version }` the preload reads instead of the host's plugins.json. While the plugin is off only the state file is
//!   written, saying so; the preload is never deleted (sessions started while it was on still `--require` it).
use super::installer::{FetchJson, HostLibc, PerEngine, TS_CHECKER_ENGINE_SPECS, resolve_ts_rust_release, ts_rust_installer_deps_with_fetch};
use super::preload::{TsRustBoxPreloadOptions, render_ts_rust_box_preload};
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxLibc, TS_CHECKER_ENGINES, TS_RUST_PLUGIN_ID, TsCheckerEngine};
use orq_boxes_1::boxes::contracts::{SessionToolingContribution, ToolTarget};
use orq_boxes_sync_1::boxes::tooling::types::{
    ToolArchive, ToolArtifact, ToolSmokeTest, ToolingFile, ToolingPlan, ToolingPlugin, ToolingStep, ToolingStepError, ToolingTargetContext,
};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::fetch::FetchFn;
use rt::{Result, json};
use serde::Serialize;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// ts-rust's state as boxes need it (`PluginsService::ts_rust_tooling_state`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TsRustToolingState {
    pub enabled: bool,
    /// The engine plugins.json names, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<TsCheckerEngine>,
    /// The host's current version of each engine.
    pub current: PerEngine<Option<String>>,
}

/// What the plugin reads from the plugins service.
pub trait TsRustToolingSource {
    /// `None` while plugins.json does not read.
    fn ts_rust_tooling_state(&self) -> Option<TsRustToolingState>;
    /// `events.on("changed", listener)`: after every plugin state or job change. `off()` on the answer is `events.off`.
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// The box preload's name under `tooling/ts-rust/`.
pub const TS_RUST_BOX_PRELOAD: &str = "preload.cjs";
/// The box state file's name under `tooling/ts-rust/`.
pub const TS_RUST_BOX_STATE: &str = "state.json";

struct TsRustTargetEngines {
    /// Each engine's platform package for the target, or `None` where it has no build.
    packages: PerEngine<Option<String>>,
    supported: Vec<TsCheckerEngine>,
    /// tsrs where it has a build, else tsc-rs; `None` when neither has one.
    default_engine: Option<TsCheckerEngine>,
}

fn ts_rust_target_engines(target: &ToolTarget) -> TsRustTargetEngines {
    let libc = if target.libc == Some(BoxLibc::Musl) { HostLibc::Musl } else { HostLibc::Glibc };
    let package_for = |engine| TS_CHECKER_ENGINE_SPECS[engine].platform_package(target.os.as_str(), target.arch.as_str(), libc);
    let packages = PerEngine { tsrs: package_for(TsCheckerEngine::Tsrs), tsc_rs: package_for(TsCheckerEngine::TscRs) };
    let supported = TS_CHECKER_ENGINES.iter().copied().filter(|engine| packages[*engine].is_some()).collect();
    let default_engine = [TsCheckerEngine::Tsrs, TsCheckerEngine::TscRs].into_iter().find(|engine| packages[*engine].is_some());
    TsRustTargetEngines { packages, supported, default_engine }
}

/// The engine a box runs: `stored` when it has a build for the target, else the target's default.
fn ts_rust_engine_for_target(engines: &TsRustTargetEngines, stored: Option<TsCheckerEngine>) -> Option<TsCheckerEngine> {
    stored.filter(|engine| engines.packages[*engine].is_some()).or(engines.default_engine)
}

/// What [`create_ts_rust_tooling_plugin`] is built with.
#[derive(Clone)]
pub struct TsRustToolingPluginOptions {
    pub source: Rc<dyn TsRustToolingSource>,
    /// Registry access; built over `fetch` by default.
    pub registry: Option<FetchJson>,
    /// Default: the global fetch.
    pub fetch: Option<FetchFn>,
}
impl TsRustToolingPluginOptions {
    /// Over the real registry.
    pub fn new(source: Rc<dyn TsRustToolingSource>) -> Self {
        Self { source, registry: None, fetch: None }
    }
}

struct TsRustToolingPlugin {
    source: Rc<dyn TsRustToolingSource>,
    registry: FetchJson,
}

/// Only what a box gets counts: on/off, the engine, the host's versions, not job progress.
fn fingerprint(source: &dyn TsRustToolingSource) -> String {
    json::stringify(&source.ts_rust_tooling_state())
}

#[async_trait(?Send)]
impl ToolingPlugin for TsRustToolingPlugin {
    fn id(&self) -> &str {
        TS_RUST_PLUGIN_ID
    }

    async fn plan(&self, context: &ToolingTargetContext, signal: AbortSignal) -> Result<ToolingPlan> {
        let Some(state) = self.source.ts_rust_tooling_state() else {
            // The host preload runs the real tsc then too; the box keeps what it had until the file reads.
            return Err(ToolingStepError::new(ToolingStep::Resolve, "plugins.json does not read").into());
        };
        let target = &context.target;
        let engines = ts_rust_target_engines(target);
        let chosen = ts_rust_engine_for_target(&engines, state.engine);
        let Some((engine, platform_package)) = chosen.and_then(|engine| Some((engine, engines.packages[engine].as_ref()?))) else {
            let libc = target.libc.map(|libc| format!(" ({libc})")).unwrap_or_default();
            return Ok(ToolingPlan::Unsupported { message: format!("Neither tsrs nor tsc-rs has a build for {}/{}{libc}.", target.os, target.arch) });
        };
        let state_path = context.path.join(&[&context.plugin_dir, TS_RUST_BOX_STATE]);
        let state_file = |content| ToolingFile { path: state_path.clone(), content: format!("{}\n", json::stringify(&content)), mode: None };
        if !state.enabled {
            return Ok(ToolingPlan::Off { files: vec![state_file(json!({ "enabled": false }))] });
        }
        let spec = TS_CHECKER_ENGINE_SPECS[engine];
        let release = resolve_ts_rust_release(spec, platform_package, &self.registry, signal, state.current[engine].as_deref())
            .await
            .map_err(|error| ToolingStepError::new(ToolingStep::Resolve, error.message()))?;
        let preload_path = context.path.join(&[&context.plugin_dir, TS_RUST_BOX_PRELOAD]);
        let preload = render_ts_rust_box_preload(&TsRustBoxPreloadOptions {
            os: target.os,
            state_path: state_path.clone(),
            workspaces_roots: context.workspaces_roots.clone(),
            versions_dirs: PerEngine { tsrs: context.versions_dir("tsrs"), tsc_rs: context.versions_dir("tsc-rs") },
            supported_engines: engines.supported,
        })?;
        Ok(ToolingPlan::Install {
            summary: format!("{engine} {}", release.version),
            // The preload first: the state file is what turns it on.
            files: vec![
                ToolingFile { path: preload_path.clone(), content: preload, mode: None },
                state_file(json!({ "enabled": true, "engine": engine, "version": release.version })),
            ],
            artifacts: vec![ToolArtifact {
                tool: engine.to_string(),
                version: release.version,
                url: release.tarball,
                integrity: release.integrity,
                archive: ToolArchive::TarGz,
                strip_prefix: spec.package_dir.to_owned(),
                entry: spec.binary_name(target.os.as_str()).to_owned(),
                smoke_test: ToolSmokeTest { args: vec!["--version".to_owned()], expect_line_prefix: "Version ".to_owned(), timeout_ms: None },
            }],
            contribution: SessionToolingContribution { node_require: vec![preload_path], ..Default::default() },
        })
    }

    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let source = self.source.clone();
        let last = RefCell::new(fingerprint(&*source));
        self.source.on_changed(Rc::new(move || {
            let next = fingerprint(&*source);
            if *last.borrow() == next {
                return;
            }
            last.replace(next);
            listener();
        }))
    }
}

/// The plugin's per-box tooling. Its `on_change` fires only for what a box gets (on/off, the engine, the host's versions), not for job
/// progress.
pub fn create_ts_rust_tooling_plugin(options: TsRustToolingPluginOptions) -> Rc<dyn ToolingPlugin> {
    let TsRustToolingPluginOptions { source, registry, fetch } = options;
    let registry = registry.unwrap_or_else(|| ts_rust_installer_deps_with_fetch(fetch).fetch_json);
    Rc::new(TsRustToolingPlugin { source, registry })
}
