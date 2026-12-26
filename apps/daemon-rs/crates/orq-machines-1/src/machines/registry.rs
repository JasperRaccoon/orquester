//! Port of apps/daemon/src/machines/registry.ts
//!
//! The machines registry (tailnet machines spec §4.1): one list of the daemon host's tailnet peers and the paired bring-your-own boxes, with the owner's
//! policy for each.
//!
//! - **Sources.** Peers come from the Tailscale LocalAPI ([`TailnetRead`], polled every [`MACHINES_POLL_MS`] and on demand); paired machines from the box
//!   records ([`MachineBoxSource`]); policy from `machines.json` ([`MachinePolicyStore`]), resolved only by `resolve_machine_policy`.
//! - **Matching.** A paired box is linked to its peer by a `machines.json` record keyed `ts:<StableID>` whose `byoBoxId` names it. A box not linked yet
//!   is matched by the evidence the box connection gives: the hostname `orq-agent` reports in its hello, compared with the peer's MagicDNS label and
//!   hostname, for an OS-compatible peer that is online while the box is connected and is not linked to another box. Only a unique candidate matches (two
//!   peers named alike link nothing). The box link does not carry tailnet IPs or a node key, so neither can be compared. A match moves the box's record to
//!   the peer's key (`byoBoxId` keeps the link); a linked peer that left the tailnet is matched again the same way. "Pair over SSH" links the box it
//!   created explicitly ([`MachineRegistry::link_box`]).
//! - **Migration.** A paired box with no record gets `migrated_byo_machine_policy` written once (Ask first, devices from its `deviceHost`, commands and
//!   chats on).
//! - **Effects of a policy.** Capabilities are the source of truth: a box's `deviceHost` flag is kept equal to "may host device simulators" (the devices
//!   code reads it); a machine lent to a chat is given back once it may no longer run commands; [`MachineSshAccessPort::sync`] gets the full set of
//!   Free-use machines with Commands and SSH on; [`MachineAccessPort::on_change`] listeners hear about every policy change. `machines.changed` goes out
//!   only when the owner's list changed.
//!
//! Agents (any principal but `user`) see only [`agent_visible`] machines; the routes enforce it.
use super::store::MachinePolicyStore;
use super::tailscale_peers::{TailnetNode, TailnetRead, TailnetReader};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxNic, BoxSummary, MachineCapability, MachineOs, MachinePolicy, MachineSummary, MachinesResponse, UpdateMachineRequest};
use orq_boxes_service_2::machines::ports::{MachineAccessPort, MachineBoxPolicy, MachinePairingPort, MachineSshAccessPort, MachineTarget, MachineWakePort};
use orq_boxes_service_2::machines::wake::WakeMachineView;
use orq_config_3::config_pkg::{MachineVisibility, StoredBox, StoredMachine};
use rt::console::{Logger, console};
use rt::events::Subscription;
use rt::time::{Timer, now_ms};
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// How often the tailnet is read while the daemon runs.
pub const MACHINES_POLL_MS: i64 = 15_000;
/// A list request re-reads the tailnet when the last read is older than this.
const FRESH_MS: i64 = 5_000;

/// What the registry needs to know about a paired box's live link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineBoxConnection {
    pub connected: bool,
    /// The hostname `orq-agent` reported in its hello.
    pub hostname: String,
    pub os: MachineOs,
    /// Passwordless sudo, Administrator, or running as root.
    pub elevated: bool,
}

/// The box side, over the box service (`wiring.rs`).
#[async_trait(?Send)]
pub trait MachineBoxSource {
    /// Every bring-your-own box record (`provider: "byo"`).
    fn byo_records(&self) -> Vec<Rc<StoredBox>>;
    /// The box's link since its first connect in this process; `None` before.
    fn connection(&self, box_id: &str) -> Option<MachineBoxConnection>;
    /// The box as the box routes show it (its per-chat `ssh_alias`).
    fn summary(&self, box_id: &str) -> Option<BoxSummary>;
    /// A box record or connection changed. The subscription's `off()` ends it.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
    /// Keep the record's "Use for device simulators" flag in step with the policy.
    async fn set_device_host(&self, box_id: &str, device_host: bool) -> Result<()>;
    /// Give back a machine lent to a chat.
    async fn release(&self, box_id: &str) -> Result<()>;
}

