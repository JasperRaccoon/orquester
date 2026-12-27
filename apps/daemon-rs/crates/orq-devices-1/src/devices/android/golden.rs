//! Port of apps/daemon/src/devices/android/golden.ts: a profile's golden snapshot (spikes §2). One writable cold boot of its AVD,
//! wait for `sys.boot_completed`, wait for the first-boot work to settle (a fresh AVD burns 200–400 % CPU for ~3.5 min), apply the
//! guest settings every lease wants (animations off, screen never off, error dialogs hidden), pre-install agent-device's helper
//! APKs, then `adb emu kill`, which saves `default_boot`. Leases then boot read-only from it in seconds. Made lazily, the first
//! time a profile is opened (or on an explicit setup action).
use super::avd_config::{CUTOUT_FILL_LOOKUP, CUTOUT_RECT_LOOKUP, CutoutOverlayInput, avd_name, cutout_overlay_plan, cutout_spec_in_dp};
use super::emulator::{
    BootWaitDeps, EmulatorLaunch, EmulatorPorts, EmulatorStop, KvmMode, ProcessMarker, SpawnEmulatorOptions, StopEmulatorDeps, emulator_log_failure, find_qemu_pid,
    read_emulator_log, serial_of, signal_launcher, spawn_emulator, stop_emulator, wait_for_boot_completed,
};
use super::exec::{ExecFn, ExecOptions, ExecResult, last_line};
use super::executor::{DeviceExecutor, local_executor};
use super::procs::{delay, is_process_alive};
use crate::devices::host::{DeviceHostProgress, DeviceHostProgressState, ProgressFn};
use orq_api_5::api_pkg::DeviceProfile;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::path::join;
use rt::process::SIGKILL;
use rt::time::now_ms;
use rt::{Env, Error, LocalBoxFuture, num, str16};
use std::cell::Cell;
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
    let FixDisplayCutoutInput { exec, adb, env, serial, cutout_density, signal } = input;
    let adb_run = async |args: &[&str], timeout_ms: i64| -> rt::Result<ExecResult> {
        let args = ["-s", &serial].iter().chain(args).map(|arg| (*arg).to_owned()).collect();
        exec(adb.clone(), args, ExecOptions { env: Some(env.clone()), signal: Some(signal.clone()), timeout_ms: Some(timeout_ms), ..Default::default() }).await
    };
    let shell = async |command: &str| adb_run(&["shell", command], 30_000).await;
    let output = |result: &ExecResult| format!("{}{}", result.stdout, result.stderr);
    let display = shell("dumpsys display").await?.stdout;
    let spec = rt::re!(r"cutoutSpec=\{([^}]*)\}").exec(&display).map_or("", |found| str16::trim(found.str(1)));
    let Some(dp) = cutout_spec_in_dp(spec, cutout_density) else { return Ok(CutoutFix::Kept) };
    if dp.contains('\'') {
        return Err(Error::new("unexpected cutout spec"));
    }
    let overlay_list = shell("cmd overlay list").await?.stdout;
    let root = adb_run(&["root"], 30_000).await?;
    if root.exit_code != 0 || rt::re!(r"cannot run as root", "i").test(&output(&root)) {
        return Err(Error::new(format!("adb root failed: {}", last_line(&root))));
    }
    delay(1_000, Some(&signal)).await?;
    adb_run(&["wait-for-device"], 60_000).await?;
    let changed = async {
        // What the emulation overlay also sets for the hole, read before it goes: the rect SystemUI sizes its cutout window by
        // (left out, the hole is drawn cut in half) and the fill (left out, no hole is drawn at all). The device-cache workflow
        // runs the same plan (`avd-tuning.mjs`).
        let rect = shell(CUTOUT_RECT_LOOKUP).await?.stdout;
        let fill = shell(CUTOUT_FILL_LOOKUP).await?.stdout;
        let plan = cutout_overlay_plan(CutoutOverlayInput { dp: &dp, rect: &rect, fill: &fill, density: cutout_density, overlay_list: &overlay_list })?;
        for command in &plan.fabricate {
            let made = shell(command).await?;
            if made.exit_code != 0 || rt::re!(r"error|exception", "i").test(&output(&made)) {
                return Err(Error::new(format!("fabricating the cutout overlay failed: {}", last_line(&made))));
            }
        }
        for command in &plan.disable {
            shell(command).await?;
        }
        for command in &plan.enable {
            let enabled = shell(command).await?;
            if enabled.exit_code != 0 || rt::re!(r"exception", "i").test(&output(&enabled)) {
                return Err(Error::new(format!("enabling the cutout overlay failed: {}", last_line(&enabled))));
            }
        }
        // SystemUI keeps drawing the hole it drew at boot (the pixel one) until it starts again.
        let system_ui = async || -> rt::Result<String> { Ok(str16::trim(&shell(SYSTEM_UI_PIDOF).await?.stdout).to_owned()) };
        let before = system_ui().await?;
        if !before.is_empty() {
            let pid = rt::re!(r"\s+").split(&before).first().copied().unwrap_or_default();
            shell(&format!("kill {pid}")).await?;
            for _ in 0..SYSTEM_UI_POLL.tries {
                delay(SYSTEM_UI_POLL.interval_ms, Some(&signal)).await?;
                let now = system_ui().await?;
                if !now.is_empty() && now != before {
                    break;
                }
            }
            delay(SYSTEM_UI_SETTLE_MS, Some(&signal)).await?;
        }
        Ok(())
    }
    .await;
    let _ = adb_run(&["unroot"], 30_000).await;
    delay(1_000, Some(&signal)).await?;
    let _ = adb_run(&["wait-for-device"], 60_000).await;
    changed?;
    // The display picks the new spec up at once.
    for _ in 0..10 {
        if rt::re!(r"cutoutSpec=\{[^}]*@dp").test(&shell("dumpsys display").await?.stdout) {
            return Ok(CutoutFix::Fixed);
        }
        delay(500, Some(&signal)).await?;
    }
    Err(Error::new("the display did not take the dp cutout"))
}

