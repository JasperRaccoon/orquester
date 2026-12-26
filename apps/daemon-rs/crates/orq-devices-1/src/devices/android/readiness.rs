//! Port of apps/daemon/src/devices/android/readiness.ts: the local Android host's readiness checklist (devices spec §6.2), built
//! from one probe. Pure: the host gathers the probe, this turns it into checks with fix action ids the setup job runs. KVM, Node,
//! ffmpeg and Java have no fix action: the owner fixes those on the machine. Golden snapshots are not a check: each is made the
//! first time its profile is opened.
use orq_api_5::api_pkg::{ANDROID_SYSTEM_IMAGE, DeviceReadinessCheck, DeviceReadinessState};
use rt::{num, str16};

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
    rt::re!(r"^v?(\d+)").exec(version).map_or(0, |found| num::number(found.str(1)) as i64)
}

/// The checklist.
pub fn evaluate_readiness(probe: &ReadinessProbe) -> Vec<DeviceReadinessCheck> {
    let check = |state: DeviceReadinessState, id: &str, label: &str, detail: &str, fix: Option<&str>| DeviceReadinessCheck {
        id: id.to_owned(),
        label: label.to_owned(),
        state,
        detail: Some(detail.to_owned()),
        fix_action_id: fix.map(String::from),
    };
    let ok = |id: &str, label: &str, detail: &str, fix: Option<&str>| check(DeviceReadinessState::Ok, id, label, detail, fix);
    let missing = |id: &str, label: &str, detail: &str, fix: Option<&str>| check(DeviceReadinessState::Missing, id, label, detail, fix);
    let error = |id: &str, label: &str, detail: &str| check(DeviceReadinessState::Error, id, label, detail, None);
    let mut checks = Vec::new();

    let kvm_label = "Hardware virtualization (/dev/kvm)";
    checks.push(match &probe.kvm {
        KvmProbe::Direct => ok("kvm", kvm_label, "Available", None),
        KvmProbe::Sg => ok("kvm", kvm_label, "Available through the kvm group (sg kvm); restart Orquester with SupplementaryGroups=kvm to use it directly", None),
        KvmProbe::Denied { detail } => error("kvm", kvm_label, detail),
        KvmProbe::Missing => error("kvm", kvm_label, "This machine has no /dev/kvm: enable virtualization (VT-x/AMD-V) or nested virtualization."),
    });

    let node_label = "Node.js 22 or newer";
    checks.push(if node_major(&probe.node_version) >= MIN_NODE_MAJOR {
        ok("node", node_label, &probe.node_version, None)
    } else {
        error("node", node_label, &format!("Orquester runs on Node {}; the device tools need {MIN_NODE_MAJOR} or newer.", probe.node_version))
    });

    let ffmpeg_label = "ffmpeg with libx264";
    checks.push(match probe.ffmpeg {
        FfmpegProbe::Libx264 => ok("ffmpeg", ffmpeg_label, "Found", None),
        FfmpegProbe::NoLibx264 => error("ffmpeg", ffmpeg_label, "ffmpeg has no libx264 encoder; install a build with it (apt install ffmpeg)."),
        FfmpegProbe::Missing => missing("ffmpeg", ffmpeg_label, "Install ffmpeg on this machine (apt install ffmpeg).", None),
    });

    let packages = &probe.packages;
    let sdk_ready = packages.cmdline_tools && packages.platform_tools && packages.emulator;
    let needs_java = !sdk_ready || !packages.system_image || probe.avds.iter().any(|avd| !avd.created);
    if needs_java {
        checks.push(if probe.java {
            ok("java", "Java 17 or newer", "Found", None)
        } else {
            missing("java", "Java 17 or newer", "The Android SDK tools need Java: install a JDK 17 (apt install openjdk-17-jre-headless).", None)
        });
    }

    let sdk_label = "Android SDK (platform-tools, emulator)";
    checks.push(if sdk_ready {
        ok("android-sdk", sdk_label, "Installed", Some(fix_actions::SDK))
    } else {
        let parts = [(packages.cmdline_tools, "command-line tools"), (packages.platform_tools, "platform-tools"), (packages.emulator, "emulator")];
        let absent: Vec<&str> = parts.into_iter().filter(|(installed, _)| !installed).map(|(_, name)| name).collect();
        missing("android-sdk", sdk_label, &format!("Not installed: {}", absent.join(", ")), Some(fix_actions::SDK))
    });
    let image_label = "Android 15 system image";
    checks.push(if packages.system_image {
        ok("system-image", image_label, probe.system_image.as_deref().unwrap_or(ANDROID_SYSTEM_IMAGE), Some(fix_actions::SYSTEM_IMAGE))
    } else {
        missing("system-image", image_label, "Not installed (about 2.3 GB to download)", Some(fix_actions::SYSTEM_IMAGE))
    });

    for avd in &probe.avds {
        let (id, label, fix) = (format!("avd:{}", avd.profile), format!("Emulator for {}", avd.label), fix_actions::avd(&avd.profile));
        checks.push(if avd.created {
            ok(&id, &label, if avd.snapshot { "Ready" } else { "Ready; prepared on first use (about 4 minutes, once)" }, Some(&fix))
        } else if avd.outdated {
            ok(&id, &label, "Updated on its next open (about 4 minutes, once)", Some(&fix))
        } else {
            missing(&id, &label, "Not created yet", Some(&fix))
        });
    }

    for tool in &probe.tools {
        let (id, fix) = (format!("tool:{}", tool.name), fix_actions::tool(&tool.name));
        checks.push(if tool.installed {
            ok(&id, &tool.name, &tool.version, Some(&fix))
        } else {
            missing(&id, &tool.name, &format!("Not installed ({})", tool.version), Some(&fix))
        });
    }
    checks
}

/// `ffmpeg -encoders` output → whether libx264 is there.
pub fn ffmpeg_has_libx264(encoders: &str) -> bool {
    rt::re!(r"\blibx264\b").test(encoders)
}

/// The members of a group in `/etc/group` text.
pub fn group_members(etc_group: &str, group: &str) -> Vec<String> {
    for line in etc_group.split('\n') {
        let mut fields = line.split(':');
        if fields.next() == Some(group) {
            let members = fields.nth(2).unwrap_or_default();
            return members.split(',').map(str16::trim).filter(|member| !member.is_empty()).map(String::from).collect();
        }
    }
    Vec::new()
}

#[cfg(test)]
#[path = "readiness_test.rs"]
mod readiness_test;
