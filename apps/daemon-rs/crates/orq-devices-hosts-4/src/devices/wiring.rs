//! Port of apps/daemon/src/devices/wiring.ts: devices in the running daemon. The device service exists only while
//! the "Device simulators" plugin is on. This module follows the plugin switch, building the service (its stores, the host factories, the
//! action executor) when it turns on, and when it turns off releasing every lease (nothing of the plugin keeps running) and dropping the
//! service, and gives the daemon's entry what it wires:
//!
//! 1. [`create_daemon_devices`], once the plugins, the box wiring and the agent chat exist.
//! 2. `start()`, after `plugins.start()`: follows the plugin from then on.
//! 3. Routes, per transport: `register_routes(app)` and `register_ws_routes(instance, …)`.
//! 4. `chat_closed(id)`: a chat tab closed, so its leases end and its kept screenshots go (also while the plugin is off).
//! 5. `tools_available()` / `on_tools_change`: the session-tools manifest advertises the `devices` toolset while it is true.
//! 6. `stop()` at shutdown: the service stops (devices keep running; a restart reattaches).
use super::hosts::vphone::factory::{VphoneHostBoxes, VphoneHostFactoryDeps, create_vphone_host_factory};
use super::http_routes::{DeviceHttpRoutesDeps, register_device_http_routes};
use super::hub_proxy::{HubProxy, HubProxyDeps, create_hub_proxy};
use super::ws_routes::{AuthorizeDeviceSocket, DeviceWsDeps, register_device_ws_routes};
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{DEVICES_CHANNEL, DeviceLeaseCloseReason, DevicesEventType, PluginId, PluginsResponse};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_github_1::boxes::github::device_cache::BlacksmithOs;
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_providers_2::boxes::providers::blacksmith::{DeviceCacheWarmRequest, DeviceCacheWarmState};
use orq_boxes_service_2::boxes::service::BoxService;
use orq_boxes_temporary_1::boxes::temporary::project_forwards::ProjectBoxForwardOpener;
use orq_config_3::config_pkg::{device_leases_path, device_pool_path, device_screenshots_dir, devices_dir, devices_settings_path};
use orq_devices_1::devices::host::DeviceHostFactory;
use orq_devices_1::devices::pool_actor::{DeviceCacheDispatched, DeviceCacheOs, DeviceCacheRunState, DeviceCacheRunStatus, DeviceCacheWarmer, PoolSpend};
use orq_devices_1::devices::store::{DeviceLeaseStore, DevicePoolStore, DevicePoolStoreOptions, DeviceSettingsStore, DeviceStoreOptions};
use orq_devices_2::devices::actions::{DeviceActionExecutor, DeviceActionExecutorDeps, create_device_action_executor};
use orq_devices_2::devices::agent_device::{AgentDeviceDeps, create_agent_device_client};
use orq_devices_2::devices::toolchain::{DeviceToolchain, DeviceToolchainDeps, LocalDeviceToolchain, create_device_toolchain};
use orq_devices_3::devices::forwards::{DeviceForwardBoxes, DeviceForwardLinkInput, create_device_forward_link};
use orq_devices_3::devices::machine_access::DeviceMachineAccess;
use orq_devices_3::devices::screenshots::DeviceScreenshots;
use orq_devices_3::devices::service::{DeviceService, DeviceServiceDeps, DeviceServiceStopOptions};
use orq_devices_hosts_1::devices::hosts::r#box::rental::device_host_spend;
use orq_devices_hosts_1::devices::hosts::local_android::{LocalAndroidHostDeps, create_local_android_host_factory};
use orq_devices_hosts_2::devices::direct::machine_gate::DirectStreamActivity;
use orq_devices_hosts_3::devices::hosts::box_host::{BoxHostBoxes, BoxHostDeps, create_box_host_factory};
use orq_html_preview_1::plugins::plugins_service::PluginsService;
use orq_root_3::broadcaster::EventPublisher;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions};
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

