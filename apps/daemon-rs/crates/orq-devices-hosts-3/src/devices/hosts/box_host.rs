//! Port of apps/daemon/src/devices/hosts/box-host.ts: box device hosts, Macs running iOS simulators, reached through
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
use super::r#box::android_host::{BoxAndroidHost, BoxAndroidHostDeps, BoxAndroidOs};
use super::r#box::android_host_base::BoxAndroidHostBaseDeps;
use super::r#box::win32_android_host::BoxWindowsAndroidHost;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxDestroyedReason, BoxKind, BoxProviderId, BoxSizeOffer, BoxSummary, DEFAULT_DEVICES_SETTINGS, DeviceHostKind, DeviceHostStatus, DevicePlatform,
    DevicesSettings, box_android_device_host_id, box_device_host_id,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub, BoxRegistry};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_service_1::boxes::service::lifecycle::{DeviceHostPrepareInput, DeviceHostPreparer};
use orq_boxes_service_2::boxes::service::{BoxService, CreateDeviceHostBoxRequest};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric, is_device_error};
use orq_devices_1::devices::host::{
    DeviceHost, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostFactoryStopOptions, DeviceHostProgress, DeviceHostProgressState,
    DeviceHostProvisionRequest, DeviceRentalQuote, ProgressFn,
};
use orq_devices_2::devices::toolchain::DeviceToolchain;
use orq_devices_3::devices::machine_access::{DeviceMachineAccess, byo_runs_devices, machine_id_of_box};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{android_rental_spec, box_android_root};
use orq_devices_hosts_1::devices::hosts::r#box::remote::remote_layout;
use orq_devices_hosts_1::devices::hosts::r#box::rental::{DeviceHostRentalSpec, DeviceHostSpend, device_host_spend, ios_rental_spec, rental_needs_approval};
use orq_devices_hosts_2::devices::direct::machine_gate::{DirectStreamActivity, DirectStreamGate, DirectStreamGateDeps};
use orq_devices_hosts_2::devices::hosts::r#box::android_darwin::mac_android_root;
use orq_devices_hosts_2::devices::hosts::r#box::host::{BoxDeviceHost, BoxDeviceHostDeps};
use orq_devices_hosts_2::devices::hosts::r#box::shared_load::{MachineDeviceLoad, NO_LOAD};
use orq_root_1::abortable::abortable;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::events::Subscription;
use rt::fetch::FetchFn;
use rt::time::{Timer, now_ms, set_interval};
use rt::{Deferred, Error, LocalBoxFuture, Promise};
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
/// The method all three have.
macro_rules! each {
    ($host:expr, $inner:ident => $call:expr) => {
        match $host {
            BoxHost::Ios($inner) => $call,
            BoxHost::Android($inner) => $call,
            BoxHost::Windows($inner) => $call,
        }
    };
}
impl BoxHost {
    fn device(&self) -> Rc<dyn DeviceHost> {
        each!(self, host => host.clone())
    }
    /// The same object.
    fn is(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.device(), &other.device())
    }
    fn weak(&self) -> WeakBoxHost {
        match self {
            Self::Ios(host) => WeakBoxHost::Ios(Rc::downgrade(host)),
            Self::Android(host) => WeakBoxHost::Android(Rc::downgrade(host)),
            Self::Windows(host) => WeakBoxHost::Windows(Rc::downgrade(host)),
        }
    }
    fn id(&self) -> String {
        each!(self, host => host.id().to_owned())
    }
    fn box_id(&self) -> String {
        each!(self, host => host.box_id().to_owned())
    }
    fn status(&self) -> DeviceHostStatus {
        each!(self, host => host.state().status)
    }
    fn platform(&self) -> DevicePlatform {
        if matches!(self, Self::Ios(_)) { DevicePlatform::Ios } else { DevicePlatform::Android }
    }
    fn device_load(&self) -> MachineDeviceLoad {
        each!(self, host => host.device_load())
    }
    fn sibling_changed(&self) {
        each!(self, host => host.sibling_changed());
    }
    fn link_changed(&self) {
        each!(self, host => host.link_changed());
    }
    fn is_ready(&self) -> bool {
        each!(self, host => host.is_ready())
    }
    fn prepare(&self, link: Rc<dyn BoxConnection>, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> Promise<rt::Result<()>> {
        each!(self, host => host.prepare(link, signal, on_progress))
    }
    async fn stop_helpers(&self) -> rt::Result<()> {
        each!(self, host => host.stop_helpers().await)
    }
    /// Stop everything of devices that runs there.
    async fn stop_devices(&self) -> rt::Result<()> {
        match self {
            Self::Ios(host) => {
                host.stop_helpers().await?;
                host.dispose().await
            }
            Self::Android(host) => host.teardown().await,
            Self::Windows(host) => host.teardown().await,
        }
    }
}
enum WeakBoxHost {
    Ios(Weak<BoxDeviceHost>),
    Android(Weak<BoxAndroidHost>),
    Windows(Weak<BoxWindowsAndroidHost>),
}
impl WeakBoxHost {
    fn upgrade(&self) -> Option<BoxHost> {
        Some(match self {
            Self::Ios(host) => BoxHost::Ios(host.upgrade()?),
            Self::Android(host) => BoxHost::Android(host.upgrade()?),
            Self::Windows(host) => BoxHost::Windows(host.upgrade()?),
        })
    }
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
    let role = |kind, platform| DeviceHostRole { kind, platform };
    if record.state == "destroyed" {
        return Vec::new();
    }
    if record.provider == "byo" {
        if !byo_runs_devices(&record.id, record.device_host, access) {
            return Vec::new();
        }
        let (ios, android) = (role(DeviceHostKind::Byo, DevicePlatform::Ios), role(DeviceHostKind::Byo, DevicePlatform::Android));
        if is_mac_record(record) {
            return if flat(&record.arch) == Some("arm64") { vec![ios, android] } else { vec![ios] };
        }
        if is_linux_record(record) && record.kvm == Some(true) {
            return vec![android];
        }
        // WHPX is the probe's to check (it names the fix when it is off).
        return if is_windows_record(record) { vec![android] } else { Vec::new() };
    }
    if record.purpose != "device-host" {
        return Vec::new();
    }
    match record.kind.as_str() {
        "macos" => vec![role(DeviceHostKind::Box, DevicePlatform::Ios)],
        "linux" => vec![role(DeviceHostKind::Box, DevicePlatform::Android)],
        _ => Vec::new(),
    }
}

