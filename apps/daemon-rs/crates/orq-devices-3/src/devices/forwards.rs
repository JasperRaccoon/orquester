//! Port of apps/daemon/src/devices/forwards.ts: port forwards from a leased device to its chat's project (tailnet machines spec
//! 2026-11-22 §4.6): Metro and other dev servers reach simulators on the owner's machines.
//!
//! - **Where things run.** The device runs on its host's machine (this host, or a box: a rented one or the owner's paired machine);
//!   the project on the daemon host or in its project box ([`DeviceForwardLink::project_machine`]).
//! - **A forward** `{devicePort, targetPort}` makes the device's `localhost:<devicePort>` reach the project's `<targetPort>`. When the
//!   device and the project are on different machines, a listener on the device machine's loopback pipes each connection back through
//!   the box link (a box's `forward.listen` + `host-tcp` channel, `ProjectBoxForwards` with `bind: "box"`; this host's own loopback
//!   for a device here and a project in a box) to the project. An Android emulator then gets `adb reverse tcp:<devicePort>
//!   tcp:<listener port>` (its own `localhost` is not the machine's; any free listener port does); an iOS simulator shares the Mac's
//!   `localhost`, so its listener must take `<devicePort>` exactly. On the same machine no listener is needed (Android: `adb reverse`
//!   alone).
//! - **Metro** ([`DEVICE_METRO_PORT`]) is forwarded automatically when the device opens on another machine than its chat's project and
//!   the project answers Metro's `/status`. On the same machine nothing is needed: React Native's dev build reaches its machine's
//!   Metro itself.
//! - **Lifetime.** The wanted list is the lease's (`StoredDeviceLease.forwards`, persisted by the service through
//!   [`DeviceForwardsDeps::changed`]); what is listening is memory only and is made again ([`DeviceForwards::ensure`]) when the host is
//!   ready after a restart or a dropped link. Everything closes when the lease ends (device closed, chat closed, lost, machine gone).
//!
//! [`DEVICE_METRO_PORT`]: orq_api_5::api_pkg::DEVICE_METRO_PORT
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DevicePortForward;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_temporary_1::boxes::temporary::project_forwards::ProjectBoxForwardOpener;
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::host::DeviceCommandResult;
use rt::console::Logger;
use rt::stream::Duplex;
use rt::{LocalBoxFuture, Promise};
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

/// A machine a device or a project runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceMachine {
    /// This host.
    Host,
    Box { box_id: String },
}

/// A listener on a machine's loopback.
#[async_trait(?Send)]
pub trait DeviceListener {
    /// The port it listens on there.
    fn port(&self) -> u16;
    /// Still listening (a box that came back may have refused it again).
    async fn alive(&self) -> rt::Result<bool>;
    async fn close(&self) -> rt::Result<()>;
}

/// A fresh stream to where a listener's connections go, one per connection.
pub type DeviceUpstream = Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Duplex>>>;

/// The options of [`DeviceForwardLink::listen`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceListenOptions {
    /// Only the asked port.
    pub exact: bool,
}

/// How forwards reach machines ([`create_device_forward_link`] in production; tests fake it).
#[async_trait(?Send)]
pub trait DeviceForwardLink {
    /// Where a chat's project runs: its project box, else this host (a chat without a project too).
    fn project_machine(&self, thread_id: &str) -> DeviceMachine;
    /// A fresh TCP stream to `port` on the machine's loopback.
    async fn connect(&self, machine: &DeviceMachine, port: u16) -> rt::Result<Duplex>;
    /// Listen on the machine's loopback (`port` when free there; `exact`: only `port`) and pipe each connection to `upstream()`.
    async fn listen(&self, machine: &DeviceMachine, port: u16, upstream: DeviceUpstream, options: DeviceListenOptions) -> rt::Result<Rc<dyn DeviceListener>>;
}

/// `adb` with these arguments on the device's host.
pub type DeviceForwardAdb = Rc<dyn Fn(Vec<String>) -> LocalBoxFuture<'static, rt::Result<DeviceCommandResult>>>;

/// The lease a forward is for and what its device needs.
#[derive(Clone)]
pub struct DeviceForwardTarget {
    /// Its `id`, `thread_id`, `platform` and `device_id` are read.
    pub lease: StoredDeviceLease,
    /// The device's machine; `None`: its host takes no forwards (a research VM).
    pub machine: Option<DeviceMachine>,
    /// "jasper (your Linux machine)", for messages.
    pub host_label: String,
    /// `adb` on the device's host (Android).
    pub adb: DeviceForwardAdb,
}

/// The constructor argument of [`DeviceForwards`].
#[derive(Clone)]
pub struct DeviceForwardsDeps {
    pub link: Option<Rc<dyn DeviceForwardLink>>,
    /// `changed(lease_id, forwards)`: the lease's wanted forwards changed; persist them with it.
    pub changed: Rc<dyn Fn(&str, &[DevicePortForward])>,
    /// Only `info` and `warn` are used.
    pub logger: Rc<dyn Logger>,
}

/// Forwards one lease may hold.
pub const MAX_FORWARDS_PER_LEASE: usize = 8;
/// Device ports below this are privileged on the device machine.
const MIN_DEVICE_PORT: i64 = 1024;
const MAX_PORT: i64 = 65_535;
/// How long Metro's `/status` may take to answer.
const METRO_PROBE_MS: i64 = 3_000;

