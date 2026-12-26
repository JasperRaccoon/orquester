//! Port of apps/daemon/src/boxes/github/device-cache.ts
//!
//! Device-host caches on Blacksmith boxes (Devices phase 2, spec §2 goal 6 and §5): where a device host keeps the Android SDK,
//! AVDs and device tools in the box, the `actions/cache` keys and paths the workflows restore and save them under, and the shell
//! scripts the cache-warming workflow (`orquester-device-cache.yml`) runs to build them.
//!
//! The device service imports the box paths from here so the box it drives finds what the box workflow restored. Box runs only
//! restore (a destroy cancels the run, so a post-job save would never run); the separate cache-warming run builds and saves.
//!
//! A key changes whenever what it covers changes (packages, tool versions, Node major, the Xcode build; the Android key hashes its
//! generated AVD script, which the box host's own AVD modules write), so a stale cache is never restored; bump
//! [`DEVICE_CACHE_VERSION`] to drop every cache when the layout itself changes. Restore and save must use the same path lists
//! (`actions/cache` versions an entry by its paths): both come from the constants here.
use orq_api_5::api_pkg::{ANDROID_SYSTEM_IMAGE, DevicePlatform, DeviceProfile, device_profile};
use orq_config_3::config_pkg::DEFAULT_ANDROID_DEVICE_PROFILE_IDS;
use orq_devices_1::devices::android::avd_config::{CUTOUT_FILL_LOOKUP, CUTOUT_RECT_LOOKUP, avd_hardware, avd_name};
use orq_devices_1::devices::android::emulator::{CONSOLE_PORT_MIN, EMULATOR_GPU_MODE, EmulatorLaunch, emulator_args, grpc_port_for};
use orq_devices_1::devices::android::env::android_layout_at;
use orq_devices_1::devices::android::golden::{
    CLOSE_SYSTEM_DIALOGS_SCRIPT, GOLDEN_BOOT_TIMEOUT_MS, GUEST_SETTINGS_SCRIPT, SETTLE_CPU_PERCENT, SETTLE_MAX_MS, SETTLE_WINDOW_MS, SYSTEM_UI_PIDOF,
    SYSTEM_UI_POLL, SYSTEM_UI_SETTLE_MS,
};
use orq_devices_1::devices::toolchain::npm_tools::NPM_CI_SCRIPT;
use orq_devices_2::devices::toolchain::DeviceToolName;
use orq_devices_2::devices::toolchain::android_sdk::{CMDLINE_TOOLS, SDK_PACKAGES, profile_hash};
use rt::{json, str16};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// Pinned device tools (`apps/daemon/src/devices/tool-versions.json`, owned by the device service).
pub use orq_devices_2::devices::toolchain::DEVICE_TOOL_VERSIONS;

rt::string_enum! {
    /// Which OS a Blacksmith box runs.
    pub enum BlacksmithOs { Macos = "macos", Linux = "linux" }
}
pub const BLACKSMITH_OSES: &[BlacksmithOs] = BlacksmithOs::ALL;

rt::string_enum! {
    /// What the box workflow prepares before `orq-agent` starts.
    pub enum BlacksmithPrepare {
        None = "none",
        /// Restores the device caches.
        Devices = "devices",
    }
}
pub const BLACKSMITH_PREPARES: &[BlacksmithPrepare] = BlacksmithPrepare::ALL;

/// Bump to drop every device cache (a layout change the keys below do not cover).
pub const DEVICE_CACHE_VERSION: &str = "v1";

// Box paths (the workflow's paths step makes /var/lib/orquester the runner user's)

/// Device state in a box.
pub const BOX_DEVICES_DIR: &str = "/var/lib/orquester/devices";
/// `ANDROID_HOME`/`ANDROID_SDK_ROOT`: cmdline-tools, platform-tools, emulator, the system image.
pub const BOX_ANDROID_SDK_DIR: &str = "/var/lib/orquester/devices/android-sdk";
/// `ANDROID_AVD_HOME`: the cached profiles' AVDs with their golden snapshots.
pub const BOX_ANDROID_AVD_DIR: &str = "/var/lib/orquester/devices/avd";
/// npm prefix of the pinned device tools: binaries in `node_modules/.bin`.
pub const BOX_DEVICE_TOOLS_DIR: &str = "/var/lib/orquester/devices/tools";
/// agent-device's iOS XCTest runner build (DerivedData, ~25 MB); agent-device keeps it in the runner user's home.
pub const BOX_APPLE_RUNNER_DIR: &str = "~/.agent-device/apple-runner";
/// The Node major `actions/setup-node` installs for device tools (part of the tools cache key: native modules).
pub const DEVICE_NODE_VERSION: &str = "22";

/// A pinned tool's binary in a box.
fn box_device_tool_bin(tool: DeviceToolName) -> String {
    format!("{BOX_DEVICE_TOOLS_DIR}/node_modules/.bin/{tool}")
}

