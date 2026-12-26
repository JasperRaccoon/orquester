//! Port of apps/daemon/src/devices/android/emulator.ts: launching, finding and stopping Android emulators (spikes §2). Orquester
//! launches every emulator itself (the hub only streams them by serial): read-only instances of a profile's AVD booted from its
//! golden snapshot, a console/adb port pair in 5554–5682, a gRPC port with a token, output to a per-device log file, detached in
//! its own process group so a daemon restart keeps it. Everything runs through a [`DeviceExecutor`]: this machine by default, or
//! a Linux box.
use super::exec::ExecFn;
use super::executor::DeviceExecutor;
use super::procs::ProcStat;
use indexmap::IndexSet;
use rt::abort::AbortSignal;
use rt::process::Signal;
use rt::{Env, LocalBoxFuture};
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
    todo!()
}

/// `emulator-<consolePort>`.
pub fn serial_of(console_port: i64) -> String {
    format!("emulator-{console_port}")
}

/// The console port a serial names; `None` for a real device's serial.
pub fn console_port_of(serial: &str) -> Option<i64> {
    todo!()
}

/// Console ports in the order they are tried: above adb's scan range first.
pub fn console_port_candidates() -> Vec<i64> {
    todo!()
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
    todo!()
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
    todo!()
}

/// A program and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvmCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// The program and arguments that start `binary args…` with KVM access.
pub fn kvm_command(mode: KvmMode, binary: &str, args: &[String]) -> KvmCommand {
    todo!()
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
    todo!()
}

/// The emulator's QEMU process in a launcher's process group (the launcher, or `sg`, forks it). `executor`: this machine when
/// `None`.
pub async fn find_qemu_pid(pgid: i64, executor: Option<&dyn DeviceExecutor>) -> rt::Result<Option<i64>> {
    todo!()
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
    todo!()
}

/// The emulator's log: `log_path`, and `<log_path>.err` beside it when there is one (a Windows box starts it with
/// `Start-Process`, which cannot send stdout and stderr to one file, and the renderer's errors go to stderr).
pub async fn read_emulator_log(executor: &dyn DeviceExecutor, log_path: &str) -> rt::Result<String> {
    todo!()
}

/// Resolves once `sys.boot_completed` is 1; rejects when the emulator exits, the signal aborts or time runs out.
pub async fn wait_for_boot_completed(deps: BootWaitDeps) -> rt::Result<()> {
    todo!()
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
    todo!()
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
    todo!()
}

/// Signal a launcher's process group, only while a process of it still carries this host's marker (the group id may belong to
/// someone else by now). False when nothing was signalled.
pub async fn signal_launcher(executor: &dyn DeviceExecutor, pgid: i64, marker: &ProcessMarker, signal: Signal) -> rt::Result<bool> {
    todo!()
}
