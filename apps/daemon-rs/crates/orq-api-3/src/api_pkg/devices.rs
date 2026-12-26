//! Port of packages/api/src/devices.ts
//!
//! Devices: iOS simulators and Android emulators beside agent chats, the "Device simulators" built-in plugin
//! (docs/superpowers/specs/2026-10-27-devices-phase-1-core.md; phase 2 pools: `…-phase-2-fleet.md`; phase 3 bring-your-own
//! hosts and vphone: `…-phase-3-byo-research.md`).
//!
//! - Device hosts run devices: `local` (this host, Android), `box:<boxId>` (a rented box; `kind` `box`, or `byo` for an
//!   owner's own paired machine).
//! - A device is keyed `<hostId>/<deviceId>` (Android serials repeat across hosts).
//! - A lease is one chat's exclusive claim on one device; its controller (`agent` | `user`) says who may drive it right now.
//! - Routes: [`device_routes`]; the hub proxy under `/api/devices/hosts/:hostId/hub/*` and the WebSocket relay under
//!   [`DEVICE_WS_PREFIXES`]. Bus: [`DEVICES_CHANNEL`].
//! - Persisted shapes and the settings defaults live in the config package's `devices`.
use indexmap::{IndexMap, IndexSet};
use orq_api_1::api_pkg::agent_chat::session_tools::{session_tool_name_of_data, session_tool_references};
use orq_api_2::api_pkg::machines::MachineProblem;
use orq_config_3::config_pkg::devices::{
    DEFAULT_ANDROID_DEVICE_PROFILE_IDS, DEFAULT_IOS_DEVICE_PROFILE_IDS, DEVICES_VPHONE_HOST_KEY, DEVICES_VPHONE_HOSTS_MAX, DevicesSettingsLimit,
    DevicesSettingsLimits, is_vphone_source,
};
use rt::{Regex, json, num, str16, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

pub use orq_config_3::config_pkg::devices::{
    DEFAULT_DEVICES_SETTINGS, DEVICE_PLACEMENT_MODES, DEVICES_SETTINGS_LIMITS, DevicePlacementMode, DevicePoolSettings, DevicesAgentSettings,
    DevicesAndroidSettings, DevicesIosSettings, DevicesResearchSettings, DevicesSettings, DevicesSettingsPatch, DevicesVphoneHostSettings,
};

/// The built-in plugin's id (Settings → Plugins → "Device simulators").
pub const DEVICES_PLUGIN_ID: &str = "devices";

// Platforms and profiles

string_enum! {
    pub enum DevicePlatform {
        Ios = "ios",
        Android = "android",
    }
}

pub const DEVICE_PLATFORMS: &[DevicePlatform] = DevicePlatform::ALL;

/// A `Record<DevicePlatform, string>` table: `TABLE[platform]`, or `TABLE.get(platform)` for the `&'static str`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevicePlatformTable {
    pub ios: &'static str,
    pub android: &'static str,
}
impl DevicePlatformTable {
    /// The platform's entry.
    pub const fn get(&self, platform: DevicePlatform) -> &'static str {
        match platform {
            DevicePlatform::Ios => self.ios,
            DevicePlatform::Android => self.android,
        }
    }
}
impl std::ops::Index<DevicePlatform> for DevicePlatformTable {
    type Output = str;
    fn index(&self, platform: DevicePlatform) -> &str {
        self.get(platform)
    }
}

/// How Settings and the picker group them.
pub static DEVICE_PLATFORM_LABELS: DevicePlatformTable = DevicePlatformTable { ios: "iPhone & iPad", android: "Android" };

/// Whether an unknown value is a [`DevicePlatform`] ([`DevicePlatform::from_name`] gives it).
pub fn is_device_platform(value: &Value) -> bool {
    value.as_str().and_then(DevicePlatform::from_name).is_some()
}

string_enum! {
    pub enum DeviceFormFactor {
        Phone = "phone",
        Tablet = "tablet",
        Foldable = "foldable",
    }
}

/// The Android system image every phase 1 AVD uses (API 35: API 37 needs 4 GB per emulator).
pub const ANDROID_SYSTEM_IMAGE: &str = "system-images;android-35;google_apis;x86_64";

string_enum! {
    /// The CPU ABI of an Android system image: x86_64 on Linux and Windows hosts, arm64-v8a on Apple Silicon Macs.
    pub enum AndroidAbi {
        X86_64 = "x86_64",
        Arm64V8a = "arm64-v8a",
    }
}

pub const ANDROID_ABIS: &[AndroidAbi] = AndroidAbi::ALL;

/// The ABI an `sdkmanager` system image id ends with (`…;google_apis;arm64-v8a`); null for another id.
pub fn android_image_abi(system_image: &str) -> Option<AndroidAbi> {
    let abi = system_image.rsplit(';').next()?;
    AndroidAbi::from_name(abi)
}

/// The system image of a profile for a host of `abi`: the same API level and tag with that ABI
/// (`system-images;android-35;google_apis;x86_64` → `…;arm64-v8a` on an Apple Silicon Mac). `system_image` is the profile's
/// ([`DeviceProfile::system_image`]; `None`: [`ANDROID_SYSTEM_IMAGE`]). The image id is part of an AVD's and golden snapshot's
/// identity, so x86_64 and arm64 artifacts never mix.
pub fn android_system_image_for(system_image: Option<&str>, abi: AndroidAbi) -> String {
    let image = system_image.unwrap_or(ANDROID_SYSTEM_IMAGE);
    match image.rsplit_once(';') {
        Some((base, _)) if android_image_abi(image).is_some() => format!("{base};{abi}"),
        _ => image.to_owned(),
    }
}

/// A device model the owner or an agent can ask for. Hints for the hosts: an Android profile names the `avdmanager --device`
/// hardware profile; an iOS profile the `simctl` device type names, most preferred first (the newest the Mac's Xcode has wins).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceProfile {
    pub id: String,
    pub platform: DevicePlatform,
    /// Display name: "Pixel 9", "iPhone 17 Pro".
    pub label: String,
    pub form_factor: DeviceFormFactor,
    /// The OS it boots, as shown: "Android 15", "iOS 26".
    pub os: String,
    /// Android: `avdmanager create avd --device <avdDevice>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avd_device: Option<String>,
    /// Android: the `sdkmanager` system image package.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_image: Option<String>,
    /// iOS: `xcrun simctl create … <device type>` names, most preferred first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sim_device_types: Option<Vec<String>>,
    /// The 3D frame the panel draws it in, when one ships (`packages/ui/src/components/device/models`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

fn profile(id: &str, platform: DevicePlatform, label: &str, form_factor: DeviceFormFactor, os: &str) -> DeviceProfile {
    DeviceProfile {
        id: id.into(),
        platform,
        label: label.into(),
        form_factor,
        os: os.into(),
        avd_device: None,
        system_image: None,
        sim_device_types: None,
        model_id: None,
    }
}
fn android(id: &str, label: &str, form_factor: DeviceFormFactor, avd_device: &str, model_id: Option<&str>) -> DeviceProfile {
    DeviceProfile {
        avd_device: Some(avd_device.into()),
        system_image: Some(ANDROID_SYSTEM_IMAGE.into()),
        model_id: model_id.map(Into::into),
        ..profile(id, DevicePlatform::Android, label, form_factor, "Android 15")
    }
}
fn ios(id: &str, label: &str, form_factor: DeviceFormFactor, os: &str, sim_device_types: &[&str], model_id: Option<&str>) -> DeviceProfile {
    DeviceProfile {
        sim_device_types: Some(sim_device_types.iter().map(|name| name.to_string()).collect()),
        model_id: model_id.map(Into::into),
        ..profile(id, DevicePlatform::Ios, label, form_factor, os)
    }
}

/// Every device model on offer.
pub static DEVICE_PROFILES: LazyLock<Vec<DeviceProfile>> = LazyLock::new(|| {
    use DeviceFormFactor::{Foldable, Phone, Tablet};
    vec![
        android("pixel-9", "Pixel 9", Phone, "pixel_9", None),
        android("pixel-tablet", "Pixel Tablet", Tablet, "pixel_tablet", None),
        android("pixel-fold", "Pixel Fold", Foldable, "pixel_fold", None),
        // Samsung Galaxy: generic hardware profiles (avdmanager ships none of Samsung's) with the real screens' aspect; the panel
        // matches their `orq-galaxy-…` AVD names to the Samsung 3D models.
        android("galaxy-s26", "Galaxy S26", Phone, "pixel_9", Some("galaxy-s26")),
        android("galaxy-s26-plus", "Galaxy S26+", Phone, "pixel_9", Some("galaxy-s26-plus")),
        android("galaxy-s26-ultra", "Galaxy S26 Ultra", Phone, "pixel_9", Some("galaxy-s26-ultra")),
        android("galaxy-z-fold8", "Galaxy Z Fold8", Foldable, "7.6in Foldable", Some("galaxy-z-fold8")),
        android("galaxy-z-flip8", "Galaxy Z Flip8", Foldable, "6.7in Foldable", Some("galaxy-z-flip8")),
        ios("iphone-17-pro", "iPhone 17 Pro", Phone, "iOS 26", &["iPhone 17 Pro"], None),
        ios("iphone-17-pro-max", "iPhone 17 Pro Max", Phone, "iOS 26", &["iPhone 17 Pro Max"], None),
        ios("ipad-pro-13", "iPad Pro 13-inch", Tablet, "iPadOS 26", &["iPad Pro 13-inch (M5)", "iPad Pro 13-inch (M4)"], Some("ipad-pro-13-m5")),
        ios("iphone-duo", "iPhone Duo", Foldable, "iOS 26", &["iPhone Duo"], Some("iphone-duo")),
    ]
});

