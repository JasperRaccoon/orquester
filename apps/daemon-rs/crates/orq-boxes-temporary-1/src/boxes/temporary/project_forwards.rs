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
use orq_api_5::api_pkg::{BoxChannelKind, BoxChannelSpec, BoxForwardSpec, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxForwardOutcome, BoxHub, BoxRegistry, BoxRequestOptions, BoxSetForwardsOptions};
use orq_boxes_client_1::boxes::client::mux::BOX_DISCONNECTED;
use orq_boxes_remote_1::boxes::remote::fs::errors::{BoxFsUnavailableCode, BoxFsUnavailableError};
use orq_config_3::config_pkg::StoredBox;
use rt::events::Subscription;
use rt::stream::Duplex;
use rt::{Error, ErrorClass, LocalBoxFuture, Promise, Result};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::future::Future;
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

fn not_connected() -> Error {
    ProjectBoxForwardError::new(ProjectBoxForwardErrorCode::ProjectBoxNotConnected, "The project's box is not connected right now (reconnecting…).")
        .into()
}
fn listen_failed(message: impl Into<String>) -> Error {
    ProjectBoxForwardError::new(ProjectBoxForwardErrorCode::ProjectBoxListenFailed, message).into()
}
/// Errors of `forward.listen` after which no other port is tried: the box did not answer (else another port may do).
fn no_retry(error: &Error) -> bool {
    matches!(error.code(), Some(BOX_DISCONNECTED | "TIMEOUT"))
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
impl ForwardsState {
    fn warn(&self, message: &str, meta: Value) {
        if let (Some(warn), Value::Object(meta)) = (&self.deps.logger, &meta) {
            warn(message, meta);
        }
    }

    fn has(&self, project_box_id: &str) -> bool {
        self.by_box.borrow().contains_key(project_box_id)
    }

    /// A project box's forwards, in the order they were made.
    fn entries(&self, project_box_id: &str) -> Vec<Rc<Entry>> {
        self.by_box.borrow().get(project_box_id).map(|entries| entries.values().cloned().collect()).unwrap_or_default()
    }

    /// Whether `entry` still listens.
    fn is_live(&self, entry: &Rc<Entry>) -> bool {
        self.targets.borrow().get(&entry.target).is_some_and(|live| Rc::ptr_eq(live, entry))
    }

    fn record_changed(self: &Rc<Self>, box_id: &str) {
        if !self.has(box_id) {
            return;
        }
        // Destroyed: the hub dropped its list on revoke.
        let Some(record) = self.deps.registry.get(box_id).filter(|record| record.state != "destroyed") else { return self.forget(box_id) };
        // Its machine is not this project's box any more: no target of that project is served from now on, and the box stops
        // listening for them (box-bound forwards stay).
        let project = project_of(&record);
        let stale = move |state: &Self, box_id: &str| -> Vec<Rc<Entry>> {
            state.entries(box_id).into_iter().filter(|entry| entry.project_path.is_some() && entry.project_path != project).collect()
        };
        let gone = stale(self, box_id);
        if gone.is_empty() {
            return;
        }
        gone.iter().for_each(|entry| self.remove(entry));
        let (state, id) = (self.clone(), box_id.to_owned());
        self.serial(box_id, async move {
            stale(&state, &id).iter().for_each(|entry| state.remove(entry));
            state.publish(&id, false).await.map(|_| ())
        })
        .detach();
    }

    async fn open(
        self: Rc<Self>,
        project_box_id: String,
        preferred_port: u16,
        upstream: ProjectBoxUpstream,
        options: ProjectBoxForwardOptions,
    ) -> Result<Rc<dyn ProjectBoxForward>> {
        let box_bound = options.bind == Some(ProjectBoxForwardBind::Box);
        let exact = options.exact_port;
        let Some(connection) = self.deps.hub.get(&project_box_id).filter(|connection| connection.connected()) else { return Err(not_connected()) };
        let mut taken: HashSet<u16> = HashSet::new();
        let ports =
            connection.request(box_methods::SysPorts, Default::default(), BoxRequestOptions { timeout_ms: Some(10_000), ..Default::default() });
        // Unknown: the listen itself tells.
        if let Ok(ports) = ports.await {
            taken.extend(ports.iter().map(|listening| listening.port));
        }
        taken.extend(self.entries(&project_box_id).iter().map(|entry| entry.box_port));
        let mut failure = "no free port was found".to_owned();
        if exact && preferred_port < MIN_PREFERRED_PORT {
            return Err(listen_failed(format!("port {preferred_port} is a privileged port")));
        }
        if exact && taken.contains(&preferred_port) {
            return Err(listen_failed(format!("port {preferred_port} is already in use there")));
        }
        for attempt in 0..if exact { 1 } else { MAX_LISTEN_ATTEMPTS } {
            let as_is = attempt == 0 && preferred_port >= MIN_PREFERRED_PORT && !taken.contains(&preferred_port);
            let box_port = if as_is { preferred_port } else { free_port(&taken) };
            taken.insert(box_port);
            // Read where it is added: a later record change finds the entry and drops it.
            let live = self.deps.registry.get(&project_box_id).filter(|record| record.state != "destroyed" && record.state != "destroying");
            let project_path = live.as_ref().filter(|_| !box_bound).and_then(|record| project_of(record));
            if live.is_none() || (!box_bound && project_path.is_none()) {
                return Err(BoxFsUnavailableError::new(
                    BoxFsUnavailableCode::BoxDestroyed,
                    project_box_id,
                    "This project's box was destroyed (or its machine given back); nothing can be forwarded into it.",
                )
                .into());
            }
            let target = format!("fwd-{}", rt::base64::encode_url(rt::crypto::random_bytes(18)));
            let entry = Rc::new(Entry { project_box_id: project_box_id.clone(), box_port, target, project_path, upstream: upstream.clone() });
            self.add(&entry);
            let outcome = self.publish(&project_box_id, false).await?.into_iter().find(|candidate| candidate.box_port == box_port);
            if outcome.as_ref().is_some_and(|outcome| outcome.error.is_none()) {
                return Ok(Rc::new(LiveForward { state: self, entry }));
            }
            self.remove(&entry);
            self.publish(&project_box_id, false).await?;
            let Some(error) = outcome.and_then(|outcome| outcome.error).filter(|error| error.code() != Some(BOX_DISCONNECTED)) else {
                return Err(not_connected());
            };
            failure = error.message().to_owned();
            if no_retry(&error) {
                break;
            }
        }
        Err(listen_failed(failure))
    }

    /// A `host-tcp` channel the box `box_id` opened: served only for a live forward of that box, on its own port.
    fn serve(&self, box_id: &str, spec: &BoxChannelSpec, stream: Duplex) {
        let asked = match spec {
            BoxChannelSpec::HostTcp { target, box_port } => Some((target, *box_port)),
            _ => None,
        };
        let entry = asked.and_then(|(target, box_port)| {
            let entry = self.targets.borrow().get(target).cloned();
            entry.filter(|entry| entry.project_box_id == box_id && entry.box_port == box_port)
        });
        let Some(entry) = entry else {
            // The target is not logged: it is the forward's only credential.
            let box_port = asked.map(|(_, box_port)| box_port);
            self.warn("a box opened a host-tcp channel for no forward of its own; closed", json!({ "boxId": box_id, "boxPort": box_port }));
            stream.destroy();
            return;
        };
        let upstream: Rc<RefCell<Option<Duplex>>> = Rc::default();
        let failing = upstream.clone();
        stream.on_error(move |_| {
            let opened = failing.borrow().clone();
            if let Some(opened) = opened {
                opened.destroy();
            }
        });
        let opening = (entry.upstream)();
        rt::spawn(async move {
            let Ok(opened) = opening.await else { return stream.destroy() };
            if stream.destroyed() {
                return opened.destroy();
            }
            upstream.replace(Some(opened.clone()));
            // Half-open, as the host forwards: the client's end travels on, the answer still comes back.
            stream.pipe(&opened).pipe(&stream);
            let client = stream.clone();
            opened.on_error(move |_| client.destroy());
            let target = opened.clone();
            stream.once_close(move || target.destroy());
            opened.once_close(move || stream.end());
        })
        .detach();
    }

    /// The project box's whole list to the hub; the outcomes of the listens it sent.
    async fn publish(&self, project_box_id: &str, relisten: bool) -> Result<Vec<BoxForwardOutcome>> {
        let entries = self.entries(project_box_id);
        let specs = entries.iter().map(|entry| BoxForwardSpec { box_port: entry.box_port, target: entry.target.clone() }).collect();
        self.deps.hub.set_forwards(project_box_id, specs, BoxSetForwardsOptions { relisten }).await
    }

    /// The project box (re)connected: every forward listened again; one it refuses now is dropped.
    async fn recheck(self: Rc<Self>, project_box_id: String) -> Result<()> {
        let entries = self.entries(&project_box_id);
        if entries.is_empty() {
            return Ok(());
        }
        let outcomes = self.publish(&project_box_id, true).await?;
        let mut dropped = false;
        for entry in entries {
            let outcome = outcomes.iter().find(|outcome| outcome.box_port == entry.box_port);
            // No outcome, or the link dropped again: the next connect checks it.
            let Some(error) = outcome.and_then(|outcome| outcome.error.as_ref()).filter(|error| error.code() != Some(BOX_DISCONNECTED)) else {
                continue;
            };
            self.warn(
                "a forward in a project box could not listen again after a reconnect; dropped",
                json!({ "boxId": project_box_id, "boxPort": entry.box_port, "error": error.message() }),
            );
            self.remove(&entry);
            dropped = true;
        }
        if dropped {
            self.publish(&project_box_id, false).await?;
        }
        Ok(())
    }

    fn add(&self, entry: &Rc<Entry>) {
        self.by_box.borrow_mut().entry(entry.project_box_id.clone()).or_default().insert(entry.box_port, entry.clone());
        self.targets.borrow_mut().insert(entry.target.clone(), entry.clone());
    }

    /// TS `drop`.
    fn remove(&self, entry: &Rc<Entry>) {
        self.targets.borrow_mut().shift_remove(&entry.target);
        let mut by_box = self.by_box.borrow_mut();
        let Some(entries) = by_box.get_mut(&entry.project_box_id) else { return };
        if entries.get(&entry.box_port).is_some_and(|held| Rc::ptr_eq(held, entry)) {
            entries.shift_remove(&entry.box_port);
        }
        if entries.is_empty() {
            by_box.shift_remove(&entry.project_box_id);
        }
    }

    /// A project box that is gone (or no longer this project's): its forwards are forgotten.
    fn forget(&self, project_box_id: &str) {
        let entries = self.by_box.borrow_mut().shift_remove(project_box_id).unwrap_or_default();
        let mut targets = self.targets.borrow_mut();
        for entry in entries.values() {
            targets.shift_remove(&entry.target);
        }
    }

    /// Runs `run` once every call queued before it for the project box ended.
    fn serial<T: Clone + 'static>(self: &Rc<Self>, project_box_id: &str, run: impl Future<Output = T> + 'static) -> Promise<T> {
        let before = self.queues.borrow().get(project_box_id).cloned();
        let result = rt::spawn(async move {
            match before {
                Some(before) => before.await,
                None => rt::promise::tick().await,
            }
            run.await
        });
        let ended = result.clone();
        let tail = rt::spawn(async move {
            ended.await;
        });
        self.queues.borrow_mut().insert(project_box_id.to_owned(), tail.clone());
        let (state, id) = (self.clone(), project_box_id.to_owned());
        rt::spawn(async move {
            tail.clone().await;
            let mut queues = state.queues.borrow_mut();
            if queues.get(&id).is_some_and(|last| last.ptr_eq(&tail)) {
                queues.shift_remove(&id);
            }
        })
        .detach();
        result
    }
}

