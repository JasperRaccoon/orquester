//! Port of apps/daemon/src/devices/hosts/box/android-remote.ts: what a Linux box Android host runs and decides in its box (constants
//! and pure functions; the host is `android_host.rs`). The probe (Node, KVM directly or through `sg kvm`, ffmpeg with libx264, Java,
//! unzip, passwordless sudo, CPUs, free memory and disk, the GPU, the kvm group and systemd linger), the GPU modes a golden snapshot
//! tries, the environment problems an own machine's probe names with their fixes, the ffmpeg install, the box's device layout (the
//! Blacksmith device caches restore `android-sdk`, `avd` and `tools` under [`BOX_DEVICES_DIR`]), whether a profile's AVD and golden
//! snapshot came from the cache or were made here, the rental spec of a Linux device host, and its capacity.
use super::remote::{kilobytes, probe_path, probe_values, version_major};
use super::rental::DeviceHostRentalSpec;
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, AndroidAbi, BoxSizeOffer, DeviceCapacityBasis, DeviceHostAccel, DeviceHostKind, DeviceProfile, DeviceScreen, DevicesSettings,
    MachineProblem, MachineProblemCode, android_image_abi,
};
pub use orq_boxes_github_1::boxes::github::device_cache::BOX_GOLDEN_MARKER;
use orq_boxes_github_1::boxes::github::device_cache::{ANDROID_CACHE_SOURCE, ANDROID_GOLDEN_SNAPSHOT, ANDROID_RENTED_GPU_MODES, BOX_DEVICES_DIR};
use orq_boxes_github_1::boxes::github::workflow_template::{BLACKSMITH_LINUX_IMAGES, BLACKSMITH_LINUX_SIZES, blacksmith_runner_label};
use orq_devices_1::devices::android::avd_config::{AvdHardware, avd_name, avd_screen, parse_ini};
use orq_devices_1::devices::android::capacity::{CapacityInput, local_capacity};
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::readiness::{FfmpegProbe, KvmProbe};
use orq_devices_2::devices::toolchain::android_sdk::{avd_dir, profile_hash};
use orq_root_4::boxes::service::toolchain::SUDO_STOP_TRAP;
use rt::json::{self, Map, Value};
use rt::path::posix;
use rt::serde_ext::lenient;
use rt::{Env, num, str16};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// Where a Linux box of `provider` whose user's home is `home` keeps its device state: the device caches' dir on rented boxes,
/// `~/.orquester/devices` on an owner's own machine (`byo`).
pub fn box_android_root(provider: &str, home: &str) -> String {
    if provider == "byo" { posix::join(&[home, ".orquester", "devices"]) } else { BOX_DEVICES_DIR.to_owned() }
}

// Probe

/// `key=value` lines about the box (constant text; no secrets); `$1`: the device dir, whose disk is measured.
pub const ANDROID_PROBE_SCRIPT: &str = r#"PATH="$HOME/.local/bin:/usr/local/bin:$PATH"
export PATH
printf 'path=%s\n' "$PATH"
printf 'os=%s\n' "$(uname -s)"
user=$(id -un)
printf 'user=%s\n' "$user"
node=$(command -v node 2> /dev/null || true)
printf 'node=%s\n' "$node"
if [ -n "$node" ]; then printf 'node_version=%s\n' "$("$node" --version 2> /dev/null)"; fi
if [ ! -e /dev/kvm ]; then
  echo kvm=missing
