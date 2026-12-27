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

use android_sdk::{
    CreateAvdDeps, SDK_PACKAGES, SdkDeps, SdkPaths, SdkProgressFn, accept_licenses, avd_outdated, avd_ready, create_avd, golden_ready, install_cmdline_tools,
    install_sdk_packages, package_installed, package_revision,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{ANDROID_SYSTEM_IMAGE, DevicePlatform, DeviceProfile, device_profile};
use orq_devices_1::devices::android::env::{AndroidEnvOptions, AndroidLayout, adb_server_port, android_layout, build_android_env};
use orq_devices_1::devices::android::exec::{ExecFn, exec_file_fn};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::{DeviceHostProgress, DeviceHostProgressState, ProgressFn};
use orq_devices_1::devices::toolchain::download::{DownloadFn, download_pinned_fn};
use orq_devices_1::devices::toolchain::npm_tools::{NpmInstallDeps, ToolEntry, find_npm_cli, install_npm_tool, is_tool_installed, tool_dir};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fs::{self, MkdirOptions};
use rt::path::join;
use rt::{Env, Error, num};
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

/// An Android profile.
fn profile_of(id: &str) -> rt::Result<&'static DeviceProfile> {
    let profile = device_profile(id).filter(|profile| profile.platform == DevicePlatform::Android);
    profile.ok_or_else(|| DeviceError::new(DeviceErrorCodeOrGeneric::InvalidArgument, format!("{id} is not an Android profile.")).into())
}

/// An install step failed: the message is for the owner (Settings → Devices shows it).
fn failed(what: &str, error: Error) -> Error {
    if error.is::<DeviceError>() {
        return error;
    }
    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, format!("{what} failed: {}", error.message())).into()
}

/// The install step `what` failed: because it was cancelled, or for its own reason.
fn install_error(what: &str, error: Error, signal: &AbortSignal) -> Error {
    if signal.aborted() {
        return DeviceError::new(DeviceErrorCodeOrGeneric::Cancelled, "The install was cancelled.").into();
    }
    failed(what, error)
}

/// One step's progress reports.
#[derive(Clone)]
struct Step {
    step: String,
    label: String,
    on_progress: Option<ProgressFn>,
}
impl Step {
    fn new(step: impl Into<String>, label: impl Into<String>, on_progress: Option<ProgressFn>) -> Self {
        Self { step: step.into(), label: label.into(), on_progress }
    }
    fn report(&self, state: DeviceHostProgressState, detail: Option<String>, log_line: Option<&str>) {
        if let Some(on_progress) = &self.on_progress {
            on_progress(DeviceHostProgress { detail, log_line: log_line.map(str::to_owned), ..DeviceHostProgress::new(&self.step, &self.label, state) });
        }
    }
    fn running(&self, detail: Option<String>) {
        self.report(DeviceHostProgressState::Running, detail, None);
    }
    fn done(&self, detail: Option<String>) {
        self.report(DeviceHostProgressState::Done, detail, None);
    }
    fn failed(&self) {
        self.report(DeviceHostProgressState::Failed, None, None);
    }
    /// sdkmanager's progress, as `detail` of the percentage.
    fn lines(&self, detail: impl Fn(i64) -> String + 'static) -> SdkProgressFn {
        let step = self.clone();
        Rc::new(move |percent, line| step.report(DeviceHostProgressState::Running, percent.map(&detail), Some(line)))
    }
}

