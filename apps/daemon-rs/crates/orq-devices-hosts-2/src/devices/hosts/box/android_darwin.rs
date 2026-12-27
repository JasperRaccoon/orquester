//! Port of apps/daemon/src/devices/hosts/box/android-darwin.ts: Android emulators on an owner's Apple Silicon Mac (tailnet machines
//! spec §4.4 item 2), the macOS side of `android_host.rs` (constants and pure functions; the Linux side is `android_remote.rs`). The
//! Mac runs arm64-v8a system images under Hypervisor.framework (`hvf`), beside its iOS simulators (`host.rs`):
//!
//! - its own device root `~/.orquester/devices/android` (the iOS host keeps `~/.orquester/devices`: separate tools, hub and
//!   agent-device state, so neither host touches the other's processes);
//! - the probe: macOS and arm64, Node, `kern.hv_support` (and not a VM: Apple's VMs offer no nested Hypervisor.framework), the chip
//!   (its GPU renders `-gpu host` through Metal), CPUs, RAM, free memory (`vm_stat`), free disk, ffmpeg with libx264 (Homebrew's or the
//!   pinned one), Java 17+ (the pinned JRE, `JAVA_HOME`, or `/usr/libexec/java_home`), unzip;
//! - capacity from the probe and what the Mac's iOS simulators hold ([`mac_android_capacity`]);
//! - the readiness checks in Mac words (Hypervisor.framework, ffmpeg and Java installed by the host).
use super::shared_load::{IOS_SIM_CPUS, MachineDeviceLoad};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, AndroidAbi, DeviceCapacityBasis, DeviceHostAccel, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState,
    android_system_image_for,
};
use orq_devices_1::devices::android::capacity::{CapacityInput, local_capacity};
use orq_devices_1::devices::android::readiness::{FfmpegProbe, KvmProbe, fix_actions};
use orq_devices_2::devices::toolchain::macos::{FFMPEG_MAC_ARM64, TEMURIN_JRE_MAC_ARM64, mac_ffmpeg_bin_dir, mac_jre_home};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{
    ANDROID_HOST_HARD_CAP, AndroidBoxProbe, AndroidGpuProbe, AppleGpuProbe, BOX_DISK_RESERVED_BYTES, BOX_EMULATOR_BYTES, BOX_EMULATOR_DISK_BYTES,
    VCPUS_PER_EMULATOR,
};
use orq_devices_hosts_1::devices::hosts::r#box::remote::version_major;
use rt::path::posix;
use rt::{Env, num, str16};
use std::ops::{Deref, DerefMut};
use std::sync::LazyLock;

/// A Mac's Android device root: beside the iOS host's `~/.orquester/devices`, never inside its files.
pub fn mac_android_root(home: &str) -> String {
    posix::join(&[home, ".orquester", "devices", "android"])
}

/// A profile as an Apple Silicon Mac runs it: its system image's arm64-v8a build.
pub fn mac_profile(profile: &DeviceProfile) -> DeviceProfile {
    DeviceProfile { system_image: Some(android_system_image_for(profile.system_image.as_deref(), AndroidAbi::Arm64V8a)), ..profile.clone() }
}

/// The system image a Mac installs (every phase 1 profile shares one).
pub static MAC_ANDROID_SYSTEM_IMAGE: LazyLock<String> = LazyLock::new(|| android_system_image_for(Some(ANDROID_SYSTEM_IMAGE), AndroidAbi::Arm64V8a));

// Probe

/// `key=value` lines about the Mac; `$1` is the device root (its pinned ffmpeg and JRE are looked for there first, its disk is
/// measured). Constant text (the JRE dir comes from the pin); no secrets. `java -version` is never run through `/usr/bin/java`: without
/// a JDK that stub offers an install dialog on the Mac's screen.
pub static MAC_ANDROID_PROBE_SCRIPT: LazyLock<String> =
    LazyLock::new(|| PROBE_TEMPLATE.replace("@FFMPEG@", &mac_ffmpeg_bin_dir("$root")).replace("@JRE@", &mac_jre_home("$root")));
