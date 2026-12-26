//! Port of apps/daemon/src/boxes/temporary/testing.ts
//!
//! Test doubles for the temporary-box backend: an in-memory [`TemporaryBoxes`] (records and change events, no provider), a manual
//! clock whose timers fire only when a test says so, a box summary builder, and a hub that plays a project box's forwards on this
//! machine.
use super::contract::{CreateTemporaryBoxInput, TemporaryBoxes};
use super::tools::{TemporaryBoxClock, TemporaryBoxTimer};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxArch, BoxChannelKind, BoxChannelSpec, BoxDestroyedReason, BoxForwardSpec, BoxKind, BoxOs, BoxProviderId, BoxPurpose, BoxState, BoxSummary,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxRawRequestHandler, BoxRequestContext, BoxSetForwardsOptions,
    BoxWaitConnectedOptions,
};
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use orq_config_3::config_pkg::StoredBox;
use rt::events::{Emitter, Subscription};
use rt::net::{Server, ServerOptions, Socket, create_connection, create_server};
use rt::{Error, LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A ready temporary box of `chat-a`, changed by `overrides` (`|_| {}` for none).
pub fn box_summary(overrides: impl FnOnce(&mut BoxSummary)) -> BoxSummary {
    let mut summary = BoxSummary {
        id: "box-1".into(),
        purpose: BoxPurpose::Temporary,
        kind: BoxKind::Linux,
        provider: BoxProviderId::Hetzner,
        provider_label: "Hetzner".into(),
        region: "fsn1".into(),
        region_label: "Falkenstein".into(),
        size: "cx22".into(),
        size_label: "CX22".into(),
        image: None,
        os: Some(BoxOs::Linux),
        arch: Some(BoxArch::X64),
        kvm: None,
        state: BoxState::Ready,
        state_reason: None,
        destroyed_reason: None,
        hourly_usd: Some(0.006),
        estimated_cost_usd: 0.0,
        created_at: "2026-10-20T00:00:00.000Z".into(),
        ready_at: Some("2026-10-20T00:01:00.000Z".into()),
        deadline_at: Some("2026-10-20T02:00:00.000Z".into()),
        destroyed_at: None,
        connected: true,
        last_seen_at: None,
        project: None,
        thread_id: Some("chat-a".into()),
        purpose_note: Some("test".into()),
        setup: Vec::new(),
        device_host: None,
        byo: None,
        lent_accounts: None,
        ssh_alias: None,
        ssh_command: None,
    };
    overrides(&mut summary);
    summary
}

/// One [`TemporaryBoxes::destroy_box`] a [`FakeTemporaryBoxes`] was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeDestroyedBox {
    pub box_id: String,
    pub reason: BoxDestroyedReason,
}

