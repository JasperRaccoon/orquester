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
use super::installer::{FetchJson, PerEngine};
use orq_api_5::api_pkg::TsCheckerEngine;
use orq_boxes_sync_1::boxes::tooling::types::ToolingPlugin;
use rt::events::Subscription;
use rt::fetch::FetchFn;
use serde::Serialize;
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

/// The plugin's per-box tooling. Its `on_change` fires only for what a box gets (on/off, the engine, the host's versions), not for job
/// progress.
pub fn create_ts_rust_tooling_plugin(options: TsRustToolingPluginOptions) -> Rc<dyn ToolingPlugin> {
    todo!()
}