elif [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
  echo kvm=direct
elif grep -Eq "^kvm:[^:]*:[^:]*:(.*,)?$user(,|\$)" /etc/group 2> /dev/null && sg kvm -c 'test -r /dev/kvm -a -w /dev/kvm' 2> /dev/null; then
  echo kvm=sg
else
  echo kvm=denied
fi
if command -v ffmpeg > /dev/null 2>&1; then
  if ffmpeg -hide_banner -encoders 2> /dev/null | grep -q libx264; then echo ffmpeg=libx264; else echo ffmpeg=no-libx264; fi
else
  echo ffmpeg=missing
fi
if java -version > /dev/null 2>&1; then echo java=1; else echo java=0; fi
printf 'java_home=%s\n' "${JAVA_HOME:-}"
if command -v unzip > /dev/null 2>&1; then echo unzip=1; else echo unzip=0; fi
if sudo -n true > /dev/null 2>&1; then echo sudo=1; else echo sudo=0; fi
printf 'cpus=%s\n' "$(nproc 2> /dev/null)"
printf 'groups=%s\n' "$(id -nG 2> /dev/null)"
if [ -e /dev/kvm ]; then printf 'kvm_mode=%s\n' "$(stat -c %a /dev/kvm 2> /dev/null)"; fi
awk '/^MemAvailable:/ { print "mem_available_kb=" $2 }' /proc/meminfo 2> /dev/null
d=${1:-$HOME}
while [ ! -d "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
df -Pk "$d" 2> /dev/null | awk 'NR == 2 { print "disk_free_kb=" $4 }'
if [ -e "/var/lib/systemd/linger/$user" ]; then echo linger=1; elif command -v loginctl > /dev/null 2>&1; then echo linger=0; fi
if [ -r /proc/driver/nvidia/version ]; then
  printf 'nvidia=%s\n' "$(awk 'NR == 1 { for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+[.][0-9]+([.][0-9]+)?$/) { print $i; exit } }' /proc/driver/nvidia/version)"
  if [ -r /dev/nvidiactl ] && [ -w /dev/nvidiactl ] && [ -r /dev/nvidia0 ] && [ -w /dev/nvidia0 ]; then echo nvidia_dev=1; else echo nvidia_dev=0; fi
fi
for node in /dev/dri/renderD*; do
  [ -e "$node" ] || continue
  name=$(basename "$node")
  driver=$(basename "$(readlink -f "/sys/class/drm/$name/device/driver" 2> /dev/null)" 2> /dev/null)
  if [ -r "$node" ] && [ -w "$node" ]; then access=1; else access=0; fi
  printf 'render=%s:%s:%s\n' "$name" "${driver:-unknown}" "$access"
done
xcheck=
if command -v xset > /dev/null 2>&1; then xcheck="xset q"; elif command -v xdpyinfo > /dev/null 2>&1; then xcheck=xdpyinfo; elif command -v xhost > /dev/null 2>&1; then xcheck=xhost; fi
limit=
if command -v timeout > /dev/null 2>&1; then limit="timeout 5"; fi
if [ -n "$xcheck" ]; then
  uid=$(id -u)
  for sock in /tmp/.X11-unix/X*; do
    [ -S "$sock" ] || continue
    display=":${sock##*/X}"
    found=
    for auth in /dev/null "${XAUTHORITY:-}" "$HOME/.Xauthority" "/run/user/$uid/.Xauthority" "/run/user/$uid/gdm/Xauthority" /run/user/$uid/xauth_* /run/user/$uid/.mutter-Xwaylandauth.*; do
      [ "$auth" = /dev/null ] || [ -f "$auth" -a -r "$auth" ] || continue
      if DISPLAY="$display" XAUTHORITY="$auth" $limit $xcheck > /dev/null 2>&1; then found=$auth; break; fi
    done
    [ -n "$found" ] || continue
    printf 'x_display=%s\n' "$display"
    if [ "$found" != /dev/null ]; then printf 'x_auth=%s\n' "$found"; fi
    break
  done
fi
"#;

/// What [`ANDROID_PROBE_SCRIPT`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidBoxProbe {
    pub path: String,
    pub os: String,
    pub user: String,
    pub node_path: Option<String>,
    pub node_version: Option<String>,
    pub node_major: Option<i64>,
    pub kvm: KvmProbe,
    pub ffmpeg: FfmpegProbe,
    pub java: bool,
    pub java_home: Option<String>,
    pub unzip: bool,
    pub sudo: bool,
    pub cpus: i64,
    /// The account's groups (`id -nG`).
    pub groups: Vec<String>,
    /// `/dev/kvm`'s octal mode (`660`), when it exists.
    pub kvm_mode: Option<String>,
    /// `MemAvailable` when probed; `None` when unknown.
    pub mem_available_bytes: Option<i64>,
    /// Free disk under the device dir (or the nearest existing parent); `None` when unknown.
    pub disk_free_bytes: Option<i64>,
    /// systemd linger for the account: off means user services stop at logout; `None` without systemd.
    pub linger: Option<bool>,
    pub gpu: AndroidGpuProbe,
}

/// [`AndroidGpuProbe::nvidia`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvidiaGpuProbe {
    pub version: Option<String>,
    /// Its device nodes open for the account.
    pub usable: bool,
}