/// The box service's device-cache runs, while the box wiring is there.
struct BoxCacheWarmer(Rc<BoxService>);
#[async_trait(?Send)]
impl DeviceCacheWarmer for BoxCacheWarmer {
    async fn dispatch(&self, os: DeviceCacheOs) -> rt::Result<DeviceCacheDispatched> {
        let os = match os {
            DeviceCacheOs::Linux => BlacksmithOs::Linux,
            DeviceCacheOs::Macos => BlacksmithOs::Macos,
        };
        let run = self.0.dispatch_device_cache_warm(&DeviceCacheWarmRequest { os }).await?;
        Ok(DeviceCacheDispatched { run_id: run.run_id, html_url: run.html_url })
    }
    async fn status(&self, run_id: &str) -> rt::Result<DeviceCacheRunStatus> {
        let status = self.0.device_cache_warm_status(run_id).await?;
        let state = match status.state {
            DeviceCacheWarmState::Queued => DeviceCacheRunState::Queued,
            DeviceCacheWarmState::Running => DeviceCacheRunState::Running,
            DeviceCacheWarmState::Completed => DeviceCacheRunState::Completed,
            DeviceCacheWarmState::Gone => DeviceCacheRunState::Gone,
        };
        Ok(DeviceCacheRunStatus { state, conclusion: status.conclusion, html_url: status.html_url })
    }
}

/// Own machines' stream gates: streams on direct routes count as viewers, their input switches control.
struct HubDirectActivity(Rc<dyn HubProxy>);
impl DirectStreamActivity for HubDirectActivity {
    fn viewers(&self, host_id: &str, device: &str, count: i64) {
        self.0.direct_viewers(host_id, device, count);
    }
    fn input(&self, host_id: &str, device: &str) {
        self.0.direct_input(host_id, device);
    }
}

/// Devices for this daemon. Nothing runs before `start`.
pub fn create_daemon_devices(deps: DaemonDevicesDeps) -> Rc<dyn DaemonDevices> {
    let logger = deps.logger.clone();
    let toolchain = create_device_toolchain(DeviceToolchainDeps::new(deps.base_dir.clone(), deps.env.clone()));
    let agent_device = create_agent_device_client(AgentDeviceDeps { toolchain: toolchain.clone(), env: deps.env.clone() });
    let actions = deps
        .actions
        .clone()
        .unwrap_or_else(|| create_device_action_executor(DeviceActionExecutorDeps { agent_device, logger: logger.clone() }));
    Rc::new_cyclic(|this: &Weak<RealDaemonDevices>| {
        let service = {
            let this = this.clone();
            move || this.upgrade().and_then(|devices| devices.service())
        };
        let (leased, input, active, changed) = (service.clone(), service.clone(), service.clone(), service);
        let hub_proxy = create_hub_proxy(HubProxyDeps {
            lease_on_device: Rc::new(move |host_id, device| leased()?.lease_on_device(host_id, device).map(|lease| lease.id)),
            user_input: Rc::new(move |host_id, device| {
                if let Some(service) = input() {
                    service.user_input(host_id, device);
                }
            }),
            viewer_active: Rc::new(move |lease_id| {
                if let Some(service) = active() {
                    service.viewer_active(lease_id);
                }
            }),
            viewers_changed: Some(Rc::new(move |host_id, device, count| {
                if let Some(service) = changed() {
                    service.stream_viewers(host_id, device, count);
                }
            })),
            logger,
        });
        let screenshots = DeviceScreenshots::new(device_screenshots_dir(&deps.base_dir), Some(deps.logger.clone()));
        RealDaemonDevices {
            this: this.clone(),
            deps,
            toolchain,
            actions,
            hub_proxy,
            tools: Emitter::new(),
            screenshots,
            service: RefCell::default(),
            tools_listener: RefCell::default(),
            stopped: Cell::new(false),
            following: RefCell::default(),
            queue: RefCell::new(Promise::resolved(())),
        }
    })
}

struct RealDaemonDevices {
    this: Weak<Self>,
    deps: DaemonDevicesDeps,
    toolchain: Rc<dyn LocalDeviceToolchain>,
    actions: Rc<dyn DeviceActionExecutor>,
    hub_proxy: Rc<dyn HubProxy>,
    tools: Emitter<()>,
    /// Shared by every service built here, and there while the plugin is off: a chat may close then.
    screenshots: Rc<DeviceScreenshots>,
    service: RefCell<Option<Rc<DeviceService>>>,
    /// The service's `events` listener.
    tools_listener: RefCell<Option<Subscription>>,
    stopped: Cell<bool>,
    /// The plugins' listener, while following.
    following: RefCell<Option<Subscription>>,
    /// Plugin switches apply one at a time, in order.
    queue: RefCell<Promise<()>>,
}
impl RealDaemonDevices {
    fn notify_tools(&self) {
        self.tools.emit(&());
    }

