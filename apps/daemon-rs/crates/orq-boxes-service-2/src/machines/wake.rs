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
use indexmap::IndexSet;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxNetWakeParams, BoxNic, MachineOs, MachineProblem, MachineProblemCode, WakeMachineResponse, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxRequestOptions};
use orq_config_3::config_pkg::{MachineVisibility, StoredMachineWol, StoredWolNic};
use rt::dgram::{SocketType, create_socket};
use rt::intl::locale_compare;
use rt::{Error, Regex, Result, re, str16};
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

fn ipv4_to_int(ip: &str) -> Option<u64> {
    let ipv4 = re!(r"^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$");
    if !ipv4.test(ip) {
        return None;
    }
    ip.split('.').try_fold(0, |value, part| Some(value * 256 + part.parse::<u64>().ok()?))
}

fn int_to_ipv4(value: u64) -> String {
    [24, 16, 8, 0].map(|shift| ((value >> shift) % 256).to_string()).join(".")
}

/// The network number of `ip`/`prefix`, or `None` for a malformed address.
fn network_of(ip: &str, prefix: i64) -> Option<u64> {
    let value = ipv4_to_int(ip)?;
    if !(0..=32).contains(&prefix) {
        return None;
    }
    let size = 1u64 << (32 - prefix);
    Some(value / size * size)
}
/// `192.168.2.0/24` for 192.168.2.21/24; `None` for a malformed address.
pub fn subnet_label(ip: &str, prefix: i64) -> Option<String> {
    network_of(ip, prefix).map(|network| format!("{}/{prefix}", int_to_ipv4(network)))
}

/// Whether `ip` is inside the network of `lan_ipv4`/`lan_prefix_length` (the sender's own prefix decides its broadcast domain) and is not that
/// address itself.
pub fn in_subnet(lan_ipv4: &str, lan_prefix_length: i64, ip: &str) -> bool {
    let own = network_of(lan_ipv4, lan_prefix_length);
    own.is_some() && own == network_of(ip, lan_prefix_length) && lan_ipv4 != ip
}

// What is stored

