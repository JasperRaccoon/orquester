//! Port of apps/daemon/src/boxes/remote/exec/dev-forwards.ts
//!
//! Dev servers in boxes and the Browser tab. The server-side Chromium stays on the host, so a dev server listening in a box is
//! reached through a HOST loopback forward (`BoxConnection::forward_to_host`). For a box project:
//!
//! - `suggestions()` turns every sniffed `http(s)://localhost:<port>` (the URL watcher reads box terminal output like any other) and
//!   every listening port the box reports (`sys.ports`) into a forward, and suggests the FORWARDED address. Those ports are named by
//!   the box, so their forwards take a free host port the host picks: a box never gets to bind a host port of its choosing (one a
//!   host service or an OAuth callback would use later).
//! - A Browser tab of a box project opened or navigated to `localhost:<port>` that no forward serves gets a same-port forward (the
//!   port the tab already points at) before its page loads. When the host has that port in use, the tab loads a forward on a free one
//!   instead (`address_for`): never what the host has there. A link or a redirect loads its address without asking, so a tab that got
//!   to the host's port that way is moved to such a forward.
//! - A page that failed to load for want of its forward (a link to another port, a box that was away) is loaded again once that is there.
//! - The host port of a forward a tab points at is remembered with its box port (`deps.saved`), so the tab reaches the same dev server
//!   after a restart.
//! - Forwards stay up while the project has open sessions or a Browser tab points at them; once the project's sessions have all
//!   ended, the forwards no tab uses are closed. A destroyed box's forwards are closed.
//!
//! Box projects whose Browser tab runs Chromium IN the box (Linux boxes, `remote/browser`) need none of that: their suggestions are
//! the box-local addresses (`http://localhost:<box port>`), and no forward is made for them.
//!
//! Host projects pass through untouched.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxListeningPort, BoxNoParams, BrowserSummary, SessionStatus, SessionSummary, box_methods};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxForwardToHostOptions, BoxHostForward, BoxHub, BoxRegistry, BoxRequestOptions, ProjectLocation,
};
use orq_root_2::browsers::{BrowserLifecycle, BrowserManager};
use orq_root_6::sessions::{ISessionManager, SessionLifecycle};
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::url::Url;
use rt::{Error, LocalBoxFuture, Promise, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

/// Most suggestions per project, as the URL watcher keeps.
const MAX_SUGGESTIONS: usize = 8;
/// Box daemons whose ports are never offered.
const SYSTEM_LISTENERS: &[&str] =
    &["sshd", "tailscaled", "orq-agent", "systemd-resolved", "systemd-resolve", "containerd", "dockerd", "rpcbind", "chronyd", "cupsd"];
const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"];
const BINDABLE_ADDRESSES: &[&str] = &["127.0.0.1", "0.0.0.0", "::", "::1", "localhost", "*"];

/// The daemon's one session list (terminals and chats): a project's open tabs keep its forwards.
pub trait BoxDevForwardSessions {
    /// Every session, or a project's.
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary>;
    /// `closed` and `exited` are listened to.
    fn lifecycle(&self) -> &SessionLifecycle;
}
/// For wiring: `Rc::new(sessions)` of an `Rc<dyn ISessionManager>`.
impl BoxDevForwardSessions for Rc<dyn ISessionManager> {
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        ISessionManager::list(&**self, project_path)
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        ISessionManager::lifecycle(&**self)
    }
}

/// What [`BoxDevForwards`] reads of a Browser tab.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxDevForwardTab {
    pub id: String,
    pub project_path: String,
    pub url: String,
}

