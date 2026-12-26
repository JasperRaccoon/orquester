//! Port of apps/daemon/src/devices/toolchain/android-sdk.ts: the Android SDK under `androidSdkDir` (devices spec §5). Google's
//! cmdline-tools archive (pinned URL and SHA-256), the licences (`sdkmanager --licenses`, answered yes: the owner's Install click is
//! the acceptance), then `platform-tools`, `emulator` and the API 35 system image; and one AVD per profile under `androidAvdDir`
//! (`avdmanager create avd`, then the tuned `config.ini`). Files and programs go through a [`DeviceExecutor`] (`None`: this
//! machine), or a box host's SDK (Linux x86_64, or an Apple Silicon Mac: [`CMDLINE_TOOLS_MAC_ARM64`], arm64-v8a images).
use orq_api_5::api_pkg::{ANDROID_SYSTEM_IMAGE, DeviceProfile};
use orq_devices_1::devices::android::avd_config::{PatchAvdOptions, avd_config_hash, avd_hardware, avd_name, has_avd_placeholders, parse_ini, patch_avd_config};
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult, last_line};
use orq_devices_1::devices::android::executor::{DeviceExecutor, local_executor};
use orq_devices_1::devices::toolchain::download::{DownloadFn, DownloadOptions, PinnedDownload};
use rt::abort::AbortSignal;
use rt::json;
use rt::path::join;
use rt::serde_ext::lenient;
use rt::{Env, Error, fs, num};
use serde::de::DeserializeOwned;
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

/// The files that mark a package installed: any group whose files all exist.
fn package_markers(sdk: &str, id: &str) -> Vec<Vec<String>> {
    match id {
        "cmdline-tools" => vec![vec![sdkmanager_path(sdk), avdmanager_path(sdk)]],
        "platform-tools" => vec![vec![adb_path(sdk)]],
        "emulator" => vec![vec![emulator_path(sdk)]],
        _ => ["system.img", "package.xml"].map(|file| vec![join(&[&package_dir(sdk, id), file])]).into(),
    }
}

/// Whether a package is installed on this machine (its marker file exists).
pub fn package_installed(sdk: &str, id: &str) -> bool {
    package_markers(sdk, id).iter().any(|group| group.iter().all(|path| fs::sync::exists(path)))
}