/// [`AndroidGpuProbe::render`]: a DRM render node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderNodeProbe {
    pub node: String,
    pub driver: String,
    pub usable: bool,
}

/// [`AndroidGpuProbe::apple`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppleGpuProbe {
    pub chip: String,
}

/// [`AndroidGpuProbe::display`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XDisplayProbe {
    pub display: String,
    /// The cookie file that opened it; `None`: the server lets the account in without one, e.g. `xhost +SI:localuser:<user>`.
    pub xauthority: Option<String>,
}

/// What the probe found of the machine's GPU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidGpuProbe {
    /// The NVIDIA kernel driver is loaded (`/proc/driver/nvidia/version`).
    pub nvidia: Option<NvidiaGpuProbe>,
    /// DRM render nodes, their kernel driver, and whether the account can open them.
    pub render: Vec<RenderNodeProbe>,
    /// An Apple Silicon Mac's GPU (Metal; `machdep.cpu.brand_string` names the chip). Absent on Linux.
    pub apple: Option<AppleGpuProbe>,
    /// An X display the account can open (`xset q`, `xdpyinfo` or `xhost` answered on it). `None`: none, or no X client to check with
    /// (a Mac needs none: Metal).
    pub display: Option<XDisplayProbe>,
}

/// Reads [`ANDROID_PROBE_SCRIPT`]'s output.
pub fn parse_android_probe(stdout: &str) -> AndroidBoxProbe {
    let values = probe_values(stdout);
    let mut render = Vec::new();
    for line in rt::re!(r"\r?\n").split(stdout) {
        let Some(value) = line.strip_prefix("render=") else { continue };
        let mut parts = str16::trim(value).split(':');
        let (node, driver, access) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next());
        if !node.is_empty() {
            let driver = if driver.is_empty() { "unknown" } else { driver };
            render.push(RenderNodeProbe { node: node.to_owned(), driver: driver.to_owned(), usable: access == Some("1") });
        }
    }
    let raw = |key: &str| values.get(key).copied();
    let text = |key: &str| raw(key).filter(|value| !value.is_empty()).map(str::to_owned);
    let yes = |key: &str| raw(key) == Some("1");
    let node_version = text("node_version");
    let cpus = raw("cpus").map(num::number).filter(|cpus| !cpus.is_nan()).unwrap_or_default();
    AndroidBoxProbe {
        path: text("path").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_owned()),
        os: text("os").unwrap_or_else(|| "unknown".to_owned()),
        user: text("user").unwrap_or_else(|| "orquester".to_owned()),
        node_path: text("node"),
        node_major: node_version.as_deref().and_then(version_major),
        node_version,
        kvm: match raw("kvm") {
            Some("direct") => KvmProbe::Direct,
            Some("sg") => KvmProbe::Sg,
            Some("missing") => KvmProbe::Missing,
            _ => KvmProbe::Denied { detail: "/dev/kvm exists but the box user cannot open it: add it to the kvm group (or a udev rule with mode 0666).".to_owned() },
        },
        ffmpeg: raw("ffmpeg").and_then(FfmpegProbe::from_name).unwrap_or(FfmpegProbe::Missing),
        java: yes("java"),
        java_home: text("java_home"),
        unzip: yes("unzip"),
        sudo: yes("sudo"),
        cpus: num::max(1.0, cpus) as i64,
        groups: rt::re!(r"\s+").split(raw("groups").unwrap_or_default()).into_iter().filter(|group| !group.is_empty()).map(str::to_owned).collect(),
        kvm_mode: text("kvm_mode"),
        mem_available_bytes: kilobytes(raw("mem_available_kb")),
        disk_free_bytes: kilobytes(raw("disk_free_kb")),
        linger: match raw("linger") {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        },
        gpu: AndroidGpuProbe {
            nvidia: raw("nvidia").map(|_| NvidiaGpuProbe { version: text("nvidia"), usable: yes("nvidia_dev") }),
            render,
            apple: None,
            display: text("x_display").map(|display| XDisplayProbe { display, xauthority: text("x_auth") }),
        },
    }
}

// GPU

