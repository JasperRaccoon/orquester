//! Port of apps/daemon/src/machines/pairing/classify.ts
//!
//! SSH failures as [`MachineProblem`]s (tailnet machines spec §4.10): `ssh` exits 255 for its own errors, and its stderr names which one. The problem
//! names the machine and the fix; raw stderr is never kept, returned or logged (a banner or a remote line may carry keys or `tskey-` values).
use super::runner::SshRunResult;
use orq_api_5::api_pkg::MachineProblem;

/// Who and where the failed run tried to reach, for the message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshFailureContext {
    pub machine_id: String,
    /// The machine's name in Orquester (`jasper`).
    pub machine_name: String,
    /// What `ssh` was pointed at: a MagicDNS name, a tailnet IP or a `~/.ssh/config` alias.
    pub destination: String,
    /// The login user, when known.
    pub user: Option<String>,
    pub port: Option<i64>,
    /// The private key the daemon offers (its `.pub` is what the machine must authorize).
    pub identity_file: Option<String>,
}

/// Classify a failed `ssh` run; `None` when `ssh` itself succeeded and the remote command failed (exit status other than 255, not killed): that is the
/// caller's (`pair-bootstrap-failed`).
pub fn classify_ssh_failure(result: &SshRunResult, context: &SshFailureContext) -> Option<MachineProblem> {
    todo!()
}