/// The profile `open_device` uses when none is named.
pub static DEFAULT_DEVICE_PROFILE: DevicePlatformTable =
    DevicePlatformTable { ios: DEFAULT_IOS_DEVICE_PROFILE_IDS[0], android: DEFAULT_ANDROID_DEVICE_PROFILE_IDS[0] };

/// The profile of an id; `None` when there is none.
pub fn device_profile(id: &str) -> Option<&'static DeviceProfile> {
    DEVICE_PROFILES.iter().find(|profile| profile.id == id)
}

/// A platform's profiles, in [`DEVICE_PROFILES`] order.
pub fn device_profiles_for(platform: DevicePlatform) -> Vec<&'static DeviceProfile> {
    DEVICE_PROFILES.iter().filter(|profile| profile.platform == platform).collect()
}

// Hosts

string_enum! {
    /// `local`: this host; `box`: a rented box; `byo`: the owner's own paired machine (phase 3).
    pub enum DeviceHostKind {
        Local = "local",
        Box = "box",
        Byo = "byo",
    }
}

pub const DEVICE_HOST_KINDS: &[DeviceHostKind] = DeviceHostKind::ALL;

pub const LOCAL_DEVICE_HOST_ID: &str = "local";

pub const LOCAL_DEVICE_HOST_LABEL: &str = "This machine";

/// A box's device-host id: `box:<boxId>` (a BYO box too: its kind says which).
pub fn box_device_host_id(box_id: &str) -> String {
    format!("box:{box_id}")
}

/// The second device host of a machine that runs both platforms: an Apple Silicon Mac's Android emulators, `box:<boxId>:android`
/// (its iOS simulators keep [`box_device_host_id`]). Never a `/`: device keys are `<hostId>/<deviceId>`.
pub fn box_android_device_host_id(box_id: &str) -> String {
    format!("box:{box_id}:android")
}

string_enum! {
    /// - `disabled` — its platform is off in Settings → Devices.
    /// - `needs-setup` — a readiness check is missing or failed; nothing runs until it is fixed.
    /// - `installing` — a setup job is fixing it.
    /// - `starting` — booting its hub (a box: being rented and prepared).
    /// - `ready` — leases can be placed on it.
    /// - `unreachable` — a box whose link dropped; its devices keep running (phase 2: leases `suspended`).
    /// - `stopping` — being torn down (a box: destroyed).
    /// - `failed` — its hub or box failed; `statusDetail` says why.
    pub enum DeviceHostStatus {
        Disabled = "disabled",
        NeedsSetup = "needs-setup",
        Installing = "installing",
        Starting = "starting",
        Ready = "ready",
        Unreachable = "unreachable",
        Stopping = "stopping",
        Failed = "failed",
    }
}

string_enum! {
    /// One readiness item: `working` while a setup job is on it.
    pub enum DeviceReadinessState {
        Ok = "ok",
        Missing = "missing",
        Error = "error",
        Working = "working",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceReadinessCheck {
    /// Stable id: `kvm`, `node`, `ffmpeg`, `android-sdk`, `system-image`, `avd:<profile>`, `snapshot:<profile>`, `tool:<name>`, …
    pub id: String,
    pub label: String,
    pub state: DeviceReadinessState,
    /// One line: what is installed, or what is wrong.
    pub detail: Option<String>,
    /// The setup action that installs or repairs it (a `DeviceSetupRequest.actions` entry); absent: the owner must fix it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix_action_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostReadiness {
    /// Every check is `ok`.
    pub ready: bool,
    pub checks: Vec<DeviceReadinessCheck>,
    /// When it was last probed; null before the first probe.
    pub checked_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCapacity {
    /// Devices running under a lease.
    #[serde(with = "rt::serde_ext::int")]
    pub used: i64,
    /// How many it may run at once (the host's formula, clamped by Settings).
    #[serde(with = "rt::serde_ext::int")]
    pub total: i64,
    /// What the last probe measured `total` from (tailnet machines spec 2026-11-22 §4.4.4). Absent: a fixed formula.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<DeviceCapacityBasis>,
}

string_enum! {
    /// The hypervisor an Android host's emulators use: Linux KVM, Windows WHPX, macOS Hypervisor.framework.
    pub enum DeviceHostAccel {
        Kvm = "kvm",
        Whpx = "whpx",
        Hvf = "hvf",
    }
}

/// The probe's numbers behind a host's capacity.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCapacityBasis {
    #[serde(with = "rt::serde_ext::int")]
    pub cpus: i64,
    /// Free RAM when probed.
    #[serde(with = "rt::serde_ext::int")]
    pub free_mem_bytes: i64,
    /// Free disk under the device dirs; null when unknown.
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub free_disk_bytes: Option<i64>,
    /// The usable hypervisor; null when none (no Android there).
    pub accel: Option<DeviceHostAccel>,
    /// ISO time of the probe.
    pub probed_at: String,
}

/// A host that is a rented (or paired) box.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostBoxInfo {
    pub box_id: String,
    pub provider: String,
    /// Estimated $/h; null when the provider reported none (0 for a BYO box).
    pub hourly_usd: Option<f64>,
    pub started_at: String,
    /// When the box's time limit ends; null for none.
    pub deadline_at: Option<String>,
}

string_enum! {
    pub enum DeviceHostDrainReason {
        Owner = "owner",
        Deadline = "deadline",
    }
}

/// Phase 2: a pool host's place in the fleet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostPoolInfo {
    /// Being drained: no new leases, destroyed once empty.
    pub draining: bool,
    /// Why it drains: the owner's Drain (Resume takes it back), or `deadline` — it is near its time limit (`box.deadlineAt`), which
    /// no Resume undoes. Absent when not draining (and from older daemons: read as the owner's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drain_reason: Option<DeviceHostDrainReason>,
    /// Kept warm by `minWarmHosts`.
    pub warm: bool,
    /// Since when it has had no lease (idle teardown counts from here); null while in use.
    pub idle_since: Option<String>,
}

