//! Port of apps/daemon/src/devices/hosts/vphone/factory.ts: adopts bring-your-own Macs as vphone research hosts (phase 3 §2.3), a box with
//! provider `byo`, macOS, used for device simulators (its machine's policy, else "Use for device simulators", `BoxSummary.device_host`:
//! `machine_access.rs`) and "Virtual iPhones (research)" on in Settings → Devices (`settings.research.vphoneHosts[boxId].enabled`). Follows
//! the box registry, the box links and the settings; a machine that stops qualifying loses its host (its leases end lost; its VMs keep
//! running until the owner deletes them).
use super::host::VphoneDeviceHost;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DeviceHostKind, DevicePlatform, DevicesSettings};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_devices_1::devices::host::{DeviceHostFactory, DeviceHostFactoryContext, DeviceHostFactoryStopOptions};
use orq_devices_3::devices::machine_access::DeviceMachineAccess;
use rt::console::Logger;
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// `Pick<DaemonBoxes, "registry" | "hub">`: `VphoneHostBoxes::from(&*daemon_boxes)`.
#[derive(Clone)]
pub struct VphoneHostBoxes {
    /// `list`, `summary` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
}
impl VphoneHostBoxes {
    /// The same wiring (TS compares the object).
    pub fn is_same(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Rc::as_ptr(&self.registry), Rc::as_ptr(&other.registry)) && std::ptr::addr_eq(Rc::as_ptr(&self.hub), Rc::as_ptr(&other.hub))
    }
}
impl From<&DaemonBoxes> for VphoneHostBoxes {
    fn from(boxes: &DaemonBoxes) -> Self {
        Self { registry: boxes.registry.clone(), hub: boxes.hub.clone() }
    }
}

/// What [`create_vphone_host_factory`] needs.
#[derive(Clone)]
pub struct VphoneHostFactoryDeps {
    pub app_dir: String,
    /// The box wiring (registry and hub); `None` while the boxes plugin is unavailable.
    pub boxes: Rc<dyn Fn() -> Option<VphoneHostBoxes>>,
    pub logger: Rc<dyn Logger>,
    /// The machines registry's policies (absent: the boxes' own "Use for device simulators" decides).
    pub machine_access: Option<Rc<dyn DeviceMachineAccess>>,
}

/// The factory of vphone research hosts. Nothing runs before `start`.
pub fn create_vphone_host_factory(deps: VphoneHostFactoryDeps) -> Rc<dyn DeviceHostFactory> {
    Rc::new_cyclic(|this| VphoneHostFactory {
        this: this.clone(),
        deps,
        ctx: RefCell::default(),
        hosts: RefCell::default(),
        unsubscribes: RefCell::default(),
        subscribed_to: RefCell::default(),
        unsubscribe_policies: RefCell::default(),
    })
}

struct VphoneHostFactory {
    this: Weak<Self>,
    deps: VphoneHostFactoryDeps,
    ctx: RefCell<Option<Rc<dyn DeviceHostFactoryContext>>>,
    /// Box id → host.
    hosts: RefCell<IndexMap<String, Rc<VphoneDeviceHost>>>,
    unsubscribes: RefCell<Vec<Subscription>>,
    subscribed_to: RefCell<Option<VphoneHostBoxes>>,
    unsubscribe_policies: RefCell<Option<Subscription>>,
}
#[async_trait(?Send)]
impl DeviceHostFactory for VphoneHostFactory {
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Byo
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Ios]
    }
    async fn start(&self, ctx: Rc<dyn DeviceHostFactoryContext>) -> rt::Result<()> {
        todo!()
    }
    fn settings_changed(&self, _settings: &DevicesSettings) {
        todo!()
    }
    async fn stop(&self, _options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        todo!()
    }
}