/// [`package_installed`] where `executor` runs.
pub async fn package_installed_on(executor: &dyn DeviceExecutor, sdk: &str, id: &str) -> rt::Result<bool> {
    for group in package_markers(sdk, id) {
        let mut all = true;
        for path in group {
            if !executor.exists(&path).await? {
                all = false;
            }
        }
        if all {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The executor to use: `None` is this machine.
macro_rules! executor_or_local {
    ($name:ident, $executor:expr) => {
        let local = local_executor();
        let $name: &dyn DeviceExecutor = $executor.unwrap_or(&*local);
    };
}

/// `Pkg.Revision` of an installed package (the emulator's version is part of a snapshot's identity).
pub async fn package_revision(sdk: &str, id: &str, executor: Option<&dyn DeviceExecutor>) -> rt::Result<Option<String>> {
    executor_or_local!(x, executor);
    let text = x.read_text(&join(&[&package_dir(sdk, id), "source.properties"])).await?;
    Ok(text.and_then(|text| Some(rt::str16::trim(rt::re!(r"^Pkg\.Revision=(.+)$", "m").exec(&text)?.get(1)?).to_owned())))
}

/// sdkmanager progress: `[====    ] 45% Downloading …`.
pub fn parse_sdk_percent(line: &str) -> Option<i64> {
    rt::re!(r"(\d{1,3})%").exec(line)?.get(1)?.parse().ok().filter(|percent| *percent <= 100)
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
    executor_or_local!(x, deps.executor.as_deref());
    if package_installed_on(x, &paths.sdk, "cmdline-tools").await? {
        return Ok(());
    }
    x.mkdir(&paths.sdk, None).await?;
    let mac = deps.platform == Some(SdkHostPlatform::DarwinArm64);
    let zip = join(&[&deps.downloads, if mac { "commandlinetools-mac_arm64.zip" } else { "commandlinetools-linux.zip" }]);
    let options = DownloadOptions {
        signal: signal.clone(),
        on_progress: Some(Rc::new(move |received, total| {
            let percent = total.filter(|total| *total != 0).map(|total| num::round_i64(received as f64 / total as f64 * 100.0));
            on_progress(percent, &format!("Downloading Android command-line tools ({} MB)", num::round_i64(received as f64 / 1e6)));
        })),
    };
    (deps.download)(cmdline_tools_for(deps.platform.unwrap_or(SdkHostPlatform::LinuxX64)).download, zip.clone(), options).await?;
    let staging = join(&[&paths.sdk, ".staging-cmdline-tools"]);
    x.remove(&staging).await?;
    x.mkdir(&staging, None).await?;
    let unpacked = async {
        let args = ["-q", "-o", &zip, "-d", &staging].map(str::to_owned).into();
        let options = ExecOptions { env: Some(deps.env.clone()), signal: Some(signal.clone()), timeout_ms: Some(5 * 60_000), ..Default::default() };
        let unzip = (deps.exec)("unzip".to_owned(), args, options).await?;
        if unzip.exit_code != 0 {
            return Err(Error::new(if unzip.exit_code == -1 {
                format!("unzip is not installed on this machine{}.", if mac { "" } else { " (apt install unzip)" })
            } else {
                format!("Unpacking the command-line tools failed: {}", last_line(&unzip))
            }));
        }
        let unpacked = join(&[&staging, "cmdline-tools"]);
        if !x.exists(&join(&[&unpacked, "bin", "sdkmanager"])).await? {
            return Err(Error::new("The command-line tools archive has no bin/sdkmanager."));
        }
        let latest = join(&[&paths.sdk, "cmdline-tools", "latest"]);
        x.mkdir(&join(&[&paths.sdk, "cmdline-tools"]), None).await?;
        x.remove(&latest).await?;
        x.rename(&unpacked, &latest).await
    }
    .await;
    x.remove(&staging).await?;
    unpacked?;
    x.remove(&zip).await
}

/// Why a program failed: its last output line, else its exit code.
pub(super) fn failure(result: &ExecResult) -> String {
    Some(last_line(result)).filter(|line| !line.is_empty()).unwrap_or_else(|| format!("exit {}", result.exit_code))
}

/// Accept the SDK licences (the owner's Install click is the acceptance).
pub async fn accept_licenses(paths: &SdkPaths, deps: &SdkDeps, signal: &AbortSignal) -> rt::Result<()> {
    let options = ExecOptions {
        env: Some(deps.env.clone()),
        signal: Some(signal.clone()),
        input: Some("y\n".repeat(64)),
        timeout_ms: Some(5 * 60_000),
        ..Default::default()
    };
    let args = vec![format!("--sdk_root={}", paths.sdk), "--licenses".to_owned()];
    let result = (deps.exec)(sdkmanager_path(&paths.sdk), args, options).await?;
    if result.exit_code != 0 {
        return Err(Error::new(format!("Accepting the Android SDK licences failed: {}", failure(&result))));
    }
    Ok(())
}

/// `sdkmanager --install` the packages that are missing.
pub async fn install_sdk_packages(paths: &SdkPaths, ids: &[&str], deps: &SdkDeps, signal: &AbortSignal, on_progress: SdkProgressFn) -> rt::Result<()> {
    executor_or_local!(x, deps.executor.as_deref());
    let missing = missing_packages(x, &paths.sdk, ids).await?;
    if missing.is_empty() {
        return Ok(());
    }
    let mut args = vec![format!("--sdk_root={}", paths.sdk), "--install".to_owned()];
    args.extend(missing.iter().map(|id| (*id).to_owned()));
    let options = ExecOptions {
        env: Some(deps.env.clone()),
        signal: Some(signal.clone()),
        input: Some("y\n".repeat(16)),
        timeout_ms: Some(60 * 60_000),
        on_line: Some(Rc::new(move |line| on_progress(parse_sdk_percent(line), line))),
        ..Default::default()
    };
    let result = (deps.exec)(sdkmanager_path(&paths.sdk), args, options).await?;
    signal.throw_if_aborted()?;
    let still = missing_packages(x, &paths.sdk, &missing).await?;
    if result.exit_code != 0 || !still.is_empty() {
        let failed = if still.is_empty() { missing } else { still };
        return Err(Error::new(format!("Installing {} failed: {}", failed.join(", "), failure(&result))));
    }
    Ok(())
}

async fn missing_packages<'a>(executor: &dyn DeviceExecutor, sdk: &str, ids: &[&'a str]) -> rt::Result<Vec<&'a str>> {
    let mut missing = Vec::new();
    for id in ids {
        if !package_installed_on(executor, sdk, id).await? {
            missing.push(*id);
        }
    }
    Ok(missing)
}

