//! Port of apps/daemon/src/machines/pairing/probe.ts
//!
//! The pairing run's probe lines (`orq-probe: key=value`, printed by the unattended pairing script, `boxes/bootstrap/bootstrap.rs`
//! `posix_machine_fixes` and the Windows script) as the machine's [`MachineProbeResult`]: passwordless sudo, and a `MachineProblem` with the exact fix
//! for every gap the run could not close. Only known keys and plain values are read; nothing else from the output is kept.
//!
//! Windows: `sudo=yes` is an administrator whose SSH session is elevated without a prompt (the script refuses to pair otherwise; orq-agent itself runs
//! as LocalSystem). `whpx`, `autologon`, `desktop` and `desktop-helper` become `whpx-off` and `no-desktop-session` problems. The fixes never involve
//! reading or printing a password.
use indexmap::IndexMap;
use orq_boxes_service_2::machines::ports::MachineProbeResult;

/// The probe facts in an output (later lines win).
pub fn parse_probe_lines(output: &str) -> IndexMap<String, String> {
    todo!()
}

/// Whom the probe's messages name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeContext {
    pub machine_id: String,
    pub machine_name: String,
    /// The login user the run used.
    pub user: String,
}

/// What the facts mean for the owner; `facts` empty means the run never got as far as the probes.
pub fn probe_result(facts: &IndexMap<String, String>, context: &ProbeContext, probed_at: &str) -> MachineProbeResult {
    todo!()
}

/// The bootstrap's own last error (`orq-bootstrap: error: …`, fixed text written by the script) for a `pair-bootstrap-failed` message; `None` when it
/// printed none. Anything token-like is masked.
pub fn bootstrap_error_line(output: &str) -> Option<String> {
    todo!()
}