/// The box service, in memory: `create_temporary_box` records a `provisioning` box; `update` moves it.
#[derive(Default)]
pub struct FakeTemporaryBoxes {
    pub boxes: RefCell<IndexMap<String, BoxSummary>>,
    pub created: RefCell<Vec<CreateTemporaryBoxInput>>,
    pub destroyed: RefCell<Vec<FakeDestroyedBox>>,
    changes: Emitter<String>,
    next: Cell<i64>,
    /// Set to make the next create fail with this error.
    pub create_error: RefCell<Option<Error>>,
    /// Runs inside `create_temporary_box` before it resolves (to race a chat close).
    pub on_create: RefCell<Option<Rc<dyn Fn()>>>,
}
impl FakeTemporaryBoxes {
    /// A service without boxes.
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    /// Record a box without telling the listeners; answers the double, to chain.
    pub fn add(self: &Rc<Self>, record: BoxSummary) -> Rc<Self> {
        self.boxes.borrow_mut().insert(record.id.clone(), record);
        self.clone()
    }
    /// Change a box and tell the listeners; panics when there is none.
    pub fn update(&self, box_id: &str, patch: impl FnOnce(&mut BoxSummary)) {
        let mut record = self.boxes.borrow().get(box_id).cloned().unwrap_or_else(|| panic!("no box {box_id}"));
        patch(&mut record);
        self.boxes.borrow_mut().insert(box_id.to_owned(), record);
        self.emit(box_id);
    }
    /// How many listeners there are.
    pub fn listener_count(&self) -> usize {
        self.changes.listener_count()
    }
    fn emit(&self, box_id: &str) {
        self.changes.emit(&box_id.to_owned());
    }
}
#[async_trait(?Send)]
impl TemporaryBoxes for FakeTemporaryBoxes {
    async fn create_temporary_box(&self, input: CreateTemporaryBoxInput) -> Result<BoxSummary> {
        let failure = self.create_error.borrow().clone();
        if let Some(error) = failure {
            return Err(error);
        }
        self.created.borrow_mut().push(input.clone());
        self.next.set(self.next.get() + 1);
        let record = box_summary(|summary| {
            summary.id = format!("tmp-{}", self.next.get());
            summary.kind = input.kind;
            summary.provider = input.provider.unwrap_or(BoxProviderId::Hetzner);
            summary.region = input.region.unwrap_or_else(|| "fsn1".into());
            summary.size = input.size.unwrap_or_else(|| "cx22".into());
            summary.state = BoxState::Provisioning;
            summary.connected = false;
            summary.os = None;
            summary.arch = None;
            summary.ready_at = None;
            summary.thread_id = Some(input.thread_id);
            summary.purpose_note = Some(input.purpose_note);
        });
        self.boxes.borrow_mut().insert(record.id.clone(), record.clone());
        let on_create = self.on_create.borrow().clone();
        if let Some(on_create) = on_create {
            on_create();
        }
        self.emit(&record.id);
        Ok(record)
    }
    async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason) -> Result<()> {
        self.destroyed.borrow_mut().push(FakeDestroyedBox { box_id: box_id.to_owned(), reason });
        let known = self.boxes.borrow().contains_key(box_id);
        if known {
            self.update(box_id, |record| {
                record.state = BoxState::Destroyed;
                record.destroyed_reason = Some(reason);
                record.connected = false;
            });
        }
        Ok(())
    }
    fn list(&self) -> Vec<BoxSummary> {
        self.boxes.borrow().values().cloned().collect()
    }
    fn get(&self, box_id: &str) -> Option<BoxSummary> {
        self.boxes.borrow().get(box_id).cloned()
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.changes.on(move |box_id| listener(box_id))
    }
}

/// A [`ManualClock`]'s pending timer.
struct ManualTimer {
    run: Box<dyn FnOnce()>,
    at: i64,
    ms: i64,
}

/// Timers fire only through [`ManualClock::fire`] / [`ManualClock::advance`]; `now` moves only with `advance`.
pub struct ManualClock {
    time: Cell<i64>,
    id: Cell<i64>,
    timers: RefCell<IndexMap<i64, ManualTimer>>,
}
impl ManualClock {
    /// A clock at 1 000 000 without timers.
    pub fn new() -> Rc<Self> {
        Rc::new(Self { time: Cell::new(1_000_000), id: Cell::new(0), timers: RefCell::default() })
    }
    /// Pending timers' delays, in set order.
    pub fn pending(&self) -> Vec<i64> {
        self.timers.borrow().values().map(|timer| timer.ms).collect()
    }
    /// Move time on and run every timer now due.
    pub fn advance(&self, ms: i64) {
        self.time.set(self.time.get() + ms);
        self.run(|timer| timer.at <= self.time.get());
    }
    /// Run the pending timers set with delay `ms` (without moving time); answers how many ran.
    pub fn fire(&self, ms: i64) -> usize {
        self.run(|timer| timer.ms == ms)
    }
    /// Runs the timers that are pending now and still are at their turn.
    fn run(&self, due: impl Fn(&ManualTimer) -> bool) -> usize {
        let ids: Vec<i64> = self.timers.borrow().keys().copied().collect();
        let mut fired = 0;
        for id in ids {
            let is_due = self.timers.borrow().get(&id).is_some_and(&due);
            let timer = if is_due { self.timers.borrow_mut().shift_remove(&id) } else { None };
            if let Some(timer) = timer {
                (timer.run)();
                fired += 1;
            }
        }
        fired
    }
}
impl TemporaryBoxClock for ManualClock {
    fn now(&self) -> i64 {
        self.time.get()
    }
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> TemporaryBoxTimer {
        let id = self.id.get() + 1;
        self.id.set(id);
        self.timers.borrow_mut().insert(id, ManualTimer { run: f, at: self.time.get() + ms, ms });
        Rc::new(id)
    }
    fn clear_timer(&self, handle: &TemporaryBoxTimer) {
        if let Some(id) = handle.downcast_ref::<i64>() {
            self.timers.borrow_mut().shift_remove(id);
        }
    }
}

