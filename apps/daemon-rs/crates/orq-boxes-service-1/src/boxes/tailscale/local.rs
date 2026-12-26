//! Port of apps/daemon/src/boxes/tailscale/local.ts
//!
//! Tailscale on the daemon's own machine, through its `tailscale` CLI (no shell, short timeouts). One instance serves the whole daemon
//! (created in `start_daemon`): the boxes' Connection card reads [`LocalTailscale::state`], and the daemon-level tailnet service (`tailnet/`:
//! Settings → Server's HTTPS address, its 30 s repair, shared previews) reads [`LocalTailscale::snapshot`].
//!
//! The daemon listens on loopback, so a tailnet URL reaches it only where `tailscale serve` proxies an HTTPS port of this machine's
//! MagicDNS name to the daemon's HTTP port. `state`/`snapshot` report what is served (cached briefly; they never fail). Every serve change
//! ([`LocalTailscale::serve`], [`LocalTailscale::serve_proxy`], [`LocalTailscale::unserve`]) runs one at a time, first as the daemon's user
//! (it may be Tailscale's operator) and, when Tailscale refuses that user, once more through `sudo -n` (never a password prompt).
//! [`LocalTailscale::set_operator`] makes the daemon's user the operator, after which no change needs sudo.
//!
//! Tailscale's raw output is never logged: `tailscale debug prefs` carries node state, and only its `OperatorUser` is read.
use async_trait::async_trait;
use orq_api_5::api_pkg::BoxLocalTailscale;
use rt::{LocalBoxFuture, Promise, Result};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The HTTPS port "Set up for me" serves Orquester on (443 is often another server's).
pub const DEFAULT_TAILSCALE_SERVE_PORT: u16 = 10000;
const RUN_TIMEOUT_MS: i64 = 5_000;
/// Serving can take a moment while Tailscale provisions the certificate.
const SERVE_TIMEOUT_MS: i64 = 30_000;
const CACHE_MS: i64 = 10_000;
/// Ports tried, in order, when the default one serves something else.
pub const SERVE_PORT_CANDIDATES: &[u16] = &[DEFAULT_TAILSCALE_SERVE_PORT, 10001, 10002, 10003, 10004, 10005, 8443];

/// A program's whole output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    pub stdout: String,
    pub stderr: String,
}

/// Options of a [`CommandRunner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandRunnerOptions {
    pub timeout_ms: i64,
}

/// `(file, args, options)`: runs a program without a shell; fails when it cannot start (`code()` "ENOENT") or exits non-zero (the error
/// carries `stdout`/`stderr` as props).
pub type CommandRunner = Rc<dyn Fn(String, Vec<String>, CommandRunnerOptions) -> LocalBoxFuture<'static, Result<RunResult>>>;

/// The runner on this machine (`execFile`), TS's `execFileRunner` constant.
pub fn exec_file_runner() -> CommandRunner {
    todo!()
}

/// Where the daemon's HTTP transport listens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonHttpAddress {
    pub host: String,
    pub port: u16,
}

/// What [`create_local_tailscale`] uses.
#[derive(Clone)]
pub struct LocalTailscaleDeps {
    /// Where the daemon's HTTP transport listens (`transports.http`), read per call.
    pub daemon_http: Rc<dyn Fn() -> DaemonHttpAddress>,
    /// Default [`exec_file_runner`].
    pub run: Option<CommandRunner>,
    /// The daemon's OS user (named in the operator remedy).
    pub user: Option<Rc<dyn Fn() -> String>>,
    /// Whether the daemon runs as root (then no change needs sudo). Default: uid 0.
    pub is_root: Option<Rc<dyn Fn() -> bool>>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
}
impl LocalTailscaleDeps {
    /// The daemon's address, with every option at its default.
    pub fn new(daemon_http: Rc<dyn Fn() -> DaemonHttpAddress>) -> Self {
        Self { daemon_http, run: None, user: None, is_root: None, now: None }
    }
}

rt::string_enum! {
    /// Why Tailscale did not make a change: `permission` when it refuses the daemon's user and sudo needs a password.
    pub enum ChangeRefusalReason { Permission = "permission", Failed = "failed" }
}