    /// `() => service`, for the routes.
    fn running(&self) -> Rc<dyn Fn() -> Option<Rc<DeviceService>>> {
        let this = self.this.clone();
        Rc::new(move || this.upgrade().and_then(|devices| devices.service()))
    }

    fn proxy(&self) -> Rc<dyn Fn() -> Rc<dyn HubProxy>> {
        let hub_proxy = self.hub_proxy.clone();
        Rc::new(move || hub_proxy.clone())
    }

    fn factories(&self, machine_access: Option<&Rc<dyn DeviceMachineAccess>>) -> Vec<Rc<dyn DeviceHostFactory>> {
        let deps = &self.deps;
        if let Some(factories) = &deps.factories {
            return factories(self.toolchain.clone());
        }
        let (box_host_boxes, vphone_boxes) = (deps.boxes.clone(), deps.boxes.clone());
        let box_host_boxes =
            Rc::new(move || box_host_boxes().map(|boxes| BoxHostBoxes { service: boxes.service, registry: boxes.registry, hub: boxes.hub }));
        let mut box_host = BoxHostDeps::new(deps.base_dir.clone(), box_host_boxes, self.toolchain.clone(), deps.logger.clone());
        box_host.machine_access = machine_access.cloned();
        box_host.direct_activity = Some(Rc::new(HubDirectActivity(self.hub_proxy.clone())));
        vec![
            create_local_android_host_factory(LocalAndroidHostDeps::new(self.toolchain.clone(), deps.logger.clone())),
            create_box_host_factory(box_host),
            create_vphone_host_factory(VphoneHostFactoryDeps {
                app_dir: deps.base_dir.clone(),
                boxes: Rc::new(move || vphone_boxes().map(|boxes| VphoneHostBoxes { registry: boxes.registry, hub: boxes.hub })),
                logger: deps.logger.clone(),
                machine_access: machine_access.cloned(),
            }),
        ]
    }

