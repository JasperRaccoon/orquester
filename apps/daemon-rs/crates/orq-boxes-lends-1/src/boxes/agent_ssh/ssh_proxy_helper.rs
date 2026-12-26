//! Port of apps/daemon/src/boxes/agent-ssh/ssh-proxy-helper.mjs
//!
//! The ProxyCommand of every Orquester `orq-<name>` ssh alias (spec 2026-11-22 §4.3; protocol in `api_pkg/agent_ssh.rs`): connect to the daemon's
//! proxy socket, send one request line, read one answer line, then pipe stdin/stdout raw. On a refusal, print one line to stderr and exit 255 as ssh
//! does.
//!
//! TS runs the `.mjs` with the daemon's node; here it is the subcommand [`SSH_PROXY_HELPER_COMMAND`] of the daemon's own binary.

/// The `orquester-daemon` subcommand that runs [`run_ssh_proxy_helper`]. TS's `SSH_PROXY_HELPER_PATH`.
pub const SSH_PROXY_HELPER_COMMAND: &str = "ssh-proxy-helper";

/// The most of an answer line read before it counts as unreadable.
const MAX_ANSWER_BYTES: usize = 8192;

/// The helper's `main`. `args` are those after the subcommand: `<socket path> <alias> [<chat id>]`. Resolves to the exit code (0, or 255) once stdout
/// is flushed.
pub async fn run_ssh_proxy_helper(args: &[String]) -> i32 {
    todo!()
}
