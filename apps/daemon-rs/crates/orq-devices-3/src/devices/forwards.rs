//! Port of apps/daemon/src/devices/forwards.ts: port forwards from a leased device to its chat's project:
//! Metro and other dev servers reach simulators on the owner's machines.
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
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DEVICE_METRO_PORT, DevicePortForward};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry, ProjectLocation};
use orq_boxes_temporary_1::boxes::temporary::project_forwards::{
    ProjectBoxForward, ProjectBoxForwardBind, ProjectBoxForwardOpener, ProjectBoxForwardOptions,
};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::DeviceCommandResult;
use rt::console::Logger;
use rt::json::Value;
use rt::net::{self, ConnectOptions, Server, ServerOptions, Socket, create_server};
use rt::stream::Duplex;
use rt::time::set_timeout;
use rt::{Deferred, Error, LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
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
    /// `live(lease_id)`: whether the lease still holds its device.
    pub live: Rc<dyn Fn(&str) -> bool>,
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

/// What listens for one lease by device port (`None`: a forward that needs no listener), shared by the change that is making them.
type ActiveForwards = Rc<RefCell<IndexMap<i64, Option<Rc<dyn DeviceListener>>>>>;

pub fn same_machine(a: &DeviceMachine, b: &DeviceMachine) -> bool {
    a == b
}

/// A lease record's wanted forwards (persisted by another version, so checked entry by entry).
pub fn stored_forwards(lease: &StoredDeviceLease) -> Vec<DevicePortForward> {
    let Some(Value::Array(entries)) = lease.extra.get("forwards") else { return Vec::new() };
    let port = |entry: &Value, key: &str, min: i64| entry.get(key).and_then(Value::as_f64).and_then(rt::num::safe_int).filter(|port| valid_port(*port, min));
    let mut out: Vec<DevicePortForward> = Vec::new();
    for entry in entries {
        let (Some(device_port), Some(target_port)) = (port(entry, "devicePort", MIN_DEVICE_PORT), port(entry, "targetPort", 1)) else { continue };
        if out.iter().any(|other| other.device_port == device_port) {
            continue;
        }
        out.push(DevicePortForward { device_port, target_port, auto: entry.get("auto") == Some(&Value::Bool(true)) });
    }
    out.truncate(MAX_FORWARDS_PER_LEASE);
    out
}

fn valid_port(value: i64, min: i64) -> bool {
    (min..=MAX_PORT).contains(&value)
}
fn invalid(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::InvalidArgument, message).into()
}
fn unavailable(message: impl Into<String>) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message).into()
}
async fn close_quietly(listener: Option<Rc<dyn DeviceListener>>) {
    if let Some(listener) = listener {
        listener.close().await.ok();
    }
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
    active: RefCell<IndexMap<String, ActiveForwards>>,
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
        let (this, lease_id) = (self.clone(), target.lease.id.clone());
        self.serial(&target.lease.id.clone(), async move {
            let forward = DevicePortForward { device_port: request.device_port, target_port: request.target_port.unwrap_or(request.device_port), auto: request.auto };
            if !valid_port(forward.device_port, MIN_DEVICE_PORT) {
                return Err(invalid(format!("The device port must be a whole number from {MIN_DEVICE_PORT} to {MAX_PORT}.")));
            }
            if !valid_port(forward.target_port, 1) {
                return Err(invalid(format!("The project port must be a whole number from 1 to {MAX_PORT}.")));
            }
            let mut wanted = this.list(&lease_id);
            let replaced = wanted.iter().find(|entry| entry.device_port == forward.device_port).copied();
            wanted.retain(|entry| entry.device_port != forward.device_port);
            if wanted.len() >= MAX_FORWARDS_PER_LEASE {
                return Err(invalid(format!("A device holds at most {MAX_FORWARDS_PER_LEASE} port forwards. Remove one first.")));
            }
            this.close_one(&target, forward.device_port, false).await;
            let listener = match this.apply(&target, forward).await {
                Ok(listener) => listener,
                Err(error) => {
                    // The one it was to replace stays the lease's: it is made again.
                    if let Some(replaced) = replaced {
                        this.apply_again(&target, replaced).await;
                    }
                    return Err(error);
                }
            };
            this.active_of(&lease_id).borrow_mut().insert(forward.device_port, listener);
            wanted.push(forward);
            wanted.sort_by_key(|entry| entry.device_port);
            this.set_wanted(&lease_id, wanted);
            Ok(this.list(&lease_id))
        })
    }

    /// Remove one forward (none on that port: the list as it is).
    pub fn remove(self: &Rc<Self>, target: DeviceForwardTarget, device_port: i64) -> Promise<rt::Result<Vec<DevicePortForward>>> {
        let (this, lease_id) = (self.clone(), target.lease.id.clone());
        self.serial(&target.lease.id.clone(), async move {
            let mut wanted = this.list(&lease_id);
            if !wanted.iter().any(|entry| entry.device_port == device_port) {
                return Ok(wanted);
            }
            this.close_one(&target, device_port, true).await;
            wanted.retain(|entry| entry.device_port != device_port);
            this.set_wanted(&lease_id, wanted);
            Ok(this.list(&lease_id))
        })
    }

    /// The host is ready: make again every wanted forward that does not listen now (a restart, a box that came back and refused it).
    /// Never fails.
    pub fn ensure(self: &Rc<Self>, target: DeviceForwardTarget) -> Promise<()> {
        let lease_id = target.lease.id.clone();
        if self.list(&lease_id).is_empty() {
            return Promise::resolved(());
        }
        let this = self.clone();
        self.serial(&target.lease.id.clone(), async move {
            let active = this.active_of(&lease_id);
            for forward in this.list(&lease_id) {
                let current = active.borrow().get(&forward.device_port).cloned();
                if let Some(current) = current {
                    let listens = match &current {
                        None => true,
                        Some(listener) => match listener.alive().await {
                            Ok(alive) => alive,
                            // It cannot be asked: the next `ensure` tries again.
                            Err(_) => return,
                        },
                    };
                    if listens {
                        continue;
                    }
                    close_quietly(current).await;
                }
                active.borrow_mut().shift_remove(&forward.device_port);
                this.apply_again(&target, forward).await;
            }
        })
    }

    /// A device opened: when its chat's project runs Metro on another machine, forward `DEVICE_METRO_PORT` to it (`auto`), started
    /// now. Never fails; resolves the forward made, or `None`.
    pub fn auto_metro(self: &Rc<Self>, target: DeviceForwardTarget) -> Promise<Option<DevicePortForward>> {
        let this = self.clone();
        rt::spawn(async move {
            let link = this.deps.link.clone()?;
            let project = link.project_machine(&target.lease.thread_id);
            if same_machine(target.machine.as_ref()?, &project) {
                return None;
            }
            if this.list(&target.lease.id).iter().any(|entry| entry.device_port == DEVICE_METRO_PORT) {
                return None;
            }
            if !metro_running(async move { link.connect(&project, net::port(DEVICE_METRO_PORT)?).await }).await {
                return None;
            }
            // The device may have been closed meanwhile.
            if !(this.deps.live)(&target.lease.id) {
                return None;
            }
            let host_label = target.host_label.clone();
            let request = DeviceForwardRequest { device_port: DEVICE_METRO_PORT, target_port: None, auto: true };
            match this.add(target, request).await {
                Ok(forwards) => {
                    this.deps.logger.info(&format!("[devices] Metro forwarded to {host_label} (port {DEVICE_METRO_PORT})"));
                    forwards.into_iter().find(|entry| entry.device_port == DEVICE_METRO_PORT)
                }
                Err(error) => {
                    this.deps.logger.warn(&format!("[devices] forwarding Metro to {host_label} failed: {}", error.message()));
                    None
                }
            }
        })
    }

    /// The lease ended: every listener closes and the list goes. `target` (the device still there): its `adb reverse` rules go too;
    /// `None`: the device is gone (lost), nothing to undo on it. Never fails.
    pub fn close(self: &Rc<Self>, lease_id: &str, target: Option<DeviceForwardTarget>) -> Promise<()> {
        // A change still queued may be making the lease's first forward.
        let queued = self.queues.borrow().contains_key(lease_id);
        if !queued && !self.wanted.borrow().contains_key(lease_id) && !self.active.borrow().contains_key(lease_id) {
            return Promise::resolved(());
        }
        let (this, id) = (self.clone(), lease_id.to_owned());
        self.serial(lease_id, async move {
            let listening = |this: &Self| this.active.borrow().get(&id).cloned();
            let device_ports: Vec<i64> = listening(&this).map(|active| active.borrow().keys().copied().collect()).unwrap_or_default();
            for device_port in device_ports {
                if let Some(target) = &target {
                    this.close_one(target, device_port, true).await;
                    continue;
                }
                let current = listening(&this).and_then(|active| active.borrow().get(&device_port).cloned());
                close_quietly(current.flatten()).await;
                if let Some(active) = listening(&this) {
                    active.borrow_mut().shift_remove(&device_port);
                }
            }
            this.active.borrow_mut().shift_remove(&id);
            this.wanted.borrow_mut().shift_remove(&id);
        })
    }

    /// Shutdown: stop listening (the wanted lists stay with their leases; a restart makes them again).
    pub async fn dispose(&self) {
        let forwards: Vec<ActiveForwards> = self.active.borrow().values().cloned().collect();
        for forwards in forwards {
            let listeners: Vec<_> = forwards.borrow().values().cloned().collect();
            for listener in listeners {
                close_quietly(listener).await;
            }
        }
        self.active.borrow_mut().clear();
    }

    /// Make a wanted forward again; one that cannot be made stays wanted for the next [`DeviceForwards::ensure`].
    async fn apply_again(&self, target: &DeviceForwardTarget, forward: DevicePortForward) {
        match self.apply(target, forward).await {
            Ok(listener) => {
                self.active_of(&target.lease.id).borrow_mut().insert(forward.device_port, listener);
            }
            Err(error) => self.deps.logger.warn(&format!(
                "[devices] the forward of port {} to {} could not be made again: {}",
                forward.device_port,
                target.host_label,
                error.message()
            )),
        }
    }

    /// Listen (when the device's machine is not the project's) and point the device at it; answers the listener.
    async fn apply(&self, target: &DeviceForwardTarget, forward: DevicePortForward) -> rt::Result<Option<Rc<dyn DeviceListener>>> {
        let DevicePortForward { device_port, target_port, .. } = forward;
        let host = &target.host_label;
        let Some(link) = &self.deps.link else {
            return Err(unavailable("Port forwards need the Ephemeral AI VMs plugin, which is unavailable right now."));
        };
        let Some(machine) = &target.machine else { return Err(invalid(format!("{host} takes no port forwards."))) };
        let project = link.project_machine(&target.lease.thread_id);
        let android = target.lease.platform == "android";
        let needs_listener = !same_machine(machine, &project) || (!android && device_port != target_port);
        let mut listener: Option<Rc<dyn DeviceListener>> = None;
        if needs_listener {
            let connecting = link.clone();
            let upstream: DeviceUpstream = Rc::new(move || {
                let (link, project) = (connecting.clone(), project.clone());
                Box::pin(async move { link.connect(&project, net::port(target_port)?).await })
            });
            let made = async { link.listen(machine, net::port(device_port)?, upstream, DeviceListenOptions { exact: !android }).await };
            match made.await {
                Ok(made) => listener = Some(made),
                Err(error) => return Err(unavailable(format!("Port {device_port} could not be opened on {host}: {}.", error.message()))),
            }
        }
        if android {
            let Some(device_id) = &target.lease.device_id else {
                close_quietly(listener).await;
                return Err(unavailable("The device has not started yet."));
            };
            let to = listener.as_ref().map_or(target_port, |listener| listener.port().into());
            let args = ["-s", device_id, "reverse", &format!("tcp:{device_port}"), &format!("tcp:{to}")].map(str::to_owned);
            let result = (target.adb)(args.into()).await;
            let result = result.unwrap_or_else(|error| DeviceCommandResult { exit_code: -1, stdout: String::new(), stderr: error.message().to_owned() });
            if result.exit_code != 0 {
                close_quietly(listener).await;
                let output = if result.stderr.is_empty() { &result.stdout } else { &result.stderr };
                let last = rt::re!(r"\r?\n").split(rt::str16::trim(output)).pop().unwrap_or_default();
                let why = if last.is_empty() { format!("exit {}", result.exit_code) } else { last.to_owned() };
                return Err(unavailable(format!("adb reverse for port {device_port} failed on {host}: {why}.")));
            }
        }
        Ok(listener)
    }

    async fn close_one(&self, target: &DeviceForwardTarget, device_port: i64, unreverse: bool) {
        let forwards = self.active.borrow().get(&target.lease.id).cloned();
        let listener = forwards.and_then(|forwards| forwards.borrow_mut().shift_remove(&device_port));
        close_quietly(listener.flatten()).await;
        if let (true, "android", Some(device_id)) = (unreverse, target.lease.platform.as_str(), &target.lease.device_id) {
            let args = ["-s", device_id, "reverse", "--remove", &format!("tcp:{device_port}")].map(str::to_owned);
            (target.adb)(args.into()).await.ok();
        }
    }

    fn active_of(&self, lease_id: &str) -> ActiveForwards {
        self.active.borrow_mut().entry(lease_id.to_owned()).or_default().clone()
    }

    fn set_wanted(&self, lease_id: &str, forwards: Vec<DevicePortForward>) {
        if forwards.is_empty() {
            self.wanted.borrow_mut().shift_remove(lease_id);
        } else {
            self.wanted.borrow_mut().insert(lease_id.to_owned(), forwards);
        }
        (self.deps.changed)(lease_id, &self.list(lease_id));
    }

    /// Runs `run` once every change queued before it for the lease ended.
    fn serial<T: Clone + 'static>(self: &Rc<Self>, lease_id: &str, run: impl Future<Output = T> + 'static) -> Promise<T> {
        let before = self.queues.borrow().get(lease_id).cloned();
        let result = rt::spawn(async move {
            match before {
                Some(before) => before.await,
                None => rt::promise::tick().await,
            }
            run.await
        });
        let ended = result.clone();
        let tail = rt::spawn(async move {
            ended.await;
        });
        self.queues.borrow_mut().insert(lease_id.to_owned(), tail.clone());
        let (this, id) = (self.clone(), lease_id.to_owned());
        rt::spawn(async move {
            tail.clone().await;
            let mut queues = this.queues.borrow_mut();
            if queues.get(&id).is_some_and(|last| last.ptr_eq(&tail)) {
                queues.shift_remove(&id);
            }
        })
        .detach();
        result
    }
}

