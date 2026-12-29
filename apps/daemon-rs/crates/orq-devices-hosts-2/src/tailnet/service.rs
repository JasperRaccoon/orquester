//! Port of apps/daemon/src/tailnet/service.ts: Tailscale on the daemon host, daemon-level. Independent of the
//! boxes plugin, it owns
//!
//! - the daemon's tailnet HTTPS address (`https://<host>.ts.net:<port>`, Settings → Server): set up through the same `LocalTailscale`
//!   serve path as the boxes' "Set up for me", removed on request (Orquester's own route only), and checked every
//!   [`TAILNET_CHECK_INTERVAL_MS`]: recreated when missing or left pointing at a dead port Orquester recorded, never taken from another
//!   app;
//! - the one-time operator grant (`tailscale set --operator=<daemon user>`), after which serve changes need no sudo;
//! - shared dev-server previews (`https://<host>.ts.net:<port>` → `http://127.0.0.1:<port>`), removed when the last chat sharing
//!   them closes or their port stops listening.
//!
//! Every decision is `decide.rs`'s (pure); this module gathers the facts (one `tailscale` read, TCP probes), runs the answer, records what
//! it created in `tailnet.json` (its proof of ownership) and publishes `TAILNET_CHANGED_EVENT` when the state changes. Every operation runs
//! one at a time.
use super::decide::{
    ChooseHttpsPortInput, HttpsCheckInput, HttpsDecision, HttpsRecord, OwnHttpsRoutesInput, PreviewCheckInput, PreviewDecision, choose_https_port,
    decide_https, decide_preview, own_https_routes,
};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    MachineProblem, MachineProblemCode, TailnetChangedPayload, TailnetErrorCode, TailnetHttpsStatus, TailnetPreviewShare, TailnetServeState,
};
use orq_boxes_service_1::boxes::tailscale::local::{
    ChangeRefusal, ChangeRefusalReason, DEFAULT_TAILSCALE_SERVE_PORT, DaemonHttpAddress, LocalTailscale, LocalTailscaleReadOptions, ProxyTarget,
    SERVE_PORT_CANDIDATES, TailscaleSnapshot, parse_proxy_target, same_proxy_target, serve_target, tailnet_url,
};
use orq_config_3::config_pkg::{
    StoredTailnetHttps, StoredTailnetPreview, TailnetFile, create_default_tailnet_file, parse_tailnet_file, serialize_tailnet_file,
};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Map, Value};
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Deferred, Error, ErrorClass, LocalBoxFuture, Promise, date};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

/// How often the serve route and the previews are checked.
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
    fn class_name(&self) -> Cow<'static, str> {
        "TailnetError".into()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "problem", "users"]
    }
}

/// Whether something accepts a TCP connection at the target (its `host` and `port`; the `url` is not read).
pub type TcpProbe = Rc<dyn Fn(ProxyTarget) -> LocalBoxFuture<'static, bool>>;

