//! Port of apps/daemon/src/devices/direct/serve.ts: `tailscale serve` on the owner's device machine (tailnet machines spec §4.5 item
//! 1), the stream gate's loopback port behind the machine's own MagicDNS HTTPS name, so an HTTPS Orquester page can stream from it (a
//! valid certificate, no mixed-content block). Everything runs ON the machine through its box link, with the same CLI handling as the
//! daemon's own serve route (`boxes/tailscale/local.rs`: no shell, short timeouts, `sudo -n` only when Tailscale refuses the user,
//! never a password prompt) and the same ownership rules (`tailnet/decide.rs`: a route is ours when it proxies to the live gate or
//! sits on the port and target we recorded; any other app's route is never changed, removed or taken over).
//!
//! The CLI: `tailscale` on the PATH (Linux, Homebrew), or inside the App Store app on macOS
//! (`/Applications/Tailscale.app/Contents/MacOS/Tailscale`). Its record (`serve.json` beside the gate) holds the port and target
//! Orquester created.
use orq_api_5::api_pkg::MachineProblem;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_service_1::boxes::tailscale::local::{CommandRunner, LocalTailscale, ProxyTarget, ServeRoute, TailscaleSnapshot};
use rt::Env;
use std::rc::Rc;

/// HTTPS ports tried, in order, for a machine's direct stream (apart from the daemon's own 10000–10005).
pub const GATE_SERVE_PORTS: &[u16] = &[10043, 10044, 10045, 10046, 10047, 8444];

/// Where the CLI is and who runs it, from [`TAILSCALE_LOCATE_SCRIPT`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachineTailscaleCli {
    /// The CLI's path; `None` when Tailscale is not installed.
    pub cli: Option<String>,
    pub user: Option<String>,
    pub uid: Option<i64>,
}

/// Prints `cli=`, `user=`, `uid=` (constants only; the PATH comes from the env).
pub const TAILSCALE_LOCATE_SCRIPT: &str = r#"for c in "$(command -v tailscale 2>/dev/null)" /Applications/Tailscale.app/Contents/MacOS/Tailscale /opt/homebrew/bin/tailscale /usr/local/bin/tailscale /usr/bin/tailscale; do
  if [ -n "$c" ] && [ -x "$c" ]; then printf 'cli=%s\n' "$c"; break; fi
done
printf 'user=%s\n' "$(id -un 2>/dev/null)"
printf 'uid=%s\n' "$(id -u 2>/dev/null)"
"#;

/// Reads [`TAILSCALE_LOCATE_SCRIPT`]'s output.
pub fn parse_tailscale_locate(stdout: &str) -> MachineTailscaleCli {
    todo!()
}

const RUN_TIMEOUT_MS: i64 = 35_000;

/// The [`CommandRunner`] `create_local_tailscale` expects, run on the machine: `tailscale` (also after `sudo -n`) is the located CLI;
/// a non-zero exit fails with its output (`stdout`/`stderr` props), a missing CLI with `ENOENT`.
pub fn remote_tailscale_runner(link: Rc<dyn BoxConnection>, located: MachineTailscaleCli, env: Env) -> CommandRunner {
    todo!()
}

/// The machine's Tailscale, through `create_local_tailscale` with a runner on the machine (only `snapshot`, `serve_proxy` and
/// `unserve` are for calling).
pub fn machine_tailscale(link: Rc<dyn BoxConnection>, located: MachineTailscaleCli, env: Env) -> Rc<dyn LocalTailscale> {
    todo!()
}

/// What Orquester recorded creating on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateServeRecord {
    pub port: u16,
    pub target: ProxyTarget,
}

/// `serve.json`'s text; `None` when it is missing or not one.
pub fn parse_gate_serve_record(text: Option<&str>) -> Option<GateServeRecord> {
    todo!()
}

/// `serve.json`'s text.
pub fn serialize_gate_serve_record(record: &GateServeRecord) -> String {
    todo!()
}

rt::string_enum! {
    /// Why there is no direct tailnet route.
    pub enum GateUnavailableProblem {
        StatusUnreadable = "status-unreadable",
        TailscaleUnavailable = "tailscale-unavailable",
        MissingDns = "missing-dns",
        TailscaleHttpsDisabled = "tailscale-https-disabled",
        ServeUnreadable = "serve-unreadable",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateServeDecision {
    /// No direct tailnet route: Tailscale is missing, down, without HTTPS certificates, or unreadable (`problem` names the fix when
    /// there is one).
    Unavailable { problem: Option<GateUnavailableProblem> },
    /// A route on `port` proxies to the live gate. `adopt`: record it (made before, or moved).
    Serving { port: u16, adopt: bool },
    /// (Re)create Orquester's route on `port`.
    Create { port: u16 },
    /// Every candidate port serves another app: nothing is changed.
    NoPort,
}

/// The argument of [`decide_gate_serve`].
#[derive(Clone, Copy, Debug)]
pub struct GateServeInput<'a> {
    pub snapshot: &'a TailscaleSnapshot,
    /// The gate's loopback listener.
    pub live: &'a ProxyTarget,
    pub record: Option<&'a GateServeRecord>,
    /// Whether the recorded target still answers (probed only when it is not the live gate); `None` when not probed.
    pub record_target_alive: Option<bool>,
}

/// One check's decision about the gate's serve route (pure; `decide_https` and `choose_https_port` are the ownership rules).
pub fn decide_gate_serve(input: &GateServeInput<'_>) -> GateServeDecision {
    todo!()
}

/// The argument of [`own_gate_serve_ports`].
#[derive(Clone, Copy, Debug)]
pub struct OwnGateServePortsInput<'a> {
    pub live: Option<&'a ProxyTarget>,
    pub record: Option<&'a GateServeRecord>,
    pub routes: &'a [ServeRoute],
}

/// The serve ports Orquester may remove when the gate stops: its own only.
pub fn own_gate_serve_ports(input: &OwnGateServePortsInput<'_>) -> Vec<u16> {
    todo!()
}

/// What [`gate_serve_problem`] explains: a decision without a route, or a change that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateServeProblemInput {
    Unavailable { problem: Option<GateUnavailableProblem> },
    NoPort,
    Permission { user: String, mac_app: bool, command: String },
    Failed { message: String, command: String },
}

/// The problem a decision or a failed change leaves for the owner, naming the machine and the fix; `None` when none.
pub fn gate_serve_problem(input: &GateServeProblemInput, machine: &str) -> Option<MachineProblem> {
    todo!()
}
