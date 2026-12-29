//! Port of apps/daemon/src/devices/hosts/box/testing.ts: a scripted Mac box for box-host tests. A `BoxConnection` whose exec, files,
//! detached processes and forwards act like a Blacksmith Mac running `xcrun simctl`, expo-device-hub and agent-device, and a `fetch` that
//! answers for the forwarded hub and agent-device ports. Every command and hub call is logged in order. For tests only.
//!
//! TS's plain fields are `RefCell`/`Cell`s: a test reads and sets them between awaits.
use super::simctl::FRAME_SIZE_SCRIPT;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxArch, BoxChannelSpec, BoxDetachedProcInfo, BoxOs, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxProcessExt, BoxReadFileOptions,
    BoxReadTarOptions, BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use orq_boxes_github_1::boxes::github::device_cache::{DEVICE_TOOL_VERSIONS, SIMSLIM_INSTALL_SCRIPT, SIMSLIM_RELEASE};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{AGENT_DEVICE_START_SCRIPT, HUB_PROC_ID, INSTALL_TOOLS_SCRIPT, PROBE_SCRIPT};
use rt::events::{Emitter, Subscription};
use rt::fetch::{FetchFn, Headers, RequestInit, Response};
use rt::json::{self, Map, Value};
use rt::process::{SIGTERM, Signal};
use rt::stream::{Bytes, Duplex, PassThrough, Readable, Writable, WritableOptions};
use rt::url::Url;
use rt::{Deferred, Error, Promise, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// What `simctl list -j devicetypes runtimes` answers on the fake Mac (Xcode 26.6 on Blacksmith).
pub static FAKE_SIM_CATALOG: LazyLock<Value> = LazyLock::new(|| {
    let iphone_pro = json!({ "name": "iPhone 17 Pro", "identifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro", "productFamily": "iPhone" });
    let iphone_pro_max = json!({ "name": "iPhone 17 Pro Max", "identifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max", "productFamily": "iPhone" });
    let ipad = json!({ "name": "iPad Pro 13-inch (M4)", "identifier": "com.apple.CoreSimulator.SimDeviceType.iPad-Pro-13-inch-M4-8GB", "productFamily": "iPad" });
    json!({
        "devicetypes": [iphone_pro, iphone_pro_max, ipad],
        "runtimes": [
            {
                "identifier": "com.apple.CoreSimulator.SimRuntime.iOS-26-2",
                "name": "iOS 26.2",
                "version": "26.2",
                "platform": "iOS",
                "isAvailable": true,
                "supportedDeviceTypes": [iphone_pro, ipad]
            },
            {
                "identifier": "com.apple.CoreSimulator.SimRuntime.iOS-27-0",
                "name": "iOS 27.0",
                "version": "27.0",
                "platform": "iOS",
                "isAvailable": true,
                "supportedDeviceTypes": [iphone_pro, iphone_pro_max, ipad]
            }
        ]
    })
});

rt::string_enum! {
    /// [`FakeSim::state`].
    pub enum FakeSimState { Shutdown = "Shutdown", Booted = "Booted" }
}

/// One simulator of the fake Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeSim {
    pub udid: String,
    pub name: String,
    pub state: FakeSimState,
    pub runtime_id: String,
    /// simslim's overrides applied.
    pub slim: bool,
}

/// The fake Mac's RAM (a Blacksmith 6 vCPU M4: 24 GB).
pub const FAKE_MAC_MEM_BYTES: i64 = 24 * 1024 * 1024 * 1024;
/// What `simslim top` measures for a booted simulator.
pub const FAKE_SLIM_SIM_BYTES: f64 = 0.9 * 1024.0 * 1024.0 * 1024.0;
pub const FAKE_STOCK_SIM_BYTES: f64 = 3.8 * 1024.0 * 1024.0 * 1024.0;

/// Rounds of the event loop after which what was ready has run (`setImmediate`).
const TURN: usize = 20;