const PROBE_TEMPLATE: &str = r#"root=${1:-$HOME/.orquester/devices/android}
PATH="@FFMPEG@:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
export PATH
printf 'path=%s\n' "$PATH"
printf 'os=%s\n' "$(uname -s)"
printf 'arch=%s\n' "$(uname -m)"
user=$(id -un)
printf 'user=%s\n' "$user"
node=$(command -v node 2> /dev/null || true)
printf 'node=%s\n' "$node"
if [ -n "$node" ]; then printf 'node_version=%s\n' "$("$node" --version 2> /dev/null)"; fi
printf 'npm=%s\n' "$(command -v npm 2> /dev/null || true)"
printf 'hvf=%s\n' "$(sysctl -n kern.hv_support 2> /dev/null)"
printf 'vm=%s\n' "$(sysctl -n kern.hv_vmm_present 2> /dev/null)"
printf 'chip=%s\n' "$(sysctl -n machdep.cpu.brand_string 2> /dev/null)"
printf 'cpus=%s\n' "$(sysctl -n hw.ncpu 2> /dev/null)"
printf 'mem_total_bytes=%s\n' "$(sysctl -n hw.memsize 2> /dev/null)"
vm_stat 2> /dev/null | awk '/page size of/ { for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+$/) size = $i } /^Pages (free|inactive|speculative):/ { gsub(/[.]/, "", $NF); pages += $NF } END { if (size > 0) print "mem_available_bytes=" pages * size }'
ffmpeg=$(command -v ffmpeg 2> /dev/null || true)
printf 'ffmpeg_path=%s\n' "$ffmpeg"
if [ -z "$ffmpeg" ]; then
  echo ffmpeg=missing
elif "$ffmpeg" -hide_banner -encoders 2> /dev/null | grep -q libx264; then
  echo ffmpeg=libx264
else
  echo ffmpeg=no-libx264
fi
jre="@JRE@"
java_home=
if [ -x "$jre/bin/java" ] && "$jre/bin/java" -version > /dev/null 2>&1; then
  java_home=$jre
