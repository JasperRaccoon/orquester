//! Port of apps/daemon/src/devices/hosts/box-host.ts: box device hosts (devices spec §6.3), Macs running iOS simulators, reached through
//! the box service (`BoxConnection`; no SSH). Two kinds:
//!
//! - **Rented** (`kind: "box"`): a box with purpose `device-host` (`thread_id: None`) the factory rents in `provision` from Settings →
//!   Devices (provider, size, lifetime). The box's `devices` setup step runs this factory's preparer
//!   ([`BoxHostService::set_device_host_preparer`]): the box is ready only once the host is. Near its time limit a rented host drains (no
//!   new lease; the pool destroys it once empty); a failed one with no lease is destroyed at once. Idle teardown is the pool's alone
//!   (`pool_actor.rs`, `pool.idleTeardownMinutes`).
//! - **Your own Mac** (`kind: "byo"`): a bring-your-own machine the owner uses for device simulators: its machine's policy in the machines
//!   registry (visible, "Device simulators" on; `machine_access.rs`), or without the registry the box's "Use for device simulators"
//!   (`BoxSummary.deviceHost`). Prepared when it connects; never destroyed: idle for `pool.idleTeardownMinutes`, its helpers (hub,
//!   agent-device daemon) stop, and start again with the next lease. A machine whose policy turns devices off (Hidden, or the switch off)
//!   loses its host at once, and everything of devices running on it stops.
//!
//! `start` adds a host for every such box already recorded (a restart reattaches: the hub and the agent-device daemon keep running in the
//! box and are found again). A box whose link drops makes its host `unreachable` (the service suspends its leases); a destroyed box removes
//! its host (its leases are lost).
//!
//! Linux boxes run Android emulators (`box/android_host.rs`): rented device-host boxes of kind `linux` (Blacksmith x64 runners;
//! `provision` for Android rents one of `pool.androidSize`, default `blacksmith-16vcpu-ubuntu-2404`, with the device caches restored) and
//! the owner's Linux machines marked for devices once their orq-agent reported a usable `/dev/kvm`.
//!
//! An owner's Apple Silicon Mac (its orq-agent reported `arm64`) is two device hosts: its iOS simulators (`box:<boxId>`) and its Android
//! emulators (`box:<boxId>:android`, arm64-v8a images under Hypervisor.framework). Each counts what the other holds (`shared_load.rs`), and
//! a change in one's devices tells the other. Rented Macs are VMs (no nested Hypervisor.framework): iOS only.
//!
//! An owner's Windows machine (paired as `windows`, or its orq-agent reported `win32`) runs Android emulators under WHPX
//! (`box/win32_android_host.rs`, `box:<boxId>`); its probe names a WHPX that is off. Its video goes through the daemon's hub proxy: it gets
//! no direct stream gate (the gate's scripts and Tailscale lookup are POSIX-only).
use super::r#box::android_host::BoxAndroidHost;
use super::r#box::win32_android_host::BoxWindowsAndroidHost;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxKind, BoxProviderId, BoxSizeOffer, BoxSummary, DeviceHostKind, DevicePlatform, DevicesSettings};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_service_1::boxes::service::lifecycle::DeviceHostPreparer;
use orq_boxes_service_2::boxes::service::{BoxService, CreateDeviceHostBoxRequest};
use orq_config_3::config_pkg::StoredBox;
use orq_devices_1::devices::errors::DeviceErrorCodeOrGeneric;
use orq_devices_1::devices::host::{
    DeviceHost, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostFactoryStopOptions, DeviceHostProvisionRequest, DeviceRentalQuote,
};
use orq_devices_2::devices::toolchain::DeviceToolchain;
use orq_devices_3::devices::machine_access::DeviceMachineAccess;
use orq_devices_hosts_2::devices::direct::machine_gate::DirectStreamActivity;
use orq_devices_hosts_2::devices::hosts::r#box::host::BoxDeviceHost;
use rt::Promise;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::events::Subscription;
use rt::fetch::FetchFn;
use rt::time::Timer;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// A provider's adapter as the factory reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxHostProvider {
    pub id: BoxProviderId,
    pub label: String,
}