// Android (Linux boxes)

/// sdkmanager packages installed next to cmdline-tools: the box host's list ([`SDK_PACKAGES`] and the image).
const ANDROID_SDK_PACKAGES: [&str; 3] = [SDK_PACKAGES[0], SDK_PACKAGES[1], ANDROID_SYSTEM_IMAGE];

/// The profiles the cache holds an AVD and golden snapshot of: Settings' default Android profiles (a box host makes any other
/// profile's AVD itself, on its first open). Every default id is an Android profile of this build.
fn android_cache_profiles() -> impl Iterator<Item = &'static DeviceProfile> {
    DEFAULT_ANDROID_DEVICE_PROFILE_IDS.iter().filter_map(|id| device_profile(id)).filter(|profile| profile.platform == DevicePlatform::Android)
}
/// The snapshot each AVD's golden boot is saved as (`adb emu avd snapshot save`); leases boot from it read-only.
pub const ANDROID_GOLDEN_SNAPSHOT: &str = "orq-golden";
/// GPU modes a rented Linux host's golden snapshot is tried with, in order (the cache's script and a box host making its own
/// alike); the one that worked is recorded in [`BOX_GOLDEN_MARKER`] (a snapshot loads only with the mode it was saved with).
pub const ANDROID_RENTED_GPU_MODES: &[&str] = &["swiftshader_indirect", "swangle_indirect"];
/// `<avd>/orq-<profile>.avd/orq-box-golden.json`: a box golden snapshot's GPU mode, config hash and emulator revision.
pub const BOX_GOLDEN_MARKER: &str = "orq-box-golden.json";
/// The cache's AVDs and golden snapshots carry this as their markers' `source`.
pub const ANDROID_CACHE_SOURCE: &str = "cache";
/// Bump to drop the Android cache alone (a change its script does not show); 2: AVDs tuned like a box host's.
const ANDROID_CACHE_VERSION: &str = "v2";

// Android step scripts (bash; constants only: no workflow input reaches them)

/// Single-quote a value for bash.
fn sq(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Install cmdline-tools (the box host's pinned build, checksum verified) and the SDK packages into [`BOX_ANDROID_SDK_DIR`] (needs
/// Java 17+).
pub static ANDROID_SDK_STEP_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    format!(
r#"set -eu
SDK={BOX_ANDROID_SDK_DIR}
mkdir -p "$SDK/cmdline-tools" {BOX_ANDROID_AVD_DIR}
curl -fsSL --retry 3 -o "$RUNNER_TEMP/cmdline-tools.zip" {url}
sum=$(sha256sum "$RUNNER_TEMP/cmdline-tools.zip" | awk '{{ print $1 }}')
if [ "$sum" != {sha256} ]; then
  echo "::error::cmdline-tools checksum mismatch ($sum)"
  exit 1
fi
rm -rf "$SDK/cmdline-tools/latest" "$RUNNER_TEMP/cmdline-tools"
unzip -q "$RUNNER_TEMP/cmdline-tools.zip" -d "$RUNNER_TEMP"
mv "$RUNNER_TEMP/cmdline-tools" "$SDK/cmdline-tools/latest"
rm -f "$RUNNER_TEMP/cmdline-tools.zip"
SM="$SDK/cmdline-tools/latest/bin/sdkmanager"
yes 2> /dev/null | "$SM" --sdk_root="$SDK" --licenses > /dev/null || true
"$SM" --sdk_root="$SDK" --install {packages}
"$SDK/emulator/emulator" -version | head -1
"#,
    url = sq(&CMDLINE_TOOLS.download.url),
    sha256 = sq(&CMDLINE_TOOLS.download.sha256),
    packages = ANDROID_SDK_PACKAGES.iter().map(|id| sq(id)).collect::<Vec<_>>().join(" ")
)
});

/// The emulator flags of a golden boot ([`emulator_args`]) with the AVD, ports and GPU mode as shell variables.
fn golden_boot_args() -> String {
    let launch = EmulatorLaunch {
        avd: "ORQ_AVD".into(),
        console_port: 65531,
        grpc_port: 65533,
        golden: true,
        gpu: Some("ORQ_GPU".into()),
        snapshot: Some(ANDROID_GOLDEN_SNAPSHOT.into()),
        ..Default::default()
    };
    let args = emulator_args(&launch).into_iter().map(|arg| match arg.as_str() {
        "ORQ_AVD" => "\"$name\"".to_owned(),
        "ORQ_GPU" => "\"$gpu\"".to_owned(),
        "65531" => "\"$CONSOLE_PORT\"".to_owned(),
        "65533" => "\"$GRPC_PORT\"".to_owned(),
        arg => sq(arg),
    });
    args.collect::<Vec<_>>().join(" ")
}