/// What [`MachineRegistry::new`] takes. `None` takes the default.
#[derive(Clone)]
pub struct MachineRegistryDeps {
    pub store: Rc<MachinePolicyStore>,
    pub boxes: Rc<dyn MachineBoxSource>,
    pub read_tailnet: TailnetReader,
    /// `machines.changed` with the owner's list.
    pub publish: Rc<dyn Fn(MachinesResponse)>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` is used (default: `console`).
    pub logger: Option<Rc<dyn Logger>>,
    /// Default [`MACHINES_POLL_MS`].
    pub poll_ms: Option<i64>,
}

/// One merged machine, before it is summarized.
struct Merged {
    id: String,
    peer: Option<TailnetNode>,
    r#box: Option<Rc<StoredBox>>,
    stored: Option<StoredMachine>,
    self_: bool,
}

/// Who asks: the owner sees everything; an agent only what it may use, with its chat's aliases.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MachineViewer {
    #[default]
    Owner,
    Agent {
        thread_id: Option<String>,
    },
}

/// Whether an agent may see a machine at all: never the daemon host, never Hidden, never one with every use switched off.
pub fn agent_visible(machine: &MachineSummary) -> bool {
    if machine.self_ == Some(true) || machine.visibility == MachineVisibility::Hidden {
        return false;
    }
    machine.capabilities.devices || machine.capabilities.commands || machine.capabilities.chats
}

/// The registry. Shared as `Rc<MachineRegistry>`.
pub struct MachineRegistry {
    this: Weak<Self>,
    deps: MachineRegistryDeps,
    now: Rc<dyn Fn() -> i64>,
    logger: Rc<dyn Logger>,
    tailnet: RefCell<Option<TailnetRead>>,
    tailnet_at: Cell<i64>,
    reading: RefCell<Option<Promise<()>>>,
    /// Replaced whole by each rebuild: clone the `Rc` out before calling anything.
    merged: RefCell<Rc<Vec<Merged>>>,
    /// Box ids seen in this process: a link to one of them that disappears is a removal.
    seen_boxes: RefCell<IndexSet<String>>,
    /// Machines a "Pair over SSH" call is running for.
    pairing_now: RefCell<IndexSet<String>>,
    pairing: RefCell<Option<Rc<dyn MachinePairingPort>>>,
    wake: RefCell<Option<Rc<dyn MachineWakePort>>>,
    ssh_access: RefCell<Option<Rc<dyn MachineSshAccessPort>>>,
    /// Registration number → listener, in insertion order.
    listeners: RefCell<IndexMap<u64, Rc<dyn Fn()>>>,
    next_listener: Cell<u64>,
    last_published: RefCell<Option<String>>,
    last_policies: RefCell<Option<String>>,
    last_ssh_entries: RefCell<Option<String>>,
    ssh_syncing: Cell<bool>,
    pending_device_host: RefCell<IndexMap<String, bool>>,
    releasing: RefCell<IndexSet<String>>,
    /// Effects that failed: not retried before the next tailnet poll (no hot retry loop).
    failed_effects: RefCell<IndexSet<String>>,
    aliases: RefCell<IndexMap<String, String>>,
    timer: RefCell<Option<Timer>>,
    unsubscribe_boxes: RefCell<Option<Subscription>>,
    rebuild_queued: Cell<bool>,
    stopped: Cell<bool>,
    /// `machines.json` was read: before that nothing is merged (a merge would write over the owner's file).
    started: Cell<bool>,
}
impl MachineRegistry {
    /// An empty registry; nothing is read before [`Self::start`].
    pub fn new(deps: MachineRegistryDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            now: deps.now.clone().unwrap_or_else(|| Rc::new(now_ms)),
            logger: deps.logger.clone().unwrap_or_else(console),
            deps,
            tailnet: RefCell::default(),
            tailnet_at: Cell::new(0),
            reading: RefCell::default(),
            merged: RefCell::default(),
            seen_boxes: RefCell::default(),
            pairing_now: RefCell::default(),
            pairing: RefCell::default(),
            wake: RefCell::default(),
            ssh_access: RefCell::default(),
            listeners: RefCell::default(),
            next_listener: Cell::new(0),
            last_published: RefCell::default(),
            last_policies: RefCell::default(),
            last_ssh_entries: RefCell::default(),
            ssh_syncing: Cell::new(false),
            pending_device_host: RefCell::default(),
            releasing: RefCell::default(),
            failed_effects: RefCell::default(),
            aliases: RefCell::default(),
            timer: RefCell::default(),
            unsubscribe_boxes: RefCell::default(),
            rebuild_queued: Cell::new(false),
            stopped: Cell::new(false),
            started: Cell::new(false),
        })
    }

    // Lifecycle

    /// Load `machines.json`, read the tailnet once and start polling. Call after the box records loaded.
    pub async fn start(&self) {
        todo!()
    }
    /// Stop polling; resolves once a running read ended and queued writes landed.
    pub async fn stop(&self) {
        todo!()
    }
    /// Wire (or unwire) "Pair over SSH".
    pub fn set_pairing(&self, port: Option<Rc<dyn MachinePairingPort>>) {
        self.pairing.replace(port);
        self.rebuild();
    }
    /// Wire (or unwire) Wake-on-LAN.
    pub fn set_wake(&self, port: Option<Rc<dyn MachineWakePort>>) {
        self.wake.replace(port);
        self.rebuild();
    }
    /// Wire (or unwire) the machine-level agent SSH aliases.
    pub fn set_ssh_access(&self, port: Option<Rc<dyn MachineSshAccessPort>>) {
        self.ssh_access.replace(port);
        self.last_ssh_entries.replace(None);
        self.rebuild();
    }
    /// Re-read the tailnet now (one read at a time: a running one is shared), then rebuild. Runs without being awaited; never fails.
    pub fn refresh(&self) -> Promise<()> {
        todo!()
    }
    /// Re-read the tailnet when the last read is older than a few seconds.
    pub async fn ensure_fresh(&self) {
        if (self.now)() - self.tailnet_at.get() > FRESH_MS {
            self.refresh().await;
        }
    }

    // Reads

    /// The list as `viewer` may see it (TS default: [`MachineViewer::Owner`]).
    pub fn list(&self, viewer: &MachineViewer) -> MachinesResponse {
        todo!()
    }
    /// One machine as `viewer` may see it (TS default: [`MachineViewer::Owner`]); `None` when unknown or hidden from `viewer`.
    pub fn get(&self, machine_id: &str, viewer: &MachineViewer) -> Option<MachineSummary> {
        todo!()
    }
    /// What another feature acts on (pairing, wake).
    pub fn target(&self, machine_id: &str) -> Option<MachineTarget> {
        todo!()
    }
    /// Whether any machine is visible to agents (the `list_machines` tool and its instruction line).
    pub fn any_agent_visible(&self) -> bool {
        !self.list(&MachineViewer::Agent { thread_id: None }).machines.is_empty()
    }
    /// The current policy of a machine (stored, else the migration rule or the new-peer default).
    pub fn policy_of(&self, machine_id: &str) -> Option<MachinePolicy> {
        todo!()
    }

    // Writes (the routes check who asks)

    /// Persist a policy change for one machine (owner only; validated by the route); its summary afterwards, or `None` when unknown. `change.ssh`:
    /// `Some(None)` clears a field; `ssh_alias` is the store's `alias` (TS takes the store's names here).
    pub async fn update_policy(&self, machine_id: &str, change: UpdateMachineRequest) -> Result<Option<MachineSummary>> {
        todo!()
    }
    /// After a paired machine was removed, or to forget an unpaired peer's policy: back to the new-peer default.
    pub async fn reset_machine(&self, machine_id: &str) -> Result<()> {
        todo!()
    }
    /// "Pair over SSH" created `box_id` for `machine_id`: link them now, before `orq-agent` connects.
    pub async fn link_box(&self, machine_id: &str, box_id: &str) -> Result<()> {
        todo!()
    }
    /// Mark a "Pair over SSH" run (its machine reads `pairing`); false when one runs already.
    pub fn begin_pairing(&self, machine_id: &str) -> bool {
        if !self.pairing_now.borrow_mut().insert(machine_id.to_owned()) {
            return false;
        }
        self.rebuild();
        true
    }
    /// The run ended.
    pub fn end_pairing(&self, machine_id: &str) {
        self.pairing_now.borrow_mut().shift_remove(machine_id);
        self.rebuild();
    }
    pub fn pairing_port(&self) -> Option<Rc<dyn MachinePairingPort>> {
        self.pairing.borrow().clone()
    }
    pub fn wake_port(&self) -> Option<Rc<dyn MachineWakePort>> {
        self.wake.borrow().clone()
    }
    /// Every listed machine as the wake chooses senders and targets (the daemon's own host included).
    pub fn wake_machines(&self) -> Vec<WakeMachineView> {
        todo!()
    }
    /// A paired machine's box reported its NICs (hello or `sys.nics`): keep the wired ones in its record's `wol` (`merge_wol_nics`), which stays while the
    /// machine is offline. A box that is not a paired machine is ignored; nothing is written when nothing changed. The list is rebuilt either way: a
    /// sender's new address changes what can be woken. Never fails.
    pub async fn record_nics(&self, box_id: &str, nics: &[BoxNic]) {
        todo!()
    }

    // The merge

    /// Merge the sources into the list, persist what the merge decided (links, re-keys, migrations, removals) and run the effects of the policies.
    /// Synchronous over cached sources, so [`MachineAccessPort`] answers from current records; the store write is best-effort (a read-only store keeps
    /// deciding the same way every time).
    pub fn rebuild(&self) {
        if !self.started.get() {
            return;
        }
        todo!()
    }
}
impl MachineAccessPort for MachineRegistry {
    fn policy_of_box(&self, box_id: &str) -> Option<MachineBoxPolicy> {
        todo!()
    }
    fn allows_box(&self, box_id: &str, capability: MachineCapability) -> bool {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
}
