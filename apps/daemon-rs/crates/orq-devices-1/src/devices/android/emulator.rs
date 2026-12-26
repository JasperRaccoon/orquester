//! Port of apps/daemon/src/devices/android/emulator.ts: launching, finding and stopping Android emulators (spikes §2). Orquester
//! launches every emulator itself (the hub only streams them by serial): read-only instances of a profile's AVD booted from its
//! golden snapshot, a console/adb port pair in 5554–5682, a gRPC port with a token, output to a per-device log file, detached in
//! its own process group so a daemon restart keeps it. Everything runs through a [`DeviceExecutor`]: this machine by default, or
//! a Linux box.
use super::exec::{ExecFn, ExecOptions};
use super::executor::{DetachedSpawn, DeviceExecutor, is_local_port_free, local_executor};
use super::procs::{ProcStat, delay, descendants_of};
use indexmap::IndexSet;
use rt::abort::AbortSignal;
use rt::process::{SIGKILL, SIGTERM, Signal};
use rt::time::now_ms;
use rt::{Env, Error, LocalBoxFuture, num, str16};
use std::rc::Rc;

/// The GPU mode every AVD is configured, snapshotted and booted with (spikes §2: fastest without a GPU).
pub const EMULATOR_GPU_MODE: &str = "swangle_indirect";

/// Console ports: even, 5554–5682 (adb uses the odd port above each).
pub const CONSOLE_PORT_MIN: i64 = 5554;
pub const CONSOLE_PORT_MAX: i64 = 5682;
/// adb servers scan 5555–5585 for emulators on start: other appdirs' adb servers would see ours there, so those go last.
const ADB_SCANNED_MAX: i64 = 5584;
/// gRPC ports: one per console port, from here.
pub const GRPC_PORT_BASE: i64 = 8554;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmulatorLaunch {
    pub avd: String,
    pub console_port: i64,
    pub grpc_port: i64,
    /// A golden-snapshot boot: writable, cold, and the snapshot is saved on `emu kill` (or, with `snapshot`, by name and never on
    /// exit).
    pub golden: bool,
    /// The GPU mode (a snapshot loads only with the mode it was saved with); absent: [`EMULATOR_GPU_MODE`].
    pub gpu: Option<String>,
    /// A named snapshot a lease boots from (`-snapshot <name>`; box hosts: `orq-golden`); absent: `default_boot`.
    pub snapshot: Option<String>,
    /// A lease booted cold (its snapshot would not load).
    pub cold_boot: bool,
}

/// The emulator's arguments (spikes §2 flags).
pub fn emulator_args(launch: &EmulatorLaunch) -> Vec<String> {
    let console_port = launch.console_port.to_string();
    let grpc_port = launch.grpc_port.to_string();
    let common = [
        "-avd",
        &launch.avd,
        "-no-window",
        "-no-audio",
        "-no-boot-anim",
        "-no-metrics",
        "-accel",
        "on",
        "-gpu",
        launch.gpu.as_deref().unwrap_or(EMULATOR_GPU_MODE),
        "-port",
        &console_port,
        "-grpc",
        &grpc_port,
        "-grpc-use-token",
        "-camera-back",
        "none",
        "-camera-front",
        "none",
    ];
    let snapshot = launch.snapshot.as_deref().filter(|name| !name.is_empty());
    let mut args: Vec<&str> = Vec::new();
    // Golden: cold boot, writable, saves `default_boot` on `emu kill` (a named golden is saved by `adb emu avd snapshot save`
    // instead, never on exit). Leases: read-only (many instances of one AVD at once), from that snapshot, never saving.
    if launch.golden {
        args.extend(common);
        args.push("-no-snapshot-load");
        if snapshot.is_some() {
            args.push("-no-snapshot-save");
        }
    } else {
        args.push("-read-only");
        args.extend(common);
        if launch.cold_boot {
            args.push("-no-snapshot-load");
        } else if let Some(name) = snapshot {
            args.extend(["-snapshot", name]);
        }
        args.push("-no-snapshot-save");
    }
    args.into_iter().map(String::from).collect()
}

/// `emulator-<consolePort>`.
pub fn serial_of(console_port: i64) -> String {
    format!("emulator-{console_port}")
}

/// The console port a serial names; `None` for a real device's serial.
pub fn console_port_of(serial: &str) -> Option<i64> {
    let found = rt::re!(r"^emulator-(\d+)$").exec(serial)?;
    Some(num::number(found.str(1)) as i64)
}