/// A process of the fake Mac: it ends when the script says ([`Self::finish`]) or when it is killed.
pub struct FakeProcess {
    pid: i64,
    /// The link reported the pid.
    opened: Cell<bool>,
    proc_id: Option<String>,
    on_kill: Option<Box<dyn Fn()>>,
    stdin: Writable,
    stdout: PassThrough,
    stderr: PassThrough,
    exit_code: Cell<Option<i64>>,
    signal_code: RefCell<Option<String>>,
    killed: Cell<bool>,
    events: BoxProcessEvents,
}
impl FakeProcess {
    /// A running process.
    pub fn new(pid: i64, proc_id: Option<String>, on_kill: Option<Box<dyn Fn()>>) -> Rc<Self> {
        let stdin = Writable::new(WritableOptions::new().write(|_, _, done| done.ok()));
        Rc::new(Self {
            pid,
            opened: Cell::new(true),
            proc_id,
            on_kill,
            stdin,
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            exit_code: Cell::new(None),
            signal_code: RefCell::default(),
            killed: Cell::new(false),
            events: BoxProcessEvents::new(),
        })
    }

    /// Its pid is unknown until the event loop turned, as on a real link.
    fn report_pid_later(self: &Rc<Self>) {
        self.opened.set(false);
        let this = self.clone();
        rt::spawn(async move {
            rt::promise::after_microtasks(TURN).await;
            this.opened.set(true);
        })
        .detach();
    }

