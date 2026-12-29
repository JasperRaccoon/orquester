//! Port of apps/daemon/src/machines/pairing/classify.ts
//!
//! SSH failures as [`MachineProblem`]s: `ssh` exits 255 for its own errors, and its stderr names which one. The problem
//! names the machine and the fix; raw stderr is never kept, returned or logged (a banner or a remote line may carry keys or `tskey-` values).
use super::runner::SshRunResult;
use orq_api_5::api_pkg::{MachineProblem, MachineProblemCode};
use rt::re;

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
    let SshFailureContext { machine_id, machine_name, destination, .. } = context;
    let problem = |code: MachineProblemCode, message: String, fix: String| {
        Some(MachineProblem { code, machine_id: Some(machine_id.clone()), message, fix: Some(fix) })
    };
    if result.spawn_error.is_some() {
        return problem(
            MachineProblemCode::SshUnreachable,
            "The Orquester server has no ssh client, so it can't pair machines over SSH.".to_owned(),
            "Install OpenSSH's client (the `ssh` command) on the Orquester server.".to_owned(),
        );
    }
    if !result.timed_out && result.code != Some(255) {
        return None;
    }
    let user = context.user.as_deref().filter(|user| !user.is_empty());
    // A user a shell would split or unescape (`CORP\bob`) can only come from `~/.ssh/config`, which applies it without being named.
    let login = user.filter(|user| re!(r"^[\w.@$-]+$").test(user)).map_or_else(|| destination.clone(), |user| format!("{user}@{destination}"));
    // For a command to paste: a shell would expand the `$@` of `svc$@host`.
    let pasted_login = if login.contains('$') { format!("'{login}'") } else { login.clone() };
    let port = context.port.filter(|port| *port != 22).map(|port| format!(":{port}")).unwrap_or_default();
    // `jasper` or `jasper (jasper.tail1234.ts.net:2222)`: what the owner recognizes.
    let where_ =
        if destination == machine_name && port.is_empty() { machine_name.clone() } else { format!("{machine_name} ({destination}{port})") };
    match if result.timed_out { "timeout" } else { detail_of(&result.stderr) } {
        "changed" => problem(
            MachineProblemCode::SshHostKeyChanged,
            format!("The SSH host key of {where_} changed since the Orquester server last saw it, so pairing is blocked."),
            format!(
                "If {machine_name} was reinstalled or its SSH server was reset, remove the old key on the Orquester server (`ssh-keygen -R {destination}`) and pair again; otherwise someone may be intercepting the connection."
            ),
        ),
        "unknown" => problem(
            MachineProblemCode::SshHostKeyUnknown,
            format!("The SSH host key of {where_} isn't known to the Orquester server yet."),
            "Confirm its fingerprint to pair.".to_owned(),
        ),
        "resolve" => problem(
            MachineProblemCode::SshResolveFailed,
            format!("The Orquester server can't resolve {destination}, the SSH address of {machine_name}."),
            format!("Check the name or ~/.ssh/config alias, turn on MagicDNS in the tailnet, or pair with {machine_name}'s tailnet IP."),
        ),
        "auth" => {
            let public_key = format!("{}.pub", context.identity_file.as_deref().unwrap_or("~/.ssh/id_ed25519"));
            let whose = user.map_or_else(|| "the user's".to_owned(), |user| format!("{user}'s"));
            problem(
                MachineProblemCode::SshAuthRefused,
                format!("SSH from the Orquester server to {machine_name} must log in without a password, and {login} refused its key."),
                format!(
                    "Add the Orquester server's key ({public_key}) to {whose} ~/.ssh/authorized_keys on {machine_name} (for example `ssh-copy-id -i {public_key} {pasted_login}` from the Orquester server), or set the right user or identity file, then pair again."
                ),
            )
        }
        "refused" => problem(
            MachineProblemCode::SshUnreachable,
            format!("{where_} refused the SSH connection: its SSH server isn't running or listens on another port."),
            format!(
                "Turn on SSH on {machine_name} (Linux: `sudo systemctl enable --now ssh`; macOS: System Settings → General → Sharing → Remote Login), or set its SSH port, then pair again."
            ),
        ),
        "timeout" => problem(
            MachineProblemCode::SshUnreachable,
            format!("{where_} didn't answer over SSH: it may be asleep or off, or offline from the tailnet."),
            format!("Wake {machine_name} (open a Mac's lid, or press its power button) and check it is online in Tailscale, then pair again."),
        ),
        "proxy" => problem(
            MachineProblemCode::SshUnreachable,
            format!("The jump host or ProxyCommand that ~/.ssh/config uses to reach {where_} couldn't connect to it."),
            format!("Check that {machine_name} is on and that `ssh {pasted_login} true` works on the Orquester server, then pair again."),
        ),
        "dropped" => problem(
            MachineProblemCode::SshUnreachable,
            format!("The SSH connection to {where_} closed before login."),
            format!(
                "Check that SSH on {machine_name} accepts connections from the Orquester server (firewall, MaxStartups, a ProxyJump in ~/.ssh/config), then pair again."
            ),
        ),
        _ => problem(
            MachineProblemCode::SshUnreachable,
            format!("SSH from the Orquester server to {where_} failed."),
            format!("Run `ssh {pasted_login} true` on the Orquester server to see why, fix it, then pair again."),
        ),
    }
}

/// Which failure `ssh`'s stderr names; `other` when none is known.
fn detail_of(stderr: &str) -> &'static str {
    // Ordered: the first match wins (a changed key also prints "Host key verification failed").
    let patterns = [
        ("changed", re!(r"REMOTE HOST IDENTIFICATION HAS CHANGED|POSSIBLE DNS SPOOFING|Host key for \S+ has changed|Offending \S+ key in", "i")),
        ("unknown", re!(r"No \S+ host key is known for|Host key verification failed", "i")),
        (
            "resolve",
            re!(
                r"Could not resolve hostname|Name or service not known|nodename nor servname|Temporary failure in name resolution|No address associated with hostname|Unknown host",
                "i"
            ),
        ),
        (
            "auth",
            re!(
                r"Permission denied \(|Too many authentication failures|Authentication failed|no mutual signature|Load key .*: (invalid format|bad permissions|incorrect passphrase)|UNPROTECTED PRIVATE KEY FILE|Received disconnect from .*: 2: Too many",
                "i"
            ),
        ),
        ("proxy", re!(r"stdio forwarding failed|channel \d+: open failed|proxy dialog failed|ProxyCommand", "i")),
        ("refused", re!(r"Connection refused", "i")),
        (
            "timeout",
            re!(
                r"Connection timed out|Operation timed out|timed out during banner|No route to host|Network is unreachable|Host is down|Host is unreachable",
                "i"
            ),
        ),
        ("dropped", re!(r"Connection (closed|reset) by|kex_exchange_identification|banner exchange|Broken pipe", "i")),
    ];
    patterns.iter().find(|(_, pattern)| pattern.test(stderr)).map_or("other", |(detail, _)| detail)
}

#[cfg(test)]
#[path = "classify_test.rs"]
mod classify_test;