/// `tune.mjs`: runs `avd-tuning.mjs` (the daemon's own config patch, dp cutout and its overlays) in the workflow.
fn avd_tune_driver() -> String {
    format!(
r#"import {{ readFileSync, writeFileSync }} from "node:fs";
import {{ cutoutOverlayPlan, cutoutSpecInDp, hasAvdPlaceholders, parseIni, patchAvdConfig }} from "./avd-tuning.mjs";
const [command, ...args] = process.argv.slice(2);
if (command === "patch") {{
  const [file, name, width, height, density, gpuMode] = args;
  const original = readFileSync(file, "utf8");
  const patched = patchAvdConfig(original, {{ name, hardware: {{ width: Number(width), height: Number(height), density: Number(density) }}, gpuMode }});
  if (hasAvdPlaceholders(patched)) {{
    console.error(name + "'s config.ini still has avdmanager placeholders");
    process.exit(1);
  }}
  writeFileSync(file, patched);
  const deviceDensity = Number(parseIni(original).get("hw.lcd.density"));
  console.log(Number.isInteger(deviceDensity) && deviceDensity > 0 ? String(deviceDensity) : "");
}} else if (command === "cutout") {{
  console.log(cutoutSpecInDp(args[0] ?? "", Number(args[1])) ?? "");
}} else if (command === "cutout-plan") {{
  const [part, dp, rect, fill, density, overlayList] = args;
  const commands = cutoutOverlayPlan({{ dp, rect, fill, density: Number(density), overlayList }})[part];
  if (!commands) process.exit(2);
  if (commands.length > 0) console.log(commands.join("\n"));
}} else if (command === "avd-marker") {{
  const [file, profile, configHash, deviceDensity] = args;
  const marker = {{ profile, configHash, createdAt: new Date().toISOString(), ...(deviceDensity ? {{ deviceDensity: Number(deviceDensity) }} : {{}}), source: {source} }};
  writeFileSync(file, JSON.stringify(marker) + "\n");
}} else if (command === "golden-marker") {{
  const [file, gpu, configHash, sdk] = args;
  let emulatorRevision = null;
  try {{
    emulatorRevision = /^Pkg\.Revision=(.+)$/m.exec(readFileSync(sdk + "/emulator/source.properties", "utf8"))?.[1]?.trim() ?? null;
  }} catch {{}}
  const marker = {{ snapshot: {snapshot}, gpu, configHash, emulatorRevision, createdAt: new Date().toISOString(), source: {source} }};
  writeFileSync(file, JSON.stringify(marker) + "\n");
}} else {{
  process.exit(2);
}}
"#,
    source = json::stringify(ANDROID_CACHE_SOURCE),
    snapshot = json::stringify(ANDROID_GOLDEN_SNAPSHOT)
)
}

/// The AVD tuning module's text (`devices/android/avd-tuning.mjs`), embedded verbatim.
const AVD_TUNING_SOURCE: &str = include_str!("../../../../../assets/devices/android/avd-tuning.mjs");

/// One `make_profile` call: the profile's AVD as `avdmanager` and `create_avd` make it, and its config hash.
fn make_profile_call(profile: &DeviceProfile) -> String {
    let hardware = avd_hardware(profile);
    let args = [
        avd_name(&profile.id),
        profile.system_image.clone().unwrap_or_else(|| ANDROID_SYSTEM_IMAGE.to_owned()),
        hardware.device.clone(),
        hardware.width.to_string(),
        hardware.height.to_string(),
        hardware.density.to_string(),
        profile.id.clone(),
        profile_hash(profile),
    ];
    format!("make_profile {}", args.map(|arg| sq(&arg)).join(" "))
}

