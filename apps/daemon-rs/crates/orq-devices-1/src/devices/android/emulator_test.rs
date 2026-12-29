//! Port of apps/daemon/src/devices/android/emulator.test.ts.
use super::super::exec::{ExecResult, exec_file};
use super::super::executor::DetachedSpawn;
use super::super::procs::{ProcSource, TcpRow};
use super::*;
use crate::devices::toolchain::download::DownloadFn;
use async_trait::async_trait;
use rt::abort::AbortController;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

fn launch(console_port: i64, grpc_port: i64) -> EmulatorLaunch {
    EmulatorLaunch { avd: "orq-pixel-9".into(), console_port, grpc_port, ..Default::default() }
}
fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| arg == flag)
}
fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
    &args[args.iter().position(|arg| arg == flag).unwrap() + 1]
}

/// flags: a lease boots read-only from the snapshot without saving; a golden boot is cold and writable
#[test]
fn flags_of_a_lease_and_of_a_golden_boot() {
    let lease = emulator_args(&launch(5586, 8570));
    for flag in ["-read-only", "-no-window", "-no-audio", "-no-boot-anim", "-no-metrics", "-grpc-use-token", "-no-snapshot-save"] {
        assert!(has(&lease, flag), "{flag}");
    }
    for (flag, value) in [
        ("-avd", "orq-pixel-9"),
        ("-accel", "on"),
        ("-gpu", "swangle_indirect"),
        ("-port", "5586"),
        ("-grpc", "8570"),
        ("-camera-back", "none"),
        ("-camera-front", "none"),
    ] {
        assert_eq!(after(&lease, flag), value);
    }
    let golden = emulator_args(&EmulatorLaunch { golden: true, ..launch(5554, 8554) });
    assert!(!has(&golden, "-read-only"));
    assert!(!has(&golden, "-no-snapshot-save"));
    assert!(has(&golden, "-no-snapshot-load"));
}

/// ports: even console ports in 5554–5682, above adb's scan range first; gRPC per console port
#[test]
fn ports_order_and_serials() {
    let ports = console_port_candidates();
    assert_eq!(ports.len(), 65);
    assert_eq!(ports[0], 5586);
    assert!(ports.iter().all(|port| port % 2 == 0 && (5554..=5682).contains(port)));
    assert_eq!(ports.iter().collect::<IndexSet<_>>().len(), ports.len());
    assert_eq!(ports.last(), Some(&5584));
    assert_eq!(grpc_port_for(5554), 8554);
    assert_eq!(grpc_port_for(5682), 8618);
    assert_eq!(serial_of(5586), "emulator-5586");
}

/// ports: skips taken ports and ports busy on the machine (console, adb +1, gRPC)
#[rt::test]
async fn ports_skip_taken_and_busy_ones() {
    // 5586's adb port, 5590's gRPC port
    let free: IsPortFreeFn = Rc::new(|port| Box::pin(async move { Ok(![5587, 8572].contains(&port)) }));
    let got = allocate_emulator_ports(&IndexSet::from([5588]), Some(free)).await.unwrap();
    assert_eq!(got, Some(EmulatorPorts { console_port: 5592, grpc_port: 8573 }));
    let none: IsPortFreeFn = Rc::new(|_| Box::pin(async { Ok(false) }));
    assert_eq!(allocate_emulator_ports(&IndexSet::new(), Some(none)).await.unwrap(), None);
}

/// kvm: direct execution preserves argv; sg shell quoting does not expand text
#[rt::test]
async fn kvm_command_keeps_the_arguments_literal() {
    let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let direct = kvm_command(KvmMode::Direct, "/sdk/emulator/emulator", &args(&["-avd", "x"]));
    assert_eq!(direct, KvmCommand { command: "/sdk/emulator/emulator".into(), args: args(&["-avd", "x"]) });
    let echo = args(&["-e", "process.stdout.write(JSON.stringify(process.argv.slice(1)))", "it's", "$(printf injected)", "a b"]);
    let wrapped = kvm_command(KvmMode::Sg, &rt::process::node_path(), &echo);
    assert_eq!(wrapped.command, "sg");
    assert_eq!(wrapped.args[0], "kvm");
    let result = exec_file("/bin/sh", &["-c".into(), wrapped.args[2].clone()], ExecOptions::default()).await.unwrap();
    assert_eq!(result.exit_code, 0, "{}", result.stderr);
    assert_eq!(rt::json::parse(&result.stdout).unwrap(), serde_json::json!(["it's", "$(printf injected)", "a b"]));
}

