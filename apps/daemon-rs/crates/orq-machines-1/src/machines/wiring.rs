//! Port of apps/daemon/src/machines/wiring.ts
//!
//! The machines registry in the running daemon: built after the box wiring, started after the box records loaded, routes on
//! both transports.
//!
//! Discovery needs no plugin: tailnet peers are listed whether or not Ephemeral AI VMs is on; paired machines come from the box records, which load
//! either way. Pairing needs the plugin.
//!
//! The feature ports are wired in here (`registry.set_pairing`, `registry.set_ssh_access`); boxes and devices read `registry` as their
//! [`MachineAccessPort`]. So is Wake-on-LAN (`registry.set_wake`, `wake.rs`): it needs only the box links, whose NIC reports (hello, then `sys.nics`) are
//! kept in each paired machine's record.
use super::pairing::{MachinePairingDeps, PairingRoute, create_machine_pairing};
use super::registry::{MachineBoxConnection, MachineBoxSource, MachineRegistry, MachineRegistryDeps, MachineViewer};
use super::restart::{RestartMachine, restart_machine};
use super::routes::{MachineRemoval, MachineRoutesDeps, register_machine_routes, wake_approved_for_agent};
use super::store::{MachinePolicyStore, MachinePolicyStoreOptions};
use super::tailscale_peers::{TailnetReaderOptions, create_tailnet_reader};
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BOX_NICS_EVENT, BoxDestroyedReason, BoxLocalTailscale, BoxNic, BoxProviderId, BoxSummary, MACHINES_CHANGED_EVENT, MACHINES_CHANNEL, RemoveByoMachineResponse,
    WakeMachineResponse, machine_os_of_box,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxRegistry};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_service_1::boxes::tailscale::local::{LocalTailscale, LocalTailscaleReadOptions};
use orq_boxes_service_2::boxes::hub::BoxHubServer;
use orq_boxes_service_2::boxes::service::BoxService;
use orq_boxes_service_2::machines::ports::MachineAccessPort;
use orq_boxes_service_2::machines::wake::{MachineWake, MachineWakeDeps, create_local_wake_sender};
use orq_config_3::config_pkg::{StoredBox, machines_store_path};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, MachineWakeToolPort};
use orq_root_3::broadcaster::EventPublisher;
use rt::console::{Logger, console};
use rt::events::Subscription;
use rt::{Error, LocalBoxFuture, Result, json};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The argument of [`create_daemon_machines`].
#[derive(Clone)]
pub struct DaemonMachinesDeps {
    /// The appdir base.
    pub base_dir: String,
    pub boxes: Rc<DaemonBoxes>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// The daemon's one [`LocalTailscale`] (read only here): pairing prefers the tailnet HTTPS URL.
    pub local_tailscale: Option<Rc<dyn LocalTailscale>>,
    /// Whether any machine is visible to agents changed: `list_machines` and its instruction line follow it. Called only after
    /// [`DaemonMachines::start`] (the daemon's boot refresh covers the start).
    pub agent_tools_changed: Option<Rc<dyn Fn()>>,
    /// `warn` and `error` are used (default: `console`).
    pub logger: Option<Rc<dyn Logger>>,
}

/// The machines feature. Shared as `Rc<DaemonMachines>`.
pub struct DaemonMachines {
    pub registry: Rc<MachineRegistry>,
    /// What boxes, devices and agent tools enforce.
    pub access: Rc<dyn MachineAccessPort>,
    /// `wake_machine`'s wake of an Ask-first machine after its card (`DaemonApi::machine_wake_approved`).
    pub wake_tools: Rc<dyn MachineWakeToolPort>,
    logger: Rc<dyn Logger>,
    source: Rc<BoxSource>,
    nics: Rc<NicReports>,
    access_state: Rc<AccessState>,
    off_access: Subscription,
    off_nic_links: Subscription,
}

/// Whether any machine is visible to agents, as `agent_tools_changed` was last told.
#[derive(Default)]
struct AccessState {
    started: Cell<bool>,
    agent_visible: Cell<bool>,
}

