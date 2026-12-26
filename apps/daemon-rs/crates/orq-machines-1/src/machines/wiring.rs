//! Port of apps/daemon/src/machines/wiring.ts
//!
//! The machines registry in the running daemon (tailnet machines spec §4.1): built after the box wiring, started after the box records loaded, routes on
//! both transports.
//!
//! Discovery needs no plugin: tailnet peers are listed whether or not Ephemeral AI VMs is on; paired machines come from the box records, which load
//! either way. Pairing needs the plugin.
//!
//! The feature ports are wired in here (`registry.set_pairing`, `registry.set_ssh_access`); boxes and devices read `registry` as their
//! [`MachineAccessPort`]. So is Wake-on-LAN (`registry.set_wake`, `wake.rs`): it needs only the box links, whose NIC reports (hello, then `sys.nics`) are
//! kept in each paired machine's record.
use super::registry::MachineRegistry;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_boxes_lends_1::boxes::wiring::DaemonBoxes;
use orq_boxes_service_1::boxes::tailscale::local::LocalTailscale;
use orq_boxes_service_2::machines::ports::MachineAccessPort;
use orq_boxes_service_2::machines::wake::LocalWakeSender;
use orq_contracts_1::mcp::daemon_api_contract::MachineWakeToolPort;
use orq_root_3::broadcaster::EventPublisher;
use rt::console::Logger;
use rt::events::Subscription;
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
    /// The daemon's own host as a Wake-on-LAN sender (default: its real network interfaces).
    pub local_wake: Option<Rc<dyn LocalWakeSender>>,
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
    deps: DaemonMachinesDeps,
    logger: Rc<dyn Logger>,
    state: Rc<WiringState>,
    off_access: Subscription,
    off_nic_links: Subscription,
}

/// Shared with the listeners.
#[derive(Default)]
struct WiringState {
    /// Box id → its NIC listener (one per box link, which stays valid across reconnects).
    nic_listeners: RefCell<IndexMap<String, Subscription>>,
    started: Cell<bool>,
    agent_visible: Cell<bool>,
}
impl DaemonMachines {
    /// After the box records loaded ([`DaemonBoxes::start`]).
    pub async fn start(&self) {
        todo!()
    }
    /// One transport's machines routes.
    pub fn register_routes(&self, app: &Fastify) {
        todo!()
    }
    /// Polling stops, the ports are unwired and queued `machines.json` writes land.
    pub async fn stop(&self) {
        todo!()
    }
}

/// Build the registry over the box wiring and wire its ports; nothing is read before [`DaemonMachines::start`].
pub fn create_daemon_machines(deps: DaemonMachinesDeps) -> Rc<DaemonMachines> {
    todo!()
}