/// Console ports in the order they are tried: above adb's scan range first.
pub fn console_port_candidates() -> Vec<i64> {
    (ADB_SCANNED_MAX + 2..=CONSOLE_PORT_MAX).step_by(2).chain((CONSOLE_PORT_MIN..=ADB_SCANNED_MAX).step_by(2)).collect()
}

pub fn grpc_port_for(console_port: i64) -> i64 {
    GRPC_PORT_BASE + (console_port - CONSOLE_PORT_MIN) / 2
}

/// An emulator's console and gRPC ports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmulatorPorts {
    pub console_port: i64,
    pub grpc_port: i64,
}

/// Whether a port is free ([`allocate_emulator_ports`]).
pub type IsPortFreeFn = Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<bool>>>;

/// The first console port (and its gRPC port) not `taken` by this host and free on the machine: the console port, its adb port
/// (+1) and the gRPC port must all be unbound. `None` when none is. `is_free`: `is_local_port_free` when `None`.
pub async fn allocate_emulator_ports(taken: &IndexSet<i64>, is_free: Option<IsPortFreeFn>) -> rt::Result<Option<EmulatorPorts>> {
    let is_free = is_free.unwrap_or_else(|| Rc::new(|port| Box::pin(async move { Ok(is_local_port_free(port).await) })));
    for console_port in console_port_candidates() {
        if taken.contains(&console_port) {
            continue;
        }
        let grpc_port = grpc_port_for(console_port);
        if is_free(console_port).await? && is_free(console_port + 1).await? && is_free(grpc_port).await? {
            return Ok(Some(EmulatorPorts { console_port, grpc_port }));
        }
    }
    Ok(None)
}

rt::string_enum! {
    /// How the emulator reaches /dev/kvm: directly, or through `sg kvm` (the daemon lacks the group but /etc/group lists its user).
    pub enum KvmMode {
        Direct = "direct",
        Sg = "sg",
    }
}

/// POSIX shell quoting for `sg kvm -c` (its only form; the arguments carry no secrets).
pub fn shell_quote(args: &[impl AsRef<str>]) -> String {
    let quoted: Vec<String> = args
        .iter()
        .map(|arg| {
            let arg = arg.as_ref();
            if rt::re!(r"^[A-Za-z0-9_./:=@%+-]+$").test(arg) { arg.to_owned() } else { format!("'{}'", arg.replace('\'', r"'\''")) }
        })
        .collect();
    quoted.join(" ")
}