/// DRM drivers of real GPUs (Mesa renders on them with direct rendering); virtual and display-only ones are left out.
const HARDWARE_DRM_DRIVERS: &[&str] = &["amdgpu", "radeon", "i915", "xe", "nouveau", "nvidia", "msm", "panfrost", "v3d"];

rt::string_enum! {
    /// [`HostGpu::kind`].
    pub enum HostGpuKind {
        Nvidia = "nvidia",
        Mesa = "mesa",
        Apple = "apple",
    }
}

/// A GPU `-gpu host` can render on: an Apple Silicon Mac's (Metal), or on Linux NVIDIA's driver with its device nodes open or a
/// hardware render node the account can open, and an X display to reach it through. The Linux emulator's host renderer is GLX:
/// without a display it logs "Failed to open display" / "Could not start renderer" and QEMU stays up without ever booting (emulator
/// 37.3, measured on an RTX 3080 Ti); its EGL path (`ANDROID_EGL_ON_EGL=1`) boots but its shaders fail and it crashes once booted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostGpu {
    pub kind: HostGpuKind,
    /// "NVIDIA 550.54.14", "amdgpu (renderD128)": also what a failed `host` attempt is remembered by.
    pub detail: String,
    /// What a `-gpu host` emulator adds to its environment: `DISPLAY`, and `XAUTHORITY` when the display needs a cookie.
    pub env: Env,
}

/// The GPU `-gpu host` can use there.
pub fn usable_host_gpu(gpu: &AndroidGpuProbe) -> Option<HostGpu> {
    if let Some(apple) = &gpu.apple {
        return Some(HostGpu { kind: HostGpuKind::Apple, detail: format!("{} (Metal)", apple.chip), env: Env::new() });
    }
    let display = gpu.display.as_ref()?;
    let mut env = Env::from([("DISPLAY".to_owned(), display.display.clone())]);
    if let Some(xauthority) = display.xauthority.as_ref().filter(|file| !file.is_empty()) {
        env.insert("XAUTHORITY".to_owned(), xauthority.clone());
    }
    if let Some(nvidia) = gpu.nvidia.as_ref().filter(|nvidia| nvidia.usable) {
        return Some(HostGpu { kind: HostGpuKind::Nvidia, detail: format!("NVIDIA {}", nvidia.version.as_deref().unwrap_or("driver")), env });
    }
    let node = gpu.render.iter().find(|entry| entry.usable && HARDWARE_DRM_DRIVERS.contains(&entry.driver.as_str()))?;
    Some(HostGpu { kind: HostGpuKind::Mesa, detail: format!("{} ({})", node.driver, node.node), env })
}

/// The hardware GPU mode: the emulator renders with the host's OpenGL driver.
pub const HOST_GPU_MODE: &str = "host";

/// The GPU modes a golden snapshot made in the box tries, in order: rented runners (`kind` `box`) the device cache's order; an own
/// machine `host` first when its probe found a usable GPU and `host` did not already fail on that same GPU and emulator
/// (`host_failed_on` is what it failed on), then the software modes. Never empty.
pub fn box_gpu_modes(kind: DeviceHostKind, gpu: Option<&HostGpu>, host_failed_on: Option<&str>, emulator_revision: Option<&str>) -> Vec<&'static str> {
    if kind == DeviceHostKind::Box {
        return ANDROID_RENTED_GPU_MODES.to_vec();
    }
    let hardware = gpu.filter(|gpu| host_failed_on != Some(&gpu_signature(gpu, emulator_revision))).map(|_| HOST_GPU_MODE);
    hardware.into_iter().chain(["swangle_indirect", "swiftshader_indirect"]).collect()
}

/// What a failed `host` attempt is remembered by: a new driver or emulator tries `host` again.
pub fn gpu_signature(gpu: &HostGpu, emulator_revision: Option<&str>) -> String {
    format!("{} · emulator {}", gpu.detail, emulator_revision.unwrap_or("unknown"))
}

/// The guest command a `host` golden boot's frame is measured with: the screen woken (a display that timed out captures black), a
/// second to draw, then the PNG size of one frame.
pub const FRAME_BYTES_SCRIPT: &str = "input keyevent KEYCODE_WAKEUP; sleep 1; screencap -p | wc -c";

