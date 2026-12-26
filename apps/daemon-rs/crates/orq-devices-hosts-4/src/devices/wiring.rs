//! Port of apps/daemon/src/devices/wiring.ts: devices in the running daemon (devices spec §2 goal 1). The device service exists only while
//! the "Device simulators" plugin is on. This module follows the plugin switch, building the service (its stores, the host factories, the
//! action executor) when it turns on, and when it turns off releasing every lease (nothing of the plugin keeps running) and dropping the
//! service, and gives the daemon's entry what it wires:
//!
//! 1. [`create_daemon_devices`], once the plugins, the box wiring and the agent chat exist.
//! 2. `start()`, after `plugins.start()`: follows the plugin from then on.
//! 3. Routes, per transport: `register_routes(app)` and `register_ws_routes(instance, …)`.
//! 4. `chat_closed(id)`: a chat tab closed, so its leases end.
//! 5. `tools_available()` / `on_tools_change`: the session-tools manifest advertises the `devices` toolset while it is true.
//! 6. `stop()` at shutdown: the service stops (devices keep running; a restart reattaches).
use super::hub_proxy::HubProxy;
use super::ws_routes::AuthorizeDeviceSocket;
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{PluginId, PluginsResponse};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_service_2::boxes::service::BoxService;
use orq_boxes_temporary_1::boxes::temporary::project_forwards::ProjectBoxForwardOpener;
use orq_devices_1::devices::host::DeviceHostFactory;
use orq_devices_2::devices::actions::DeviceActionExecutor;
use orq_devices_2::devices::toolchain::{DeviceToolchain, LocalDeviceToolchain};
use orq_devices_3::devices::machine_access::DeviceMachineAccess;
use orq_devices_3::devices::service::DeviceService;
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_root_3::broadcaster::EventPublisher;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::{Env, Promise};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// `Pick<PluginsService, "isEnabled" | "events">`.
pub trait DaemonDevicesPlugins {
    /// [`PluginsService::is_enabled`].
    fn is_enabled(&self, id: PluginId) -> bool;
    /// `events.on("changed", listener)`; `off()` on the answer is `events.off`.
    fn on_changed(&self, listener: Rc<dyn Fn(&PluginsResponse)>) -> Subscription;
}
impl DaemonDevicesPlugins for PluginsService {
    fn is_enabled(&self, id: PluginId) -> bool {
        PluginsService::is_enabled(self, id)
    }
    fn on_changed(&self, listener: Rc<dyn Fn(&PluginsResponse)>) -> Subscription {
        self.events.on(move |response| listener(response))
    }
}

/// `Pick<DaemonBoxes, "service" | "registry" | "hub"> & Partial<Pick<DaemonBoxes, "projectForwards">>`:
/// `DaemonDevicesBoxes::from(&*daemon_boxes)`.
#[derive(Clone)]
pub struct DaemonDevicesBoxes {
    pub service: Rc<BoxService>,
    pub registry: Rc<dyn BoxRegistry>,
    pub hub: Rc<dyn BoxHub>,
    pub project_forwards: Option<Rc<dyn ProjectBoxForwardOpener>>,
}
impl From<&DaemonBoxes> for DaemonDevicesBoxes {
    fn from(boxes: &DaemonBoxes) -> Self {
        Self {
            service: boxes.service.clone(),
            registry: boxes.registry.clone(),
            hub: boxes.hub.clone(),
            project_forwards: Some(boxes.project_forwards.clone()),
        }
    }
}

/// Makes the host factories ([`DaemonDevicesDeps::factories`]).
pub type MakeDeviceHostFactories = Rc<dyn Fn(Rc<dyn DeviceToolchain>) -> Vec<Rc<dyn DeviceHostFactory>>>;