/// Create the cached profiles' AVDs and golden snapshots exactly as a Linux box host makes its own
/// (`hosts/box/android_host.rs` with `toolchain/android_sdk.rs` `create_avd` and `android/golden.rs` `create_golden_snapshot`), so a
/// host the cache restored runs the same tuned framebuffers: `avdmanager create avd` from the pinned cmdline-tools, the config
/// patch of `avd-tuning.mjs` (embedded verbatim), the box layout's environment, the golden boot's flags ([`emulator_args`]),
/// `sys.boot_completed`, the CPU settle, the guest settings, the dp display cutout (`adb root`, the overlays of `avd-tuning.mjs`
/// `cutoutOverlayPlan`, a SystemUI restart), agent-device's helper APKs, the system-dialog broadcast, a named save; GPU modes tried
/// in [`ANDROID_RENTED_GPU_MODES`] order. Each AVD gets the box host's markers (`orq-avd.json`, [`BOX_GOLDEN_MARKER`] with the GPU
/// mode that worked), with `source: "cache"`. Needs the device tools restored first (the helper APKs).
pub static ANDROID_AVD_STEP_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    // The box layout the Android tools run with (`android_host.rs` uses the same for a rented host).
    let layout = android_layout_at(BOX_DEVICES_DIR);
    format!(
r#"set -eu
SDK={BOX_ANDROID_SDK_DIR}
TOOLS={BOX_DEVICE_TOOLS_DIR}
export ANDROID_HOME="$SDK" ANDROID_SDK_ROOT="$SDK" ANDROID_AVD_HOME={avd}
export ANDROID_USER_HOME={android_user} ANDROID_EMULATOR_HOME={android_user}
export HOME={home} TMPDIR={tmp} ANDROID_TMP={tmp} XDG_RUNTIME_DIR={runtime}
export PATH="$SDK/platform-tools:$SDK/emulator:$SDK/cmdline-tools/latest/bin:$PATH"
mkdir -p "$ANDROID_AVD_HOME" "$ANDROID_USER_HOME" "$HOME" "$TMPDIR" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
TUNE="$RUNNER_TEMP/orq-avd-tune"
LOGS="$RUNNER_TEMP/orq-avd-logs"
mkdir -p "$TUNE" "$LOGS"
cat > "$TUNE/avd-tuning.mjs" << 'ORQ_AVD_TUNING'
{avd_tuning}
ORQ_AVD_TUNING
cat > "$TUNE/tune.mjs" << 'ORQ_AVD_TUNE'
{tune_driver}
ORQ_AVD_TUNE
CLK_TCK=$(getconf CLK_TCK)
CONSOLE_PORT={CONSOLE_PORT_MIN}
GRPC_PORT={grpc_port}
SERIAL="emulator-$CONSOLE_PORT"
QEMU=
LAUNCHER=

warn() {{ echo "::warning::$*"; }}
alive() {{ [ -n "$QEMU" ] && kill -0 "$QEMU" 2> /dev/null; }}
ticks() {{ awk '{{ sub(/^.*\) /, ""); print $12 + $13 }}' "/proc/$1/stat" 2> /dev/null; }}
sh_adb() {{ timeout "$1" adb -s "$SERIAL" shell "$2"; }}

# adb emu kill, then SIGTERM, then SIGKILL (emulator.ts stopEmulator); the launcher's group last.
stop_emulator() {{
  if alive; then
    timeout 10 adb -s "$SERIAL" emu kill > /dev/null 2>&1 || true
    end=$(($(date +%s) + $1))
    while alive && [ "$(date +%s)" -lt "$end" ]; do sleep 0.2; done
    if alive; then kill -TERM "$QEMU" 2> /dev/null || true; sleep 10; fi
    if alive; then kill -KILL "$QEMU" 2> /dev/null || true; sleep 1; fi
  fi
  if [ -n "$LAUNCHER" ]; then kill -TERM -- "-$LAUNCHER" 2> /dev/null || true; fi
  QEMU=
  LAUNCHER=
}}

# The dp display cutout (golden.ts fixDisplayCutout, the overlays from avd-tuning.mjs cutoutOverlayPlan): best effort, as on a box host.
fix_cutout() {{
  spec=$(sh_adb 30 'dumpsys display' | sed -n 's/.*cutoutSpec={{\([^}}]*\)}}.*/\1/p' | head -1)
  dp=$(node "$TUNE/tune.mjs" cutout "$spec" "$1")
  if [ -z "$dp" ]; then echo "display cutout kept"; return 0; fi
  case "$dp" in *"'"*) warn "unexpected cutout spec"; return 1 ;; esac
  list=$(sh_adb 30 'cmd overlay list') || true
  root=$(timeout 30 adb -s "$SERIAL" root 2>&1) || {{ warn "adb root failed: $root"; return 1; }}
  case "$root" in *"cannot run as root"*) warn "adb root failed: $root"; return 1 ;; esac
  sleep 1
  timeout 60 adb -s "$SERIAL" wait-for-device
  # What the emulation overlay also sets for the hole, read before it goes: its rect and its fill.
  rect=$(sh_adb 30 {rect_lookup}) || true
  fill=$(sh_adb 30 {fill_lookup}) || true
  failed=
  fabricate=$(node "$TUNE/tune.mjs" cutout-plan fabricate "$dp" "$rect" "$fill" "$1" "$list") || failed="unexpected cutout spec"
  disable=$(node "$TUNE/tune.mjs" cutout-plan disable "$dp" "$rect" "$fill" "$1" "$list") || failed="unexpected cutout spec"
  enable=$(node "$TUNE/tune.mjs" cutout-plan enable "$dp" "$rect" "$fill" "$1" "$list") || failed="unexpected cutout spec"
  if [ -z "$failed" ]; then
    while IFS= read -r command; do
      [ -n "$command" ] || continue
      out=$(sh_adb 30 "$command" 2>&1 < /dev/null) || failed=1
      if [ -n "$failed" ] || printf '%s' "$out" | grep -qiE 'error|exception'; then failed="fabricating the cutout overlay failed: $out"; break; fi
    done <<< "$fabricate"
  fi
  if [ -z "$failed" ]; then
    while IFS= read -r command; do
      [ -n "$command" ] || continue
      sh_adb 30 "$command" > /dev/null 2>&1 < /dev/null || true
    done <<< "$disable"
    while IFS= read -r command; do
      [ -n "$command" ] || continue
      out=$(sh_adb 30 "$command" 2>&1 < /dev/null) || failed=1
      if [ -n "$failed" ] || printf '%s' "$out" | grep -qi exception; then failed="enabling the cutout overlay failed: $out"; break; fi
    done <<< "$enable"
  fi
  if [ -z "$failed" ]; then
    # SystemUI keeps drawing the hole it drew at boot (the pixel one) until it starts again.
    before=$(sh_adb 30 {pidof} | tr -d '\r')
    if [ -n "$before" ]; then
      sh_adb 30 "kill ${{before%% *}}" > /dev/null 2>&1 || true
      for _ in $(seq {poll_tries}); do
        sleep {poll_s}
        now=$(sh_adb 30 {pidof} | tr -d '\r')
        if [ -n "$now" ] && [ "$now" != "$before" ]; then break; fi
      done
      sleep {ui_settle_s}
    fi
  fi
  timeout 30 adb -s "$SERIAL" unroot > /dev/null 2>&1 || true
  sleep 1
  timeout 60 adb -s "$SERIAL" wait-for-device || true
  if [ -n "$failed" ]; then warn "$failed"; return 1; fi
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if sh_adb 30 'dumpsys display' | grep -q 'cutoutSpec={{[^}}]*@dp'; then echo "display cutout fixed"; return 0; fi
    sleep 0.5
  done
  warn "the display did not take the dp cutout"
  return 1
}}