/// flags: a box lease boots its named snapshot with the snapshot's GPU mode, or cold when that failed
#[test]
fn flags_of_a_named_snapshot() {
    let golden_name = || Some("orq-golden".to_owned());
    let named = emulator_args(&EmulatorLaunch { gpu: Some("swiftshader_indirect".into()), snapshot: golden_name(), ..launch(5586, 8570) });
    assert!(has(&named, "-read-only"));
    assert_eq!(after(&named, "-gpu"), "swiftshader_indirect");
    assert_eq!(after(&named, "-snapshot"), "orq-golden");
    assert!(has(&named, "-no-snapshot-save"));
    let cold = emulator_args(&EmulatorLaunch { snapshot: golden_name(), cold_boot: true, ..launch(5586, 8570) });
    assert!(has(&cold, "-no-snapshot-load") && has(&cold, "-no-snapshot-save"));
    assert!(!has(&cold, "-snapshot"));
    // A named golden is cold and writable, and saves nothing on exit (`adb emu avd snapshot save` does).
    let golden = emulator_args(&EmulatorLaunch { golden: true, snapshot: golden_name(), ..launch(5554, 8554) });
    assert!(!has(&golden, "-read-only"));
    assert!(has(&golden, "-no-snapshot-load") && has(&golden, "-no-snapshot-save"));
}

/// Emulator 37.3.10 `-gpu host -no-window` logs (paths shortened): without `DISPLAY` QEMU stays up and never boots; with it, it
/// renders on the GPU.
const NO_DISPLAY_LOG: &str = "INFO         | emuglConfig_init: vulkan_mode_selected:host gles_mode_selected:host
INFO         | SharedLibrary::open for [libX11-xcb]
GlxEnginegetDefaultDisplay: Failed to open display 0. DISPLAY: [(null)]
ERROR        | Failed to get EGL display.
ERROR        | Can't initialize RenderLib with parameters: width=720, height=1616 sRendererUsesSubWindow=1
ERROR        | Could not start renderer! (Error: -2)
ERROR        | Could not start renderer
";
const DISPLAY_LOG: &str = "INFO         | emuglConfig_init: vulkan_mode_selected:host gles_mode_selected:host
INFO         | Graphics Adapter Android Emulator OpenGL ES Translator (NVIDIA GeForce RTX 3080 Ti/PCIe/SSE2)
INFO         | Boot completed in 16012 ms
";

/// boot wait: a renderer that did not start fails the boot at once, though QEMU lives on
#[rt::test]
async fn boot_wait_fails_at_once_without_a_renderer() {
    let wait = |log: &'static str, booted: &'static str| {
        wait_for_boot_completed(BootWaitDeps {
            exec: Rc::new(move |_, _, _| Box::pin(async move { Ok(ExecResult { stdout: format!("{booted}\n"), ..Default::default() }) })),
            adb: "adb".into(),
            env: Env::new(),
            serial: "emulator-5554".into(),
            alive: Rc::new(|| Box::pin(async { Ok(true) })),
            failed: Some(Rc::new(move || Box::pin(async move { Ok(emulator_log_failure(log)) }))),
            signal: AbortController::new().signal(),
            timeout_ms: 0,
        })
    };
    let error = wait(NO_DISPLAY_LOG, "").await.unwrap_err();
    assert_eq!(error.message(), "the emulator could not start its renderer (GlxEnginegetDefaultDisplay: Failed to open display 0. DISPLAY: [(null)])");
    wait(DISPLAY_LOG, "1").await.unwrap();
}

