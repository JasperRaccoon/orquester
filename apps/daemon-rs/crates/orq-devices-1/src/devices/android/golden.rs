//! Port of apps/daemon/src/devices/android/golden.ts: a profile's golden snapshot (spikes §2). One writable cold boot of its AVD,
//! wait for `sys.boot_completed`, wait for the first-boot work to settle (a fresh AVD burns 200–400 % CPU for ~3.5 min), apply the
//! guest settings every lease wants (animations off, screen never off, error dialogs hidden), pre-install agent-device's helper
//! APKs, then `adb emu kill`, which saves `default_boot`. Leases then boot read-only from it in seconds. Made lazily, the first
//! time a profile is opened (or on an explicit setup action).
use super::emulator::{EmulatorPorts, KvmMode, ProcessMarker};
use super::exec::ExecFn;
use super::executor::DeviceExecutor;
use crate::devices::host::ProgressFn;
use orq_api_5::api_pkg::DeviceProfile;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::{Env, LocalBoxFuture};
use std::future::Future;
use std::rc::Rc;

macro_rules! animations_off_script {
    () => {
        "settings put global window_animation_scale 0; settings put global transition_animation_scale 0; settings put global animator_duration_scale 0"
    };
}
macro_rules! close_system_dialogs_script {
    () => {
        "am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS"
    };
}

/// Guest settings baked into every golden snapshot (and re-applied after each lease boot).
pub const GUEST_SETTINGS_SCRIPT: &str = concat!(
    animations_off_script!(),
    "; settings put system screen_off_timeout 2147483647; settings put global hide_error_dialogs 1; svc power stayon true; input keyevent KEYCODE_WAKEUP"
);

/// Dismiss what a loaded first boot leaves on screen: `hide_error_dialogs` only stops NEW error dialogs, and a "System UI isn't
/// responding" dialog raised while the boot was still settling would otherwise be saved into the snapshot and greet every lease
/// (error dialogs close on this broadcast).
pub const CLOSE_SYSTEM_DIALOGS_SCRIPT: &str = close_system_dialogs_script!();

/// Run after each lease boot: the animations off again, and any dialog an older snapshot kept closed.
pub const LEASE_BOOT_SCRIPT: &str = concat!(animations_off_script!(), "; ", close_system_dialogs_script!());

/// Settle: CPU of the emulator (in % of one core) under this for two windows in a row.
pub const SETTLE_CPU_PERCENT: f64 = 60.0;
pub const SETTLE_WINDOW_MS: i64 = 10_000;
pub const SETTLE_MAX_MS: i64 = 5 * 60_000;
/// How long a golden cold boot may take to reach `sys.boot_completed` (absent `boot_timeout_ms`).
pub const GOLDEN_BOOT_TIMEOUT_MS: i64 = 10 * 60_000;
const CLOCK_TICKS: i64 = 100;

/// A console/gRPC port pair reserved for one boot.
#[derive(Clone)]
pub struct ReservedPorts {
    pub ports: EmulatorPorts,
    release: Rc<dyn Fn()>,
}
impl ReservedPorts {
    pub fn new(ports: EmulatorPorts, release: impl Fn() + 'static) -> Self {
        Self { ports, release: Rc::new(release) }
    }
    /// Frees the pair.
    pub fn release(&self) {
        (self.release)()
    }
}

/// What [`GoldenDeps::track`] records of a running golden boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoldenBootRecord {
    pub serial: String,
    pub pid: i64,
    pub pgid: i64,
    pub console_port: i64,
    pub grpc_port: i64,
    pub log_path: String,
    pub start_ticks: Option<i64>,
}

