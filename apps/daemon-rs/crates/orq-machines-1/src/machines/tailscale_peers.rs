//! Port of apps/daemon/src/machines/tailscale-peers.ts
//!
//! The daemon host's view of its tailnet (tailnet machines spec §4.1.1–4.1.2): `Self` and every `Peer` from Tailscale's LocalAPI
//! (`GET /localapi/v0/status` over `tailscaled.sock`), falling back to `tailscale status --json` (no shell, short timeout) when the socket is not there
//! or refuses. When neither works the read is a `tailscale-unavailable` problem that names the fix.
//!
//! Read-only: nothing here changes Tailscale state. The JSON is parsed field by field and anything unexpected is skipped, never thrown on; stderr and
//! raw bodies are never logged or returned.
use orq_api_5::api_pkg::{MachineOs, MachineProblem, MachineProblemCode};
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;
use std::sync::LazyLock;

/// Where `tailscaled` listens on Linux (world-writable on hosts where the daemon user may read status).
pub const TAILSCALED_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
/// The Host header the LocalAPI requires on its unix socket.
const LOCALAPI_HOST: &str = "local-tailscaled.sock";
const LOCALAPI_STATUS_PATH: &str = "/localapi/v0/status";
const READ_TIMEOUT_MS: i64 = 5_000;
/// A status body is a few KiB per peer; anything far larger is not a status.
const MAX_STATUS_BYTES: usize = 16 * 1024 * 1024;

/// One node of the tailnet as the registry uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetNode {
    /// Tailscale's stable node id (`ID` in the status JSON; `StableID` in some builds).
    pub stable_id: String,
    /// The OS hostname as Tailscale reports it ("jasper", "Eduard’s MacBook Pro").
    pub host_name: String,
    /// MagicDNS name without the trailing dot; `None` when the node has none.
    pub dns_name: Option<String>,
    pub os: MachineOs,
    pub online: bool,
    /// ISO time last seen; `None` when Tailscale reports the zero time (online now, or never).
    pub last_seen_at: Option<String>,
    /// IPv4 first.
    pub tailnet_ips: Vec<String>,
}

/// The tailnet as one status body tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetStatus {
    /// `Running` when connected; `Stopped`, `NeedsLogin`, … otherwise (then `self_` and `peers` are empty).
    pub backend_state: String,
    /// TS `self`. This daemon's own node; `None` when the status has none (logged out).
    pub self_: Option<TailnetNode>,
    pub peers: Vec<TailnetNode>,
}

rt::string_enum! {
    /// Which source answered a [`TailnetRead`].
    pub enum TailnetReadVia { Localapi = "localapi", Cli = "cli" }
}

/// What reading the tailnet gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TailnetRead {
    /// `ok: true`.
    Ok { status: TailnetStatus, via: TailnetReadVia },
    /// `ok: false`: the problem names the fix.
    Failed { problem: MachineProblem },
}

/// Parse a LocalAPI / `tailscale status --json` body. `None` when it is not a status at all; a stopped or logged-out backend reads as no nodes
/// (Tailscale keeps its last map, which is stale).
pub fn parse_tailnet_status(json: &str) -> Option<TailnetStatus> {
    todo!()
}

/// Reads one status body; fails when the source is not usable.
pub type StatusSource = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>>;

/// The LocalAPI status over `socket_path` (default [`TAILSCALED_SOCKET`]).
pub fn local_api_status_source(socket_path: Option<&str>) -> StatusSource {
    todo!()
}

/// `tailscale status --json` (no shell); `binary` defaults to `tailscale`.
pub fn cli_status_source(binary: Option<&str>) -> StatusSource {
    todo!()
}

/// Neither source works.
pub static TAILSCALE_UNAVAILABLE_PROBLEM: LazyLock<MachineProblem> = LazyLock::new(|| MachineProblem {
    code: MachineProblemCode::TailscaleUnavailable,
    machine_id: None,
    message: "Orquester can't read this server's Tailscale status, so it can't list your tailnet machines.".to_owned(),
    fix: Some(
        "Install Tailscale on the Orquester host and run `sudo tailscale up`; if it runs already, check that `tailscale status` works for the user the Orquester daemon runs as."
            .to_owned(),
    ),
});

/// Tailscale answers but is not connected to the tailnet (stopped, logged out).
pub fn tailscale_not_running_problem(backend_state: &str) -> MachineProblem {
    todo!()
}

/// Options of [`create_tailnet_reader`].
#[derive(Clone, Default)]
pub struct TailnetReaderOptions {
    /// Default [`local_api_status_source`].
    pub local_api: Option<StatusSource>,
    /// Default [`cli_status_source`].
    pub cli: Option<StatusSource>,
}

/// Reads the tailnet. [`create_tailnet_reader`]'s never fails; an injected one may.
pub type TailnetReader = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<TailnetRead>>>;

/// Read the tailnet: the LocalAPI first, then the CLI; never fails.
pub fn create_tailnet_reader(options: TailnetReaderOptions) -> TailnetReader {
    todo!()
}