/// Where a golden snapshot lands (`snapshots/<name>/snapshot.pb`); `snapshot_name`: `default_boot` when `None`.
pub fn golden_snapshot_file(avd_home: &str, profile_id: &str, snapshot_name: Option<&str>) -> String {
    join(&[avd_home, &format!("{}.avd", avd_name(profile_id)), "snapshots", snapshot_name.unwrap_or("default_boot"), "snapshot.pb"])
}

/// CPU use of `pid` over `window_ms`, in % of one core; `None` when it exited. `executor`: this machine when `None`.
pub async fn sample_cpu_percent(pid: i64, window_ms: i64, signal: &AbortSignal, executor: Option<&dyn DeviceExecutor>) -> rt::Result<Option<f64>> {
    let local = local_executor();
    let executor = executor.unwrap_or(&*local);
    let before = executor.proc_stat(pid).await?;
    delay(window_ms, Some(signal)).await?;
    let after = executor.proc_stat(pid).await?;
    let (Some(before), Some(after)) = (before, after) else { return Ok(None) };
    Ok(Some((after.cpu_ticks - before.cpu_ticks) as f64 / CLOCK_TICKS as f64 / (window_ms as f64 / 1000.0) * 100.0))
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
    let mut sample = sample;
    let deadline = now_ms() + options.max_ms;
    let mut quiet = 0;
    while now_ms() < deadline {
        let Some(percent) = sample().await? else { return Err(Error::new("exited while settling")) };
        if let Some(on_sample) = &options.on_sample {
            on_sample(percent);
        }
        quiet = if percent < options.threshold { quiet + 1 } else { 0 };
        if quiet >= 2 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Make `profile`'s golden snapshot. The caller holds the profile's lock (no other instance of the AVD runs) and lets the future
/// run to its end: dropping it would leave the emulator running.
pub async fn create_golden_snapshot(profile: &DeviceProfile, deps: &GoldenDeps, signal: &AbortSignal, on_progress: ProgressFn) -> rt::Result<()> {
    let seconds_since = |start: i64| num::round_i64((now_ms() - start) as f64 / 1000.0);
    let id = &profile.id;
    let report: Rc<dyn Fn(String, f64)> = {
        let (step, label) = (format!("snapshot:{id}"), format!("Preparing {} for first use", profile.label));
        Rc::new(move |detail, percent| {
            on_progress(DeviceHostProgress { detail: Some(detail), percent: Some(percent), ..DeviceHostProgress::new(&step, &label, DeviceHostProgressState::Running) });
        })
    };
    let x = deps.executor.clone().unwrap_or_else(|| local_executor());
    let reserved = (deps.reserve_ports)().await?;
    let EmulatorPorts { console_port, grpc_port } = reserved.ports;
    let serial = serial_of(console_port);
    let log_path = join(&[&deps.logs, &format!("golden-{id}.log")]);
    let adb = join(&[&deps.sdk, "platform-tools", "adb"]);
    let snapshot_name = deps.snapshot_name.as_deref().filter(|name| !name.is_empty());
    let launch = EmulatorLaunch {
        avd: avd_name(id),
        console_port,
        grpc_port,
        golden: true,
        gpu: deps.gpu.clone().filter(|gpu| !gpu.is_empty()),
        snapshot: snapshot_name.map(String::from),
        cold_boot: false,
    };
    let run = async |args: &[&str], timeout_ms: i64, signal: Option<&AbortSignal>| -> rt::Result<ExecResult> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        (deps.exec)(adb.clone(), args, ExecOptions { env: Some(deps.env.clone()), signal: signal.cloned(), timeout_ms: Some(timeout_ms), ..Default::default() }).await
    };
    let launched: Cell<Option<i64>> = Cell::new(None); // the launcher's process group
    let booted: Cell<Option<i64>> = Cell::new(None); // QEMU
    let start_ticks: Cell<Option<i64>> = Cell::new(None);
    let stop = |pid: i64, grace_ms: i64| {
        stop_emulator(StopEmulatorDeps {
            exec: deps.exec.clone(),
            adb: adb.clone(),
            env: deps.env.clone(),
            serial: serial.clone(),
            pid,
            pgid: launched.get(),
            marker: deps.marker.clone(),
            start_ticks: start_ticks.get(),
            grace_ms: Some(grace_ms),
            executor: Some(x.clone()),
        })
    };
    let started = now_ms();
    let made = async {
        report("Cold-booting the emulator".into(), 5.0);
        run(&["start-server"], 30_000, None).await?;
        let spawned = spawn_emulator(SpawnEmulatorOptions {
            sdk: deps.sdk.clone(),
            env: deps.env.clone(),
            kvm: deps.kvm,
            launch,
            log_path: log_path.clone(),
            executor: Some(x.clone()),
        });
        let pgid = spawned.await?.pgid;
        launched.set(Some(pgid));
        for _ in 0..150 {
            booted.set(find_qemu_pid(pgid, Some(&*x)).await?);
            if booted.get().is_some() || !is_process_alive(pgid, Some(&*x)).await? {
                break;
            }
            delay(200, Some(signal)).await?;
        }
        let Some(qemu) = booted.get() else { return Err(Error::new(format!("the emulator did not start (see {log_path})"))) };
        start_ticks.set(x.proc_stat(qemu).await?.and_then(|stat| stat.start_ticks));
        (deps.track)(GoldenBootRecord { serial: serial.clone(), pid: qemu, pgid, console_port, grpc_port, log_path: log_path.clone(), start_ticks: start_ticks.get() }).await?;
        wait_for_boot_completed(BootWaitDeps {
            exec: deps.exec.clone(),
            adb: adb.clone(),
            env: deps.env.clone(),
            serial: serial.clone(),
            alive: Rc::new({
                let x = x.clone();
                move || {
                    let x = x.clone();
                    Box::pin(async move { is_process_alive(qemu, Some(&*x)).await })
                }
            }),
            failed: Some(Rc::new({
                let (x, log_path) = (x.clone(), log_path.clone());
                move || {
                    let (x, log_path) = (x.clone(), log_path.clone());
                    Box::pin(async move { Ok(emulator_log_failure(&read_emulator_log(&*x, &log_path).await?)) })
                }
            })),
            signal: signal.clone(),
            timeout_ms: deps.boot_timeout_ms.unwrap_or(GOLDEN_BOOT_TIMEOUT_MS),
            poll_ms: None,
        })
        .await?;
        deps.logger.info(&format!("[devices] golden {id}: booted in {} s", seconds_since(started)));
        report("Waiting for first-boot work to settle".into(), 25.0);
        let settle_start = now_ms();
        let on_sample = {
            let report = report.clone();
            move |percent: f64| {
                let elapsed = (now_ms() - settle_start) as f64;
                let share = num::round(elapsed / SETTLE_MAX_MS as f64 * 55.0);
                report(format!("Settling (emulator CPU {} %)", num::to_string(num::round(percent))), 25.0 + num::min(55.0, share));
            }
        };
        let options = SettleOptions { max_ms: SETTLE_MAX_MS, threshold: SETTLE_CPU_PERCENT, on_sample: Some(Rc::new(on_sample)) };
        let settled = wait_for_settle(|| sample_cpu_percent(qemu, SETTLE_WINDOW_MS, signal, Some(&*x)), options).await?;
        deps.logger.info(&format!("[devices] golden {id}: {} after {} s", if settled { "settled" } else { "did not settle" }, seconds_since(settle_start)));
        if let Some(check_render) = &deps.check_render {
            check_render(serial.clone(), signal.clone()).await?;
        }
        report("Applying settings".into(), 82.0);
        let settings = run(&["-s", &serial, "shell", GUEST_SETTINGS_SCRIPT], 60_000, Some(signal)).await?;
        if settings.exit_code != 0 {
            return Err(Error::new(format!("applying guest settings failed: {}", last_line(&settings))));
        }
        if let (Some(cutout_density), Some(density)) = (deps.cutout_density, deps.density)
            && cutout_density != density
        {
            // Best effort: a cutout left in pixels only misplaces the camera hole.
            let input = FixDisplayCutoutInput { exec: deps.exec.clone(), adb: adb.clone(), env: deps.env.clone(), serial: serial.clone(), cutout_density, signal: signal.clone() };
            let how = match fix_display_cutout(input).await {
                Ok(how) => how.as_str(),
                Err(error) => {
                    deps.logger.warn(&format!("[devices] golden {id}: the display cutout stays in pixels: {}", error.message()));
                    "failed"
                }
            };
            deps.logger.info(&format!("[devices] golden {id}: display cutout {how}"));
        }
        for apk in &deps.helper_apks {
            if !x.exists(apk).await? {
                continue;
            }
            let installed = run(&["-s", &serial, "install", "-r", "-g", apk], 120_000, Some(signal)).await?;
            if installed.exit_code != 0 {
                deps.logger.warn(&format!("[devices] golden {id}: pre-installing {apk} failed: {}", last_line(&installed)));
            }
        }
        delay(3_000, Some(signal)).await?;
        let closed = run(&["-s", &serial, "shell", CLOSE_SYSTEM_DIALOGS_SCRIPT], 30_000, Some(signal)).await?;
        if closed.exit_code != 0 {
            deps.logger.warn(&format!("[devices] golden {id}: closing system dialogs failed: {}", last_line(&closed)));
        }
        delay(1_000, Some(signal)).await?;
        report("Saving the snapshot".into(), 90.0);
        if let Some(name) = snapshot_name {
            let save = run(&["-s", &serial, "emu", "avd", "snapshot", "save", name], 180_000, Some(signal)).await?;
            if save.exit_code != 0 || save.stdout.contains("KO") {
                let why = Some(last_line(&save)).filter(|line| !line.is_empty()).unwrap_or_else(|| format!("exit {}", save.exit_code));
                return Err(Error::new(format!("saving the {name} snapshot failed: {why}")));
            }
        }
        let how = stop(qemu, 180_000).await?;
        // A named snapshot is already saved: how the emulator stopped does not matter.
        if (snapshot_name.is_none() && how != EmulatorStop::EmuKill) || !x.exists(&golden_snapshot_file(&deps.avd_home, id, deps.snapshot_name.as_deref())).await? {
            return Err(Error::new(format!("the snapshot was not saved (the emulator stopped by {how}; see {log_path})")));
        }
        deps.logger.info(&format!("[devices] golden {id}: saved after {} s in total", seconds_since(started)));
        Ok(())
    }
    .await;
    if made.is_err() {
        if let Some(pid) = booted.get() {
            let _ = stop(pid, 5_000).await;
        } else if let Some(pgid) = launched.get() {
            let _ = signal_launcher(&*x, pgid, &deps.marker, SIGKILL).await;
        }
    }
    let _ = (deps.untrack)(serial.clone()).await;
    reserved.release();
    made
}

#[cfg(test)]
#[path = "golden_test.rs"]
mod golden_test;
