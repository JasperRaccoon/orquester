//! Port of apps/daemon/src/devices/toolchain/android-sdk.ts: the Android SDK under `androidSdkDir` (devices spec §5). Google's
//! cmdline-tools archive (pinned URL and SHA-256), the licences (`sdkmanager --licenses`, answered yes: the owner's Install click is
//! the acceptance), then `platform-tools`, `emulator` and the API 35 system image; and one AVD per profile under `androidAvdDir`
//! (`avdmanager create avd`, then the tuned `config.ini`). Files and programs go through a [`DeviceExecutor`] (`None`: this
//! machine), or a box host's SDK (Linux x86_64, or an Apple Silicon Mac: [`CMDLINE_TOOLS_MAC_ARM64`], arm64-v8a images).
use orq_api_5::api_pkg::{ANDROID_SYSTEM_IMAGE, DeviceProfile};
use orq_devices_1::devices::android::avd_config::{avd_config_hash, avd_hardware, avd_name};
use orq_devices_1::devices::android::exec::ExecFn;
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::toolchain::download::{DownloadFn, PinnedDownload};
use rt::Env;
use rt::abort::AbortSignal;
use rt::path::join;
use rt::serde_ext::lenient;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::rc::Rc;

/// A pinned cmdline-tools archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdlineTools {
    pub download: PinnedDownload,
    pub revision: &'static str,
}

/// cmdline-tools 15859902 (rev 22.0), the build the spike measured; SHA-256 of Google's archive.
pub const CMDLINE_TOOLS: CmdlineTools = CmdlineTools {
    download: PinnedDownload {
        url: Cow::Borrowed("https://dl.google.com/android/repository/commandlinetools-linux-15859902_latest.zip"),
        sha256: Cow::Borrowed("4e4c464f145a7512b57d088ac6c278c03c9eea610886b35a5e0804e74eedf583"),
        size: Some(181_833_628),
    },
    revision: "22.0",
};

/// The same cmdline-tools build (15859902, rev 22.0) for Apple Silicon Macs: Google's `commandlinetools-mac_arm64` archive
/// (repository2-3.xml lists its SHA-1 c4e0dbc53f1a4ce04fc2b11d4e2c4675001a95af; this is the SHA-256 of that same file).
pub const CMDLINE_TOOLS_MAC_ARM64: CmdlineTools = CmdlineTools {
    download: PinnedDownload {
        url: Cow::Borrowed("https://dl.google.com/android/repository/commandlinetools-mac_arm64-15859902_latest.zip"),
        sha256: Cow::Borrowed("835b62a26162b229b441d1f6d4680383815a270809eb33522c0d480fa5002c4e"),
        size: Some(156_083_281),
    },
    revision: "22.0",
};

rt::string_enum! {
    /// The machine an SDK is installed for: `sdkmanager` picks the platform's emulator and platform-tools itself; cmdline-tools is
    /// ours to pick.
    pub enum SdkHostPlatform {
        LinuxX64 = "linux-x64",
        DarwinArm64 = "darwin-arm64",
    }
}

/// The pinned cmdline-tools archive for `platform`.
pub fn cmdline_tools_for(platform: SdkHostPlatform) -> CmdlineTools {
    match platform {
        SdkHostPlatform::DarwinArm64 => CMDLINE_TOOLS_MAC_ARM64,
        SdkHostPlatform::LinuxX64 => CMDLINE_TOOLS,
    }
}

pub const SDK_PACKAGES: [&str; 2] = ["platform-tools", "emulator"];

/// Where the SDK and the AVDs are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkPaths {
    pub sdk: String,
    pub avd: String,
}

/// `<sdk>/cmdline-tools/latest/bin/sdkmanager`.
pub fn sdkmanager_path(sdk: &str) -> String {
    join(&[sdk, "cmdline-tools", "latest", "bin", "sdkmanager"])
}
/// `<sdk>/cmdline-tools/latest/bin/avdmanager`.
pub fn avdmanager_path(sdk: &str) -> String {
    join(&[sdk, "cmdline-tools", "latest", "bin", "avdmanager"])
}
/// `<sdk>/platform-tools/adb`.
pub fn adb_path(sdk: &str) -> String {
    join(&[sdk, "platform-tools", "adb"])
}
/// `<sdk>/emulator/emulator`.
pub fn emulator_path(sdk: &str) -> String {
    join(&[sdk, "emulator", "emulator"])
}

/// The installed directory of an sdkmanager package id (`system-images;android-35;…` → `system-images/android-35/…`).
pub fn package_dir(sdk: &str, id: &str) -> String {
    let parts: Vec<&str> = std::iter::once(sdk).chain(id.split(';')).collect();
    join(&parts)
}

/// Whether a package is installed on this machine (its marker file exists).
pub fn package_installed(sdk: &str, id: &str) -> bool {
    todo!()
}

/// [`package_installed`] where `executor` runs.
pub async fn package_installed_on(executor: &dyn DeviceExecutor, sdk: &str, id: &str) -> rt::Result<bool> {
    todo!()
}

/// `Pkg.Revision` of an installed package (the emulator's version is part of a snapshot's identity).
pub async fn package_revision(sdk: &str, id: &str, executor: Option<&dyn DeviceExecutor>) -> rt::Result<Option<String>> {
    todo!()
}

/// sdkmanager progress: `[====    ] 45% Downloading …`.
pub fn parse_sdk_percent(line: &str) -> Option<i64> {
    todo!()
}