/// A program and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvmCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// The program and arguments that start `binary args…` with KVM access.
pub fn kvm_command(mode: KvmMode, binary: &str, args: &[String]) -> KvmCommand {
    match mode {
        KvmMode::Sg => {
            let words: Vec<&str> = std::iter::once(binary).chain(args.iter().map(String::as_str)).collect();
            KvmCommand { command: "sg".into(), args: vec!["kvm".into(), "-c".into(), format!("exec {}", shell_quote(&words))] }
        }
        KvmMode::Direct => KvmCommand { command: binary.to_owned(), args: args.to_vec() },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnedEmulator {
    /// The launcher's pid: the process group id of everything it started.
    pub pgid: i64,
}

/// The argument of [`spawn_emulator`].
#[derive(Clone)]
pub struct SpawnEmulatorOptions {
    pub sdk: String,
    pub env: Env,
    pub kvm: KvmMode,
    pub launch: EmulatorLaunch,
    pub log_path: String,
    /// This machine when `None`.
    pub executor: Option<Rc<dyn DeviceExecutor>>,
}

/// Start an emulator detached (own session), output appended to `log_path`.
pub async fn spawn_emulator(options: SpawnEmulatorOptions) -> rt::Result<SpawnedEmulator> {
    let binary = rt::path::join(&[&options.sdk, "emulator", "emulator"]);
    let KvmCommand { command, args } = kvm_command(options.kvm, &binary, &emulator_args(&options.launch));
    let executor = options.executor.unwrap_or_else(|| local_executor());
    let pgid = executor.spawn_detached(&command, &args, DetachedSpawn { env: options.env, cwd: None, log_path: options.log_path }).await?;
    Ok(SpawnedEmulator { pgid })
}

/// The emulator's QEMU process in a launcher's process group (the launcher, or `sg`, forks it). `executor`: this machine when
/// `None`.
pub async fn find_qemu_pid(pgid: i64, executor: Option<&dyn DeviceExecutor>) -> rt::Result<Option<i64>> {
    let stats = match executor {
        Some(executor) => executor.proc_stats().await?,
        None => local_executor().proc_stats().await?,
    };
    let is_qemu = |stat: &ProcStat| stat.comm.starts_with("qemu-system");
    if let Some(qemu) = stats.iter().find(|stat| stat.pgrp == pgid && is_qemu(stat)) {
        return Ok(Some(qemu.pid));
    }
    Ok(descendants_of(pgid, &stats).into_iter().find(|stat| is_qemu(stat)).map(|stat| stat.pid))
}

/// The argument of [`wait_for_boot_completed`].
#[derive(Clone)]
pub struct BootWaitDeps {
    pub exec: ExecFn,
    pub adb: String,
    pub env: Env,
    pub serial: String,
    /// The process to watch: a boot fails at once when it exits.
    pub alive: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<bool>>>,
    /// Why the boot cannot finish though the process lives on (its log's [`emulator_log_failure`]); `None` while it can.
    pub failed: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Option<String>>>>>,
    pub signal: AbortSignal,
    pub timeout_ms: i64,
    /// 1000 when `None`.
    pub poll_ms: Option<i64>,
}

/// Why an emulator whose QEMU keeps running will never boot, from its log; `None` when nothing says so. A renderer that does not
/// start (`-gpu host` without an X display it can open: "Failed to open display", "Could not start renderer") leaves QEMU idle
/// until the boot times out.
pub fn emulator_log_failure(log: &str) -> Option<String> {
    if !log.contains("Could not start renderer") {
        return None;
    }
    let cause = rt::re!(r"\r?\n").split(log).into_iter().find(|line| rt::re!(r"Failed to open display|Failed to get EGL display").test(line));
    let cause = cause.map(|line| format!(" ({})", str16::trim(&rt::re!(r"^\S+\s*\|\s*").replace(line, ""))));
    Some(format!("the emulator could not start its renderer{}", cause.unwrap_or_default()))
}

/// The emulator's log: `log_path`, and `<log_path>.err` beside it when there is one (a Windows box starts it with
/// `Start-Process`, which cannot send stdout and stderr to one file, and the renderer's errors go to stderr).
pub async fn read_emulator_log(executor: &dyn DeviceExecutor, log_path: &str) -> rt::Result<String> {
    let err_path = format!("{log_path}.err");
    let (out, err) = futures::future::try_join(executor.read_text(log_path), executor.read_text(&err_path)).await?;
    let texts: Vec<String> = [out, err].into_iter().flatten().filter(|text| !text.is_empty()).collect();
    Ok(texts.join("\n"))
}

/// Resolves once `sys.boot_completed` is 1; rejects when the emulator exits, the signal aborts or time runs out.
pub async fn wait_for_boot_completed(deps: BootWaitDeps) -> rt::Result<()> {
    let deadline = now_ms() + deps.timeout_ms;
    loop {
        deps.signal.throw_if_aborted()?;
        if !(deps.alive)().await? {
            return Err(Error::new("exited during boot"));
        }
        let failure = match &deps.failed {
            Some(failed) => failed().await?,
            None => None,
        };
        if let Some(failure) = failure.filter(|text| !text.is_empty()) {
            return Err(Error::new(failure));
        }
        let args = ["-s", &deps.serial, "shell", "getprop", "sys.boot_completed"].map(String::from).into();
        let options = ExecOptions { env: Some(deps.env.clone()), timeout_ms: Some(5_000), signal: Some(deps.signal.clone()), ..Default::default() };
        let result = (deps.exec)(deps.adb.clone(), args, options).await?;
        if result.exit_code == 0 && str16::trim(&result.stdout) == "1" {
            return Ok(());
        }
        if now_ms() > deadline {
            return Err(Error::new(format!("did not finish booting within {} s", num::round_i64(deps.timeout_ms as f64 / 1000.0))));
        }
        delay(deps.poll_ms.unwrap_or(1_000), Some(&deps.signal)).await?;
    }
}

/// What marks a process as one of this host's: `KEY=value` in its environment (`env.rs`'s `appdir_marker`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMarker {
    pub key: String,
    pub value: String,
}

/// The emulator's QEMU process `pid` as this host started it, or `None`: alive, `qemu-system*`, its environment carries `marker`,
/// and (when recorded) it started at `start_ticks`. A pid that fails any of these may have been reused by another process: it is
/// never signalled.
pub async fn verify_emulator(executor: &dyn DeviceExecutor, pid: i64, marker: &ProcessMarker, start_ticks: Option<i64>) -> rt::Result<Option<ProcStat>> {
    if pid <= 1 {
        return Ok(None);
    }
    let Some(stat) = executor.proc_stat(pid).await? else { return Ok(None) };
    if stat.state == "Z" || stat.state == "X" || !stat.comm.starts_with("qemu-system") {
        return Ok(None);
    }
    if start_ticks.is_some() && stat.start_ticks != start_ticks {
        return Ok(None);
    }
    let env = executor.environ(pid).await?;
    Ok(env.is_some_and(|env| env.get(&marker.key) == Some(&marker.value)).then_some(stat))
}

/// The argument of [`stop_emulator`].
#[derive(Clone)]
pub struct StopEmulatorDeps {
    pub exec: ExecFn,
    pub adb: String,
    pub env: Env,
    pub serial: String,
    pub pid: i64,
    pub pgid: Option<i64>,
    /// This host's marker: only a process carrying it is signalled.
    pub marker: ProcessMarker,
    /// The recorded start time of `pid` (absent: an older record, checked by marker and name only).
    pub start_ticks: Option<i64>,
    /// How long `emu kill` may take (a golden boot saves its snapshot then: seconds); 15 s when `None`.
    pub grace_ms: Option<i64>,
    /// Where it runs (absent: this machine).
    pub executor: Option<Rc<dyn DeviceExecutor>>,
}

rt::string_enum! {
    /// How [`stop_emulator`] ended it.
    pub enum EmulatorStop {
        Gone = "gone",
        EmuKill = "emu-kill",
        Sigterm = "sigterm",
        Sigkill = "sigkill",
    }
}

/// `adb emu kill` → SIGTERM → SIGKILL. Every signal goes only to the verified emulator ([`verify_emulator`], checked again before
/// each one): its process group while the emulator is still in it, else the pid alone; the launcher's group afterwards only while
/// a process of it still carries the marker. Resolves how it ended.
pub async fn stop_emulator(deps: StopEmulatorDeps) -> rt::Result<EmulatorStop> {
    let x = deps.executor.clone().unwrap_or_else(|| local_executor());
    let Some(first) = verify_emulator(&*x, deps.pid, &deps.marker, deps.start_ticks).await? else { return Ok(EmulatorStop::Gone) };
    // From here on the identity includes the start time (read now for an older record): a pid reused later never matches.
    let identity = deps.start_ticks.or(first.start_ticks);
    let ours = || verify_emulator(&*x, deps.pid, &deps.marker, identity);
    let gone = async |ms: i64| -> rt::Result<bool> {
        let deadline = now_ms() + ms;
        while now_ms() < deadline {
            if ours().await?.is_none() {
                return Ok(true);
            }
            delay(200, None).await?;
        }
        Ok(ours().await?.is_none())
    };
    let signal = async |name: Signal| -> rt::Result<()> {
        if let Some(stat) = ours().await? {
            x.signal(deps.pgid.filter(|pgid| stat.pgrp == *pgid), deps.pid, name).await?;
        }
        Ok(())
    };
    let finish = async |how: EmulatorStop| -> rt::Result<EmulatorStop> {
        // The launcher (or `sg`) and any helper left in the group follow the emulator.
        if let Some(pgid) = deps.pgid
            && pgid != deps.pid
        {
            let _ = signal_launcher(&*x, pgid, &deps.marker, SIGTERM).await;
        }
        Ok(how)
    };
    let options = ExecOptions { env: Some(deps.env.clone()), timeout_ms: Some(10_000), ..Default::default() };
    let _ = (deps.exec)(deps.adb.clone(), ["-s", &deps.serial, "emu", "kill"].map(String::from).into(), options).await;
    if gone(deps.grace_ms.unwrap_or(15_000)).await? {
        return finish(EmulatorStop::EmuKill).await;
    }
    signal(SIGTERM).await?;
    if gone(10_000).await? {
        return finish(EmulatorStop::Sigterm).await;
    }
    signal(SIGKILL).await?;
    gone(5_000).await?;
    finish(EmulatorStop::Sigkill).await
}

/// Signal a launcher's process group, only while a process of it still carries this host's marker (the group id may belong to
/// someone else by now). False when nothing was signalled.
pub async fn signal_launcher(executor: &dyn DeviceExecutor, pgid: i64, marker: &ProcessMarker, signal: Signal) -> rt::Result<bool> {
    if pgid <= 1 {
        return Ok(false);
    }
    for member in executor.proc_stats().await?.iter().filter(|stat| stat.pgrp == pgid) {
        let env = executor.environ(member.pid).await.ok().flatten();
        if env.is_some_and(|env| env.get(&marker.key) == Some(&marker.value)) {
            return executor.signal(Some(pgid), -1, signal).await;
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "emulator_test.rs"]
pub(super) mod emulator_test;