/// The box service and hub as the registry and the routes use them.
struct BoxSource {
    service: Rc<BoxService>,
    hub: Rc<dyn BoxHubServer>,
}
#[async_trait(?Send)]
impl MachineBoxSource for BoxSource {
    fn byo_records(&self) -> Vec<Rc<StoredBox>> {
        self.service.registry.list().into_iter().filter(|record| record.provider == BoxProviderId::Byo.as_str()).collect()
    }
    fn connection(&self, box_id: &str) -> Option<MachineBoxConnection> {
        let connection = self.hub.get(box_id)?;
        let sys = connection.sys();
        Some(MachineBoxConnection {
            connected: connection.connected(),
            hostname: sys.hostname.clone(),
            os: machine_os_of_box(sys.os),
            elevated: sys.can_elevate || sys.is_root,
        })
    }
    fn summary(&self, box_id: &str) -> Option<BoxSummary> {
        self.service.registry.summary(box_id)
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let changed = listener.clone();
        let off_records = self.service.registry.on_change(Rc::new(move |_| changed()));
        let off_links = self.hub.on_connection_change(Rc::new(move |_, _| listener()));
        Subscription::new(move || {
            off_records.off();
            off_links.off();
        })
    }
    async fn set_device_host(&self, box_id: &str, device_host: bool) -> Result<()> {
        self.service.byo.update(box_id, &json!({ "deviceHost": device_host })).await?;
        Ok(())
    }
    /// One of the owner's machines lent to a chat is given back, never destroyed.
    async fn release(&self, box_id: &str) -> Result<()> {
        self.service.destroy_box(box_id, BoxDestroyedReason::Deleted, None).await?;
        Ok(())
    }
}
#[async_trait(?Send)]
impl MachineRemoval for BoxSource {
    async fn remove_box(&self, box_id: &str) -> Result<RemoveByoMachineResponse> {
        self.service.byo.remove(box_id).await
    }
    fn pairing_enabled(&self) -> bool {
        self.service.enabled()
    }
}

/// Wake-on-LAN: each paired machine's NIC reports go into its record; the registry ignores boxes that are not paired machines.
struct NicReports {
    connection: BoxConnectionOf,
    record: RecordNics,
    /// Box id → its NIC listener (one per connected box: a destroyed box never links again).
    listeners: RefCell<IndexMap<String, Subscription>>,
}
/// The hub's connection of a box id.
type BoxConnectionOf = Rc<dyn Fn(&str) -> Option<Rc<dyn BoxConnection>>>;
/// A box id and the NICs its box reported.
type RecordNics = Rc<dyn Fn(&str, Vec<BoxNic>)>;
impl NicReports {
    fn new(connection: BoxConnectionOf, record: RecordNics) -> Rc<Self> {
        Rc::new(Self { connection, record, listeners: RefCell::default() })
    }
    fn on_connection_change(&self, box_id: &str, connected: bool) {
        if connected { self.watch(box_id) } else { self.unwatch(box_id) }
    }
    fn watch(&self, box_id: &str) {
        let Some(connection) = (self.connection)(box_id) else { return };
        if !self.listeners.borrow().contains_key(box_id) {
            let (connection_of, record, id) = (self.connection.clone(), self.record.clone(), box_id.to_owned());
            let listener = connection.on_event(
                BOX_NICS_EVENT,
                Rc::new(move |_| {
                    if let Some(nics) = connection_of(&id).and_then(|connection| connection.nics()) {
                        record(&id, nics);
                    }
                }),
            );
            self.listeners.borrow_mut().insert(box_id.to_owned(), listener);
        }
        if let Some(nics) = connection.nics() {
            (self.record)(box_id, nics);
        }
    }
    fn unwatch(&self, box_id: &str) {
        let listener = self.listeners.borrow_mut().shift_remove(box_id);
        if let Some(listener) = listener {
            listener.off();
        }
    }
}

struct WakeTools {
    registry: Rc<MachineRegistry>,
}
#[async_trait(?Send)]
impl MachineWakeToolPort for WakeTools {
    async fn wake_approved(&self, machine_id: &str, thread_id: &str) -> Result<DaemonOutcome<WakeMachineResponse>> {
        wake_approved_for_agent(&self.registry, machine_id, thread_id).await
    }
}

impl DaemonMachines {
    /// After the box records loaded ([`DaemonBoxes::start`]).
    pub async fn start(&self) {
        self.registry.start().await;
        self.access_state.agent_visible.set(self.registry.any_agent_visible());
        self.access_state.started.set(true);
        // Machines that connected before the registry read machines.json.
        for record in self.source.byo_records() {
            if self.source.hub.get(&record.id).is_some_and(|connection| connection.connected()) {
                self.nics.watch(&record.id);
            }
        }
    }
    /// One transport's machines routes.
    pub fn register_routes(&self, app: &Fastify) {
        let hub = self.source.hub.clone();
        register_machine_routes(
            app,
            MachineRoutesDeps {
                registry: self.registry.clone(),
                boxes: self.source.clone(),
                restart: Some(Rc::new(move |machine| {
                    let link = machine.box_id.as_deref().filter(|box_id| !box_id.is_empty()).and_then(|box_id| hub.get(box_id));
                    Box::pin(async move { Ok(restart_machine(RestartMachine::from(&machine), link.as_deref()).await) })
                })),
                logger: Some(self.logger.clone()),
            },
        );
    }
    /// Polling stops, the ports are unwired and queued `machines.json` writes land.
    pub async fn stop(&self) {
        self.off_access.off();
        self.off_nic_links.off();
        for listener in self.nics.listeners.take().into_values() {
            listener.off();
        }
        self.registry.set_wake(None);
        self.registry.set_pairing(None);
        self.registry.set_ssh_access(None);
        self.source.service.set_machine_access(None);
        self.registry.stop().await;
    }
}

