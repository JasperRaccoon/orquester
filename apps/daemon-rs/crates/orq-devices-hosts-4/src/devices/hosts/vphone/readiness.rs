//! Port of apps/daemon/src/devices/hosts/vphone/readiness.ts: what a Mac needs before it can run vphone research VMs, probed over the box
//! link (the checks mirror vphone-ws's `HostReadiness` and vphone-cli's host-setup guide). Each check that fails says in plain English what
//! is wrong and gives the exact command that fixes it; Orquester never changes SIP, AMFI or boot-args itself. Only the template can be built
//! for the owner (the `vphone-template` setup action), from the IPSWs set in Settings, when the agent may use sudo.
//!
//! The evaluators are pure (tested against captured command outputs); [`probe_vphone_host`] gathers those outputs.
use super::cli::{VphoneBoxLink, VphoneCliLocation, VphoneMachine, VphoneTemplate};
use orq_api_5::api_pkg::DeviceReadinessCheck;
use rt::abort::AbortSignal;
use std::rc::Rc;

/// The setup action that builds the template.
pub const VPHONE_TEMPLATE_ACTION: &str = "vphone-template";

/// Where vphone-cli may be (besides `$VPHONE_CLI_PATH` and PATH).
const VPHONE_CLI_CANDIDATES: &[&str] = &["/opt/homebrew/bin/vphone-cli", "/usr/local/bin/vphone-cli"];
const VPHONE_LAUNCHPAD_CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/vphone-launchpad-cli",
    "/usr/local/bin/vphone-launchpad-cli",
    "/Applications/vphone-launchpad.app/Contents/MacOS/vphone-launchpad-cli",
];

/// `vphone-cli host preflight`'s outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VphonePreflight {
    pub exit_code: i64,
    pub last_line: String,
}

/// Everything the checks read, as captured from the Mac.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VphoneProbe {
    /// vphone-cli (or vphone-launchpad-cli) as found; `None`: neither.
    pub cli: Option<VphoneCliLocation>,
    /// `sw_vers -productVersion`.
    pub macos_version: String,
    /// `sysctl -n kern.hv_vmm_present`.
    pub hv_vmm_present: String,
    /// `csrutil allow-research-guests status`.
    pub research_guests: String,
    /// `nvram boot-args`.
    pub boot_args: String,
    /// `ps -ax -o command=`.
    pub processes: String,
    /// `None` when not run.
    pub preflight: Option<VphonePreflight>,
    pub templates: Vec<VphoneTemplate>,
    pub machines: Vec<VphoneMachine>,
}

/// What the checks read besides the probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VphoneReadinessContext {
    /// Both IPSW sources are set for this machine in Settings.
    pub sources_set: bool,
    /// The box agent runs as root or has passwordless sudo (building a template needs root).
    pub can_elevate: bool,
}

/// What a lease's machine is cloned from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VphoneCloneSource {
    Template { id: String, summary: String },
    Machine { name: String },
}

/// A usable (current) template, else the base machine to `vm clone`.
pub fn choose_clone_source(templates: &[VphoneTemplate], machines: &[VphoneMachine]) -> Option<VphoneCloneSource> {
    todo!()
}

/// Every check, in display order.
pub fn evaluate_vphone_readiness(probe: &VphoneProbe, context: VphoneReadinessContext) -> Vec<DeviceReadinessCheck> {
    todo!()
}

/// Gather the probe's outputs from the Mac (each command on its own, no shell; failures read as empty).
pub async fn probe_vphone_host(link: Rc<VphoneBoxLink>, signal: Option<&AbortSignal>) -> VphoneProbe {
    todo!()
}