/// What [`create_daemon_devices`] needs.
#[derive(Clone)]
pub struct DaemonDevicesDeps {
    /// The appdir base.
    pub base_dir: String,
    pub env: Env,
    pub plugins: Rc<dyn DaemonDevicesPlugins>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// The Ephemeral AI VMs wiring (Mac device hosts are boxes; device port forwards use its forward lists); `None` while unavailable.
    pub boxes: Rc<dyn Fn() -> Option<DaemonDevicesBoxes>>,
    /// A chat's tab title (the agent chat's tab records).
    pub thread_title: Rc<dyn Fn(&str) -> Option<String>>,
    /// A chat's project root.
    pub thread_project: Rc<dyn Fn(&str) -> Option<String>>,
    pub thread_exists: Rc<dyn Fn(&str) -> bool>,
    /// The machines registry: hosts on Hidden machines or with "Device simulators" off are never prepared, listed or placed on. Read when
    /// the plugin turns on; absent or answering `None`: the boxes' own "Use for device simulators" decides.
    pub machine_access: Option<Rc<dyn Fn() -> Option<Rc<dyn DeviceMachineAccess>>>>,
    pub logger: Rc<dyn Logger>,
    /// Tests: the host factories instead of the real ones.
    pub factories: Option<MakeDeviceHostFactories>,
    /// Tests: the action executor instead of the real one.
    pub actions: Option<Rc<dyn DeviceActionExecutor>>,
    /// Tests: `Some(false)`, no idle timer.
    pub idle_timer: Option<bool>,
}

/// Devices in the running daemon.
#[async_trait(?Send)]
pub trait DaemonDevices {
    /// The running service, or `None` while the plugin is off.
    fn service(&self) -> Option<Rc<DeviceService>>;
    /// Follow the plugin from now on (after `plugins.start()`).
    async fn start(&self);
    /// Shutdown: stop following the plugin and stop the service (devices keep running).
    async fn stop(&self);
    /// A chat tab closed: its leases end (a lease of a chat closed while the plugin was off ends at the next start).
    fn chat_closed(&self, thread_id: &str);
    /// Whether the `devices` toolset is advertised now.
    fn tools_available(&self) -> bool;
    /// The toolset's availability may have changed. `off()` on the answer unsubscribes.
    fn on_tools_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
    /// Resolves once a pending plugin switch has been applied (tests, and routes that must see it).
    fn settled(&self) -> Promise<()>;
    /// `register_device_http_routes` over the service there is per request.
    fn register_routes(&self, app: &Fastify);
    /// `register_device_ws_routes` over the service there is per connection.
    async fn register_ws_routes(&self, app: &Fastify, authorize: AuthorizeDeviceSocket) -> rt::Result<()>;
}

/// Devices for this daemon. Nothing runs before `start`.
pub fn create_daemon_devices(deps: DaemonDevicesDeps) -> Rc<dyn DaemonDevices> {
    todo!()
}

struct RealDaemonDevices {
    this: Weak<Self>,
    deps: DaemonDevicesDeps,
    toolchain: Rc<dyn LocalDeviceToolchain>,
    actions: Rc<dyn DeviceActionExecutor>,
    hub_proxy: Rc<dyn HubProxy>,
    tools: Emitter<()>,
    service: RefCell<Option<Rc<DeviceService>>>,
    /// The service's `events` listener.
    tools_listener: RefCell<Option<Subscription>>,
    stopped: Cell<bool>,
    /// The plugins' listener, while following.
    following: RefCell<Option<Subscription>>,
    /// Plugin switches apply one at a time, in order.
    queue: RefCell<Promise<()>>,
}
#[async_trait(?Send)]
impl DaemonDevices for RealDaemonDevices {
    fn service(&self) -> Option<Rc<DeviceService>> {
        self.service.borrow().clone()
    }
    async fn start(&self) {
        todo!()
    }
    async fn stop(&self) {
        todo!()
    }
    fn chat_closed(&self, thread_id: &str) {
        todo!()
    }
    fn tools_available(&self) -> bool {
        self.service().is_some_and(|service| service.tools_available())
    }
    fn on_tools_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.tools.on(move |()| listener())
    }
    fn settled(&self) -> Promise<()> {
        self.queue.borrow().clone()
    }
    fn register_routes(&self, app: &Fastify) {
        todo!()
    }
    async fn register_ws_routes(&self, app: &Fastify, authorize: AuthorizeDeviceSocket) -> rt::Result<()> {
        todo!()
    }
}
