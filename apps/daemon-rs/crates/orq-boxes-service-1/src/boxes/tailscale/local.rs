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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxLocalTailscale;
use rt::process::{ExecFileOptions, exec_file};
use rt::url::Url;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, json, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::future::Future;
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
    Rc::new(|file, args, options| {
        Box::pin(async move {
            let options = ExecFileOptions { timeout: options.timeout_ms, max_buffer: Some(4 * 1024 * 1024), ..Default::default() };
            let output = exec_file(&file, &args, options).await?;
            Ok(RunResult { stdout: output.stdout, stderr: output.stderr })
        })
    })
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
    let value = json::parse(json).ok()?;
    let state = value.as_object()?.get("BackendState")?.as_str().filter(|state| !str16::trim(state).is_empty())?;
    let name_of = |name: &str| {
        let name = str16::trim(name);
        name.strip_suffix('.').unwrap_or(name).to_lowercase()
    };
    let dns_name = json::get_str(&value, &["Self", "DNSName"]).map(name_of).filter(|name| !name.is_empty());
    let lists = [json::get_array(&value, &["Self", "TailscaleIPs"]), json::get_array(&value, &["TailscaleIPs"])];
    let mut ips = lists.into_iter().flatten().flatten().filter_map(Value::as_str);
    let tailnet_ip = ips.find(|ip| rt::re!(r"^\d{1,3}(\.\d{1,3}){3}$").test(ip)).map(str::to_owned);
    let mut cert_domains = json::get_array(&value, &["CertDomains"]).into_iter().flatten().filter_map(Value::as_str);
    let https_certs = dns_name.as_ref().is_some_and(|name| cert_domains.any(|domain| name_of(domain) == *name));
    Some(ParsedStatus { running: state == "Running", dns_name, tailnet_ip, https_certs })
}

/// `tailscale debug prefs`: whether `OperatorUser` is `user`. `None` when the output is not prefs.
pub fn parse_operator_user(json: &str, user: &str) -> Option<bool> {
    let value = json::parse(json).ok()?;
    // Omitted when empty.
    Some(value.as_object()?.get("OperatorUser").and_then(Value::as_str) == Some(user))
}

const LOOPBACK: &[&str] = &["127.0.0.1", "localhost", "::1"];
const WILDCARD: &[&str] = &["", "0.0.0.0", "::"];

/// Lowercase, without IPv6 brackets.
fn bare(host: &str) -> String {
    rt::re!(r"^\[(.*)\]$").replace(&str16::trim(host).to_lowercase(), "$1")
}
fn is_loopback_host(host: &str) -> bool {
    LOOPBACK.contains(&bare(host).as_str())
}
/// `http://<host>:<port>` (IPv6 bracketed).
fn http_origin(host: &str, port: u16) -> String {
    if host.contains(':') { format!("http://[{host}]:{port}") } else { format!("http://{host}:{port}") }
}

/// The address `tailscale serve` should proxy to: loopback unless the daemon binds one specific other host.
pub fn serve_target(daemon: &DaemonHttpAddress) -> String {
    let host = bare(&daemon.host);
    if LOOPBACK.contains(&host.as_str()) || WILDCARD.contains(&host.as_str()) {
        return http_origin("127.0.0.1", daemon.port);
    }
    http_origin(&host, daemon.port)
}

/// A serve proxy (`http://127.0.0.1:47831`, `127.0.0.1:47831`, `47831`) as a [`ProxyTarget`]; `None` for anything else.
pub fn parse_proxy_target(text: &str) -> Option<ProxyTarget> {
    let raw = str16::trim(text);
    let target = |host: String, port: u16| ProxyTarget { url: http_origin(&host, port), host, port };
    if rt::re!(r"^\d+$").test(raw) {
        let port = u16::try_from(rt::num::safe_int(rt::num::number(raw))?).ok().filter(|port| *port >= 1)?;
        return Some(target("127.0.0.1".to_owned(), port));
    }
    let url = if rt::re!(r"^[a-z+]+:\/\/", "i").test(raw) { Url::parse(raw) } else { Url::parse(&format!("http://{raw}")) }.ok()?;
    if url.protocol() != "http:" || !matches!(url.pathname(), "/" | "") {
        return None;
    }
    let port = if url.port().is_empty() { 80 } else { url.port().parse().ok()? };
    Some(target(bare(url.hostname()), port))
}