/// What a host's hub can stream (`DeviceHost.streamCapabilities`), for the panel's transport choice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostStreamInfo {
    /// serve-sim's H.264 (`stream.avcc`) works: a physical Mac with a VideoToolbox encoder. False on Apple VMs (Blacksmith macOS
    /// runners have none: the panel streams MJPEG) and on Android hosts.
    pub ios_h264: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostSummary {
    pub id: String,
    pub kind: DeviceHostKind,
    pub label: String,
    pub platforms: Vec<DevicePlatform>,
    pub status: DeviceHostStatus,
    /// One line about the status (what failed, what it waits on); null for none.
    pub status_detail: Option<String>,
    pub readiness: DeviceHostReadiness,
    pub capacity: DeviceCapacity,
    #[serde(rename = "box", skip_serializing_if = "Option::is_none")]
    pub box_: Option<DeviceHostBoxInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<DeviceHostPoolInfo>,
    /// Phase 3: a research host (vphone-cli VMs running real iOS). Never chosen for a lease unless the request names it; the picker
    /// and Settings show `notice` beside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub research: Option<bool>,
    /// What the owner must know before using it ([`VPHONE_RESEARCH_NOTICE`] on a vphone host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// Absent: the host did not say (the panel assumes no iOS H.264).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<DeviceHostStreamInfo>,
    /// Environment problems the probes found, each with its fix (KVM permission, linger, Xcode path, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<Vec<MachineProblem>>,
    /// The machine (`machines.ts` id) this host runs on: a paired machine's `ts:`/`box:` id. Absent for rented hosts and this host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

/// How a vphone research host's id starts: `vphone:<boxId>`.
pub const VPHONE_HOST_PREFIX: &str = "vphone:";

/// The per-machine switch's label in Settings (phase 3 §2.3).
pub const VPHONE_RESEARCH_LABEL: &str = "Virtual iPhones (research)";

/// Shown with every vphone research host, in Settings and in the device picker.
pub const VPHONE_RESEARCH_NOTICE: &str = "Research — real iOS in a VM; not for App Store apps; Apple's licence terms may not allow this use";

// Devices and leases

/// `<hostId>/<deviceId>`: how a device is named everywhere (tools, the panel, the action log).
pub fn device_key(host_id: &str, device_id: &str) -> String {
    format!("{host_id}/{device_id}")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceScreen {
    /// In points (iOS) or dp (Android), portrait.
    pub width: f64,
    pub height: f64,
    /// Pixels per point.
    pub scale: f64,
}

/// A device a host runs (leased or not).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSummary {
    pub key: String,
    pub host_id: String,
    /// The simulator UDID or the emulator serial.
    pub id: String,
    pub platform: DevicePlatform,
    pub name: String,
    pub os_version: String,
    /// The profile it was made from, when Orquester made it.
    pub profile: Option<String>,
    pub booted: bool,
    /// The active lease on it, or null.
    pub lease_id: Option<String>,
}

string_enum! {
    /// - `starting` — being booted (an iOS host may be rented first).
    /// - `ready` — leased and running.
    /// - `suspended` — its host's link dropped; the device keeps running (phase 2).
    /// - `lost` — its host or device is gone; the agent's next call answers `DEVICE_LOST`.
    /// - `released` — over (only ever seen in a `devices.lease` event right before `devices.lease.closed`).
    pub enum DeviceLeaseState {
        Starting = "starting",
        Ready = "ready",
        Suspended = "suspended",
        Lost = "lost",
        Released = "released",
    }
}

pub const DEVICE_LEASE_STATES: &[DeviceLeaseState] = DeviceLeaseState::ALL;

/// Whether an unknown value is a [`DeviceLeaseState`] ([`DeviceLeaseState::from_name`] gives it).
pub fn is_device_lease_state(value: &Value) -> bool {
    value.as_str().and_then(DeviceLeaseState::from_name).is_some()
}

string_enum! {
    /// Who may drive a leased device right now (spec §7).
    pub enum DeviceController {
        Agent = "agent",
        User = "user",
    }
}

/// Whether an unknown value is a [`DeviceController`] ([`DeviceController::from_name`] gives it).
pub fn is_device_controller(value: &Value) -> bool {
    value.as_str().and_then(DeviceController::from_name).is_some()
}

string_enum! {
    /// How the panel reads a device's video: serve-sim (iOS), serve-emu (Android), vphone (phase 3).
    pub enum DeviceStreamKind {
        ServeSim = "serve-sim",
        ServeEmu = "serve-emu",
        Vphone = "vphone",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStreamInfo {
    pub kind: DeviceStreamKind,
    /// The `device` query value the hub's stream routes take for it.
    pub device_param: String,
}

string_enum! {
    /// Why a lease ended.
    pub enum DeviceLeaseCloseReason {
        Agent = "agent",
        User = "user",
        ChatClosed = "chat-closed",
        Idle = "idle",
        HostLost = "host-lost",
        PluginOff = "plugin-off",
        Failed = "failed",
    }
}

/// What a `starting` lease is doing now (the panel's booting steps, with elapsed time from `startedAt`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLeaseProgress {
    /// `rent-host` (iOS: renting a Mac host, with its cost), `prepare-host`, `start-device`, `connect-video`, or a host's own step.
    pub step: String,
    pub label: String,
    pub started_at: String,
}

/// The `hostId` of a panel Open still waiting for a host (the pool's queue, a host being rented or started, a setup): the lease is
/// `starting` with the wait as its progress, and becomes the placed lease (same id) — or `lost` with the reason when it cannot be
/// placed.
pub const DEVICE_QUEUED_HOST_ID: &str = "pool";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLeaseSummary {
    pub id: String,
    /// `<hostId>/<deviceId>`; null while the host has not assigned the device yet (`starting`).
    pub key: Option<String>,
    /// The chat that holds it (`sessionId`).
    pub thread_id: String,
    /// Its host; [`DEVICE_QUEUED_HOST_ID`] while a panel Open waits for one.
    pub host_id: String,
    /// Null while `starting` (see `key`).
    pub device_id: Option<String>,
    pub platform: DevicePlatform,
    pub profile: String,
    pub name: String,
    pub os_version: String,
    pub state: DeviceLeaseState,
    pub controller: DeviceController,
    /// Who opened it: an agent (`open_device`) or the user (the panel's picker).
    pub opened_by: DeviceActor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<DeviceScreen>,
    /// Absent until the device streams.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<DeviceStreamInfo>,
    pub created_at: String,
    pub last_used_at: String,
    /// What went wrong (a failed boot, a lost host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// While `starting`: the current step (memory only; absent after a restart).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<DeviceLeaseProgress>,
}

/// Whether a lease in `state` still holds its device (not lost, not released).
pub fn is_active_device_lease(state: DeviceLeaseState) -> bool {
    matches!(state, DeviceLeaseState::Starting | DeviceLeaseState::Ready | DeviceLeaseState::Suspended)
}

// Actions (the `device_action` tool, the panel's input, the action log)

/// Every [`DeviceActionKind`], in the tool's order.
pub const DEVICE_ACTION_KINDS: &[DeviceActionKind] = DeviceActionKind::ALL;

string_enum! {
    /// One of [`DEVICE_ACTION_KINDS`].
    pub enum DeviceActionKind {
        Snapshot = "snapshot",
        Tap = "tap",
        LongPress = "long_press",
        Fill = "fill",
        Type = "type",
        Press = "press",
        Swipe = "swipe",
        Scroll = "scroll",
        OpenApp = "open_app",
        CloseApp = "close_app",
        OpenUrl = "open_url",
        Screenshot = "screenshot",
        Logs = "logs",
        Rotate = "rotate",
        Appearance = "appearance",
        Location = "location",
        Permissions = "permissions",
        Wait = "wait",
    }
}

/// Actions that change nothing on the device: allowed while the user has control, `read` tier for the tool.
pub const DEVICE_READ_ONLY_ACTIONS: &[DeviceActionKind] =
    &[DeviceActionKind::Snapshot, DeviceActionKind::Screenshot, DeviceActionKind::Logs, DeviceActionKind::Wait];

/// Whether an unknown value is a [`DeviceActionKind`] ([`DeviceActionKind::from_name`] gives it).
pub fn is_device_action_kind(value: &Value) -> bool {
    value.as_str().and_then(DeviceActionKind::from_name).is_some()
}

/// Whether `kind` is one of [`DEVICE_READ_ONLY_ACTIONS`].
pub fn is_read_only_device_action(kind: DeviceActionKind) -> bool {
    DEVICE_READ_ONLY_ACTIONS.contains(&kind)
}

/// Every [`DevicePressKey`].
pub const DEVICE_PRESS_KEYS: &[DevicePressKey] = DevicePressKey::ALL;

string_enum! {
    /// One of [`DEVICE_PRESS_KEYS`].
    pub enum DevicePressKey {
        Home = "home",
        Back = "back",
        Enter = "enter",
        AppSwitch = "app_switch",
        VolumeUp = "volume_up",
        VolumeDown = "volume_down",
        Lock = "lock",
    }
}

string_enum! {
    pub enum DeviceDirection {
        Up = "up",
        Down = "down",
        Left = "left",
        Right = "right",
    }
}

pub const DEVICE_DIRECTIONS: &[DeviceDirection] = DeviceDirection::ALL;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoint {
    pub x: f64,
    pub y: f64,
}

string_enum! {
    pub enum DeviceOrientation { Portrait = "portrait", Landscape = "landscape" }
}
string_enum! {
    pub enum DeviceAppearance { Light = "light", Dark = "dark" }
}
string_enum! {
    pub enum DevicePermissionGrant { Grant = "grant", Revoke = "revoke" }
}

/// Longest `logs` window, in seconds.
pub const DEVICE_LOGS_MAX_SECONDS: i64 = 60;

/// Longest `wait`, in milliseconds.
pub const DEVICE_WAIT_MAX_MS: i64 = 60_000;

/// Longest text `fill` / `type` take.
pub const DEVICE_TEXT_MAX_CHARS: usize = 4_000;

/// One `device_action` call, flat (each kind reads its own fields; [`validate_device_action_input`] says which it needs).
/// Coordinates are points (dp on Android) in the device's current orientation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceActionInput {
    pub action: DeviceActionKind,
    /// An accessibility ref from the last snapshot: `@e7`.
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub ref_: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<DevicePressKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<DeviceDirection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<DevicePoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<DevicePoint>,
    /// Bundle id (iOS) or package name (Android).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `logs`: how far back.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub seconds: Option<i64>,
    /// `long_press`: hold time.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<DeviceOrientation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appearance: Option<DeviceAppearance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<DevicePermissionGrant>,
    /// `wait`: up to this long.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
}
impl DeviceActionInput {
    /// `{action}` alone: `DeviceActionInput { x: Some(1.0), ..DeviceActionInput::new(DeviceActionKind::Tap) }`.
    pub const fn new(action: DeviceActionKind) -> Self {
        Self {
            action,
            ref_: None,
            x: None,
            y: None,
            text: None,
            key: None,
            direction: None,
            from: None,
            to: None,
            app: None,
            url: None,
            seconds: None,
            duration_ms: None,
            orientation: None,
            appearance: None,
            lat: None,
            lon: None,
            permission: None,
            grant: None,
            timeout_ms: None,
        }
    }
}

/// `None` when the input has what its action needs, else a message written for the agent.
pub fn validate_device_action_input(input: &DeviceActionInput) -> Option<String> {
    use DeviceActionKind as Kind;
    let point = input.x.is_some() || input.y.is_some();
    let has_point = input.x.is_some() && input.y.is_some();
    let action = input.action;
    let problem = match action {
        Kind::Tap | Kind::LongPress => {
            if input.ref_.is_none() && !has_point {
                return Some(format!("{action} needs `ref` (from a snapshot) or both `x` and `y`."));
            }
            if input.ref_.is_some() && point {
                return Some(format!("{action} takes `ref` or `x`/`y`, not both."));
            }
            return None;
        }
        Kind::Fill => (input.ref_.is_none() || input.text.is_none()).then_some("fill needs `ref` and `text`."),
        Kind::Type => input.text.is_none().then_some("type needs `text`."),
        Kind::Press => {
            return input.key.is_none().then(|| format!("press needs `key`: {}.", join(DEVICE_PRESS_KEYS)));
        }
        Kind::Swipe => (input.direction.is_none() && (input.from.is_none() || input.to.is_none()))
            .then_some("swipe needs `direction`, or `from` and `to`."),
        Kind::Scroll => input.direction.is_none().then_some("scroll needs `direction`."),
        Kind::OpenApp | Kind::CloseApp => {
            return input.app.is_none().then(|| format!("{action} needs `app` (bundle id or package name)."));
        }
        Kind::OpenUrl => input.url.is_none().then_some("open_url needs `url`."),
        Kind::Rotate => input.orientation.is_none().then_some("rotate needs `orientation`: portrait or landscape."),
        Kind::Appearance => input.appearance.is_none().then_some("appearance needs `appearance`: light or dark."),
        Kind::Location => (input.lat.is_none() || input.lon.is_none()).then_some("location needs `lat` and `lon`."),
        Kind::Permissions => (input.app.is_none() || input.permission.is_none() || input.grant.is_none())
            .then_some("permissions needs `app`, `permission` and `grant`."),
        Kind::Wait => (input.text.is_none() && input.ref_.is_none()).then_some("wait needs `text` or `ref` to wait for."),
        Kind::Snapshot | Kind::Screenshot | Kind::Logs => None,
    };
    problem.map(Into::into)
}

string_enum! {
    /// Who did an action the log shows.
    pub enum DeviceActor {
        Agent = "agent",
        User = "user",
    }
}

/// One action-log row (spec §9): the panel lists it and draws taps and swipes from `point` / `from`–`to` (points, in the device's
/// orientation at the time). The daemon keeps the last [`DEVICE_ACTION_LOG_LIMIT`] per lease in memory. (The fields are in
/// the order the daemon writes them.)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceActionEntry {
    pub actor: DeviceActor,
    pub kind: DeviceActionKind,
    /// One line: "Tapped @e7 “Search”", "Typed 12 characters".
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point: Option<DevicePoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<DevicePoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<DevicePoint>,
    /// The target's label, for the overlay ripple ("@e7 Search").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub ok: bool,
    /// Why it failed (`ok: false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub id: String,
    pub lease_id: String,
    pub at: String,
}