// ---------------------------------------------------------------------------
// AVDs
// ---------------------------------------------------------------------------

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

/// A marker file; `None` when it is absent or cannot be read.
async fn read_json<T: DeserializeOwned>(path: &str, executor: &dyn DeviceExecutor) -> Option<T> {
    json::parse_as(&executor.read_text(path).await.ok()??).ok()
}

/// The hash of everything that shapes the profile's AVD.
pub fn profile_hash(profile: &DeviceProfile) -> String {
    avd_config_hash(&profile.id, &avd_hardware(profile), profile.system_image.as_deref().unwrap_or(ANDROID_SYSTEM_IMAGE))
}

/// The AVD's marker; `None` when it is absent or cannot be read.
pub async fn read_avd_marker(avd_home: &str, profile_id: &str, executor: Option<&dyn DeviceExecutor>) -> Option<AvdMarker> {
    executor_or_local!(x, executor);
    read_json(&join(&[&avd_dir(avd_home, profile_id), "orq-avd.json"]), x).await
}

/// An AVD of the profile exists but was made for an older config (it is made again on the profile's next open).
pub async fn avd_outdated(avd_home: &str, profile: &DeviceProfile, executor: Option<&dyn DeviceExecutor>) -> rt::Result<bool> {
    executor_or_local!(x, executor);
    if !x.exists(&join(&[&avd_dir(avd_home, &profile.id), "config.ini"])).await? {
        return Ok(false);
    }
    Ok(!avd_ready(avd_home, profile, Some(x)).await?)
}

/// The AVD exists, was patched, and matches the current hardware table.
pub async fn avd_ready(avd_home: &str, profile: &DeviceProfile, executor: Option<&dyn DeviceExecutor>) -> rt::Result<bool> {
    executor_or_local!(x, executor);
    let ini = join(&[avd_home, &format!("{}.ini", avd_name(&profile.id))]);
    if !x.exists(&ini).await? || !x.exists(&join(&[&avd_dir(avd_home, &profile.id), "config.ini"])).await? {
        return Ok(false);
    }
    let marker = read_avd_marker(avd_home, &profile.id, Some(x)).await;
    Ok(marker.is_some_and(|marker| marker.config_hash == profile_hash(profile)))
}

/// The golden snapshot exists and was saved for this AVD config and emulator revision.
pub async fn golden_ready(avd_home: &str, profile: &DeviceProfile, emulator_revision: Option<&str>, executor: Option<&dyn DeviceExecutor>) -> rt::Result<bool> {
    executor_or_local!(x, executor);
    let dir = avd_dir(avd_home, &profile.id);
    if !x.exists(&join(&[&dir, "snapshots", "default_boot", "snapshot.pb"])).await? {
        return Ok(false);
    }
    let marker: Option<GoldenMarker> = read_json(&join(&[&dir, "orq-golden.json"]), x).await;
    Ok(marker.is_some_and(|marker| marker.config_hash == profile_hash(profile) && marker.emulator_revision.as_deref() == emulator_revision))
}

