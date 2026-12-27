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
//!   port the tab already points at), if the host has it free.
//! - Forwards stay up while the project has open sessions or a Browser tab points at them; once the project's sessions have all
//!   ended, the forwards no tab uses are closed. A destroyed box's forwards are closed.
//!
//! Box projects whose Browser tab runs Chromium IN the box (Linux boxes, `remote/browser`) need none of that: their suggestions are
//! the box-local addresses (`http://localhost:<box port>`), and no forward is made for them.
//!
//! Host projects pass through untouched.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxListeningPort, BoxNoParams, SessionStatus, SessionSummary, box_methods};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxForwardToHostOptions, BoxHostForward, BoxHub, BoxRegistry, BoxRequestOptions, ProjectLocation,
};
use orq_root_2::browsers::{BrowserLifecycle, BrowserManager};
use orq_root_6::sessions::{ISessionManager, SessionLifecycle};
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::url::Url;
use rt::{Error, Promise, Result};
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
    pub project_path: String,
    pub url: String,
}

/// The Browser tabs (`BrowserManager`).
pub trait BoxDevForwardBrowsers {
    /// Every tab, or a project's.
    fn list(&self, project_path: Option<&str>) -> Vec<BoxDevForwardTab>;
    fn lifecycle(&self) -> &BrowserLifecycle;
}
impl BoxDevForwardBrowsers for BrowserManager {
    fn list(&self, project_path: Option<&str>) -> Vec<BoxDevForwardTab> {
        self.list(project_path).into_iter().map(|tab| BoxDevForwardTab { project_path: tab.project_path, url: tab.url }).collect()
    }
    fn lifecycle(&self) -> &BrowserLifecycle {
        &self.lifecycle
    }
}

/// `logger.warn(message, meta)`.
pub type BoxDevForwardsWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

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
    pub logger: Option<BoxDevForwardsWarn>,
}
impl BoxDevForwardDeps {
    /// The required ones; every other field is `None`.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>, sessions: Rc<dyn BoxDevForwardSessions>, browsers: Rc<dyn BoxDevForwardBrowsers>) -> Self {
        Self { registry, hub, sessions, browsers, browser_runs_in_box: None, own_ports: None, logger: None }
    }
}