pub const DEVICE_ACTION_LOG_LIMIT: usize = 200;

// Setup jobs

string_enum! {
    pub enum DeviceSetupJobState {
        Running = "running",
        Done = "done",
        Failed = "failed",
        Cancelled = "cancelled",
    }
}

string_enum! {
    pub enum DeviceSetupJobKind {
        Setup = "setup",
        CacheWarm = "cache-warm",
    }
}

string_enum! {
    pub enum DeviceSetupStepState {
        Pending = "pending",
        Running = "running",
        Done = "done",
        Failed = "failed",
        Skipped = "skipped",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSetupStep {
    /// The readiness check (or fix action) it works on.
    pub id: String,
    pub label: String,
    pub state: DeviceSetupStepState,
    pub detail: Option<String>,
}

/// An install or repair (Settings → Devices "Install all", or an agent's first request), or — `kind: "cache-warm"` — a device-cache
/// warm run on the box provider (POST `device_routes::CACHE_WARM`; listed in [`DevicePoolSummary::cache_jobs`], never in
/// `setupJobs`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSetupJob {
    pub id: String,
    /// Absent: `setup`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<DeviceSetupJobKind>,
    /// A cache-warm run's page on the provider (GitHub Actions), when known.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub url: Option<Option<String>>,
    pub platform: DevicePlatform,
    pub host_id: String,
    pub state: DeviceSetupJobState,
    pub steps: Vec<DeviceSetupStep>,
    /// Overall progress 0–100; null when unknown.
    pub percent: Option<f64>,
    /// The latest line of the running step's output (no secrets).
    pub log_line: Option<String>,
    pub error: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

// Phase 2: the pool

string_enum! {
    /// Why a queued lease request waits.
    pub enum DevicePoolWaitReason {
        /// A host that is starting (or being rented for it) will have a slot.
        HostStarting = "host-starting",
        /// Every host is full and no more may be rented (`maxHosts`, or none can be rented).
        Capacity = "capacity",
        /// Renting another host would exceed `maxHourlyUsd`.
        Budget = "budget",
    }
}

/// One lease request waiting for room (the fleet view's queue).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolWaiter {
    pub id: String,
    pub thread_id: String,
    pub platform: DevicePlatform,
    pub profile: String,
    pub requested_at: String,
    /// When it fails `DEVICE_CAPACITY` if still without room (`capacityWaitSeconds`); waits on a starting host are not cut short.
    pub deadline_at: String,
    pub reason: DevicePoolWaitReason,
    /// The host it waits for, when one is starting for it.
    pub host_id: Option<String>,
    /// Estimated seconds until it gets a device; null when unknown (it waits for a release).
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub eta_seconds: Option<i64>,
}

/// One platform's slice of the pool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolPlatformSummary {
    pub platform: DevicePlatform,
    /// Rented pool hosts of the platform (starting, ready, draining).
    #[serde(with = "rt::serde_ext::int")]
    pub hosts: i64,
    /// Of those, still starting (being rented or prepared).
    #[serde(with = "rt::serde_ext::int")]
    pub starting: i64,
    /// Ready pool hosts' slots (draining hosts count their leases only).
    pub capacity: DeviceCapacity,
    /// This host's slots for the platform; null when it runs none.
    pub local: Option<DeviceCapacity>,
    #[serde(with = "rt::serde_ext::int")]
    pub queue: i64,
    /// `pool.minWarmHosts` of the platform.
    #[serde(with = "rt::serde_ext::int")]
    pub min_warm_hosts: i64,
    /// Devices a newly rented host is planned with (learned, else the default for the size).
    #[serde(with = "rt::serde_ext::int")]
    pub per_host_capacity: i64,
}

/// Spend on rented device hosts, accrued from their $/h while they run (UTC days and months).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolSpend {
    /// `YYYY-MM-DD` (UTC).
    pub day: String,
    pub today_usd: f64,
    /// `YYYY-MM` (UTC).
    pub month: String,
    pub month_usd: f64,
    /// What running device hosts are committed to until their time limit (counted against the cap).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_usd: Option<f64>,
    /// `pool.monthlyCapUsd`: renting without asking stops at it (month spend + committed + the new host's lifetime).
    pub monthly_cap_usd: f64,
    /// `pool.maxHourlyUsd`: the hard cap on the pool's summed $/h.
    pub max_hourly_usd: f64,
}

/// A capacity measured on a ready pool host (devices per host for a provider and size).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolLearnedCapacity {
    pub platform: DevicePlatform,
    pub provider: String,
    pub size: String,
    #[serde(with = "rt::serde_ext::int")]
    pub capacity: i64,
    pub measured_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolSummary {
    /// Pool hosts (rented), not counting this host.
    #[serde(with = "rt::serde_ext::int")]
    pub hosts: i64,
    pub capacity: DeviceCapacity,
    /// The pool's summed estimated $/h.
    pub hourly_usd: f64,
    /// Lease requests waiting for room.
    #[serde(with = "rt::serde_ext::int")]
    pub queue: i64,
    /// Leased share of the ready pool slots, 0–1 (0 with no slots).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f64>,
    /// Rented pool host ids (see `DeviceHostSummary.pool` for each one's role).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_ids: Option<Vec<String>>,
    /// Pool hosts being drained (no new leases; destroyed once empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draining_host_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<DevicePoolPlatformSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spend: Option<DevicePoolSpend>,
    /// The queued requests, oldest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Vec<DevicePoolWaiter>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learned_capacity: Option<Vec<DevicePoolLearnedCapacity>>,
    /// Cache-warm runs (`kind: "cache-warm"`), one per platform at most: running or last finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_jobs: Option<Vec<DeviceSetupJob>>,
    /// When each platform's caches were last warmed (ISO); null: never from this daemon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_warmed_at: Option<IndexMap<DevicePlatform, Option<String>>>,
    /// The platforms a new host can be rented for now (absent from an older daemon: unknown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rentable: Option<Vec<DevicePlatform>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

// Direct stream routes (tailnet machines spec 2026-11-22 §4.5)

string_enum! {
    /// How the owner's viewer reaches a host's hub, best first: `tailnet` — the machine's own `https://<machine>.ts.net:<port>`
    /// (its `tailscale serve`); `lan` — plain `http`/`ws` to a LAN address (desktop app only: no mixed-content block there);
    /// `daemon` — today's hub proxy (`device_routes::hub`), always available.
    pub enum DeviceStreamRouteKind {
        Tailnet = "tailnet",
        Lan = "lan",
        Daemon = "daemon",
    }
}

/// One route: `url` is the hub's base URL on it (hub paths are appended to it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStreamRoute {
    pub kind: DeviceStreamRouteKind,
    pub url: String,
}

