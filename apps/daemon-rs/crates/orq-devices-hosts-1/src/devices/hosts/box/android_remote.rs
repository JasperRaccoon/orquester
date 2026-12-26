//! Port of apps/daemon/src/devices/hosts/box/android-remote.ts: what a Linux box Android host runs and decides in its box (constants
//! and pure functions; the host is `android_host.rs`). The probe (Node, KVM directly or through `sg kvm`, ffmpeg with libx264, Java,
//! unzip, passwordless sudo, CPUs, free memory and disk, the GPU, the kvm group and systemd linger), the GPU modes a golden snapshot
//! tries, the environment problems an own machine's probe names with their fixes, the ffmpeg install, the box's device layout (the
//! Blacksmith device caches restore `android-sdk`, `avd` and `tools` under [`BOX_DEVICES_DIR`]), whether a profile's AVD and golden
//! snapshot came from the cache or were made here, the rental spec of a Linux device host, and its capacity.
use super::rental::DeviceHostRentalSpec;
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, AndroidAbi, BoxSizeOffer, DeviceCapacityBasis, DeviceHostKind, DeviceProfile, DeviceScreen, DevicesSettings, MachineProblem,
    android_image_abi,
};
pub use orq_boxes_github_1::boxes::github::device_cache::BOX_GOLDEN_MARKER;
use orq_boxes_github_1::boxes::github::device_cache::{ANDROID_GOLDEN_SNAPSHOT, BOX_DEVICES_DIR};
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::readiness::{FfmpegProbe, KvmProbe};
use rt::Env;
use rt::path::posix;
use rt::serde_ext::lenient;
use serde::{Deserialize, Serialize};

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
printf 'npm=%s\n' "$(command -v npm 2> /dev/null || true)"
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
    pub npm_path: Option<String>,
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
    todo!()
}

// GPU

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
    todo!()
}

/// The hardware GPU mode: the emulator renders with the host's OpenGL driver.
pub const HOST_GPU_MODE: &str = "host";

/// The GPU modes a golden snapshot made in the box tries, in order: rented runners (`kind` `box`) the device cache's order; an own
/// machine `host` first when its probe found a usable GPU and `host` did not already fail on that same GPU and emulator
/// (`host_failed_on` is what it failed on), then the software modes. Never empty.
pub fn box_gpu_modes(kind: DeviceHostKind, gpu: Option<&HostGpu>, host_failed_on: Option<&str>, emulator_revision: Option<&str>) -> Vec<&'static str> {
    todo!()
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
    todo!()
}

// Environment problems (an own machine's probe)

/// What an own Linux machine's probe found wrong for devices, each with its fix (tailnet machines spec §4.4.8): `/dev/kvm` closed to
/// the account, or open only through the desktop login's ACL (gone when nobody is logged in), and systemd linger off (orq-agent's
/// user services, and the emulators with them, stop at logout). `machine`: its name.
pub fn android_probe_problems(probe: &AndroidBoxProbe, machine: &str) -> Vec<MachineProblem> {
    todo!()
}

/// The base environment of the box's Android tools (`build_android_env` adds the rest): the probed PATH with Node's dir first. Reads
/// `path`, `node_path` and `java_home`.
pub fn box_base_env(probe: &AndroidBoxProbe) -> Env {
    todo!()
}

/// Install ffmpeg (Ubuntu/Debian, passwordless sudo: Blacksmith runners). The lists are refreshed only when the first try fails (a
/// fresh runner's lists are often current). Constant text.
pub const FFMPEG_INSTALL_SCRIPT: &str = r#"set -eu
apt() { sudo -n env DEBIAN_FRONTEND=noninteractive apt-get "$@"; }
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

/// The state of the profile's AVD under `avd_home`, where `x` runs.
pub async fn box_avd_state(x: &dyn DeviceExecutor, avd_home: &str, profile: &DeviceProfile) -> rt::Result<BoxAvdState> {
    todo!()
}

/// The profile's golden snapshot when it is usable now: its marker names this config, the installed emulator and the GPU mode it was
/// saved with (the cache's or the box's own probing).
pub async fn box_golden(x: &dyn DeviceExecutor, avd_home: &str, profile: &DeviceProfile, state: BoxAvdState, emulator_revision: Option<&str>) -> rt::Result<Option<BoxGolden>> {
    todo!()
}

/// A lease's screen from the AVD's own `config.ini` (what it really runs, whoever made it).
pub fn screen_of_config(config_text: &str) -> Option<DeviceScreen> {
    todo!()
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
    todo!()
}

/// What a Linux box host's capacity was measured from (`DeviceCapacity::basis`).
pub fn android_capacity_basis(probe: &AndroidBoxProbe, mem_available_bytes: Option<i64>, probed_at: &str) -> DeviceCapacityBasis {
    todo!()
}

/// A Blacksmith Linux device host's default size (8 emulators on 16 vCPU).
pub const DEFAULT_ANDROID_HOST_SIZE: &str = "blacksmith-16vcpu-ubuntu-2404";

/// What renting one Linux device host means from Settings → Devices: `pool.provider` (default Blacksmith), `pool.android_size` (a
/// Blacksmith runner label or size id; default [`DEFAULT_ANDROID_HOST_SIZE`]), the Linux host time limit
/// (`pool.android_lifetime_minutes`; Mac hosts keep `ios.lifetime_minutes`), and its price (`offers`: the provider's; `&[]`: none).
pub fn android_rental_spec(settings: &DevicesSettings, offers: &[BoxSizeOffer]) -> DeviceHostRentalSpec {
    todo!()
}