/// Below this a frame's PNG is one flat colour. Measured at 720×1616: a black frame (screen off) is 7,980 bytes, the home screen
/// about 779,000; the largest profile has fewer than twice the pixels.
pub const BLANK_FRAME_PNG_BYTES: i64 = 32 * 1024;

/// Why a `host` golden boot does not render on the GPU, or `None` when it does: `dumpsys SurfaceFlinger`'s `GLES:` line must be there
/// (no line, or a failed dump, confirms nothing) and name no software rasterizer (the emulator falls back to SwiftShader for a GPU it
/// blocklists), and a frame must not be blank (`frame_bytes`: the [`FRAME_BYTES_SCRIPT`] output).
pub fn host_render_problem(surface_flinger_dump: &str, frame_bytes: &str) -> Option<String> {
    let line = surface_flinger_dump.split('\n').find(|entry| rt::re!(r"^\s*GLES:").test(entry)).map(str16::trim);
    let Some(line) = line else {
        return Some("-gpu host could not be confirmed (dumpsys SurfaceFlinger names no GLES renderer)".to_owned());
    };
    if rt::re!(r"swiftshader|llvmpipe|softpipe|lavapipe", "i").test(line) {
        return Some(format!("-gpu host fell back to software rendering ({line})"));
    }
    let frame_bytes = str16::trim(frame_bytes);
    if !rt::re!(r"^\d+$").test(frame_bytes) {
        return Some("-gpu host could not be confirmed (no frame could be captured)".to_owned());
    }
    let bytes = num::number(frame_bytes);
    (bytes < BLANK_FRAME_PNG_BYTES as f64).then(|| format!("-gpu host renders a blank screen (a {}-byte frame)", num::to_string(bytes)))
}

// Environment problems (an own machine's probe)

/// What an own Linux machine's probe found wrong for devices, each with its fix: `/dev/kvm` closed to
/// the account, or open only through the desktop login's ACL (gone when nobody is logged in), and systemd linger off (orq-agent's
/// user services, and the emulators with them, stop at logout). root opens every device itself, and its orq-agent is a system
/// service. `machine`: its name.
pub fn android_probe_problems(probe: &AndroidBoxProbe, machine: &str) -> Vec<MachineProblem> {
    let user = &probe.user;
    let root = user == "root";
    let problem = |code, message, fix| MachineProblem { code, machine_id: None, message, fix: Some(fix) };
    let kvm_fix = format!("sudo usermod -aG kvm {user}, then log out and back in on {machine} (or restart orq-agent there)");
    let mut problems = Vec::new();
    if matches!(probe.kvm, KvmProbe::Denied { .. }) {
        let message = format!("{machine} can't open /dev/kvm for {user}, so it can't run Android emulators.");
        problems.push(problem(MachineProblemCode::KvmPermission, message, kvm_fix));
    } else if !root
        && probe.kvm == KvmProbe::Direct
        && !probe.groups.iter().any(|group| group == "kvm")
        && probe.kvm_mode.as_deref().is_some_and(|mode| !world_read_write(mode))
    {
        let message = format!("{machine} opens /dev/kvm only while someone is logged in at its desktop: emulators stop working after logout.");
        problems.push(problem(MachineProblemCode::KvmPermission, message, kvm_fix));
    }
    if !root && probe.linger == Some(false) {
        let message = format!("{machine} stops orq-agent and its emulators when {user} logs out (systemd linger is off).");
        problems.push(problem(MachineProblemCode::LingerOff, message, format!("sudo loginctl enable-linger {user}")));
    }
    problems
}

fn world_read_write(mode: &str) -> bool {
    let other = num::parse_int(&str16::slice_from(mode, -1), 8);
    other.is_finite() && (other as i64 & 6) == 6
}

/// The base environment of the box's Android tools (`build_android_env` adds the rest): the probed PATH with Node's dir first. Reads
/// `path`, `node_path` and `java_home`.
pub fn box_base_env(probe: &AndroidBoxProbe) -> Env {
    let path = probe_path(probe.node_path.as_deref(), &probe.path);
    let mut env = Env::from([("PATH".to_owned(), path), ("LANG".to_owned(), "C.UTF-8".to_owned())]);
    if let Some(java_home) = probe.java_home.as_ref().filter(|home| !home.is_empty()) {
        env.insert("JAVA_HOME".to_owned(), java_home.clone());
    }
    env
}