/// A `T | null | undefined` string of a record.
fn flat(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref()?.as_deref()
}

/// A Mac: paired as one (`kind`), or reported so by its orq-agent (`os`).
fn is_mac_record(record: &StoredBox) -> bool {
    record.kind == "macos" || flat(&record.os) == Some("darwin")
}

/// A Windows machine: paired as one (`kind`), or reported so by its orq-agent (`os`).
fn is_windows_record(record: &StoredBox) -> bool {
    record.kind == "windows" || flat(&record.os) == Some("win32")
}

fn is_linux_record(record: &StoredBox) -> bool {
    record.kind == "linux" || flat(&record.os) == Some("linux")
}

/// The device host id of a box's `role`: `box:<boxId>`, or `box:<boxId>:android` for a Mac's Android emulators.
pub fn device_host_id_of(record: &StoredBox, role: DeviceHostRole) -> String {
    if role.platform == DevicePlatform::Android && is_mac_record(record) { box_android_device_host_id(&record.id) } else { box_device_host_id(&record.id) }
}

fn device_host_label(record: &StoredBox) -> String {
    let linux = is_linux_record(record);
    if record.provider == "byo" {
        let windows = is_windows_record(record);
        let name = record.machine_name.as_deref().filter(|name| !name.is_empty());
        let name = name.unwrap_or(if windows || linux { "Your machine" } else { "Your Mac" });
        return format!("{name} (your {})", if windows { "Windows machine" } else if linux { "Linux machine" } else { "Mac" });
    }
    let provider = if record.provider == "blacksmith" { "Blacksmith" } else { &record.provider };
    let label = record.size_label.as_deref().filter(|label| !label.is_empty());
    let size = label.map_or(record.size.as_str(), |label| label.split(" · ").next().unwrap_or_default());
    format!("{} ({provider}, {size})", if linux { "Android host" } else { "Mac host" })
}

/// "Mac" or "Linux", for messages about renting a host of `platform`.
fn host_word(platform: DevicePlatform) -> &'static str {
    if platform == DevicePlatform::Ios { "Mac" } else { "Linux" }
}

