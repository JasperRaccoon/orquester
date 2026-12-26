//! Port of apps/daemon/src/devices/hosts/vphone/factory.ts: adopts bring-your-own Macs as vphone research hosts (phase 3 §2.3), a box with
//! provider `byo`, macOS, used for device simulators (its machine's policy, else "Use for device simulators", `BoxSummary.device_host`:
//! `machine_access.rs`) and "Virtual iPhones (research)" on in Settings → Devices (`settings.research.vphoneHosts[boxId].enabled`). Follows
//! the box registry, the box links and the settings; a machine that stops qualifying loses its host (its leases end lost; its VMs keep
//! running until the owner deletes them).
use super::host::{VphoneDeviceHost, VphoneHostDeps, vphone_host_id};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BYO_PROVIDER_ID, BoxKind, BoxOs, BoxState, BoxSummary, DeviceHostBoxInfo, DeviceHostKind, DevicePlatform, DevicesSettings};
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_config_3::config_pkg::{DevicesVphoneHostSettings, devices_runtime_dir};
use orq_devices_1::devices::host::{DeviceHost, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostFactoryStopOptions};
use orq_devices_3::devices::machine_access::{DeviceMachineAccess, byo_runs_devices};
use rt::console::Logger;
use rt::events::Subscription;
use rt::path::join;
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
impl VphoneHostFactory {
    /// Follow the current box wiring's registry and links.
    fn subscribe(&self) -> Option<VphoneHostBoxes> {
        let boxes = (self.deps.boxes)()?;
        if !self.subscribed_to.borrow().as_ref().is_some_and(|known| known.is_same(&boxes)) {
            for unsubscribe in self.unsubscribes.take() {
                unsubscribe.off();
            }
            self.subscribed_to.replace(Some(boxes.clone()));
            let this = self.this.clone();
            let changed = boxes.registry.on_change(Rc::new(move |_| {
                if let Some(this) = this.upgrade() {
                    this.sync();
                }
            }));
            let this = self.this.clone();
            let linked = boxes.hub.on_connection_change(Rc::new(move |box_id, _| {
                let host = this.upgrade().and_then(|this| this.hosts.borrow().get(box_id).cloned());
                if let Some(host) = host {
                    host.link_changed();
                }
            }));
            self.unsubscribes.borrow_mut().extend([changed, linked]);
        }
        Some(boxes)
    }

    fn sync(&self) {
        let Some(context) = self.ctx.borrow().clone() else { return };
        let boxes = self.subscribe();
        let settings = context.settings();
        let access = self.deps.machine_access.as_deref();
        let mut wanted = IndexMap::new();
        if let Some(boxes) = &boxes {
            for record in boxes.registry.list() {
                if let Some(summary) = boxes.registry.summary(&record.id).filter(|summary| is_vphone_candidate(summary, &settings, access)) {
                    wanted.insert(summary.id.clone(), summary);
                }
            }
        }
        let gone: Vec<_> = self.hosts.borrow().iter().filter(|(box_id, _)| !wanted.contains_key(*box_id)).map(|(id, host)| (id.clone(), host.clone())).collect();
        for (box_id, host) in gone {
            self.hosts.borrow_mut().shift_remove(&box_id);
            context.remove_host(host.id());
            rt::spawn(async move { host.dispose().await }).detach();
        }
        for (box_id, summary) in wanted {
            let existing = self.hosts.borrow().get(&box_id).cloned();
            if let Some(existing) = existing {
                existing.link_changed();
                continue;
            }
            let host = self.adopt(&box_id, summary);
            self.hosts.borrow_mut().insert(box_id, host.clone());
            context.add_host(host.clone());
            let logger = self.deps.logger.clone();
            rt::spawn(async move {
                if let Err(error) = host.start().await {
                    logger.warn(&format!("[devices] the research host on {} did not start {}", host.label(), error.message()));
                }
            })
            .detach();
        }
    }