/// Whether Metro (or Expo's dev server) answers on the stream `open` gives: its `/status` reads `packager-status:running`.
pub async fn metro_running<F>(open: F) -> bool
where
    F: Future<Output = rt::Result<Duplex>> + 'static,
{
    const RUNNING: &[u8] = b"packager-status:running";
    let Some(Ok(stream)) = rt::time::timeout(METRO_PROBE_MS, rt::spawn(open)).await else { return false };
    let answer = Deferred::new();
    let finish = {
        let (answer, stream) = (answer.clone(), stream.downgrade());
        move |running: bool| {
            if let Some(stream) = stream.upgrade() {
                stream.destroy();
            }
            answer.resolve(running);
        }
    };
    let timer = set_timeout(METRO_PROBE_MS, {
        let finish = finish.clone();
        move || finish(false)
    })
    .unref();
    let text: Rc<RefCell<Vec<u8>>> = Rc::default();
    let running = |text: &[u8]| text.windows(RUNNING.len()).any(|part| part == RUNNING);
    stream.on_data({
        let (finish, text) = (finish.clone(), text.clone());
        move |chunk| {
            text.borrow_mut().extend_from_slice(chunk);
            let (found, length) = (running(&text.borrow()), text.borrow().len());
            if found {
                finish(true);
            } else if length > 16_384 {
                finish(false);
            }
        }
    });
    stream.once_end({
        let finish = finish.clone();
        move || {
            let found = running(&text.borrow());
            finish(found);
        }
    });
    stream.once_error(move |_| finish(false));
    stream.write("GET /status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let found = answer.promise().await;
    timer.clear();
    found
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
    Rc::new(BoxWiringLink { input })
}

/// The production link.
struct BoxWiringLink {
    input: DeviceForwardLinkInput,
}
impl BoxWiringLink {
    fn wiring(&self) -> rt::Result<DeviceForwardBoxes> {
        (self.input.boxes)().ok_or_else(|| Error::new("Ephemeral AI VMs is unavailable"))
    }
}
#[async_trait(?Send)]
impl DeviceForwardLink for BoxWiringLink {
    fn project_machine(&self, thread_id: &str) -> DeviceMachine {
        let project = (self.input.thread_project)(thread_id).filter(|project| !project.is_empty());
        let (Some(project), Some(boxes)) = (project, (self.input.boxes)()) else { return DeviceMachine::Host };
        match boxes.registry.locate(&project) {
            ProjectLocation::Box { box_id, .. } => DeviceMachine::Box { box_id },
            ProjectLocation::Host => DeviceMachine::Host,
        }
    }
    async fn connect(&self, machine: &DeviceMachine, port: u16) -> rt::Result<Duplex> {
        let DeviceMachine::Box { box_id } = machine else { return connect_loopback(port).await };
        let connection = self.wiring()?.hub.get(box_id).filter(|connection| connection.connected());
        let Some(connection) = connection else { return Err(Error::new("the project's box is not connected")) };
        connection.open_tcp(port, None).await
    }
    async fn listen(&self, machine: &DeviceMachine, port: u16, upstream: DeviceUpstream, options: DeviceListenOptions) -> rt::Result<Rc<dyn DeviceListener>> {
        let DeviceMachine::Box { box_id } = machine else { return listen_loopback(port, upstream, options).await };
        let bind = ProjectBoxForwardOptions { bind: Some(ProjectBoxForwardBind::Box), exact_port: options.exact };
        let forward = self.wiring()?.project_forwards.open(box_id, port, upstream, bind).await?;
        Ok(Rc::new(BoxListener { forward }))
    }
}

/// A listener on a box's loopback, in the box's forward list.
struct BoxListener {
    forward: Rc<dyn ProjectBoxForward>,
}
#[async_trait(?Send)]
impl DeviceListener for BoxListener {
    fn port(&self) -> u16 {
        self.forward.box_port()
    }
    async fn alive(&self) -> rt::Result<bool> {
        Ok(self.forward.alive().await)
    }
    async fn close(&self) -> rt::Result<()> {
        self.forward.close().await
    }
}

async fn connect_loopback(port: u16) -> rt::Result<Duplex> {
    let options = ConnectOptions { host: Some("127.0.0.1".into()), port, allow_half_open: true, ..Default::default() };
    Ok(net::connected(options).await?.as_duplex().clone())
}

/// A listener on this host's 127.0.0.1.
struct LoopbackListener {
    server: Server,
    sockets: Rc<RefCell<Vec<Socket>>>,
    port: u16,
    open: Cell<bool>,
}
#[async_trait(?Send)]
impl DeviceListener for LoopbackListener {
    fn port(&self) -> u16 {
        self.port
    }
    async fn alive(&self) -> rt::Result<bool> {
        Ok(self.open.get())
    }
    async fn close(&self) -> rt::Result<()> {
        if !self.open.replace(false) {
            return Ok(());
        }
        let sockets = self.sockets.borrow().clone();
        for socket in sockets {
            socket.destroy();
        }
        self.server.close().await.ok();
        Ok(())
    }
}

/// `port` when free; another one unless `exact`.
async fn listen_loopback(port: u16, upstream: DeviceUpstream, options: DeviceListenOptions) -> rt::Result<Rc<dyn DeviceListener>> {
    let sockets: Rc<RefCell<Vec<Socket>>> = Rc::default();
    let accepted = sockets.clone();
    let server = create_server(ServerOptions { allow_half_open: true, ..Default::default() }, move |client| {
        accepted.borrow_mut().push(client.clone());
        let (accepted, closed) = (accepted.clone(), client.downgrade());
        client.once_close(move || {
            let Some(closed) = closed.upgrade() else { return };
            let gone = {
                let mut sockets = accepted.borrow_mut();
                sockets.iter().position(|socket| socket.ptr_eq(&closed)).map(|at| sockets.remove(at))
            };
            drop(gone);
        });
        // A reset, also before the upstream opened: `close` follows and does the rest.
        client.on_error(|_| {});
        client.pause();
        let client = client.clone();
        let opening = upstream();
        rt::spawn(async move {
            let Ok(stream) = opening.await else { return client.destroy() };
            if client.destroyed() {
                return stream.destroy();
            }
            client.pipe(&stream).pipe(client.as_duplex());
            client.resume();
            let failing = client.clone();
            stream.on_error(move |_| failing.destroy());
            let closing = stream.clone();
            client.once_close(move || closing.destroy());
            stream.once_close(move || client.end());
        })
        .detach();
    });
    if let Err(error) = server.listen((port, "127.0.0.1")).await {
        if options.exact {
            return Err(error);
        }
        server.listen((0, "127.0.0.1")).await?;
    }
    let port = server.port();
    Ok(Rc::new(LoopbackListener { server, sockets, port, open: Cell::new(true) }))
}

#[cfg(test)]
#[path = "forwards_test.rs"]
mod forwards_test;