string_enum! {
    /// Which client asks: only the desktop app is offered `lan` routes (plain `http`/`ws` to a LAN address; an HTTPS page would
    /// block them as mixed content). Absent: a browser.
    pub enum DeviceStreamClient {
        Desktop = "desktop",
        Browser = "browser",
    }
}

/// `POST deviceRoutes.streamTicket(hostId)`: a ticket for one device on the host (the owner's viewer only).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStreamTicketRequest {
    /// The hub's device id on that host.
    pub device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<DeviceStreamClient>,
}

/// The routes to try, in order, and a short-lived host- and device-scoped ticket for the direct ones (the hub token never leaves
/// the daemon). Before presenting `ticket` on a direct route, the client fetches [`DEVICE_HOST_IDENTITY_PATH`] there and goes on
/// only if it returns `machineId`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStreamTicketResponse {
    pub routes: Vec<DeviceStreamRoute>,
    pub ticket: String,
    /// Epoch ms after which the hub refuses the ticket.
    #[serde(with = "rt::serde_ext::int")]
    pub expires_at: i64,
    /// The machine the direct routes must identify as; absent when only the `daemon` route is offered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

/// How long a stream ticket lasts.
pub const DEVICE_STREAM_TICKET_TTL_MS: i64 = 120_000;

/// The query parameter a direct route's stream and WebSocket requests carry the ticket in.
pub const DEVICE_STREAM_TICKET_PARAM: &str = "ticket";

/// The hub's public identity endpoint on its tailnet- and LAN-facing listener (no auth, no ticket): `GET` → [`DeviceHostIdentity`].
pub const DEVICE_HOST_IDENTITY_PATH: &str = "/.well-known/orquester/device-host";

/// What [`DEVICE_HOST_IDENTITY_PATH`] answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostIdentity {
    pub host_id: String,
    /// The machine id the hub runs on; null on a host that is no machine (rented boxes, this host).
    pub machine_id: Option<String>,
}

// Port forwards to a device's machine (tailnet machines spec 2026-11-22 §4.6)

/// Metro's port: forwarded automatically when a device opens for a chat whose project runs Metro.
pub const DEVICE_METRO_PORT: i64 = 8081;

/// A listener on the device machine's `localhost:devicePort` that pipes to the chat's project at `targetPort` (through
/// `orq-agent`'s host channel). Android emulators also get `adb reverse tcp:<devicePort> tcp:<devicePort>`. Closed when the device
/// closes, the chat ends or the machine is released.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePortForward {
    #[serde(with = "rt::serde_ext::int")]
    pub device_port: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub target_port: i64,
    /// Added by Orquester (Metro), not by an agent or the owner.
    pub auto: bool,
}

/// `POST deviceRoutes.forwards(leaseId)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddDevicePortForwardRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub device_port: i64,
    /// Default: `devicePort`.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub target_port: Option<i64>,
}

/// `GET`/`POST deviceRoutes.forwards(leaseId)`, `DELETE deviceRoutes.forward(leaseId, devicePort)`: the lease's forwards now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePortForwardsResponse {
    pub forwards: Vec<DevicePortForward>,
}

// Errors

string_enum! {
    /// The error codes devices answer with (HTTP bodies `{code, message}` and tool errors). TS `DEVICE_ERROR_CODES.DEVICE_LOST`
    /// is `DeviceErrorCode::DeviceLost`.
    pub enum DeviceErrorCode {
        /// The plugin is off, or the agents' access is.
        DevicesDisabled = "DEVICES_DISABLED",
        /// The handle names no lease of this chat: "call open_device".
        DeviceNotLeased = "DEVICE_NOT_LEASED",
        /// The lease's host or device is gone: "call open_device again".
        DeviceLost = "DEVICE_LOST",
        /// The user holds control; read-only actions still work.
        DeviceControlledByUser = "DEVICE_CONTROLLED_BY_USER",
        /// No host has room (names the current leases).
        DeviceCapacity = "DEVICE_CAPACITY",
        /// The chat already holds `maxLeasesPerChat` leases.
        DeviceLeaseLimit = "DEVICE_LEASE_LIMIT",
        /// The device is leased by another chat.
        DeviceBusy = "DEVICE_BUSY",
        /// The platform is off or its host is not ready (names the missing readiness items).
        PlatformNotReady = "PLATFORM_NOT_READY",
        DeviceNotFound = "DEVICE_NOT_FOUND",
        HostNotFound = "HOST_NOT_FOUND",
    }
}
pub const DEVICE_ERROR_CODES: &[DeviceErrorCode] = DeviceErrorCode::ALL;

// Routes

/// The hub proxy's route (`/api/devices/hosts/:hostId/hub/*`).
pub const DEVICE_HUB_ROUTE_PATTERN: &str = "/api/devices/hosts/:hostId/hub/*";

/// A kept screenshot's route.
pub const DEVICE_SCREENSHOT_ROUTE_PATTERN: &str = "/api/devices/leases/:leaseId/screenshots/:screenshotId";

/// A lease's downscaled JPEG thumbnail (the fleet view's ~1 fps cards).
pub const DEVICE_THUMBNAIL_ROUTE_PATTERN: &str = "/api/devices/leases/:leaseId/thumbnail";

/// The type of [`DEVICE_THUMBNAIL_WIDTH`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceThumbnailWidth {
    pub default: i64,
    pub min: i64,
    pub max: i64,
}

/// Thumbnail widths (`?w=`): default, and the allowed range (px; never upscaled).
pub const DEVICE_THUMBNAIL_WIDTH: DeviceThumbnailWidth = DeviceThumbnailWidth { default: 320, min: 64, max: 720 };

/// The image routes that also accept the bearer as `?token=` on GET/HEAD (an `<img>` cannot send a header); the daemon redacts it
/// from logs and never forwards it. Everything the app fetches itself (hub streams, screenshots, fold, input) sends
/// `Authorization`; WebSockets check their own `?token=` after the upgrade (`ws-routes.ts`).
const DEVICE_QUERY_TOKEN_ROUTES: &[&str] = &[DEVICE_SCREENSHOT_ROUTE_PATTERN, DEVICE_THUMBNAIL_ROUTE_PATTERN];

/// Whether a request may authenticate with `?token=`: a GET/HEAD of a `DEVICE_QUERY_TOKEN_ROUTES` route.
pub fn device_query_token_allowed(method: &str, route_path: Option<&str>) -> bool {
    matches!(method, "GET" | "HEAD") && route_path.is_some_and(|path| DEVICE_QUERY_TOKEN_ROUTES.contains(&path))
}

/// TS `deviceRoutes`, on both transports (bearer on HTTP): a constant per fixed path, a function per path with an id (which it
/// percent-encodes). Hub streams need a URL a page can open: the desktop app's unix connection gets one from its loopback relay.
pub mod device_routes {
    use super::{DEVICE_THUMBNAIL_WIDTH, DevicePlatform};
    use rt::uri::encode_uri_component as enc;

