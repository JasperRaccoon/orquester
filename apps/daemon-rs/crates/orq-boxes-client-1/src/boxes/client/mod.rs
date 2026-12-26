//! Port of apps/daemon/src/boxes/client/index.ts
//!
//! [`connect_box_relay`]: a [`BoxConnection`] for local processes (the agent host) over the daemon's per-box relay
//! socket (`relay_codec.rs`). It reconnects to the socket on its own (daemon restarts), and mirrors the box's link
//! state: `connected` is true only while both the relay and the box link are up. Requests made meanwhile wait for the
//! link until their timeout.
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::Result;
use rt::abort::AbortSignal;
use std::rc::Rc;

pub mod connection;
pub mod mux;
pub mod relay_codec;

pub use connection::{LinkedBoxConnection, RemoteBoxProcess};
pub use mux::{BOX_DISCONNECTED, BoxError};

/// What [`connect_box_relay`] returns; an `Rc` of it is also an `Rc<dyn BoxConnection>`. It lives, and reconnects, until
/// `close()`, whether or not anyone holds it.
pub trait BoxRelayConnection: BoxConnection {
    /// Stop reconnecting and drop the socket; waiting requests fail with `BOX_RELAY_CLOSED`.
    fn close(&self);
}

/// Options of [`connect_box_relay`].
#[derive(Clone, Default)]
pub struct ConnectBoxRelayOptions {
    pub box_id: String,
    /// How long the first connect may take (the socket may not exist yet). Default 30 s.
    pub timeout_ms: Option<i64>,
    pub signal: Option<AbortSignal>,
}

/// A [`BoxConnection`] over the daemon's relay socket for `box_id`.
pub async fn connect_box_relay(socket_path: &str, options: ConnectBoxRelayOptions) -> Result<Rc<dyn BoxRelayConnection>> {
    todo!()
}