/// Install ffmpeg (Ubuntu/Debian, passwordless sudo: Blacksmith runners). The lists are refreshed only when the first try fails (a
/// fresh runner's lists are often current). Stopping it stops apt too ([`SUDO_STOP_TRAP`]). Constant text.
pub static FFMPEG_INSTALL_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    format!("set -eu\n{SUDO_STOP_TRAP}\n{FFMPEG_INSTALL}")
});
const FFMPEG_INSTALL: &str = r#"apt() { sudo -n env DEBIAN_FRONTEND=noninteractive apt-get "$@" & wait "$!"; }
if ! apt install -y -q --no-install-recommends ffmpeg; then
  apt update -q
  apt install -y -q --no-install-recommends ffmpeg
fi
ffmpeg -hide_banner -encoders 2> /dev/null | grep -q libx264
"#;

// AVDs and golden snapshots in the box

/// Every box golden snapshot is this named one (the device cache's layout too).
pub const BOX_GOLDEN_SNAPSHOT: &str = ANDROID_GOLDEN_SNAPSHOT;

/// `<avd>/orq-<profile>.avd/orq-box-golden.json` ([`BOX_GOLDEN_MARKER`]): a box golden snapshot, made in the box or by the device
/// cache's script. Written from this; [`box_golden`] reads the JSON itself, because it tells an absent or odd `emulatorRevision` or
/// `abi` from a valid one, which this type (TS only casts) reads as `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoxGoldenMarker {
    #[serde(deserialize_with = "lenient")]
    pub snapshot: String,
    /// The GPU mode it was saved with (a snapshot loads only with it).
    #[serde(deserialize_with = "lenient")]
    pub gpu: String,
    #[serde(deserialize_with = "lenient")]
    pub config_hash: String,
    #[serde(deserialize_with = "lenient")]
    pub emulator_revision: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub created_at: String,
    /// `"cache"`: made by the device-cache workflow (`boxes/github/device_cache.rs`).
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The system image's ABI it was saved from; absent: x86_64 (the device cache's and older markers).
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub abi: Option<AndroidAbi>,
}

/// The ABI of a (host-resolved) profile's system image.
pub fn profile_abi(profile: &DeviceProfile) -> AndroidAbi {
    android_image_abi(profile.system_image.as_deref().unwrap_or(ANDROID_SYSTEM_IMAGE)).unwrap_or(AndroidAbi::X86_64)
}

rt::string_enum! {
    /// A profile's AVD in the box.
    pub enum BoxAvdState {
        /// From the device cache, current.
        Cache = "cache",
        /// Made here, current.
        Built = "built",
        /// Made for an older config or without a marker (an untuned AVD of an older cache).
        Outdated = "outdated",
        Missing = "missing",
    }
}

rt::string_enum! {
    /// [`BoxGolden::source`].
    pub enum BoxGoldenSource {
        Cache = "cache",
        Built = "built",
    }
}

/// A usable golden snapshot: its name, the GPU mode leases boot with, and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxGolden {
    pub snapshot: String,
    pub gpu: String,
    pub source: BoxGoldenSource,
}

/// A marker file's object; `None` when it is not one or cannot be read.
async fn read_marker(x: &dyn DeviceExecutor, path: &str) -> rt::Result<Option<Map<String, Value>>> {
    let text = x.read_text(path).await?;
    Ok(match text.map(|text| json::parse(&text)) {
        Some(Ok(Value::Object(marker))) => Some(marker),
        _ => None,
    })
}

fn text_of<'a>(marker: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    marker.get(key).and_then(Value::as_str)
}

/// The state of the profile's AVD under `avd_home`, where `x` runs.
pub async fn box_avd_state(x: &dyn DeviceExecutor, avd_home: &str, profile: &DeviceProfile) -> rt::Result<BoxAvdState> {
    let dir = avd_dir(avd_home, &profile.id);
    if !x.exists(&posix::join(&[avd_home, &format!("{}.ini", avd_name(&profile.id))])).await? || !x.exists(&posix::join(&[&dir, "config.ini"])).await? {
        return Ok(BoxAvdState::Missing);
    }
    // The device cache's AVDs carry the same marker as ours (its script makes them the same way), with `source: "cache"`.
    let marker = read_marker(x, &posix::join(&[&dir, "orq-avd.json"])).await?;
    let Some(marker) = marker.filter(|marker| text_of(marker, "configHash") == Some(&profile_hash(profile))) else { return Ok(BoxAvdState::Outdated) };
    Ok(if text_of(&marker, "source") == Some(ANDROID_CACHE_SOURCE) { BoxAvdState::Cache } else { BoxAvdState::Built })
}