    fn adopt(&self, box_id: &str, summary: BoxSummary) -> Rc<VphoneDeviceHost> {
        let runtime = join(&[&devices_runtime_dir(&self.deps.app_dir), "vphone"]);
        let machine_name = summary.byo.as_ref().map_or_else(|| box_id.to_owned(), |byo| byo.name.clone());
        let (boxes, id) = (self.deps.boxes.clone(), box_id.to_owned());
        let link = Rc::new(move || boxes()?.hub.get(&id));
        let (boxes, id) = (self.deps.boxes.clone(), box_id.to_owned());
        let box_info = Rc::new(move || {
            let current = boxes().and_then(|boxes| boxes.registry.summary(&id)).unwrap_or_else(|| summary.clone());
            DeviceHostBoxInfo {
                box_id: id.clone(),
                provider: current.provider.to_string(),
                hourly_usd: Some(0.0),
                started_at: current.ready_at.unwrap_or(current.created_at),
                deadline_at: None,
            }
        });
        let context = |this: Weak<Self>| move || this.upgrade().and_then(|this| this.ctx.borrow().clone());
        let (ctx, id) = (context(self.this.clone()), box_id.to_owned());
        let settings = Rc::new(move || {
            let set = ctx().and_then(|ctx| ctx.settings().research.vphone_hosts.shift_remove(&id));
            set.unwrap_or_else(|| DevicesVphoneHostSettings { enabled: false, iphone_source: None, cloudos_source: None, extra: Default::default() })
        });
        let (ctx, host_id) = (context(self.this.clone()), vphone_host_id(box_id));
        VphoneDeviceHost::new(VphoneHostDeps {
            box_id: box_id.to_owned(),
            machine_name,
            link,
            box_info,
            settings,
            active_leases: Rc::new(move || ctx().map(|ctx| ctx.active_leases(&host_id)).unwrap_or_default()),
            state_dir: join(&[&runtime, box_id]),
            uploads_dir: join(&[&runtime, "uploads"]),
            logger: self.deps.logger.clone(),
        })
    }
}

/// Whether a box is a Mac the owner turned research iPhones on for.
fn is_vphone_candidate(summary: &BoxSummary, settings: &DevicesSettings, access: Option<&dyn DeviceMachineAccess>) -> bool {
    summary.provider == BYO_PROVIDER_ID
        && byo_runs_devices(&summary.id, summary.device_host, access)
        && (summary.kind == BoxKind::Macos || summary.os == Some(BoxOs::Darwin))
        && !matches!(summary.state, BoxState::Destroyed | BoxState::Pairing)
        && settings.research.vphone_hosts.get(&summary.id).is_some_and(|host| host.enabled)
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
        self.ctx.replace(Some(ctx));
        // A machine's visibility or "Device simulators" switch changed: research hosts follow.
        if let Some(unsubscribe) = self.unsubscribe_policies.take() {
            unsubscribe.off();
        }
        let this = self.this.clone();
        let following = self.deps.machine_access.as_ref().map(|access| {
            access.on_change(Rc::new(move || {
                if let Some(this) = this.upgrade() {
                    this.sync();
                }
            }))
        });
        self.unsubscribe_policies.replace(following);
        self.sync();
        Ok(())
    }
    fn settings_changed(&self, _settings: &DevicesSettings) {
        self.sync();
    }
    async fn stop(&self, _options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        for unsubscribe in self.unsubscribes.take() {
            unsubscribe.off();
        }
        if let Some(unsubscribe) = self.unsubscribe_policies.take() {
            unsubscribe.off();
        }
        self.subscribed_to.replace(None);
        let context = self.ctx.take();
        let hosts: Vec<_> = self.hosts.borrow().values().cloned().collect();
        for host in hosts {
            if let Some(context) = &context {
                context.remove_host(host.id());
            }
            let _ = host.dispose().await;
        }
        self.hosts.borrow_mut().clear();
        Ok(())
    }
}

#[cfg(test)]
#[path = "factory_test.rs"]
mod factory_test;
