//! Port of apps/daemon/src/tailnet/service.ts: Tailscale on the daemon host, daemon-level (spec 2026-11-22 §4.7). Independent of the
//! boxes plugin, it owns
//!
//! - the daemon's tailnet HTTPS address (`https://<host>.ts.net:<port>`, Settings → Server): set up through the same `LocalTailscale`
//!   serve path as the boxes' "Set up for me", removed on request (Orquester's own route only), and checked every
//!   [`TAILNET_CHECK_INTERVAL_MS`]: recreated when missing or left pointing at a dead port Orquester recorded, never taken from another
//!   app;
//! - the one-time operator grant (`tailscale set --operator=<daemon user>`), after which serve changes need no sudo;
//! - shared dev-server previews (`https://<host>.ts.net:<port>` → `http://127.0.0.1:<port>`), removed when their chat closes or their port
//!   stops listening.
//!
//! Every decision is `decide.rs`'s (pure); this module gathers the facts (one `tailscale` read, TCP probes), runs the answer, records what
//! it created in `tailnet.json` (its proof of ownership) and publishes `TAILNET_CHANGED_EVENT` when the state changes. Every operation runs
//! one at a time.
use async_trait::async_trait;
use orq_api_5::api_pkg::{MachineProblem, TailnetChangedPayload, TailnetErrorCode, TailnetHttpsStatus, TailnetPreviewShare};
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale, ProxyTarget};
use rt::console::Logger;
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::{ErrorClass, LocalBoxFuture};
use std::borrow::Cow;
use std::rc::Rc;

/// How often the serve route and the previews are checked (spec §4.7.3).
pub const TAILNET_CHECK_INTERVAL_MS: i64 = 30_000;
const PROBE_TIMEOUT_MS: i64 = 1_000;
/// Dev-server ports a preview may share (below are system services; the tailnet port is the same number).
const MIN_PREVIEW_PORT: i64 = 1024;
const ADMIN_DNS_URL: &str = "https://login.tailscale.com/admin/dns";

rt::string_enum! {
    /// [`TailnetError::code`]: a `TailnetErrorCode`, or `PERMISSION_DENIED`.
    pub enum TailnetErrorCodeOrDenied {
        TailnetProblem = "TAILNET_PROBLEM",
        TailnetInvalidRequest = "TAILNET_INVALID_REQUEST",
        TailnetPreviewNotFound = "TAILNET_PREVIEW_NOT_FOUND",
        TailnetConfirmRequired = "TAILNET_CONFIRM_REQUIRED",
        PermissionDenied = "PERMISSION_DENIED",
    }
}
impl From<TailnetErrorCode> for TailnetErrorCodeOrDenied {
    fn from(code: TailnetErrorCode) -> Self {
        match code {
            TailnetErrorCode::TailnetProblem => Self::TailnetProblem,
            TailnetErrorCode::TailnetInvalidRequest => Self::TailnetInvalidRequest,
            TailnetErrorCode::TailnetPreviewNotFound => Self::TailnetPreviewNotFound,
            TailnetErrorCode::TailnetConfirmRequired => Self::TailnetConfirmRequired,
        }
    }
}

/// A refusal with its HTTP status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetError {
    pub status: u16,
    pub code: TailnetErrorCodeOrDenied,
    pub message: String,
    pub problem: Option<MachineProblem>,
    /// `TAILNET_CONFIRM_REQUIRED`: what reaches the daemon through the address.
    pub users: Option<Vec<String>>,
}
impl TailnetError {
    /// Without a problem or users.
    pub fn new(status: u16, code: impl Into<TailnetErrorCodeOrDenied>, message: impl Into<String>) -> Self {
        Self { status, code: code.into(), message: message.into(), problem: None, users: None }
    }
    pub fn with_problem(self, problem: MachineProblem) -> Self {
        Self { problem: Some(problem), ..self }
    }
    pub fn with_users(self, users: Vec<String>) -> Self {
        Self { users: Some(users), ..self }
    }
}
impl ErrorClass for TailnetError {
    /// The TS class sets no `name`.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("status".to_owned(), Value::from(self.status))]);
        props.extend(self.problem.as_ref().map(|problem| ("problem".to_owned(), rt::json::to_value(problem))));
        props.extend(self.users.as_ref().map(|users| ("users".to_owned(), rt::json::to_value(users))));
        props
    }
}

/// Whether something accepts a TCP connection at the target (its `host` and `port`; the `url` is not read).
pub type TcpProbe = Rc<dyn Fn(ProxyTarget) -> LocalBoxFuture<'static, bool>>;

/// The real [`TcpProbe`]: a connection within a second.
pub async fn tcp_probe(target: ProxyTarget) -> bool {
    todo!()
}