fn same_nic(a: &StoredWolNic, b: &StoredWolNic) -> bool {
    a.mac == b.mac
        && a.name == b.name
        && a.ipv4 == b.ipv4
        && a.prefix_length == b.prefix_length
        && a.broadcast == b.broadcast
        && a.wol_enabled == b.wol_enabled
}
/// The `wol` to store after a NIC report, or `None` when nothing changed. Only wired NICs are kept (Wi-Fi does not wake reliably). A NIC reported
/// without an address (a link going down before sleep) keeps the last one known for its MAC, and an unknown wake-on setting keeps the last one told
/// (the probe runs after the hello). A NIC no longer reported is dropped. Unknown fields of a kept NIC, and of the record, are preserved.
pub fn merge_wol_nics(previous: Option<&StoredMachineWol>, reported: &[BoxNic], at: &str) -> Option<StoredMachineWol> {
    // The last one of a MAC wins.
    let before = |mac: &str| previous.and_then(|wol| wol.nics.iter().rev().find(|nic| nic.mac == mac));
    let nics: Vec<StoredWolNic> = reported
        .iter()
        .filter(|nic| nic.wired)
        .map(|nic| {
            let old = before(&nic.mac);
            let kept = old.filter(|old| nic.ipv4.is_none() && old.ipv4.is_some());
            let (ipv4, prefix_length, broadcast) = match kept {
                Some(old) => (old.ipv4.clone(), old.prefix_length, old.broadcast.clone()),
                None => (nic.ipv4.clone(), nic.prefix_length, nic.broadcast.clone()),
            };
            StoredWolNic {
                name: Some(nic.name.clone()),
                mac: nic.mac.clone(),
                ipv4,
                prefix_length,
                broadcast,
                wol_enabled: nic.wol_enabled.or(old.and_then(|old| old.wol_enabled)),
                extra: old.map(|old| old.extra.clone()).unwrap_or_default(),
            }
        })
        .collect();
    let Some(previous) = previous else {
        return (!nics.is_empty()).then(|| StoredMachineWol { nics, updated_at: at.into(), extra: Default::default() });
    };
    let unchanged = nics.len() == previous.nics.len() && nics.iter().zip(&previous.nics).all(|(nic, old)| same_nic(nic, old));
    (!unchanged).then(|| StoredMachineWol { nics, updated_at: at.into(), extra: previous.extra.clone() })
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
    let nics = wakeable_nics(target_nics);
    let mut found: Vec<(WakeAttempt, bool)> = vec![];
    for sender in candidates {
        if sender.machine_id == target_id || (options.agent && !sender.self_ && sender.visibility == MachineVisibility::Hidden) {
            continue;
        }
        let mut best: Option<(WakeAttempt, bool)> = None;
        for nic in &nics {
            for lan in &sender.lans {
                if !nic.ipv4.as_deref().is_some_and(|ip| in_subnet(&lan.ipv4, lan.prefix_length, ip)) {
                    continue;
                }
                if best.as_ref().is_none_or(|(_, wired)| lan.wired && !wired) {
                    let attempt = WakeAttempt {
                        sender_id: sender.machine_id.clone(),
                        sender_name: sender.name.clone(),
                        self_: sender.self_,
                        mac: nic.mac.clone(),
                        broadcast: lan.broadcast.clone(),
                    };
                    best = Some((attempt, lan.wired));
                }
            }
        }
        found.extend(best);
    }
    found.sort_by(|(a, a_wired), (b, b_wired)| {
        b_wired.cmp(a_wired).then_with(|| locale_compare(&a.sender_name, &b.sender_name)).then_with(|| locale_compare(&a.sender_id, &b.sender_id))
    });
    found.into_iter().take(MAX_WAKE_ATTEMPTS).map(|(attempt, _)| attempt).collect()
}

// Why not

const BIOS_HINT: &str = "also check Wake-on-LAN is enabled in its BIOS or UEFI settings";

fn adapter_fix(os: MachineOs, nic: Option<&StoredWolNic>) -> String {
    let name = nic.and_then(|nic| nic.name.as_deref()).filter(|name| !name.is_empty()).unwrap_or("<adapter>");
    match os {
        MachineOs::Linux => format!(
            "On the machine run `sudo ethtool -s {name} wol g`, and keep it on across reboots (NetworkManager: `sudo nmcli connection modify <connection> 802-3-ethernet.wake-on-lan magic`); {BIOS_HINT}."
        ),
        MachineOs::Windows => format!(
            "In Device Manager → Network adapters → {name} → Power Management, allow it to wake the computer, and turn on \"Wake on Magic Packet\" under Advanced; {BIOS_HINT}."
        ),
        MachineOs::Macos => {
            "Turn on \"Wake for network access\" in System Settings → Energy (Battery → Options on a laptop), and keep the Mac on power.".into()
        }
        _ => format!("Turn on Wake-on-LAN (magic packet) for its network adapter; {BIOS_HINT}."),
    }
}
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
    let name = &target.name;
    let problem = |message: String, fix: String| MachineProblem {
        code: MachineProblemCode::WakeUnavailable,
        machine_id: Some(target.machine_id.clone()),
        message,
        fix: Some(fix),
    };
    let nics: &[StoredWolNic] = target.wol.as_ref().map_or(&[], |wol| &wol.nics);
    if nics.is_empty() {
        if target.box_id.is_none() {
            return problem(
                format!("Orquester doesn't know {name}'s network adapter."),
                format!("Pair {name} and let it connect once while it is awake on a wired network; Orquester then learns what it needs to wake it."),
            );
        }
        return problem(
            format!("Orquester has not seen a wired network adapter on {name}."),
            format!("Connect {name} by Ethernet and let it connect to Orquester once while awake (Wake-on-LAN does not work over Wi-Fi)."),
        );
    }
    if nics.iter().all(|nic| nic.wol_enabled == Some(false)) {
        return problem(format!("Wake-on-LAN is turned off on {name}'s network adapter."), adapter_fix(target.os, nics.first()));
    }
    let addressed = wakeable_nics(nics);
    if addressed.is_empty() {
        return problem(
            format!("Orquester doesn't know which network {name} is on."),
            format!("Let {name} connect to Orquester once while it is awake on its wired network."),
        );
    }
    let subnets: IndexSet<String> = addressed.iter().filter_map(|nic| subnet_label(nic.ipv4.as_deref()?, nic.prefix_length?)).collect();
    problem(
        format!("No other paired machine on {} is online to send the wake packet.", subnets.into_iter().collect::<Vec<_>>().join(" or ")),
        format!(
            "Keep another paired machine on that network awake and connected to Orquester, then try again; {BIOS_HINT} and in {name}'s network adapter settings."
        ),
    )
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