/// Build the registry over the box wiring and wire its ports; nothing is read before [`DaemonMachines::start`].
pub fn create_daemon_machines(deps: DaemonMachinesDeps) -> Rc<DaemonMachines> {
    let logger = deps.logger.unwrap_or_else(console);
    let (service, hub) = (deps.boxes.service.clone(), deps.boxes.hub.clone());
    let source = Rc::new(BoxSource { service: service.clone(), hub: hub.clone() });
    let broadcaster = deps.broadcaster;
    let registry = MachineRegistry::new(MachineRegistryDeps {
        store: MachinePolicyStore::new(MachinePolicyStoreOptions { path: machines_store_path(&deps.base_dir), logger: Some(logger.clone()) }),
        boxes: source.clone(),
        read_tailnet: create_tailnet_reader(TailnetReaderOptions::default()),
        publish: Rc::new(move |payload| broadcaster.publish(MACHINES_CHANNEL, MACHINES_CHANGED_EVENT, json::to_value(&payload))),
        now: None,
        logger: Some(logger.clone()),
        poll_ms: None,
    });
    service.set_machine_access(Some(registry.clone()));
    // The feature ports: machine-level agent SSH aliases (boxes/agent_ssh) and pair over SSH.
    registry.set_ssh_access(Some(deps.boxes.machine_ssh_access.clone()));
    registry.set_pairing(Some(create_machine_pairing(MachinePairingDeps {
        byo: service.byo.clone(),
        byo_route: Rc::new(move || {
            let route = service.settings.route(Some(BoxProviderId::Byo))?;
            Ok(PairingRoute { mode: route.mode, daemon_url: route.daemon_url })
        }),
        local_tailscale: deps.local_tailscale.map(|tailscale| -> Rc<dyn Fn() -> LocalBoxFuture<'static, BoxLocalTailscale>> {
            Rc::new(move || {
                let tailscale = tailscale.clone();
                Box::pin(async move { tailscale.state(LocalTailscaleReadOptions::default()).await })
            })
        }),
        summarize: {
            let registry = registry.clone();
            Rc::new(move |machine_id| {
                registry.get(machine_id, &MachineViewer::Owner).ok_or_else(|| Error::new(format!("unknown machine {machine_id}")))
            })
        },
        link_box: {
            let registry = registry.clone();
            Some(Rc::new(move |machine_id, box_id| {
                let registry = registry.clone();
                Box::pin(async move { registry.link_box(&machine_id, &box_id).await })
            }))
        },
        home: None,
        local_user: None,
        ssh_binary: None,
        run: None,
        temp_dir: None,
        logger: logger.clone(),
    })));
    registry.set_wake(Some(MachineWake::new(MachineWakeDeps {
        machines: {
            let registry = registry.clone();
            Rc::new(move || registry.wake_machines())
        },
        connection: {
            let hub = hub.clone();
            Rc::new(move |box_id| hub.get(box_id))
        },
        local: Some(create_local_wake_sender()),
    })));

    let (links, recorder) = (hub.clone(), registry.clone());
    let nics = NicReports::new(
        Rc::new(move |box_id| links.get(box_id)),
        Rc::new(move |box_id, nics| {
            let (registry, box_id) = (recorder.clone(), box_id.to_owned());
            rt::spawn(async move { registry.record_nics(&box_id, &nics).await }).detach();
        }),
    );
    let watched = nics.clone();
    let off_nic_links = hub.on_connection_change(Rc::new(move |box_id, connected| watched.on_connection_change(box_id, connected)));

    let access_state = Rc::new(AccessState::default());
    let (state, visible, agent_tools_changed) = (access_state.clone(), registry.clone(), deps.agent_tools_changed);
    let off_access = registry.on_change(Rc::new(move || {
        if !state.started.get() {
            return;
        }
        let now = visible.any_agent_visible();
        if state.agent_visible.replace(now) == now {
            return;
        }
        if let Some(changed) = &agent_tools_changed {
            changed();
        }
    }));

    Rc::new(DaemonMachines {
        access: registry.clone(),
        wake_tools: Rc::new(WakeTools { registry: registry.clone() }),
        registry,
        logger,
        source,
        nics,
        access_state,
        off_access,
        off_nic_links,
    })
}

#[cfg(test)]
#[path = "wiring_test.rs"]
mod wiring_test;