/// An install step's progress: the percentage, when known, and the output line.
pub type SdkProgressFn = Rc<dyn Fn(Option<i64>, &str)>;

/// What the SDK installers need.
#[derive(Clone)]
pub struct SdkDeps {
    pub exec: ExecFn,
    pub download: DownloadFn,
    pub env: Env,
    pub downloads: String,
    /// Where the SDK is (absent: this machine); `exec` and `download` must act there too.
    pub executor: Option<Rc<dyn DeviceExecutor>>,
    /// The machine it is for (absent: Linux x86_64, [`CMDLINE_TOOLS`]).
    pub platform: Option<SdkHostPlatform>,
}

/// What [`create_avd`] needs: `Pick<SdkDeps, "exec" | "env" | "executor">`.
#[derive(Clone)]
pub struct CreateAvdDeps {
    pub exec: ExecFn,
    pub env: Env,
    /// Where the SDK is (absent: this machine).
    pub executor: Option<Rc<dyn DeviceExecutor>>,
}

/// Download, verify and unpack cmdline-tools into `<sdk>/cmdline-tools/latest`.
pub async fn install_cmdline_tools(paths: &SdkPaths, deps: &SdkDeps, signal: &AbortSignal, on_progress: SdkProgressFn) -> rt::Result<()> {
    todo!()
}

/// Accept the SDK licences (the owner's Install click is the acceptance).
pub async fn accept_licenses(paths: &SdkPaths, deps: &SdkDeps, signal: &AbortSignal) -> rt::Result<()> {
    todo!()
}

/// `sdkmanager --install` the packages that are missing.
pub async fn install_sdk_packages(paths: &SdkPaths, ids: &[&str], deps: &SdkDeps, signal: &AbortSignal, on_progress: SdkProgressFn) -> rt::Result<()> {
    todo!()
}

/// `<avd>/orq-<profile>.avd/orq-avd.json`: the AVD was made (and patched) for this config. TS only casts what it reads, so a missing
/// or odd field reads as its default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AvdMarker {
    #[serde(deserialize_with = "lenient")]
    pub profile: String,
    #[serde(deserialize_with = "lenient")]
    pub config_hash: String,
    #[serde(deserialize_with = "lenient")]
    pub created_at: String,
    /// avdmanager's `hw.lcd.density` of the device definition (the system image's cutout is in its pixels).
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub device_density: Option<f64>,
    /// `"cache"`: made by the Linux device-cache workflow (`boxes/github/device-cache.ts`), the same way.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// `<avd>/orq-<profile>.avd/orq-golden.json`: its golden snapshot was saved for this config and emulator. Read as [`AvdMarker`] is,
/// but an `emulatorRevision` that is absent is no `null` ([`golden_ready`] compares it strictly).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoldenMarker {
    #[serde(default, deserialize_with = "lenient")]
    pub config_hash: String,
    #[serde(deserialize_with = "rt::serde_ext::required_nullable")]
    pub emulator_revision: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
}

/// `<avd_home>/orq-<profile>.avd`.
pub fn avd_dir(avd_home: &str, profile_id: &str) -> String {
    join(&[avd_home, &format!("{}.avd", avd_name(profile_id))])
}

/// The hash of everything that shapes the profile's AVD.
pub fn profile_hash(profile: &DeviceProfile) -> String {
    avd_config_hash(&profile.id, &avd_hardware(profile), profile.system_image.as_deref().unwrap_or(ANDROID_SYSTEM_IMAGE))
}

/// The AVD's marker; `None` when it is absent or cannot be read.
pub async fn read_avd_marker(avd_home: &str, profile_id: &str, executor: Option<&dyn DeviceExecutor>) -> Option<AvdMarker> {
    todo!()
}

/// An AVD of the profile exists but was made for an older config (it is made again on the profile's next open).
pub async fn avd_outdated(avd_home: &str, profile: &DeviceProfile, executor: Option<&dyn DeviceExecutor>) -> rt::Result<bool> {
    todo!()
}

/// The AVD exists, was patched, and matches the current hardware table.
pub async fn avd_ready(avd_home: &str, profile: &DeviceProfile, executor: Option<&dyn DeviceExecutor>) -> rt::Result<bool> {
    todo!()
}

/// The golden snapshot exists and was saved for this AVD config and emulator revision.
pub async fn golden_ready(avd_home: &str, profile: &DeviceProfile, emulator_revision: Option<&str>, executor: Option<&dyn DeviceExecutor>) -> rt::Result<bool> {
    todo!()
}

/// Record that the golden snapshot was saved for the current config and `emulator_revision`.
pub async fn write_golden_marker(avd_home: &str, profile: &DeviceProfile, emulator_revision: Option<&str>, executor: Option<&dyn DeviceExecutor>) -> rt::Result<()> {
    todo!()
}

/// Drop a stale snapshot so the next golden boot starts cold and clean.
pub async fn clear_golden(avd_home: &str, profile_id: &str, executor: Option<&dyn DeviceExecutor>) -> rt::Result<()> {
    todo!()
}

/// (Re)create a profile's AVD and patch its config. The caller makes sure no instance of it runs.
pub async fn create_avd(paths: &SdkPaths, profile: &DeviceProfile, deps: &CreateAvdDeps, signal: &AbortSignal) -> rt::Result<()> {
    todo!()
}
