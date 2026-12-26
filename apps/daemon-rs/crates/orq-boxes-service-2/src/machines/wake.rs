//! Port of apps/daemon/src/machines/wake.ts
//!
//! Wake-on-LAN (tailnet machines spec §4.8): wakes a paired machine that sleeps by having another machine on its LAN broadcast the magic packet. The
//! daemon is often not on that LAN (a server elsewhere), so the packet is sent by a connected paired machine whose `orq-agent` lists `wake-sender`
//! (`net.wake`), or by the daemon's own host when it is on that LAN.
//!
//! - **What is known.** `orq-agent` reports its NICs at connect and on change; the registry keeps each wired NIC's MAC and last known address in
//!   `machines.json` (`wol`), so they are there while the machine sleeps ([`merge_wol_nics`]).
//! - **Who sends.** A sender has an IPv4 network that holds the target NIC's last address. The owner's wake may use any of their connected
//!   machines; an agent's never a Hidden one. Up to [`MAX_WAKE_ATTEMPTS`] senders send at once (two homes often number their LANs alike, so the
//!   first match is not always the right LAN); the answer names the first that sent.
//! - **Why not.** With no sender, the answer says what is missing and how to fix it, without naming a machine an agent may not know about.
use super::ports::{MachineCanWake, MachineWakeOptions, MachineWakePort};
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxNic, MachineOs, MachineProblem, WakeMachineResponse};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_config_3::config_pkg::{MachineVisibility, StoredMachineWol, StoredWolNic};
use rt::{Regex, Result, re};
use std::rc::Rc;

/// At most this many senders are asked for one wake.
pub const MAX_WAKE_ATTEMPTS: usize = 3;
/// How long a sender may take to say it sent.
const WAKE_REQUEST_TIMEOUT_MS: i64 = 15_000;
/// The two ports network adapters listen for magic packets on.
const WAKE_PORTS: &[u16] = &[9, 7];
/// Interfaces of the daemon's host that are never a LAN a machine sleeps on: tunnels (Tailscale, WireGuard), container and VM bridges (their private
/// ranges often overlap a home LAN's).
fn virtual_interface() -> &'static Regex {
    re!(r"^(lo|tailscale|utun|wg|tun|tap|zt|docker|br-|bridge|veth|virbr|vnet|vmnet|vboxnet|cni|flannel|cali|kube|lxc|lxd|podman|incusbr)", "i")
}

// Addresses

/// `192.168.2.0/24` for 192.168.2.21/24; `None` for a malformed address.
pub fn subnet_label(ip: &str, prefix: i64) -> Option<String> {
    todo!()
}

/// Whether `ip` is inside the network of `lan_ipv4`/`lan_prefix_length` (the sender's own prefix decides its broadcast domain) and is not that
/// address itself.
pub fn in_subnet(lan_ipv4: &str, lan_prefix_length: i64, ip: &str) -> bool {
    todo!()
}

// What is stored

/// The `wol` to store after a NIC report, or `None` when nothing changed. Only wired NICs are kept (Wi-Fi does not wake reliably). A NIC reported
/// without an address (a link going down before sleep) keeps the last one known for its MAC, and an unknown wake-on setting keeps the last one told
/// (the probe runs after the hello). A NIC no longer reported is dropped. Unknown fields of a kept NIC, and of the record, are preserved.
pub fn merge_wol_nics(previous: Option<&StoredMachineWol>, reported: &[BoxNic], at: &str) -> Option<StoredMachineWol> {
    todo!()
}

// Choosing senders

/// One IPv4 network a sender can broadcast on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WakeLan {
    pub ipv4: String,
    pub prefix_length: i64,
    pub broadcast: String,
    pub wired: bool,
}

/// A machine that can send a wake now, with its networks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeSenderCandidate {
    pub machine_id: String,
    pub name: String,
    /// The daemon's own host.
    pub self_: bool,
    pub visibility: MachineVisibility,
    pub lans: Vec<WakeLan>,
}

/// One packet to ask for: `sender_id` broadcasts the magic packet for `mac` on `broadcast`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WakeAttempt {
    pub sender_id: String,
    pub sender_name: String,
    /// The daemon's own host sends it.
    pub self_: bool,
    pub mac: String,
    pub broadcast: String,
}