/// Whether two targets reach the same listener (every loopback name counts as the same host).
pub fn same_proxy_target(a: &ProxyTarget, b: &ProxyTarget) -> bool {
    a.port == b.port && (a.host == b.host || (is_loopback_host(&a.host) && is_loopback_host(&b.host)))
}

/// A proxy target that reaches the daemon bound at `daemon`.
pub fn reaches_daemon(target: &ProxyTarget, daemon: &DaemonHttpAddress) -> bool {
    if target.port != daemon.port {
        return false;
    }
    let bound = bare(&daemon.host);
    let wildcard = WILDCARD.contains(&bound.as_str());
    if is_loopback_host(&target.host) {
        return LOOPBACK.contains(&bound.as_str()) || wildcard;
    }
    target.host == bound || wildcard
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
    let Ok(Value::Object(value)) = json::parse(json) else { return ParsedServeRoutes::default() };
    let mut configs = vec![&value];
    configs.extend(json::record(value.get("Foreground")).into_iter().flat_map(|sessions| sessions.values()).filter_map(Value::as_object));
    let mut routes: IndexMap<u16, ServeRoute> = IndexMap::new();
    let mut used_ports = IndexSet::new();
    let name = dns_name.map(str::to_lowercase).filter(|name| !name.is_empty());
    let port_of = |text: &str| rt::num::safe_int(rt::num::number(text)).and_then(|port| u16::try_from(port).ok());
    for config in configs {
        let tcp = json::record(config.get("TCP"));
        for (port_text, handler) in tcp.into_iter().flatten() {
            let Some(port) = port_of(port_text) else { continue };
            used_ports.insert(port);
            if let Some(forward) = json::get_str(handler, &["TCPForward"]) {
                // `--tls-terminated-tcp`: TLS ends at Tailscale, the bytes go to the forward.
                let https = json::truthy_opt(handler.get("TerminateTLS"));
                routes.insert(port, ServeRoute { port, kind: ServeRouteKind::Tcp, https, target: parse_proxy_target(forward) });
            } else if !routes.contains_key(&port) {
                let https = json::get_bool(handler, &["HTTPS"]) == Some(true);
                routes.insert(port, ServeRoute { port, kind: ServeRouteKind::Other, https, target: None });
            }
        }
        for (host_port, site) in json::record(config.get("Web")).into_iter().flatten() {
            let Some((host, port_text)) = host_port.rsplit_once(':') else { continue };
            let Some(port) = port_of(port_text) else { continue };
            used_ports.insert(port);
            if name.as_ref().is_some_and(|name| host.to_lowercase() != *name) {
                continue;
            }
            let handler = tcp.and_then(|tcp| tcp.get(&port.to_string()));
            let https = handler.and_then(|handler| json::get_bool(handler, &["HTTPS"])) != Some(false);
            let only = json::get_object(site, &["Handlers"]).filter(|handlers| handlers.len() == 1);
            let proxy = only.and_then(|handlers| json::get_str(handlers.get("/")?, &["Proxy"]));
            routes.insert(port, ServeRoute { port, kind: ServeRouteKind::Web, https, target: proxy.and_then(parse_proxy_target) });
        }
    }
    routes.sort_unstable_keys();
    used_ports.sort_unstable();
    ParsedServeRoutes { serve_known: true, routes: routes.into_values().collect(), used_ports: used_ports.into_iter().collect() }
}

/// Which ports of [`parse_serve_routes`] serve the daemon over HTTPS.
fn daemon_ports_of(routes: &[ServeRoute], daemon: &DaemonHttpAddress) -> Vec<u16> {
    let serves = |route: &&ServeRoute| route.https && route.target.as_ref().is_some_and(|target| reaches_daemon(target, daemon));
    routes.iter().filter(serves).map(|route| route.port).collect()
}

/// The `https://` address of a served port.
pub fn tailnet_url(dns_name: &str, port: u16) -> String {
    if port == 443 { format!("https://{dns_name}") } else { format!("https://{dns_name}:{port}") }
}

/// The command that serves the daemon on `port`.
pub fn serve_command(port: u16, daemon: &DaemonHttpAddress) -> String {
    format!("tailscale {}", serve_args(port, &serve_target(daemon)).join(" "))
}

fn serve_args(port: u16, target: &str) -> Vec<String> {
    vec!["serve".to_owned(), "--bg".to_owned(), format!("--https={port}"), target.to_owned()]
}

