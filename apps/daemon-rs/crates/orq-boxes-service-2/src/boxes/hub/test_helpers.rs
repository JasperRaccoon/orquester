//! Port of apps/daemon/src/boxes/hub/test-helpers.ts
//!
//! Test helpers for the hub: an in-memory [`BoxRecordStore`], a Fastify app serving the hub routes on an ephemeral loopback port, and a scripted fake box
//! over a real WebSocket.
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAuth, BoxControlMessage, BoxHello};
use orq_boxes_client_1::boxes::testing::BoxSysInfoOverrides;
use orq_boxes_service_1::boxes::hub::hub::{BoxHubServer, BoxRecordStore};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::store::BoxRecordMutation;
use rt::net::{Server, Socket};
use rt::{Deferred, Promise, Result};
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use ws::WebSocket;

/// Builds orq-agent from source (CGO off) with a version; false when Go is not installed.
pub async fn build_test_agent(out_path: &str, version: &str) -> Result<bool> {
    todo!()
}

/// A TCP proxy whose connections can all be cut at once (simulates a dropped link). While [`Self::hold`] is in effect, new connections wait (unconnected
/// upstream) until its release: the box stays away for exactly as long as a test needs, then reconnects at once. Made by [`start_cuttable_proxy`].
pub struct CuttableProxy {
    pub port: u16,
    server: Server,
    sockets: RefCell<Vec<Socket>>,
    held: RefCell<Option<Rc<RefCell<Vec<Box<dyn FnOnce()>>>>>>,
}
impl CuttableProxy {
    /// Drop every connection.
    pub fn cut_all(&self) {
        todo!()
    }
    /// Hold new connections; the answer releases them.
    pub fn hold(self: &Rc<Self>) -> Box<dyn FnOnce()> {
        todo!()
    }
    /// Drop every connection and stop listening.
    pub async fn close(&self) {
        todo!()
    }
}

/// A [`CuttableProxy`] on a free loopback port to `127.0.0.1:<target_port>`.
pub async fn start_cuttable_proxy(target_port: u16) -> Result<Rc<CuttableProxy>> {
    todo!()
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
        todo!()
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
    todo!()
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
        todo!()
    }
    /// Sends `message` as JSON text.
    pub fn send(&self, message: &impl Serialize) {
        todo!()
    }
    /// Sends a `hello` (protocol 1, version "test", no process) from this machine as a box, `sys` over its system info, then changed by `overrides`.
    pub fn hello(&self, auth: BoxAuth, overrides: impl FnOnce(&mut BoxHello), sys: BoxSysInfoOverrides) {
        todo!()
    }
    /// The next control message, in order.
    pub fn next(&self) -> Promise<BoxControlMessage> {
        todo!()
    }
    pub fn close(&self) {
        todo!()
    }
}