/// A process of a [`Machine`].
#[derive(Clone)]
pub struct Proc {
    pub stat: ProcStat,
    pub env: Env,
}
pub fn proc_of(pid: i64, comm: &str, pgrp: i64, start_ticks: i64, env: &[(&str, &str)]) -> Proc {
    let stat = ProcStat { pid, comm: comm.into(), state: "S".into(), ppid: 1, pgrp, cpu_ticks: 0, start_ticks: Some(start_ticks) };
    Proc { stat, env: env.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect() }
}
/// A fake machine: process table, environments, text files, and every signal sent.
#[derive(Default)]
pub struct Machine {
    pub procs: RefCell<Vec<Proc>>,
    pub signals: RefCell<Vec<String>>,
    pub files: RefCell<HashMap<String, String>>,
    /// What `spawn_detached` does; its answer is the pid.
    pub on_spawn: Option<Box<dyn Fn(&Machine, DetachedSpawn) -> i64>>,
    /// Its processes cannot be read or signalled.
    pub unreachable: Cell<bool>,
    /// The answer of a `spawn_detached` that started its program got lost.
    pub spawn_unanswered: Cell<bool>,
    /// Its files cannot be read.
    pub files_unreadable: Cell<bool>,
}
impl Machine {
    fn reach(&self) -> rt::Result<()> {
        if self.unreachable.get() { Err(Error::new("reading the box failed: no answer")) } else { Ok(()) }
    }
}
#[async_trait(?Send)]
impl ProcSource for Machine {
    async fn proc_stat(&self, pid: i64) -> rt::Result<Option<ProcStat>> {
        self.reach()?;
        Ok(self.procs.borrow().iter().find(|proc| proc.stat.pid == pid).map(|proc| proc.stat.clone()))
    }
    async fn environ(&self, pid: i64) -> rt::Result<Option<Env>> {
        Ok(self.procs.borrow().iter().find(|proc| proc.stat.pid == pid).map(|proc| proc.env.clone()))
    }
    async fn cmdline(&self, _: i64) -> rt::Result<Vec<String>> {
        Ok(vec!["node".into(), crate::devices::android::hub::HUB_LAUNCHER.clone()])
    }
}
#[async_trait(?Send)]
impl DeviceExecutor for Machine {
    fn r#where(&self) -> &str {
        "box:minipc"
    }
    fn exec(&self) -> ExecFn {
        unreachable!()
    }
    async fn spawn_detached(&self, _: &str, _: &[String], options: DetachedSpawn) -> rt::Result<i64> {
        let pid = (self.on_spawn.as_ref().unwrap())(self, options);
        if self.spawn_unanswered.get() { Err(Error::new("node did not start in the box: no answer")) } else { Ok(pid) }
    }
    async fn read_text(&self, path: &str) -> rt::Result<Option<String>> {
        if self.files_unreadable.get() {
            return Err(Error::new("reading the box failed: no answer"));
        }
        Ok(self.files.borrow().get(path).cloned())
    }
    async fn write_text(&self, _: &str, _: &str, _: Option<u32>) -> rt::Result<()> {
        unreachable!()
    }
    async fn exists(&self, _: &str) -> rt::Result<bool> {
        Ok(false)
    }
    async fn mkdir(&self, _: &str, _: Option<u32>) -> rt::Result<()> {
        unreachable!()
    }
    async fn remove(&self, path: &str) -> rt::Result<()> {
        self.files.borrow_mut().remove(path);
        Ok(())
    }
    async fn rename(&self, _: &str, _: &str) -> rt::Result<()> {
        unreachable!()
    }
    async fn list(&self, path: &str) -> rt::Result<Vec<String>> {
        Ok(self.files.borrow().keys().filter_map(|file| file.strip_prefix(path)?.strip_prefix('/').map(String::from)).collect())
    }
    async fn proc_stats(&self) -> rt::Result<Vec<ProcStat>> {
        Ok(self.procs.borrow().iter().map(|proc| proc.stat.clone()).collect())
    }
    async fn signal(&self, pgid: Option<i64>, pid: i64, signal: Signal) -> rt::Result<bool> {
        self.reach()?;
        self.signals.borrow_mut().push(format!("{signal} {} {pid}", pgid.map_or("-".into(), |pgid| pgid.to_string())));
        // The emulator dies on any signal to it or its group.
        self.procs.borrow_mut().retain(|proc| proc.stat.pid != pid && Some(proc.stat.pgrp) != pgid);
        Ok(true)
    }
    async fn tcp_rows(&self) -> rt::Result<Vec<TcpRow>> {
        Ok(Vec::new())
    }
    async fn is_port_free(&self, _: i64) -> rt::Result<bool> {
        unreachable!()
    }
    async fn pick_free_port(&self) -> rt::Result<i64> {
        Ok(20_001)
    }
    async fn mem_available(&self) -> rt::Result<Option<i64>> {
        unreachable!()
    }
    fn download(&self) -> DownloadFn {
        unreachable!()
    }
}
fn machine(procs: Vec<Proc>) -> Rc<Machine> {
    Rc::new(Machine { procs: RefCell::new(procs), ..Default::default() })
}