elif [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/java" ] && "$JAVA_HOME/bin/java" -version > /dev/null 2>&1; then
  java_home=$JAVA_HOME
elif [ -x /usr/libexec/java_home ] && /usr/libexec/java_home -v 17+ > /dev/null 2>&1; then
  java_home=$(/usr/libexec/java_home -v 17+ 2> /dev/null)
fi
if [ -n "$java_home" ]; then echo java=1; else echo java=0; fi
printf 'java_home=%s\n' "$java_home"
if command -v unzip > /dev/null 2>&1; then echo unzip=1; else echo unzip=0; fi
d=$root
while [ ! -d "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
df -Pk "$d" 2> /dev/null | awk 'NR == 2 { print "disk_free_kb=" $4 }'
"#;

/// A Mac's probe: the Linux probe's shape (what the shared host code reads; it derefs to it) plus what only a Mac reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacAndroidProbe {
    pub base: AndroidBoxProbe,
    /// `uname -m`: `arm64` on Apple Silicon.
    pub arch: Option<String>,
    /// `kern.hv_support`: Hypervisor.framework is available.
    pub hvf: bool,
    /// `kern.hv_vmm_present`: the Mac is itself a VM; `None` when unknown.
    pub vm: Option<bool>,
    /// "Apple M4 Max"; `None` when unknown.
    pub chip: Option<String>,
    /// `hw.memsize`; `None` when unknown.
    pub mem_total_bytes: Option<i64>,
    pub ffmpeg_path: Option<String>,
}
impl Deref for MacAndroidProbe {
    type Target = AndroidBoxProbe;
    fn deref(&self) -> &AndroidBoxProbe {
        &self.base
    }
}
impl DerefMut for MacAndroidProbe {
    fn deref_mut(&mut self) -> &mut AndroidBoxProbe {
        &mut self.base
    }
}

/// Reads [`MAC_ANDROID_PROBE_SCRIPT`]'s output.
pub fn parse_mac_android_probe(stdout: &str) -> MacAndroidProbe {
    let mut values: IndexMap<&str, &str> = IndexMap::new();
    for line in rt::re!(r"\r?\n").split(stdout) {
        if let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) {
            values.insert(key, str16::trim(value));
        }
    }
    let raw = |key: &str| values.get(key).copied();
    let text = |key: &str| raw(key).filter(|value| !value.is_empty()).map(str::to_owned);
    let count = |key: &str| raw(key).filter(|value| !value.is_empty()).map(num::number).filter(|value| value.is_finite() && *value >= 0.0);
    let node_version = text("node_version");
    let hvf = raw("hvf") == Some("1");
    let vm = match raw("vm") {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };
    let chip = text("chip");
    let arch = text("arch");
    let apple = chip.clone().filter(|_| arch.as_deref() == Some("arm64")).map(|chip| AppleGpuProbe { chip });
    MacAndroidProbe {
        base: AndroidBoxProbe {
            path: text("path").unwrap_or_else(|| "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_owned()),
            os: text("os").unwrap_or_else(|| "unknown".to_owned()),
            user: text("user").unwrap_or_else(|| "orquester".to_owned()),
            node_path: text("node"),
            node_major: node_version.as_deref().and_then(version_major),
            node_version,
            npm_path: text("npm"),
            // The shared code's "hypervisor reachable": Hypervisor.framework needs no group or device node.
            kvm: if hvf && vm != Some(true) { KvmProbe::Direct } else { KvmProbe::Missing },
            ffmpeg: match raw("ffmpeg") {
                Some("libx264") => FfmpegProbe::Libx264,
                Some("no-libx264") => FfmpegProbe::NoLibx264,
                _ => FfmpegProbe::Missing,
            },
            java: raw("java") == Some("1"),
            java_home: text("java_home"),
            unzip: raw("unzip") == Some("1"),
            sudo: false,
            cpus: num::max(1.0, count("cpus").unwrap_or(1.0)) as i64,
            groups: Vec::new(),
            kvm_mode: None,
            mem_available_bytes: count("mem_available_bytes").map(|bytes| bytes as i64),
            disk_free_bytes: count("disk_free_kb").map(|kb| (kb * 1024.0) as i64),
            linger: None,
            gpu: AndroidGpuProbe { apple, ..Default::default() },
        },
        arch,
        hvf,
        vm,
        chip,
        mem_total_bytes: count("mem_total_bytes").map(|bytes| bytes as i64),
        ffmpeg_path: text("ffmpeg_path"),
    }
}

/// Why this Mac cannot run Android emulators, or `None` when it can: macOS on Apple Silicon (arm64 images; an Intel Mac is not
/// supported here), Hypervisor.framework outside a VM, Node 22+.
pub fn mac_android_blocker(probe: &MacAndroidProbe, label: &str) -> Option<String> {
    if probe.os != "Darwin" {
        return Some(format!("{label} is not a Mac."));
    }
    if probe.arch.as_deref() != Some("arm64") {
        return Some(format!("{label} is not an Apple Silicon Mac: Android emulators on a Mac need Apple Silicon (arm64 system images)."));
    }
    if probe.vm == Some(true) {
        return Some(format!("{label} is a virtual Mac: Android emulators need Hypervisor.framework, which macOS VMs do not offer."));
    }
    if !probe.hvf {
        return Some(format!("{label} reports no Hypervisor.framework (kern.hv_support is 0), so it cannot run Android emulators."));
    }
    if probe.node_path.is_none() || probe.node_major.is_none_or(|major| major < 22) {
        let has = probe.node_version.as_ref().map(|version| format!(" (it has {version})")).unwrap_or_default();
        return Some(format!("{label} needs Node.js 22 or newer{has}: install it there, then try again."));
    }
    None
}

/// The first check's line once the Mac passed it.
pub fn mac_basics_detail(probe: &MacAndroidProbe) -> String {
    let version = probe.node_version.as_deref().unwrap_or("null");
    format!("Node {version}, Hypervisor.framework on {}, {} CPUs", probe.chip.as_deref().unwrap_or("Apple Silicon"), probe.cpus)
}

/// The base environment of the Mac's Android tools (`build_android_env` adds the rest): the probed PATH with Node's dir first, a UTF-8
/// locale macOS has, the JRE. Only the probe's `path`, `node_path` and `java_home` are read.
pub fn mac_base_env(probe: &AndroidBoxProbe) -> Env {
    let java_home = probe.java_home.as_deref().filter(|home| !home.is_empty());
    let node_dir = probe.node_path.as_deref().filter(|node| !node.is_empty()).map(posix::dirname);
    let java_bin = java_home.map(|home| posix::join(&[home, "bin"]));
    let dirs: Vec<String> = [node_dir, java_bin, Some(probe.path.clone())].into_iter().flatten().filter(|dir| !dir.is_empty()).collect();
    let mut env = Env::from_iter([("PATH".to_owned(), dirs.join(":")), ("LANG".to_owned(), "en_US.UTF-8".to_owned())]);
    if let Some(home) = java_home {
        env.insert("JAVA_HOME".to_owned(), home.to_owned());
    }
    env
}

// Capacity

/// Kept free on the owner's Mac for macOS and its apps (as the iOS host keeps: `simslim_capacity.rs`).
pub const MAC_ANDROID_RESERVED_BYTES: f64 = 8.0 * 1024.0 * 1024.0 * 1024.0;

/// The argument of [`mac_android_capacity`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MacAndroidCapacityInput {
    pub cpus: i64,
    /// `hw.memsize`; `None` when unknown.
    pub host_bytes: Option<i64>,
    /// Free memory now (`vm_stat`): what the Mac's running simulators and emulators already took is out of it.
    pub mem_available_bytes: Option<i64>,
    pub free_disk_bytes: Option<i64>,
    /// This host's emulators running now.
    pub running: i64,
    /// What the Mac's iOS simulators hold (their active leases and memory budget).
    pub ios: MachineDeviceLoad,
}