#[derive(Clone)]
pub struct GoldenDeps {
    pub exec: ExecFn,
    pub sdk: String,
    pub avd_home: String,
    pub logs: String,
    pub env: Env,
    pub kvm: KvmMode,
    /// A console/gRPC port pair reserved for this boot; its `release` frees it.
    pub reserve_ports: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<ReservedPorts>>>,
    /// Record the running golden boot (orphan reaping after a crash).
    pub track: Rc<dyn Fn(GoldenBootRecord) -> LocalBoxFuture<'static, rt::Result<()>>>,
    /// Forget it, by serial.
    pub untrack: Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<()>>>,
    /// agent-device's helper APKs to pre-install (best effort; paths where the emulator runs).
    pub helper_apks: Vec<String>,
    pub logger: Rc<dyn Logger>,
    /// This host's process marker: only processes carrying it are ever signalled.
    pub marker: ProcessMarker,
    /// Where it runs (absent: this machine).
    pub executor: Option<Rc<dyn DeviceExecutor>>,
    /// The GPU mode to boot and snapshot with (absent: the emulator module's default).
    pub gpu: Option<String>,
    /// Save a named snapshot (`adb emu avd snapshot save <name>`, box hosts' `orq-golden`, the device cache's layout) instead of
    /// `default_boot` on `emu kill`.
    pub snapshot_name: Option<String>,
    /// How long the cold boot may take (absent: 10 minutes).
    pub boot_timeout_ms: Option<i64>,
    /// The density of the device definition the AVD was made from (avdmanager's `hw.lcd.density`): the system image's cutout is in
    /// pixels of that panel. When the framebuffer's density differs, the snapshot gets the cutout in dp ([`fix_display_cutout`]).
    /// Absent: kept as it is.
    pub cutout_density: Option<f64>,
    /// The AVD's framebuffer density (`hw.lcd.density` after the patch).
    pub density: Option<f64>,
    /// Once booted and settled (the home screen drawn), before anything is changed, with the serial: reject when the boot does not
    /// render as it must (a `host` GPU boot that fell back to a software rasterizer or draws nothing); the attempt then fails and
    /// is cleaned up.
    pub check_render: Option<Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, rt::Result<()>>>>,
}

/// How long a restarted SystemUI gets to draw its status bar and cutout before going on.
pub const SYSTEM_UI_SETTLE_MS: i64 = 5_000;
/// The guest command that prints SystemUI's pid (its restart is a new pid).
pub const SYSTEM_UI_PIDOF: &str = "pidof com.android.systemui";

/// [`SYSTEM_UI_POLL`]'s type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemUiPoll {
    pub tries: i64,
    pub interval_ms: i64,
}
/// How often, and how many times, a killed SystemUI is looked for again.
pub const SYSTEM_UI_POLL: SystemUiPoll = SystemUiPoll { tries: 60, interval_ms: 500 };

/// The argument of [`fix_display_cutout`].
#[derive(Clone)]
pub struct FixDisplayCutoutInput {
    pub exec: ExecFn,
    pub adb: String,
    pub env: Env,
    pub serial: String,
    pub cutout_density: f64,
    pub signal: AbortSignal,
}

rt::string_enum! {
    /// What [`fix_display_cutout`] did.
    pub enum CutoutFix {
        Kept = "kept",
        Fixed = "fixed",
    }
}

/// Re-express the running device's display cutout in dp: the system image's device emulation overlay
/// (`com.android.internal.emulation.<device>`) defines it in pixels of the real panel, so on a scaled framebuffer the camera hole
/// lands off-centre. Reads `cutoutSpec` from `dumpsys display`, fabricates `config_mainBuiltInDisplayCutout` in dp, with the
/// overlay's rect approximation in dp and its fill, so the hole is drawn whole (needs `adb root`, Google APIs images allow it;
/// `adb unroot` after), disables the pixel one, and restarts SystemUI so it draws the new hole.
pub async fn fix_display_cutout(input: FixDisplayCutoutInput) -> rt::Result<CutoutFix> {
    todo!()
}

/// Where a golden snapshot lands (`snapshots/<name>/snapshot.pb`); `snapshot_name`: `default_boot` when `None`.
pub fn golden_snapshot_file(avd_home: &str, profile_id: &str, snapshot_name: Option<&str>) -> String {
    todo!()
}

/// CPU use of `pid` over `window_ms`, in % of one core; `None` when it exited. `executor`: this machine when `None`.
pub async fn sample_cpu_percent(pid: i64, window_ms: i64, signal: &AbortSignal, executor: Option<&dyn DeviceExecutor>) -> rt::Result<Option<f64>> {
    todo!()
}

/// The options of [`wait_for_settle`].
#[derive(Clone)]
pub struct SettleOptions {
    pub max_ms: i64,
    pub threshold: f64,
    pub on_sample: Option<Rc<dyn Fn(f64)>>,
}

/// Wait until two windows in a row are under the threshold, or `max_ms` passed. Resolves whether it settled; an error when a
/// sample is `None` (it exited).
pub async fn wait_for_settle<F, Fut>(sample: F, options: SettleOptions) -> rt::Result<bool>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = rt::Result<Option<f64>>>,
{
    todo!()
}

/// Make `profile`'s golden snapshot. The caller holds the profile's lock (no other instance of the AVD runs) and lets the future
/// run to its end: dropping it would leave the emulator running.
pub async fn create_golden_snapshot(profile: &DeviceProfile, deps: &GoldenDeps, signal: &AbortSignal, on_progress: ProgressFn) -> rt::Result<()> {
    todo!()
}