#[derive(Clone)]
struct Toolchain {
    layout: AndroidLayout,
    env: Env,
    node_path: String,
    npm_cli: Option<String>,
    paths: SdkPaths,
    sdk_deps: SdkDeps,
}
impl Toolchain {
    async fn prepare_dirs(&self) -> rt::Result<()> {
        let layout = &self.layout;
        fs::mkdir(&layout.devices, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        for dir in [&layout.tmp, &layout.home, &layout.android_user, &layout.downloads, &layout.npm_cache, &layout.logs] {
            fs::mkdir(dir, MkdirOptions::RECURSIVE).await?;
        }
        fs::mkdir(&layout.runtime, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        Ok(())
    }
    /// The tool's install dir, when it is installed.
    fn installed_dir(&self, name: DeviceToolName) -> Option<String> {
        let version = &DEVICE_TOOL_VERSIONS[&name];
        is_tool_installed(&self.layout.tools, name.as_str(), version).then(|| tool_dir(&self.layout.tools, name.as_str(), version))
    }
    fn tool_file(&self, name: DeviceToolName, file: impl Fn(&ToolEntry) -> &'static str) -> Option<String> {
        Some(join(&[&self.installed_dir(name)?, file(ToolEntry::of(name.as_str())?)]))
    }
    fn package_installed(&self, id: &str) -> bool {
        package_installed(&self.layout.sdk, id)
    }
}

#[async_trait(?Send)]
impl DeviceToolchain for Toolchain {
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>> {
        let status = |name: &DeviceToolName| {
            let path = self.installed_dir(*name);
            DeviceToolStatus { name: *name, version: DEVICE_TOOL_VERSIONS[name].clone(), installed: path.is_some(), path }
        };
        Ok(DEVICE_TOOL_NAMES.iter().map(status).collect())
    }

    async fn ensure_tool(&self, name: DeviceToolName, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<String> {
        let version = &DEVICE_TOOL_VERSIONS[&name];
        if let Some(dir) = self.installed_dir(name) {
            return Ok(dir);
        }
        let Some(npm_cli) = self.npm_cli.clone().filter(|cli| !cli.is_empty()) else {
            let message = format!("npm was not found next to {}; reinstall Node.js with npm.", self.node_path);
            return Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message).into());
        };
        self.prepare_dirs().await?;
        let step = Step::new(format!("tool:{name}"), format!("Installing {name} {version}"), on_progress);
        step.running(None);
        let SdkDeps { exec, download, env, downloads, .. } = self.sdk_deps.clone();
        let deps = NpmInstallDeps { exec, download, node_path: self.node_path.clone(), npm_cli, env, downloads };
        let on_line: Rc<dyn Fn(&str)> = Rc::new({
            let step = step.clone();
            move |line| step.report(DeviceHostProgressState::Running, None, Some(line))
        });
        match install_npm_tool(&self.layout.tools, name.as_str(), version, &deps, signal, Some(on_line)).await {
            Ok(dir) => {
                step.done(Some(version.clone()));
                Ok(dir)
            }
            Err(error) => {
                step.failed();
                Err(install_error(&format!("Installing {name}"), error, signal))
            }
        }
    }

    fn tool_bin(&self, name: DeviceToolName) -> Option<String> {
        self.tool_file(name, |entry| entry.bin)
    }

    async fn android_status(&self, profiles: &[String]) -> rt::Result<AndroidSdkStatus> {
        let ids = std::iter::once("cmdline-tools").chain(SDK_PACKAGES).chain([ANDROID_SYSTEM_IMAGE]);
        let packages = ids.map(|id| AndroidPackageStatus { id: id.to_owned(), installed: self.package_installed(id) }).collect();
        let android = profiles.iter().filter(|id| profile_of(id).is_ok());
        let avds = rt::promise::all(android.map(|profile| {
            let (toolchain, profile) = (self.clone(), profile.clone());
            async move {
                let status = toolchain.avd_status(&profile).await?;
                Ok(AndroidAvdStatus { profile, status })
            }
        }));
        Ok(AndroidSdkStatus { packages, avds: avds.await? })
    }

    async fn ensure_android(&self, profiles: &[String], signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<()> {
        self.ensure_android_sdk(signal, on_progress.clone()).await?;
        self.ensure_system_image(signal, on_progress.clone()).await?;
        for profile in profiles {
            let label = device_profile(profile).map_or(profile.as_str(), |profile| &profile.label);
            let step = Step::new(format!("avd:{profile}"), format!("Creating the {label} emulator"), on_progress.clone());
            step.running(None);
            self.ensure_avd(profile, signal, EnsureAvdOptions::default()).await?;
            step.done(None);
        }
        Ok(())
    }
}

#[async_trait(?Send)]
impl LocalDeviceToolchain for Toolchain {
    fn tool_entry(&self, name: DeviceToolName) -> Option<String> {
        self.tool_file(name, |entry| entry.entry)
    }

    async fn ensure_android_sdk(&self, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<()> {
        if self.package_installed("cmdline-tools") && SDK_PACKAGES.iter().all(|id| self.package_installed(id)) {
            return Ok(());
        }
        self.prepare_dirs().await?;
        let step = Step::new("android-sdk", "Installing the Android SDK", on_progress);
        let (paths, deps) = (&self.paths, &self.sdk_deps);
        // Each part's percentage as a share of the whole step.
        let share = |base: f64, span: f64| step.lines(move |percent| format!("{} %", num::round_i64(base + percent as f64 / 100.0 * span)));
        let installed = async {
            step.running(Some("Command-line tools".to_owned()));
            install_cmdline_tools(paths, deps, signal, share(0.0, 30.0)).await?;
            step.running(Some("Accepting the Android SDK licences".to_owned()));
            accept_licenses(paths, deps, signal).await?;
            install_sdk_packages(paths, &SDK_PACKAGES, deps, signal, share(30.0, 70.0)).await
        }
        .await;
        match installed {
            Ok(()) => {
                step.done(Some("Installed".to_owned()));
                Ok(())
            }
            Err(error) => {
                step.failed();
                Err(install_error("Installing the Android SDK", error, signal))
            }
        }
    }

    async fn ensure_system_image(&self, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<()> {
        if self.package_installed(ANDROID_SYSTEM_IMAGE) {
            return Ok(());
        }
        if !self.package_installed("cmdline-tools") {
            self.ensure_android_sdk(signal, on_progress.clone()).await?;
        }
        let step = Step::new("system-image", "Downloading the Android 15 system image", on_progress);
        let (paths, deps) = (&self.paths, &self.sdk_deps);
        step.running(None);
        let installed = async {
            accept_licenses(paths, deps, signal).await?;
            install_sdk_packages(paths, &[ANDROID_SYSTEM_IMAGE], deps, signal, step.lines(|percent| format!("{percent} %"))).await
        }
        .await;
        match installed {
            Ok(()) => {
                step.done(Some(ANDROID_SYSTEM_IMAGE.to_owned()));
                Ok(())
            }
            Err(error) => {
                step.failed();
                Err(install_error("Installing the Android system image", error, signal))
            }
        }
    }

    async fn ensure_avd(&self, profile_id: &str, signal: &AbortSignal, options: EnsureAvdOptions) -> rt::Result<()> {
        let profile = profile_of(profile_id)?;
        if !options.force && avd_ready(&self.layout.avd, profile, None).await? {
            return Ok(());
        }
        if !self.package_installed(profile.system_image.as_deref().unwrap_or(ANDROID_SYSTEM_IMAGE)) || !self.package_installed("cmdline-tools") {
            let message = "The Android SDK and system image are not installed yet. Ask the owner to install them in Settings → Devices.";
            return Err(DeviceError::new(DeviceErrorCodeOrGeneric::PlatformNotReady, message).into());
        }
        self.prepare_dirs().await?;
        let deps = CreateAvdDeps { exec: self.sdk_deps.exec.clone(), env: self.env.clone(), executor: None };
        let created = create_avd(&self.paths, profile, &deps, signal).await;
        created.map_err(|error| install_error(&format!("Creating the {} emulator", profile.label), error, signal))
    }

    async fn avd_status(&self, profile_id: &str) -> rt::Result<AvdStatus> {
        let Ok(profile) = profile_of(profile_id) else { return Ok(AvdStatus::default()) };
        let avd = &self.layout.avd;
        if !avd_ready(avd, profile, None).await? {
            return Ok(AvdStatus { outdated: avd_outdated(avd, profile, None).await?, ..Default::default() });
        }
        let revision = self.emulator_revision().await?;
        Ok(AvdStatus { created: true, snapshot: golden_ready(avd, profile, revision.as_deref(), None).await?, outdated: false })
    }

    async fn emulator_revision(&self) -> rt::Result<Option<String>> {
        package_revision(&self.layout.sdk, "emulator", None).await
    }

    fn layout(&self) -> &AndroidLayout {
        &self.layout
    }
    fn env(&self) -> &Env {
        &self.env
    }
}

/// The local toolchain over one appdir.
pub fn create_device_toolchain(deps: DeviceToolchainDeps) -> Rc<dyn LocalDeviceToolchain> {
    let layout = android_layout(&deps.app_dir);
    let node_path = deps.node_path.unwrap_or_else(rt::process::node_path);
    let user = deps.env.get("USER").filter(|user| !user.is_empty()).cloned().unwrap_or_else(safe_user);
    let options = AndroidEnvOptions { user, node_path: node_path.clone(), adb_port: adb_server_port(&deps.app_dir) };
    let env = build_android_env(&layout, &deps.env, &options);
    let sdk_deps = SdkDeps {
        exec: deps.exec.unwrap_or_else(exec_file_fn),
        download: deps.download.unwrap_or_else(download_pinned_fn),
        env: env.clone(),
        downloads: layout.downloads.clone(),
        executor: None,
        platform: None,
    };
    Rc::new(Toolchain {
        npm_cli: deps.npm_cli.unwrap_or_else(|| find_npm_cli(&node_path)),
        paths: SdkPaths { sdk: layout.sdk.clone(), avd: layout.avd.clone() },
        layout,
        env,
        node_path,
        sdk_deps,
    })
}

fn safe_user() -> String {
    rt::os::user_info().map_or_else(|_| "orquester".to_owned(), |user| user.username)
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
#[cfg(test)]
#[path = "npm_tools_test.rs"]
mod npm_tools_test;