/// One forward. Identity (`Rc::ptr_eq`) is what TS's `===` compares.
struct ForwardEntry {
    box_port: u16,
    project_path: String,
    forward: Promise<Result<Rc<dyn BoxHostForward>>>,
    /// Settled host port (once listening).
    host_port: Cell<Option<u16>>,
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

/// Close a forward once it listens; nothing to close when it never did.
fn close_forward(entry: &Rc<ForwardEntry>) -> Promise<()> {
    let forward = entry.forward.clone();
    rt::spawn(async move {
        if let Ok(forward) = forward.await {
            let _ = forward.close().await;
        }
    })
}

/// Which host port a forward takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostPort {
    /// A free one the host picks: for every port the box names (sniffed from its output, reported as listening). The box never chooses
    /// which host loopback port gets bound.
    Any,
    /// The box port's number: only for a port a Browser tab already points at.
    Same,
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
    /// boxId → box port → forward.
    forwards: RefCell<IndexMap<String, IndexMap<u16, Rc<ForwardEntry>>>>,
    /// The listeners hold a `Weak` of this.
    unsubscribe: RefCell<Vec<Subscription>>,
}
impl BoxDevForwards {
    /// Starts listening to the sessions, the tabs, the registry and the hub.
    pub fn new(deps: BoxDevForwardDeps) -> Rc<Self> {
        let this = Rc::new(Self { deps, forwards: RefCell::default(), unsubscribe: RefCell::default() });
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
            move |project_path: &str, url: &str| {
                let Some(this) = me.upgrade().filter(|_| !project_path.is_empty() && !url.is_empty()) else { return };
                let (project_path, url) = (project_path.to_owned(), url.to_owned());
                rt::spawn(async move { this.follow_browser(&project_path, &url).await }).detach();
            }
        };
        let (sessions, browsers) = (this.deps.sessions.lifecycle(), this.deps.browsers.lifecycle());
        let (closed, exited, tab_closed, created, updated) = (sweep(), sweep(), sweep(), on_browser(), on_browser());
        let (me, restoring) = (Rc::downgrade(&this), Rc::downgrade(&this));
        let subscriptions = vec![
            sessions.closed.on(move |_| closed()),
            sessions.exited.on(move |_| exited()),
            browsers.closed.on(move |_| tab_closed()),
            browsers.created.on(move |tab| created(&tab.project_path, &tab.url)),
            browsers.updated.on(move |tab| updated(&tab.project_path, &tab.url)),
            this.deps.registry.on_change(Rc::new(move |box_id| {
                let Some(this) = me.upgrade() else { return };
                if this.deps.registry.get(box_id).is_none_or(|record| record.state == "destroyed") {
                    let box_id = box_id.to_owned();
                    rt::spawn(async move { this.close_box(&box_id).await }).detach();
                }
            })),
            // A box that (re)connects: its persisted tabs' forwards come back.
            this.deps.hub.on_connection_change(Rc::new(move |_, connected| {
                if let Some(this) = restoring.upgrade().filter(|_| connected) {
                    rt::spawn(async move { this.restore().await }).detach();
                }
            })),
        ];
        this.unsubscribe.replace(subscriptions);
        this
    }
    /// Stop listening and close every forward (daemon shutdown, tests).
    pub async fn dispose(self: &Rc<Self>) {
        let subscriptions = self.unsubscribe.take();
        subscriptions.iter().for_each(Subscription::off);
        let box_ids: Vec<String> = self.forwards.borrow().keys().cloned().collect();
        rt::promise::all_settled(box_ids.into_iter().map(|box_id| {
            let this = self.clone();
            async move { this.close_box(&box_id).await }
        }))
        .await;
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
            match self.ensure(&box_id, &connection, project_path, port, HostPort::Any).await {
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
            return Err(Error::new("The project's box is not connected.").with_prop("status", 409).with_code("BOX_NOT_READY"));
        };
        self.ensure(&box_id, &connection, project_path, box_port, HostPort::Any).await
    }
    /// The forward of `box_port` (made on first use): its host port.
    fn ensure(
        self: &Rc<Self>,
        box_id: &str,
        connection: &Rc<dyn BoxConnection>,
        project_path: &str,
        box_port: u16,
        host_port: HostPort,
    ) -> Promise<Result<u16>> {
        let existing = self.forwards.borrow_mut().entry(box_id.to_owned()).or_default().get(&box_port).cloned();
        if let Some(existing) = existing {
            let forward = existing.forward.clone();
            return rt::spawn(async move { Ok(forward.await?.host_port()) });
        }
        let options = BoxForwardToHostOptions { host_port: (host_port == HostPort::Same).then_some(box_port) };
        let connection = connection.clone();
        let entry = Rc::new(ForwardEntry {
            box_port,
            project_path: project_path.to_owned(),
            forward: rt::spawn(async move { connection.forward_to_host(box_port, options).await }),
            host_port: Cell::new(None),
        });
        self.forwards.borrow_mut().entry(box_id.to_owned()).or_default().insert(box_port, entry.clone());
        let (this, box_id) = (self.clone(), box_id.to_owned());
        rt::spawn(async move {
            match entry.forward.clone().await {
                Ok(forward) => {
                    entry.host_port.set(Some(forward.host_port()));
                    Ok(forward.host_port())
                }
                Err(error) => {
                    if let Some(by_port) = this.forwards.borrow_mut().get_mut(&box_id)
                        && by_port.get(&box_port).is_some_and(|own| Rc::ptr_eq(own, &entry))
                    {
                        by_port.shift_remove(&box_port);
                    }
                    Err(error)
                }
            }
        })
    }

    /// A box project's tab on `localhost:<port>` with no forward yet: forward that port to the same number. Not for a tab whose Chromium
    /// runs in the box: its `localhost` already is the box's.
    async fn follow_browser(self: &Rc<Self>, project_path: &str, url: &str) {
        let Some(LoopbackTarget { port, .. }) = loopback_target(url).filter(|_| !self.browser_runs_in_box(project_path)) else { return };
        let Some((box_id, connection)) = self.connection_for(project_path) else { return };
        let served = |entry: &Rc<ForwardEntry>| entry.host_port.get() == Some(port) || entry.box_port == port;
        if self.forwards.borrow().get(&box_id).is_some_and(|by_port| by_port.values().any(served)) {
            return;
        }
        let _ = self.ensure(&box_id, &connection, project_path, port, HostPort::Same).await;
    }

    /// Re-create the same-port forwards persisted Browser tabs of box projects point at (after a restart or reconnect).
    pub async fn restore(self: &Rc<Self>) {
        rt::promise::all_settled(self.deps.browsers.list(None).into_iter().map(|tab| {
            let this = self.clone();
            async move { this.follow_browser(&tab.project_path, &tab.url).await }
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
            let entries: Vec<Rc<ForwardEntry>> = self.forwards.borrow().get(&box_id).map(|by_port| by_port.values().cloned().collect()).unwrap_or_default();
            for entry in entries {
                let sessions = self.deps.sessions.list(Some(&entry.project_path));
                if sessions.iter().any(|session| session.status == SessionStatus::Running) {
                    continue;
                }
                if entry.host_port.get().is_some_and(|port| self.ports_in_use(&entry.project_path).contains(&port)) {
                    continue;
                }
                if let Some(by_port) = self.forwards.borrow_mut().get_mut(&box_id) {
                    by_port.shift_remove(&entry.box_port);
                }
                closing.push(close_forward(&entry));
            }
            self.forwards.borrow_mut().retain(|own, by_port| *own != box_id || !by_port.is_empty());
        }
        rt::promise::all_settled(closing).await;
    }
    async fn close_box(&self, box_id: &str) {
        let Some(by_port) = self.forwards.borrow_mut().shift_remove(box_id) else { return };
        rt::promise::all_settled(by_port.values().map(close_forward)).await;
    }

    /// Live forwards, for tests and status.
    pub fn list(&self) -> Vec<BoxDevForward> {
        self.forwards
            .borrow()
            .iter()
            .flat_map(|(box_id, by_port)| {
                by_port.values().map(move |entry| BoxDevForward {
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
