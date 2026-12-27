//! `node:net`: TCP and unix-socket clients and servers, `isIP`, `BlockList`.
//!
//! - `net.createConnection(path)` → [`connect`]`(path)`; `{ host, port }` → `connect((port, host))`, or a [`ConnectOptions`].
//! - `once("connect", resolve); once("error", reject)` → [`connected`]`(options).await`.
//! - `server.listen(0, "127.0.0.1", cb)` → `server.listen((0, "127.0.0.1")).await?`.
//! - A library that wants `AsyncRead + AsyncWrite` takes `socket.async_io()`, or the plain tokio streams of [`raw`].
pub(crate) mod ip;
pub mod raw;
mod server;
mod socket;

pub use ip::{BlockList, Family, is_ip, is_ipv4, is_ipv6};
pub use server::{ListenOptions, Server, ServerOptions, create_server};
pub use socket::{ConnectOptions, Socket, SocketOptions, connect, connected, create_connection};

use crate::errors::coded;
use rt_core::Error;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// `AddressInfo`: `{ address, family: "IPv4" | "IPv6", port }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressInfo {
    pub address: String,
    pub family: String,
    pub port: u16,
}
impl From<SocketAddr> for AddressInfo {
    fn from(a: SocketAddr) -> Self {
        Self { address: a.ip().to_string(), family: if a.is_ipv4() { "IPv4" } else { "IPv6" }.into(), port: a.port() }
    }
}
/// What `server.address()` answers: a TCP address, or a unix socket's path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Address {
    Tcp(AddressInfo),
    Path(String),
}

/// `ERR_SOCKET_BAD_PORT`, what Node throws for a port out of range.
pub fn bad_port(port: i64) -> Error {
    coded("RangeError", "ERR_SOCKET_BAD_PORT", format!("Port should be >= 0 and < 65536. Received type number ({port})."))
}
/// A `number` as a port, or [`bad_port`].
pub fn port(n: i64) -> rt_core::Result<u16> {
    u16::try_from(n).map_err(|_| bad_port(n))
}
