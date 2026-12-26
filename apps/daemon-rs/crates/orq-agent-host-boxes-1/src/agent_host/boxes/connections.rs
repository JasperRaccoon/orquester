//! Port of apps/daemon/src/agent-host/boxes/connections.ts
//!
//! Agent host: one `BoxConnection` per box, over the box's local relay socket (`connect_box_relay(socket_path, { box_id })`,
//! `boxes/client/`; spec 2026-10-19 §8.5). A connection object stays valid across reconnects (the relay reconnects itself after a daemon
//! restart), so it is opened once per box and shared by every thread, probe and checkpoint that runs there.
//!
//! The connector is injected: production passes `connect_box_relay`, tests pass `local_box_connection()`.
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// Opens the connection of one box: `(socket_path, box_id)`.
pub type BoxConnector = Rc<dyn Fn(&str, &str) -> LocalBoxFuture<'static, Result<Rc<dyn BoxConnection>>>>;

/// How long a launch waits for a box that is reconnecting before it fails with a clear message.
pub const BOX_CONNECT_DEADLINE_MS: i64 = 60_000;

/// [`wait_box_connected`]'s options.
#[derive(Clone, Default)]
pub struct WaitBoxConnectedOptions {
    /// Default [`BOX_CONNECT_DEADLINE_MS`].
    pub timeout_ms: Option<i64>,
    pub signal: Option<AbortSignal>,
}

/// Resolves once `connection` is connected; fails with a `BoxLaunchError` at the deadline or on abort.
pub async fn wait_box_connected(connection: &Rc<dyn BoxConnection>, options: WaitBoxConnectedOptions) -> Result<()> {
    todo!()
}

/// The host's box connections, by box id.
pub struct BoxConnectionPool {
    connector: Option<BoxConnector>,
    /// The entries share this map with their failure handlers, which remove them.
    entries: Rc<RefCell<IndexMap<String, Promise<Result<Rc<dyn BoxConnection>>>>>>,
}
impl BoxConnectionPool {
    /// `None`: every open fails with a clear message.
    pub fn new(connector: Option<BoxConnector>) -> Self {
        Self { connector, entries: Rc::default() }
    }
    /// The box's connection, opened on first use, connected (or a `BoxLaunchError`). Reads only `box_id` and `socket_path`.
    pub async fn get(&self, box_: &HostThreadBox, options: WaitBoxConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        todo!()
    }
    /// The connection, connected or not (a reattach waits for the link itself).
    pub fn open(&self, box_: &HostThreadBox) -> Promise<Result<Rc<dyn BoxConnection>>> {
        todo!()
    }
    /// Already-opened connections, for the host's teardown.
    pub async fn opened(&self) -> Vec<Rc<dyn BoxConnection>> {
        todo!()
    }
}