/// The profile's golden snapshot when it is usable now: its marker names this config, the installed emulator and the GPU mode it was
/// saved with (the cache's or the box's own probing).
pub async fn box_golden(x: &dyn DeviceExecutor, avd_home: &str, profile: &DeviceProfile, state: BoxAvdState, emulator_revision: Option<&str>) -> rt::Result<Option<BoxGolden>> {
    if state != BoxAvdState::Cache && state != BoxAvdState::Built {
        return Ok(None);
    }
    let dir = avd_dir(avd_home, &profile.id);
    if !x.exists(&posix::join(&[&dir, "snapshots", BOX_GOLDEN_SNAPSHOT, "snapshot.pb"])).await? {
        return Ok(None);
    }
    let Some(marker) = read_marker(x, &posix::join(&[&dir, BOX_GOLDEN_MARKER])).await? else { return Ok(None) };
    let revision = match marker.get("emulatorRevision") {
        Some(Value::Null) => emulator_revision.is_none(),
        Some(Value::String(revision)) => emulator_revision == Some(revision),
        _ => false,
    };
    if text_of(&marker, "snapshot") != Some(BOX_GOLDEN_SNAPSHOT) || text_of(&marker, "configHash") != Some(&profile_hash(profile)) || !revision {
        return Ok(None);
    }
    let Some(gpu) = text_of(&marker, "gpu").filter(|gpu| !gpu.is_empty()) else { return Ok(None) };
    // x86_64 and arm64 snapshots never stand in for each other (the config hash names the image too).
    let abi = match marker.get("abi") {
        None | Some(Value::Null) => Some(AndroidAbi::X86_64),
        Some(abi) => abi.as_str().and_then(AndroidAbi::from_name),
    };
    if abi != Some(profile_abi(profile)) {
        return Ok(None);
    }
    let source = if text_of(&marker, "source") == Some(ANDROID_CACHE_SOURCE) { BoxGoldenSource::Cache } else { BoxGoldenSource::Built };
    Ok(Some(BoxGolden { snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(), gpu: gpu.to_owned(), source }))
}

/// A lease's screen from the AVD's own `config.ini` (what it really runs, whoever made it).
pub fn screen_of_config(config_text: &str) -> Option<DeviceScreen> {
    let config = parse_ini(config_text);
    let positive = |key: &str| config.get(key).map(|value| num::number(value)).filter(|value| *value > 0.0);
    let (width, height, density) = (positive("hw.lcd.width")?, positive("hw.lcd.height")?, positive("hw.lcd.density")?);
    Some(avd_screen(&AvdHardware { device: String::new(), width: width as i64, height: height as i64, density: density as i64 }))
}

// Capacity and rental

/// No host runs more than this many emulators (the 17th aborts and may take others down).
pub const ANDROID_HOST_HARD_CAP: i64 = 16;
const GB: f64 = 1024.0 * 1024.0 * 1024.0;
/// A box emulator holds ≈3.5–3.6 GB; the box itself needs little beyond the hub and ffmpeg.
pub const BOX_EMULATOR_BYTES: f64 = 3.6 * GB;
pub const BOX_RESERVED_BYTES: f64 = 4.0 * GB;
/// vCPUs per emulator a box plans for (8 on 16 vCPU; ~1.8 cores each while swiped).
pub const VCPUS_PER_EMULATOR: i64 = 2;
/// Disk one read-only emulator instance may write (its overlays, the app under test, logs).
pub const BOX_EMULATOR_DISK_BYTES: f64 = 2.0 * GB;
/// Disk kept free on an own machine.
pub const BOX_DISK_RESERVED_BYTES: f64 = 4.0 * GB;

/// The argument of [`box_android_capacity`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoxAndroidCapacityInput {
    pub cpus: i64,
    pub mem_available_bytes: Option<i64>,
    /// Emulators running there now.
    pub running: i64,
    /// `None`: the disk does not count.
    pub free_disk_bytes: Option<i64>,
}