/// Tailscale's refusals for a user who may not change its config.
pub fn is_permission_error(text: &str) -> bool {
    rt::re!(r"access denied|must be root|operator|permission denied|not permitted", "i").test(text)
}

/// What a failed command said, without the command line its error message begins with.
fn output_of(error: &Error) -> String {
    let prop = |key: &str| error.prop(key).and_then(Value::as_str);
    let message = rt::re!(r"^Command failed:.*").replace(error.message(), "");
    // Killed by its timeout, which `exec_file` tells only in this field.
    let timed_out = (error.prop("killed") == Some(&Value::Bool(true))).then_some("timed out");
    let parts = [prop("stderr"), prop("stdout"), Some(message.as_ref()), timed_out];
    parts.into_iter().flatten().filter(|part| !str16::trim(part).is_empty()).collect::<Vec<_>>().join("\n")
}

/// The first line of Tailscale's answer (sudo's warning about this machine's name aside), and the page it points at (e.g. "enable Serve on your tailnet").
fn failure_line(text: &str, fallback: &str) -> String {
    let lines: Vec<&str> = text.split('\n').map(str16::trim).filter(|line| !line.is_empty()).collect();
    let said = lines.iter().find(|line| !rt::re!(r"^sudo: unable to resolve host\b").test(line)).or(lines.first());
    let mut line = said.map_or(fallback, |line| *line).to_owned();
    if rt::re!(r"timed out|ETIMEDOUT").test(text) && !text.contains("https://") {
        line = format!("{fallback}: Tailscale did not answer in time");
    }
    if str16::len(&line) > 300 {
        line = format!("{}…", &line[..str16::byte_index(&line, 297)]);
    }
    match rt::re!(r"https:\/\/login\.tailscale\.com\/\S+").exec(text).map(|link| link.text()) {
        Some(link) if !line.contains(link) => format!("{line} {link}"),
        _ => line,
    }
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
    Rc::new_cyclic(|this| CliTailscale {
        this: this.clone(),
        daemon_http: deps.daemon_http,
        run: deps.run.unwrap_or_else(exec_file_runner),
        user: deps.user.unwrap_or_else(|| Rc::new(|| rt::os::user_info().map(|user| user.username).unwrap_or_default())),
        is_root: deps.is_root.unwrap_or_else(|| Rc::new(|| rt::process::getuid() == 0)),
        now: deps.now.unwrap_or_else(|| Rc::new(rt::time::now_ms)),
        cache: RefCell::default(),
        inflight: RefCell::default(),
        changed_without_sudo: Cell::new(None),
        changes: RefCell::new(Promise::resolved(())),
    })
}

fn failed(message: String, command: String) -> ChangeResult {
    Err(ChangeRefusal { reason: ChangeRefusalReason::Failed, message, command })
}

impl CliTailscale {
    fn rc(&self) -> Rc<Self> {
        // `create_local_tailscale` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    /// Runs `task` after every change queued before it.
    fn exclusive<T: Clone + 'static>(&self, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let done = Deferred::new();
        let before = self.changes.replace(done.promise());
        let this = self.rc();
        rt::spawn(async move {
            before.await;
            let result = task.await;
            // Neither the last read nor one still running is known to have seen this change.
            this.cache.take();
            this.inflight.take();
            done.resolve(());
            result
        })
    }

    async fn exec(&self, file: &str, args: &[&str], timeout_ms: i64) -> Result<RunResult> {
        (self.run)(file.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect(), CommandRunnerOptions { timeout_ms }).await
    }

    async fn read_operator(&self, name: &str) -> Option<bool> {
        if (self.is_root)() {
            return Some(true);
        }
        // An older CLI, or tailscaled refusing: fall back to what the last change showed.
        let from_prefs = match self.exec("tailscale", &["debug", "prefs"], RUN_TIMEOUT_MS).await {
            Ok(output) => parse_operator_user(&output.stdout, name),
            Err(_) => None,
        };
        if from_prefs == Some(true) {
            return Some(true);
        }
        self.changed_without_sudo.get().or(from_prefs)
    }

    fn base(&self, installed: bool, status: Option<&ParsedStatus>) -> TailscaleSnapshot {
        let known = status.is_some();
        let status = status.cloned().unwrap_or_default();
        TailscaleSnapshot {
            installed,
            status_known: known,
            running: status.running,
            dns_name: status.dns_name,
            tailnet_ip: status.tailnet_ip,
            https_certs: status.https_certs,
            serve_known: false,
            routes: Vec::new(),
            used_ports: Vec::new(),
            operator_ok: None,
            user: (self.user)(),
        }
    }

