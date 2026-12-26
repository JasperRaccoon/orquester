//! Port of apps/daemon/src/boxes/hub/relay.ts
//!
//! The per-box local relay server (protocol: `client/relay_codec.rs`). Each client's requests go through the box's
//! [`LinkedBoxConnection`] (so they wait for a reconnect like any daemon request); its channels are passed through to the box raw, with
//! ids remapped, so flow control stays end to end. When a client goes away its channels are closed and its watches and forwards are
//! removed from the box.
//!
//! A link drop reaches clients as `relay-status {connected:false}` BEFORE the `close {BOX_DISCONNECTED}` of their channels (the hub
//! detaches the link first), and an `open` while the box is away waits for the link like a request does: a detached process's viewer
//! that reattaches at once is held until the box is back instead of failing (and being taken for gone).
use super::hub::BoxHubLogger;
use orq_boxes_client_1::boxes::client::connection::LinkedBoxConnection;
use orq_boxes_client_1::boxes::client::relay_codec::RelayBoxState;
use rt::Result;
use rt::events::Subscription;
use rt::net::Server;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Relayed requests wait at most this long for the box (the client times out on its own).
const RELAY_REQUEST_TIMEOUT_MS: i64 = 10 * 60_000;

/// One connected client.
struct RelayClientSession {
    relay: Weak<BoxRelayServer>,
}

/// The relay socket of one box.
pub struct BoxRelayServer {
    pub box_id: String,
    pub connection: Rc<LinkedBoxConnection>,
    socket_path: String,
    logger: Option<Rc<dyn BoxHubLogger>>,
    server: RefCell<Option<Server>>,
    sessions: RefCell<Vec<Rc<RelayClientSession>>>,
    unsubscribe: RefCell<Vec<Subscription>>,
}
impl BoxRelayServer {
    /// A relay that does not listen yet.
    pub fn new(box_id: &str, connection: Rc<LinkedBoxConnection>, socket_path: &str, logger: Option<Rc<dyn BoxHubLogger>>) -> Rc<Self> {
        Rc::new(Self {
            box_id: box_id.to_owned(),
            connection,
            socket_path: socket_path.to_owned(),
            logger,
            server: RefCell::default(),
            sessions: RefCell::default(),
            unsubscribe: RefCell::default(),
        })
    }

    /// The box as a `relay-welcome` or `relay-status` tells it.
    pub fn state(&self) -> RelayBoxState {
        todo!()
    }

    /// Listen on the socket (mode 0600 in a 0700 directory), replacing a stale one.
    pub async fn start(self: &Rc<Self>) -> Result<()> {
        todo!()
    }

    /// Drop every client, stop listening and remove the socket.
    pub async fn close(&self) {
        todo!()
    }
}
