//! Port of apps/daemon/src/boxes/temporary/project-forwards.ts
//!
//! `box_forward_port` for a box project's chat (`tools.rs`): its shell, curl and (Linux project boxes) its Browser tab's
//! Chromium run in the project's own box, where the host's loopback is out of reach. So the forward listens on the PROJECT BOX's
//! 127.0.0.1 (`forward.listen`, done by orq-agent), and each connection is piped project box → daemon (a `host-tcp` channel) →
//! the temporary box's port.
//!
//! - **One owner per project box's forward list.** [`BoxHub::set_forwards`] replaces the list whole; every forward of a project
//!   box is in it, so the hub re-establishes them all on every connect.
//! - **Targets are unguessable and bound to their box.** The box names the target of each `host-tcp` channel it opens: one is
//!   served only when the target is a live forward made for the box that opened it, on the port it was made for. Anything else is
//!   closed at once.
//! - **The port**: the temporary box's port number when the project box has it free and it is not a privileged one (< 1024), else
//!   a random free one (orq-agent binds 127.0.0.1:<port>; a port the box refuses for any reason (taken, forbidden, reserved by
//!   Windows) is retried elsewhere). `open` resolves once the project box listens, or fails with why it cannot.
//! - **Checked again on every connect**: the box re-listens its list from the welcome and tells no one when a port is gone
//!   meanwhile, so each forward is listened again; one the box now refuses is dropped (the next `box_forward_port` makes a new
//!   one) rather than handed out as a URL that may reach another process.
//! - Calls for one project box run one at a time. A project box's forwards are dropped once it is destroyed, or no longer the box
//!   of the project they were made for (a bring-your-own machine given back to its owner, or lent to another project): the box is
//!   told to stop listening.
//! - **Box-bound forwards** ([`ProjectBoxForwardBind::Box`], devices' port forwards to a device host: `devices/forwards.rs`)
//!   share the box's one list but belong to no project: they go only when the box is destroyed (or are closed by their owner).
//!   `exact_port` listens on the preferred port or fails (an iOS simulator reaches only the Mac's own `localhost:<port>`).
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use rt::events::Subscription;
use rt::stream::Duplex;
use rt::{ErrorClass, LocalBoxFuture, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// Ports tried in all (the preferred one first) before giving up.
const MAX_LISTEN_ATTEMPTS: usize = 8;
/// The lowest port listened on in a project box as is: below it are the privileged ones.
const MIN_PREFERRED_PORT: u16 = 1024;
/// Where a replacement port is drawn from (above the usual dev-server ports, below Linux's ephemeral range): `[min, max)`.
const FALLBACK_PORTS: std::ops::Range<u16> = 20_000..32_000;

rt::string_enum! {
    /// [`ProjectBoxForwardError::code`].
    pub enum ProjectBoxForwardErrorCode {
        ProjectBoxNotConnected = "PROJECT_BOX_NOT_CONNECTED",
        ProjectBoxListenFailed = "PROJECT_BOX_LISTEN_FAILED",
    }
}

/// Why a forward into a project box could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectBoxForwardError {
    pub code: ProjectBoxForwardErrorCode,
    pub message: String,
}
impl ProjectBoxForwardError {
    /// `new ProjectBoxForwardError(code, message)`.
    pub fn new(code: ProjectBoxForwardErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for ProjectBoxForwardError {
    fn name(&self) -> Cow<'static, str> {
        "ProjectBoxForwardError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
}

/// A listener in a project box piping to one temporary box port.
#[async_trait(?Send)]
pub trait ProjectBoxForward {
    fn project_box_id(&self) -> &str;
    /// The port on the project box's 127.0.0.1.
    fn box_port(&self) -> u16;
    /// Once the checks of its project box queued before it are done (a reconnect's): whether it still listens.
    async fn alive(&self) -> bool;
    /// Stop listening. Idempotent.
    async fn close(&self) -> Result<()>;
}

/// A fresh stream to the port a forward leads to, one per connection.
pub type ProjectBoxUpstream = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Duplex>>>;

rt::string_enum! {
    /// Whose a forward is: the box's project's, or the box's own (it stays while the box lives).
    pub enum ProjectBoxForwardBind { Project = "project", Box = "box" }
}

/// Options of [`ProjectBoxForwardOpener::open`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectBoxForwardOptions {
    /// Default: [`ProjectBoxForwardBind::Project`].
    pub bind: Option<ProjectBoxForwardBind>,
    /// The preferred port or nothing.
    pub exact_port: bool,
}

/// TS `Pick<ProjectBoxForwards, "open">`: what the box tools, agent SSH and the devices hold, and tests double.
pub trait ProjectBoxForwardOpener {
    /// Listen on the project box (`preferred_port` when it is free there) and pipe each connection to `upstream()`. The call is
    /// queued at once, awaited or not. Fails with a [`ProjectBoxForwardError`] when the box is not connected or no port could be
    /// listened on, and with a `BOX_DESTROYED` `BoxFsUnavailableError` when it is no project's box any more.
    fn open(
        &self,
        project_box_id: &str,
        preferred_port: u16,
        upstream: ProjectBoxUpstream,
        options: ProjectBoxForwardOptions,
    ) -> Promise<Result<Rc<dyn ProjectBoxForward>>>;
}

/// `logger.warn(message, meta)`.
pub type ProjectBoxForwardsWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// The constructor argument of [`ProjectBoxForwards`].
#[derive(Clone)]
pub struct ProjectBoxForwardsDeps {
    /// `get`, `set_forwards`, `handle_channel` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// `get` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    pub logger: Option<ProjectBoxForwardsWarn>,
}

/// One forward. Identity (`Rc::ptr_eq`) is what TS's `===` compares.
struct Entry {
    project_box_id: String,
    box_port: u16,
    target: String,
    /// The project it was made for: the project box's record named it then; `None` for a box-bound forward.
    project_path: Option<String>,
    upstream: ProjectBoxUpstream,
}

/// What the hub's and the registry's listeners, and the forwards handed out, share.
struct ForwardsState {
    deps: ProjectBoxForwardsDeps,
    /// Project box → its port → forward.
    by_box: RefCell<IndexMap<String, IndexMap<u16, Rc<Entry>>>>,
    targets: RefCell<IndexMap<String, Rc<Entry>>>,
    /// Project box → the last call queued for it.
    queues: RefCell<IndexMap<String, Promise<()>>>,
}

/// The owner of every project box's forward list.
pub struct ProjectBoxForwards {
    state: Rc<ForwardsState>,
    unsubscribe: Vec<Subscription>,
}
impl ProjectBoxForwards {
    /// Registers the hub's `host-tcp` handler and follows the registry's changes and the hub's connections.
    pub fn new(deps: ProjectBoxForwardsDeps) -> Rc<Self> {
        todo!()
    }
    /// Stop following the registry and the hub.
    pub fn dispose(&self) {
        for subscription in &self.unsubscribe {
            subscription.off();
        }
    }
}
impl ProjectBoxForwardOpener for ProjectBoxForwards {
    fn open(
        &self,
        project_box_id: &str,
        preferred_port: u16,
        upstream: ProjectBoxUpstream,
        options: ProjectBoxForwardOptions,
    ) -> Promise<Result<Rc<dyn ProjectBoxForward>>> {
        todo!()
    }
}