/// The part of the box service the factory uses (TS picks `service` from the wiring). [`BoxService`] is one; tests bring their own.
#[async_trait(?Send)]
pub trait BoxHostService {
    /// The Ephemeral AI VMs plugin is on.
    fn enabled(&self) -> bool;
    /// `settings.adapter(id)`: fails for a provider there is not.
    fn provider(&self, id: &str) -> rt::Result<BoxHostProvider>;
    /// `settings.configured(id)`: false for a provider there is not.
    fn provider_configured(&self, id: &str) -> bool;
    /// The sizes of `settings.offers(id, kind)`.
    async fn size_offers(&self, provider: &str, kind: BoxKind) -> rt::Result<Vec<BoxSizeOffer>>;
    /// Who runs the `devices` setup step of device-host boxes; `None`: nobody.
    fn set_device_host_preparer(&self, preparer: Option<DeviceHostPreparer>);
    /// Persist a device-host box's record and start its setup in the background; resolves with its summary once the record exists.
    async fn start_device_host_box(&self, request: CreateDeviceHostBoxRequest) -> rt::Result<BoxSummary>;
    /// `message`: the destroyed box's reason line.
    async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> rt::Result<BoxSummary>;
}
#[async_trait(?Send)]
impl BoxHostService for BoxService {
    fn enabled(&self) -> bool {
        BoxService::enabled(self)
    }
    fn provider(&self, id: &str) -> rt::Result<BoxHostProvider> {
        let adapter = self.settings.adapter(id)?;
        Ok(BoxHostProvider { id: adapter.id(), label: adapter.label().to_owned() })
    }
    fn provider_configured(&self, id: &str) -> bool {
        BoxProviderId::parse(id).is_some_and(|id| self.settings.configured(id))
    }
    async fn size_offers(&self, provider: &str, kind: BoxKind) -> rt::Result<Vec<BoxSizeOffer>> {
        Ok(self.settings.offers(provider, Some(kind.as_str()), None).await?.sizes)
    }
    fn set_device_host_preparer(&self, preparer: Option<DeviceHostPreparer>) {
        BoxService::set_device_host_preparer(self, preparer);
    }
    async fn start_device_host_box(&self, request: CreateDeviceHostBoxRequest) -> rt::Result<BoxSummary> {
        BoxService::start_device_host_box(self, request).await
    }
    async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> rt::Result<BoxSummary> {
        BoxService::destroy_box(self, box_id, reason, message).await
    }
}

/// `Pick<DaemonBoxes, "service" | "registry" | "hub">`: `BoxHostBoxes::from(&*daemon_boxes)`.
#[derive(Clone)]
pub struct BoxHostBoxes {
    pub service: Rc<dyn BoxHostService>,
    /// `list`, `get` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
}
impl From<&DaemonBoxes> for BoxHostBoxes {
    fn from(boxes: &DaemonBoxes) -> Self {
        Self { service: boxes.service.clone(), registry: boxes.registry.clone(), hub: boxes.hub.clone() }
    }
}

/// What [`create_box_host_factory`] needs.
#[derive(Clone)]
pub struct BoxHostDeps {
    pub app_dir: String,
    /// The Ephemeral AI VMs wiring (the box service, its registry and hub); `None` while that plugin is unavailable.
    pub boxes: Rc<dyn Fn() -> Option<BoxHostBoxes>>,
    pub toolchain: Rc<dyn DeviceToolchain>,
    pub logger: Rc<dyn Logger>,
    /// Absent: the real one.
    pub fetch: Option<FetchFn>,
    /// The machines registry's policies (absent: the boxes' own "Use for device simulators" decides).
    pub machine_access: Option<Rc<dyn DeviceMachineAccess>>,
    /// Where own machines' stream gates report the streams open on direct routes and the input they see (the hub proxy).
    pub direct_activity: Option<Rc<dyn DirectStreamActivity>>,
}
impl BoxHostDeps {
    /// The optional parts absent.
    pub fn new(app_dir: impl Into<String>, boxes: Rc<dyn Fn() -> Option<BoxHostBoxes>>, toolchain: Rc<dyn DeviceToolchain>, logger: Rc<dyn Logger>) -> Self {
        Self { app_dir: app_dir.into(), boxes, toolchain, logger, fetch: None, machine_access: None, direct_activity: None }
    }
}

/// A box host of either platform: Macs run iOS simulators, Linux boxes with KVM and Windows machines Android emulators.
#[derive(Clone)]
enum BoxHost {
    Ios(Rc<BoxDeviceHost>),
    Android(Rc<BoxAndroidHost>),
    Windows(Rc<BoxWindowsAndroidHost>),
}