    async fn read(&self) -> TailscaleSnapshot {
        let status = match self.exec("tailscale", &["status", "--json"], RUN_TIMEOUT_MS).await {
            Ok(output) => parse_tailscale_status(&output.stdout),
            Err(error) if error.code() == Some("ENOENT") => return self.base(false, None),
            // A stopped backend can still print a valid status before exiting non-zero.
            Err(error) => error.prop("stdout").and_then(Value::as_str).and_then(parse_tailscale_status),
        };
        let mut snapshot = self.base(true, status.as_ref());
        if !snapshot.running {
            return snapshot;
        }
        // Unread, `serve_known` stays false, so no route is changed without reading the current ones.
        if let Ok(output) = self.exec("tailscale", &["serve", "status", "--json"], RUN_TIMEOUT_MS).await {
            let parsed = parse_serve_routes(&output.stdout, snapshot.dns_name.as_deref());
            snapshot.serve_known = parsed.serve_known;
            snapshot.routes = parsed.routes;
            snapshot.used_ports = parsed.used_ports;
        }
        snapshot.operator_ok = self.read_operator(&snapshot.user).await;
        snapshot
    }

    fn start_snapshot(&self, options: LocalTailscaleReadOptions) -> Promise<TailscaleSnapshot> {
        let cached = if options.fresh { None } else { self.cache.borrow().clone() };
        if let Some((at, value)) = cached
            && (self.now)() - at < CACHE_MS
        {
            return Promise::resolved(value);
        }
        if let Some(inflight) = &*self.inflight.borrow() {
            return inflight.clone();
        }
        let done = Deferred::new();
        let inflight = done.promise();
        self.inflight.replace(Some(inflight.clone()));
        let (this, reading) = (self.rc(), inflight.clone());
        rt::spawn(async move {
            let value = this.read().await;
            // A change made meanwhile dropped this read: its value goes to those who asked before, not to the cache.
            if this.inflight.borrow().as_ref().is_some_and(|inflight| inflight.ptr_eq(&reading)) {
                let at = (this.now)();
                this.cache.replace(Some((at, value.clone())));
                this.inflight.take();
            }
            done.resolve(value);
        })
        .detach();
        inflight
    }

    fn box_state(&self, snap: &TailscaleSnapshot) -> BoxLocalTailscale {
        let daemon = (self.daemon_http)();
        let daemon_ports = daemon_ports_of(&snap.routes, &daemon);
        let serving = snap.running && !daemon_ports.is_empty();
        let serve_port = if serving {
            let preferred = daemon_ports.iter().find(|port| **port == DEFAULT_TAILSCALE_SERVE_PORT);
            preferred.or(daemon_ports.first()).copied()
        } else if snap.running {
            SERVE_PORT_CANDIDATES.iter().find(|port| !snap.used_ports.contains(port)).copied()
        } else {
            None
        }
        .unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT);
        // Without the served ports, `serve_port` may be another app's: no address or command is offered.
        let port_known = !snap.running || snap.serve_known;
        BoxLocalTailscale {
            installed: snap.installed,
            running: snap.running,
            dns_name: snap.dns_name.clone(),
            tailnet_ip: snap.tailnet_ip.clone(),
            serve_port,
            serving,
            suggested_url: snap.dns_name.as_ref().filter(|_| port_known).map(|name| tailnet_url(name, serve_port)),
            serve_command: (snap.installed && port_known).then(|| serve_command(serve_port, &daemon)),
            operator_ok: snap.operator_ok.filter(|_| snap.running),
        }
    }

    /// Run one `tailscale` change as the daemon's user, then once through `sudo -n` if Tailscale refuses it.
    fn change(&self, args: Vec<String>, timeout_ms: i64, label: &'static str) -> Promise<ChangeResult> {
        let this = self.rc();
        self.exclusive(async move {
            let command = format!("sudo tailscale {}", args.join(" "));
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match this.exec("tailscale", &args, timeout_ms).await {
                Ok(_) => {
                    this.changed_without_sudo.set(Some(true));
                    return Ok(Changed { sudo: false });
                }
                Err(error) => {
                    let output = output_of(&error);
                    if !is_permission_error(&output) {
                        return failed(failure_line(&output, label), command);
                    }
                    this.changed_without_sudo.set(Some(false));
                }
            }
            // Refused for this user: sudo only when it works without a password prompt.
            if this.exec("sudo", &["-n", "true"], RUN_TIMEOUT_MS).await.is_ok() {
                match this.exec("sudo", &[&["-n", "tailscale"], &args[..]].concat(), timeout_ms).await {
                    Ok(_) => return Ok(Changed { sudo: true }),
                    Err(error) => {
                        let output = output_of(&error);
                        if !is_permission_error(&output) {
                            return failed(failure_line(&output, label), command);
                        }
                    }
                }
            }
            let message = format!("Tailscale doesn't let this server's user ({}) change what it serves, and sudo needs a password.", (this.user)());
            Err(ChangeRefusal { reason: ChangeRefusalReason::Permission, message, command })
        })
    }
}