/// The real [`TcpProbe`]: a connection within a second.
pub async fn tcp_probe(target: ProxyTarget) -> bool {
    let socket = rt::net::connect((target.port, target.host.as_str()));
    let connected = Deferred::new();
    let (up, down, idle) = (connected.clone(), connected.clone(), connected.clone());
    socket.set_timeout(PROBE_TIMEOUT_MS);
    socket.once_timeout(move || {
        idle.resolve(false);
    });
    socket.once_connect(move || {
        up.resolve(true);
    });
    socket.once_error(move |_| {
        down.resolve(false);
    });
    let ok = connected.promise().await;
    socket.destroy();
    ok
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
    /// something reaches the daemon through the address and `confirm` is not set, `TAILNET_PROBLEM` while the routes cannot be read.
    async fn disable_https(&self, options: DisableHttpsOptions) -> rt::Result<TailnetHttpsStatus>;
    /// `tailscale set --operator=<daemon user>` through `sudo -n`. Fails with [`TailnetError`].
    async fn set_operator(&self) -> rt::Result<TailnetHttpsStatus>;
    /// Shared previews, all or one chat's.
    fn previews(&self, thread_id: Option<&str>) -> Vec<TailnetPreviewShare>;
    /// Share a dev server's port. A port already shared is held by both callers, until each stopped it. Fails with [`TailnetError`].
    async fn share_preview(&self, input: SharePreviewInput) -> rt::Result<TailnetPreviewShare>;
    /// Stop sharing `port` (the host port, or for a chat its box port too). With a `thread_id`, for that chat only, so a port others share
    /// too stays served. Answers what is left (that chat's).
    async fn stop_preview(&self, port: i64, options: StopPreviewOptions) -> rt::Result<Vec<TailnetPreviewShare>>;
    /// A closed chat's previews stop being shared, except those others share too (in the background).
    fn chat_closed(&self, thread_id: &str);
    /// One check now (the timer's), resolving when it is done.
    async fn check(&self) -> rt::Result<()>;
    /// Whether previews can be shared now: Tailscale runs with a MagicDNS name and HTTPS certificates.
    fn tools_available(&self) -> bool;
    /// `tools_available` changed. `off()` on the answer unsubscribes.
    fn on_tools_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

// Problems: each names the fix

fn problem(code: MachineProblemCode, message: impl Into<String>, fix: impl Into<String>) -> MachineProblem {
    MachineProblem { code, machine_id: None, message: message.into(), fix: Some(fix.into()) }
}

fn readiness_problem(snap: &TailscaleSnapshot) -> Option<MachineProblem> {
    if !snap.installed {
        return Some(problem(
            MachineProblemCode::TailscaleUnavailable,
            "Tailscale isn't installed on this server.",
            "Install Tailscale on this server, then run `sudo tailscale up`.",
        ));
    }
    if !snap.running {
        return Some(problem(
            MachineProblemCode::TailscaleUnavailable,
            "Tailscale isn't running or signed in on this server.",
            "Run `sudo tailscale up` on this server.",
        ));
    }
    if named(snap).is_none() {
        return Some(problem(
            MachineProblemCode::TailscaleHttpsDisabled,
            "This server has no MagicDNS name, so it has no https://….ts.net address.",
            format!("Turn on MagicDNS and HTTPS Certificates on the DNS page of the Tailscale admin console ({ADMIN_DNS_URL})."),
        ));
    }
    if !snap.serve_known {
        return Some(problem(
            MachineProblemCode::TailscaleUnavailable,
            "Tailscale didn't answer `tailscale serve status` on this server.",
            "Check that tailscaled is running (`tailscale status`), then try again.",
        ));
    }
    None
}

/// The MagicDNS name; an empty one is none.
fn named(snap: &TailscaleSnapshot) -> Option<&str> {
    snap.dns_name.as_deref().filter(|name| !name.is_empty())
}

fn certs_problem() -> MachineProblem {
    problem(
        MachineProblemCode::TailscaleHttpsDisabled,
        "HTTPS certificates are off for this tailnet, so Tailscale can't serve https://….ts.net addresses.",
        format!("Turn on HTTPS Certificates on the DNS page of the Tailscale admin console ({ADMIN_DNS_URL})."),
    )
}

fn http_off_problem() -> MachineProblem {
    problem(
        MachineProblemCode::TailscaleServeFailed,
        "Orquester's HTTP transport is off, so there is nothing for Tailscale to serve.",
        "Turn on External HTTP access under Remote access above (host 127.0.0.1 is enough), then set up the tailnet address.",
    )
}

fn taken_problem(dns_name: Option<&str>, port: u16, by: Option<&str>, next: Option<u16>) -> MachineProblem {
    let place = dns_name.map_or_else(|| format!("Port {port}"), |name| format!("{name}:{port}"));
    let by = by.unwrap_or("something else");
    problem(
        MachineProblemCode::ServePortTaken,
        format!("{place} already serves {by} — another app's route, so Orquester left it alone."),
        match next {
            Some(next) => {
                format!("Set it up again to use port {next}, or remove that route with `tailscale serve --https={port} off` if the app is gone.")
            }
            None => "Remove a route you no longer need (`tailscale serve status` lists them; `tailscale serve --https=<port> off` removes one), then try again.".to_owned(),
        },
    )
}

fn change_problem(refusal: ChangeRefusal, operator_command: &str) -> MachineProblem {
    let ChangeRefusal { reason, message, command } = refusal;
    if reason == ChangeRefusalReason::Permission {
        let fix = format!("Run `{operator_command}` once on this server (or \"Allow without sudo\" in Settings → Server), then try again.");
        return problem(MachineProblemCode::TailscaleNotOperator, message, fix);
    }
    if rt::re!(r"serve is not enabled|https.*(not enabled|disabled)|certificate|cert", "i").test(&message) {
        let link = rt::re!(r"https:\/\/login\.tailscale\.com\/\S+").exec(&message).map_or(ADMIN_DNS_URL, |link| link.text());
        let fix = format!("Turn on HTTPS for this tailnet ({link}), then try again.");
        return problem(MachineProblemCode::TailscaleHttpsDisabled, message, fix);
    }
    problem(MachineProblemCode::TailscaleServeFailed, message, format!("Try again, or run `{command}` on this server to see Tailscale's full answer."))
}

fn problem_error(problem: MachineProblem) -> Error {
    TailnetError::new(409, TailnetErrorCode::TailnetProblem, problem.message.clone()).with_problem(problem).into()
}

fn invalid(message: String) -> Error {
    TailnetError::new(400, TailnetErrorCode::TailnetInvalidRequest, message).into()
}

/// Who shares a preview: chats, and `None` for the owner (always first).
fn sharers_of(preview: &StoredTailnetPreview) -> Vec<Option<String>> {
    std::iter::once(preview.thread_id.clone()).chain(preview.other_thread_ids.iter().cloned().map(Some)).collect()
}

fn shared_by(preview: &StoredTailnetPreview, thread_id: &str) -> bool {
    sharers_of(preview).iter().any(|sharer| sharer.as_deref() == Some(thread_id))
}

// The service

/// One look at Tailscale, and what it means for the daemon's route.
struct Reading {
    current: TailscaleSnapshot,
    decision: HttpsDecision,
    live: Option<ProxyTarget>,
    /// Whether the recorded target still answers.
    alive: Option<bool>,
}

struct Tailnet {
    this: Weak<Self>,
    deps: TailnetServiceDeps,
    probe: TcpProbe,
    now: Rc<dyn Fn() -> i64>,
    file: RefCell<TailnetFile>,
    /// False when `tailnet.json` exists but cannot be read: it is never overwritten then.
    writable: Cell<bool>,
    snap: RefCell<Option<TailscaleSnapshot>>,
    status: RefCell<TailnetHttpsStatus>,
    /// The last failed change to the daemon's route (cleared by a success).
    failure: RefCell<Option<MachineProblem>>,
    /// Consecutive silent checks per preview port.
    misses: RefCell<IndexMap<i64, i64>>,
    /// Without its `checked_at`.
    last_published: RefCell<Option<TailnetChangedPayload>>,
    tools_ready: Cell<bool>,
    tool_listeners: Emitter<()>,
    timer: RefCell<Option<Timer>>,
    stopped: Cell<bool>,
    /// The last operation queued.
    chain: RefCell<Promise<()>>,
}

impl Tailnet {
    fn rc(&self) -> Rc<Self> {
        // `create_tailnet_service` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    fn warn(&self, message: &str) {
        if let Some(logger) = &self.deps.logger {
            logger.warn(&format!("[tailnet] {message}"));
        }
    }

    /// Runs `task` after every operation queued before it.
    fn serial<T: Clone + 'static>(&self, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let done = Deferred::new();
        let before = self.chain.replace(done.promise());
        rt::spawn(async move {
            before.await;
            let result = task.await;
            done.resolve(());
            result
        })
    }

    // Persistence

    async fn load(&self) {
        let path = &self.deps.file;
        let text = match rt::fs::read_file_to_string(path).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.writable.set(false);
                    self.warn(&format!("could not read {path}; tailnet routes are not recorded until it is readable"));
                }
                return;
            }
        };
        match json::parse(&text).and_then(|value| parse_tailnet_file(&value)) {
            Ok(file) => *self.file.borrow_mut() = file,
            Err(error) => {
                self.writable.set(false);
                self.warn(&format!("{path} is not readable by this version ({}); it is left as it is", error.message()));
            }
        }
    }

    async fn save(&self) {
        if !self.writable.get() {
            return;
        }
        let value = Value::Object(serialize_tailnet_file(&self.file.borrow()));
        if let Err(error) = (self.deps.write_json)(self.deps.file.clone(), value).await {
            self.warn(&format!("could not write {}: {}", self.deps.file, error.message()));
        }
    }

    // Facts

    fn now_iso(&self) -> String {
        date::iso((self.now)())
    }

    fn live_target(&self) -> Option<ProxyTarget> {
        parse_proxy_target(&serve_target(&(self.deps.listening)()?))
    }

    fn https_record(&self) -> Option<HttpsRecord> {
        let file = self.file.borrow();
        let https = file.https.as_ref()?;
        // The file's schema holds the port to 1–65535.
        Some(HttpsRecord { enabled: https.enabled, port: https.port as u16, target: https.target.as_deref().and_then(parse_proxy_target) })
    }

    async fn set_https_record(&self, enabled: bool, port: u16, target: Option<String>) {
        let updated_at = self.now_iso();
        let extra = self.file.borrow_mut().https.take().map(|https| https.extra).unwrap_or_default();
        self.file.borrow_mut().https = Some(StoredTailnetHttps { enabled, port: port.into(), target, updated_at, extra });
        self.save().await;
    }

    /// The shared previews by port.
    fn stored_previews(&self) -> Vec<StoredTailnetPreview> {
        let mut previews: Vec<StoredTailnetPreview> = self.file.borrow().previews.values().cloned().collect();
        previews.sort_by_key(|preview| preview.port);
        previews
    }

    /// Whether the recorded target still answers, when that decides anything (see [`HttpsCheckInput`]).
    async fn record_target_alive(&self, current: &TailscaleSnapshot, record: Option<&HttpsRecord>, live: Option<&ProxyTarget>) -> Option<bool> {
        let record = record?;
        let target = record.target.as_ref()?;
        if live.is_some_and(|live| same_proxy_target(target, live)) {
            return None;
        }
        let route = current.routes.iter().find(|candidate| candidate.port == record.port)?;
        if !same_proxy_target(route.target.as_ref()?, target) {
            return None;
        }
        Some((self.probe)(target.clone()).await)
    }

    /// Tailscale now, kept as the last snapshot.
    async fn snapshot(&self) -> TailscaleSnapshot {
        let current = self.deps.local.snapshot(LocalTailscaleReadOptions { fresh: true }).await;
        *self.snap.borrow_mut() = Some(current.clone());
        current
    }

    async fn read(&self) -> Reading {
        let current = self.snapshot().await;
        let live = self.live_target();
        let record = self.https_record();
        let alive = self.record_target_alive(&current, record.as_ref(), live.as_ref()).await;
        let decision = decide_https(&HttpsCheckInput {
            serve_known: current.serve_known,
            live: live.as_ref(),
            record: record.as_ref(),
            routes: &current.routes,
            record_target_alive: alive,
        });
        Reading { current, decision, live, alive }
    }

    // State

    fn share(&self, preview: StoredTailnetPreview) -> TailnetPreviewShare {
        let StoredTailnetPreview { port, url, thread_id, created_at, .. } = preview;
        let url = url.unwrap_or_else(|| {
            let snap = self.snap.borrow();
            match snap.as_ref().and_then(named) {
                Some(name) => tailnet_url(name, port as u16),
                None => format!("https://localhost:{port}"),
            }
        });
        TailnetPreviewShare { port, url, thread_id, created_at }
    }

    /// All previews, or those `thread_id` shares, as that chat sees them.
    fn previews_of(&self, thread_id: Option<&str>) -> Vec<TailnetPreviewShare> {
        let mut previews = self.stored_previews();
        if let Some(thread_id) = thread_id {
            previews.retain(|preview| shared_by(preview, thread_id));
            previews.iter_mut().for_each(|preview| preview.thread_id = Some(thread_id.to_owned()));
        }
        previews.into_iter().map(|preview| self.share(preview)).collect()
    }

    fn next_free_port(&self, current: &TailscaleSnapshot, alive: Option<bool>, record: Option<&HttpsRecord>) -> Option<u16> {
        let preview_ports: IndexSet<u16> = self.file.borrow().previews.values().map(|preview| preview.port as u16).collect();
        choose_https_port(&ChooseHttpsPortInput {
            record,
            routes: &current.routes,
            used_ports: &current.used_ports,
            candidates: SERVE_PORT_CANDIDATES,
            preview_ports: &preview_ports,
            record_target_alive: alive,
        })
    }

    fn evaluate(&self, reading: &Reading, repairing: bool) -> TailnetHttpsStatus {
        let Reading { current, decision, alive, .. } = reading;
        let record = self.https_record();
        let wanted = record.as_ref().is_some_and(|record| record.enabled);
        let failure = self.failure.borrow().clone();
        let next_free = || self.next_free_port(current, *alive, None);
        let mut port = record.map(|record| record.port).or_else(next_free).unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT);
        let mut problem = None;
        let mut serve_state = match decision {
            HttpsDecision::Serving { port: served, .. } => {
                port = *served;
                TailnetServeState::Serving
            }
            HttpsDecision::Create { port: wanted, .. } => {
                port = *wanted;
                if repairing || failure.is_none() { TailnetServeState::Repairing } else { TailnetServeState::Failed }
            }
            HttpsDecision::Taken { port: taken, by } => {
                port = *taken;
                problem = Some(taken_problem(named(current), port, by.as_deref(), next_free()));
                TailnetServeState::Taken
            }
            HttpsDecision::HttpOff => {
                problem = Some(http_off_problem());
                TailnetServeState::Failed
            }
            HttpsDecision::Unknown if wanted => TailnetServeState::Failed,
            HttpsDecision::Unknown | HttpsDecision::Off => TailnetServeState::Off,
        };
        if let Some(ready) = readiness_problem(current) {
            problem = Some(ready);
            if wanted {
                serve_state = TailnetServeState::Failed;
            }
        } else if problem.is_none() && serve_state != TailnetServeState::Serving {
            problem = failure.or_else(|| (!current.https_certs).then(certs_problem));
        }
        TailnetHttpsStatus {
            available: current.installed && current.running && current.dns_name.is_some(),
            url: named(current).filter(|_| serve_state == TailnetServeState::Serving).map(|name| tailnet_url(name, port)),
            operator_ok: current.operator_ok == Some(true),
            serve_state,
            port: port.into(),
            checked_at: Some(self.now_iso()),
            problem,
        }
    }

    fn publish(&self) {
        let payload = TailnetChangedPayload { https: self.status.borrow().clone(), previews: self.previews_of(None) };
        let mut key = payload.clone();
        key.https.checked_at = None;
        if self.last_published.borrow().as_ref() != Some(&key) {
            *self.last_published.borrow_mut() = Some(key);
            (self.deps.publish)(payload);
        }
        let ready = self.snap.borrow().as_ref().is_some_and(|snap| readiness_problem(snap).is_none() && snap.https_certs);
        if ready != self.tools_ready.get() {
            self.tools_ready.set(ready);
            self.tool_listeners.emit(&());
        }
    }

    fn set_status(&self, next: TailnetHttpsStatus) -> TailnetHttpsStatus {
        *self.status.borrow_mut() = next;
        self.publish();
        self.status.borrow().clone()
    }

    fn set_failure(&self, failure: Option<MachineProblem>) {
        *self.failure.borrow_mut() = failure;
    }

    fn change_problem(&self, refusal: ChangeRefusal) -> MachineProblem {
        change_problem(refusal, &self.deps.local.operator_command())
    }

    // The check

    fn drop_preview(&self, port: i64) {
        self.file.borrow_mut().previews.shift_remove(&port.to_string());
        self.misses.borrow_mut().shift_remove(&port);
    }

    async fn check_previews(&self, current: &TailscaleSnapshot) {
        if !current.serve_known {
            return;
        }
        let mut changed = false;
        for StoredTailnetPreview { port, target, ending, .. } in self.stored_previews() {
            let decision = match parse_proxy_target(&target) {
                Some(target) => {
                    let listening = (self.probe)(target.clone()).await;
                    let misses = self.misses.borrow().get(&port).copied().unwrap_or(0);
                    decide_preview(&PreviewCheckInput { port: port as u16, target: &target, routes: &current.routes, listening, misses, ending })
                }
                None => PreviewDecision::Forget,
            };
            match decision {
                PreviewDecision::Keep => {
                    self.misses.borrow_mut().shift_remove(&port);
                    continue;
                }
                PreviewDecision::Miss { misses } => {
                    self.misses.borrow_mut().insert(port, misses);
                    continue;
                }
                PreviewDecision::Remove => {
                    if let Err(refusal) = self.deps.local.unserve(port as u16).await {
                        self.warn(&format!("could not stop sharing port {port}: {}", refusal.message));
                        continue;
                    }
                }
                PreviewDecision::Forget => {}
            }
            self.drop_preview(port);
            changed = true;
        }
        if changed {
            self.save().await;
        }
    }

    async fn run_check(&self) {
        let mut reading = self.read().await;
        let live = reading.live.clone();
        match (&reading.decision, live) {
            (HttpsDecision::Serving { port, adopt: true }, Some(live)) => {
                self.set_https_record(true, *port, Some(live.url)).await;
                self.set_failure(None);
            }
            (HttpsDecision::Serving { .. }, _) => self.set_failure(None),
            (HttpsDecision::Create { port, .. }, Some(live)) if readiness_problem(&reading.current).is_none() => {
                // A repair that keeps failing stays `failed` (no repairing/failed flip every check).
                if self.failure.borrow().is_none() {
                    self.set_status(self.evaluate(&reading, true));
                }
                match self.deps.local.serve_proxy(*port, &live.url).await {
                    Ok(_) => {
                        self.set_failure(None);
                        self.set_https_record(true, *port, Some(live.url)).await;
                        reading = self.read().await;
                    }
                    Err(refusal) => self.set_failure(Some(self.change_problem(refusal))),
                }
            }
            _ => {}
        }
        self.check_previews(&reading.current).await;
        self.set_status(self.evaluate(&reading, false));
    }

    fn queue_check(&self) -> Promise<()> {
        let this = self.rc();
        self.serial(async move { this.run_check().await })
    }

    fn schedule(&self) {
        if self.stopped.get() {
            return;
        }
        let this = self.this.clone();
        let timer = set_timeout(TAILNET_CHECK_INTERVAL_MS, move || {
            let Some(this) = this.upgrade() else { return };
            *this.timer.borrow_mut() = None;
            rt::spawn(async move {
                this.queue_check().await;
                this.schedule();
            })
            .detach();
        });
        *self.timer.borrow_mut() = Some(timer.unref());
    }

    // HTTPS

    async fn run_enable_https(&self) -> rt::Result<TailnetHttpsStatus> {
        let reading = self.read().await;
        let current = &reading.current;
        if let Some(ready) = readiness_problem(current) {
            return Err(problem_error(ready));
        }
        let Some(live) = reading.live.clone() else { return Err(problem_error(http_off_problem())) };
        if let HttpsDecision::Serving { port, .. } = reading.decision {
            self.set_https_record(true, port, Some(live.url)).await;
            self.set_failure(None);
            return Ok(self.set_status(self.evaluate(&reading, false)));
        }
        if !current.https_certs {
            return Err(problem_error(certs_problem()));
        }
        let Some(port) = self.next_free_port(current, reading.alive, self.https_record().as_ref()) else {
            let ports = SERVE_PORT_CANDIDATES.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
            let message = format!("Every port Orquester tries ({ports}) already serves another app.");
            return Err(problem_error(MachineProblem { message, ..taken_problem(named(current), SERVE_PORT_CANDIDATES[0], None, None) }));
        };
        if let Err(refusal) = self.deps.local.serve_proxy(port, &live.url).await {
            let failure = self.change_problem(refusal);
            self.set_failure(Some(failure.clone()));
            self.set_status(self.evaluate(&reading, false));
            return Err(problem_error(failure));
        }
        self.set_failure(None);
        self.set_https_record(true, port, Some(live.url)).await;
        let after = self.read().await;
        Ok(self.set_status(self.evaluate(&after, false)))
    }

    async fn run_disable_https(&self, options: DisableHttpsOptions) -> rt::Result<TailnetHttpsStatus> {
        let Reading { current, live, .. } = self.read().await;
        let record = self.https_record();
        // Unread routes may still serve the daemon, and one left behind would be adopted again.
        if current.installed
            && !current.serve_known
            && let Some(problem) = readiness_problem(&current)
        {
            return Err(problem_error(problem));
        }
        let ports = own_https_routes(&OwnHttpsRoutesInput { live: live.as_ref(), record: record.as_ref(), routes: &current.routes });
        let addresses: Vec<String> = named(&current).map(|name| ports.iter().map(|port| tailnet_url(name, *port)).collect()).unwrap_or_default();
        let users = match &self.deps.address_users {
            Some(address_users) if !addresses.is_empty() => address_users(&addresses),
            _ => Vec::new(),
        };
        if !users.is_empty() && !options.confirm {
            let message = format!("{} reach Orquester through this address and will disconnect if it is turned off.", users.join(" and "));
            return Err(TailnetError::new(409, TailnetErrorCode::TailnetConfirmRequired, message).with_users(users).into());
        }
        for port in ports {
            if let Err(refusal) = self.deps.local.unserve(port).await {
                return Err(problem_error(self.change_problem(refusal)));
            }
        }
        self.set_failure(None);
        let port = record.as_ref().map_or(DEFAULT_TAILSCALE_SERVE_PORT, |record| record.port);
        let target = record.and_then(|record| record.target).or(live).map(|target| target.url);
        self.set_https_record(false, port, target).await;
        let after = self.read().await;
        Ok(self.set_status(self.evaluate(&after, false)))
    }

    async fn run_set_operator(&self) -> rt::Result<TailnetHttpsStatus> {
        if let Err(ChangeRefusal { reason, message, command }) = self.deps.local.set_operator().await {
            let message = match reason {
                ChangeRefusalReason::Permission => message,
                ChangeRefusalReason::Failed => format!("Tailscale refused the operator change: {message}"),
            };
            return Err(problem_error(problem(MachineProblemCode::TailscaleNotOperator, message, format!("Run `{command}` once on this server."))));
        }
        let failed_for_it = self.failure.borrow().as_ref().is_some_and(|failure| failure.code == MachineProblemCode::TailscaleNotOperator);
        if failed_for_it {
            self.set_failure(None);
        }
        // A repair that failed for want of permission can run now.
        self.run_check().await;
        Ok(self.status.borrow().clone())
    }

    async fn run_https_status(&self) -> TailnetHttpsStatus {
        let reading = self.read().await;
        self.set_status(self.evaluate(&reading, false))
    }

    // Previews

    async fn put_preview(&self, preview: StoredTailnetPreview) {
        self.file.borrow_mut().previews.insert(preview.port.to_string(), preview);
        self.save().await;
    }

    async fn set_sharers(&self, preview: StoredTailnetPreview, sharers: Vec<Option<String>>) {
        let mut sharers = sharers.into_iter();
        let thread_id = sharers.next().flatten();
        self.put_preview(StoredTailnetPreview { thread_id, other_thread_ids: sharers.flatten().collect(), ..preview }).await;
    }

    async fn end_later(&self, preview: &StoredTailnetPreview) {
        self.put_preview(StoredTailnetPreview { ending: true, ..preview.clone() }).await;
    }

    /// One chat stops sharing it; the route goes with the last sharer.
    async fn leave_preview(&self, preview: &StoredTailnetPreview, thread_id: &str, strict: bool) -> rt::Result<()> {
        let mut left = sharers_of(preview);
        left.retain(|sharer| sharer.as_deref() != Some(thread_id));
        if left.is_empty() {
            return self.remove_preview(preview, strict).await;
        }
        self.set_sharers(preview.clone(), left).await;
        Ok(())
    }

    /// `strict`: fail when the route cannot be removed; else a later check removes it.
    async fn remove_preview(&self, preview: &StoredTailnetPreview, strict: bool) -> rt::Result<()> {
        let current = self.snapshot().await;
        let port = preview.port as u16;
        let target = parse_proxy_target(&preview.target);
        let route = current.routes.iter().find(|candidate| candidate.port == port).and_then(|route| route.target.as_ref());
        // Only Orquester's own route goes; one that serves something else now is left as it is.
        if matches!((&target, route), (Some(target), Some(route)) if same_proxy_target(route, target)) {
            if let Err(refusal) = self.deps.local.unserve(port).await {
                if strict {
                    return Err(problem_error(self.change_problem(refusal)));
                }
                self.warn(&format!("could not stop sharing port {port}: {}", refusal.message));
                self.end_later(preview).await;
                return Ok(());
            }
        } else if !current.serve_known {
            if strict {
                return Err(problem_error(readiness_problem(&current).unwrap_or_else(certs_problem)));
            }
            self.end_later(preview).await;
            return Ok(());
        }
        self.drop_preview(preview.port);
        self.save().await;
        Ok(())
    }

    async fn run_share_preview(&self, input: SharePreviewInput) -> rt::Result<TailnetPreviewShare> {
        let mut host_port = input.port;
        let project = input.project_path.as_ref().filter(|path| !path.is_empty());
        if let (Some(project), Some(host_port_for)) = (project, &self.deps.host_port_for) {
            match host_port_for(project.clone(), input.port).await {
                Ok(forwarded) => host_port = forwarded.unwrap_or(input.port),
                Err(error) => {
                    let message = format!("Port {} of the project's box can't be reached from this server: {}", input.port, error.message());
                    return Err(TailnetError::new(409, TailnetErrorCode::TailnetInvalidRequest, message).into());
                }
            }
        }
        if (self.deps.listening)().is_some_and(|daemon| i64::from(daemon.port) == host_port) {
            return Err(invalid(format!("Port {host_port} is Orquester itself: its tailnet address is in Settings → Server.")));
        }
        let existing = self.file.borrow().previews.get(&host_port.to_string()).cloned();
        if let Some(existing) = existing {
            if existing.ending {
                self.remove_preview(&existing, true).await?;
            } else {
                let mut sharers = sharers_of(&existing);
                if !sharers.contains(&input.thread_id) {
                    // The owner is always the first.
                    sharers.insert(if input.thread_id.is_none() { 0 } else { sharers.len() }, input.thread_id.clone());
                    let project_port = if host_port == input.port { existing.project_port } else { Some(input.port) };
                    self.set_sharers(StoredTailnetPreview { project_port, ..existing.clone() }, sharers).await;
                    self.publish();
                }
                return Ok(self.share(StoredTailnetPreview { thread_id: input.thread_id, ..existing }));
            }
        }
        let current = self.snapshot().await;
        if let Some(ready) = readiness_problem(&current) {
            return Err(problem_error(ready));
        }
        if !current.https_certs {
            return Err(problem_error(certs_problem()));
        }
        if let Some(port) = current.used_ports.iter().find(|port| i64::from(**port) == host_port) {
            if self.https_record().is_some_and(|https| https.enabled && https.port == *port) {
                return Err(invalid(format!("Port {port} is Orquester's own tailnet address; the dev server needs another port.")));
            }
            let route = current.routes.iter().find(|route| route.port == *port);
            let by = route.and_then(|route| route.target.as_ref()).map(|target| target.url.as_str());
            return Err(problem_error(taken_problem(named(&current), *port, by, None)));
        }
        let mut target = None;
        for host in ["127.0.0.1", "[::1]"] {
            let Some(candidate) = parse_proxy_target(&format!("http://{host}:{host_port}")) else { continue };
            if (self.probe)(candidate.clone()).await {
                target = Some(candidate);
                break;
            }
        }
        let Some(target) = target else {
            return Err(invalid(if host_port == input.port {
                format!("Nothing listens on port {} on this server. Start the dev server first, then share it.", input.port)
            } else {
                format!("Nothing answers on port {} in the project's box. Start the dev server first, then share it.", input.port)
            }));
        };
        if let Err(refusal) = self.deps.local.serve_proxy(target.port, &target.url).await {
            return Err(problem_error(self.change_problem(refusal)));
        }
        let preview = StoredTailnetPreview {
            port: host_port,
            url: named(&current).map(|name| tailnet_url(name, target.port)),
            target: target.url,
            thread_id: input.thread_id,
            project_port: (host_port != input.port).then_some(input.port),
            created_at: self.now_iso(),
            ..Default::default()
        };
        self.put_preview(preview.clone()).await;
        self.publish();
        Ok(self.share(preview))
    }

    fn find_preview(&self, port: i64, thread_id: Option<&str>) -> Option<StoredTailnetPreview> {
        let mut all = self.stored_previews();
        all.retain(|preview| thread_id.is_none_or(|thread_id| shared_by(preview, thread_id)));
        let by_host = all.iter().find(|preview| preview.port == port);
        by_host.or_else(|| all.iter().find(|preview| thread_id.is_some() && preview.project_port == Some(port))).cloned()
    }

    async fn run_stop_preview(&self, port: i64, thread_id: Option<&str>) -> rt::Result<Vec<TailnetPreviewShare>> {
        let Some(preview) = self.find_preview(port, thread_id) else {
            let by = if thread_id.is_some_and(|id| !id.is_empty()) { " by this chat" } else { "" };
            return Err(TailnetError::new(404, TailnetErrorCode::TailnetPreviewNotFound, format!("Port {port} isn't shared{by}.")).into());
        };
        match thread_id {
            Some(thread_id) => self.leave_preview(&preview, thread_id, true).await?,
            None => self.remove_preview(&preview, true).await?,
        }
        self.publish();
        Ok(self.previews_of(thread_id))
    }

    async fn run_chat_closed(&self, thread_id: &str) -> rt::Result<()> {
        let mut mine = self.stored_previews();
        mine.retain(|preview| shared_by(preview, thread_id));
        if mine.is_empty() {
            return Ok(());
        }
        for preview in &mine {
            self.leave_preview(preview, thread_id, false).await?;
        }
        self.publish();
        Ok(())
    }
}