fn error_text(error: &Error) -> String {
    str16::slice(error.message(), 0, 300).into_owned()
}
/// Wake-on-LAN over the paired machines' links: [`MachineWakePort`].
pub struct MachineWake {
    deps: MachineWakeDeps,
}
impl MachineWake {
    pub fn new(deps: MachineWakeDeps) -> Rc<Self> {
        Rc::new(Self { deps })
    }

    fn plan(&self, machine_id: &str, options: MachineWakeOptions) -> Vec<WakeAttempt> {
        let machines = (self.deps.machines)();
        let Some(target) = machines.iter().find(|machine| machine.machine_id == machine_id && !machine.self_) else { return vec![] };
        let Some(wol) = &target.wol else { return vec![] };
        plan_wake(machine_id, &wol.nics, &self.candidates(&machines), options)
    }

    fn candidates(&self, machines: &[WakeMachineView]) -> Vec<WakeSenderCandidate> {
        let mut out = vec![];
        for machine in machines {
            let candidate = |lans: Vec<WakeLan>| WakeSenderCandidate {
                machine_id: machine.machine_id.clone(),
                name: machine.name.clone(),
                self_: machine.self_,
                visibility: machine.visibility,
                lans,
            };
            if machine.self_ {
                out.extend(self.deps.local.as_ref().map(|local| candidate(local.lans())));
                continue;
            }
            let Some(link) = machine.box_id.as_deref().and_then(|box_id| (self.deps.connection)(box_id)) else { continue };
            // Only an orq-agent that says it can send is asked (an older one would answer UNKNOWN_METHOD).
            if !link.connected() || !link.capabilities().contains(&BoxAgentCapability::WakeSender) {
                continue;
            }
            let lans: Vec<WakeLan> = link
                .nics()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|nic| Some(WakeLan { ipv4: nic.ipv4?, prefix_length: nic.prefix_length?, broadcast: nic.broadcast?, wired: nic.wired }))
                .collect();
            if !lans.is_empty() {
                out.push(candidate(lans));
            }
        }
        out
    }
}
async fn send(deps: MachineWakeDeps, attempt: WakeAttempt) -> Result<()> {
    if attempt.self_ {
        let Some(local) = &deps.local else { return Err(Error::new("this host can't send wake packets")) };
        return local.send(&attempt.mac, &attempt.broadcast).await;
    }
    let machine = (deps.machines)().into_iter().find(|entry| entry.machine_id == attempt.sender_id);
    let link = machine.and_then(|machine| machine.box_id).filter(|box_id| !box_id.is_empty()).and_then(|box_id| (deps.connection)(&box_id));
    let Some(link) = link.filter(|link| link.connected()) else { return Err(Error::new("it is no longer connected")) };
    let params = BoxNetWakeParams { mac: attempt.mac, broadcast: attempt.broadcast, port: None };
    link.request(box_methods::NetWake, params, BoxRequestOptions { timeout_ms: Some(WAKE_REQUEST_TIMEOUT_MS), ..Default::default() }).await
}
#[async_trait(?Send)]
impl MachineWakePort for MachineWake {
    fn can_wake(&self, machine_id: &str, options: MachineWakeOptions) -> MachineCanWake {
        let via = self.plan(machine_id, options).into_iter().next().map(|attempt| attempt.sender_id);
        MachineCanWake { can_wake: via.is_some(), via }
    }
    async fn wake(&self, machine_id: &str, options: MachineWakeOptions) -> Result<WakeMachineResponse> {
        let refusal = |problem: MachineProblem| Ok(WakeMachineResponse { sent: false, via: None, problem: Some(problem) });
        let problem = |message: String, fix: String| MachineProblem {
            code: MachineProblemCode::WakeUnavailable,
            machine_id: Some(machine_id.into()),
            message,
            fix: Some(fix),
        };
        let target = (self.deps.machines)().into_iter().find(|machine| machine.machine_id == machine_id && !machine.self_);
        let Some(target) = target else {
            return refusal(problem("There is no such machine to wake.".into(), "Pick a machine from the Machines list.".into()));
        };
        let attempts = self.plan(machine_id, options);
        let outcomes = rt::promise::all_settled(attempts.iter().map(|attempt| send(self.deps.clone(), attempt.clone()))).await;
        let sent = attempts.iter().zip(&outcomes).find(|(_, outcome)| outcome.is_ok());
        if let Some((attempt, _)) = sent {
            return Ok(WakeMachineResponse { sent: true, via: Some(attempt.sender_id.clone()), problem: None });
        }
        let (Some(attempt), Some(Err(failure))) = (attempts.first(), outcomes.first()) else { return refusal(wake_unavailable(&target)) };
        let sender = &attempt.sender_name;
        refusal(problem(
            format!("{sender} could not send the wake packet: {}", error_text(failure)),
            format!("Try again; if it keeps failing, check {sender} is online and connected to Orquester."),
        ))
    }
}

