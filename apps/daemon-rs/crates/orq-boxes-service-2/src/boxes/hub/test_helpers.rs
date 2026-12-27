//! Port of apps/daemon/src/boxes/hub/test-helpers.ts
//!
//! Test helpers for the hub: an in-memory [`BoxRecordStore`], a Fastify app serving the hub routes on an ephemeral loopback port, and a scripted fake box
//! over a real WebSocket.
use super::routes::{BoxHubRoutesOptions, register_box_hub_routes};
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAuth, BoxControlMessage, BoxHello, box_routes, parse_control_message};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use orq_boxes_service_1::boxes::hub::builds::box_agent_source_dir;
use orq_boxes_service_1::boxes::hub::hub::{BoxHubServer, BoxRecordStore};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::store::BoxRecordMutation;
use rt::net::{Server, ServerOptions, Socket, create_connection, create_server};
use rt::process::{SpawnOptions, Stdio, spawn};
use rt::{Deferred, Error, Promise, Result};
use serde::Serialize;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use ws::{ClientOptions, WebSocket};

/// Builds orq-agent from source (CGO off) with a version; false when Go is not installed.
pub async fn build_test_agent(out_path: &str, version: &str) -> Result<bool> {
    let go = rt::process::env_var("GO").filter(|go| !go.is_empty()).unwrap_or_else(|| "go".into());
    let mut env = rt::process::env();
    env.insert("CGO_ENABLED".into(), "0".into());
    // `scripts/x` runs the tests with a HOME of their own: Go's modules are read from the user's cache, and never downloaded.
    if !env.contains_key("GOMODCACHE")
        && !env.contains_key("GOPATH")
        && let Ok(user) = rt::os::user_info()
    {
        env.insert("GOMODCACHE".into(), rt::path::join(&[&user.homedir, "go/pkg/mod"]));
    }
    env.entry("GOPROXY".into()).or_insert_with(|| "off".into());
    let ldflags = format!("-X main.version={version}");
    let options = SpawnOptions {
        cwd: Some(box_agent_source_dir()),
        env: Some(env),
        stdio: vec![Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(),
        ..Default::default()
    };
    let missing = |error: &Error| error.code() == Some("ENOENT");
    let child = match spawn(&go, &["build", "-o", out_path, "-ldflags", ldflags.as_str(), "."], options) {
        Ok(child) => child,
        Err(error) if missing(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    let stderr = Rc::new(RefCell::new(String::new()));
    let output = stderr.clone();
    child.stderr().on_data(move |chunk| output.borrow_mut().push_str(&String::from_utf8_lossy(chunk)));
    match child.exited().await {
        Ok(status) if status.code == Some(0) => Ok(true),
        Ok(_) => Err(Error::new(format!("go build failed: {}", stderr.borrow()))),
        Err(error) if missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// A TCP proxy whose connections can all be cut at once (simulates a dropped link). While [`Self::hold`] is in effect, new connections wait (unconnected
/// upstream) until its release: the box stays away for exactly as long as a test needs, then reconnects at once. Made by [`start_cuttable_proxy`].
pub struct CuttableProxy {
    pub port: u16,
    server: Server,
    sockets: RefCell<IndexMap<u64, Socket>>,
    next: Cell<u64>,
    held: RefCell<Option<HeldStarts>>,
}
/// The connections waiting for the release of [`CuttableProxy::hold`].
type HeldStarts = Rc<RefCell<Vec<Box<dyn FnOnce()>>>>;
impl CuttableProxy {
    fn track(&self, socket: &Socket) -> u64 {
        let id = self.next.replace(self.next.get() + 1);
        self.sockets.borrow_mut().insert(id, socket.clone());
        id
    }
    fn accept(self: &Rc<Self>, client: &Socket, target_port: u16) {
        let Some(held) = self.held.borrow().clone() else { return self.pipe(client, target_port) };
        client.pause();
        client.on_error(|_| {});
        let id = self.track(client);
        let (this, client) = (self.clone(), client.clone());
        held.borrow_mut().push(Box::new(move || {
            this.sockets.borrow_mut().shift_remove(&id);
            if !client.destroyed() {
                this.pipe(&client, target_port);
            }
        }));
    }
    fn pipe(self: &Rc<Self>, client: &Socket, target_port: u16) {
        let upstream = create_connection((target_port, "127.0.0.1"));
        let ids = [self.track(client), self.track(&upstream)];
        let (this, ends) = (Rc::downgrade(self), [client.clone(), upstream.clone()]);
        let drop_both: Rc<dyn Fn()> = Rc::new(move || {
            ends.iter().for_each(|end| end.destroy());
            if let Some(this) = this.upgrade() {
                this.sockets.borrow_mut().retain(|id, _| !ids.contains(id));
            }
        });
        for end in [client, &upstream] {
            let (failed, closed) = (drop_both.clone(), drop_both.clone());
            end.on_error(move |_| failed());
            end.on_close(move || closed());
        }
        client.as_duplex().pipe(upstream.as_duplex()).pipe(client.as_duplex());
        client.resume();
    }
    /// Drop every connection.
    pub fn cut_all(&self) {
        for socket in self.sockets.take().values() {
            socket.destroy();
        }
    }
    /// Hold new connections; the answer releases them.
    pub fn hold(self: &Rc<Self>) -> Box<dyn FnOnce()> {
        let queue: HeldStarts = Rc::default();
        self.held.replace(Some(queue.clone()));
        let this = self.clone();
        Box::new(move || {
            let holding = this.held.borrow().as_ref().is_some_and(|held| Rc::ptr_eq(held, &queue));
            if holding {
                this.held.replace(None);
            }
            for start in queue.take() {
                start();
            }
        })
    }
    /// Drop every connection and stop listening.
    pub async fn close(&self) {
        self.cut_all();
        _ = self.server.close().await;
    }
}

/// A [`CuttableProxy`] on a free loopback port to `127.0.0.1:<target_port>`.
pub async fn start_cuttable_proxy(target_port: u16) -> Result<Rc<CuttableProxy>> {
    let proxy: Rc<OnceCell<Weak<CuttableProxy>>> = Rc::default();
    let accepting = proxy.clone();
    let server = create_server(ServerOptions::default(), move |client| {
        if let Some(proxy) = accepting.get().and_then(Weak::upgrade) {
            proxy.accept(client, target_port);
        }
    });
    server.listen((0, "127.0.0.1")).await?;
    let made = Rc::new(CuttableProxy { port: server.port(), server, sockets: RefCell::default(), next: Cell::new(0), held: RefCell::default() });
    _ = proxy.set(Rc::downgrade(&made));
    Ok(made)
}

/// Box records in memory. Updates run one after another.
#[derive(Default)]
pub struct MemoryRecords {
    pub records: RefCell<IndexMap<String, Rc<StoredBox>>>,
    chain: RefCell<Option<Promise<()>>>,
}
impl MemoryRecords {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }
    /// A provisioning temporary Linux box `id`, changed by `extra` (TS spreads its second argument over it).
    pub fn add(&self, id: &str, extra: impl FnOnce(&mut StoredBox)) -> Rc<StoredBox> {
        let mut record = StoredBox {
            id: id.into(),
            purpose: "temporary".into(),
            kind: "linux".into(),
            provider: "hetzner".into(),
            region: "fsn1".into(),
            size: "cx22".into(),
            name: format!("orq-{id}"),
            created_at: rt::date::now_iso(),
            state: "provisioning".into(),
            ..StoredBox::default()
        };
        extra(&mut record);
        let record = Rc::new(record);
        self.records.borrow_mut().insert(id.into(), record.clone());
        record
    }
}
#[async_trait(?Send)]
impl BoxRecordStore for MemoryRecords {
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.records.borrow().get(box_id).cloned()
    }
    async fn update(&self, box_id: &str, mutate: BoxRecordMutation) -> Result<Rc<StoredBox>> {
        let previous = self.chain.borrow().clone();
        let done = Deferred::new();
        self.chain.replace(Some(done.promise()));
        if let Some(previous) = previous {
            previous.await;
        }
        let updated = match self.get(box_id) {
            None => Err(Error::new(format!("no record {box_id}"))),
            Some(record) => {
                let mut copy = StoredBox::clone(&record);
                mutate(&mut copy).map(|()| Rc::new(copy))
            }
        };
        if let Ok(record) = &updated {
            self.records.borrow_mut().insert(box_id.into(), record.clone());
        }
        done.resolve(());
        updated
    }
}

/// [`start_hub_server`]'s answer.
pub struct HubServer {
    pub app: Fastify,
    /// `http://127.0.0.1:<port>`.
    pub url: String,
    pub port: u16,
}

/// Serves the hub routes on a free loopback port.
pub async fn start_hub_server(hub: Rc<dyn BoxHubServer>) -> Result<HubServer> {
    let app = Fastify::default();
    app.register_websocket().await?;
    register_box_hub_routes(&app, hub, BoxHubRoutesOptions::default());
    app.listen((0, "127.0.0.1")).await?;
    let port = app.server().port();
    Ok(HubServer { app, url: format!("http://127.0.0.1:{port}"), port })
}

/// A fake box: a WebSocket client speaking the protocol by hand. It answers pings itself.
pub struct FakeBox {
    pub socket: WebSocket,
    /// `None` while it is open.
    pub close_code: Rc<Cell<Option<u16>>>,
    /// Resolves with the close code.
    pub closed: Promise<u16>,
    queue: Rc<RefCell<VecDeque<BoxControlMessage>>>,
    waiters: Rc<RefCell<VecDeque<Deferred<BoxControlMessage>>>>,
}
impl FakeBox {
    /// Connects to the hub at `base_url` (`http://…`).
    pub async fn connect(base_url: &str) -> Result<Rc<Self>> {
        let url = format!("{}{}", rt::re!("^http").replace(base_url, "ws"), box_routes::CONNECT);
        let socket = WebSocket::new(&url, ClientOptions::default())?;
        let queue: Rc<RefCell<VecDeque<BoxControlMessage>>> = Rc::default();
        let waiters: Rc<RefCell<VecDeque<Deferred<BoxControlMessage>>>> = Rc::default();
        let (messages, waiting, answering) = (queue.clone(), waiters.clone(), socket.downgrade());
        socket.on_message(move |data, is_binary| {
            if is_binary {
                return;
            }
            let Some(message) = parse_control_message(&String::from_utf8_lossy(data)) else { return };
            if let BoxControlMessage::Ping { id } = message {
                if let Some(socket) = answering.upgrade() {
                    _ = socket.send(rt::json::stringify(&BoxControlMessage::Pong { id }));
                }
                return;
            }
            let waiter = waiting.borrow_mut().pop_front();
            match waiter {
                Some(waiter) => _ = waiter.resolve(message),
                None => messages.borrow_mut().push_back(message),
            }
        });
        let close_code = Rc::new(Cell::new(None));
        let closed = Deferred::new();
        let (closing, code_of) = (closed.clone(), close_code.clone());
        socket.once_close(move |code, _| {
            code_of.set(Some(code));
            closing.resolve(code);
        });
        socket.opened().await?;
        Ok(Rc::new(Self { socket, close_code, closed: closed.promise(), queue, waiters }))
    }
    /// Sends `message` as JSON text.
    pub fn send(&self, message: &impl Serialize) {
        self.socket.send(rt::json::stringify(message)).expect("the fake box's socket is open");
    }
    /// Sends a `hello` (protocol 1, version "test", no process) from this machine as a box, `sys` over its system info, then changed by `overrides`.
    pub fn hello(&self, auth: BoxAuth, overrides: impl FnOnce(&mut BoxHello), sys: BoxSysInfoOverrides) {
        let mut hello = BoxHello {
            protocol: 1,
            agent_version: "test".into(),
            auth,
            sys: local_sys_info(sys),
            procs: vec![],
            capabilities: None,
            ssh_host_key: None,
            nics: None,
        };
        overrides(&mut hello);
        self.send(&BoxControlMessage::Hello(hello));
    }
    /// The next control message, in order.
    pub fn next(&self) -> Promise<BoxControlMessage> {
        if let Some(queued) = self.queue.borrow_mut().pop_front() {
            return Promise::resolved(queued);
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    }
    pub fn close(&self) {
        self.socket.close();
    }
}
