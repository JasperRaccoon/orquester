//! Port of apps/daemon/src/machines/pairing/index.ts
//!
//! "Pair over SSH" (tailnet machines spec §4.2 items 1–5, §4.9, §4.10): the [`MachinePairingPort`] the machines registry calls from its owner-only
//! `pair-ssh` route.
//!
//! 1. **Where and as whom.** The machine's `~/.ssh/config` alias — the owner's, else the first literal `Host` in the daemon user's `~/.ssh/config` that
//!    `ssh -G` resolves to the machine's MagicDNS name or a tailnet IP — else its MagicDNS name, else its first tailnet IP; the owner's user, port and
//!    identity file overrides on top (the request's win over the saved ones). With no alias, the daemon user's `~/.ssh/id_ed25519` is offered first. A
//!    user must be known: given, or set by `~/.ssh/config` for that host (`ssh -G`); otherwise the owner is asked for one rather than guessing this
//!    server's own user name.
//! 2. **Host key.** A first `ssh` with `StrictHostKeyChecking=yes` against the daemon user's own known_hosts: a known, matching key goes straight on; a
//!    changed one blocks pairing. An unknown one is fetched by an `ssh` run with every authentication method off that writes it into a throwaway
//!    known_hosts. When `ssh` connects directly (no proxy) to the machine's own MagicDNS name or tailnet IP, Tailscale's WireGuard session has already
//!    authenticated that node, so the offered key is pinned without asking. Otherwise it is answered as `confirm-host-key`, and the confirming call
//!    fetches it again and goes on only if it is the confirmed fingerprint. Either way exactly that key is pinned in a throwaway known_hosts for the
//!    rest of the run (strict checking), and the daemon user's own known_hosts is never written.
//! 3. **The bootstrap.** A `pairing` BYO record and its unattended pairing script (`byo.add_for_ssh`) with the daemon URL filled in: the daemon's tailnet
//!    HTTPS URL for a tailnet peer while `tailscale serve` routes to it, else the configured route. The script, which carries the bootstrap token, goes
//!    over stdin to `sh -s`: no secret is in any argv, here or on the machine. It probes and fixes the machine (linger, `/dev/kvm`, OOM protection;
//!    developer mode and Xcode on macOS) with `sudo -n` only, and installs `orq-agent`, which then connects on its own.
//!
//!    **Windows** (the registry says so, and `echo %OS%` answers `Windows_NT` from cmd.exe, or `%OS%` from a PowerShell login shell): the PowerShell
//!    script goes over stdin to `WINDOWS_PAIRING_COMMAND` instead. It needs an administrator (elevated over SSH without a prompt, which is what
//!    `sudo.passwordless` means there: `orq-agent` then runs as LocalSystem), installs the OrqAgent service and the desktop-session helper's logon task,
//!    and probes the Windows Hypervisor Platform and the desktop session ([`probe`]). It prints ASCII only, so the console's code page can't garble what
//!    is parsed here. No OOM protection on Windows (§4.9.3).
//! 4. **Result.** `pairing` once the script succeeded; otherwise the record is removed and the failure classified ([`classify`]). The probe's findings
//!    stay in [`MachinePairingPort::last_probe`] (in memory: the next pairing probes again).
//!
//! Raw `ssh` output is never logged or returned: problems carry fixed text naming the machine and the fix.
pub mod classify;
pub mod host_keys;
pub mod probe;
pub mod runner;

pub use classify::classify_ssh_failure;
pub use runner::{SshProcessRunner, SshRunResult};

use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxConnectionMode, BoxLocalTailscale, MachineSummary, PairMachineOverSshRequest, PairMachineOverSshResponse};
use orq_boxes_service_2::boxes::service::byo::ByoSshMachines;
use orq_boxes_service_2::machines::ports::{MachinePairingPort, MachineProbeResult, MachineTarget};
use rt::console::Logger;
use rt::{LocalBoxFuture, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// The route a paired machine is told to dial (TS `{ mode, daemonUrl }`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRoute {
    pub mode: BoxConnectionMode,
    pub daemon_url: String,
}

/// What [`create_machine_pairing`] uses. `None` takes the default.
#[derive(Clone)]
pub struct MachinePairingDeps {
    pub byo: Rc<dyn ByoSshMachines>,
    /// The configured route bring-your-own machines dial (`BoxSettings::route(byo)`); fails with a `BoxError` when there is none.
    pub byo_route: Rc<dyn Fn() -> Result<PairingRoute>>,
    /// The daemon host's Tailscale, read only: `LocalTailscale::state` (TS `Pick<LocalTailscale, "state">`); `None` when unavailable.
    pub local_tailscale: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, BoxLocalTailscale>>>,
    /// The machine as the registry shows it, for the `pairing` answer.
    pub summarize: Rc<dyn Fn(&str) -> Result<MachineSummary>>,
    /// `(machine_id, box_id)`: the BYO record pairing just created for a machine, before its bootstrap runs (`orq-agent` may connect before `ssh`
    /// returns). On failure the record is removed again.
    pub link_box: Option<Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<()>>>>,
    /// The daemon user's home (for `~/.ssh/id_ed25519`); default `os.homedir()`.
    pub home: Option<String>,
    /// The daemon user's name (what `ssh` would fall back to); default `os.userInfo().username`.
    pub local_user: Option<String>,
    /// Default `ssh` on PATH.
    pub ssh_binary: Option<String>,
    /// Default [`runner::spawn_ssh_runner`].
    pub run: Option<SshProcessRunner>,
    /// Where the throwaway known_hosts files go; default `os.tmpdir()`.
    pub temp_dir: Option<String>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` is used.
    pub logger: Rc<dyn Logger>,
}

const CONNECT_TIMEOUT_SECONDS: i64 = 15;
const CONFIG_TIMEOUT_MS: i64 = 10_000;
const PREFLIGHT_TIMEOUT_MS: i64 = 60_000;
/// The script downloads `orq-agent` (giving up after 3 min) and installs it.
const BOOTSTRAP_TIMEOUT_MS: i64 = 10 * 60_000;

/// The pairing port over `deps`.
pub fn create_machine_pairing(deps: MachinePairingDeps) -> Rc<dyn MachinePairingPort> {
    Rc::new(MachinePairing { deps, probes: RefCell::default(), in_flight: RefCell::default() })
}

struct MachinePairing {
    deps: MachinePairingDeps,
    /// Machine id → its latest probe.
    probes: RefCell<IndexMap<String, MachineProbeResult>>,
    /// Machine ids being paired now.
    in_flight: RefCell<IndexSet<String>>,
}
#[async_trait(?Send)]
impl MachinePairingPort for MachinePairing {
    async fn pair_over_ssh(&self, target: MachineTarget, request: PairMachineOverSshRequest) -> Result<PairMachineOverSshResponse> {
        todo!()
    }
    fn last_probe(&self, machine_id: &str) -> Option<MachineProbeResult> {
        self.probes.borrow().get(machine_id).cloned()
    }
}
