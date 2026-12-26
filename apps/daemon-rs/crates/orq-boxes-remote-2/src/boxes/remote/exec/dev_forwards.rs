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
use orq_api_5::api_pkg::SessionSummary;
use orq_boxes_1::boxes::contracts::{BoxHostForward, BoxHub, BoxRegistry};
use orq_root_2::browsers::{BrowserLifecycle, BrowserManager};
use orq_root_6::sessions::{ISessionManager, SessionLifecycle};
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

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
        todo!()
    }
    /// Stop listening and close every forward (daemon shutdown, tests).
    pub async fn dispose(self: &Rc<Self>) {
        todo!()
    }
    /// The Browser tab's suggestions for a project. Host projects: `sniffed` as is. Box projects: the forwarded addresses of the
    /// sniffed ports, then the box's other listening ports; none while the box is away. A box project whose Chromium runs in the box
    /// gets the same ports at their box-local address, with no forward.
    pub async fn suggestions(self: &Rc<Self>, project_path: &str, sniffed: &[String]) -> Vec<String> {
        todo!()
    }
    /// The host port forwarding to `box_port` of the project's box (made on first use). `BOX_NOT_READY` (with the prop `status` 409)
    /// when the box is not connected.
    pub async fn host_port_for(self: &Rc<Self>, project_path: &str, box_port: u16) -> Result<u16> {
        todo!()
    }
    /// Re-create the same-port forwards persisted Browser tabs of box projects point at (after a restart or reconnect).
    pub async fn restore(self: &Rc<Self>) {
        todo!()
    }
    /// Close the forwards of projects with no open session, except those a Browser tab uses.
    pub async fn sweep(self: &Rc<Self>) {
        todo!()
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
