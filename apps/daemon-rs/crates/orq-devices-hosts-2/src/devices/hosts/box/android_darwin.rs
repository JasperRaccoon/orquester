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
use super::shared_load::MachineDeviceLoad;
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, AndroidAbi, DeviceCapacityBasis, DeviceHostAccel, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState,
    android_system_image_for,
};
use orq_devices_2::devices::toolchain::macos::{mac_ffmpeg_bin_dir, mac_jre_home};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::AndroidBoxProbe;
use rt::Env;
use rt::path::posix;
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
    todo!()
}

/// Why this Mac cannot run Android emulators, or `None` when it can: macOS on Apple Silicon (arm64 images; an Intel Mac is not
/// supported here), Hypervisor.framework outside a VM, Node 22+.
pub fn mac_android_blocker(probe: &MacAndroidProbe, label: &str) -> Option<String> {
    todo!()
}

/// The first check's line once the Mac passed it.
pub fn mac_basics_detail(probe: &MacAndroidProbe) -> String {
    todo!()
}

/// The base environment of the Mac's Android tools (`build_android_env` adds the rest): the probed PATH with Node's dir first, a UTF-8
/// locale macOS has, the JRE. Only the probe's `path`, `node_path` and `java_home` are read.
pub fn mac_base_env(probe: &AndroidBoxProbe) -> Env {
    todo!()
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
    todo!()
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
    todo!()
}