/// The Browser tabs (`BrowserManager`).
pub trait BoxDevForwardBrowsers {
    /// Every tab, or a project's.
    fn list(&self, project_path: Option<&str>) -> Vec<BoxDevForwardTab>;
    fn lifecycle(&self) -> &BrowserLifecycle;
    /// Loads `url` again in the tab `id`, which failed to load it.
    fn retry_failed_load(self: Rc<Self>, id: String, url: String) -> LocalBoxFuture<'static, Result<()>>;
    /// Loads what `address_for` answers for `url` in the tab `id`, which shows what the host has there.
    fn replace_load(self: Rc<Self>, id: String, url: String) -> LocalBoxFuture<'static, Result<()>>;
}
impl BoxDevForwardBrowsers for BrowserManager {
    fn list(&self, project_path: Option<&str>) -> Vec<BoxDevForwardTab> {
        self.list(project_path).into_iter().map(|tab| BoxDevForwardTab { id: tab.id, project_path: tab.project_path, url: tab.url }).collect()
    }
    fn lifecycle(&self) -> &BrowserLifecycle {
        &self.lifecycle
    }
    fn retry_failed_load(self: Rc<Self>, id: String, url: String) -> LocalBoxFuture<'static, Result<()>> {
        Box::pin(async move { BrowserManager::retry_failed_load(&self, &id, &url).await })
    }
    fn replace_load(self: Rc<Self>, id: String, url: String) -> LocalBoxFuture<'static, Result<()>> {
        Box::pin(async move { BrowserManager::replace_load(&self, &id, &url).await })
    }
}

/// `logger.warn(message, meta)`.
pub type BoxDevForwardsWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// Where the forwards Browser tabs point at are remembered.
#[derive(Clone)]
pub struct BoxDevForwardSaved {
    /// `box_dev_forwards_path`.
    pub file: String,
    /// `(file, value)`: the daemon's atomic JSON write.
    pub write_json: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, Result<()>>>,
}

/// The constructor argument of [`BoxDevForwards`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxDevForwardDeps {
    /// `locate`, `get` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    pub sessions: Rc<dyn BoxDevForwardSessions>,
    pub browsers: Rc<dyn BoxDevForwardBrowsers>,
    /// Box projects whose Browser tab runs Chromium in the box (`BoxBrowsers::runs_in_box`); none when absent.
    pub browser_runs_in_box: Option<Rc<dyn Fn(&str) -> bool>>,
    /// By box id: box ports that are Orquester's own, not a dev server (a VM browser's debugging port): never suggested.
    pub own_ports: Option<Rc<dyn Fn(&str) -> Vec<u16>>>,
    /// Without it a restart forgets the forwards tabs point at.
    pub saved: Option<BoxDevForwardSaved>,
    pub logger: Option<BoxDevForwardsWarn>,
}
impl BoxDevForwardDeps {
    /// The required ones; every other field is `None`.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>, sessions: Rc<dyn BoxDevForwardSessions>, browsers: Rc<dyn BoxDevForwardBrowsers>) -> Self {
        Self { registry, hub, sessions, browsers, browser_runs_in_box: None, own_ports: None, saved: None, logger: None }
    }
}

/// One forward. Identity (`Rc::ptr_eq`) is what TS's `===` compares.
struct ForwardEntry {
    box_port: u16,
    project_path: String,
    /// The host port asked for; `None`: one the host picks.
    asked: Option<u16>,
    forward: Promise<Result<Rc<dyn BoxHostForward>>>,
    /// Settled host port (once listening).
    host_port: Cell<Option<u16>>,
}
impl ForwardEntry {
    /// Whether the forward has, or asked for, this host port.
    fn serves_host_port(&self, host_port: u16) -> bool {
        self.host_port.get() == Some(host_port) || self.asked == Some(host_port)
    }
}

/// A forward a Browser tab points at, whose host port is not the box port's number.
#[derive(Clone, PartialEq, Eq)]
struct SavedForward {
    box_id: String,
    box_port: u16,
    host_port: u16,
}

/// The forwards read from `deps.saved.file` (a missing or unreadable file: none).
fn read_saved_forwards(file: Option<&str>) -> Vec<SavedForward> {
    let Some(file) = file.filter(|file| !file.is_empty()) else { return Vec::new() };
    let Ok(parsed) = rt::fs::sync::read_file_to_string(file).and_then(|text| rt::json::parse(&text)) else { return Vec::new() };
    let port = |value: Option<&Value>| value.and_then(Value::as_u64).and_then(|port| u16::try_from(port).ok()).filter(|port| *port > 0);
    let saved = |entry: &Value| {
        let box_id = entry.get("boxId").and_then(Value::as_str).filter(|box_id| !box_id.is_empty())?.to_owned();
        Some(SavedForward { box_id, box_port: port(entry.get("boxPort"))?, host_port: port(entry.get("hostPort"))? })
    };
    parsed.get("forwards").and_then(Value::as_array).map(|forwards| forwards.iter().filter_map(saved).collect()).unwrap_or_default()
}