/// `(box_id, next, options)`: what [`FakeForwardingHub`] does with a list.
pub type FakeSetForwards = Rc<dyn Fn(String, Vec<BoxForwardSpec>, BoxSetForwardsOptions) -> LocalBoxFuture<'static, Result<Vec<BoxForwardOutcome>>>>;

/// A port the fake project box listens on.
struct FakeListener {
    server: Server,
    /// Read at each connection: a list set later may retarget the port.
    target: Rc<RefCell<String>>,
}

/// What the fake hub's servers and its [`FakeSetForwards`] share with it.
struct FakeForwardingState {
    project_box_id: String,
    connection: Rc<LocalBoxConnection>,
    lists: Rc<RefCell<Vec<Vec<BoxForwardSpec>>>>,
    refusing: Rc<RefCell<IndexMap<u16, String>>>,
    handler: RefCell<Option<BoxChannelHandler>>,
    listening: RefCell<IndexMap<u16, FakeListener>>,
    changes: Emitter<(String, bool)>,
}
impl FakeForwardingState {
    async fn set_forwards(self: Rc<Self>, next: Vec<BoxForwardSpec>, options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        self.lists.borrow_mut().push(next.clone());
        if !self.connection.connected() {
            return Ok(Vec::new());
        }
        let ports: Vec<u16> = self.listening.borrow().keys().copied().collect();
        for port in ports {
            if next.iter().any(|spec| spec.box_port == port) {
                continue;
            }
            // Unlistened at once; connections already accepted go on (as a closed Go listener's do).
            let unlistened = self.listening.borrow_mut().shift_remove(&port);
            if let Some(listener) = unlistened {
                listener.server.close().detach();
            }
        }
        let mut outcomes = Vec::new();
        for spec in &next {
            let existing = self.listening.borrow().get(&spec.box_port).map(|listener| listener.target.clone());
            let error = match existing {
                Some(target) if *target.borrow() == spec.target && !options.relisten => continue,
                Some(target) => {
                    target.replace(spec.target.clone());
                    None
                }
                None => self.listen(spec).await,
            };
            outcomes.push(BoxForwardOutcome { box_port: spec.box_port, error });
        }
        Ok(outcomes)
    }

    /// Listens for `spec`; why it could not, when it could not.
    async fn listen(self: &Rc<Self>, spec: &BoxForwardSpec) -> Option<Error> {
        let refused = self.refusing.borrow().get(&spec.box_port).cloned();
        if let Some(code) = refused {
            return Some(Error::new(format!("listen 127.0.0.1:{}: refused", spec.box_port)).with_code(code));
        }
        let target = Rc::new(RefCell::new(spec.target.clone()));
        let (state, current, box_port) = (self.clone(), target.clone(), spec.box_port);
        let server = create_server(ServerOptions::default(), move |socket| {
            let spec = BoxForwardSpec { box_port, target: current.borrow().clone() };
            state.channel(&state.project_box_id, &spec, socket);
        });
        if let Err(error) = server.listen((box_port, "127.0.0.1")).await {
            return Some(error);
        }
        self.listening.borrow_mut().insert(box_port, FakeListener { server, target });
        None
    }

    /// Hands `socket` to the `host-tcp` handler as a channel box `box_id` opened.
    fn channel(&self, box_id: &str, spec: &BoxForwardSpec, socket: &Socket) {
        let handler = self.handler.borrow().clone();
        let Some(handler) = handler else { return socket.destroy() };
        let context = BoxRequestContext { box_id: box_id.to_owned(), record: Rc::new(StoredBox { id: box_id.to_owned(), ..Default::default() }) };
        let spec = BoxChannelSpec::HostTcp { target: spec.target.clone(), box_port: spec.box_port };
        if let Err(error) = handler(context, spec, socket.clone().into()) {
            rt::tick::uncaught(&error);
        }
    }
}

