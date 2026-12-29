//! Port of apps/daemon/src/machines/registry.ts
//!
//! The machines registry: one list of the daemon host's tailnet peers and the paired bring-your-own boxes, with the owner's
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
use orq_api_5::api_pkg::{
    BoxNic, BoxOs, BoxProviderId, BoxPurpose, BoxState, MACHINE_CAPABILITIES, MachineCapabilities, MachineCapability, MachineOs,
    MachinePolicy, MachineProblem, MachineProblemCode, MachineSshOverrides, MachineState, MachineSudoInfo, MachineSummary, MachineWakeInfo,
    MachinesResponse, TAILNET_MACHINE_ID_PREFIX, UpdateMachineRequest, agent_ssh_alias_name, box_machine_id, machine_os_of_box,
    resolve_machine_policy, tailnet_machine_id,
};
use orq_boxes_providers_2::boxes::providers::byo::byo_machine_idle;
use orq_boxes_service_2::machines::ports::{
    MachineAccessPort, MachineBoxPolicy, MachinePairingPort, MachineSshAccessEntry, MachineSshAccessPort, MachineSshAlias, MachineTarget,
    MachineWakeOptions,
    MachineWakePort,
};
use orq_boxes_service_2::machines::wake::{WakeMachineView, merge_wol_nics};
use orq_config_3::config_pkg::{ByoMachineBox, MachineVisibility, StoredBox, StoredMachine, StoredMachineCapabilities, StoredMachineSsh};
use rt::console::{Logger, console};
use rt::events::Subscription;
use rt::intl::locale_compare;
use rt::promise::after_microtasks;
use rt::tick::next_tick;
use rt::time::{Timer, now_ms, set_interval};
use rt::{Promise, Result, date, json, re};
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
    unsubscribe_ssh_access: RefCell<Option<Subscription>>,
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
            unsubscribe_ssh_access: RefCell::default(),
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
        self.stopped.set(false);
        self.deps.store.load().await;
        self.started.set(true);
        let this = self.this.clone();
        let changed = self.deps.boxes.on_change(Rc::new(move || {
            if let Some(this) = this.upgrade() {
                this.queue_rebuild();
            }
        }));
        self.unsubscribe_boxes.replace(Some(changed));
        self.refresh().await;
        let this = self.this.clone();
        let timer = set_interval(self.deps.poll_ms.unwrap_or(MACHINES_POLL_MS), move || {
            if let Some(this) = this.upgrade() {
                this.refresh().detach();
            }
        });
        self.timer.replace(Some(timer.unref()));
    }
    /// Stop polling; resolves once a running read ended and queued writes landed.
    pub async fn stop(&self) {
        self.stopped.set(true);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some(boxes) = self.unsubscribe_boxes.take() {
            boxes.off();
        }
        let reading = self.reading.borrow().clone();
        if let Some(reading) = reading {
            reading.await;
        }
        self.deps.store.flush().await;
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
        let this = self.this.clone();
        let changed = port.as_ref().map(|port| {
            port.on_change(Rc::new(move || {
                if let Some(this) = this.upgrade() {
                    this.queue_rebuild();
                }
            }))
        });
        if let Some(before) = self.unsubscribe_ssh_access.replace(changed) {
            before.off();
        }
        self.ssh_access.replace(port);
        self.last_ssh_entries.replace(None);
        self.rebuild();
    }
    /// Re-read the tailnet now (one read at a time: a running one is shared), then rebuild. Runs without being awaited; never fails.
    pub fn refresh(&self) -> Promise<()> {
        if let Some(reading) = &*self.reading.borrow() {
            return reading.clone();
        }
        let Some(this) = self.this.upgrade() else { return Promise::resolved(()) };
        let reading = rt::spawn(async move {
            let read = (this.deps.read_tailnet)().await;
            // Never within the caller's own turn: `reading` is set by then.
            after_microtasks(1).await;
            match read {
                Ok(read) => {
                    this.tailnet.replace(Some(read));
                    this.tailnet_at.set((this.now)());
                }
                Err(error) => this.logger.warn(&format!("[machines] reading the tailnet failed {}", error.message())),
            }
            this.failed_effects.borrow_mut().clear();
            if !this.stopped.get() {
                this.rebuild();
            }
            this.reading.replace(None);
        });
        self.reading.replace(Some(reading.clone()));
        reading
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
        let owner = *viewer == MachineViewer::Owner;
        let all = self.merged().iter().map(|machine| self.summarize(machine, viewer)).collect::<Vec<_>>();
        let machines = if owner { all } else { all.into_iter().filter(agent_visible).collect() };
        let problems = match &*self.tailnet.borrow() {
            Some(TailnetRead::Failed { problem }) if owner => vec![problem.clone()],
            _ => vec![],
        };
        MachinesResponse { machines, problems }
    }
    /// One machine as `viewer` may see it (TS default: [`MachineViewer::Owner`]); `None` when unknown or hidden from `viewer`.
    pub fn get(&self, machine_id: &str, viewer: &MachineViewer) -> Option<MachineSummary> {
        let merged = self.merged();
        let summary = self.summarize(find(&merged, machine_id)?, viewer);
        (*viewer == MachineViewer::Owner || agent_visible(&summary)).then_some(summary)
    }
    /// What another feature acts on (pairing, wake).
    pub fn target(&self, machine_id: &str) -> Option<MachineTarget> {
        let merged = self.merged();
        let machine = find(&merged, machine_id)?;
        let peer = machine.peer.as_ref();
        Some(MachineTarget {
            machine_id: machine.id.clone(),
            name: name_of(machine),
            dns_name: peer.and_then(|peer| peer.dns_name.clone()),
            tailnet_ips: peer.map(|peer| peer.tailnet_ips.clone()).unwrap_or_default(),
            os: self.os_of(machine),
            box_id: machine.r#box.as_ref().map(|r#box| r#box.id.clone()),
            ssh: ssh_overrides(machine.stored.as_ref()),
        })
    }
    /// Whether any machine is visible to agents (the `list_machines` tool and its instruction line).
    pub fn any_agent_visible(&self) -> bool {
        !self.list(&MachineViewer::Agent { thread_id: None }).machines.is_empty()
    }

    // Writes (the routes check who asks)

    /// Persist a policy change for one machine (owner only; validated by the route); its summary afterwards, or `None` when unknown. `change.ssh`:
    /// `Some(None)` clears a field; `ssh_alias` is the store's `alias` (TS takes the store's names here).
    pub async fn update_policy(&self, machine_id: &str, change: UpdateMachineRequest) -> Result<Option<MachineSummary>> {
        let merged = self.merged();
        let Some(machine) = find(&merged, machine_id) else { return Ok(None) };
        let current = policy(machine);
        let at = date::iso((self.now)());
        let box_id = machine.r#box.as_ref().map(|r#box| r#box.id.clone());
        let write = |records: &mut IndexMap<String, StoredMachine>| {
            let record = records.entry(machine_id.to_owned()).or_default();
            if change.visibility.is_some() {
                // Chosen again: the stored value this build could not read must not replace the choice.
                record.unreadable.retain(|field, _| field != "visibility");
            }
            if change.visibility.is_some() || change.capabilities.is_some() {
                record.visibility = Some(change.visibility.unwrap_or(current.visibility).as_str().to_owned());
                let mut capabilities = current.capabilities;
                for capability in MACHINE_CAPABILITIES {
                    if let Some(on) = change.capabilities.and_then(|changed| changed.get(*capability)) {
                        capabilities.set(*capability, on);
                    }
                }
                record.capabilities = Some(stored_capabilities(record.capabilities.take(), capabilities));
            }
            if let Some(change) = change.ssh {
                let mut ssh = record.ssh.take().unwrap_or_default();
                ssh.user = change.user.unwrap_or(ssh.user);
                ssh.port = change.port.unwrap_or(ssh.port);
                ssh.identity_file = change.identity_file.unwrap_or(ssh.identity_file);
                ssh.alias = change.ssh_alias.unwrap_or(ssh.alias);
                record.ssh = Some(ssh).filter(|ssh| *ssh != StoredMachineSsh::default());
            }
            if box_id.is_some() {
                record.byo_box_id = box_id;
            }
            record.updated_at = Some(at);
            true
        };
        self.deps.store.update(write).await?;
        self.rebuild();
        Ok(self.get(machine_id, &MachineViewer::Owner))
    }
    /// After a paired machine was removed, or to forget an unpaired peer's policy: back to the new-peer default.
    pub async fn reset_machine(&self, machine_id: &str) -> Result<()> {
        let reset = |records: &mut IndexMap<String, StoredMachine>| {
            let known = records.contains_key(machine_id);
            forget(records, machine_id);
            known
        };
        self.deps.store.update(reset).await?;
        self.rebuild();
        Ok(())
    }
    /// "Pair over SSH" created `box_id` for `machine_id`: link them now, before `orq-agent` connects.
    pub async fn link_box(&self, machine_id: &str, box_id: &str) -> Result<()> {
        let link = |records: &mut IndexMap<String, StoredMachine>| {
            records.retain(|id, record| id == machine_id || record.byo_box_id.as_deref() != Some(box_id));
            records.entry(machine_id.to_owned()).or_default().byo_box_id = Some(box_id.to_owned());
            true
        };
        self.deps.store.update(link).await?;
        self.rebuild();
        Ok(())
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
        let view = |machine: &Merged| WakeMachineView {
            machine_id: machine.id.clone(),
            name: name_of(machine),
            self_: machine.self_,
            os: self.os_of(machine),
            visibility: policy(machine).visibility,
            box_id: machine.r#box.as_ref().map(|r#box| r#box.id.clone()),
            wol: machine.stored.as_ref().and_then(|stored| stored.wol.clone()),
        };
        self.merged().iter().map(view).collect()
    }
    /// A paired machine's box reported its NICs (hello or `sys.nics`): keep the wired ones in its record's `wol` (`merge_wol_nics`), which stays while the
    /// machine is offline. A box that is not a paired machine is ignored; nothing is written when nothing changed. The list is rebuilt either way: a
    /// sender's new address changes what can be woken. Never fails.
    pub async fn record_nics(&self, box_id: &str, nics: &[BoxNic]) {
        if !self.started.get() || self.stopped.get() {
            return;
        }
        let id_of = || self.merged().iter().find(|machine| is_box(machine, box_id)).map(|machine| machine.id.clone());
        let machine_id = id_of().or_else(|| {
            // A box paired since the last merge.
            self.rebuild();
            id_of()
        });
        let Some(machine_id) = machine_id else { return };
        let keep = |records: &mut IndexMap<String, StoredMachine>| {
            let known = records.get(&machine_id).and_then(|record| record.wol.as_ref());
            let Some(wol) = merge_wol_nics(known, nics, &date::iso((self.now)())) else { return false };
            records.entry(machine_id.clone()).or_default().wol = Some(wol);
            true
        };
        if let Err(error) = self.deps.store.update(keep).await {
            self.logger.warn(&format!("[machines] could not save {machine_id}'s network adapters {}", error.message()));
        }
        if !self.stopped.get() {
            self.rebuild();
        }
    }

    // The merge

    /// Merge the sources into the list, persist what the merge decided (links, re-keys, migrations, removals) and run the effects of the policies.
    /// Synchronous over cached sources, so [`MachineAccessPort`] answers from current records; the store write is best-effort (a read-only store keeps
    /// deciding the same way every time).
    pub fn rebuild(&self) {
        if !self.started.get() {
            return;
        }
        let mut records = self.deps.store.all();
        let boxes: Vec<Rc<StoredBox>> = self.deps.boxes.byo_records().into_iter().filter(|r#box| r#box.provider == BoxProviderId::Byo.as_str()).collect();
        let box_by_id: IndexMap<&str, &Rc<StoredBox>> = boxes.iter().map(|r#box| (r#box.id.as_str(), r#box)).collect();
        let status = match &*self.tailnet.borrow() {
            Some(TailnetRead::Ok { status, .. }) => Some(status.clone()),
            _ => None,
        };
        let peers: &[TailnetNode] = status.as_ref().map_or(&[], |status| &status.peers);
        let peer_by_id: IndexMap<String, &TailnetNode> = peers.iter().map(|peer| (peer_machine_id(peer), peer)).collect();
        let mut changed = false;

        // Links a removed box left behind (a box this process saw that is gone now).
        let gone = |record: &StoredMachine| {
            linked_box(record).is_some_and(|box_id| !box_by_id.contains_key(box_id) && self.seen_boxes.borrow().contains(box_id))
        };
        let left: Vec<String> = records.iter().filter(|(_, record)| gone(record)).map(|(id, _)| id.clone()).collect();
        for id in &left {
            forget(&mut records, id);
            changed = true;
        }
        self.seen_boxes.borrow_mut().extend(boxes.iter().map(|r#box| r#box.id.clone()));

        // Box id → the record id linking it (the first one; duplicates are dropped).
        let mut link_of: IndexMap<String, String> = IndexMap::new();
        for (id, record) in &mut records {
            let Some(box_id) = linked_box(record).filter(|box_id| box_by_id.contains_key(box_id)).map(str::to_owned) else { continue };
            if link_of.contains_key(&box_id) {
                // A second record naming the same box keeps its policy but not the link.
                record.byo_box_id = None;
                record.note_keys();
                changed = true;
                continue;
            }
            link_of.insert(box_id, id.clone());
        }

        // Match boxes not linked to a peer that is on the tailnet now (only with a fresh peer list).
        if status.is_some() {
            let mut taken_peers: IndexSet<String> = link_of.values().filter(|id| peer_by_id.contains_key(*id)).cloned().collect();
            for r#box in &boxes {
                let linked = link_of.get(&r#box.id).cloned();
                if linked.as_ref().is_some_and(|linked| peer_by_id.contains_key(linked)) {
                    continue;
                }
                let Some(link) = self.deps.boxes.connection(&r#box.id) else { continue };
                let key = host_key(&link.hostname);
                if key.is_empty() {
                    continue;
                }
                let mut candidates = peers.iter().filter(|peer| {
                    !taken_peers.contains(&peer_machine_id(peer))
                        && os_compatible(peer.os, link.os)
                        && (!link.connected || peer.online)
                        && peer_has_key(peer, &key)
                });
                let (Some(peer), None) = (candidates.next(), candidates.next()) else { continue };
                let peer_id = peer_machine_id(peer);
                let from_box = linked.as_ref().and_then(|linked| records.get(linked)).cloned();
                let record = moved(from_box, records.get(&peer_id).cloned(), &r#box.id);
                records.insert(peer_id.clone(), record);
                if let Some(linked) = &linked {
                    records.shift_remove(linked);
                }
                link_of.insert(r#box.id.clone(), peer_id.clone());
                taken_peers.insert(peer_id);
                changed = true;
            }
        }

        // Paired boxes with no record yet: the migration rule, written once.
        for r#box in &boxes {
            let migrated = resolve_machine_policy(None, Some(ByoMachineBox { device_host: r#box.device_host }));
            let migrate = |record: &mut StoredMachine| {
                record.visibility = Some(migrated.visibility.as_str().to_owned());
                record.capabilities = Some(stored_capabilities(record.capabilities.take(), migrated.capabilities));
            };
            if let Some(id) = link_of.get(&r#box.id) {
                if let Some(record) = records.get_mut(id).filter(|record| record.visibility.is_none()) {
                    migrate(record);
                    changed = true;
                }
                continue;
            }
            let Ok(id) = box_machine_id(&r#box.id) else { continue };
            let record = records.entry(id.clone()).or_default();
            migrate(record);
            record.byo_box_id = Some(r#box.id.clone());
            link_of.insert(r#box.id.clone(), id);
            changed = true;
        }

        // The list: the daemon's own machine, every peer, then paired boxes with no peer now.
        let box_of_record: IndexMap<&str, &Rc<StoredBox>> =
            link_of.iter().filter_map(|(box_id, id)| Some((id.as_str(), *box_by_id.get(box_id.as_str())?))).collect();
        let entry = |id: &str, peer: Option<&TailnetNode>, r#box: Option<&Rc<StoredBox>>, self_: bool| Merged {
            id: id.to_owned(),
            peer: peer.cloned(),
            r#box: r#box.cloned(),
            stored: records.get(id).cloned(),
            self_,
        };
        let mut merged: Vec<Merged> = vec![];
        if let Some(self_) = status.as_ref().and_then(|status| status.self_.as_ref()) {
            merged.push(entry(&peer_machine_id(self_), Some(self_), None, true));
        }
        merged.extend(peer_by_id.iter().map(|(id, peer)| entry(id, Some(peer), box_of_record.get(id.as_str()).copied(), false)));
        let unmatched = box_of_record.iter().filter(|(id, _)| !peer_by_id.contains_key(**id));
        merged.extend(unmatched.map(|(id, r#box)| entry(id, None, Some(r#box), false)));
        self.merged.replace(Rc::new(merged));
        self.aliases.replace(machine_aliases(&self.merged()));

        if changed {
            let (store, logger) = (self.deps.store.clone(), self.logger.clone());
            rt::spawn(async move {
                // Replace with the merge's view, keeping anything written meanwhile for ids it did not touch.
                let replace = |current: &mut IndexMap<String, StoredMachine>| {
                    current.retain(|id, _| records.contains_key(id));
                    current.extend(records);
                    true
                };
                if let Err(error) = store.update(replace).await {
                    logger.warn(&format!("[machines] could not save machine links {}", error.message()));
                }
            })
            .detach();
        }
        self.apply_effects();
    }

    /// A rebuild once the current synchronous work ended, however many asked for one.
    fn queue_rebuild(&self) {
        if self.rebuild_queued.replace(true) {
            return;
        }
        let this = self.this.clone();
        next_tick(move || {
            let Some(this) = this.upgrade() else { return };
            this.rebuild_queued.set(false);
            if !this.stopped.get() {
                this.rebuild();
            }
        });
    }

    fn merged(&self) -> Rc<Vec<Merged>> {
        self.merged.borrow().clone()
    }

    fn os_of(&self, machine: &Merged) -> MachineOs {
        let from_peer = machine.peer.as_ref().map_or(MachineOs::Other, |peer| peer.os);
        match &machine.r#box {
            Some(r#box) if from_peer == MachineOs::Other => box_os(r#box, self.deps.boxes.connection(&r#box.id).as_ref()),
            _ => from_peer,
        }
    }

    fn state_of(&self, machine: &Merged, link: Option<&MachineBoxConnection>) -> MachineState {
        if machine.self_ {
            return MachineState::Ready;
        }
        if self.pairing_now.borrow().contains(&machine.id) {
            return MachineState::Pairing;
        }
        let Some(r#box) = &machine.r#box else { return MachineState::NotPaired };
        if r#box.state == BoxState::Pairing.as_str() {
            MachineState::Pairing
        } else if link.is_some_and(|link| link.connected) {
            MachineState::Ready
        } else if machine.peer.as_ref().is_some_and(|peer| !peer.online) {
            MachineState::Asleep
        } else {
            MachineState::Offline
        }
    }

    /// Why a chat cannot take the machine with `create_box` now, as it follows "<name> is …"; `None` when it can.
    fn create_box_block(&self, machine: &Merged, link: Option<&MachineBoxConnection>) -> Option<&'static str> {
        let Some(r#box) = &machine.r#box else {
            let pairing = self.pairing_now.borrow().contains(&machine.id);
            return Some(if pairing { "still being paired" } else { "not paired with Orquester" });
        };
        if r#box.state == BoxState::Pairing.as_str() {
            Some("still being paired")
        } else if r#box.purpose != BoxPurpose::Machine.as_str() {
            Some("in use by a chat or a project")
        } else if !policy(machine).capabilities.commands {
            Some("not to run commands (its owner switched that off)")
        } else if r#box.device_host == Some(true) {
            Some("kept for device simulators")
        } else {
            (!byo_machine_idle(r#box, link.is_some_and(|link| link.connected))).then_some("not connected")
        }
    }

    /// The alias `viewer` may `ssh` to now: the machine's own, or its chat's of an Ask-first machine lent to it.
    fn ssh_alias_of(&self, machine: &Merged, viewer: &MachineViewer) -> Option<MachineSshAlias> {
        let r#box = machine.r#box.as_ref()?;
        let port = self.ssh_access.borrow().clone()?;
        let thread_id = match viewer {
            MachineViewer::Agent { thread_id } => thread_id.as_deref(),
            MachineViewer::Owner => None,
        };
        let has_own = self.aliases.borrow().contains_key(&machine.id);
        let shared = if has_own { port.machine_alias(&r#box.id, thread_id) } else { None };
        shared.or_else(|| {
            let lent_to = r#box.thread_id.as_ref().and_then(Option::as_deref).filter(|_| is_temporary(r#box));
            thread_id.filter(|thread_id| lent_to == Some(*thread_id)).and_then(|thread_id| port.chat_alias(thread_id, &r#box.id))
        })
    }

    fn summarize(&self, machine: &Merged, viewer: &MachineViewer) -> MachineSummary {
        let policy = policy(machine);
        let (peer, r#box) = (machine.peer.as_ref(), machine.r#box.as_ref());
        let link = r#box.and_then(|r#box| self.deps.boxes.connection(&r#box.id));
        let state = self.state_of(machine, link.as_ref());
        let agent = *viewer != MachineViewer::Owner;
        let probe = if machine.self_ { None } else { self.pairing_port().and_then(|port| port.last_probe(&machine.id)) };
        let wake = if machine.self_ { None } else { self.wake_port().map(|port| port.can_wake(&machine.id, MachineWakeOptions { agent })) };
        let wake = wake.unwrap_or_default();
        let name = name_of(machine);
        let os = self.os_of(machine);
        let (probed_sudo, mut problems) = probe.map(|probe| (probe.sudo, probe.problems)).unzip();
        let problems = problems.get_or_insert_default();
        if state == MachineState::Asleep && !problems.iter().any(|problem| problem.code == MachineProblemCode::MachineAsleep) {
            let fix = if wake.can_wake {
                "Wake it from here, or turn it on."
            } else if os == MachineOs::Macos {
                "Open its lid, or keep it on power in clamshell mode with a display attached."
            } else {
                "Turn it on (Wake-on-LAN needs a wired connection and another paired machine on its network)."
            };
            problems.push(MachineProblem {
                code: MachineProblemCode::MachineAsleep,
                machine_id: Some(machine.id.clone()),
                message: format!("{name} is asleep or turned off."),
                fix: Some(fix.to_owned()),
            });
        }
        let create_box_block = self.create_box_block(machine, link.as_ref()).map(str::to_owned);
        let (ssh_alias, ssh_command) = self.ssh_alias_of(machine, viewer).map(|ssh| (ssh.alias, ssh.command)).unzip();
        let sudo = probed_sudo.unwrap_or_else(|| MachineSudoInfo { passwordless: link.as_ref().map(|link| link.elevated) });
        let overrides = if agent { MachineSshOverrides::default() } else { ssh_overrides(machine.stored.as_ref()) };
        MachineSummary {
            id: machine.id.clone(),
            name,
            hostname: peer.map(|peer| peer.host_name.clone()),
            dns_name: peer.and_then(|peer| peer.dns_name.clone()),
            os,
            tailnet_ips: peer.map(|peer| peer.tailnet_ips.clone()).unwrap_or_default(),
            online: peer.map_or_else(|| link.is_some_and(|link| link.connected), |peer| peer.online),
            last_seen_at: latest([
                peer.and_then(|peer| peer.last_seen_at.as_deref()),
                r#box.and_then(|r#box| r#box.last_seen_at.as_ref()?.as_deref()),
            ]),
            state,
            visibility: policy.visibility,
            capabilities: policy.capabilities,
            box_id: r#box.map(|r#box| r#box.id.clone()),
            self_: machine.self_.then_some(true),
            ssh_alias,
            ssh_command,
            create_box_block,
            ssh_overrides: Some(overrides).filter(|overrides| *overrides != MachineSshOverrides::default()),
            wake: MachineWakeInfo { can_wake: wake.can_wake, via: wake.via },
            sudo,
            problems: std::mem::take(problems),
        }
    }

    // Effects

    fn apply_effects(&self) {
        let merged = self.merged();
        for machine in merged.iter() {
            let Some(r#box) = &machine.r#box else { continue };
            let policy = policy(machine);
            let visible = policy.visibility != MachineVisibility::Hidden;
            let devices = visible && policy.capabilities.devices;
            let device_key = format!("devices:{}", r#box.id);
            let pending = self.pending_device_host.borrow().get(&r#box.id) == Some(&devices);
            if (r#box.device_host == Some(true)) != devices && !pending && !self.failed_effects.borrow().contains(&device_key) {
                self.pending_device_host.borrow_mut().insert(r#box.id.clone(), devices);
                self.run_effect(
                    device_key,
                    {
                        let (boxes, id) = (self.deps.boxes.clone(), r#box.id.clone());
                        async move { boxes.set_device_host(&id, devices).await }
                    },
                    {
                        let id = r#box.id.clone();
                        move |this| {
                            this.pending_device_host.borrow_mut().shift_remove(&id);
                        }
                    },
                    format!("[machines] could not update {}'s device setting", r#box.id),
                );
            }
            let commands = visible && policy.capabilities.commands;
            let release_key = format!("release:{}", r#box.id);
            if !commands
                && is_temporary(r#box)
                && r#box.state != BoxState::Destroyed.as_str()
                && !self.releasing.borrow().contains(&r#box.id)
                && !self.failed_effects.borrow().contains(&release_key)
            {
                self.releasing.borrow_mut().insert(r#box.id.clone());
                self.run_effect(
                    release_key,
                    {
                        let (boxes, id) = (self.deps.boxes.clone(), r#box.id.clone());
                        async move { boxes.release(&id).await }
                    },
                    {
                        let id = r#box.id.clone();
                        move |this| {
                            this.releasing.borrow_mut().shift_remove(&id);
                        }
                    },
                    format!("[machines] could not give {} back from its chat", r#box.id),
                );
            }
        }

        let policies: Vec<_> = merged.iter().map(|machine| (&machine.id, machine.r#box.as_ref().map(|r#box| &r#box.id), policy(machine))).collect();
        let policies = json::stringify(&policies);
        if self.last_policies.borrow().as_ref() != Some(&policies) {
            self.last_policies.replace(Some(policies));
            let listeners: Vec<_> = self.listeners.borrow().values().cloned().collect();
            for listener in listeners {
                listener();
            }
        }

        self.sync_ssh();

        let payload = self.list(&MachineViewer::Owner);
        let text = json::stringify(&payload);
        if self.last_published.borrow().as_ref() != Some(&text) {
            self.last_published.replace(Some(text));
            (self.deps.publish)(payload);
        }
    }

    /// Starts `effect` now. Once it ended, `settled` forgets it was running; then the list is rebuilt, or the failure logged as `failure`.
    fn run_effect(
        &self,
        key: String,
        effect: impl Future<Output = Result<()>> + 'static,
        settled: impl FnOnce(&Self) + 'static,
        failure: String,
    ) {
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move {
            let done = effect.await;
            // `.then(…)`: after the rebuild that started it.
            after_microtasks(1).await;
            settled(&this);
            match done {
                Ok(()) => this.queue_rebuild(),
                Err(error) => {
                    this.failed_effects.borrow_mut().insert(key);
                    this.logger.warn(&format!("{failure} {}", error.message()));
                }
            }
        })
        .detach();
    }

    fn sync_ssh(&self) {
        let Some(port) = self.ssh_access.borrow().clone() else { return };
        if self.ssh_syncing.get() {
            return;
        }
        let merged = self.merged();
        let entry = |machine: &Merged| {
            let (machine_id, box_id) = (machine.id.clone(), machine.r#box.as_ref()?.id.clone());
            Some(MachineSshAccessEntry { alias: self.aliases.borrow().get(&machine_id)?.clone(), machine_id, box_id })
        };
        let entries: Vec<MachineSshAccessEntry> = merged.iter().filter_map(entry).collect();
        let text = json::stringify(&entries.iter().map(|entry| [&entry.machine_id, &entry.box_id, &entry.alias]).collect::<Vec<_>>());
        if self.last_ssh_entries.borrow().as_ref() == Some(&text) {
            return;
        }
        self.ssh_syncing.set(true);
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move {
            let synced = port.sync(entries).await;
            after_microtasks(1).await;
            match synced {
                Ok(()) => {
                    this.last_ssh_entries.replace(Some(text.clone()));
                }
                Err(error) => this.logger.warn(&format!("[machines] syncing machine SSH aliases failed {}", error.message())),
            }
            this.ssh_syncing.set(false);
            // A change that came in while syncing is synced now; a failure waits for the next poll.
            if this.last_ssh_entries.borrow().as_ref() == Some(&text) {
                this.queue_rebuild();
            }
        })
        .detach();
    }
}
impl MachineAccessPort for MachineRegistry {
    fn policy_of_box(&self, box_id: &str) -> Option<MachineBoxPolicy> {
        let of = |machine_id: String, policy: MachinePolicy| MachineBoxPolicy {
            machine_id,
            visibility: policy.visibility,
            capabilities: policy.capabilities,
        };
        if let Some(machine) = self.merged().iter().find(|machine| is_box(machine, box_id)) {
            return Some(of(machine.id.clone(), policy(machine)));
        }
        // A record newer than the last rebuild: the same rule the rebuild applies.
        let record = self.deps.boxes.byo_records().into_iter().find(|record| record.id == box_id)?;
        let stored = self.deps.store.all().into_iter().find(|(_, entry)| entry.byo_box_id.as_deref() == Some(box_id));
        let (machine_id, stored) = match stored {
            Some((machine_id, stored)) => (machine_id, Some(stored)),
            None => (box_machine_id(box_id).ok()?, None),
        };
        Some(of(machine_id, resolve_machine_policy(stored.as_ref(), Some(ByoMachineBox { device_host: record.device_host }))))
    }
    fn allows_box(&self, box_id: &str, capability: MachineCapability) -> bool {
        self.policy_of_box(box_id).is_none_or(|policy| policy.visibility != MachineVisibility::Hidden && policy.capabilities.get(capability))
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        self.listeners.borrow_mut().insert(id, listener);
        let this = self.this.clone();
        Subscription::new(move || {
            if let Some(this) = this.upgrade() {
                this.listeners.borrow_mut().shift_remove(&id);
            }
        })
    }
}

/// "Eduard’s MacBook Pro.local" → "eduards-macbook-pro": the comparable part of a hostname.
fn host_key(name: &str) -> String {
    let name = name.split('.').next().unwrap_or("").to_lowercase();
    let name = re!(r"['’`]", "g").replace(&name, "");
    re!(r"[^a-z0-9]+", "g").replace(&name, "-").trim_matches('-').to_owned()
}
/// Whether `key` (not empty) is the comparable part of the peer's hostname or MagicDNS name.
fn peer_has_key(peer: &TailnetNode, key: &str) -> bool {
    host_key(&peer.host_name) == key || peer.dns_name.as_deref().is_some_and(|dns_name| host_key(dns_name) == key)
}
fn os_compatible(a: MachineOs, b: MachineOs) -> bool {
    a == b || a == MachineOs::Other || b == MachineOs::Other
}
/// `tailnet_machine_id`; `parse_tailnet_status` lets only ids through that it accepts.
fn peer_machine_id(peer: &TailnetNode) -> String {
    tailnet_machine_id(&peer.stable_id).unwrap_or_else(|_| format!("{TAILNET_MACHINE_ID_PREFIX}{}", peer.stable_id))
}

fn box_os(r#box: &StoredBox, link: Option<&MachineBoxConnection>) -> MachineOs {
    if let Some(link) = link {
        return link.os;
    }
    if let Some(os) = r#box.os.as_ref().and_then(Option::as_deref).and_then(BoxOs::parse) {
        return machine_os_of_box(os);
    }
    match r#box.kind.as_str() {
        "macos" => MachineOs::Macos,
        "windows" => MachineOs::Windows,
        _ => MachineOs::Linux,
    }
}
fn is_temporary(r#box: &StoredBox) -> bool {
    r#box.purpose == BoxPurpose::Temporary.as_str()
}

/// The latest of the times that parse; the first of equal ones.
fn latest<const N: usize>(times: [Option<&str>; N]) -> Option<String> {
    let mut latest: Option<(i64, &str)> = None;
    for time in times.into_iter().flatten() {
        if let Some(at) = date::parse_ms(time).filter(|at| latest.is_none_or(|(latest, _)| *at > latest)) {
            latest = Some((at, time));
        }
    }
    latest.map(|(_, time)| time.to_owned())
}

/// The box a record links (an empty id links none).
fn linked_box(record: &StoredMachine) -> Option<&str> {
    record.byo_box_id.as_deref().filter(|box_id| !box_id.is_empty())
}
/// A removed box's record: a tailnet peer's keeps what is not policy nor link (SSH overrides, Wake-on-LAN); any other goes, as does one left empty.
fn forget(records: &mut IndexMap<String, StoredMachine>, id: &str) {
    let Some(record) = records.get_mut(id) else { return };
    *record = StoredMachine { visibility: None, capabilities: None, byo_box_id: None, updated_at: None, ..std::mem::take(record) };
    // An unreadable policy goes too, or the next save would write it back.
    record.unreadable.retain(|field, _| !matches!(field.as_str(), "visibility" | "capabilities" | "byoBoxId" | "updatedAt"));
    record.note_keys();
    if !id.starts_with(TAILNET_MACHINE_ID_PREFIX) || *record == StoredMachine::default() {
        records.shift_remove(id);
    }
}
/// A box's record moving onto its peer's key: the side the owner chose last wins, and the link is kept.
fn moved(from_box: Option<StoredMachine>, at_peer: Option<StoredMachine>, box_id: &str) -> StoredMachine {
    let owner_set = |record: Option<&StoredMachine>| match record {
        Some(StoredMachine { visibility: Some(_), updated_at: Some(at), .. }) if !at.is_empty() => date::parse_ms(at).unwrap_or(0),
        _ => -1,
    };
    let peer_wins = owner_set(at_peer.as_ref()) >= owner_set(from_box.as_ref()) && at_peer.as_ref().is_some_and(|record| record.visibility.is_some());
    let (winner, loser) = if peer_wins { (at_peer, from_box) } else { (from_box, at_peer) };
    // `{ ...loser, ...winner, byoBoxId }`; the unreadable fields are not among the serialised keys.
    let unreadable = [&winner, &loser].into_iter().flatten().map(|record| &record.unreadable).find(|fields| !fields.is_empty()).cloned();
    let keys = |record: Option<StoredMachine>| record.and_then(|record| serde_json::to_value(record).ok()).and_then(|record| record.as_object().cloned());
    let mut record = keys(loser).unwrap_or_default();
    record.extend(keys(winner).unwrap_or_default());
    record.insert("byoBoxId".into(), box_id.into());
    let record: StoredMachine = serde_json::from_value(record.into()).expect("two records' keys make a record");
    StoredMachine { unreadable: unreadable.unwrap_or_default(), ..record }
}
/// `capabilities` as stored; a newer version's keys in `stored` stay.
fn stored_capabilities(stored: Option<StoredMachineCapabilities>, capabilities: MachineCapabilities) -> StoredMachineCapabilities {
    let MachineCapabilities { devices, commands, chats } = capabilities;
    StoredMachineCapabilities { devices: Some(devices), commands: Some(commands), chats: Some(chats), ..stored.unwrap_or_default() }
}
/// The owner's saved SSH settings, under the request's names.
fn ssh_overrides(stored: Option<&StoredMachine>) -> MachineSshOverrides {
    let Some(ssh) = stored.and_then(|stored| stored.ssh.as_ref()) else { return MachineSshOverrides::default() };
    MachineSshOverrides {
        user: ssh.user.clone().map(Some),
        port: ssh.port.map(Some),
        identity_file: ssh.identity_file.clone().map(Some),
        ssh_alias: ssh.alias.clone().map(Some),
    }
}

fn find<'a>(merged: &'a [Merged], machine_id: &str) -> Option<&'a Merged> {
    merged.iter().find(|machine| machine.id == machine_id)
}
fn is_box(machine: &Merged, box_id: &str) -> bool {
    machine.r#box.as_ref().is_some_and(|r#box| r#box.id == box_id)
}
fn policy(machine: &Merged) -> MachinePolicy {
    resolve_machine_policy(machine.stored.as_ref(), machine.r#box.as_ref().map(|r#box| ByoMachineBox { device_host: r#box.device_host }))
}
fn name_of(machine: &Merged) -> String {
    let r#box = machine.r#box.as_ref();
    let name = r#box.and_then(|r#box| r#box.machine_name.as_ref()).or(machine.peer.as_ref().map(|peer| &peer.host_name));
    name.or(r#box.map(|r#box| &r#box.name)).unwrap_or(&machine.id).clone()
}
/// Machine-level aliases: Free use with Commands and SSH on, paired; made unique in id order.
fn machine_aliases(merged: &[Merged]) -> IndexMap<String, String> {
    let mut machines: Vec<&Merged> = merged.iter().filter(|machine| machine.r#box.is_some() && !machine.self_).collect();
    machines.sort_by(|a, b| locale_compare(&a.id, &b.id));
    let mut aliases = IndexMap::new();
    let mut used = IndexSet::new();
    for machine in machines {
        let policy = policy(machine);
        if policy.visibility != MachineVisibility::Free || !policy.capabilities.commands {
            continue;
        }
        let Some(base) = agent_ssh_alias_name(&name_of(machine)) else { continue };
        let mut name = base.clone();
        let mut n = 2;
        while used.contains(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        used.insert(name.clone());
        aliases.insert(machine.id.clone(), name);
    }
    aliases
}

#[cfg(test)]
#[path = "registry_test.rs"]
mod registry_test;