/// A device host role: rented (`Box`) or the owner's (`Byo`), and its platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceHostRole {
    pub kind: DeviceHostKind,
    pub platform: DevicePlatform,
}

/// The sweep's period (failed rented hosts, idle own Macs' helpers).
const IDLE_SWEEP_MS: i64 = 60_000;

/// What kind of device host a box record is, or `None` when it is none: rented device-host boxes (a Mac runs iOS, a Linux box Android) and
/// the owner's machines used for device simulators (their policy in `access`, else "Use for device simulators"; a Mac; a Linux machine only
/// once its orq-agent reported a usable `/dev/kvm`). A Mac's first role (iOS); [`device_hosts_of_record`] has all.
pub fn device_host_of_record(record: &StoredBox, access: Option<&dyn DeviceMachineAccess>) -> Option<DeviceHostRole> {
    device_hosts_of_record(record, access).into_iter().next()
}

/// Every device host a box record is: one for rented boxes and Linux machines, two for an owner's Apple Silicon Mac (iOS, then Android: its
/// orq-agent reported `arm64`; an Intel Mac or one not yet connected runs iOS only).
pub fn device_hosts_of_record(record: &StoredBox, access: Option<&dyn DeviceMachineAccess>) -> Vec<DeviceHostRole> {
    todo!()
}

/// The device host id of a box's `role`: `box:<boxId>`, or `box:<boxId>:android` for a Mac's Android emulators.
pub fn device_host_id_of(record: &StoredBox, role: DeviceHostRole) -> String {
    todo!()
}

/// The factory of box device hosts. Nothing runs before `start`.
pub fn create_box_host_factory(deps: BoxHostDeps) -> Rc<dyn DeviceHostFactory> {
    Rc::new_cyclic(|this| BoxHostFactory {
        this: this.clone(),
        deps,
        hosts: RefCell::default(),
        idle_since: RefCell::default(),
        loads: RefCell::default(),
        unsubscribers: RefCell::default(),
        ctx: RefCell::default(),
        sweep_timer: RefCell::default(),
        provisioning: RefCell::default(),
        rental_abort: RefCell::new(AbortController::new()),
        size_offers: RefCell::default(),
        linux_offers: RefCell::default(),
        last_settings: RefCell::default(),
    })
}

const DEVICE_ERROR_PLATFORM: DeviceErrorCodeOrGeneric = DeviceErrorCodeOrGeneric::PlatformNotReady;

struct BoxHostFactory {
    this: Weak<Self>,
    deps: BoxHostDeps,
    /// Host id → host (a Mac has two: iOS and Android).
    hosts: RefCell<IndexMap<String, BoxHost>>,
    /// Since when each host has had no lease (host id → ms).
    idle_since: RefCell<IndexMap<String, i64>>,
    /// What each host held when last looked at (host id → devices): a change tells its machine's other host.
    loads: RefCell<IndexMap<String, i64>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    ctx: RefCell<Option<Rc<dyn DeviceHostFactoryContext>>>,
    sweep_timer: RefCell<Option<Timer>>,
    /// One rental at a time per platform.
    provisioning: RefCell<IndexMap<DevicePlatform, Promise<rt::Result<Rc<dyn DeviceHost>>>>>,
    /// The shared rental's own abort (the factory stopping), never one caller's.
    rental_abort: RefCell<AbortController>,
    size_offers: RefCell<Vec<BoxSizeOffer>>,
    linux_offers: RefCell<Vec<BoxSizeOffer>>,
    /// The settings as last read (hosts read them after `stop` too, while they are disposed).
    last_settings: RefCell<Option<DevicesSettings>>,
}
#[async_trait(?Send)]
impl DeviceHostFactory for BoxHostFactory {
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Box
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Ios, DevicePlatform::Android]
    }
    async fn start(&self, ctx: Rc<dyn DeviceHostFactoryContext>) -> rt::Result<()> {
        todo!()
    }
    fn can_provision(&self) -> bool {
        true
    }
    async fn provision(&self, request: DeviceHostProvisionRequest, signal: &AbortSignal) -> rt::Result<Rc<dyn DeviceHost>> {
        todo!()
    }
    fn provision_quote(&self, platform: DevicePlatform) -> Option<DeviceRentalQuote> {
        todo!()
    }
    fn settings_changed(&self, _settings: &DevicesSettings) {
        todo!()
    }
    async fn stop(&self, options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        todo!()
    }
}
