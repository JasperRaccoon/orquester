//! Port of apps/daemon/src/devices/toolchain/index.ts: the device toolchain on this host (devices spec §5). The pinned npm tools
//! (`expo-device-hub`, `agent-device`, `tool-versions.json`) under `devicesToolsDir`, and the Android SDK, system image and AVDs
//! under `androidSdkDir` / `androidAvdDir`, all run with the appdir's private environment (`android/env.rs`).
//!
//! - npm tools (`npm_tools.rs`): staging dir + `.install-complete` sentinel + rename, one lock per tool, all but the current and
//!   previous version pruned; the hub's scrcpy-server jar pre-seeded from a pinned, checksummed download.
//! - Android (`android_sdk.rs`): cmdline-tools (pinned URL + SHA-256), `sdkmanager --licenses` (the owner's Install click is the
//!   acceptance), `platform-tools`, `emulator`, the API 35 image; one AVD per profile with a tuned `config.ini`. Golden snapshots
//!   need a running emulator and are made by the local host (`android/golden.rs`) the first time a profile is opened.
//!
//! Every step is idempotent: what is installed is skipped, so a failed or cancelled setup resumes.
//!
//! `download`, `lock` and `npm_tools` are `orq_devices_1::devices::toolchain`'s.
pub mod android_sdk;
pub mod macos;

use async_trait::async_trait;
use indexmap::IndexMap;
use orq_devices_1::devices::android::env::AndroidLayout;
use orq_devices_1::devices::android::exec::ExecFn;
use orq_devices_1::devices::host::ProgressFn;
use orq_devices_1::devices::toolchain::download::DownloadFn;
use rt::Env;
use rt::abort::AbortSignal;
use rt::console::Logger;
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use std::sync::LazyLock;

rt::string_enum! {
    /// The npm tools the daemon pins.
    pub enum DeviceToolName {
        ExpoDeviceHub = "expo-device-hub",
        AgentDevice = "agent-device",
    }
}

pub const DEVICE_TOOL_NAMES: &[DeviceToolName] = DeviceToolName::ALL;

/// `tool-versions.json`: name → pinned version. `DEVICE_TOOL_VERSIONS[&name]`: every tool has one (compiled in, so reading it cannot
/// fail at run time).
pub static DEVICE_TOOL_VERSIONS: LazyLock<IndexMap<DeviceToolName, String>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../../../../assets/devices/tool-versions.json")).expect("the shipped tool-versions.json"));

/// One pinned tool's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolStatus {
    pub name: DeviceToolName,
    /// The pinned version.
    pub version: String,
    pub installed: bool,
    /// Its install dir (`<devicesToolsDir>/<name>@<version>`) when installed.
    pub path: Option<String>,
}

/// One SDK package's state: `cmdline-tools`, `platform-tools`, `emulator`, the system image package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidPackageStatus {
    pub id: String,
    pub installed: bool,
}

/// Whether a profile's AVD and its golden snapshot are current.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvdStatus {
    pub created: bool,
    pub snapshot: bool,
    /// Made for an older config; remade on next open. Written only when true.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub outdated: bool,
}

/// [`AndroidSdkStatus::avds`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidAvdStatus {
    pub profile: String,
    #[serde(flatten)]
    pub status: AvdStatus,
}

/// The Android SDK's state, for the local host's readiness.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidSdkStatus {
    pub packages: Vec<AndroidPackageStatus>,
    /// Profiles with an AVD, and whether each has its golden snapshot.
    pub avds: Vec<AndroidAvdStatus>,
}

/// The toolchain seam every host uses (box hosts: the pinned tools on this machine).
#[async_trait(?Send)]
pub trait DeviceToolchain {
    /// Every pinned tool's state.
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>>;
    /// Install the pinned version when missing; answers its install dir.
    async fn ensure_tool(&self, name: DeviceToolName, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<String>;
    /// The executable of an installed tool (`node_modules/.bin/<bin>`), or `None`.
    fn tool_bin(&self, name: DeviceToolName) -> Option<String>;
    /// The Android SDK's state.
    async fn android_status(&self, profiles: &[String]) -> rt::Result<AndroidSdkStatus>;
    /// Install the SDK packages and system image, create the AVDs (golden snapshots: the local host, lazily).
    async fn ensure_android(&self, profiles: &[String], signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<()>;
}

/// The options of [`LocalDeviceToolchain::ensure_avd`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnsureAvdOptions {
    /// Remake it even when it is current.
    pub force: bool,
}

/// The full local toolchain the local Android host drives step by step. An `Rc<dyn LocalDeviceToolchain>` coerces to
/// `Rc<dyn DeviceToolchain>`.
#[async_trait(?Send)]
pub trait LocalDeviceToolchain: DeviceToolchain {
    /// The installed tool's entry module, run as `node <entry>` (no PATH lookup of `node`), or `None`.
    fn tool_entry(&self, name: DeviceToolName) -> Option<String>;
    /// cmdline-tools, licences, platform-tools and emulator.
    async fn ensure_android_sdk(&self, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<()>;
    /// The API 35 system image (needs the SDK).
    async fn ensure_system_image(&self, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<()>;
    /// A profile's AVD, made again when its hardware changed. The caller makes sure none of its instances runs.
    async fn ensure_avd(&self, profile_id: &str, signal: &AbortSignal, options: EnsureAvdOptions) -> rt::Result<()>;
    /// Whether the AVD and its golden snapshot are current.
    async fn avd_status(&self, profile_id: &str) -> rt::Result<AvdStatus>;
    /// The installed emulator's revision (part of a golden snapshot's identity).
    async fn emulator_revision(&self) -> rt::Result<Option<String>>;
    /// The appdir's paths.
    fn layout(&self) -> &AndroidLayout;
    /// The tools' private environment.
    fn env(&self) -> &Env;
}

/// What [`create_device_toolchain`] needs.
#[derive(Clone)]
pub struct DeviceToolchainDeps {
    pub app_dir: String,
    pub env: Env,
    pub logger: Rc<dyn Logger>,
    /// Tests: the program runner, the downloader and the node binary.
    pub exec: Option<ExecFn>,
    pub download: Option<DownloadFn>,
    /// Absent: `rt::process::node_path()`.
    pub node_path: Option<String>,
    /// Absent: the npm next to `node_path`; `Some(None)`: there is none.
    pub npm_cli: Option<Option<String>>,
}
impl DeviceToolchainDeps {
    /// The daemon's: every seam at its default.
    pub fn new(app_dir: impl Into<String>, env: Env, logger: Rc<dyn Logger>) -> Self {
        Self { app_dir: app_dir.into(), env, logger, exec: None, download: None, node_path: None, npm_cli: None }
    }
}

/// The local toolchain over one appdir.
pub fn create_device_toolchain(deps: DeviceToolchainDeps) -> Rc<dyn LocalDeviceToolchain> {
    todo!()
}