#[async_trait(?Send)]
impl TailnetService for Tailnet {
    async fn start(&self) {
        self.stopped.set(false);
        self.load().await;
        self.queue_check().await;
        self.schedule();
    }
    async fn stop(&self) {
        self.stopped.set(true);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        let last = self.chain.borrow().clone();
        last.await;
    }
    async fn https_status(&self) -> rt::Result<TailnetHttpsStatus> {
        let this = self.rc();
        Ok(self.serial(async move { this.run_https_status().await }).await)
    }
    async fn enable_https(&self) -> rt::Result<TailnetHttpsStatus> {
        let this = self.rc();
        self.serial(async move { this.run_enable_https().await }).await
    }
    async fn disable_https(&self, options: DisableHttpsOptions) -> rt::Result<TailnetHttpsStatus> {
        let this = self.rc();
        self.serial(async move { this.run_disable_https(options).await }).await
    }
    async fn set_operator(&self) -> rt::Result<TailnetHttpsStatus> {
        let this = self.rc();
        self.serial(async move { this.run_set_operator().await }).await
    }
    fn previews(&self, thread_id: Option<&str>) -> Vec<TailnetPreviewShare> {
        self.previews_of(thread_id)
    }
    async fn share_preview(&self, input: SharePreviewInput) -> rt::Result<TailnetPreviewShare> {
        if !(MIN_PREVIEW_PORT..=65_535).contains(&input.port) {
            return Err(invalid(format!("Share a dev-server port between {MIN_PREVIEW_PORT} and 65535.")));
        }
        let this = self.rc();
        self.serial(async move { this.run_share_preview(input).await }).await
    }
    async fn stop_preview(&self, port: i64, options: StopPreviewOptions) -> rt::Result<Vec<TailnetPreviewShare>> {
        let this = self.rc();
        self.serial(async move { this.run_stop_preview(port, options.thread_id.as_deref()).await }).await
    }
    fn chat_closed(&self, thread_id: &str) {
        let (this, thread_id) = (self.rc(), thread_id.to_owned());
        self.serial(async move {
            if let Err(error) = this.run_chat_closed(&thread_id).await {
                this.warn(&format!("closing a chat's previews failed: {}", error.message()));
            }
        })
        .detach();
    }
    async fn check(&self) -> rt::Result<()> {
        self.queue_check().await;
        Ok(())
    }
    fn tools_available(&self) -> bool {
        self.tools_ready.get()
    }
    fn on_tools_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.tool_listeners.on(move |()| listener())
    }
}

/// A service that has not started: nothing is read or checked before [`TailnetService::start`].
pub fn create_tailnet_service(deps: TailnetServiceDeps) -> Rc<dyn TailnetService> {
    let status = TailnetHttpsStatus { port: DEFAULT_TAILSCALE_SERVE_PORT.into(), ..Default::default() };
    Rc::new_cyclic(|this| Tailnet {
        this: this.clone(),
        probe: deps.probe.clone().unwrap_or_else(|| Rc::new(|target| Box::pin(tcp_probe(target)))),
        now: deps.now.clone().unwrap_or_else(|| Rc::new(now_ms)),
        deps,
        file: RefCell::new(create_default_tailnet_file()),
        writable: Cell::new(true),
        snap: RefCell::default(),
        status: RefCell::new(status),
        failure: RefCell::default(),
        misses: RefCell::default(),
        last_published: RefCell::default(),
        tools_ready: Cell::new(false),
        tool_listeners: Emitter::new(),
        timer: RefCell::default(),
        stopped: Cell::new(true),
        chain: RefCell::new(Promise::resolved(())),
    })
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