/// [`TailnetServiceDeps::host_port_for`]: `(project_path, port)`.
pub type HostPortForFn = Rc<dyn Fn(String, i64) -> LocalBoxFuture<'static, rt::Result<Option<i64>>>>;

/// What [`create_tailnet_service`] needs.
#[derive(Clone)]
pub struct TailnetServiceDeps {
    pub local: Rc<dyn LocalTailscale>,
    /// `tailnet.json` (`tailnet_store_path`).
    pub file: String,
    /// Atomic JSON write (the daemon's `write_json_file`): `(file, value)`.
    pub write_json: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, rt::Result<()>>>,
    /// Where the daemon's HTTP transport listens right now; `None` while it does not.
    pub listening: Rc<dyn Fn() -> Option<DaemonHttpAddress>>,
    /// Default [`tcp_probe`].
    pub probe: Option<TcpProbe>,
    /// The host port that reaches `port` of a box project's box (the dev-server forward, made on first use); `None` for a host project.
    /// Absent: every project is on the host.
    pub host_port_for: Option<HostPortForFn>,
    pub publish: Rc<dyn Fn(TailnetChangedPayload)>,
    /// What reaches the daemon through one of these `https://…ts.net[:port]` addresses (boxes in Tailscale mode, paired machines), in plain
    /// words; empty when nothing does. Turning the address off then needs an explicit confirm. Absent: nothing does.
    pub address_users: Option<Rc<dyn Fn(&[String]) -> Vec<String>>>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharePreviewInput {
    /// The port the caller's dev server listens on (in its box, for a box project). Any integer: the service refuses one out of range (a
    /// caller holding a fractional number passes 0, which is refused with the same words).
    pub port: i64,
    pub thread_id: Option<String>,
    /// The caller's project, to map a box project's port to its host forward.
    pub project_path: Option<String>,
}

/// Options of [`TailnetService::disable_https`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisableHttpsOptions {
    /// Turn it off even while something reaches the daemon through it.
    pub confirm: bool,
}

/// Options of [`TailnetService::stop_preview`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopPreviewOptions {
    /// Only that chat's.
    pub thread_id: Option<String>,
}

/// The daemon's Tailscale. An operation takes its place in the line when it is first polled: wrap one that is not awaited at once in
/// `rt::spawn`. Dropping the future once it started does not undo or stop the operation.
#[async_trait(?Send)]
pub trait TailnetService {
    /// Load `tailnet.json`, run the first check, then check every [`TAILNET_CHECK_INTERVAL_MS`]. Never fails: what goes wrong is logged.
    async fn start(&self);
    /// No more checks; resolves once the operation under way is done.
    async fn stop(&self);
    /// A fresh read, without changing anything.
    async fn https_status(&self) -> rt::Result<TailnetHttpsStatus>;
    /// Serve the daemon on the tailnet (or adopt the route already serving it). Fails with [`TailnetError`].
    async fn enable_https(&self) -> rt::Result<TailnetHttpsStatus>;
    /// Remove Orquester's own route(s) to the daemon and stop repairing. Fails with [`TailnetError`]: `TAILNET_CONFIRM_REQUIRED` while
    /// something reaches the daemon through the address and `confirm` is not set.
    async fn disable_https(&self, options: DisableHttpsOptions) -> rt::Result<TailnetHttpsStatus>;
    /// `tailscale set --operator=<daemon user>` through `sudo -n`. Fails with [`TailnetError`].
    async fn set_operator(&self) -> rt::Result<TailnetHttpsStatus>;
    /// Shared previews, all or one chat's.
    fn previews(&self, thread_id: Option<&str>) -> Vec<TailnetPreviewShare>;
    /// Share a dev server's port. Fails with [`TailnetError`].
    async fn share_preview(&self, input: SharePreviewInput) -> rt::Result<TailnetPreviewShare>;
    /// Stop sharing `port` (the host port, or for a chat its box port too). Answers what is left (that chat's).
    async fn stop_preview(&self, port: i64, options: StopPreviewOptions) -> rt::Result<Vec<TailnetPreviewShare>>;
    /// A closed chat's previews stop being shared (in the background).
    fn chat_closed(&self, thread_id: &str);
    /// One check now (the timer's), resolving when it is done.
    async fn check(&self) -> rt::Result<()>;
    /// Whether previews can be shared now: Tailscale runs with a MagicDNS name and HTTPS certificates.
    fn tools_available(&self) -> bool;
    /// `tools_available` changed. `off()` on the answer unsubscribes.
    fn on_tools_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// A service that has not started: nothing is read or checked before [`TailnetService::start`].
pub fn create_tailnet_service(deps: TailnetServiceDeps) -> Rc<dyn TailnetService> {
    todo!()
}