    /// GET → `DevicesStateResponse`: everything the panel and Settings start from.
    pub const STATE: &str = "/api/devices";
    /// GET → `DeviceHostsResponse`.
    pub const HOSTS: &str = "/api/devices/hosts";
    /// GET → `{host}`; DELETE destroys a box host (its leases end `host-lost`).
    pub fn host(host_id: &str) -> String {
        format!("{HOSTS}/{}", enc(host_id))
    }
    /// PUT `DeviceHostDrainRequest` → `DeviceHostResponse` (the fleet view's Drain): a draining host takes no new lease and is
    /// destroyed once empty (`pool.draining`); `draining: false` takes it back into placement.
    pub fn host_drain(host_id: &str) -> String {
        format!("{HOSTS}/{}/drain", enc(host_id))
    }
    /// POST `DeviceCacheWarmRequest` → `DeviceCacheWarmResponse` ("Warm caches"): dispatch the run that builds and saves a
    /// platform's device-host caches.
    pub const CACHE_WARM: &str = "/api/devices/pool/caches/warm";
    /// GET → `DevicesListResponse`: every device of every ready host.
    pub const DEVICES: &str = "/api/devices/list";
    /// GET (`?threadId=`) → `DeviceLeasesResponse`; POST `DeviceOpenRequest` → `DeviceLeaseResponse`.
    pub const LEASES: &str = "/api/devices/leases";
    /// GET → `DeviceLeaseResponse`; DELETE (`?shutdown=1`) releases it.
    pub fn lease(lease_id: &str) -> String {
        format!("{LEASES}/{}", enc(lease_id))
    }
    /// PUT `DeviceControllerRequest` → `DeviceLeaseResponse`.
    pub fn controller(lease_id: &str) -> String {
        format!("{LEASES}/{}/controller", enc(lease_id))
    }
    /// GET → `DeviceActionsResponse`: the lease's action log, oldest first.
    pub fn actions(lease_id: &str) -> String {
        format!("{LEASES}/{}/actions", enc(lease_id))
    }
    /// POST `DeviceUserActionRequest` → `DeviceUserActionResponse`: one of the panel's buttons that is not hub input (rotate an
    /// Android emulator, restart the foreground app, switch the appearance, power off). The user takes control first; the action
    /// log shows it as theirs.
    pub fn user_action(lease_id: &str) -> String {
        format!("{LEASES}/{}/user-action", enc(lease_id))
    }
    /// GET → `image/jpeg` (`no-store`): the leased device's screen now, at most `width` px wide (`None`:
    /// `DEVICE_THUMBNAIL_WIDTH.default`); the daemon takes it from the hub and caches it ≤ 1 s per lease. Accepts `?token=`
    /// (`device_query_token_allowed`).
    pub fn thumbnail(lease_id: &str, width: Option<f64>) -> String {
        let width = width.unwrap_or(DEVICE_THUMBNAIL_WIDTH.default as f64);
        format!("{LEASES}/{}/thumbnail?w={}", enc(lease_id), rt::num::to_string(rt::num::round(width)))
    }
    /// GET → the image (`image/png` or `image/jpeg`) a `deviceRef` names.
    pub fn screenshot(lease_id: &str, screenshot_id: &str) -> String {
        format!("{LEASES}/{}/screenshots/{}", enc(lease_id), enc(screenshot_id))
    }
    /// GET / PUT (`DevicesSettingsPatch`) → `DevicesSettingsResponse`.
    pub const SETTINGS: &str = "/api/devices/settings";
    /// POST `DeviceSetupRequest` starts (or joins) the platform's setup job; GET → `DeviceSetupResponse`.
    pub fn setup(platform: DevicePlatform) -> String {
        format!("/api/devices/setup/{platform}")
    }
    /// GET → `DevicePoolResponse`.
    pub const POOL: &str = "/api/devices/pool";
    /// POST `DeviceStreamTicketRequest` → `DeviceStreamTicketResponse` (people only; never agents).
    pub fn stream_ticket(host_id: &str) -> String {
        format!("{HOSTS}/{}/stream-ticket", enc(host_id))
    }
    /// GET → `DevicePortForwardsResponse`; POST `AddDevicePortForwardRequest` → `DevicePortForwardsResponse`.
    pub fn forwards(lease_id: &str) -> String {
        format!("{LEASES}/{}/forwards", enc(lease_id))
    }
    /// DELETE → `DevicePortForwardsResponse`.
    pub fn forward(lease_id: &str, device_port: i64) -> String {
        format!("{LEASES}/{}/forwards/{device_port}", enc(lease_id))
    }
    /// The hub proxy: `path` is the hub's own path (`api/devices`, `vendor/serve-emu/ws`, …).
    pub fn hub(host_id: &str, path: &str) -> String {
        format!("{HOSTS}/{}/hub/{}", enc(host_id), path.trim_start_matches('/'))
    }
    /// The WebSocket relay to a hub path (append `?token=` on HTTP).
    pub fn socket(host_id: &str, path: &str) -> String {
        format!("/ws-device/{}/{}", enc(host_id), path.trim_start_matches('/'))
    }
}

/// WebSocket path prefixes the SPA fallback must not swallow.
pub const DEVICE_WS_PREFIXES: &[&str] = &["/ws-device/"];

// Requests and responses

/// POST `device_routes::LEASES`: lease a device for a chat (the panel's picker, or an agent through its tool).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceOpenRequest {
    pub thread_id: String,
    pub platform: DevicePlatform,
    /// A [`DEVICE_PROFILES`] id; default [`DEFAULT_DEVICE_PROFILE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Lease an existing device instead of booting one (with `hostId`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// Launch this bundle id / package once booted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// A clean device: never reuse a booted one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fresh: Option<bool>,
}

/// PUT `device_routes::controller`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceControllerRequest {
    pub controller: DeviceController,
}

/// POST `device_routes::user_action`: what the panel's button asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceUserActionRequest {
    /// Turn the device (Android emulators through the accelerometer, so the video turns too).
    Rotate { orientation: DeviceOrientation },
    /// Stop the foreground app and launch it again (refused on the home screen).
    RestartApp,
    /// Light or dark.
    Appearance { appearance: DeviceAppearance },
    /// Turn the device off and release it.
    PowerOff,
}
impl DeviceUserActionRequest {
    /// The request's `kind`.
    pub const fn kind(&self) -> DeviceUserActionKind {
        match self {
            Self::Rotate { .. } => DeviceUserActionKind::Rotate,
            Self::RestartApp => DeviceUserActionKind::RestartApp,
            Self::Appearance { .. } => DeviceUserActionKind::Appearance,
            Self::PowerOff => DeviceUserActionKind::PowerOff,
        }
    }
}

string_enum! {
    /// [`DeviceUserActionRequest::kind`].
    pub enum DeviceUserActionKind {
        Rotate = "rotate",
        RestartApp = "restart_app",
        Appearance = "appearance",
        PowerOff = "power_off",
    }
}

pub const DEVICE_USER_ACTION_KINDS: &[DeviceUserActionKind] = DeviceUserActionKind::ALL;

/// POST `device_routes::setup`: the fix actions to run; absent: every one the host's readiness names.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSetupRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<String>>,
    /// Only this host (a research host's own setup); absent: the platform's first ordinary host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesStateResponse {
    /// The plugin is on.
    pub enabled: bool,
    pub hosts: Vec<DeviceHostSummary>,
    pub leases: Vec<DeviceLeaseSummary>,
    pub profiles: Vec<DeviceProfile>,
    pub settings: DevicesSettings,
    /// Running and recently finished setup jobs: one per platform at most, and one per research host.
    pub setup_jobs: Vec<DeviceSetupJob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<DevicePoolSummary>,
    /// The hub proxy answers on the unix socket too (absent from an older daemon: the desktop's relay has nothing to reach).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_streams: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostsResponse {
    pub hosts: Vec<DeviceHostSummary>,
}

/// PUT `device_routes::host_drain`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostDrainRequest {
    pub draining: bool,
}

/// One host (GET `device_routes::host`, PUT `device_routes::host_drain`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostResponse {
    pub host: DeviceHostSummary,
}

/// GET `device_routes::POOL`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePoolResponse {
    pub pool: DevicePoolSummary,
}