/// Where the daemon is served now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Served {
    pub port: u16,
    pub sudo: bool,
}
/// Why it is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServeRefusal {
    pub reason: ChangeRefusalReason,
    pub message: String,
    /// `permission`: what the owner can run. Empty for `failed`.
    pub commands: Vec<String>,
}
/// TS `{ ok: true … } | { ok: false … }`: `Err` is an answer, not a failure.
pub type ServeResult = std::result::Result<Served, ServeRefusal>;

/// A change that was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed {
    /// It took sudo.
    pub sudo: bool,
}
/// A change that was not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRefusal {
    pub reason: ChangeRefusalReason,
    pub message: String,
    /// What the owner can run themselves (with `sudo`).
    pub command: String,
}
/// One serve change's outcome (`Err` is an answer, not a failure).
pub type ChangeResult = std::result::Result<Changed, ChangeRefusal>;

/// Where a serve handler proxies to: an `http://` origin with no path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTarget {
    /// Lowercase, without IPv6 brackets.
    pub host: String,
    pub port: u16,
    /// `http://<host>:<port>` (IPv6 bracketed).
    pub url: String,
}

rt::string_enum! {
    /// `web`: an HTTP(S) site on this machine's name; `tcp`: a TCP forward; `other`: anything else on the port.
    pub enum ServeRouteKind { Web = "web", Tcp = "tcp", Other = "other" }
}

/// One HTTPS (or TCP) port `tailscale serve` handles for this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServeRoute {
    pub port: u16,
    pub kind: ServeRouteKind,
    /// Clients reach it over TLS (an HTTPS site, or a TLS-terminated TCP forward).
    pub https: bool,
    /// The `/` handler's proxy (web) or the forward's address (tcp); `None` for files, text, paths or another scheme.
    pub target: Option<ProxyTarget>,
}

/// Everything one read of the CLI tells.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleSnapshot {
    pub installed: bool,
    /// The CLI reported a backend state, even if it wasn't Running.
    pub status_known: bool,
    pub running: bool,
    pub dns_name: Option<String>,
    pub tailnet_ip: Option<String>,
    /// HTTPS certificates are on for this machine's name (`CertDomains` lists it).
    pub https_certs: bool,
    /// `tailscale serve status` could be read (otherwise `routes` says nothing).
    pub serve_known: bool,
    pub routes: Vec<ServeRoute>,
    /// Ports that serve something already, on any name.
    pub used_ports: Vec<u16>,
    /// The daemon's user may change serve config without sudo; `None` when that could not be told.
    pub operator_ok: Option<bool>,
    /// The daemon's OS user.
    pub user: String,
}

/// Options of [`LocalTailscale::state`] and [`LocalTailscale::snapshot`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTailscaleReadOptions {
    /// Read again instead of answering what was read moments ago.
    pub fresh: bool,
}

/// Tailscale on one machine. Nothing here fails: a refusal is an answer.
#[async_trait(?Send)]
pub trait LocalTailscale {
    /// The current state (cached for 10 s; `fresh` re-reads).
    async fn state(&self, options: LocalTailscaleReadOptions) -> BoxLocalTailscale;
    /// The last state read, without running anything.
    fn cached(&self) -> Option<BoxLocalTailscale>;
    /// The full read behind [`Self::state`] (same cache).
    async fn snapshot(&self, options: LocalTailscaleReadOptions) -> TailscaleSnapshot;
    /// Serve the daemon on `port` of this machine's tailnet name.
    async fn serve(&self, port: u16) -> ServeResult;
    /// `tailscale serve --bg --https=<port> <target>`.
    async fn serve_proxy(&self, port: u16, target: &str) -> ChangeResult;
    /// `tailscale serve --https=<port> off`: removes that port's handler; the caller checks it is its own first.
    async fn unserve(&self, port: u16) -> ChangeResult;
    /// `tailscale set --operator=<daemon user>` (through `sudo -n` unless root).
    async fn set_operator(&self) -> ChangeResult;
    /// The command that makes the daemon's user the operator, for the owner to run.
    fn operator_command(&self) -> String;
}

