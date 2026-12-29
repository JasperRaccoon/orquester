//! Port of apps/daemon/src/machines/ports.ts
//!
//! The seams between the machines registry and the features that act on machines. The
//! registry (`machines/`) owns policy and summaries; pairing, agent SSH and Wake-on-LAN implement these ports and are wired in at startup, and
//! boxes and devices read [`MachineAccessPort`] to enforce visibility and capabilities.
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    MachineOs, MachineProblem, MachineSshOverrides, MachineSudoInfo, PairMachineOverSshRequest, PairMachineOverSshResponse, WakeMachineResponse,
};
use orq_config_3::config_pkg::{MachineCapabilities, MachineCapability, MachineVisibility};
use rt::Result;
use rt::events::Subscription;
use std::rc::Rc;

/// What the registry knows about one machine when another feature acts on it.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineTarget {
    pub machine_id: String,
    pub name: String,
    /// MagicDNS name without the trailing dot, when the machine is a tailnet peer.
    pub dns_name: Option<String>,
    pub tailnet_ips: Vec<String>,
    pub os: MachineOs,
    /// The paired BYO box behind this machine, if paired.
    pub box_id: Option<String>,
    /// The owner's per-machine SSH overrides (user, port, identity file, `~/.ssh/config` alias).
    pub ssh: MachineSshOverrides,
}

/// The last pairing-time probe of a machine: passwordless sudo and the problems found, each with its fix.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineProbeResult {
    pub sudo: MachineSudoInfo,
    pub problems: Vec<MachineProblem>,
}

/// Pair over SSH and the probe that runs with it; implemented by `machines/pairing`.
#[async_trait(?Send)]
pub trait MachinePairingPort {
    async fn pair_over_ssh(&self, target: MachineTarget, request: PairMachineOverSshRequest) -> Result<PairMachineOverSshResponse>;
    /// The latest probe of a machine, or `None` if it was never probed.
    fn last_probe(&self, machine_id: &str) -> Option<MachineProbeResult>;
}

/// One machine-level agent SSH alias: a Free-use machine with Commands and SSH on, reached through its paired box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachineSshAccessEntry {
    pub machine_id: String,
    pub box_id: String,
    /// The alias name without the `orq-` prefix, from `agent_ssh_alias_name`.
    pub alias: String,
}

/// An alias that works right now, and the command that opens a shell with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineSshAlias {
    pub alias: String,
    pub command: String,
}

/// Agent SSH aliases of the owner's machines; implemented by the agent SSH feature. The registry calls `sync` with the complete current set of
/// machine-level ones whenever policies or pairings change; entries not in the set are revoked.
#[async_trait(?Send)]
pub trait MachineSshAccessPort {
    async fn sync(&self, entries: Vec<MachineSshAccessEntry>) -> Result<()>;
    /// The box's machine-level alias for `thread_id`'s chat (`None`: anyone on the daemon's host); `None` when it has none (yet) or the chat runs
    /// where it does not work.
    fn machine_alias(&self, box_id: &str, thread_id: Option<&str>) -> Option<MachineSshAlias>;
    /// The chat's own alias of a box lent to it; `None` when it has none (yet).
    fn chat_alias(&self, thread_id: &str, box_id: &str) -> Option<MachineSshAlias>;
    /// An alias started or stopped working, or its command changed.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// Who a wake is for. The owner's own wake may be sent by any of their connected machines; an agent's (`agent`) never by a Hidden one, and its
/// answer never names one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MachineWakeOptions {
    pub agent: bool,
}

/// [`MachineWakePort::can_wake`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachineCanWake {
    pub can_wake: bool,
    /// The machine that would send.
    pub via: Option<String>,
}

/// Wake-on-LAN; implemented by the wake feature.
#[async_trait(?Send)]
pub trait MachineWakePort {
    fn can_wake(&self, machine_id: &str, options: MachineWakeOptions) -> MachineCanWake;
    async fn wake(&self, machine_id: &str, options: MachineWakeOptions) -> Result<WakeMachineResponse>;
}

/// A paired machine's effective policy, as boxes and devices see it.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineBoxPolicy {
    pub machine_id: String,
    pub visibility: MachineVisibility,
    pub capabilities: MachineCapabilities,
}

/// Implemented by the registry; boxes, devices and agent tools read it to enforce visibility and capabilities.
pub trait MachineAccessPort {
    /// The policy of the paired machine behind a BYO box, or `None` when the box is not a paired machine.
    fn policy_of_box(&self, box_id: &str) -> Option<MachineBoxPolicy>;
    /// Whether agents may use this box for a capability. Boxes that are not paired machines (rentals) are always allowed; a Hidden machine or one
    /// with the capability off is not.
    fn allows_box(&self, box_id: &str, capability: MachineCapability) -> bool;
    /// Notifies after any policy change, so callers can re-filter. The subscription's `off()` ends it.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}