/// `http://localhost:<port>`, or https.
struct LoopbackTarget {
    scheme: &'static str,
    port: u16,
}

/// The scheme and port of a loopback URL, or `None` for anything else.
fn loopback_target(url: &str) -> Option<LoopbackTarget> {
    let parsed = Url::parse(url).ok()?;
    let (scheme, default_port) = match parsed.protocol() {
        "https:" => ("https", 443),
        "http:" => ("http", 80),
        _ => return None,
    };
    let loopback = |host: &str| LOOPBACK_HOSTS.contains(&host.to_lowercase().as_str());
    if !loopback(parsed.hostname()) && !loopback(parsed.host()) {
        return None;
    }
    let port = if parsed.port().is_empty() { default_port } else { parsed.port().parse().ok()? };
    (port > 0).then_some(LoopbackTarget { scheme, port })
}

/// Listening ports worth offering, ascending: user-range, reachable on loopback, not a system daemon.
fn offerable_ports(ports: &[BoxListeningPort]) -> BTreeSet<u16> {
    let offered = ports.iter().filter(|entry| {
        if entry.port < 1024 || !BINDABLE_ADDRESSES.contains(&entry.address.as_str()) {
            return false;
        }
        let command = entry.command.as_deref().unwrap_or_default().rsplit(['\\', '/']).next().unwrap_or_default().to_lowercase();
        !SYSTEM_LISTENERS.contains(&command.as_str())
    });
    offered.map(|entry| entry.port).collect()
}

fn box_not_connected() -> Error {
    Error::new("The project's box is not connected.").with_prop("status", 409).with_code("BOX_NOT_READY")
}

/// Close a forward once it listens; nothing to close when it never did.
fn close_forward(entry: &Rc<ForwardEntry>) -> Promise<()> {
    let forward = entry.forward.clone();
    rt::spawn(async move {
        if let Ok(forward) = forward.await {
            let _ = forward.close().await;
        }
    })
}

/// A live forward, as [`BoxDevForwards::list`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxDevForward {
    pub box_id: String,
    pub box_port: u16,
    /// `None` until it listens.
    pub host_port: Option<u16>,
    pub project_path: String,
}