fn marker() -> ProcessMarker {
    ProcessMarker { key: "ANDROID_AVD_HOME".into(), value: "/app/avd".into() }
}
fn stop_deps(exec: ExecFn, executor: Rc<Machine>) -> StopEmulatorDeps {
    StopEmulatorDeps {
        exec,
        adb: "adb".into(),
        env: Env::new(),
        serial: "emulator-5586".into(),
        pid: 4242,
        pgid: Some(4240),
        marker: marker(),
        start_ticks: Some(100),
        grace_ms: Some(50),
        executor: Some(executor),
    }
}

/// stop: a reused pid (another program, another appdir, or a later start) is never signalled
#[rt::test(paused)]
async fn stop_never_signals_a_reused_pid() {
    rt::time::mock_now(0);
    let execs = Rc::new(RefCell::new(Vec::<Vec<String>>::new()));
    let exec: ExecFn = Rc::new({
        let execs = execs.clone();
        move |_, args, _| {
            execs.borrow_mut().push(args);
            Box::pin(async { Ok(ExecResult::default()) })
        }
    });
    let ours = ("ANDROID_AVD_HOME", "/app/avd");
    for reused in [
        proc_of(4242, "bash", 4240, 100, &[ours]),
        proc_of(4242, "qemu-system-x86", 4240, 100, &[("ANDROID_AVD_HOME", "/other/avd")]),
        proc_of(4242, "qemu-system-x86", 4240, 999, &[ours]),
    ] {
        let machine = machine(vec![reused]);
        assert_eq!(stop_emulator(stop_deps(exec.clone(), machine.clone())).await.unwrap(), EmulatorStop::Gone);
        assert!(machine.signals.borrow().is_empty());
    }
    assert!(execs.borrow().is_empty(), "not even adb emu kill");
}

/// stop: our emulator gets emu kill, then SIGTERM to its group; the launcher's group only while it carries the marker
#[rt::test(paused)]
async fn stop_signals_our_emulators_group() {
    rt::time::mock_now(0);
    let ours = ("ANDROID_AVD_HOME", "/app/avd");
    let machine_ = machine(vec![proc_of(4242, "qemu-system-x86", 4240, 100, &[ours]), proc_of(4240, "sg", 4240, 90, &[ours])]);
    let exec: ExecFn = Rc::new(|_, _, _| Box::pin(async { Ok(ExecResult::default()) }));
    assert_eq!(stop_emulator(stop_deps(exec, machine_.clone())).await.unwrap(), EmulatorStop::Sigterm);
    assert_eq!(*machine_.signals.borrow(), ["SIGTERM 4240 4242"]);
    // A launcher group now held by a foreign process is left alone.
    let foreign = machine(vec![proc_of(4300, "vim", 4240, 5, &[])]);
    assert!(!signal_launcher(&*foreign, 4240, &marker(), SIGKILL).await.unwrap());
    assert!(foreign.signals.borrow().is_empty());
}
