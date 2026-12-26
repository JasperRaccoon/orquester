//! Port of apps/daemon/src/boxes/bootstrap/bootstrap.ts
//!
//! Box bootstraps (spec §5, §6, §8.2): the first thing a new box runs. Every variant does the same four things:
//!
//! 1. Puts the single-use bootstrap token (and the Tailscale auth key, if any) in mode-0600 files in `orq-agent`'s data dir:
//!    never in argv, never in a log.
//! 2. Optionally joins the tailnet (`tailscale up --auth-key file:…`; containers run `tailscaled` in userspace-networking mode
//!    and point `orq-agent` at its proxy).
//! 3. Downloads `orq-agent` from `<daemonUrl>/api/boxes/agent/<platform>` with `Authorization: Bearer <bootstrap token>` and
//!    checks that it runs.
//! 4. Starts it: `orq-agent install-service` where a service manager can own it (systemd as root; Windows), otherwise
//!    `exec orq-agent run` in the foreground.
//!
//! The staged POSIX variant (for size-capped startup scripts) splits this after step 2: the per-box first stage then downloads
//! the generic second stage (steps 3 and 4, [`bootstrap_second_stage`]) from `<daemonUrl>/api/boxes/bootstrap/<variant>` with
//! the same bearer token and runs it, handing it the URL, box id, token file path and proxy in its environment.
//!
//! What `orq-agent` receives ([`ORQ_AGENT_ENV`]): the daemon URL, the box id, the PATH of the token file (it deletes the file
//! after its first connect and prefers its stored box credential from then on), and `ORQ_PROXY` when it must dial through
//! tailscaled's userspace proxy. It never gets the token itself in its environment.
//!
//! Data dir (shared with `orq-agent`): `/var/lib/orq-agent` as root, else `~/.orq-agent`; Windows `C:\orq\agent`. The
//! executable lands in `<dir>/bin/`.
use orq_api_5::api_pkg::ByoMachineKind;
use orq_boxes_1::boxes::contracts::{BootstrapInput, BoxBootstrap};
use rt::Result;

/// The type of [`ORQ_AGENT_ENV`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrqAgentEnv {
    /// Origin (optionally with a base path) `orq-agent` downloads itself from and dials.
    pub daemon_url: &'static str,
    pub box_id: &'static str,
    /// Path of the mode-0600 file holding the bootstrap token; `orq-agent` deletes it after its first connect.
    pub bootstrap_token_file: &'static str,
    /// `http://127.0.0.1:1055` when the box reaches the daemon through tailscaled's userspace networking (containers):
    /// `orq-agent` must open its daemon connections (binary download and the connect WebSocket) through this HTTP CONNECT
    /// proxy. Nothing else in the box uses it.
    pub proxy: &'static str,
    /// `1` on GitHub Actions macOS runners: authenticate with an Actions OIDC token (see `github/oidc.rs`).
    pub github_oidc: &'static str,
    /// Container env only: read by the start command, written to the token file, then unset.
    pub bootstrap_token: &'static str,
    /// Container env only: read by the start command, written to a 0600 file for `tailscale up`, then unset.
    pub tailscale_auth_key: &'static str,
}

/// Environment variables of the bootstrap ↔ `orq-agent` contract.
pub const ORQ_AGENT_ENV: OrqAgentEnv = OrqAgentEnv {
    daemon_url: "ORQ_DAEMON_URL",
    box_id: "ORQ_BOX_ID",
    bootstrap_token_file: "ORQ_BOOTSTRAP_TOKEN_FILE",
    proxy: "ORQ_PROXY",
    github_oidc: "ORQ_GITHUB_OIDC",
    bootstrap_token: "ORQ_BOOTSTRAP_TOKEN",
    tailscale_auth_key: "ORQ_TAILSCALE_AUTHKEY",
};

/// Where tailscaled's userspace SOCKS5 and HTTP proxies listen inside containers.
pub const TAILSCALE_USERSPACE_PROXY: &str = "http://127.0.0.1:1055";

/// POSIX data dir when the bootstrap runs as root (cloud-init always does).
pub const POSIX_ROOT_DATA_DIR: &str = "/var/lib/orq-agent";
pub const WINDOWS_DATA_DIR: &str = "C:\\orq\\agent";

/// How long the bootstrap keeps retrying the `orq-agent` download (daemon briefly down, DNS not up yet).
const DOWNLOAD_DEADLINE_SECONDS: i64 = 15 * 60;
/// Pairing over SSH: the owner is waiting on the result, so a daemon the machine can't reach fails sooner.
const UNATTENDED_DOWNLOAD_DEADLINE_SECONDS: i64 = 3 * 60;

/// OOM protection (tailnet machines spec §4.9): the file name of every systemd drop-in Orquester writes for it, so removal
/// finds exactly its own ([`byo_unpair_cleanup_script`]).
pub const OOM_DROPIN_NAME: &str = "orquester-oom.conf";
/// Strongly negative, not -1000: -1000 makes a process unkillable, so a runaway leak in one of these services would leave the
/// kernel nothing to free; at -900 it is still the last resort.
pub const OOM_SCORE_ADJUST: i64 = -900;
/// The drop-in itself (a `[Service]` section, valid for system and user units). Its last line carries [`OOM_SCORE_ADJUST`].
pub const OOM_DROPIN_LINES: &[&str] = &[
    "# Written by Orquester: the kernel's OOM killer must not pick this service, or the machine",
    "# drops off the network. Removed when the machine is removed from Orquester.",
    "[Service]",
    "OOMScoreAdjust=-900",
];
const SYSTEMD_SYSTEM_DIR: &str = "/etc/systemd/system";
const SYSTEMD_USER_CONF_DIR: &str = "/etc/systemd/user.conf.d";
/// `systemd-user.conf` `DefaultOOMScoreAdjust=` exists from systemd 250 on.
const MIN_SYSTEMD_FOR_USER_OOM: i64 = 250;