/// The dev-server forwards of box projects (see the module doc).
pub struct BoxDevForwards {
    deps: BoxDevForwardDeps,
    /// boxId → its forwards; one box port can have two (a host-picked port and its own number).
    forwards: RefCell<IndexMap<String, Vec<Rc<ForwardEntry>>>>,
    /// The forwards tabs point at, as last written to `deps.saved.file`.
    saved: RefCell<Vec<SavedForward>>,
    /// Tab id → the host ports it asked for that could not be forwarded, each logged once.
    refused_ports: RefCell<IndexMap<String, HashSet<u16>>>,
    /// The writes of `deps.saved.file`, in order.
    save_queue: RefCell<Promise<()>>,
    /// The listeners hold a `Weak` of this.
    unsubscribe: RefCell<Vec<Subscription>>,
}
impl BoxDevForwards {
    /// Starts listening to the sessions, the tabs, the registry and the hub.
    pub fn new(deps: BoxDevForwardDeps) -> Rc<Self> {
        let saved = read_saved_forwards(deps.saved.as_ref().map(|saved| saved.file.as_str()));
        let this = Rc::new(Self {
            deps,
            forwards: RefCell::default(),
            saved: RefCell::new(saved),
            refused_ports: RefCell::default(),
            save_queue: RefCell::new(Promise::resolved(())),
            unsubscribe: RefCell::default(),
        });
        let sweep = || {
            let me = Rc::downgrade(&this);
            move || {
                if let Some(this) = me.upgrade() {
                    rt::spawn(async move { this.sweep().await }).detach();
                }
            }
        };
        let on_browser = || {
            let me = Rc::downgrade(&this);
            move |tab: &BrowserSummary| {
                let Some(this) = me.upgrade() else { return };
                this.remember_tabs();
                let tab = BoxDevForwardTab { id: tab.id.clone(), project_path: tab.project_path.clone(), url: tab.url.clone() };
                rt::spawn(async move { this.follow_browser(&tab, false).await }).detach();
            }
        };
        let (sessions, browsers) = (this.deps.sessions.lifecycle(), this.deps.browsers.lifecycle());
        let (closed, exited, tab_closed, created, updated) = (sweep(), sweep(), sweep(), on_browser(), on_browser());
        let (me, restoring, forgetting) = (Rc::downgrade(&this), Rc::downgrade(&this), Rc::downgrade(&this));
        let subscriptions = vec![
            sessions.closed.on(move |_| closed()),
            sessions.exited.on(move |_| exited()),
            browsers.closed.on(move |tab| {
                if let Some(this) = forgetting.upgrade() {
                    this.refused_ports.borrow_mut().shift_remove(&tab.id);
                    this.remember_tabs();
                }
                tab_closed();
            }),
            browsers.created.on(created),
            browsers.updated.on(updated),
            this.deps.registry.on_change(Rc::new(move |box_id| {
                let Some(this) = me.upgrade() else { return };
                if this.deps.registry.get(box_id).is_none_or(|record| record.state == "destroyed") {
                    let box_id = box_id.to_owned();
                    rt::spawn(async move { this.close_box(&box_id).await }).detach();
                }
            })),
            // A box that (re)connects: its persisted tabs' forwards come back.
            this.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
                if let Some(this) = restoring.upgrade().filter(|_| connected) {
                    let box_id = box_id.to_owned();
                    rt::spawn(async move { this.restore(Some(&box_id)).await }).detach();
                }
            })),
        ];
        this.unsubscribe.replace(subscriptions);
        this
    }
    /// Stop listening, close every forward and finish the queued writes (daemon shutdown, tests).
    pub async fn dispose(self: &Rc<Self>) {
        let subscriptions = self.unsubscribe.take();
        subscriptions.iter().for_each(Subscription::off);
        let box_ids: Vec<String> = self.forwards.borrow().keys().cloned().collect();
        rt::promise::all_settled(box_ids.into_iter().map(|box_id| {
            let this = self.clone();
            async move { this.close_box(&box_id).await }
        }))
        .await;
        let saving = self.save_queue.borrow().clone();
        saving.await;
    }
    fn warn(&self, message: &str, box_id: &str, port: Option<u16>, error: &Error) {
        let Some(warn) = &self.deps.logger else { return };
        let mut meta = Map::from_iter([("boxId".to_owned(), Value::from(box_id))]);
        if let Some(port) = port {
            meta.insert("port".into(), port.into());
        }
        meta.insert("error".into(), error.message().into());
        warn(message, &meta);
    }
    /// The box of a project and its link, while that is up.
    fn connection_for(&self, project_path: &str) -> Option<(String, Rc<dyn BoxConnection>)> {
        let ProjectLocation::Box { box_id, connection, .. } = self.deps.registry.locate(project_path) else { return None };
        let connection = connection.or_else(|| self.deps.hub.get(&box_id))?;
        connection.connected().then_some((box_id, connection))
    }
    fn browser_runs_in_box(&self, project_path: &str) -> bool {
        self.deps.browser_runs_in_box.as_ref().is_some_and(|runs_in_box| runs_in_box(project_path))
    }

    /// The Browser tab's suggestions for a project. Host projects: `sniffed` as is. Box projects: the forwarded addresses of the
    /// sniffed ports, then the box's other listening ports; none while the box is away. A box project whose Chromium runs in the box
    /// gets the same ports at their box-local address, with no forward.
    pub async fn suggestions(self: &Rc<Self>, project_path: &str, sniffed: &[String]) -> Vec<String> {
        if matches!(self.deps.registry.locate(project_path), ProjectLocation::Host) {
            return sniffed.to_vec();
        }
        let Some((box_id, connection)) = self.connection_for(project_path) else { return Vec::new() };
        // Marked seen up front: Orquester's own listeners in the box are never offered.
        let mut seen: HashSet<u16> = self.deps.own_ports.as_ref().map(|own_ports| own_ports(&box_id)).unwrap_or_default().into_iter().collect();
        let mut wanted: Vec<LoopbackTarget> = sniffed.iter().filter_map(|url| loopback_target(url)).filter(|target| seen.insert(target.port)).collect();
        let options = BoxRequestOptions { timeout_ms: Some(10_000), ..Default::default() };
        match connection.request(box_methods::SysPorts, BoxNoParams {}, options).await {
            Ok(ports) => {
                let listening = offerable_ports(&ports).into_iter().filter(|port| seen.insert(*port));
                wanted.extend(listening.map(|port| LoopbackTarget { scheme: "http", port }));
            }
            Err(error) => self.warn("box port list failed", &box_id, None, &error),
        }
        wanted.truncate(MAX_SUGGESTIONS);
        if self.browser_runs_in_box(project_path) {
            return wanted.iter().map(|LoopbackTarget { scheme, port }| format!("{scheme}://localhost:{port}")).collect();
        }
        let mut out = Vec::new();
        for LoopbackTarget { scheme, port } in wanted {
            match self.ensure(&box_id, &connection, project_path, port, None).await {
                Ok(host_port) => out.push(format!("{scheme}://localhost:{host_port}")),
                Err(error) => self.warn("box port forward failed", &box_id, Some(port), &error),
            }
        }
        out
    }
    /// The host port forwarding to `box_port` of the project's box (made on first use). `BOX_NOT_READY` (with the prop `status` 409)
    /// when the box is not connected.
    pub async fn host_port_for(self: &Rc<Self>, project_path: &str, box_port: u16) -> Result<u16> {
        let Some((box_id, connection)) = self.connection_for(project_path) else {
            return Err(box_not_connected());
        };
        self.ensure(&box_id, &connection, project_path, box_port, None).await
    }
    /// The forward of `box_port` (made on first use): its host port. Without `host_port` (every port the box names: sniffed from its output,
    /// reported as listening) it takes a free port the host picks: the box never chooses which host loopback port gets bound. `host_port`
    /// is only for a port a Browser tab already points at.
    fn ensure(
        self: &Rc<Self>,
        box_id: &str,
        connection: &Rc<dyn BoxConnection>,
        project_path: &str,
        box_port: u16,
        host_port: Option<u16>,
    ) -> Promise<Result<u16>> {
        let same = |entry: &&Rc<ForwardEntry>| entry.box_port == box_port && host_port.is_none_or(|port| entry.serves_host_port(port));
        let existing = self.forwards.borrow().get(box_id).and_then(|entries| entries.iter().find(same).cloned());
        if let Some(existing) = existing {
            let forward = existing.forward.clone();
            return rt::spawn(async move { Ok(forward.await?.host_port()) });
        }
        let options = BoxForwardToHostOptions { host_port };
        let connection = connection.clone();
        let entry = Rc::new(ForwardEntry {
            box_port,
            project_path: project_path.to_owned(),
            asked: host_port,
            forward: rt::spawn(async move { connection.forward_to_host(box_port, options).await }),
            host_port: Cell::new(None),
        });
        self.forwards.borrow_mut().entry(box_id.to_owned()).or_default().push(entry.clone());
        let (this, box_id) = (self.clone(), box_id.to_owned());
        rt::spawn(async move {
            match entry.forward.clone().await {
                Ok(forward) => {
                    entry.host_port.set(Some(forward.host_port()));
                    Ok(forward.host_port())
                }
                Err(error) => {
                    this.drop_entry(&box_id, &entry);
                    Err(error)
                }
            }
        })
    }

    fn drop_entry(&self, box_id: &str, entry: &Rc<ForwardEntry>) {
        if let Some(entries) = self.forwards.borrow_mut().get_mut(box_id) {
            entries.retain(|own| !Rc::ptr_eq(own, entry));
        }
    }

    /// The address a tab of the project loads for `url` (`BrowserManager::set_before_load`), once a forward serves it: `url` itself, or for a
    /// `localhost:<port>` of a box project whose number the host has in use, a forward on a free port. Fails when the box cannot be reached:
    /// whatever the host has on that port is not what the tab asks for.
    pub async fn address_for(self: &Rc<Self>, project_path: &str, url: &str) -> Result<String> {
        let Some(port) = self.forwarded_port(project_path, url) else { return Ok(url.to_owned()) };
        let Some((box_id, connection)) = self.connection_for(project_path) else { return Err(box_not_connected()) };
        let box_port = self.box_port_of(&box_id, port).unwrap_or(port);
        // An error: the host has that port in use, or may not bind it.
        if self.ensure(&box_id, &connection, project_path, box_port, Some(port)).await.is_ok() {
            return Ok(url.to_owned());
        }
        match self.ensure(&box_id, &connection, project_path, box_port, None).await {
            Ok(host_port) => {
                let asked = Url::parse(url)?;
                let login = match (asked.username(), asked.password()) {
                    ("", "") => String::new(),
                    (user, "") => format!("{user}@"),
                    (user, password) => format!("{user}:{password}@"),
                };
                Ok(format!("{}//{login}localhost:{host_port}{}{}{}", asked.protocol(), asked.pathname(), asked.search(), asked.hash()))
            }
            Err(error) => {
                self.warn("box port forward failed", &box_id, Some(box_port), &error);
                Err(error)
            }
        }
    }

    /// The loopback port of `url` in a box project that needs a forward to reach it: not when its Chromium runs in the box, whose `localhost`
    /// it already is.
    fn forwarded_port(&self, project_path: &str, url: &str) -> Option<u16> {
        let LoopbackTarget { port, .. } = loopback_target(url)?;
        let boxed = matches!(self.deps.registry.locate(project_path), ProjectLocation::Box { .. });
        (boxed && !self.browser_runs_in_box(project_path)).then_some(port)
    }

    /// A box project's tab on `localhost:<port>`: a forward serves that host port. With none yet, it is the remembered forward of that port,
    /// else the box port of the same number. The tab loads again if it failed without the forward: one made just now, or (`reconnected`) one
    /// whose box is back. A tab on a port the host has in use gets a forward on a free one.
    async fn follow_browser(self: &Rc<Self>, tab: &BoxDevForwardTab, reconnected: bool) {
        let Some(port) = self.forwarded_port(&tab.project_path, &tab.url) else { return };
        let Some((box_id, connection)) = self.connection_for(&tab.project_path) else { return };
        let listens = |entries: &Vec<Rc<ForwardEntry>>| entries.iter().any(|entry| entry.host_port.get() == Some(port));
        let listening = self.forwards.borrow().get(&box_id).is_some_and(listens);
        let box_port = self.box_port_of(&box_id, port).unwrap_or(port);
        let failed = |error: Error| self.warn("box port forward failed", &box_id, Some(port), &error);
        // Reconnected, also with the port in use on the host: `address_for` finds a tab refused meanwhile another one.
        let mut retry = reconnected;
        match self.ensure(&box_id, &connection, &tab.project_path, box_port, Some(port)).await {
            Ok(_) => retry |= !listening,
            Err(error) => {
                if self.refused_ports.borrow_mut().entry(tab.id.clone()).or_default().insert(port) {
                    failed(error);
                }
                if let Err(error) = self.deps.browsers.clone().replace_load(tab.id.clone(), tab.url.clone()).await {
                    failed(error);
                }
            }
        }
        if retry && let Err(error) = self.deps.browsers.clone().retry_failed_load(tab.id.clone(), tab.url.clone()).await {
            failed(error);
        }
    }

    /// The box port that `host_port` forwards to, or did when a tab last pointed at it.
    fn box_port_of(&self, box_id: &str, host_port: u16) -> Option<u16> {
        let live = |entries: &Vec<Rc<ForwardEntry>>| entries.iter().find(|entry| entry.serves_host_port(host_port)).map(|entry| entry.box_port);
        self.forwards.borrow().get(box_id).and_then(live).or_else(|| {
            let saved = self.saved.borrow();
            saved.iter().find(|entry| entry.box_id == box_id && entry.host_port == host_port).map(|entry| entry.box_port)
        })
    }

    /// Write the forwards the Browser tabs point at when they changed (same-port ones need no record); a failed write is logged.
    fn remember_tabs(&self) {
        let Some(target) = self.deps.saved.clone() else { return };
        let mut next: Vec<SavedForward> = Vec::new();
        for tab in self.deps.browsers.list(None) {
            let Some(LoopbackTarget { port: host_port, .. }) = loopback_target(&tab.url) else { continue };
            let ProjectLocation::Box { box_id, .. } = self.deps.registry.locate(&tab.project_path) else { continue };
            let Some(box_port) = self.box_port_of(&box_id, host_port).filter(|box_port| *box_port != host_port) else { continue };
            let forward = SavedForward { box_id, box_port, host_port };
            if !next.contains(&forward) {
                next.push(forward);
            }
        }
        if *self.saved.borrow() == next {
            return;
        }
        let forwards: Vec<Value> = next.iter().map(|entry| json!({ "boxId": entry.box_id, "boxPort": entry.box_port, "hostPort": entry.host_port })).collect();
        self.saved.replace(next);
        let (before, logger) = (self.save_queue.borrow().clone(), self.deps.logger.clone());
        let saving = rt::spawn(async move {
            before.await;
            let written = (target.write_json)(target.file, json!({ "version": 1, "forwards": forwards })).await;
            if let (Err(error), Some(warn)) = (written, logger) {
                warn("box dev-server forwards could not be saved", &Map::from_iter([("error".to_owned(), Value::from(error.message()))]));
            }
        });
        self.save_queue.replace(saving);
    }

    /// Re-create the forwards persisted Browser tabs of box projects (or of one box) point at (after a restart or reconnect), and load those
    /// that failed without.
    pub async fn restore(self: &Rc<Self>, box_id: Option<&str>) {
        let in_box = |tab: &BoxDevForwardTab| match self.deps.registry.locate(&tab.project_path) {
            ProjectLocation::Box { box_id: own, .. } => box_id.is_none_or(|box_id| box_id == own),
            ProjectLocation::Host => false,
        };
        rt::promise::all_settled(self.deps.browsers.list(None).into_iter().filter(in_box).map(|tab| {
            let this = self.clone();
            async move { this.follow_browser(&tab, true).await }
        }))
        .await;
    }
    /// Host ports Browser tabs of `project_path` currently point at.
    fn ports_in_use(&self, project_path: &str) -> HashSet<u16> {
        self.deps.browsers.list(Some(project_path)).iter().filter_map(|tab| loopback_target(&tab.url)).map(|target| target.port).collect()
    }

    /// Close the forwards of projects with no open session, except those a Browser tab uses.
    pub async fn sweep(self: &Rc<Self>) {
        let mut closing = Vec::new();
        let box_ids: Vec<String> = self.forwards.borrow().keys().cloned().collect();
        for box_id in box_ids {
            let entries: Vec<Rc<ForwardEntry>> = self.forwards.borrow().get(&box_id).cloned().unwrap_or_default();
            for entry in entries {
                let sessions = self.deps.sessions.list(Some(&entry.project_path));
                if sessions.iter().any(|session| session.status == SessionStatus::Running) {
                    continue;
                }
                if entry.host_port.get().is_some_and(|port| self.ports_in_use(&entry.project_path).contains(&port)) {
                    continue;
                }
                self.drop_entry(&box_id, &entry);
                closing.push(close_forward(&entry));
            }
            self.forwards.borrow_mut().retain(|own, entries| *own != box_id || !entries.is_empty());
        }
        rt::promise::all_settled(closing).await;
    }
    async fn close_box(&self, box_id: &str) {
        let Some(entries) = self.forwards.borrow_mut().shift_remove(box_id) else { return };
        rt::promise::all_settled(entries.iter().map(close_forward)).await;
    }

    /// Live forwards, for tests and status.
    pub fn list(&self) -> Vec<BoxDevForward> {
        self.forwards
            .borrow()
            .iter()
            .flat_map(|(box_id, entries)| {
                entries.iter().map(move |entry| BoxDevForward {
                    box_id: box_id.clone(),
                    box_port: entry.box_port,
                    host_port: entry.host_port.get(),
                    project_path: entry.project_path.clone(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "dev_forwards_test.rs"]
mod dev_forwards_test;
