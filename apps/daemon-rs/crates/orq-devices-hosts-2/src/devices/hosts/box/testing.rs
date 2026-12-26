//! Port of apps/daemon/src/devices/hosts/box/testing.ts: a scripted Mac box for box-host tests. A `BoxConnection` whose exec, files,
//! detached processes and forwards act like a Blacksmith Mac running `xcrun simctl`, expo-device-hub and agent-device, and a `fetch` that
//! answers for the forwarded hub and agent-device ports. Every command and hub call is logged in order. For tests only.
//!
//! TS's plain fields are `RefCell`/`Cell`s: a test reads and sets them between awaits.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxArch, BoxOs, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess, BoxProcessEvents};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use rt::Promise;
use rt::events::Emitter;
use rt::fetch::FetchFn;
use rt::json::Value;
use rt::process::Signal;
use rt::stream::{PassThrough, Readable, Writable, WritableOptions};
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

/// A process of the fake Mac: it ends when the script says ([`Self::finish`]) or when it is killed.
pub struct FakeProcess {
    pid: i64,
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

    /// Ends it with this output, once the event loop turned.
    pub fn finish(self: &Rc<Self>, code: i64, stdout: impl Into<String>, stderr: impl Into<String>) {
        todo!()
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
        Some(self.pid)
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
        todo!()
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeMacBoxOptions {
    /// Absent: `mac1`.
    pub box_id: Option<String>,
    /// Absent: `/Users/runner`.
    pub home: Option<String>,
    /// Tools already restored from the cache.
    pub tools_installed: bool,
    /// Absent: true.
    pub vm: Option<bool>,
    /// Absent: `v22.11.0`; `Some(None)`: no Node.
    pub node_version: Option<Option<String>>,
    /// Successive screenshot sizes (bytes) `simctl io screenshot` answers; the last repeats. Absent: 2.4 MB.
    pub frames: Option<Vec<i64>>,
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
    pub frames: RefCell<Vec<i64>>,
    pub vm: Cell<bool>,
    pub node_version: RefCell<Option<String>>,
    /// Make the next `simctl <verb>` (or `simslim <verb>`) fail.
    pub fail_next: RefCell<Option<String>>,
    pub archive_listing: RefCell<FakeArchiveListing>,
    /// Hold every `simslim on` until released (tests of preemption); `None`: answer at once.
    pub hold_slim: RefCell<Option<Promise<()>>>,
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
            home: Some(options.home.clone().unwrap_or_else(|| "/Users/runner".to_owned())),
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
            frames: RefCell::new(options.frames.clone().unwrap_or_else(|| vec![2_400_000])),
            vm: Cell::new(options.vm.unwrap_or(true)),
            node_version: RefCell::new(options.node_version.clone().unwrap_or_else(|| Some("v22.11.0".to_owned()))),
            fail_next: RefCell::default(),
            archive_listing: RefCell::default(),
            hold_slim: RefCell::default(),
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
        todo!()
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
        todo!()
    }

    /// Answers for the forwarded hub and agent-device ports; anything else is refused.
    pub fn fetch(&self) -> FetchFn {
        todo!()
    }

    fn install_tools(&self, tools: &str) {
        todo!()
    }
}