/// How many emulators a Linux box host may run: the least of the CPU formula (one per two vCPUs), the memory formula (running ones
/// plus what fits in `MemAvailable` above a 4 GB reserve), the disk formula when `free_disk_bytes` is given (an own machine: running
/// ones plus what fits above a 4 GB reserve) and the hard cap of 16.
pub fn box_android_capacity(input: &BoxAndroidCapacityInput) -> i64 {
    let by_cpu = input.cpus.div_euclid(VCPUS_PER_EMULATOR).max(1);
    let by_disk = input.free_disk_bytes.map_or(ANDROID_HOST_HARD_CAP, |disk| {
        let fits = ((disk as f64 - BOX_DISK_RESERVED_BYTES) / BOX_EMULATOR_DISK_BYTES).floor();
        input.running + fits.max(0.0) as i64
    });
    local_capacity(&CapacityInput {
        max_local_devices: ANDROID_HOST_HARD_CAP.min(by_cpu).min(by_disk),
        mem_available_bytes: input.mem_available_bytes,
        running: input.running,
        threads: input.cpus,
        reserved_bytes: Some(BOX_RESERVED_BYTES),
        emulator_bytes: Some(BOX_EMULATOR_BYTES),
    })
    .total
}

/// What a Linux box host's capacity was measured from (`DeviceCapacity::basis`).
pub fn android_capacity_basis(probe: &AndroidBoxProbe, mem_available_bytes: Option<i64>, probed_at: &str) -> DeviceCapacityBasis {
    DeviceCapacityBasis {
        cpus: probe.cpus,
        free_mem_bytes: mem_available_bytes.or(probe.mem_available_bytes).unwrap_or(0),
        free_disk_bytes: probe.disk_free_bytes,
        accel: matches!(probe.kvm, KvmProbe::Direct | KvmProbe::Sg).then_some(DeviceHostAccel::Kvm),
        probed_at: probed_at.to_owned(),
    }
}

/// A Blacksmith Linux device host's default size (8 emulators on 16 vCPU).
pub const DEFAULT_ANDROID_HOST_SIZE: &str = "blacksmith-16vcpu-ubuntu-2404";

/// What renting one Linux device host means from Settings → Devices: `pool.provider` (default Blacksmith), `pool.android_size` (a
/// Blacksmith runner label or size id; default [`DEFAULT_ANDROID_HOST_SIZE`]), the Linux host time limit
/// (`pool.android_lifetime_minutes`; Mac hosts keep `ios.lifetime_minutes`), and its price (`offers`: the provider's; `&[]`: none).
pub fn android_rental_spec(settings: &DevicesSettings, offers: &[BoxSizeOffer]) -> DeviceHostRentalSpec {
    let pool = &settings.pool;
    let provider = pool.provider.clone().unwrap_or_else(|| "blacksmith".to_owned());
    let lifetime_minutes = pool.android_lifetime_minutes;
    let size = pool.android_size.as_deref().unwrap_or(if provider == "blacksmith" { DEFAULT_ANDROID_HOST_SIZE } else { "" });
    if provider == "blacksmith" {
        for candidate in BLACKSMITH_LINUX_SIZES {
            let id = candidate.id.as_str();
            for image in std::iter::once(None).chain(BLACKSMITH_LINUX_IMAGES.iter().map(|entry| Some(entry.id.as_str()))) {
                let label = image.map_or_else(|| id.to_owned(), |image| blacksmith_runner_label(id, image));
                if label != size {
                    continue;
                }
                return DeviceHostRentalSpec {
                    provider,
                    size: id.to_owned(),
                    size_label: candidate.label.to_owned(),
                    image: Some(image.unwrap_or("ubuntu-2404").to_owned()),
                    hourly_usd: Some(num::round(candidate.per_minute_usd * 60.0 * 100.0) / 100.0),
                    lifetime_minutes,
                };
            }
        }
    }
    let offer = offers.iter().find(|entry| entry.id == size);
    DeviceHostRentalSpec {
        provider,
        size: size.to_owned(),
        size_label: offer.map_or(size, |offer| &offer.label).to_owned(),
        image: None,
        hourly_usd: offer.and_then(|offer| offer.hourly_usd),
        lifetime_minutes,
    }
}

#[cfg(test)]
#[path = "android_remote_test.rs"]
mod android_remote_test;