# One golden boot of AVD $1 with GPU mode $2 (golden.ts createGoldenSnapshot with a named snapshot).
golden() {{
  name=$1 gpu=$2 dir=$3 density=$4 device_density=$5
  log="$LOGS/golden-$name-$gpu.log"
  rm -rf "$dir/snapshots" "$dir/{BOX_GOLDEN_MARKER}"
  timeout 30 adb start-server > /dev/null 2>&1 || true
  setsid emulator {golden_args} > "$log" 2>&1 < /dev/null &
  LAUNCHER=$!
  for _ in $(seq 150); do
    QEMU=$(pgrep -g "$LAUNCHER" '^qemu-system' | head -1 || true)
    if [ -n "$QEMU" ] || ! kill -0 "$LAUNCHER" 2> /dev/null; then break; fi
    sleep 0.2
  done
  if [ -z "$QEMU" ]; then warn "$name: the emulator did not start"; tail -40 "$log"; stop_emulator 5; return 1; fi
  started=$(date +%s)
  end=$((started + {boot_timeout_s}))
  until [ "$(timeout 5 adb -s "$SERIAL" shell getprop sys.boot_completed 2> /dev/null | tr -d '\r')" = 1 ]; do
    if ! alive; then warn "$name: exited during boot"; tail -40 "$log"; stop_emulator 5; return 1; fi
    if [ "$(date +%s)" -ge "$end" ]; then warn "$name: did not finish booting"; tail -40 "$log"; stop_emulator 5; return 1; fi
    sleep 1
  done
  echo "$name: booted in $(($(date +%s) - started)) s"
  # Settle: emulator CPU under {SETTLE_CPU_PERCENT} % of a core for two {window_s} s windows in a row (≤ {settle_max_min} min).
  settle_end=$(($(date +%s) + {settle_max_s}))
  quiet=0
  while [ "$(date +%s)" -lt "$settle_end" ]; do
    before=$(ticks "$QEMU")
    sleep {window_s}
    after=$(ticks "$QEMU")
    if [ -z "$before" ] || [ -z "$after" ]; then warn "$name: exited while settling"; stop_emulator 5; return 1; fi
    percent=$(((after - before) * 100 / CLK_TCK / {window_s}))
    echo "$name: settling (emulator CPU $percent %)"
    if [ "$percent" -lt {SETTLE_CPU_PERCENT} ]; then quiet=$((quiet + 1)); else quiet=0; fi
    if [ "$quiet" -ge 2 ]; then break; fi
  done
  sh_adb 60 {guest_settings} || {{ warn "$name: applying guest settings failed"; stop_emulator 5; return 1; }}
  if [ -n "$device_density" ] && [ "$device_density" != "$density" ]; then fix_cutout "$device_density" || true; fi
  for apk in "$TOOLS"/node_modules/agent-device/android/snapshot-helper/dist/*.apk "$TOOLS"/node_modules/agent-device/android/ime-helper/dist/*.apk; do
    [ -f "$apk" ] || continue
    timeout 120 adb -s "$SERIAL" install -r -g "$apk" > /dev/null || warn "$name: pre-installing $apk failed"
  done
  sleep 3
  sh_adb 30 {close_dialogs} > /dev/null || warn "$name: closing system dialogs failed"
  sleep 1
  saved=$(timeout 180 adb -s "$SERIAL" emu avd snapshot save {ANDROID_GOLDEN_SNAPSHOT} 2>&1) || {{ warn "$name: saving the snapshot failed: $saved"; stop_emulator 5; return 1; }}
  case "$saved" in *KO*) warn "$name: saving the snapshot failed: $saved"; stop_emulator 5; return 1 ;; esac
  stop_emulator 180
  [ -f "$dir/snapshots/{ANDROID_GOLDEN_SNAPSHOT}/snapshot.pb" ] || {{ warn "$name: the snapshot was not saved"; tail -40 "$log"; return 1; }}
  echo "$name: saved after $(($(date +%s) - started)) s in total"
}}

# An AVD made as createAvd makes it, then its golden snapshot (GPU modes in order) and both markers.
make_profile() {{
  name=$1 image=$2 device=$3 width=$4 height=$5 density=$6 profile=$7 hash=$8
  echo "::group::$name ($device, ${{width}}x${{height}} @${{density}})"
  dir="$ANDROID_AVD_HOME/$name.avd"
  rm -rf "$dir" "$ANDROID_AVD_HOME/$name.ini"
  echo no | avdmanager create avd --force --name "$name" --package "$image" --device "$device" --path "$dir"
  # Older avdmanagers write the .ini under ~/.android/avd whatever ANDROID_AVD_HOME says.
  if [ ! -f "$ANDROID_AVD_HOME/$name.ini" ] && [ -f "$ANDROID_USER_HOME/avd/$name.ini" ]; then
    mv "$ANDROID_USER_HOME/avd/$name.ini" "$ANDROID_AVD_HOME/$name.ini"
  fi
  device_density=$(node "$TUNE/tune.mjs" patch "$dir/config.ini" "$name" "$width" "$height" "$density" {gpu_mode})
  node "$TUNE/tune.mjs" avd-marker "$dir/orq-avd.json" "$profile" "$hash" "$device_density"
  made=
  for gpu in {gpu_modes}; do
    if golden "$name" "$gpu" "$dir" "$density" "$device_density"; then made=$gpu; break; fi
    warn "$name: the golden snapshot with -gpu $gpu failed"
  done
  if [ -z "$made" ]; then echo "::error::$name: no GPU mode made a golden snapshot"; exit 1; fi
  node "$TUNE/tune.mjs" golden-marker "$dir/{BOX_GOLDEN_MARKER}" "$made" "$hash" "$SDK"
  du -sh "$dir"
  echo "::endgroup::"
}}

emulator -accel-check
{make_profiles}
timeout 30 adb kill-server || true
"#,
    avd = layout.avd,
    android_user = layout.android_user,
    home = layout.home,
    tmp = layout.tmp,
    runtime = layout.runtime,
    avd_tuning = str16::trim_end(AVD_TUNING_SOURCE),
    tune_driver = str16::trim_end(&avd_tune_driver()),
    grpc_port = grpc_port_for(CONSOLE_PORT_MIN),
    rect_lookup = sq(CUTOUT_RECT_LOOKUP),
    fill_lookup = sq(CUTOUT_FILL_LOOKUP),
    pidof = sq(SYSTEM_UI_PIDOF),
    poll_tries = SYSTEM_UI_POLL.tries,
    poll_s = SYSTEM_UI_POLL.interval_ms as f64 / 1000.0,
    ui_settle_s = SYSTEM_UI_SETTLE_MS as f64 / 1000.0,
    golden_args = golden_boot_args(),
    boot_timeout_s = GOLDEN_BOOT_TIMEOUT_MS / 1000,
    window_s = SETTLE_WINDOW_MS / 1000,
    settle_max_min = SETTLE_MAX_MS / 60_000,
    settle_max_s = SETTLE_MAX_MS / 1000,
    guest_settings = sq(GUEST_SETTINGS_SCRIPT),
    close_dialogs = sq(CLOSE_SYSTEM_DIALOGS_SCRIPT),
    gpu_mode = sq(EMULATOR_GPU_MODE),
    gpu_modes = ANDROID_RENTED_GPU_MODES.join(" "),
    make_profiles = android_cache_profiles().map(make_profile_call).collect::<Vec<_>>().join("\n")
)
});

fn short_hash(value: &Value) -> String {
    let mut digest = rt::crypto::sha256().update(json::stringify(value)).digest_hex();
    digest.truncate(16);
    digest
}

/// The Android cache's key: a hash of everything the cache holds (the pinned cmdline-tools, the packages, the script that makes the
/// AVDs), so a change to any of it is a new key.
pub static ANDROID_CACHE_KEY: LazyLock<String> = LazyLock::new(|| {
    let hash = short_hash(&json!({ "cmdlineTools": CMDLINE_TOOLS.download.sha256, "packages": ANDROID_SDK_PACKAGES, "avds": *ANDROID_AVD_STEP_SCRIPT }));
    format!("orq-devices-android-{hash}-{ANDROID_CACHE_VERSION}")
});
pub const ANDROID_CACHE_PATHS: &[&str] = &[BOX_ANDROID_SDK_DIR, BOX_ANDROID_AVD_DIR];

// Device tools (both) and the iOS runner (macOS boxes)

/// [`SIMSLIM_RELEASE`]'s type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimslimRelease {
    pub version: &'static str,
    pub tag: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

/// simslim (MIT, mobai-app/simslim): turns off a simulator's unneeded background daemons (~4x less memory). Pinned release binary
/// (ad-hoc signed, darwin arm64) with its SHA-256; installed into `<tools>/simslim/<tag>/simslim`, so the device-tools cache
/// carries it.
pub const SIMSLIM_RELEASE: SimslimRelease = SimslimRelease {
    version: "0.13.0",
    tag: "v0.13.0",
    url: "https://github.com/MobAI-App/simslim/releases/download/v0.13.0/simslim-v0.13.0-macos-arm64.tar.gz",
    sha256: "76807efb5beb57b73b40959eea04defe21fc18265811a495db1509b5e7be07c1",
};
/// simslim's binary under a tools dir (`simslim/<tag>/simslim`).
pub const SIMSLIM_TOOL_PATH: &str = "simslim/v0.13.0/simslim";

/// Install the pinned simslim into `$TOOLS` (POSIX sh; `$TOOLS` from the env, the rest constants). Prints `simslim <version>` when
/// it is there, or `simslim-unsupported <reason>` (exit 0) on a Mac it cannot run on; exits non-zero when the download or the
/// checksum fails.
pub static SIMSLIM_INSTALL_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    format!(
r#"set -eu
if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
  echo "simslim-unsupported $(uname -s) $(uname -m)"
  exit 0
fi
bin="$TOOLS/{SIMSLIM_TOOL_PATH}"
if [ -x "$bin" ] && [ "$("$bin" --version 2> /dev/null)" = {version} ]; then
  "$bin" --version
  exit 0
fi
tmp=$(mktemp -d "${{TMPDIR:-/tmp}}/orq-simslim.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 3 -o "$tmp/simslim.tar.gz" {url}
sum=$(shasum -a 256 "$tmp/simslim.tar.gz" | awk '{{ print $1 }}')
if [ "$sum" != {sha256} ]; then
  echo "simslim: checksum mismatch ($sum)" >&2
  exit 1
fi
tar -xzf "$tmp/simslim.tar.gz" -C "$tmp" simslim
mkdir -p "$(dirname "$bin")"
chmod 755 "$tmp/simslim"
mv "$tmp/simslim" "$bin"
"$bin" --version
"#,
    version = sq(&format!("simslim {}", SIMSLIM_RELEASE.version)),
    url = sq(SIMSLIM_RELEASE.url),
    sha256 = sq(SIMSLIM_RELEASE.sha256)
)
});

/// The shipped lockfile both tools install from (box installs and the cache alike): `npm_tools::BOX_TOOLS_LOCK`'s files, compiled
/// in, so that reading them cannot fail at run time.
const BOX_TOOLS_PACKAGE_JSON: &str = include_str!("../../../../../assets/devices/toolchain/locks/box-tools/package.json");
const BOX_TOOLS_PACKAGE_LOCK: &str = include_str!("../../../../../assets/devices/toolchain/locks/box-tools/package-lock.json");

/// The tools cache key for an OS (native modules differ per OS and Node major).
pub fn device_tools_cache_key(os: BlacksmithOs) -> String {
    let hash = short_hash(&json!({ "tools": *DEVICE_TOOL_VERSIONS, "lock": BOX_TOOLS_PACKAGE_LOCK, "simslim": SIMSLIM_RELEASE.sha256 }));
    format!("orq-devices-tools-{os}-node{DEVICE_NODE_VERSION}-{hash}-{DEVICE_CACHE_VERSION}")
}
pub const DEVICE_TOOLS_CACHE_PATHS: &[&str] = &[BOX_DEVICE_TOOLS_DIR];

/// The iOS runner cache key for an Xcode build (`xcodebuild -version`'s "Build version", e.g. `17E202`). The workflows pass
/// `${{ steps.xcode.outputs.build }}`.
pub fn apple_runner_cache_key(xcode_build: &str) -> String {
    let agent_device = &DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice];
    format!("orq-devices-apple-runner-{xcode_build}-agent-device-{agent_device}-{DEVICE_CACHE_VERSION}")
}
pub const APPLE_RUNNER_CACHE_PATHS: &[&str] = &[BOX_APPLE_RUNNER_DIR];

// Step scripts (bash; constants only: no workflow input reaches them)

/// Make /dev/kvm usable by the runner user (Linux; Blacksmith x64 runners have nested virtualization).
pub const KVM_STEP_SCRIPT: &str = r#"set -eu
echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' | sudo tee /etc/udev/rules.d/99-orq-kvm.rules > /dev/null
sudo udevadm control --reload-rules
if [ -e /dev/kvm ]; then
  sudo udevadm trigger --name-match=kvm
  ls -l /dev/kvm
else
  echo "::warning::this runner has no /dev/kvm"
fi
"#;

/// Read the Xcode build into the step output `build` (empty when unreadable: the runner cache is skipped).
pub const XCODE_BUILD_STEP_SCRIPT: &str = r#"set -eu
build=$(xcodebuild -version 2>/dev/null | awk '/^Build version/ { print $3 }') || build=
case "$build" in
  '' | *[!A-Za-z0-9]*) echo "::warning::could not read the Xcode build"; build= ;;
esac
echo "build=$build" >> "$GITHUB_OUTPUT"
"#;

/// Install the pinned device tools into [`BOX_DEVICE_TOOLS_DIR`] from the shipped lockfile (`npm ci --ignore-scripts`: every
/// dependency pinned with its integrity, no lifecycle script), and simslim on macOS.
pub static DEVICE_TOOLS_STEP_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    format!(
r#"set -eu
mkdir -p {BOX_DEVICE_TOOLS_DIR}
cd {BOX_DEVICE_TOOLS_DIR}
cat > package.json << 'ORQ_PACKAGE_JSON'
{package_json}
ORQ_PACKAGE_JSON
cat > package-lock.json << 'ORQ_PACKAGE_LOCK'
{package_lock}
ORQ_PACKAGE_LOCK
{npm_ci}./node_modules/.bin/agent-device --version
if [ "$(uname -s)" = Darwin ]; then
  TOOLS={BOX_DEVICE_TOOLS_DIR} sh -c {simslim_install}
fi
"#,
    package_json = str16::trim_end(BOX_TOOLS_PACKAGE_JSON),
    package_lock = str16::trim_end(BOX_TOOLS_PACKAGE_LOCK),
    npm_ci = *NPM_CI_SCRIPT,
    simslim_install = sq(&SIMSLIM_INSTALL_SCRIPT)
)
});

/// Build agent-device's iOS runner (macOS): boot a simulator of the newest iOS runtime, open Settings and take an interactive
/// snapshot (the first use builds the XCTest runner into [`BOX_APPLE_RUNNER_DIR`]), then delete the simulator.
pub static APPLE_RUNNER_STEP_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    format!(
r#"set -eu
AD={agent_device}
picked=$(xcrun simctl list -j runtimes | node -e '
const data = JSON.parse(require("fs").readFileSync(0, "utf8"));
const version = (r) => String(r.version || "0").split(".").map(Number);
const newer = (a, b) => {{ const x = version(a), y = version(b); for (let i = 0; i < Math.max(x.length, y.length); i++) {{ if ((x[i] || 0) !== (y[i] || 0)) return (x[i] || 0) - (y[i] || 0); }} return 0; }};
const runtimes = (data.runtimes || []).filter((r) => r.isAvailable && (r.platform === "iOS" || String(r.identifier).includes(".iOS-"))).sort(newer);
const runtime = runtimes[runtimes.length - 1];
const phones = runtime ? (runtime.supportedDeviceTypes || []).filter((t) => t.productFamily === "iPhone") : [];
if (!runtime || phones.length === 0) process.exit(1);
console.log(runtime.identifier + " " + phones[phones.length - 1].identifier);
') || {{ echo "::error::no iOS runtime with an iPhone device type"; exit 1; }}
runtime=${{picked%% *}}
type=${{picked#* }}
udid=$(xcrun simctl create orq-cache-warm "$type" "$runtime")
cleanup() {{
  "$AD" close > /dev/null 2>&1 || true
  xcrun simctl shutdown "$udid" > /dev/null 2>&1 || true
  xcrun simctl delete "$udid" > /dev/null 2>&1 || true
}}
trap cleanup EXIT
xcrun simctl boot "$udid"
xcrun simctl bootstatus "$udid" -b
"$AD" open com.apple.Preferences --platform ios --udid "$udid"
"$AD" snapshot -i
[ -d "$HOME/.agent-device/apple-runner" ] || {{ echo "::error::agent-device built no runner"; exit 1; }}
du -sh "$HOME/.agent-device/apple-runner"
"#,
    agent_device = box_device_tool_bin(DeviceToolName::AgentDevice)
)
});

#[cfg(test)]
#[path = "device_cache_test.rs"]
mod device_cache_test;