#[async_trait(?Send)]
impl LocalTailscale for CliTailscale {
    async fn state(&self, options: LocalTailscaleReadOptions) -> BoxLocalTailscale {
        let snapshot = self.start_snapshot(options).await;
        self.box_state(&snapshot)
    }
    fn cached(&self) -> Option<BoxLocalTailscale> {
        let value = self.cache.borrow().as_ref().map(|(_, value)| value.clone())?;
        Some(self.box_state(&value))
    }
    async fn snapshot(&self, options: LocalTailscaleReadOptions) -> TailscaleSnapshot {
        self.start_snapshot(options).await
    }
    async fn serve(&self, port: u16) -> ServeResult {
        let args = serve_args(port, &serve_target(&(self.daemon_http)()));
        let refusal = match self.change(args, SERVE_TIMEOUT_MS, "tailscale serve failed").await {
            Ok(Changed { sudo }) => return Ok(Served { port, sudo }),
            Err(refusal) => refusal,
        };
        if refusal.reason == ChangeRefusalReason::Failed {
            return Err(ServeRefusal { reason: refusal.reason, message: refusal.message, commands: Vec::new() });
        }
        let name = (self.user)();
        let operator = self.operator_command();
        Err(ServeRefusal {
            reason: ChangeRefusalReason::Permission,
            message: format!(
                "Tailscale doesn't let this server's user ({name}) change what it serves. Run `{operator}` once, then \"Set up for me\" works — or run `{}` yourself.",
                refusal.command
            ),
            commands: vec![operator, refusal.command],
        })
    }
    async fn serve_proxy(&self, port: u16, target: &str) -> ChangeResult {
        self.change(serve_args(port, target), SERVE_TIMEOUT_MS, "tailscale serve failed").await
    }
    async fn unserve(&self, port: u16) -> ChangeResult {
        self.change(vec!["serve".to_owned(), format!("--https={port}"), "off".to_owned()], RUN_TIMEOUT_MS * 2, "tailscale serve off failed").await
    }
    async fn set_operator(&self) -> ChangeResult {
        let this = self.rc();
        self.exclusive(async move {
            let name = (this.user)();
            let command = this.operator_command();
            // A user name `tailscale set --operator=` accepts from us (it goes into an argument, never a shell).
            if !rt::re!(r"^[A-Za-z_][A-Za-z0-9_.-]{0,63}$").test(&name) {
                return failed(format!("This server's user name ({}) can't be passed to Tailscale.", json::quote(&name)), command);
            }
            let operator = format!("--operator={name}");
            let ran = if (this.is_root)() {
                this.exec("tailscale", &["set", &operator], RUN_TIMEOUT_MS).await
            } else {
                this.exec("sudo", &["-n", "tailscale", "set", &operator], RUN_TIMEOUT_MS).await
            };
            let Err(error) = ran else {
                this.changed_without_sudo.set(Some(true));
                return Ok(Changed { sudo: !(this.is_root)() });
            };
            let output = output_of(&error);
            if rt::re!(r"password is required|a terminal is required|not in the sudoers|may not run sudo|no tty present", "i").test(&output) || is_permission_error(&output) {
                let message = format!("This server's user ({name}) can't run sudo without a password, so Orquester can't make it Tailscale's operator.");
                return Err(ChangeRefusal { reason: ChangeRefusalReason::Permission, message, command });
            }
            failed(failure_line(&output, "tailscale set --operator failed"), command)
        })
        .await
    }
    fn operator_command(&self) -> String {
        format!("sudo tailscale set --operator={}", (self.user)())
    }
}

#[cfg(test)]
#[path = "local_test.rs"]
mod local_test;