/// The hub as a box project's forwards see it, with the project box played on this machine: `set_forwards` listens for real on
/// 127.0.0.1 as orq-agent does in the box (a port already listened on is retargeted; a taken one answers `EADDRINUSE`), and each
/// accepted connection goes to the registered `host-tcp` handler as the box's channel would. While `connection` is disconnected
/// the list is only kept (no outcomes). [`FakeForwardingHub::drop_link`] and [`FakeForwardingHub::welcome`] play a reconnect.
///
/// TS picks `get`, `set_forwards`, `handle_channel` and `on_connection_change` of the hub: the other methods fail or do nothing.
pub struct FakeForwardingHub {
    pub project_box_id: String,
    pub connection: Rc<LocalBoxConnection>,
    /// Every list set, in order.
    pub lists: Rc<RefCell<Vec<Vec<BoxForwardSpec>>>>,
    /// Ports the box refuses to listen on, with the error code it answers (e.g. Windows' `INTERNAL` for a reserved port).
    pub refusing: Rc<RefCell<IndexMap<u16, String>>>,
    /// TS `hub.setForwards = …`: a test replaces it and keeps the one before (`hub.set_forwards.replace(..)`).
    pub set_forwards: RefCell<FakeSetForwards>,
    state: Rc<FakeForwardingState>,
}
impl FakeForwardingHub {
    /// `new FakeForwardingHub(projectBoxId, connection)`.
    pub fn new(project_box_id: &str, connection: Rc<LocalBoxConnection>) -> Rc<Self> {
        let state = Rc::new(FakeForwardingState {
            project_box_id: project_box_id.to_owned(),
            connection: connection.clone(),
            lists: Rc::default(),
            refusing: Rc::default(),
            handler: RefCell::default(),
            listening: RefCell::default(),
            changes: Emitter::new(),
        });
        let setting = state.clone();
        Rc::new(Self {
            project_box_id: project_box_id.to_owned(),
            connection,
            lists: state.lists.clone(),
            refusing: state.refusing.clone(),
            set_forwards: RefCell::new(Rc::new(move |_, next, options| Box::pin(setting.clone().set_forwards(next, options)))),
            state,
        })
    }
    /// TS `drop`: the link drops, and the box's listeners close with it (orq-agent's belong to their link).
    pub fn drop_link(&self) {
        self.connection.set_connected(false);
        self.close();
        self.state.changes.emit(&(self.project_box_id.clone(), false));
    }
    /// The box is back: it listens on the welcome's list (the last one set), telling no one what failed, then the hub says it is
    /// connected.
    pub async fn welcome(&self) {
        self.connection.set_connected(true);
        let list = self.lists.borrow().last().cloned().unwrap_or_default();
        for spec in &list {
            self.state.listen(spec).await;
        }
        self.state.changes.emit(&(self.project_box_id.clone(), true));
    }
    /// A `host-tcp` channel opened by box `box_id` (any box, any target): the socket the box side reads and writes.
    pub async fn open_as(&self, box_id: &str, spec: BoxForwardSpec) -> Result<Socket> {
        let opened: Rc<RefCell<Option<Server>>> = Rc::default();
        let (state, id, once) = (self.state.clone(), box_id.to_owned(), opened.clone());
        let server = create_server(ServerOptions::default(), move |socket| {
            let server = once.borrow_mut().take();
            if let Some(server) = server {
                server.close().detach();
            }
            state.channel(&id, &spec, socket);
        });
        opened.replace(Some(server.clone()));
        server.listen((0, "127.0.0.1")).await?;
        Ok(create_connection((server.port(), "127.0.0.1")))
    }
    /// Ports listened on now.
    pub fn ports(&self) -> Vec<u16> {
        self.state.listening.borrow().keys().copied().collect()
    }
    /// Stop every listener.
    pub fn close(&self) {
        let listening = self.state.listening.take();
        for listener in listening.into_values() {
            listener.server.close().detach();
        }
    }
}
#[async_trait(?Send)]
impl BoxHub for FakeForwardingHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        if box_id == self.project_box_id { Some(self.connection.clone()) } else { None }
    }
    async fn wait_connected(&self, _box_id: &str, _options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        Err(Error::new("FakeForwardingHub has no waitConnected"))
    }
    async fn issue_bootstrap_token(&self, _box_id: &str, _ttl_ms: i64) -> Result<String> {
        Err(Error::new("FakeForwardingHub has no issueBootstrapToken"))
    }
    async fn revoke(&self, _box_id: &str) -> Result<()> {
        Err(Error::new("FakeForwardingHub has no revoke"))
    }
    async fn set_forwards(&self, box_id: &str, forwards: Vec<BoxForwardSpec>, options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        let set_forwards = self.set_forwards.borrow().clone();
        set_forwards(box_id.to_owned(), forwards, options).await
    }
    fn handle_raw(&self, _method: &str, _handler: BoxRawRequestHandler) {}
    fn handle_channel(&self, kind: BoxChannelKind, handler: BoxChannelHandler) {
        if kind == BoxChannelKind::HostTcp {
            self.state.handler.replace(Some(handler));
        }
    }
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.state.changes.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}