    /// Ends it with this output, once the event loop turned.
    pub fn finish(self: &Rc<Self>, code: i64, stdout: impl Into<String>, stderr: impl Into<String>) {
        let (this, stdout, stderr) = (self.clone(), stdout.into(), stderr.into());
        rt::spawn(async move {
            rt::promise::after_microtasks(TURN).await;
            this.stdout.end_with(stdout);
            this.stderr.end_with(stderr);
            this.exit_code.set(Some(code));
            this.events.emit_exit(Some(code), None);
        })
        .detach();
    }
}
impl BoxProcess for FakeProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        self.opened.get().then_some(self.pid)
    }
    fn proc_id(&self) -> Option<&str> {
        self.proc_id.as_deref()
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    fn signal_code(&self) -> Option<String> {
        self.signal_code.borrow().clone()
    }
    fn killed(&self) -> bool {
        self.killed.get()
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        if self.exit_code.get().is_some() || self.signal_code.borrow().is_some() {
            return false;
        }
        self.killed.set(true);
        if let Some(on_kill) = &self.on_kill {
            on_kill();
        }
        let signal = signal.unwrap_or(SIGTERM).name();
        *self.signal_code.borrow_mut() = Some(signal.to_owned());
        self.stdout.end();
        self.stderr.end();
        self.events.emit_exit(None, Some(signal));
        true
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeMacBoxOptions {
    /// Tools already restored from the cache.
    pub tools_installed: bool,
    /// Absent: true.
    pub vm: Option<bool>,
    /// Absent: `v22.11.0`; `Some(None)`: no Node.
    pub node_version: Option<Option<String>>,
    /// simslim installs and runs (default: the Mac is "unsupported", simulators boot stock).
    pub simslim: bool,
}

/// The fake Mac's hub process.
#[derive(Clone)]
pub struct FakeHub {
    pub proc: Rc<FakeProcess>,
    pub pid: i64,
    pub running: bool,
}

/// What `bsdtar -tf` / `-tvf` list for an uploaded archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeArchiveListing {
    pub names: String,
    pub verbose: String,
}
impl Default for FakeArchiveListing {
    fn default() -> Self {
        Self {
            names: "Payload/\nPayload/Demo.app/\nPayload/Demo.app/Info.plist\n".to_owned(),
            verbose: "drwxr-xr-x  0 runner staff       0 Oct 27 07:32 Payload/\ndrwxr-xr-x  0 runner staff       0 Oct 27 07:32 Payload/Demo.app/\n-rw-r--r--  0 runner staff       3 Oct 27 07:32 Payload/Demo.app/Info.plist\n".to_owned(),
        }
    }
}

/// The scripted Mac.
pub struct FakeMacBox {
    this: Weak<Self>,
    options: FakeMacBoxOptions,
    /// Every command and hub call, in order.
    pub log: RefCell<Vec<String>>,
    pub files: RefCell<IndexMap<String, String>>,
    pub sims: RefCell<IndexMap<String, FakeSim>>,
    /// Directories that exist (`fs.stat`), e.g. a restored runner cache.
    pub dirs: RefCell<IndexSet<String>>,
    pub hub_token: &'static str,
    pub agent_token: &'static str,
    pub hub_port: u16,
    pub agent_port: u16,
    pub sys: Rc<BoxSysInfo>,
    /// Every exec's options, for checks that no secret reaches argv or env.
    pub execs: RefCell<Vec<BoxExecOptions>>,
    pub hub: RefCell<Option<FakeHub>>,
    pub agent_running: Cell<bool>,
    /// Hold publication of the external hub state file for startup-wait scenarios.
    pub hub_state_ready: RefCell<Option<Promise<()>>>,
    pub connected: Cell<bool>,
    /// Successive screenshot sizes (bytes) `simctl io screenshot` answers; the last repeats.
    pub frames: RefCell<Vec<i64>>,
    pub vm: Cell<bool>,
    pub node_version: RefCell<Option<String>>,
    /// Make the next `simctl <verb>` (or `simslim <verb>`) fail.
    pub fail_next: RefCell<Option<String>>,
    pub archive_listing: RefCell<FakeArchiveListing>,
    /// Hold every `simslim on` until released (tests of preemption); `None`: answer at once.
    pub hold_slim: RefCell<Option<Promise<()>>>,
    /// Hold every `simctl bootstatus` until released; `None`: answer at once.
    pub hold_boot_status: RefCell<Option<Promise<()>>>,
    /// Hold every signal to the hub process until released; `None`: it goes at once.
    pub hold_hub_signal: RefCell<Option<Promise<()>>>,
    /// Finite commands that have not exited, by pid.
    pending_commands: RefCell<IndexMap<i64, Promise<()>>>,
    /// The connection's `on_status`.
    status: Emitter<bool>,
    next_pid: Cell<i64>,
    next_udid: Cell<i64>,
    open_forwards: RefCell<IndexSet<u16>>,
}
impl FakeMacBox {
    pub fn new(options: FakeMacBoxOptions) -> Rc<Self> {
        let sys = local_sys_info(BoxSysInfoOverrides {
            os: Some(BoxOs::Darwin),
            arch: Some(BoxArch::Arm64),
            home: Some("/Users/runner".to_owned()),
            user: Some("runner".to_owned()),
            ..Default::default()
        });
        let mac = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            log: RefCell::default(),
            files: RefCell::default(),
            sims: RefCell::default(),
            dirs: RefCell::default(),
            hub_token: "hub-session-token-SECRET",
            agent_token: "agent-device-token-SECRET",
            hub_port: 41_234,
            agent_port: 42_345,
            sys: Rc::new(sys),
            execs: RefCell::default(),
            hub: RefCell::default(),
            agent_running: Cell::new(false),
            hub_state_ready: RefCell::default(),
            connected: Cell::new(true),
            frames: RefCell::new(vec![2_400_000]),
            vm: Cell::new(options.vm.unwrap_or(true)),
            node_version: RefCell::new(options.node_version.clone().unwrap_or_else(|| Some("v22.11.0".to_owned()))),
            fail_next: RefCell::default(),
            archive_listing: RefCell::default(),
            hold_slim: RefCell::default(),
            hold_boot_status: RefCell::default(),
            hold_hub_signal: RefCell::default(),
            pending_commands: RefCell::default(),
            status: Emitter::default(),
            next_pid: Cell::new(5000),
            next_udid: Cell::new(1),
            open_forwards: RefCell::default(),
            options,
        });
        if mac.options.tools_installed {
            mac.install_tools("/var/lib/orquester/devices/tools");
        }
        mac
    }

    /// Finite command exit receipts, including commands their continuations start.
    pub async fn drain(&self) {
        loop {
            rt::promise::after_microtasks(TURN).await;
            let pending: Vec<Promise<()>> = self.pending_commands.borrow().values().cloned().collect();
            if pending.is_empty() {
                return;
            }
            rt::promise::all_settled(pending).await;
        }
    }

    /// The host ports forwarded now.
    pub fn forwards(&self) -> Vec<u16> {
        self.open_forwards.borrow().iter().copied().collect()
    }

    /// The link drops or comes back.
    pub fn set_connected(&self, connected: bool) {
        self.connected.set(connected);
        self.status.emit(&connected);
    }

    /// A link to it. Each call makes one; all share this Mac.
    pub fn connection(&self) -> Rc<dyn BoxConnection> {
        Rc::new(FakeMacConnection { mac: self.rc() })
    }

    /// Answers for the forwarded hub and agent-device ports; anything else is refused.
    pub fn fetch(&self) -> FetchFn {
        let mac = self.rc();
        rt::fetch::fetch_fn(move |url, init| {
            let answer = mac.answer(&url, init);
            async move { answer }
        })
    }

    fn install_tools(&self, tools: &str) {
        let mut files = self.files.borrow_mut();
        for (name, version) in &*DEVICE_TOOL_VERSIONS {
            let package = json!({ "name": name, "version": version });
            files.insert(format!("{tools}/node_modules/{}/package.json", name.as_str()), json::stringify(&package));
        }
    }
    fn rc(&self) -> Rc<Self> {
        // `new` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    fn log(&self, line: impl Into<String>) {
        self.log.borrow_mut().push(line.into());
    }

    /// Whether the command (`verb`, or `simslim <verb>`) was to fail once.
    fn fails(&self, verb: &str) -> bool {
        let mut next = self.fail_next.borrow_mut();
        let fails = next.as_deref() == Some(verb);
        if fails {
            *next = None;
        }
        fails
    }

    fn simctl(&self, args: &[String]) -> Answer {
        let arg = |at: usize| args.get(at).map_or("", String::as_str);
        let verb = arg(0);
        if self.fails(verb) {
            return Answer::err(1, format!("An error was encountered processing the command ({verb})."));
        }
        let mut sims = self.sims.borrow_mut();
        let invalid = || Answer::err(1, "Invalid device");
        match verb {
            "list" if args.iter().any(|arg| arg == "devices") => {
                let mut devices: Map<String, Value> = Map::new();
                for sim in sims.values() {
                    let shown = json!({ "udid": sim.udid, "name": sim.name, "state": sim.state, "isAvailable": true });
                    if let Some(list) = devices.entry(&sim.runtime_id).or_insert_with(|| json!([])).as_array_mut() {
                        list.push(shown);
                    }
                }
                Answer::ok(json::stringify(&json!({ "devices": devices })))
            }
            "list" => Answer::ok(json::stringify(&*FAKE_SIM_CATALOG)),
            "create" => {
                let udid = format!("0000000{}-AAAA-BBBB-CCCC-DDDDDDDDDDDD", self.next_udid.replace(self.next_udid.get() + 1));
                let udid = str16::slice_from(&udid, -36).into_owned();
                let sim = FakeSim { udid: udid.clone(), name: arg(1).to_owned(), state: FakeSimState::Shutdown, runtime_id: arg(3).to_owned(), slim: false };
                sims.insert(udid.clone(), sim);
                Answer::ok(format!("{udid}\n"))
            }
            "boot" => sims.get_mut(arg(1)).map_or_else(invalid, |sim| {
                sim.state = FakeSimState::Booted;
                Answer::default()
            }),
            "bootstatus" => match sims.get(arg(1)) {
                Some(sim) if sim.state == FakeSimState::Booted => Answer::default(),
                _ => Answer::err(1, "not booted"),
            },
            "shutdown" => match sims.get_mut(arg(1)) {
                None => invalid(),
                Some(sim) if sim.state == FakeSimState::Shutdown => Answer::err(149, "Unable to shutdown device in current state: Shutdown"),
                Some(sim) => {
                    sim.state = FakeSimState::Shutdown;
                    Answer::default()
                }
            },
            "delete" => sims.shift_remove(arg(1)).map_or_else(invalid, |_| Answer::default()),
            "rename" => sims.get_mut(arg(1)).map_or_else(invalid, |sim| {
                sim.name = arg(2).to_owned();
                Answer::default()
            }),
            _ => Answer::default(),
        }
    }

    fn simslim(&self, args: &[String]) -> Answer {
        let (verb, udid) = (args.first().map_or("", String::as_str), args.get(1).map_or("", String::as_str));
        if self.fails(&format!("simslim {verb}")) {
            return Answer::err(1, format!("simslim {verb} failed"));
        }
        let has = |flag: &str| args.iter().skip(2).any(|arg| arg == flag);
        let mut sims = self.sims.borrow_mut();
        match verb {
            "on" => {
                let Some(sim) = sims.get_mut(udid) else { return Answer::err(1, format!("no simulator with udid {udid}")) };
                sim.slim = true;
                if !has("--no-reboot") && (sim.state == FakeSimState::Booted || !has("--preserve-boot-state")) {
                    sim.state = FakeSimState::Booted;
                }
                Answer::ok("Done.\n")
            }
            "verify" => {
                let Some(sim) = sims.get(udid).filter(|sim| sim.state == FakeSimState::Booted) else {
                    return Answer::err(1, "simulator must be booted");
                };
                if sim.slim {
                    return Answer::ok(json::stringify(&json!({ "udid": udid, "ok": true })));
                }
                Answer { code: 1, ..Answer::ok(json::stringify(&json!({ "udid": udid, "ok": false, "missing": ["com.apple.Spotlight"] }))) }
            }
            "top" => {
                let bytes_of = |sim: &FakeSim| if sim.slim { FAKE_SLIM_SIM_BYTES } else { FAKE_STOCK_SIM_BYTES };
                let booted: Vec<&FakeSim> = sims.values().filter(|sim| sim.state == FakeSimState::Booted).collect();
                let shown = |sim: &&FakeSim| {
                    json!({
                        "udid": sim.udid,
                        "name": sim.name,
                        "state": "Booted",
                        "platform": "iOS",
                        "osVersion": "27.0",
                        "set": "default",
                        "managedDisabled": if sim.slim { 170 } else { 0 },
                        "managedTotal": 176,
                        "memory": { "processes": if sim.slim { 70 } else { 258 }, "bytes": bytes_of(sim), "cpu": 1.5 }
                    })
                };
                let total = booted.iter().fold(0.0, |total, sim| total + bytes_of(sim));
                let listed = (!booted.is_empty()).then(|| booted.iter().map(shown).collect::<Vec<Value>>());
                Answer::ok(json::stringify(&json!({ "sims": listed, "totalBytes": total })))
            }
            _ => Answer::err(2, format!("unknown command {verb}")),
        }
    }

    fn next_pid(&self) -> i64 {
        self.next_pid.replace(self.next_pid.get() + 1)
    }

    fn exec(&self, options: BoxExecOptions) -> rt::Result<Rc<dyn BoxProcess>> {
        if !self.connected.get() {
            return Err(not_connected());
        }
        self.execs.borrow_mut().push(options.clone());
        let BoxExecOptions { command, args, env, detach, .. } = options;
        let arg = |at: usize| args.get(at).map_or("", String::as_str);
        let env = |name: &str| env.as_ref().and_then(|env| env.get(name)).map_or("", String::as_str).to_owned();
        let detached = detach.is_some();
        let proc = FakeProcess::new(self.next_pid(), detach.map(|detach| detach.proc_id), None);
        if !detached {
            let done = Deferred::new();
            let (pid, this, exited) = (proc.pid, self.this.clone(), done.clone());
            self.pending_commands.borrow_mut().insert(pid, done.promise());
            proc.once_exit(move |_, _| {
                exited.resolve(());
                if let Some(this) = this.upgrade() {
                    this.pending_commands.borrow_mut().shift_remove(&pid);
                }
            });
        }
        if command == "/bin/sh" && arg(0) == "-c" {
            let script = arg(1);
            if script == PROBE_SCRIPT {
                self.log("probe");
                proc.finish(0, self.probe(), "");
            } else if script == INSTALL_TOOLS_SCRIPT.as_str() {
                self.log("install-tools");
                self.install_tools(&env("TOOLS"));
                proc.finish(0, "added 120 packages\n", "");
            } else if script == r#"exec "$@" > /dev/null"# {
                self.log(format!("hub-start {}", args.get(5..).unwrap_or_default().join(" ")));
                return Ok(self.start_hub(&env("EXPO_DEVICE_HUB_STATE_DIR")));
            } else if script == SIMSLIM_INSTALL_SCRIPT.as_str() {
                self.log("simslim-install");
                let answer = if self.options.simslim { format!("simslim {}\n", SIMSLIM_RELEASE.version) } else { "simslim-unsupported test Mac\n".to_owned() };
                proc.finish(0, answer, "");
            } else if script == FRAME_SIZE_SCRIPT {
                self.log(format!("frame {}", arg(3)));
                let mut frames = self.frames.borrow_mut();
                let size = if frames.len() > 1 { frames.remove(0) } else { frames.first().copied().unwrap_or(0) };
                proc.finish(0, format!("{size}\n"), "");
            } else {
                self.log(format!("sh {}", arg(2)));
                proc.finish(0, "", "");
            }
        } else if command == "xcrun" && arg(0) == "simctl" {
            self.log(format!("simctl {}", args[1..].join(" ")));
            let held = self.hold_boot_status.borrow().clone().filter(|_| arg(1) == "bootstatus");
            if let Some(held) = held {
                let (this, proc, args) = (self.rc(), proc.clone(), args[1..].to_vec());
                rt::spawn(async move {
                    held.await;
                    if !proc.killed() {
                        this.simctl(&args).end(&proc);
                    }
                })
                .detach();
            } else {
                self.simctl(&args[1..]).end(&proc);
            }
        } else if arg(0) == "-e" && arg(1) == AGENT_DEVICE_START_SCRIPT {
            self.log("agent-device-start");
            self.agent_running.set(true);
            proc.finish(0, format!("{}\n", json::stringify(&json!({ "httpPort": self.agent_port, "token": self.agent_token }))), "");
        } else if command.ends_with("/simslim") {
            let own: Vec<String> = args.iter().skip_while(|arg| arg.starts_with('-')).cloned().collect();
            let mut shown: Vec<&str> = Vec::new();
            let mut each = own.iter();
            while let Some(arg) = each.next() {
                if arg == "--profile" {
                    each.next();
                } else {
                    shown.push(arg);
                }
            }
            self.log(format!("simslim {}", shown.join(" ")));
            let held = self.hold_slim.borrow().clone().filter(|_| own.first().is_some_and(|verb| verb == "on"));
            if let Some(held) = held {
                let (this, proc) = (self.rc(), proc.clone());
                rt::spawn(async move {
                    held.await;
                    if !proc.killed() {
                        this.simslim(&own).end(&proc);
                    }
                })
                .detach();
            } else {
                self.simslim(&own).end(&proc);
            }
        } else if command == "/usr/sbin/sysctl" {
            self.log("sysctl hw.memsize");
            proc.finish(0, format!("{FAKE_MAC_MEM_BYTES}\n"), "");
        } else if arg(0).ends_with("agent-device.mjs") {
            self.log(format!("agent-device {}", args[1..].join(" ")));
            if arg(1) == "daemon" && arg(2) == "stop" {
                self.agent_running.set(false);
            }
            proc.finish(0, "{}\n", "");
        } else {
            self.log(format!("{command} {}", args.join(" ")));
            let listing = self.archive_listing.borrow();
            match command.as_str() {
                "find" => proc.finish(0, format!("{}/Payload/Demo.app\n", arg(0)), ""),
                "bsdtar" if arg(0) == "-tvf" => proc.finish(0, listing.verbose.as_str(), ""),
                "bsdtar" => proc.finish(0, listing.names.as_str(), ""),
                _ => proc.finish(0, "", ""),
            }
        }
        Ok(proc)
    }

    fn probe(&self) -> String {
        let version = self.node_version.borrow().clone().filter(|version| !version.is_empty());
        let node = if version.is_some() { "/Users/runner/hostedtoolcache/node/22.11.0/arm64/bin/node" } else { "" };
        let mut lines = vec!["path=/opt/homebrew/bin:/usr/bin:/bin".to_owned(), "os=Darwin".to_owned(), format!("node={node}")];
        lines.extend(version.map(|version| format!("node_version={version}")));
        lines.extend([
            "npm=/usr/local/bin/npm".to_owned(),
            format!("vm={}", if self.vm.get() { 1 } else { 0 }),
            "xcode=Xcode 26.6 Build version 17E202 ".to_owned(),
            "simctl=1".to_owned(),
        ]);
        lines.join("\n") + "\n"
    }

    fn start_hub(&self, state_dir: &str) -> Rc<FakeProcess> {
        let state_file = format!("{state_dir}/server-{}.json", self.hub_port);
        let (this, file) = (self.this.clone(), state_file.clone());
        let on_kill = move || {
            let Some(this) = this.upgrade() else { return };
            if let Some(hub) = &mut *this.hub.borrow_mut() {
                hub.running = false;
            }
            this.files.borrow_mut().shift_remove(&file);
        };
        let proc = FakeProcess::new(self.next_pid(), Some(HUB_PROC_ID.to_owned()), Some(Box::new(on_kill)));
        proc.report_pid_later();
        *self.hub.borrow_mut() = Some(FakeHub { proc: proc.clone(), pid: proc.pid, running: true });
        let state = json::stringify(&json!({ "pid": proc.pid, "port": self.hub_port, "url": "x", "token": self.hub_token }));
        let held = self.hub_state_ready.borrow().clone();
        if let Some(held) = held {
            let this = self.rc();
            rt::spawn(async move {
                held.await;
                this.files.borrow_mut().insert(state_file, state);
            })
            .detach();
        } else {
            self.files.borrow_mut().insert(state_file, state);
        }
        proc
    }

    fn procs(&self) -> Vec<BoxDetachedProcInfo> {
        let hub = self.hub.borrow().clone();
        let info = |hub: FakeHub| BoxDetachedProcInfo {
            proc_id: HUB_PROC_ID.to_owned(),
            pid: hub.running.then_some(hub.pid),
            running: hub.running,
            exit_code: None,
            signal: None,
            output_bytes: 0,
            buffer_start: 0,
            lost: None,
            origin: rt::Origin::new(),
        };
        hub.into_iter().map(info).collect()
    }

    fn request(&self, method: &str, params: &Value) -> rt::Result<Value> {
        if !self.connected.get() {
            return Err(not_connected());
        }
        let path = params.get("path").and_then(Value::as_str).unwrap_or_default();
        Ok(match method {
            "proc.list" => json::to_value(&self.procs()),
            "proc.signal" => {
                let signal = params.get("signal").and_then(Value::as_str).unwrap_or_default();
                self.log(format!("proc.signal {signal}"));
                let hub = self.hub.borrow().clone().filter(|hub| hub.running);
                if let Some(hub) = hub {
                    hub.proc.kill(signal.parse().ok());
                }
                Value::Null
            }
            "proc.release" => {
                self.hub.borrow_mut().take_if(|hub| !hub.running);
                Value::Null
            }
            "fs.mkdir" => Value::Null,
            "fs.stat" if self.dirs.borrow().contains(path) => {
                json!({ "path": path, "kind": "dir", "size": 0, "mtimeMs": 0, "mode": 0o755, "identity": "1:1" })
            }
            "fs.stat" => Value::Null,
            "fs.readdir" => {
                let prefix = format!("{path}/");
                let files = self.files.borrow();
                let names = files.keys().filter_map(|file| file.strip_prefix(&prefix)).filter(|name| !name.contains('/'));
                names.map(|name| json!({ "name": name, "kind": "file", "size": 1, "mtimeMs": 0 })).collect()
            }
            "fs.rm" => {
                let prefix = format!("{path}/");
                self.files.borrow_mut().retain(|file, _| file != path && !file.starts_with(&prefix));
                Value::Null
            }
            _ => return Err(Error::new(format!("UNKNOWN_METHOD {method}"))),
        })
    }

    /// `fetch` for the forwarded ports (host port = box port + 1000).
    fn answer(&self, url: &str, init: RequestInit) -> rt::Result<Response> {
        let refused = || Error::type_error("fetch failed: ECONNREFUSED");
        let url = Url::parse(url)?;
        let auth = Headers::new(init.headers)?.get("authorization").map(str::to_owned);
        let host_port: u16 = url.port().parse().unwrap_or(0);
        if !self.connected.get() || !self.open_forwards.borrow().contains(&host_port) {
            return Err(refused());
        }
        let port = host_port - 1000;
        let path = url.pathname();
        if port == self.hub_port {
            if !self.hub.borrow().as_ref().is_some_and(|hub| hub.running) {
                return Err(refused());
            }
            if path == "/readyz" {
                return Response::new("ok", 200);
            }
            if auth != Some(format!("Bearer {}", self.hub_token)) {
                return Response::from_json(&json!({ "error": "unauthorized" }), 401);
            }
            let body = if init.body.is_none() { Value::Null } else { init.body.json()? };
            let udid = body.get("udid").and_then(Value::as_str).unwrap_or_default();
            self.log(str16::trim(&format!("hub {path} {udid}")));
            if path.ends_with("/grid/api/shutdown")
                && let Some(sim) = self.sims.borrow_mut().get_mut(udid)
            {
                sim.state = FakeSimState::Shutdown;
            }
            return Response::from_json(&json!({ "ok": true }), 200);
        }
        if port == self.agent_port && self.agent_running.get() {
            return if path == "/health" { Response::new("ok", 200) } else { Response::from_json(&json!({}), 404) };
        }
        Err(refused())
    }
}