// Parsing

/// What [`parse_tailscale_status`] reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedStatus {
    pub running: bool,
    pub dns_name: Option<String>,
    pub tailnet_ip: Option<String>,
    /// `CertDomains` lists this machine's name: HTTPS certificates are on.
    pub https_certs: bool,
}

/// `tailscale status --json`: `None` when the CLI didn't report a backend state.
pub fn parse_tailscale_status(json: &str) -> Option<ParsedStatus> {
    todo!()
}

/// `tailscale debug prefs`: whether `OperatorUser` is `user`. `None` when the output is not prefs.
pub fn parse_operator_user(json: &str, user: &str) -> Option<bool> {
    todo!()
}

/// The address `tailscale serve` should proxy to: loopback unless the daemon binds one specific other host.
pub fn serve_target(daemon: &DaemonHttpAddress) -> String {
    todo!()
}

/// A serve proxy (`http://127.0.0.1:47831`, `127.0.0.1:47831`, `47831`) as a [`ProxyTarget`]; `None` for anything else.
pub fn parse_proxy_target(text: &str) -> Option<ProxyTarget> {
    todo!()
}

/// Whether two targets reach the same listener (every loopback name counts as the same host).
pub fn same_proxy_target(a: &ProxyTarget, b: &ProxyTarget) -> bool {
    todo!()
}

/// A proxy target that reaches the daemon bound at `daemon`.
pub fn reaches_daemon(target: &ProxyTarget, daemon: &DaemonHttpAddress) -> bool {
    todo!()
}

/// What [`parse_serve_routes`] reads: the fields of the same names in [`TailscaleSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedServeRoutes {
    pub serve_known: bool,
    pub routes: Vec<ServeRoute>,
    pub used_ports: Vec<u16>,
}

/// `tailscale serve status --json` (also its `Foreground` sessions): every port this machine's name serves.
pub fn parse_serve_routes(json: &str, dns_name: Option<&str>) -> ParsedServeRoutes {
    todo!()
}

/// What [`parse_serve_status`] reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedServe {
    /// HTTPS ports of this machine's name that proxy `/` to the daemon.
    pub daemon_ports: Vec<u16>,
    /// Ports that serve something (anything) already.
    pub used_ports: Vec<u16>,
}

/// `tailscale serve status --json` (also its `Foreground` sessions): which ports serve the daemon.
pub fn parse_serve_status(json: &str, dns_name: Option<&str>, daemon: &DaemonHttpAddress) -> ParsedServe {
    todo!()
}

/// The `https://` address of a served port.
pub fn tailnet_url(dns_name: &str, port: u16) -> String {
    if port == 443 { format!("https://{dns_name}") } else { format!("https://{dns_name}:{port}") }
}

/// The command that serves the daemon on `port`.
pub fn serve_command(port: u16, daemon: &DaemonHttpAddress) -> String {
    todo!()
}

/// Tailscale's refusals for a user who may not change its config.
pub fn is_permission_error(text: &str) -> bool {
    todo!()
}

// The service

struct CliTailscale {
    this: Weak<CliTailscale>,
    daemon_http: Rc<dyn Fn() -> DaemonHttpAddress>,
    run: CommandRunner,
    user: Rc<dyn Fn() -> String>,
    is_root: Rc<dyn Fn() -> bool>,
    now: Rc<dyn Fn() -> i64>,
    /// With when it was read.
    cache: RefCell<Option<(i64, TailscaleSnapshot)>>,
    inflight: RefCell<Option<Promise<TailscaleSnapshot>>>,
    /// What the last change run as the daemon's user showed: allowed (true), refused (false), or nothing yet.
    changed_without_sudo: Cell<Option<bool>>,
    /// Serve changes run one at a time (the repair loop, previews and "Set up for me" share them): the last one queued.
    changes: RefCell<Promise<()>>,
}

/// Tailscale through its CLI, run by `deps.run`.
pub fn create_local_tailscale(deps: LocalTailscaleDeps) -> Rc<dyn LocalTailscale> {
    todo!()
}