/// POST `device_routes::CACHE_WARM`: the platform whose pool-host caches to build and save.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmRequest {
    pub platform: DevicePlatform,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmResponse {
    /// A run was dispatched (false: one is already running, or there is nothing to warm).
    pub started: bool,
    /// One line for the owner (why nothing started, or what runs now); null for none.
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesListResponse {
    pub devices: Vec<DeviceSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLeasesResponse {
    pub leases: Vec<DeviceLeaseSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLeaseResponse {
    pub lease: DeviceLeaseSummary,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceActionsResponse {
    pub lease_id: String,
    pub actions: Vec<DeviceActionEntry>,
}

/// The lease after a user action (`released` after `power_off`), and its action-log row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceUserActionResponse {
    pub lease: DeviceLeaseSummary,
    pub entry: DeviceActionEntry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesSettingsResponse {
    pub settings: DevicesSettings,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSetupResponse {
    pub job: Option<DeviceSetupJob>,
}

// Events

/// The `/events` channel every devices event goes out on.
pub const DEVICES_CHANNEL: &str = "devices";

/// [`DevicesHostsPayload`]: the whole host list, on any host change.
pub const DEVICES_HOSTS_EVENT: &str = "devices.hosts";

/// [`DeviceLeaseEventPayload`]: one lease created or changed.
pub const DEVICES_LEASE_EVENT: &str = "devices.lease";

/// [`DeviceLeaseClosedPayload`]: a lease ended.
pub const DEVICES_LEASE_CLOSED_EVENT: &str = "devices.lease.closed";

/// [`DeviceActionEventPayload`]: one action-log row.
pub const DEVICES_ACTION_EVENT: &str = "devices.action";

/// [`DeviceSetupEventPayload`]: a setup job's progress.
pub const DEVICES_SETUP_EVENT: &str = "devices.setup";

/// [`DevicesSettingsResponse`]: the settings changed.
pub const DEVICES_SETTINGS_EVENT: &str = "devices.settings";

/// [`DevicePoolSummary`] (the payload IS the summary): the pool changed (phase 2).
pub const DEVICES_POOL_EVENT: &str = "devices.pool";

string_enum! {
    /// The type of an event on [`DEVICES_CHANNEL`].
    pub enum DevicesEventType {
        Hosts = "devices.hosts",
        Lease = "devices.lease",
        LeaseClosed = "devices.lease.closed",
        Action = "devices.action",
        Setup = "devices.setup",
        Settings = "devices.settings",
        Pool = "devices.pool",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesHostsPayload {
    pub hosts: Vec<DeviceHostSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLeaseEventPayload {
    pub lease: DeviceLeaseSummary,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLeaseClosedPayload {
    pub lease_id: String,
    pub thread_id: String,
    pub reason: DeviceLeaseCloseReason,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceActionEventPayload {
    pub lease_id: String,
    pub thread_id: String,
    pub entry: DeviceActionEntry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSetupEventPayload {
    pub job: DeviceSetupJob,
}

// Request validation (the daemon's routes; clients may check before sending)

/// TS `{ok: true, value}` is `Ok(value)`; `{ok: false, message}` is `Err(message)`. The parsers below read an absent body
/// (`undefined`) as `Value::Null`: they treat both the same.
pub type DeviceParseResult<T> = Result<T, String>;

/// `<id>, <id>`, as a message lists the values it takes.
fn join<T: std::fmt::Display>(values: &[T]) -> String {
    values.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

fn platform_of(value: Option<&Value>) -> Option<DevicePlatform> {
    value?.as_str().and_then(DevicePlatform::from_name)
}

fn id_pattern() -> &'static Regex {
    rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,255}$")
}

fn optional_string(record: &Map<String, Value>, key: &str, pattern: &Regex) -> DeviceParseResult<Option<String>> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::String(value)) if pattern.test(value) => Ok(Some(value.clone())),
        Some(_) => Err(format!("`{key}` is not valid.")),
    }
}

/// The body of POST `device_routes::LEASES`.
pub fn parse_device_open_request(value: &Value) -> DeviceParseResult<DeviceOpenRequest> {
    let Some(value) = json::record(Some(value)) else { return Err("The body must be a JSON object.".into()) };
    let Some(thread_id) = value.get("threadId").and_then(Value::as_str).filter(|id| !id.is_empty() && str16::len(id) <= 200) else {
        return Err("`threadId` is required.".into());
    };
    let Some(platform) = platform_of(value.get("platform")) else { return Err("`platform` must be ios or android.".into()) };
    let profile = optional_string(value, "profile", rt::re!(r"^[a-z0-9][a-z0-9-]{0,63}$"))?;
    if let Some(profile) = &profile
        && device_profile(profile).is_none_or(|known| known.platform != platform)
    {
        return Err(format!("`profile` {profile} is not a {platform} profile."));
    }
    let host_id = optional_string(value, "hostId", id_pattern())?;
    let device_id = optional_string(value, "deviceId", id_pattern())?;
    if device_id.is_some() && host_id.is_none() {
        return Err("`deviceId` needs `hostId`.".into());
    }
    let app = optional_string(value, "app", rt::re!(r"^[A-Za-z0-9_][A-Za-z0-9._-]{0,254}$"))?;
    let fresh = match value.get("fresh") {
        None => None,
        Some(Value::Bool(fresh)) => Some(*fresh),
        Some(_) => return Err("`fresh` must be a boolean.".into()),
    };
    Ok(DeviceOpenRequest { thread_id: thread_id.to_owned(), platform, profile, device_id, host_id, app, fresh })
}

/// The body of PUT `device_routes::host_drain`.
pub fn parse_device_host_drain_request(value: &Value) -> DeviceParseResult<DeviceHostDrainRequest> {
    match value.get("draining") {
        Some(Value::Bool(draining)) => Ok(DeviceHostDrainRequest { draining: *draining }),
        _ => Err("`draining` must be true or false.".into()),
    }
}

/// The body of POST `device_routes::CACHE_WARM`.
pub fn parse_device_cache_warm_request(value: &Value) -> DeviceParseResult<DeviceCacheWarmRequest> {
    match platform_of(value.get("platform")) {
        Some(platform) => Ok(DeviceCacheWarmRequest { platform }),
        None => Err("`platform` must be ios or android.".into()),
    }
}

/// The body of PUT `device_routes::controller`.
pub fn parse_device_controller_request(value: &Value) -> DeviceParseResult<DeviceControllerRequest> {
    match value.get("controller").and_then(Value::as_str).and_then(DeviceController::from_name) {
        Some(controller) => Ok(DeviceControllerRequest { controller }),
        None => Err("`controller` must be agent or user.".into()),
    }
}

/// The body of POST `device_routes::stream_ticket`.
pub fn parse_device_stream_ticket_request(value: &Value) -> DeviceParseResult<DeviceStreamTicketRequest> {
    let Some(device_id) = value.get("deviceId").and_then(Value::as_str).filter(|id| !id.is_empty() && str16::len(id) <= 200) else {
        return Err("`deviceId` must name the device.".into());
    };
    let client = match value.get("client") {
        None => None,
        Some(client) => match client.as_str().and_then(DeviceStreamClient::from_name) {
            Some(client) => Some(client),
            None => return Err("`client` must be desktop or browser.".into()),
        },
    };
    Ok(DeviceStreamTicketRequest { device_id: device_id.to_owned(), client })
}

/// The body of POST `device_routes::user_action`.
pub fn parse_device_user_action_request(value: &Value) -> DeviceParseResult<DeviceUserActionRequest> {
    let Some(value) = json::record(Some(value)) else { return Err("The body must be a JSON object.".into()) };
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    match text("kind").and_then(DeviceUserActionKind::from_name) {
        Some(DeviceUserActionKind::Rotate) => match text("orientation").and_then(DeviceOrientation::from_name) {
            Some(orientation) => Ok(DeviceUserActionRequest::Rotate { orientation }),
            None => Err("`orientation` must be portrait or landscape.".into()),
        },
        Some(DeviceUserActionKind::Appearance) => match text("appearance").and_then(DeviceAppearance::from_name) {
            Some(appearance) => Ok(DeviceUserActionRequest::Appearance { appearance }),
            None => Err("`appearance` must be light or dark.".into()),
        },
        Some(DeviceUserActionKind::RestartApp) => Ok(DeviceUserActionRequest::RestartApp),
        Some(DeviceUserActionKind::PowerOff) => Ok(DeviceUserActionRequest::PowerOff),
        None => Err(format!("`kind` must be one of {}.", join(DEVICE_USER_ACTION_KINDS))),
    }
}

/// The body of POST `device_routes::setup` (an empty body, `Value::Null`, runs every fix).
pub fn parse_device_setup_request(value: &Value) -> DeviceParseResult<DeviceSetupRequest> {
    if value.is_null() {
        return Ok(DeviceSetupRequest::default());
    }
    let Some(value) = json::record(Some(value)) else { return Err("The body must be a JSON object.".into()) };
    let host_id = optional_string(value, "hostId", id_pattern())?;
    let Some(actions) = value.get("actions") else { return Ok(DeviceSetupRequest { actions: None, host_id }) };
    let ids: Option<IndexSet<String>> = actions.as_array().filter(|actions| actions.len() <= 64).and_then(|actions| {
        let id = |id: &Value| id.as_str().filter(|id| rt::re!(r"^[a-z0-9][a-z0-9:._-]{0,127}$").test(id)).map(str::to_owned);
        actions.iter().map(id).collect()
    });
    match ids {
        Some(ids) => Ok(DeviceSetupRequest { actions: Some(ids.into_iter().collect()), host_id }),
        None => Err("`actions` must be a list of setup action ids.".into()),
    }
}

#[derive(Clone, Copy)]
enum FieldRule {
    Boolean,
    Int(DevicesSettingsLimit),
    Number(DevicesSettingsLimit),
    Text,
    NullableText,
    Profiles(DevicePlatform),
    Placement,
}
type FieldRules = &'static [(&'static str, FieldRule)];

const L: DevicesSettingsLimits = DEVICES_SETTINGS_LIMITS;
const ANDROID_RULES: FieldRules = &[
    ("enabled", FieldRule::Boolean),
    ("maxLocalDevices", FieldRule::Int(L.max_local_devices)),
    ("profiles", FieldRule::Profiles(DevicePlatform::Android)),
];
const IOS_RULES: FieldRules = &[
    ("enabled", FieldRule::Boolean),
    ("provider", FieldRule::Text),
    ("size", FieldRule::Text),
    ("lifetimeMinutes", FieldRule::Int(L.lifetime_minutes)),
    ("idleTeardownMinutes", FieldRule::Int(L.idle_teardown_minutes)),
    ("maxSimulatorsPerHost", FieldRule::Int(L.max_simulators_per_host)),
    ("rentWithoutAsking", FieldRule::Boolean),
    ("monthlyCapUsd", FieldRule::Number(L.monthly_cap_usd)),
    ("profiles", FieldRule::Profiles(DevicePlatform::Ios)),
];
const AGENTS_RULES: FieldRules = &[("enabled", FieldRule::Boolean), ("followAgentDevices", FieldRule::Boolean)];
const POOL_RULES: FieldRules = &[
    ("placement", FieldRule::Placement),
    ("provider", FieldRule::NullableText),
    ("androidSize", FieldRule::NullableText),
    ("iosSize", FieldRule::NullableText),
    ("androidLifetimeMinutes", FieldRule::Int(L.lifetime_minutes)),
    ("maxHosts", FieldRule::Int(L.max_hosts)),
    ("maxHourlyUsd", FieldRule::Number(L.max_hourly_usd)),
    ("idleTeardownMinutes", FieldRule::Int(L.idle_teardown_minutes)),
    ("capacityWaitSeconds", FieldRule::Int(L.capacity_wait_seconds)),
    ("rentWithoutAsking", FieldRule::Boolean),
    ("monthlyCapUsd", FieldRule::Number(L.monthly_cap_usd)),
];
const TOP_RULES: FieldRules =
    &[("leaseIdleMinutes", FieldRule::Int(L.lease_idle_minutes)), ("maxLeasesPerChat", FieldRule::Int(L.max_leases_per_chat))];

fn settings_rules(section: &str) -> Option<FieldRules> {
    match section {
        "android" => Some(ANDROID_RULES),
        "ios" => Some(IOS_RULES),
        "agents" => Some(AGENTS_RULES),
        "pool" => Some(POOL_RULES),
        _ => None,
    }
}

fn rule_of(rules: FieldRules, field: &str) -> Option<FieldRule> {
    rules.iter().find(|(name, _)| *name == field).map(|(_, rule)| *rule)
}

/// `Err` when `value` breaks `rule`: the message for the caller.
fn check_field(rule: FieldRule, value: &Value, path: &str) -> DeviceParseResult<()> {
    let text = || value.as_str().is_some_and(|text| !str16::trim(text).is_empty() && str16::len(text) <= 200);
    let (ok, needs) = match rule {
        FieldRule::Boolean => (value.is_boolean(), "must be true or false."),
        FieldRule::Int(limit) | FieldRule::Number(limit) => {
            let whole = matches!(rule, FieldRule::Int(_));
            let Some(number) = json::num(value).filter(|n| n.is_finite() && (!whole || num::is_integer(*n))) else {
                return Err(format!("`{path}` must be {}.", if whole { "a whole number" } else { "a number" }));
            };
            if number < limit.min as f64 || number > limit.max as f64 {
                return Err(format!("`{path}` must be between {} and {}.", limit.min, limit.max));
            }
            return Ok(());
        }
        FieldRule::Text => (text(), "must be a non-empty string."),
        FieldRule::NullableText => (value.is_null() || text(), "must be a string or null."),
        FieldRule::Placement => {
            let modes = DEVICE_PLACEMENT_MODES.iter().map(|mode| mode.as_str()).collect::<Vec<_>>();
            if value.as_str().is_some_and(|mode| modes.contains(&mode)) {
                return Ok(());
            }
            return Err(format!("`{path}` must be one of {}.", modes.join(", ")));
        }
        FieldRule::Profiles(platform) => {
            let Some(ids) = value.as_array().filter(|ids| ids.len() <= 64) else {
                return Err(format!("`{path}` must be a list of profile ids."));
            };
            for id in ids {
                if id.as_str().and_then(device_profile).is_none_or(|profile| profile.platform != platform) {
                    return Err(format!("`{path}`: {} is not a {platform} profile.", json::string(id)));
                }
            }
            return Ok(());
        }
    };
    if ok { Ok(()) } else { Err(format!("`{path}` {needs}")) }
}

/// `research` of a settings patch: `{vphoneHosts: {<boxId>: {enabled?, iphoneSource?, cloudosSource?} | null}}`.
fn parse_research_patch(value: &Value) -> DeviceParseResult<Value> {
    let Some(value) = json::record(Some(value)) else { return Err("`research` must be an object.".into()) };
    let mut out = Map::new();
    for (field, entry) in value {
        if field != "vphoneHosts" {
            return Err(format!("Unknown setting `research.{field}`."));
        }
        let Some(entry) = json::record(Some(entry)).filter(|entry| entry.len() <= DEVICES_VPHONE_HOSTS_MAX) else {
            return Err("`research.vphoneHosts` must be an object keyed by machine id.".into());
        };
        let mut hosts = Map::new();
        for (box_id, host) in entry {
            let path = format!("research.vphoneHosts.{box_id}");
            if !DEVICES_VPHONE_HOST_KEY.test(box_id) {
                return Err(format!("`{path}`: not a machine id."));
            }
            if host.is_null() {
                hosts.insert(box_id.clone(), Value::Null);
                continue;
            }
            let Some(host) = json::record(Some(host)) else { return Err(format!("`{path}` must be an object or null.")) };
            let mut parsed = Map::new();
            for (name, field_value) in host {
                let kept = match name.as_str() {
                    "enabled" => {
                        if !field_value.is_boolean() {
                            return Err(format!("`{path}.enabled` must be true or false."));
                        }
                        field_value.clone()
                    }
                    "iphoneSource" | "cloudosSource" => match field_value {
                        Value::Null => Value::Null,
                        Value::String(source) if is_vphone_source(str16::trim(source)) => str16::trim(source).into(),
                        _ => return Err(format!("`{path}.{name}` must be an absolute path on the Mac or an https:// URL, or null.")),
                    },
                    _ => return Err(format!("Unknown setting `{path}.{name}`.")),
                };
                parsed.insert(name.clone(), kept);
            }
            hosts.insert(box_id.clone(), Value::Object(parsed));
        }
        out.insert(field.clone(), Value::Object(hosts));
    }
    Ok(Value::Object(out))
}

/// The body of PUT `device_routes::SETTINGS`: every named field checked; unknown fields refused.
pub fn parse_devices_settings_patch(value: &Value) -> DeviceParseResult<DevicesSettingsPatch> {
    let Some(value) = json::record(Some(value)) else { return Err("The body must be a JSON object.".into()) };
    let mut patch = Map::new();
    for (key, entry) in value {
        if key == "research" {
            patch.insert(key.clone(), parse_research_patch(entry)?);
            continue;
        }
        if let Some(top) = rule_of(TOP_RULES, key) {
            check_field(top, entry, key)?;
            patch.insert(key.clone(), entry.clone());
            continue;
        }
        let Some(rules) = settings_rules(key) else { return Err(format!("Unknown setting `{key}`.")) };
        let Some(entry) = json::record(Some(entry)) else { return Err(format!("`{key}` must be an object.")) };
        let mut section = Map::new();
        for (field, field_value) in entry {
            if key == "pool" && field == "minWarmHosts" {
                let Some(hosts) = json::record(Some(field_value)) else { return Err("`pool.minWarmHosts` must be an object.".into()) };
                for (platform, count) in hosts {
                    if DevicePlatform::from_name(platform).is_none() {
                        return Err(format!("Unknown setting `pool.minWarmHosts.{platform}`."));
                    }
                    check_field(FieldRule::Int(L.min_warm_hosts), count, &format!("pool.minWarmHosts.{platform}"))?;
                }
                section.insert(field.clone(), field_value.clone());
                continue;
            }
            let Some(rule) = rule_of(rules, field) else { return Err(format!("Unknown setting `{key}.{field}`.")) };
            check_field(rule, field_value, &format!("{key}.{field}"))?;
            let kept = match (rule, field_value) {
                (FieldRule::Profiles(_), Value::Array(ids)) => ids.iter().cloned().collect::<IndexSet<Value>>().into_iter().collect(),
                _ => field_value.clone(),
            };
            section.insert(field.clone(), kept);
        }
        patch.insert(key.clone(), Value::Object(section));
    }
    // Every field was checked against its rule, so the patch always reads.
    json::from_value(Value::Object(patch)).map_err(|error| error.message().to_owned())
}

// The `deviceRef` session-tool reference (a chat row's "Show device" and screenshot thumbnail)

/// The result key `SESSION_TOOL_REFERENCE_KEYS` keeps through slimming.
pub const DEVICE_TOOL_REFERENCE_KEY: &str = "deviceRef";

/// What a device tool's result names: the device (its key), the lease, and a kept screenshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceToolReference {
    pub device: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_id: Option<String>,
    /// The device's display name ("Pixel 9"), for the row's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `device_action`: the action it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<DeviceActionKind>,
    /// `device_action`: the action-log summary, one line ("Tapped @e7 “Search”").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// `value` as a reference, or `None` when it is not one (it came through a provider: never trusted as is).
pub fn read_device_tool_reference(value: &Value) -> Option<DeviceToolReference> {
    let value = json::record(Some(value))?;
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let ref_part = rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,299}$");
    let device = text("device").filter(|device| ref_part.test(device))?;
    Some(DeviceToolReference {
        device: device.to_owned(),
        lease_id: text("leaseId").filter(|id| ref_part.test(id)).map(Into::into),
        screenshot_id: text("screenshotId").filter(|id| rt::re!(r"^[A-Za-z0-9_-]{1,64}$").test(id)).map(Into::into),
        name: one_line(text("name"), DEVICE_REF_NAME_MAX),
        action: text("action").and_then(DeviceActionKind::from_name),
        summary: one_line(text("summary"), DEVICE_REF_SUMMARY_MAX),
    })
}

const DEVICE_REF_NAME_MAX: usize = 120;
const DEVICE_REF_SUMMARY_MAX: usize = 200;

/// A short one-line text a provider relayed, or `None` (control characters or line breaks: refused).
fn one_line(value: Option<&str>, max: usize) -> Option<String> {
    let value = value?;
    if rt::re!(r"[\u0000-\u001f\u007f\u2028\u2029]").test(value) {
        return None;
    }
    let text = str16::trim(value);
    (!text.is_empty() && str16::len(text) <= max).then(|| text.to_owned())
}

/// The device a session-tool row links to, or `None` (only rows the host marked as its own session tool's).
pub fn device_tool_reference_of_activity_data(data: &Value) -> Option<DeviceToolReference> {
    session_tool_name_of_data(data)?;
    read_device_tool_reference(session_tool_references(data.as_object()?, &[DEVICE_TOOL_REFERENCE_KEY])?.get(DEVICE_TOOL_REFERENCE_KEY)?)
}

#[cfg(test)]
#[path = "devices_messages_test.rs"]
mod devices_messages_test;