/// The forward [`ProjectBoxForwards::open`] hands out.
struct LiveForward {
    state: Rc<ForwardsState>,
    entry: Rc<Entry>,
}
#[async_trait(?Send)]
impl ProjectBoxForward for LiveForward {
    fn project_box_id(&self) -> &str {
        &self.entry.project_box_id
    }
    fn box_port(&self) -> u16 {
        self.entry.box_port
    }
    async fn alive(&self) -> bool {
        let (state, entry) = (self.state.clone(), self.entry.clone());
        self.state.serial(&self.entry.project_box_id, async move { state.is_live(&entry) }).await
    }
    async fn close(&self) -> Result<()> {
        let (state, entry) = (self.state.clone(), self.entry.clone());
        let closing = self.state.serial(&self.entry.project_box_id, async move {
            if !state.is_live(&entry) {
                return Ok(());
            }
            state.remove(&entry);
            state.publish(&entry.project_box_id, false).await.map(|_| ())
        });
        closing.await
    }
}

/// The owner of every project box's forward list.
pub struct ProjectBoxForwards {
    state: Rc<ForwardsState>,
    unsubscribe: Vec<Subscription>,
}
impl ProjectBoxForwards {
    /// Registers the hub's `host-tcp` handler and follows the registry's changes and the hub's connections.
    pub fn new(deps: ProjectBoxForwardsDeps) -> Rc<Self> {
        let ProjectBoxForwardsDeps { hub, registry, .. } = deps.clone();
        let state = Rc::new(ForwardsState { deps, by_box: RefCell::default(), targets: RefCell::default(), queues: RefCell::default() });
        let serving = state.clone();
        hub.handle_channel(
            BoxChannelKind::HostTcp,
            Rc::new(move |context, spec, stream| {
                serving.serve(&context.box_id, &spec, stream);
                Ok(())
            }),
        );
        let (changing, connecting) = (state.clone(), state.clone());
        let unsubscribe = vec![
            registry.on_change(Rc::new(move |box_id| changing.record_changed(box_id))),
            hub.on_connection_change(Rc::new(move |box_id, connected| {
                if connected && connecting.has(box_id) {
                    connecting.serial(box_id, connecting.clone().recheck(box_id.to_owned())).detach();
                }
            })),
        ];
        Rc::new(Self { state, unsubscribe })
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
        let opening = self.state.clone().open(project_box_id.to_owned(), preferred_port, upstream, options);
        self.state.serial(project_box_id, opening)
    }
}

/// The project a record makes its box the box of; `None` when it is no project's box.
fn project_of(record: &StoredBox) -> Option<String> {
    if record.purpose != "project" {
        return None;
    }
    Some(record.project.as_ref()?.as_ref()?.path.clone())
}

/// A random port in [`FALLBACK_PORTS`] not in `taken`.
fn free_port(taken: &HashSet<u16>) -> u16 {
    loop {
        let port = rt::crypto::random_int(FALLBACK_PORTS.start.into(), FALLBACK_PORTS.end.into());
        if let Ok(port) = u16::try_from(port)
            && !taken.contains(&port)
        {
            return port;
        }
    }
}