/// Lines the pairing script prints in unattended mode (pairing over SSH), one fact each: `orq-probe: <key>=<value>`. Parsed by
/// `machines/pairing/probe.rs`; never carries a secret.
pub const PAIRING_PROBE_PREFIX: &str = "orq-probe:";

/// The scheduled task `orq-agent install-desktop-helper` registers (`apps/box-agent/internal/agent/desktop_task.go`
/// `desktopTaskName`): the pairing script ends it before replacing the executable.
pub const WINDOWS_DESKTOP_HELPER_TASK: &str = "Orquester desktop helper";

/// How pairing over SSH runs the Windows pairing script on a Windows machine: the script on stdin (Win32-OpenSSH hands the
/// command to cmd.exe or PowerShell alike), never in an argument.
pub const WINDOWS_PAIRING_COMMAND: &str = "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command -";

/// The second stage's variants (`box_routes::bootstrap_script(variant)`): VMs, and containers (no service manager).
const BOOTSTRAP_STAGE2_VARIANTS: &[&str] = &["posix", "container"];

/// Where a bring-your-own machine keeps `orq-agent` when the pairing script runs as its user.
const BYO_MACOS_AGENT_PATH: &str = "$HOME/Library/Application Support/Orquester/orq-agent";
const BYO_LINUX_ROOT_AGENT_PATH: &str = "/usr/local/bin/orq-agent";
const BYO_LINUX_USER_AGENT_PATH: &str = "$HOME/.local/bin/orq-agent";

/// What a bring-your-own machine's pairing script needs (`service/byo.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByoPairingScriptInput {
    pub box_id: String,
    pub daemon_url: String,
    /// The single-use bootstrap token minted when the pairing code was spent.
    pub bootstrap_token: String,
    /// `windows`: a PowerShell script; otherwise POSIX sh.
    pub kind: ByoMachineKind,
    /// The owner's name for the machine (only shown in the script's messages).
    pub name: String,
    /// Pairing over SSH (`machines/pairing`): nobody is at a terminal, so the script never asks for a sudo password, gives up on
    /// an unreachable daemon sooner, and reports each probe as a [`PAIRING_PROBE_PREFIX`] line. TS's optional: `false`.
    pub unattended: bool,
}

/// Validate and normalise the daemon URL: https (http only for loopback), no credentials, query or fragment, no trailing slash.
pub fn normalize_daemon_url(raw: &str) -> Result<String> {
    todo!()
}

/// Removes what pairing added on a Linux machine (tailnet machines spec §4.2.7), run through `orq-agent` just before it
/// uninstalls itself: the OOM drop-ins ([`OOM_DROPIN_NAME`]) for `tailscaled`, the user manager and the user unit, and the
/// `user.conf.d` default, after which the running processes get their units' scores back. `orq-agent install-service`'s own
/// system drop-in dir is removed by its uninstall. Linger and `kvm` group membership stay: they are fixes to the machine itself
/// that other software may rely on, not Orquester's.
///
/// Exits 3 and prints `orq-leftover: <path>` for each file it could not remove (no root or passwordless sudo); never prompts.
pub fn byo_unpair_cleanup_script() -> String {
    todo!()
}

/// The second stage of a staged bootstrap: everything after the tailnet join (download `orq-agent`, start it). Generic per
/// variant (no box id, URL or secret in it): the first stage's environment supplies the daemon URL, the box id, the token file
/// path and, behind tailscaled's userspace proxy, `ORQ_PROXY` ([`ORQ_AGENT_ENV`]). `None` for an unknown variant.
pub fn bootstrap_second_stage(variant: &str) -> Option<String> {
    todo!()
}

/// The script `curl -fsSL <daemon>/api/boxes/pair/<code> | sh` runs on the owner's own machine: the POSIX bootstrap's pieces
/// (token file, platform, download), then `orq-agent` installed where its user can update it (macOS
/// `~/Library/Application Support/Orquester/orq-agent`; Linux `/usr/local/bin/orq-agent` as root, else
/// `~/.local/bin/orq-agent`, linked into `/usr/local/bin` with sudo when sudo is there: the service runs the real file, which
/// the user can replace on updates) and `orq-agent install-service`: a LaunchAgent in the user's GUI session on macOS, a systemd
/// (user) service on Linux. The bootstrap token goes into a 0600 file in the data dir and is exchanged for the machine's
/// credential (also 0600) on its first connect. No tailnet join: the machine dials the configured URL as it is. Before
/// `install-service` it probes and fixes the machine (linger, `/dev/kvm`, OOM protection; developer mode and Xcode on macOS)
/// with root or `sudo -n` only. Windows gets the PowerShell variant. Fails on an input that must not reach a script.
pub fn byo_pairing_script(input: &ByoPairingScriptInput) -> Result<String> {
    todo!()
}

/// The Windows pairing command for the owner's PowerShell or cmd window: a child `powershell` fetches the one-time script and
/// runs it (its `exit` ends the child, not the owner's window; the execution policy does not apply to a script that never
/// touches the disk). Fails on a URL a command cannot carry.
pub fn byo_windows_pairing_command(pair_url: &str) -> Result<String> {
    todo!()
}

/// Build every bootstrap variant for one box: a [`BuildBootstrap`](orq_boxes_1::boxes::contracts::BuildBootstrap) once in an
/// `Rc` (`Rc::new(build_bootstrap)`). Fails on invalid input.
pub fn build_bootstrap(input: &BootstrapInput) -> Result<BoxBootstrap> {
    todo!()
}