/// The target's NICs a packet can wake: wake-on not known to be off, and an address known (`ipv4` and `prefix_length` are `Some`).
pub fn wakeable_nics(nics: &[StoredWolNic]) -> Vec<StoredWolNic> {
    nics.iter().filter(|nic| nic.wol_enabled != Some(false) && nic.ipv4.is_some() && nic.prefix_length.is_some()).cloned().collect()
}

/// The packets to send for a target, best first: senders on a wired network, then by name; one per sender (its wired network if it has one there),
/// at most [`MAX_WAKE_ATTEMPTS`]. An agent's wake never uses a Hidden machine (the daemon's own host is never Hidden to it).
pub fn plan_wake(target_id: &str, target_nics: &[StoredWolNic], candidates: &[WakeSenderCandidate], options: MachineWakeOptions) -> Vec<WakeAttempt> {
    todo!()
}

// Why not

const BIOS_HINT: &str = "also check Wake-on-LAN is enabled in its BIOS or UEFI settings";

/// The machine as the wake sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct WakeMachineView {
    pub machine_id: String,
    pub name: String,
    /// The daemon's own host.
    pub self_: bool,
    pub os: MachineOs,
    pub visibility: MachineVisibility,
    /// Its paired box, or `None` when not paired.
    pub box_id: Option<String>,
    pub wol: Option<StoredMachineWol>,
}

/// What is missing for a wake of `target`, as the problem the answer carries.
pub fn wake_unavailable(target: &WakeMachineView) -> MachineProblem {
    todo!()
}

// The port

/// The daemon's own host as a sender (when it is on the target's LAN).
#[async_trait(?Send)]
pub trait LocalWakeSender {
    /// The host's IPv4 networks with a broadcast address.
    fn lans(&self) -> Vec<WakeLan>;
    async fn send(&self, mac: &str, broadcast: &str) -> Result<()>;
}

/// What [`MachineWake`] uses.
#[derive(Clone)]
pub struct MachineWakeDeps {
    /// Every machine the registry lists, the daemon's own host included (`self_`).
    pub machines: Rc<dyn Fn() -> Vec<WakeMachineView>>,
    /// The live link of a paired machine's box, or `None`.
    pub connection: Rc<dyn Fn(&str) -> Option<Rc<dyn BoxConnection>>>,
    /// The daemon's own host; `None`: it never sends.
    pub local: Option<Rc<dyn LocalWakeSender>>,
}

/// Wake-on-LAN over the paired machines' links: [`MachineWakePort`].
pub struct MachineWake {
    deps: MachineWakeDeps,
}
impl MachineWake {
    pub fn new(deps: MachineWakeDeps) -> Rc<Self> {
        Rc::new(Self { deps })
    }
}
#[async_trait(?Send)]
impl MachineWakePort for MachineWake {
    fn can_wake(&self, machine_id: &str, options: MachineWakeOptions) -> MachineCanWake {
        todo!()
    }
    async fn wake(&self, machine_id: &str, options: MachineWakeOptions) -> Result<WakeMachineResponse> {
        todo!()
    }
}

// The daemon's own host

/// Options of [`create_local_wake_sender`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalWakeSenderOptions {
    /// Where the packet goes (default 9 and 7).
    pub ports: Option<Vec<u16>>,
}

/// The daemon's host as a sender: its non-internal, non-virtual IPv4 networks with a broadcast address, and an IPv4 UDP broadcast with SO_BROADCAST
/// from the address on that network.
pub fn create_local_wake_sender(options: LocalWakeSenderOptions) -> Rc<dyn LocalWakeSender> {
    Rc::new(HostWakeSender { ports: options.ports.unwrap_or_else(|| WAKE_PORTS.to_vec()) })
}

struct HostWakeSender {
    ports: Vec<u16>,
}
#[async_trait(?Send)]
impl LocalWakeSender for HostWakeSender {
    fn lans(&self) -> Vec<WakeLan> {
        todo!()
    }
    async fn send(&self, mac: &str, broadcast: &str) -> Result<()> {
        todo!()
    }
}