/// How many emulators a Mac may run beside its simulators: the least of
/// - CPU: one per two cores after a core per leased simulator;
/// - memory, as a ceiling: RAM minus an 8 GB reserve and the simulators' budget, per 3.6 GB emulator;
/// - memory now: running ones plus what fits in free memory above the reserve (a simulator still booting is not out of free memory yet:
///   the ceiling covers it);
/// - disk: running ones plus what fits above a 4 GB reserve, 2 GB each;
/// - the hard cap of 16.
pub fn mac_android_capacity(input: &MacAndroidCapacityInput) -> i64 {
    let fits = |bytes: f64, each: f64| num::max(0.0, (bytes / each).floor()) as i64;
    let by_cpu = (input.cpus - input.ios.devices * IOS_SIM_CPUS).div_euclid(VCPUS_PER_EMULATOR).max(0);
    let by_ceiling = input
        .host_bytes
        .filter(|bytes| *bytes > 0)
        .map_or(ANDROID_HOST_HARD_CAP, |bytes| fits(bytes as f64 - MAC_ANDROID_RESERVED_BYTES - input.ios.bytes, BOX_EMULATOR_BYTES));
    let by_disk = input
        .free_disk_bytes
        .map_or(ANDROID_HOST_HARD_CAP, |disk| input.running + fits(disk as f64 - BOX_DISK_RESERVED_BYTES, BOX_EMULATOR_DISK_BYTES));
    local_capacity(&CapacityInput {
        max_local_devices: ANDROID_HOST_HARD_CAP.min(by_cpu).min(by_ceiling).min(by_disk),
        mem_available_bytes: input.mem_available_bytes,
        running: input.running,
        threads: input.cpus,
        reserved_bytes: Some(MAC_ANDROID_RESERVED_BYTES),
        emulator_bytes: Some(BOX_EMULATOR_BYTES),
    })
    .total
}