/// Record that the golden snapshot was saved for the current config and `emulator_revision`.
pub async fn write_golden_marker(avd_home: &str, profile: &DeviceProfile, emulator_revision: Option<&str>, executor: Option<&dyn DeviceExecutor>) -> rt::Result<()> {
    executor_or_local!(x, executor);
    let marker = GoldenMarker { config_hash: profile_hash(profile), emulator_revision: emulator_revision.map(str::to_owned), created_at: rt::date::now_iso() };
    x.write_text(&join(&[&avd_dir(avd_home, &profile.id), "orq-golden.json"]), &format!("{}\n", json::stringify(&marker)), None).await
}

/// Drop a stale snapshot so the next golden boot starts cold and clean.
pub async fn clear_golden(avd_home: &str, profile_id: &str, executor: Option<&dyn DeviceExecutor>) -> rt::Result<()> {
    executor_or_local!(x, executor);
    let dir = avd_dir(avd_home, profile_id);
    x.remove(&join(&[&dir, "snapshots"])).await?;
    x.remove(&join(&[&dir, "orq-golden.json"])).await
}

/// (Re)create a profile's AVD and patch its config. The caller makes sure no instance of it runs.
pub async fn create_avd(paths: &SdkPaths, profile: &DeviceProfile, deps: &CreateAvdDeps, signal: &AbortSignal) -> rt::Result<()> {
    executor_or_local!(x, deps.executor.as_deref());
    let name = avd_name(&profile.id);
    let hardware = avd_hardware(profile);
    let dir = avd_dir(&paths.avd, &profile.id);
    let ini = join(&[&paths.avd, &format!("{name}.ini")]);
    x.mkdir(&paths.avd, None).await?;
    x.remove(&dir).await?;
    x.remove(&ini).await?;
    let system_image = profile.system_image.as_deref().unwrap_or(ANDROID_SYSTEM_IMAGE);
    let args = ["create", "avd", "--force", "--name", &name, "--package", system_image, "--device", &hardware.device, "--path", &dir].map(str::to_owned).into();
    let options = ExecOptions {
        env: Some(deps.env.clone()),
        signal: Some(signal.clone()),
        input: Some("no\n".to_owned()),
        timeout_ms: Some(2 * 60_000),
        ..Default::default()
    };
    let result = (deps.exec)(avdmanager_path(&paths.sdk), args, options).await?;
    let config_path = join(&[&dir, "config.ini"]);
    if result.exit_code != 0 || !x.exists(&config_path).await? {
        return Err(Error::new(format!("Creating the {} emulator failed: {}", profile.label, failure(&result))));
    }
    // Older avdmanagers write the .ini under ~/.android/avd whatever ANDROID_AVD_HOME says.
    let stray = deps.env.get("ANDROID_USER_HOME").filter(|home| !home.is_empty()).map(|home| join(&[home, "avd", &format!("{name}.ini")]));
    if !x.exists(&ini).await?
        && let Some(stray) = stray
        && x.exists(&stray).await?
    {
        x.rename(&stray, &ini).await?;
    }
    let original = x.read_text(&config_path).await?.unwrap_or_default();
    let patched = patch_avd_config(&original, PatchAvdOptions { name: &name, hardware: &hardware });
    if has_avd_placeholders(&patched) {
        return Err(Error::new(format!("The {} emulator's config.ini still has avdmanager placeholders.", profile.label)));
    }
    x.write_text(&config_path, &patched, None).await?;
    let device_density = parse_ini(&original).get("hw.lcd.density").map(|density| num::number(density));
    let marker = AvdMarker {
        profile: profile.id.clone(),
        config_hash: profile_hash(profile),
        created_at: rt::date::now_iso(),
        device_density: device_density.filter(|density| num::is_integer(*density) && *density > 0.0),
        source: None,
    };
    x.write_text(&join(&[&dir, "orq-avd.json"]), &format!("{}\n", json::stringify(&marker)), None).await
}

#[cfg(test)]
#[path = "android_sdk_test.rs"]
mod android_sdk_test;