fn not_connected() -> Error {
    Error::new("Box is not connected").with_code("BOX_NOT_CONNECTED")
}

fn unsupported<T>(name: &str) -> rt::Result<T> {
    Err(Error::new(format!("{name} is not supported")))
}

/// What a scripted command answers.
#[derive(Default)]
struct Answer {
    code: i64,
    stdout: String,
    stderr: String,
}
impl Answer {
    fn ok(stdout: impl Into<String>) -> Self {
        Self { stdout: stdout.into(), ..Self::default() }
    }
    fn err(code: i64, stderr: impl Into<String>) -> Self {
        Self { code, stderr: stderr.into(), ..Self::default() }
    }
    fn end(self, proc: &Rc<FakeProcess>) {
        proc.finish(self.code, self.stdout, self.stderr);
    }
}

struct FakeForward {
    mac: Rc<FakeMacBox>,
    host_port: u16,
}
#[async_trait(?Send)]
impl BoxHostForward for FakeForward {
    fn host_port(&self) -> u16 {
        self.host_port
    }
    fn box_port(&self) -> u16 {
        self.host_port - 1000
    }
    async fn close(&self) -> rt::Result<()> {
        self.mac.open_forwards.borrow_mut().shift_remove(&self.host_port);
        Ok(())
    }
}