/// The factory of box device hosts. Nothing runs before `start`.
pub fn create_box_host_factory(deps: BoxHostDeps) -> Rc<dyn DeviceHostFactory> {
    Rc::new_cyclic(|this| BoxHostFactory {
        this: this.clone(),
        deps,
        hosts: RefCell::default(),
        idle_since: RefCell::default(),
        loads: RefCell::default(),
        stopping: RefCell::default(),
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
    /// What hosts that went still stop on their machines, by host id: a new host with that id prepares after it.
    stopping: RefCell<IndexMap<String, Promise<rt::Result<()>>>>,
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
impl BoxHostFactory {
    fn rc(&self) -> Rc<Self> {
        // `create_box_host_factory` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }
    fn boxes(&self) -> Option<BoxHostBoxes> {
        (self.deps.boxes)()
    }
    fn ctx(&self) -> Option<Rc<dyn DeviceHostFactoryContext>> {
        self.ctx.borrow().clone()
    }
    fn settings(&self) -> Option<DevicesSettings> {
        if let Some(ctx) = self.ctx() {
            let settings = ctx.settings();
            *self.last_settings.borrow_mut() = Some(settings);
        }
        self.last_settings.borrow().clone()
    }
    fn connection(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.boxes()?.hub.get(box_id)
    }
    fn record(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.boxes()?.registry.get(box_id)
    }
    fn access(&self) -> Option<&dyn DeviceMachineAccess> {
        self.deps.machine_access.as_deref()
    }
    fn warn(&self, line: String, error: &Error) {
        self.deps.logger.warn(&format!("{line} {}", error.message()));
    }
    fn host(&self, host_id: &str) -> Option<BoxHost> {
        self.hosts.borrow().get(host_id).cloned()
    }
    fn all_hosts(&self) -> Vec<BoxHost> {
        self.hosts.borrow().values().cloned().collect()
    }
    /// The hosts on one box (a Mac's iOS and Android hosts).
    fn hosts_of_box(&self, box_id: &str) -> Vec<BoxHost> {
        self.all_hosts().into_iter().filter(|host| host.box_id() == box_id).collect()
    }

    /// Prepare a host in the background (it reports its own failure in its status). Not while its platform is off in Settings → Devices: a
    /// Mac whose owner runs only iOS never downloads the Android SDK; turning the platform on prepares it (`settings_changed`).
    fn prepare_in_background(&self, host: &BoxHost) {
        let Some(link) = self.connection(&host.box_id()).filter(|link| link.connected()) else { return };
        if host.status() == DeviceHostStatus::Disabled {
            return;
        }
        let prepared = host.prepare(link, &AbortSignal::timeout(30 * 60_000), None);
        let (this, id) = (self.rc(), host.id());
        rt::spawn(async move {
            if let Err(error) = prepared.await
                && !is_device_error(&error)
            {
                this.warn(format!("[devices] preparing {id} failed"), &error);
            }
        })
        .detach();
    }

    fn destroy_box_of(&self, box_id: &str) -> Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>> {
        let (this, box_id) = (self.rc(), box_id.to_owned());
        Rc::new(move || {
            let (this, box_id) = (this.clone(), box_id.clone());
            Box::pin(async move {
                let boxes = this.boxes();
                let boxes = boxes.ok_or_else(|| {
                    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, "Ephemeral AI VMs is unavailable, so the host cannot be destroyed now.")
                })?;
                boxes.service.destroy_box(&box_id, BoxDestroyedReason::Deleted, Some("Destroyed from Settings → Devices.")).await?;
                Ok(())
            })
        })
    }

    /// What the box's other host holds now (a Mac's iOS host for its Android host, and back).
    fn sibling_load(&self, box_id: &str, host_id: &str) -> Rc<dyn Fn() -> MachineDeviceLoad> {
        let (this, box_id, host_id) = (self.rc(), box_id.to_owned(), host_id.to_owned());
        Rc::new(move || {
            let other = this.hosts_of_box(&box_id).into_iter().find(|host| host.id() != host_id);
            other.map_or(NO_LOAD, |other| other.device_load())
        })
    }

    /// A host's devices changed: its machine's other host's capacity follows (once per change, so the two never ping-pong).
    fn watch_load(&self, host: &BoxHost) {
        let devices = host.device_load().devices;
        self.loads.borrow_mut().insert(host.id(), devices);
        let (this, weak) = (self.rc(), host.weak());
        host.device().on_change(Rc::new(move || {
            let Some(host) = weak.upgrade() else { return };
            let devices = host.device_load().devices;
            if this.loads.borrow_mut().insert(host.id(), devices) == Some(devices) {
                return;
            }
            for other in this.hosts_of_box(&host.box_id()) {
                if !other.is(&host) {
                    other.sibling_changed();
                }
            }
        }));
    }

    fn add_host(&self, record: &StoredBox, role: DeviceHostRole) -> BoxHost {
        let box_id = record.id.clone();
        let host_id = device_host_id_of(record, role);
        let kind = role.kind;
        let own = kind == DeviceHostKind::Byo;
        let mac = own && is_mac_record(record);
        let label = device_host_label(record);
        let app_dir = self.deps.app_dir.clone();
        let toolchain = Some(self.deps.toolchain.clone());
        let logger = self.deps.logger.clone();
        let record_now: Rc<dyn Fn() -> Option<Rc<StoredBox>>> = {
            let (this, box_id) = (self.rc(), box_id.clone());
            Rc::new(move || this.record(&box_id))
        };
        let connection: Rc<dyn Fn() -> Option<Rc<dyn BoxConnection>>> = {
            let (this, box_id) = (self.rc(), box_id.clone());
            Rc::new(move || this.connection(&box_id))
        };
        let settings: Rc<dyn Fn() -> DevicesSettings> = {
            let this = self.rc();
            // Hosts are only made once the factory read the settings.
            Rc::new(move || this.settings().unwrap_or_else(|| DEFAULT_DEVICES_SETTINGS.clone()))
        };
        let active_leases: Rc<dyn Fn() -> Vec<StoredDeviceLease>> = {
            let (this, host_id) = (self.rc(), host_id.clone());
            Rc::new(move || this.ctx().map(|ctx| ctx.active_leases(&host_id)).unwrap_or_default())
        };
        let android = role.platform == DevicePlatform::Android;
        let windows = own && android && is_windows_record(record);
        // The owner's machines stream to the owner's viewer directly when it can reach them. No direct stream gate on Windows: its video goes
        // through the daemon's hub proxy.
        let direct_gate = (own && !windows).then(|| self.direct_gate(record, &host_id, role.platform, connection.clone()));
        let destroy_box = (kind == DeviceHostKind::Box).then(|| self.destroy_box_of(&box_id));
        let predecessor = self.stopping.borrow().get(&host_id).cloned();
        let sibling_load = mac.then(|| self.sibling_load(&box_id, &host_id));
        let host = if android {
            let base = BoxAndroidHostBaseDeps {
                box_id,
                label,
                app_dir,
                toolchain,
                record: record_now,
                connection,
                settings,
                active_leases,
                logger,
                direct_gate,
                predecessor,
            };
            if windows {
                BoxHost::Windows(BoxWindowsAndroidHost::new(base))
            } else {
                let os = mac.then_some(BoxAndroidOs::Darwin);
                let host_id = mac.then(|| host_id.clone());
                BoxHost::Android(BoxAndroidHost::new(BoxAndroidHostDeps { base, kind, destroy_box, os, host_id, sibling_load }))
            }
        } else {
            BoxHost::Ios(BoxDeviceHost::new(BoxDeviceHostDeps {
                box_id,
                kind,
                label,
                app_dir,
                toolchain,
                record: record_now,
                connection,
                settings,
                active_leases,
                destroy_box,
                logger,
                fetch: self.deps.fetch.clone(),
                sibling_load,
                direct_gate,
                predecessor,
            }))
        };
        self.hosts.borrow_mut().insert(host_id, host.clone());
        self.watch_load(&host);
        if let Some(ctx) = self.ctx() {
            ctx.add_host(host.device());
        }
        host
    }

    fn direct_gate(&self, record: &StoredBox, host_id: &str, platform: DevicePlatform, connection: Rc<dyn Fn() -> Option<Rc<dyn BoxConnection>>>) -> Rc<DirectStreamGate> {
        let (named, known, of_name, of_id) = (self.rc(), self.rc(), record.id.clone(), record.id.clone());
        let (provider, mac) = (record.provider.clone(), is_mac_record(record));
        DirectStreamGate::new(DirectStreamGateDeps {
            host_id: host_id.to_owned(),
            machine_name: Rc::new(move || {
                let name = named.record(&of_name).and_then(|record| record.machine_name.clone()).filter(|name| !name.is_empty());
                name.unwrap_or_else(|| if platform == DevicePlatform::Ios { "Your Mac" } else { "Your machine" }.to_owned())
            }),
            machine_id: Rc::new(move || machine_id_of_box(&of_id, known.access()).ok()),
            connection,
            root: Rc::new(move |home| match platform {
                DevicePlatform::Ios => remote_layout(&provider, home).root,
                _ if mac => mac_android_root(home),
                _ => box_android_root(&provider, home),
            }),
            activity: self.deps.direct_activity.clone(),
            logger: self.deps.logger.clone(),
            poll_ms: None,
        })
    }

    /// `stop_devices`: the owner's machine stopped being a device host (its policy): what devices run there stops too.
    fn remove_host(&self, host_id: &str, stop_devices: bool) {
        let Some(host) = self.hosts.borrow_mut().shift_remove(host_id) else { return };
        self.idle_since.borrow_mut().shift_remove(host_id);
        self.loads.borrow_mut().shift_remove(host_id);
        if let Some(ctx) = self.ctx() {
            ctx.remove_host(&host.id());
        }
        // Its machine's other host gets the room back.
        for other in self.hosts_of_box(&host.box_id()) {
            other.sibling_changed();
        }
        let this = self.rc();
        let stop = rt::spawn(async move {
            let stopped = if stop_devices { host.stop_devices().await } else { host.device().dispose().await };
            if let Err(error) = stopped {
                this.warn(format!("[devices] stopping {} failed", host.id()), &error);
            }
        });
        let mut stopping = self.stopping.borrow_mut();
        let earlier = stopping.shift_remove(host_id);
        let stopped = rt::spawn(async move {
            if let Some(earlier) = earlier {
                earlier.await?;
            }
            stop.await;
            Ok(())
        });
        stopping.retain(|_, stopping| !stopping.is_settled());
        stopping.insert(host_id.to_owned(), stopped);
    }

    /// Add a host for every device-host box and flagged own machine (two for an Apple Silicon Mac); remove the ones that went.
    fn sync(&self) {
        let Some(boxes) = self.boxes().filter(|_| self.ctx.borrow().is_some()) else { return };
        let mut wanted = IndexSet::new();
        for record in boxes.registry.list() {
            for role in device_hosts_of_record(&record, self.access()) {
                let host_id = device_host_id_of(&record, role);
                wanted.insert(host_id.clone());
                if self.host(&host_id).is_some_and(|existing| existing.device().kind() != role.kind || existing.platform() != role.platform) {
                    self.remove_host(&host_id, false);
                }
                let host = self.host(&host_id).unwrap_or_else(|| self.add_host(&record, role));
                host.link_changed();
                // A rented box being set up is prepared by its `devices` step; a ready one (a restart) or an own machine now.
                if record.state == "ready" && !host.is_ready() && host.status() == DeviceHostStatus::Starting {
                    self.prepare_in_background(&host);
                }
            }
        }
        let known: Vec<(String, BoxHost)> = self.hosts.borrow().iter().map(|(id, host)| (id.clone(), host.clone())).collect();
        for (host_id, host) in known {
            if wanted.contains(&host_id) {
                continue;
            }
            let box_id = host.box_id();
            let own = boxes.registry.get(&box_id).is_some_and(|record| record.provider == "byo" && record.state != "destroyed");
            self.remove_host(&host_id, own && self.connection(&box_id).is_some_and(|link| link.connected()));
        }
    }

    fn record_changed(&self, box_id: &str) {
        let Some(record) = self.record(box_id) else {
            for host in self.hosts_of_box(box_id) {
                self.remove_host(&host.id(), false);
            }
            return;
        };
        if device_hosts_of_record(&record, self.access()).is_empty() && self.hosts_of_box(box_id).is_empty() {
            return;
        }
        self.sync();
    }

    fn connection_changed(&self, box_id: &str, connected: bool) {
        for host in self.hosts_of_box(box_id) {
            host.link_changed();
            if !connected {
                continue;
            }
            // Reattach after a drop or a restart: `prepare` reuses what still runs and re-forwards it.
            let ready = self.record(box_id).is_some_and(|record| record.state == "ready");
            if ready && !(host.device().kind() == DeviceHostKind::Byo && host.status() == DeviceHostStatus::NeedsSetup) {
                self.prepare_in_background(&host);
            }
        }
    }

    /// The box service's `devices` setup step for a rented box.
    async fn prepare_box(&self, input: DeviceHostPrepareInput) -> rt::Result<()> {
        let record = self.record(&input.box_id).ok_or_else(|| Error::new("The box record is gone."))?;
        // Rented boxes only (own machines are prepared when they connect): one host each, `box:<boxId>`.
        let host = self.host(&box_device_host_id(&input.box_id)).unwrap_or_else(|| {
            let platform = if record.kind == "linux" { DevicePlatform::Android } else { DevicePlatform::Ios };
            let role = device_host_of_record(&record, self.access()).unwrap_or(DeviceHostRole { kind: DeviceHostKind::Box, platform });
            self.add_host(&record, role)
        });
        let (log, progress_log) = (input.log.clone(), input.log);
        let on_progress: ProgressFn = Rc::new(move |progress| {
            let label = &progress.label;
            if progress.state == DeviceHostProgressState::Running && progress.log_line.is_none() {
                progress_log(&format!("{label}…"));
            } else if progress.state == DeviceHostProgressState::Done
                && let Some(detail) = progress.detail.as_ref().filter(|detail| !detail.is_empty())
            {
                progress_log(&format!("{label}: {detail}"));
            } else if progress.state == DeviceHostProgressState::Failed {
                progress_log(&format!("{label} failed: {}", progress.detail.as_deref().unwrap_or_default()));
            }
        });
        let prepared = host.prepare(input.connection, &input.signal, Some(on_progress)).await;
        let Err(error) = prepared else { return Ok(()) };
        let stopped = error.downcast_ref::<DeviceError>().is_some_and(|error| error.code == DeviceErrorCodeOrGeneric::Cancelled);
        if input.signal.aborted() || !stopped {
            return Err(error);
        }
        // The device service stopped, the box did not fail: it is kept, and prepared when the service starts again.
        log(error.message());
        Ok(())
    }

    /// This month's device-host spend plus what running device hosts are committed to until their deadline.
    fn spend(&self) -> DeviceHostSpend {
        self.boxes().map_or_else(DeviceHostSpend::default, |boxes| device_host_spend(&boxes.registry.list(), now_ms()))
    }

    fn quote(&self, platform: DevicePlatform) -> Option<DeviceRentalQuote> {
        let current = self.settings()?;
        let boxes = self.boxes().filter(|boxes| boxes.service.enabled())?;
        let spec = self.rental_spec(platform, &current);
        let adapter = boxes.service.provider(&spec.provider).ok()?;
        if !boxes.service.provider_configured(adapter.id.as_str()) {
            return None;
        }
        let needs_approval = rental_needs_approval(&current, &spec, &self.spend());
        Some(DeviceRentalQuote {
            platform,
            provider: spec.provider,
            provider_label: adapter.label,
            size: spec.size,
            size_label: spec.size_label,
            hourly_usd: spec.hourly_usd,
            lifetime_minutes: spec.lifetime_minutes,
            needs_approval,
            caps: None,
        })
    }

    /// What renting a host of `platform` means now (Settings → Devices).
    fn rental_spec(&self, platform: DevicePlatform, current: &DevicesSettings) -> DeviceHostRentalSpec {
        match platform {
            DevicePlatform::Ios => ios_rental_spec(current, &self.size_offers.borrow()),
            DevicePlatform::Android => android_rental_spec(current, &self.linux_offers.borrow()),
        }
    }

    /// Other providers' sizes and prices (Blacksmith's come from its table).
    fn refresh_offers(&self) {
        let (Some(current), Some(boxes)) = (self.settings(), self.boxes()) else { return };
        let fetch_offers = |provider: &str, kind: BoxKind, kept: fn(&Self) -> &RefCell<Vec<BoxSizeOffer>>| {
            if provider == "blacksmith" || !boxes.service.provider_configured(provider) {
                return;
            }
            let (this, service, provider) = (self.rc(), boxes.service.clone(), provider.to_owned());
            rt::spawn(async move {
                if let Ok(offers) = service.size_offers(&provider, kind).await {
                    *kept(&this).borrow_mut() = offers;
                }
            })
            .detach();
        };
        fetch_offers(&current.ios.provider, BoxKind::Macos, |this| &this.size_offers);
        fetch_offers(current.pool.provider.as_deref().unwrap_or("blacksmith"), BoxKind::Linux, |this| &this.linux_offers);
    }

    /// Resolves once the host is ready; fails when its box goes or its preparation fails.
    fn when_ready(&self, host: &BoxHost, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> Promise<rt::Result<BoxHost>> {
        let wait = Rc::new(ReadyWait {
            factory: self.rc(),
            host: host.clone(),
            on_progress,
            last_detail: RefCell::default(),
            subscriptions: RefCell::default(),
            abort: RefCell::default(),
            done: Deferred::new(),
        });
        let this = wait.clone();
        let changed = host.device().on_change(Rc::new(move || this.check()));
        wait.subscriptions.borrow_mut().push(changed);
        if let Some(boxes) = self.boxes() {
            let (this, box_id) = (wait.clone(), host.box_id());
            let recorded = boxes.registry.on_change(Rc::new(move |changed| {
                if changed == box_id {
                    this.check();
                }
            }));
            wait.subscriptions.borrow_mut().push(recorded);
        }
        let this = wait.clone();
        let id = signal.on_abort(move |_| {
            let word = host_word(this.host.platform());
            this.finish(Some(DeviceError::new(DeviceErrorCodeOrGeneric::Cancelled, format!("The request was cancelled (the {word} host keeps starting)."))));
        });
        wait.abort.replace(Some((signal.clone(), id)));
        wait.check();
        wait.done.promise()
    }

    /// The rental itself, in its platform's slot.
    async fn rent(&self, request: DeviceHostProvisionRequest, current: DevicesSettings, provider_label: String, boxes: BoxHostBoxes) -> rt::Result<Rc<dyn DeviceHost>> {
        let platform = request.platform;
        let word = host_word(platform);
        let refused = |message: String| DeviceError::new(DEVICE_ERROR_PLATFORM, message);
        // Re-checked while holding the rental slot: nothing else may rent in between.
        let held = self.quote(platform);
        let held = held.ok_or_else(|| refused(format!("Renting a {word} host is not possible right now (its provider is off or not set up).")))?;
        if held.needs_approval && !request.approved {
            return Err(refused(approval_message(&held, word)).into());
        }
        let spec = self.rental_spec(platform, &current);
        let progress = |step: &str, label: String, state| {
            if let Some(on_progress) = &request.on_progress {
                on_progress(DeviceHostProgress::new(step, label, state));
            }
        };
        progress("rent-host", format!("Renting a {provider_label} {word} host"), DeviceHostProgressState::Running);
        let rented = async {
            let ios = platform == DevicePlatform::Ios;
            let provider = boxes.service.provider(&spec.provider)?.id;
            let box_request = CreateDeviceHostBoxRequest {
                kind: if ios { BoxKind::Macos } else { BoxKind::Linux },
                provider,
                size: spec.size,
                image: spec.image.filter(|image| !image.is_empty()),
                lifetime_minutes: spec.lifetime_minutes,
                purpose_note: if ios { "iPhone & iPad simulators (Device simulators)" } else { "Android emulators (Device simulators)" }.to_owned(),
            };
            boxes.service.start_device_host_box(box_request).await
        };
        let summary = rented.await.map_err(|error| refused(format!("Renting a {word} host failed: {}", error.message())))?;
        let record = boxes.registry.get(&summary.id);
        let host = self.host(&box_device_host_id(&summary.id));
        let host = host.or_else(|| record.map(|record| self.add_host(&record, DeviceHostRole { kind: DeviceHostKind::Box, platform })));
        let host = host.ok_or_else(|| DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, format!("Renting a {word} host failed: its box record is gone.")))?;
        let signal = self.rental_abort.borrow().signal();
        let ready = self.when_ready(&host, &signal, request.on_progress.clone()).await?;
        progress("prepare-host", format!("{word} host ready"), DeviceHostProgressState::Done);
        Ok(ready.device())
    }

    async fn sweep_idle(&self) {
        let Some(current) = self.settings().filter(|_| self.ctx.borrow().is_some()) else { return };
        let at = now_ms();
        for host in self.all_hosts() {
            // The factory stopped while a host was being stopped: the sweep ends (where TS fails on the null `ctx`).
            let Some(ctx) = self.ctx() else { return };
            let device = host.device();
            let id = device.id();
            let leases = ctx.active_leases(id).len();
            // A failed rented host bills for nothing: it goes at once.
            if device.kind() == DeviceHostKind::Box && leases == 0 && host.status() == DeviceHostStatus::Failed {
                self.idle_since.borrow_mut().shift_remove(id);
                self.deps.logger.info(&format!("[devices] {} failed: destroying it", device.label()));
                if let Some(boxes) = self.boxes() {
                    let why = device.state().detail.unwrap_or_else(|| "the device host failed".to_owned());
                    let message = format!("Failed: {why} (Settings → Devices).");
                    if let Err(error) = boxes.service.destroy_box(&host.box_id(), BoxDestroyedReason::Deleted, Some(&message)).await {
                        self.warn(format!("[devices] destroying failed {id} failed"), &error);
                    }
                }
                continue;
            }
            // Idle rented hosts are the pool's (`pool.idleTeardownMinutes`, warm hosts kept).
            if device.kind() != DeviceHostKind::Byo || leases > 0 || !host.is_ready() {
                self.idle_since.borrow_mut().shift_remove(id);
                continue;
            }
            let since = *self.idle_since.borrow_mut().entry(id.to_owned()).or_insert(at);
            if at - since < current.pool.idle_teardown_minutes * 60_000 {
                continue;
            }
            self.idle_since.borrow_mut().shift_remove(id);
            self.deps.logger.info(&format!("[devices] {} is idle: stopping its device helpers", device.label()));
            if let Err(error) = host.stop_helpers().await {
                self.warn(format!("[devices] stopping {id}'s helpers failed"), &error);
            }
        }
    }
}

fn approval_message(quote: &DeviceRentalQuote, word: &str) -> String {
    format!("Opening this device rents a {} {word} host ({}), which needs the owner's approval.", quote.provider_label, quote.size_label)
}

/// One [`BoxHostFactory::when_ready`].
struct ReadyWait {
    factory: Rc<BoxHostFactory>,
    host: BoxHost,
    on_progress: Option<ProgressFn>,
    last_detail: RefCell<Option<String>>,
    subscriptions: RefCell<Vec<Subscription>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
    done: Deferred<rt::Result<BoxHost>>,
}
impl ReadyWait {
    fn check(&self) {
        let (factory, host) = (&self.factory, &self.host);
        let state = host.device().state();
        if let Some(detail) = state.detail.as_ref().filter(|detail| !detail.is_empty() && self.last_detail.borrow().as_ref() != Some(detail)) {
            *self.last_detail.borrow_mut() = Some(detail.clone());
            let record = factory.record(&host.box_id());
            let steps = record.as_ref().and_then(|record| record.setup.as_ref());
            let renting = steps.is_some_and(|steps| steps.iter().any(|step| matches!(step.id.as_str(), "create" | "connect") && step.state == "running"));
            if let Some(on_progress) = &self.on_progress {
                let step = if renting { "rent-host" } else { "prepare-host" };
                on_progress(DeviceHostProgress::new(step, detail.clone(), DeviceHostProgressState::Running));
            }
        }
        if host.is_ready() {
            return self.finish(None);
        }
        let word = host_word(host.platform());
        if factory.host(&host.id()).is_none() {
            let record = factory.record(&host.box_id());
            let reason = record.as_ref().and_then(|record| flat(&record.state_reason)).unwrap_or("its box is gone");
            return self.finish(Some(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, format!("Renting the {word} host failed: {reason}."))));
        }
        if matches!(state.status, DeviceHostStatus::Failed | DeviceHostStatus::Stopping) {
            let why = state.detail.unwrap_or_else(|| state.status.to_string());
            self.finish(Some(DeviceError::new(DEVICE_ERROR_PLATFORM, format!("The {word} host could not be prepared: {why}."))));
        }
    }
    fn finish(&self, error: Option<DeviceError>) {
        for subscription in self.subscriptions.take() {
            subscription.off();
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        self.done.resolve(error.map_or_else(|| Ok(self.host.clone()), |error| Err(error.into())));
    }
}

/// `promise`, or `CANCELLED` once this caller's `signal` aborts (the shared work goes on).
async fn until_aborted<T: Clone + 'static>(promise: Promise<rt::Result<T>>, signal: &AbortSignal) -> rt::Result<T> {
    let cancelled = |_| DeviceError::new(DeviceErrorCodeOrGeneric::Cancelled, "The request was cancelled (the host keeps starting).").into();
    abortable(promise, signal, cancelled).await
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
        *self.ctx.borrow_mut() = Some(ctx);
        if let Some(boxes) = self.boxes() {
            let this = self.rc();
            boxes.service.set_device_host_preparer(Some(Rc::new(move |input| {
                let this = this.clone();
                Box::pin(async move { this.prepare_box(input).await })
            })));
            let this = self.rc();
            let recorded = boxes.registry.on_change(Rc::new(move |box_id| this.record_changed(box_id)));
            let this = self.rc();
            let linked = boxes.hub.on_connection_change(Rc::new(move |box_id, connected| this.connection_changed(box_id, connected)));
            self.unsubscribers.borrow_mut().extend([recorded, linked]);
        }
        // A machine's visibility or "Device simulators" switch changed: hosts follow at once.
        if let Some(policies) = self.access() {
            let this = self.rc();
            let changed = policies.on_change(Rc::new(move || this.sync()));
            self.unsubscribers.borrow_mut().push(changed);
        }
        // Synchronously: leases on hosts missing after `start` are marked lost.
        self.sync();
        self.refresh_offers();
        let this = self.rc();
        let timer = set_interval(IDLE_SWEEP_MS, move || {
            let this = this.clone();
            rt::spawn(async move { this.sweep_idle().await }).detach();
        });
        *self.sweep_timer.borrow_mut() = Some(timer.unref());
        Ok(())
    }
    fn can_provision(&self) -> bool {
        true
    }
    async fn provision(&self, request: DeviceHostProvisionRequest, signal: &AbortSignal) -> rt::Result<Rc<dyn DeviceHost>> {
        let platform = request.platform;
        let word = host_word(platform);
        let refused = |message: String| DeviceError::new(DEVICE_ERROR_PLATFORM, message);
        let ready = self.settings().zip(self.boxes().filter(|boxes| boxes.service.enabled()));
        let (current, boxes) =
            ready.ok_or_else(|| refused(format!("Renting a {word} host needs the Ephemeral AI VMs plugin: turn it on in Settings → Plugins.")))?;
        let rental = self.quote(platform).ok_or_else(|| {
            let provider = match platform {
                DevicePlatform::Ios => &current.ios.provider,
                DevicePlatform::Android => current.pool.provider.as_deref().unwrap_or("blacksmith"),
            };
            let provider = if provider == "blacksmith" { "Blacksmith" } else { provider };
            refused(format!("Renting a {word} host needs {provider} set up in Settings → Ephemeral AI VMs."))
        })?;
        if rental.needs_approval && !request.approved {
            return Err(refused(approval_message(&rental, word)).into());
        }
        // One rental at a time per platform: a second request waits for the first host. Each caller's abort ends only its own wait; the
        // rental goes on for the others (and the host joins the pool).
        let running = self.provisioning.borrow().get(&platform).cloned();
        if let Some(running) = running {
            return until_aborted(running, signal).await;
        }
        let this = self.rc();
        let run = rt::spawn(async move {
            let rented = this.rent(request, current, rental.provider_label, boxes).await;
            this.provisioning.borrow_mut().shift_remove(&platform);
            rented
        });
        if !run.is_settled() {
            self.provisioning.borrow_mut().insert(platform, run.clone());
        }
        until_aborted(run, signal).await
    }
    fn provision_quote(&self, platform: DevicePlatform) -> Option<DeviceRentalQuote> {
        self.quote(platform)
    }
    fn settings_changed(&self, _settings: &DevicesSettings) {
        for host in self.all_hosts() {
            host.link_changed();
        }
        // A platform turned on: its own machines' hosts that wait for a prepare get one.
        self.sync();
        self.refresh_offers();
    }
    async fn stop(&self, options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        if let Some(timer) = self.sweep_timer.take() {
            timer.clear();
        }
        for subscription in self.unsubscribers.take() {
            subscription.off();
        }
        if let Some(boxes) = self.boxes() {
            boxes.service.set_device_host_preparer(None);
        }
        // Plugin off: hosts stop their emulators and helpers in the box (a shutdown leaves them for the next start).
        if options.teardown {
            for host in self.all_hosts() {
                if let Err(error) = host.stop_devices().await {
                    self.warn(format!("[devices] tearing down {} failed", host.id()), &error);
                }
            }
        }
        let known: Vec<String> = self.hosts.borrow().keys().cloned().collect();
        for host_id in known {
            self.remove_host(&host_id, false);
        }
        let rentals = self.rental_abort.borrow().clone();
        rentals.abort();
        self.rental_abort.replace(AbortController::new());
        *self.ctx.borrow_mut() = None;
        Ok(())
    }
}

#[cfg(test)]
#[path = "box_host_test.rs"]
mod box_host_test;