/// What the Mac's Android capacity was measured from (`DeviceCapacity::basis`).
pub fn mac_android_capacity_basis(probe: &MacAndroidProbe, mem_available_bytes: Option<i64>, probed_at: &str) -> DeviceCapacityBasis {
    DeviceCapacityBasis {
        cpus: probe.cpus,
        free_mem_bytes: mem_available_bytes.or(probe.mem_available_bytes).unwrap_or(0),
        free_disk_bytes: probe.disk_free_bytes,
        accel: (probe.hvf && probe.vm != Some(true)).then_some(DeviceHostAccel::Hvf),
        probed_at: probed_at.to_owned(),
    }
}

// Readiness

pub const MAC_HVF_CHECK_LABEL: &str = "Hardware virtualization (Hypervisor.framework)";

/// The check shown before the first probe.
pub fn mac_unchecked_checks() -> Vec<DeviceReadinessCheck> {
    [("hvf", MAC_HVF_CHECK_LABEL), ("node", "Node.js 22 or newer")]
        .map(|(id, label)| DeviceReadinessCheck {
            id: id.to_owned(),
            label: label.to_owned(),
            state: DeviceReadinessState::Missing,
            detail: Some("Not checked yet".to_owned()),
            fix_action_id: None,
        })
        .into()
}

/// The shared checklist (`evaluate_readiness`) in a Mac's words: Hypervisor.framework instead of `/dev/kvm`, and ffmpeg and Java as what
/// preparing the host installs (pinned, under its device dir) rather than an `apt install` for the owner.
pub fn mac_android_checks(checks: &[DeviceReadinessCheck], probe: &MacAndroidProbe) -> Vec<DeviceReadinessCheck> {
    let prepared = |check: &DeviceReadinessCheck, what: String| DeviceReadinessCheck {
        state: DeviceReadinessState::Missing,
        detail: Some(format!("Installed when the host is prepared ({what})")),
        fix_action_id: Some(fix_actions::SDK.to_owned()),
        ..check.clone()
    };
    let found = |check: &DeviceReadinessCheck, path: &Option<String>| DeviceReadinessCheck { detail: path.clone().or_else(|| check.detail.clone()), ..check.clone() };
    let one = |check: &DeviceReadinessCheck| {
        let ok = check.state == DeviceReadinessState::Ok;
        match check.id.as_str() {
            "kvm" => {
                let (state, detail) = if probe.hvf && probe.vm != Some(true) {
                    (DeviceReadinessState::Ok, probe.chip.as_deref().unwrap_or("Available"))
                } else if probe.vm == Some(true) {
                    (DeviceReadinessState::Error, "This Mac is a VM: macOS VMs offer no Hypervisor.framework.")
                } else {
                    (DeviceReadinessState::Error, "Not available on this Mac (kern.hv_support is 0).")
                };
                DeviceReadinessCheck { id: "hvf".to_owned(), label: MAC_HVF_CHECK_LABEL.to_owned(), state, detail: Some(detail.to_owned()), fix_action_id: None }
            }
            "ffmpeg" if ok => found(check, &probe.ffmpeg_path),
            "ffmpeg" => prepared(check, format!("ffmpeg {} with libx264", FFMPEG_MAC_ARM64.version)),
            "java" if ok => found(check, &probe.java_home),
            "java" => prepared(check, format!("Temurin {} JRE", TEMURIN_JRE_MAC_ARM64.version)),
            _ => check.clone(),
        }
    };
    checks.iter().map(one).collect()
}

#[cfg(test)]
#[path = "android_darwin_test.rs"]
mod android_darwin_test;