struct FakeMacConnection {
    mac: Rc<FakeMacBox>,
}
#[async_trait(?Send)]
impl BoxConnection for FakeMacConnection {
    fn box_id(&self) -> &str {
        "mac1"
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.mac.sys.clone()
    }
    fn paths(&self) -> BoxPathMap {
        BoxPathMap::Identity
    }
    fn connected(&self) -> bool {
        self.mac.connected.get()
    }
    fn agent_version(&self) -> String {
        "test".to_owned()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        self.mac.procs()
    }
    async fn request_value(&self, method: &str, params: Value, _options: BoxRequestOptions) -> rt::Result<Value> {
        let held = self.mac.hold_hub_signal.borrow().clone().filter(|_| method == "proc.signal");
        if let Some(held) = held {
            held.await;
        }
        self.mac.request(method, &params)
    }
    async fn request_raw(&self, _method: &str, _params: Value, _options: BoxRequestOptions) -> rt::Result<Value> {
        Err(Error::new("UNKNOWN_METHOD"))
    }
    fn exec(&self, options: BoxExecOptions) -> rt::Result<Rc<dyn BoxProcess>> {
        self.mac.exec(options)
    }
    fn attach(&self, _proc_id: &str, _from_offset: i64) -> rt::Result<Rc<dyn BoxProcess>> {
        unsupported("attach")
    }
    async fn open_tcp(&self, _port: u16, _host: Option<&str>) -> rt::Result<Duplex> {
        unsupported("openTcp")
    }
    async fn forward_to_host(&self, box_port: u16, _options: BoxForwardToHostOptions) -> rt::Result<Rc<dyn BoxHostForward>> {
        let host_port = box_port + 1000;
        self.mac.open_forwards.borrow_mut().insert(host_port);
        Ok(Rc::new(FakeForward { mac: self.mac.clone(), host_port }))
    }
    async fn open_channel(&self, _spec: BoxChannelSpec) -> rt::Result<Duplex> {
        unsupported("openChannel")
    }
    async fn read_file(&self, path: &str, _options: BoxReadFileOptions) -> rt::Result<Readable> {
        if !self.mac.connected.get() {
            return Err(Error::new("Box is not connected"));
        }
        let text = self.mac.files.borrow().get(path).cloned();
        let text = text.ok_or_else(|| Error::new(format!("ENOENT: {path}")).with_code("ENOENT"))?;
        Ok(Readable::from_chunks([Bytes::from(text)]))
    }
    async fn write_file(&self, path: &str, data: BoxFileData, _options: BoxWriteFileOptions) -> rt::Result<()> {
        let text = match data {
            BoxFileData::Text(text) => text,
            BoxFileData::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            BoxFileData::Stream(stream) => stream.collect_text().await?,
        };
        self.mac.files.borrow_mut().insert(path.to_owned(), text);
        self.mac.log(format!("write {path}"));
        Ok(())
    }
    async fn read_tar(&self, _path: &str, _options: BoxReadTarOptions) -> rt::Result<Readable> {
        unsupported("readTar")
    }
    async fn write_tar(&self, _path: &str, _tar: Readable, _options: BoxWriteTarOptions) -> rt::Result<()> {
        unsupported("writeTar")
    }
    fn on_event(&self, _name: &str, _listener: Rc<dyn Fn(&Value)>) -> Subscription {
        Subscription::new(|| ())
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.mac.status.on(move |connected| listener(*connected))
    }
}