// The daemon's own host

/// The magic packet: 6 × 0xFF, then the MAC 16 times.
fn magic_packet(mac: &str) -> Result<Vec<u8>> {
    let bytes = rt::buffer::from_hex(&mac.replace(':', ""));
    if bytes.len() != 6 {
        return Err(Error::new("not a MAC address"));
    }
    Ok([vec![0xff; 6], bytes.repeat(16)].concat())
}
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
        rt::os::network_interfaces()
            .into_iter()
            .filter(|(name, _)| !virtual_interface().test(name))
            .flat_map(|(_, entries)| entries)
            .filter(|entry| entry.family == "IPv4" && !entry.internal)
            .filter_map(|entry| {
                let prefix: i64 = entry.cidr?.split('/').nth(1)?.parse().ok()?;
                let network = network_of(&entry.address, prefix)?;
                if prefix >= 31 || entry.address.starts_with("169.254.") {
                    return None;
                }
                let broadcast = int_to_ipv4(network + (1u64 << (32 - prefix)) - 1);
                Some(WakeLan { ipv4: entry.address, prefix_length: prefix, broadcast, wired: true })
            })
            .collect()
    }
    async fn send(&self, mac: &str, broadcast: &str) -> Result<()> {
        let Some(lan) = self.lans().into_iter().find(|entry| entry.broadcast == broadcast) else {
            return Err(Error::new(format!("{broadcast} is not the broadcast address of a network this host is on")));
        };
        let packet = magic_packet(mac)?;
        let socket = create_socket(SocketType::Udp4);
        let sent = async {
            socket.bind(0, Some(&lan.ipv4)).await?;
            socket.set_broadcast(true)?;
            for port in &self.ports {
                socket.send(packet.clone(), *port, Some(broadcast)).await?;
            }
            Ok(())
        }
        .await;
        socket.close();
        sent
    }
}

#[cfg(test)]
#[path = "wake_test.rs"]
mod wake_test;