#[derive(Clone)]
struct Active {
    forward: DevicePortForward,
    listener: Option<Rc<dyn DeviceListener>>,
}

pub fn same_machine(a: &DeviceMachine, b: &DeviceMachine) -> bool {
    a == b
}

/// A lease record's wanted forwards (persisted by another version, so checked entry by entry).
pub fn stored_forwards(lease: &StoredDeviceLease) -> Vec<DevicePortForward> {
    todo!()
}

/// What [`DeviceForwards::add`] is asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceForwardRequest {
    pub device_port: i64,
    /// `device_port` when `None`.
    pub target_port: Option<i64>,
    /// Added by Orquester (Metro).
    pub auto: bool,
}

/// Every lease's forwards. Shared as `Rc<DeviceForwards>`: a change queues at once and runs whether or not its promise is awaited.
pub struct DeviceForwards {
    deps: DeviceForwardsDeps,
    /// Wanted forwards by lease (the lease record's).
    wanted: RefCell<IndexMap<String, Vec<DevicePortForward>>>,
    /// What listens now, by lease and device port.
    active: RefCell<IndexMap<String, IndexMap<i64, Active>>>,
    /// One change at a time per lease: the tail of its queue.
    queues: RefCell<IndexMap<String, Promise<()>>>,
}
impl DeviceForwards {
    pub fn new(deps: DeviceForwardsDeps) -> Rc<Self> {
        Rc::new(Self { deps, wanted: RefCell::default(), active: RefCell::default(), queues: RefCell::default() })
    }

    /// The lease's wanted forwards (a copy).
    pub fn list(&self, lease_id: &str) -> Vec<DevicePortForward> {
        self.wanted.borrow().get(lease_id).cloned().unwrap_or_default()
    }

    /// A lease's persisted forwards at start (made again by [`DeviceForwards::ensure`] once its host is ready).
    pub fn restore(&self, lease_id: &str, forwards: &[DevicePortForward]) {
        if !forwards.is_empty() {
            self.wanted.borrow_mut().insert(lease_id.to_owned(), forwards.to_vec());
        }
    }

    /// Make one forward (replacing one on the same device port); resolves the lease's forwards. Fails with a `DeviceError` for the
    /// owner or agent.
    pub fn add(self: &Rc<Self>, target: DeviceForwardTarget, request: DeviceForwardRequest) -> Promise<rt::Result<Vec<DevicePortForward>>> {
        todo!()
    }

    /// Remove one forward (none on that port: the list as it is).
    pub fn remove(self: &Rc<Self>, target: DeviceForwardTarget, device_port: i64) -> Promise<rt::Result<Vec<DevicePortForward>>> {
        todo!()
    }

    /// The host is ready: make again every wanted forward that does not listen now (a restart, a box that came back and refused it).
    /// Never fails.
    pub fn ensure(self: &Rc<Self>, target: DeviceForwardTarget) -> Promise<()> {
        todo!()
    }

    /// A device opened: when its chat's project runs Metro on another machine, forward `DEVICE_METRO_PORT` to it (`auto`), started
    /// now. Never fails; resolves the forward made, or `None`.
    pub fn auto_metro(self: &Rc<Self>, target: DeviceForwardTarget) -> Promise<Option<DevicePortForward>> {
        todo!()
    }

    /// The lease ended: every listener closes and the list goes. `target` (the device still there): its `adb reverse` rules go too;
    /// `None`: the device is gone (lost), nothing to undo on it. Never fails.
    pub fn close(self: &Rc<Self>, lease_id: &str, target: Option<DeviceForwardTarget>) -> Promise<()> {
        todo!()
    }

    /// Shutdown: stop listening (the wanted lists stay with their leases; a restart makes them again).
    pub async fn dispose(&self) {
        todo!()
    }
}

/// Whether Metro (or Expo's dev server) answers on the stream `open` gives: its `/status` reads `packager-status:running`.
pub async fn metro_running<F>(open: F) -> bool
where
    F: Future<Output = rt::Result<Duplex>> + 'static,
{
    todo!()
}

/// `Pick<DaemonBoxes, "registry" | "hub" | "projectForwards">`: the box wiring the production link reaches machines through.
#[derive(Clone)]
pub struct DeviceForwardBoxes {
    /// `locate` is used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` is used.
    pub hub: Rc<dyn BoxHub>,
    pub project_forwards: Rc<dyn ProjectBoxForwardOpener>,
}

/// The argument of [`create_device_forward_link`].
#[derive(Clone)]
pub struct DeviceForwardLinkInput {
    /// `None` while the box wiring is unavailable.
    pub boxes: Rc<dyn Fn() -> Option<DeviceForwardBoxes>>,
    /// A chat's project root; `None` without one.
    pub thread_project: Rc<dyn Fn(&str) -> Option<String>>,
}

/// Forwards over the box wiring: a project box's streams through its link (`open_tcp`), a device box's listeners in its forward list
/// (`ProjectBoxForwards`, box-bound), this host's own loopback for the rest.
pub fn create_device_forward_link(input: DeviceForwardLinkInput) -> Rc<dyn DeviceForwardLink> {
    todo!()
}
