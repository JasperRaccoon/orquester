//! Port of apps/daemon/src/devices/hosts/box/win32-executor.test.ts.
use super::super::win32_remote::WindowsGpuMode;
use super::*;
use orq_api_5::api_pkg::{BoxChannelSpec, BoxDetachedProcInfo, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxReadFileOptions, BoxReadTarOptions, BoxRequestOptions,
    BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_devices_1::devices::android::emulator::{EmulatorLaunch, emulator_args};
use rt::events::Subscription;
use rt::process::SIGTERM;
use rt::stream::{Duplex, PassThrough, Readable, Writable};
use std::cell::Cell;

const ROOT: &str = "C:/Users/user/.orquester/devices";

fn fixture(name: &str) -> String {
    rt::testing::fixture(&format!("devices/fixtures/win32/{name}"))
}

/// A box process that writes its output and exits 0, or whose open fails with a code.
struct ScriptedProcess {
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
impl BoxProcess for ScriptedProcess {
    fn stdin(&self) -> Writable {
        self.stdin.as_writable().clone()
    }
    fn stdout(&self) -> Readable {
        self.stdout.as_readable().clone()
    }
    fn stderr(&self) -> Readable {
        self.stderr.as_readable().clone()
    }
    fn pid(&self) -> Option<i64> {
        Some(1)
    }
    fn proc_id(&self) -> Option<&str> {
        None
    }
    fn exit_code(&self) -> Option<i64> {
        None
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _signal: Option<Signal>) -> bool {
        false
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// `Ok(stdout)`, or `Err(code)`: the box refuses the exec.
type Answer = Result<String, &'static str>;

/// A Windows box link answering each exec with `answer`; every exec is kept.
struct WindowsLink {
    connected: Cell<bool>,
    capabilities: Vec<BoxAgentCapability>,
    execs: RefCell<Vec<BoxExecOptions>>,
    answer: Box<dyn Fn(&BoxExecOptions) -> Answer>,
}
fn windows_link(answer: impl Fn(&BoxExecOptions) -> Answer + 'static, capabilities: &[BoxAgentCapability]) -> Rc<WindowsLink> {
    Rc::new(WindowsLink { connected: Cell::new(true), capabilities: capabilities.to_vec(), execs: RefCell::default(), answer: Box::new(answer) })
}
impl WindowsLink {
    fn executor(self: &Rc<Self>) -> Rc<dyn DeviceExecutor> {
        let link: Rc<dyn BoxConnection> = self.clone();
        windows_box_executor(Rc::new(move || Ok(link.clone())), WindowsExecutorOptions { root: Rc::new(|| Some(ROOT.to_owned())) })
    }
}
#[async_trait(?Send)]
impl BoxConnection for WindowsLink {
    fn box_id(&self) -> &str {
        "minipc"
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        unreachable!()
    }
    fn paths(&self) -> BoxPathMap {
        unreachable!()
    }
    fn connected(&self) -> bool {
        self.connected.get()
    }
    fn agent_version(&self) -> String {
        unreachable!()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.capabilities.clone()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        unreachable!()
    }
    async fn request_raw(&self, _: &str, _: Value, _: BoxRequestOptions) -> rt::Result<Value> {
        unreachable!()
    }
    fn exec(&self, options: BoxExecOptions) -> rt::Result<Rc<dyn BoxProcess>> {
        let answer = (self.answer)(&options);
        self.execs.borrow_mut().push(options);
        let (stdin, stdout, stderr) = (PassThrough::new(), PassThrough::new(), PassThrough::new());
        let proc = Rc::new(ScriptedProcess { stdin, stdout, stderr, events: BoxProcessEvents::default() });
        let ending = proc.clone();
        rt::spawn(async move {
            rt::promise::tick().await;
            match answer {
                Err(code) => ending.events.emit_error(&Error::new(format!("refused: {code}")).with_code(code)),
                Ok(stdout) => {
                    ending.stdout.end_with(stdout);
                    ending.stderr.end();
                    ending.events.emit_exit(Some(0), None);
                }
            }
        })
        .detach();
        Ok(proc)
    }
    fn attach(&self, _: &str, _: i64) -> rt::Result<Rc<dyn BoxProcess>> {
        unreachable!()
    }
    async fn open_tcp(&self, _: u16, _: Option<&str>) -> rt::Result<Duplex> {
        unreachable!()
    }
    async fn forward_to_host(&self, _: u16, _: BoxForwardToHostOptions) -> rt::Result<Rc<dyn BoxHostForward>> {
        unreachable!()
    }
    async fn open_channel(&self, _: BoxChannelSpec) -> rt::Result<Duplex> {
        unreachable!()
    }
    async fn read_file(&self, _: &str, _: BoxReadFileOptions) -> rt::Result<Readable> {
        unreachable!()
    }
    async fn write_file(&self, _: &str, _: BoxFileData, _: BoxWriteFileOptions) -> rt::Result<()> {
        unreachable!()
    }
    async fn read_tar(&self, _: &str, _: BoxReadTarOptions) -> rt::Result<Readable> {
        unreachable!()
    }
    async fn write_tar(&self, _: &str, _: Readable, _: BoxWriteTarOptions) -> rt::Result<()> {
        unreachable!()
    }
    fn on_event(&self, _: &str, _: Rc<dyn Fn(&Value)>) -> Subscription {
        unreachable!()
    }
    fn on_status(&self, _: Rc<dyn Fn(bool)>) -> Subscription {
        unreachable!()
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}
fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}
fn launch(gpu: WindowsGpuMode, snapshot: Option<&str>) -> Vec<String> {
    emulator_args(&EmulatorLaunch {
        avd: "orq-pixel-9".into(),
        console_port: 5586,
        grpc_port: 8570,
        gpu: Some(gpu.as_str().into()),
        snapshot: snapshot.map(str::to_owned),
        ..Default::default()
    })
}
fn emulator() -> String {
    format!("{ROOT}/android-sdk/emulator/emulator")
}
/// The PowerShell script an exec ran (`-EncodedCommand`).
fn script_of(options: &BoxExecOptions) -> String {
    rt::buffer::to_utf16le(&rt::base64::decode(options.args.last().unwrap()))
}

/// runs programs with Windows paths in the command, arguments, cwd and environment
#[rt::test]
async fn runs_programs_with_windows_paths() {
    let link = windows_link(|_| Ok("ok".into()), &[]);
    let x = link.executor();
    let args = strings(&["-s", "emulator-5586", "install", &format!("{ROOT}/uploads/a/app.apk")]);
    let options = ExecOptions { env: Some(env(&[("ANDROID_AVD_HOME", &format!("{ROOT}/avd")), ("NO_COLOR", "1")])), cwd: Some(ROOT.into()), ..Default::default() };
    let result = x.exec()(format!("{ROOT}/android-sdk/platform-tools/adb"), args, options).await.unwrap();
    assert_eq!(result.stdout, "ok");
    let execs = link.execs.borrow();
    let exec = &execs[0];
    assert_eq!(exec.command, r"C:\Users\user\.orquester\devices\android-sdk\platform-tools\adb");
    assert_eq!(exec.args, ["-s", "emulator-5586", "install", r"C:\Users\user\.orquester\devices\uploads\a\app.apk"]);
    assert_eq!(exec.env, Some(env(&[("ANDROID_AVD_HOME", r"C:\Users\user\.orquester\devices\avd"), ("NO_COLOR", "1")])));
    assert_eq!(exec.cwd.as_deref(), Some(r"C:\Users\user\.orquester\devices"));
    assert!(exec.session.is_none() && exec.detach.is_none() && exec.pty.is_none() && exec.shell.is_none() && exec.env_unset.is_none());
}

/// starts -gpu host emulators in the desktop session only while the box has the helper; the values travel in the environment
#[rt::test]
async fn starts_host_emulators_in_the_desktop_session() {
    let args = launch(WindowsGpuMode::Host, Some("orq-golden"));
    let options = DetachedSpawn { env: env(&[("ANDROID_AVD_HOME", &format!("{ROOT}/avd"))]), cwd: None, log_path: format!("{ROOT}/logs/emulator-5586.log") };

    let without = windows_link(|_| Ok(r#"{"pid":4242}"#.into()), &[]);
    let error = without.executor().spawn_detached(&emulator(), &args, options.clone()).await.unwrap_err();
    assert!(error.is::<NoDesktopSessionError>());
    assert!(without.execs.borrow().is_empty());

    let desktop = windows_link(|_| Ok("#< CLIXML\r\n{\"pid\":4242}\r\n".into()), &[BoxAgentCapability::DesktopSession]);
    let pid = desktop.executor().spawn_detached(&emulator(), &args, options.clone()).await.unwrap();
    assert_eq!(pid, 4242);
    let execs = desktop.execs.borrow();
    let exec = &execs[0];
    assert_eq!(exec.command, "powershell.exe");
    assert_eq!(exec.session, Some(BoxExecSession::Desktop));
    let sent = exec.env.as_ref().unwrap();
    assert_eq!(sent["ORQ_EXE"], r"C:\Users\user\.orquester\devices\android-sdk\emulator\emulator.exe");
    assert_eq!(sent["ORQ_LOG"], r"C:\Users\user\.orquester\devices\logs\emulator-5586.log");
    assert!(rt::re!(r"^-read-only -avd orq-pixel-9 .* -gpu host -port 5586 ").test(&sent["ORQ_ARGS"]), "{}", sent["ORQ_ARGS"]);
    // The script is constant text: no value is spliced into it.
    let script = script_of(exec);
    assert!(!script.contains("orq-pixel-9") && !script.contains("emulator-5586"));

    let service = windows_link(|_| Ok(r#"{"pid":77}"#.into()), &[]);
    service.executor().spawn_detached(&emulator(), &launch(WindowsGpuMode::AngleIndirect, None), options).await.unwrap();
    assert_eq!(service.execs.borrow()[0].session, None);
}

/// names the refusal when the box's helper went away between the check and the launch
#[rt::test]
async fn names_the_refusal_when_the_helper_went_away() {
    let link = windows_link(|_| Err("NO_DESKTOP_SESSION"), &[BoxAgentCapability::DesktopSession]);
    let options = DetachedSpawn { log_path: format!("{ROOT}/logs/x.log"), ..Default::default() };
    let error = link.executor().spawn_detached(&emulator(), &launch(WindowsGpuMode::Host, None), options).await.unwrap_err();
    assert!(error.is::<NoDesktopSessionError>());
}

/// reads processes from CIM rows: names without .exe, children by parent pid, this host's by their executable's place
#[rt::test]
async fn reads_processes_from_cim_rows() {
    let exe = r"C:\\Users\\user\\.orquester\\devices\\android-sdk\\emulator\\qemu\\windows-x86_64\\qemu-system-x86_64-headless.exe";
    let qemu = format!(r#"[[5001,5000,"qemu-system-x86_64-headless.exe",1795329177591,123400000,"{exe}","{exe} -avd orq-pixel-9"]]"#);
    let link = windows_link(
        move |options| {
            Ok(match options.env.as_ref().and_then(|env| env.get("ORQ_PID")).map(String::as_str) {
                Some("3788") => fixture("processes-one.txt"),
                Some("5001") => format!(r#"{{"processes":{qemu}}}"#),
                Some(_) => r#"{"processes":[]}"#.to_owned(),
                None => fixture("processes-all.txt"),
            })
        },
        &[],
    );
    let x = link.executor();
    let all = x.proc_stats().await.unwrap();
    let explorer = ProcStat { pid: 3788, comm: "explorer".into(), state: "R".into(), ppid: 5200, pgrp: 3788, cpu_ticks: 437, start_ticks: Some(179_532_377_422) };
    assert_eq!(all.iter().find(|stat| stat.pid == 3788), Some(&explorer));

    let stat = x.proc_stat(5001).await.unwrap().unwrap();
    assert_eq!(stat.comm, "qemu-system-x86_64-headless");
    assert_eq!(stat.cpu_ticks, 1234);
    assert_eq!(x.environ(5001).await.unwrap(), Some(env(&[("ANDROID_AVD_HOME", &format!("{ROOT}/avd"))])));
    let line = format!("{ROOT}/android-sdk/emulator/qemu/windows-x86_64/qemu-system-x86_64-headless.exe -avd orq-pixel-9");
    assert_eq!(x.cmdline(5001).await.unwrap(), [line]);
    // explorer.exe is not this host's: no marker; a gone pid reads as gone.
    assert_eq!(x.environ(3788).await.unwrap(), Some(Env::new()));
    assert_eq!(x.proc_stat(9999).await.unwrap(), None);
    assert_eq!(x.environ(9999).await.unwrap(), None);
}

/// reads listening sockets as /proc/net/tcp states
#[rt::test]
async fn reads_listening_sockets() {
    let link = windows_link(|_| Ok(fixture("tcp.txt")), &[]);
    let x = link.executor();
    let rows: Vec<String> = x.tcp_rows().await.unwrap().iter().map(|row| format!("{}:{}", row.local_port, row.state)).collect();
    assert_eq!(rows, ["49671:0A", "22:0A", "34597:0A", "49975:01"]);
    assert!(!x.is_port_free(22).await.unwrap());
    assert!(x.is_port_free(5586).await.unwrap());
}

/// stops a process tree with taskkill, and refuses reads while the box is unreachable
#[rt::test]
async fn stops_a_process_tree_with_taskkill() {
    let link = windows_link(|_| Ok(String::new()), &[]);
    let x = link.executor();
    assert!(x.signal(Some(5000), 5001, SIGTERM).await.unwrap());
    {
        let execs = link.execs.borrow();
        assert_eq!(execs[0].command, "taskkill.exe");
        assert_eq!(execs[0].args, ["/T", "/F", "/PID", "5000"]);
    }
    link.connected.set(false);
    assert!(x.proc_stat(5001).await.unwrap_err().message().contains("not connected"));
}
