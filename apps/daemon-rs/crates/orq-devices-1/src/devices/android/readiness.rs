//! Port of apps/daemon/src/devices/android/readiness.ts: the local Android host's readiness checklist (devices spec §6.2), built
//! from one probe. Pure: the host gathers the probe, this turns it into checks with fix action ids the setup job runs. KVM, Node,
//! ffmpeg and Java have no fix action: the owner fixes those on the machine. Golden snapshots are not a check: each is made the
//! first time its profile is opened.
use orq_api_5::api_pkg::DeviceReadinessCheck;

/// `FIX_ACTIONS`: the fix action ids.
pub mod fix_actions {
    pub const SDK: &str = "install-android-sdk";
    pub const SYSTEM_IMAGE: &str = "install-system-image";
    /// `create-avd:<profile>`.
    pub fn avd(profile: &str) -> String {
        format!("create-avd:{profile}")
    }
    /// `create-snapshot:<profile>`.
    pub fn snapshot(profile: &str) -> String {
        format!("create-snapshot:{profile}")
    }
    /// `install-tool:<name>`.
    pub fn tool(name: &str) -> String {
        format!("install-tool:{name}")
    }
}

/// How this process can open /dev/kvm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KvmProbe {
    Direct,
    /// Through `sg kvm`.
    Sg,
    Denied { detail: String },
    Missing,
}
impl KvmProbe {
    /// Its `access`.
    pub const fn access(&self) -> &'static str {
        match self {
            KvmProbe::Direct => "direct",
            KvmProbe::Sg => "sg",
            KvmProbe::Denied { .. } => "denied",
            KvmProbe::Missing => "missing",
        }
    }
}

rt::string_enum! {
    /// [`ReadinessProbe::ffmpeg`].
    pub enum FfmpegProbe {
        Libx264 = "libx264",
        NoLibx264 = "no-libx264",
        Missing = "missing",
    }
}

/// [`ReadinessProbe::packages`]: the Android SDK packages installed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SdkPackagesProbe {
    pub cmdline_tools: bool,
    pub platform_tools: bool,
    pub emulator: bool,
    pub system_image: bool,
}

/// [`ReadinessProbe::avds`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvdProbe {
    pub profile: String,
    pub label: String,
    pub created: bool,
    pub snapshot: bool,
    /// Made for an older config; it is made again on the profile's next open (not a blocker). Absent in TS: false.
    pub outdated: bool,
}

/// [`ReadinessProbe::tools`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolProbe {
    pub name: String,
    pub version: String,
    pub installed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadinessProbe {
    pub kvm: KvmProbe,
    pub node_version: String,
    pub ffmpeg: FfmpegProbe,
    pub java: bool,
    pub packages: SdkPackagesProbe,
    pub avds: Vec<AvdProbe>,
    pub tools: Vec<ToolProbe>,
    /// The system image `packages.system_image` is about (absent: `ANDROID_SYSTEM_IMAGE`; an Apple Silicon Mac's is arm64-v8a).
    pub system_image: Option<String>,
}

pub const MIN_NODE_MAJOR: i64 = 22;

/// `v24.1.0` → 24; 0 when it is no version.
pub fn node_major(version: &str) -> i64 {
    todo!()
}

/// The checklist.
pub fn evaluate_readiness(probe: &ReadinessProbe) -> Vec<DeviceReadinessCheck> {
    todo!()
}

/// `ffmpeg -encoders` output → whether libx264 is there.
pub fn ffmpeg_has_libx264(encoders: &str) -> bool {
    todo!()
}

/// The members of a group in `/etc/group` text.
pub fn group_members(etc_group: &str, group: &str) -> Vec<String> {
    todo!()
}