    fn build(&self) -> (Rc<DeviceService>, Subscription) {
        let deps = &self.deps;
        let machine_access = deps.machine_access.as_ref().and_then(|machine_access| machine_access());
        let store = |file: String| DeviceStoreOptions { file, logger: Some(deps.logger.clone()) };
        let broadcaster = deps.broadcaster.clone();
        let mut service = DeviceServiceDeps::new(
            DeviceSettingsStore::new(store(devices_settings_path(&deps.base_dir))),
            DeviceLeaseStore::new(store(device_leases_path(&deps.base_dir))),
            self.factories(machine_access.as_ref()),
            self.actions.clone(),
            self.screenshots.clone(),
            Rc::new(move |r#type: DevicesEventType, payload| broadcaster.publish(DEVICES_CHANNEL, r#type.as_str(), payload)),
        );
        service.pool_store = Some(DevicePoolStore::new(DevicePoolStoreOptions {
            file: Some(device_pool_path(&deps.base_dir)),
            logger: Some(deps.logger.clone()),
        }));
        service.thread_title = Some(deps.thread_title.clone());
        service.thread_project = Some(deps.thread_project.clone());
        service.thread_exists = Some(deps.thread_exists.clone());
        service.machine_access = machine_access;
        let boxes = deps.boxes.clone();
        service.forward_link = Some(create_device_forward_link(DeviceForwardLinkInput {
            boxes: Rc::new(move || {
                let boxes = boxes()?;
                Some(DeviceForwardBoxes { registry: boxes.registry, hub: boxes.hub, project_forwards: boxes.project_forwards? })
            }),
            thread_project: deps.thread_project.clone(),
        }));
        let boxes = deps.boxes.clone();
        service.cache_warmer = Some(Rc::new(move || Some(Rc::new(BoxCacheWarmer(boxes()?.service)) as _)));
        // The box records: the same spend the box host factory's approval reads.
        let boxes = deps.boxes.clone();
        service.pool_spend = Some(Rc::new(move || {
            let records = boxes().map(|boxes| boxes.registry.list()).unwrap_or_default();
            let spend = device_host_spend(&records, rt::time::now_ms());
            PoolSpend { today_usd: spend.today_usd, month_usd: spend.month_usd, committed_usd: Some(spend.committed_usd) }
        }));
        service.logger = Some(deps.logger.clone());
        service.idle_timer = deps.idle_timer.filter(|on| !on);
        let built = DeviceService::new(service);
        let this = self.this.clone();
        let listener = built.events.on(move |()| {
            if let Some(this) = this.upgrade() {
                this.notify_tools();
            }
        });
        (built, listener)
    }

    async fn turn_on(&self) {
        if self.service.borrow().is_some() || self.stopped.get() {
            return;
        }
        _ = fs::mkdir(&devices_dir(&self.deps.base_dir), MkdirOptions { recursive: true, mode: 0o700 }).await;
        let (next, listener) = self.build();
        if let Err(error) = next.start().await {
            self.deps.logger.error(&format!("[devices] the device service failed to start {}", error.message()));
            _ = next.stop(DeviceServiceStopOptions::default()).await;
            return;
        }
        if self.stopped.get() {
            _ = next.stop(DeviceServiceStopOptions::default()).await;
            return;
        }
        *self.service.borrow_mut() = Some(next);
        *self.tools_listener.borrow_mut() = Some(listener);
        self.notify_tools();
    }

    /// Off: nothing of the plugin keeps running: every lease ends (its device is turned off), then the service stops.
    async fn turn_off(&self) {
        let Some(current) = self.service.take() else { return };
        let listener = self.tools_listener.take();
        self.notify_tools();
        current.release_all(DeviceLeaseCloseReason::PluginOff).await;
        // Boots in flight finish or abort first; then every device, hub and helper stops.
        _ = current.stop(DeviceServiceStopOptions { teardown: true }).await;
        if let Some(listener) = listener {
            listener.off();
        }
    }

    fn follow(&self, enabled: bool) -> Promise<()> {
        let (this, before) = (self.this.clone(), self.queue.borrow().clone());
        let next = rt::spawn(async move {
            before.await;
            // A switch never starts inside the event that asked for it.
            rt::promise::tick().await;
            let Some(this) = this.upgrade() else { return };
            if enabled {
                this.turn_on().await;
            } else {
                this.turn_off().await;
            }
        });
        *self.queue.borrow_mut() = next.clone();
        next
    }
}
#[async_trait(?Send)]
impl DaemonDevices for RealDaemonDevices {
    fn service(&self) -> Option<Rc<DeviceService>> {
        self.service.borrow().clone()
    }
    async fn start(&self) {
        if self.following.borrow().is_some() || self.stopped.get() {
            return;
        }
        let this = self.this.clone();
        let listener = self.deps.plugins.on_changed(Rc::new(move |response| {
            let Some(this) = this.upgrade().filter(|this| !this.stopped.get()) else { return };
            this.follow(response.plugins.iter().any(|plugin| plugin.id == PluginId::Devices && plugin.enabled)).detach();
        }));
        *self.following.borrow_mut() = Some(listener);
        self.follow(self.deps.plugins.is_enabled(PluginId::Devices)).await;
    }
    async fn stop(&self) {
        self.stopped.set(true);
        let listener = self.following.take();
        if let Some(listener) = listener {
            listener.off();
        }
        self.settled().await;
        let current = self.service.take();
        let listener = self.tools_listener.take();
        if let Some(current) = current {
            if let Err(error) = current.stop(DeviceServiceStopOptions::default()).await {
                self.deps.logger.warn(&format!("[devices] the device service failed to stop {}", error.message()));
            }
            if let Some(listener) = listener {
                listener.off();
            }
        }
    }
    fn chat_closed(&self, thread_id: &str) {
        let (current, screenshots, thread_id) = (self.service(), self.screenshots.clone(), thread_id.to_owned());
        rt::spawn(async move {
            match current {
                Some(current) => current.release_thread(&thread_id).await,
                None => screenshots.forget_thread(&thread_id).await,
            }
        })
        .detach();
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
        let deps = DeviceHttpRoutesDeps { devices: self.running(), hub_proxy: self.proxy(), logger: Some(self.deps.logger.clone()) };
        register_device_http_routes(app, deps);
    }
    async fn register_ws_routes(&self, app: &Fastify, authorize: AuthorizeDeviceSocket) -> rt::Result<()> {
        register_device_ws_routes(app, DeviceWsDeps { authorize, devices: self.running(), hub_proxy: self.proxy() }).await
    }
}

#[cfg(test)]
#[path = "wiring_test.rs"]
mod wiring_test;
